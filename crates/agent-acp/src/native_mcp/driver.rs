//! One outgoing MCP operation namespace per ACP connection.

use super::{decode_carrier, decode_reply, encode_request};
use agent_client_protocol::{Client, JsonRpcMessage, v1::ConnectionTo};
use querymt_agent_kernel::acp::protocol::{McpRequestId, McpServerAcpId, MessageMcpRequest};
use querymt_agent_kernel::agent::native_mcp::{
    NativeMcpFailure, NativeMcpOperation, NativeMcpPort,
};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

/// The link uses the edge's ordinary ACP allocator and response table, not a
/// separate sequence. Each request must be correlated before it can be written.
#[async_trait::async_trait]
pub trait NativeMcpLink: Send + Sync {
    async fn request(&self, req: MessageMcpRequest) -> Result<Value, NativeMcpFailure>;
}

#[async_trait::async_trait]
impl NativeMcpLink for ConnectionTo<Client> {
    async fn request(&self, req: MessageMcpRequest) -> Result<Value, NativeMcpFailure> {
        // Keep the SDK's hop correlation and cancellation, but decode successes
        // here so malformed carriers cannot become synthetic ACP errors.
        let message = req
            .to_untyped_message()
            .map_err(|_| NativeMcpFailure::InvalidCarrier)?;
        let reply = match self.prepare_request(message).block_task().await {
            Ok(value) => Ok(decode_carrier(value)?),
            Err(error) => Err(error),
        };
        decode_reply(reply)
    }
}

pub struct NativeMcpDriver {
    link: Arc<dyn NativeMcpLink>,
    lifetime: CancellationToken,
    next_id: AtomicU64,
    active: ActiveOperations,
}

impl NativeMcpDriver {
    pub fn new(link: Arc<dyn NativeMcpLink>, lifetime: CancellationToken) -> Self {
        Self {
            link,
            lifetime,
            next_id: AtomicU64::new(0),
            active: ActiveOperations::default(),
        }
    }

    fn next_id(&self) -> Result<McpRequestId, NativeMcpFailure> {
        let id = self
            .next_id
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| NativeMcpFailure::Overloaded)?;
        Ok(McpRequestId::new(format!("native-{id}")))
    }
}

#[derive(Default)]
struct ActiveOperations(Mutex<HashSet<(McpServerAcpId, McpRequestId)>>);

impl ActiveOperations {
    fn admit(
        &self,
        server: &McpServerAcpId,
        id: &McpRequestId,
    ) -> Result<ActiveOperation<'_>, NativeMcpFailure> {
        let key = (server.clone(), id.clone());
        if !self
            .0
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .insert(key.clone())
        {
            return Err(NativeMcpFailure::DuplicateOperation);
        }
        Ok(ActiveOperation { table: self, key })
    }
}

struct ActiveOperation<'a> {
    table: &'a ActiveOperations,
    key: (McpServerAcpId, McpRequestId),
}

impl Drop for ActiveOperation<'_> {
    fn drop(&mut self) {
        self.table
            .0
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .remove(&self.key);
    }
}

#[async_trait::async_trait]
impl NativeMcpPort for NativeMcpDriver {
    async fn request(
        &self,
        server: &McpServerAcpId,
        operation: NativeMcpOperation,
    ) -> Result<Value, NativeMcpFailure> {
        if self.lifetime.is_cancelled() {
            return Err(NativeMcpFailure::Disconnected);
        }
        if operation.cancel.is_cancelled() {
            return Err(NativeMcpFailure::Cancelled);
        }
        let id = self.next_id()?;
        let _active = self.active.admit(server, &id)?;
        let req = encode_request(
            server.clone(),
            id,
            operation.method,
            operation.params,
            operation.attribution,
            None,
        );
        tokio::select! {
            biased;
            _ = self.lifetime.cancelled() => Err(NativeMcpFailure::Disconnected),
            _ = operation.cancel.cancelled() => Err(NativeMcpFailure::Cancelled),
            result = self.link.request(req) => result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::{Agent, ByteStreams};
    use querymt_agent_kernel::agent::native_mcp::NativeMcpMethod;
    use serde_json::json;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::sync::oneshot;
    use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

    #[tokio::test]
    async fn concurrent_operations_cross_on_the_wire() {
        let (client, server) = tokio::io::duplex(8192);
        let (server_read, server_write) = tokio::io::split(server);
        let (client_read, mut client_write) = tokio::io::split(client);
        let mut lines = BufReader::new(client_read).lines();
        let (driver_tx, driver_rx) = oneshot::channel();
        let server = tokio::spawn(async move {
            Agent
                .v1()
                .connect_with(
                    ByteStreams::new(server_write.compat_write(), server_read.compat()),
                    async move |cx| {
                        let driver =
                            Arc::new(NativeMcpDriver::new(Arc::new(cx), CancellationToken::new()));
                        let _ = driver_tx.send(driver);
                        std::future::pending::<()>().await;
                        Ok(())
                    },
                )
                .await
        });
        let driver = tokio::time::timeout(Duration::from_secs(2), driver_rx)
            .await
            .unwrap()
            .unwrap();
        let call = || {
            let driver = driver.clone();
            tokio::spawn(async move {
                driver
                    .request(
                        &McpServerAcpId::new("p7"),
                        NativeMcpOperation {
                            method: NativeMcpMethod::CallTool,
                            params: json!({"name":"read", "arguments": {}})
                                .as_object()
                                .unwrap()
                                .clone(),
                            attribution: None,
                            cancel: CancellationToken::new(),
                            progress: None,
                        },
                    )
                    .await
            })
        };
        let first = call();
        let first_frame = read_frame(&mut lines).await;
        // Force an allocator regression while the first operation is still live.
        driver.next_id.store(0, Ordering::Relaxed);
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), call())
                .await
                .unwrap()
                .unwrap(),
            Err(NativeMcpFailure::DuplicateOperation)
        ));
        let second = call();
        let second_frame = read_frame(&mut lines).await;
        for (frame, marker) in [(&second_frame, "second"), (&first_frame, "first")] {
            let reply = json!({"jsonrpc": "2.0", "id": frame["id"], "result": {"result": {"marker": marker}}});
            client_write
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
        }
        for (caller, marker) in [(first, "first"), (second, "second")] {
            let outcome = tokio::time::timeout(Duration::from_secs(2), caller)
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(outcome, Ok(value) if value["marker"] == marker));
        }
        assert_ne!(first_frame["id"], second_frame["id"]);
        assert_ne!(first_frame["id"], first_frame["params"]["requestId"]);
        assert_ne!(
            first_frame["params"]["requestId"],
            second_frame["params"]["requestId"]
        );
        assert_eq!(
            first_frame["params"]["params"],
            second_frame["params"]["params"]
        );
        let malformed = call();
        let frame = read_frame(&mut lines).await;
        let reply = json!({"jsonrpc": "2.0", "id": frame["id"], "result": {}});
        client_write
            .write_all(format!("{reply}\n").as_bytes())
            .await
            .unwrap();
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), malformed)
                .await
                .unwrap()
                .unwrap(),
            Err(NativeMcpFailure::InvalidCarrier)
        ));
        drop(client_write);
        server.abort();
        let _ = server.await;
    }

    async fn read_frame<R: tokio::io::AsyncBufRead + Unpin>(
        lines: &mut tokio::io::Lines<R>,
    ) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(2), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        serde_json::from_str(&line).unwrap()
    }
}
