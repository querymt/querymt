// Existing manual JSON-RPC implementation (for dashboard compatibility)
use crate::shared::{
    AcpLiveEventTranslator, PendingElicitationMap, RpcMessage, SessionOwnerMap,
    dispatch_rpc_message, is_event_owned,
};
use querymt_agent_services::event_fanout::EventFanout;

use std::sync::{Arc, Mutex as StdMutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

pub struct AcpServer {
    agent: Arc<querymt_agent_kernel::agent::AgentRuntime>,
    pending_elicitations: PendingElicitationMap,
    event_source: Arc<EventFanout>,
    session_owners: SessionOwnerMap,
}

#[derive(Clone)]
struct ServerState {
    agent: Arc<querymt_agent_kernel::agent::AgentRuntime>,
    pending_elicitations: PendingElicitationMap,
    event_source: Arc<EventFanout>,
    session_owners: SessionOwnerMap,
}

fn spawn_event_forwarders(state: &ServerState, conn_id: String, tx: mpsc::Sender<String>) {
    let translator = Arc::new(StdMutex::new(AcpLiveEventTranslator::new()));
    let mut events = state.event_source.subscribe();
    let session_owners = state.session_owners.clone();
    tokio::spawn(async move {
        while let Ok(event) = events.recv().await {
            if !is_event_owned(&session_owners, &conn_id, &event).await {
                continue;
            }
            let notifications = translator
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .translate_notifications(&event);
            for notification in notifications {
                let json = serde_json::to_string(&notification).unwrap_or_default();
                if tx.send(json).await.is_err() {
                    break;
                }
            }
        }
    });
}

impl AcpServer {
    pub fn new(agent: Arc<querymt_agent_kernel::agent::AgentRuntime>) -> Self {
        let event_source = agent.config.event_sink.fanout().clone();
        let pending_elicitations = agent.pending_elicitations();
        let session_owners = SessionOwnerMap::default();

        Self {
            agent,
            pending_elicitations,
            event_source,
            session_owners,
        }
    }

    pub async fn run_stdio(self) -> anyhow::Result<()> {
        self.run_lines(tokio::io::stdin(), tokio::io::stdout())
            .await
    }

    async fn run_lines(
        self,
        input: impl tokio::io::AsyncRead + Unpin,
        mut output: impl tokio::io::AsyncWrite + Unpin + Send + 'static,
    ) -> anyhow::Result<()> {
        let state = ServerState {
            agent: self.agent,
            pending_elicitations: self.pending_elicitations,
            event_source: self.event_source,
            session_owners: self.session_owners,
        };

        let conn_id = "stdio".to_string();
        let (tx, mut rx) = mpsc::channel::<String>(100);

        spawn_event_forwarders(&state, conn_id.clone(), tx.clone());

        let send_task = tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                if output.write_all(msg.as_bytes()).await.is_err() {
                    break;
                }
                if output.write_all(b"\n").await.is_err() {
                    break;
                }
                let _ = output.flush().await;
            }
        });

        let mut lines = BufReader::new(input).lines();

        while let Some(line) = lines.next_line().await? {
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<RpcMessage>(&line) {
                Ok(request) => {
                    tokio::spawn(dispatch_rpc_message(
                        state.agent.clone(),
                        state.session_owners.clone(),
                        state.pending_elicitations.clone(),
                        conn_id.clone(),
                        request,
                        tx.clone(),
                    ));
                }
                Err(e) => {
                    log::error!("Failed to parse stdio message: {}", e);
                }
            }
        }

        send_task.abort();

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use querymt_agent_kernel::test_utils::mcp_resume_rig::Rig;
    use serde_json::{Value, json};

    #[tokio::test]
    async fn no_return_route_on_line_stdio() {
        let rig = Rig::new(&[]).await;
        let session_id = rig.new_session(Vec::new()).await;
        let (client, server) = tokio::io::duplex(8192);
        let (input, output) = tokio::io::split(server);
        let server = tokio::spawn(AcpServer::new(rig.handle.clone()).run_lines(input, output));
        let (input, mut output) = tokio::io::split(client);
        let mut lines = BufReader::new(input).lines();
        let params = json!({
            "sessionId": session_id,
            "cwd": rig.dir(),
            "mcpServers": [{"type": "acp", "name": "project", "serverId": "p7"}]
        });
        for (id, method, params) in [
            (1, "initialize", json!({"protocolVersion": 1})),
            (2, "session/fork", params),
        ] {
            let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
            output
                .write_all(format!("{request}\n").as_bytes())
                .await
                .unwrap();
            let line = tokio::time::timeout(std::time::Duration::from_secs(5), lines.next_line())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let response: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(response["id"], id);
            if id == 1 {
                assert!(response.get("error").is_none());
                assert_ne!(
                    response["result"]["agentCapabilities"]["mcpCapabilities"]["acp"],
                    true
                );
            } else {
                assert_eq!(response["error"]["code"], -32602, "{response}");
            }
        }
        output.shutdown().await.unwrap();
        server.await.unwrap().unwrap();
    }
}
