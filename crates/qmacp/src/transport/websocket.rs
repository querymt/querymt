//! The WebSocket transport: socket split, ping/pong, native-root TLS.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures_util::future::BoxFuture;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, connect_async_tls_with_config,
    tungstenite::{Message, client::IntoClientRequest, http::HeaderName, http::HeaderValue},
};

use crate::rpc::RpcError;

use super::{FrameSink, FrameStream, Inbound, Transport};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
type SharedWrite = Arc<Mutex<SplitSink<Socket, Message>>>;

/// How to open a WebSocket. The defaults are what the client has always done.
#[derive(Clone, Debug)]
pub struct WebSocketOptions {
    pub connect_timeout: Duration,
    /// Extra handshake headers. Values are never formatted into messages.
    pub headers: Vec<(HeaderName, HeaderValue)>,
    /// Extra root certificates for `wss://`, DER encoded (`--cacert`).
    pub extra_roots: Vec<Vec<u8>>,
}

impl Default for WebSocketOptions {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(10),
            headers: Vec::new(),
            extra_roots: Vec::new(),
        }
    }
}

/// Connect to `url`. `endpoint` is the label used in errors (never the URL's secrets).
pub async fn connect(url: &str, endpoint: &str, options: &WebSocketOptions) -> Result<Transport> {
    let connect = async {
        let mut request = url.into_client_request()?;
        for (name, value) in &options.headers {
            request.headers_mut().insert(name.clone(), value.clone());
        }
        let connector = match request.uri().scheme_str() {
            Some("wss") => Some(native_tls_connector(&options.extra_roots)?),
            _ => None,
        };
        Ok::<_, anyhow::Error>(
            connect_async_tls_with_config(request, None, false, connector).await?,
        )
    };
    let (socket, _) = tokio::time::timeout(options.connect_timeout, connect)
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "connect {endpoint} timed out after {}s",
                options.connect_timeout.as_secs()
            )
        })?
        .with_context(|| format!("connect {endpoint}"))?;
    Ok(from_socket(socket))
}

/// Wrap an established socket (a connection accepted by a listener works too).
pub fn from_socket(socket: Socket) -> Transport {
    let (write, read) = socket.split();
    let write: SharedWrite = Arc::new(Mutex::new(write));
    Transport {
        name: "WebSocket",
        sink: Box::new(WebSocketSink(write.clone())),
        stream: Box::new(WebSocketReader { read, write }),
    }
}

/// Accepts WebSocket clients, one [`Transport`] each.
pub struct Listener {
    inner: tokio::net::TcpListener,
}

impl Listener {
    pub async fn bind(addr: std::net::SocketAddr) -> std::io::Result<Self> {
        Ok(Self {
            inner: tokio::net::TcpListener::bind(addr).await?,
        })
    }

    pub fn local_addr(&self) -> std::io::Result<std::net::SocketAddr> {
        self.inner.local_addr()
    }

    /// Wait for the next client and finish its handshake. A failed handshake is an `Err` the
    /// caller reports before accepting again. A server that keeps accepting while one client
    /// is slow should use [`Listener::accept_client`] and run the handshake on its own task.
    pub async fn accept(&self) -> Result<Transport> {
        self.accept_client().await?.handshake().await
    }

    /// Wait for the next TCP client, without its WebSocket handshake.
    pub async fn accept_client(&self) -> Result<PendingClient> {
        let (stream, _) = self.inner.accept().await.context("accept")?;
        Ok(PendingClient(stream))
    }
}

/// An accepted TCP client whose WebSocket handshake has not run yet.
pub struct PendingClient(TcpStream);

impl PendingClient {
    /// Run the server side of the WebSocket handshake.
    pub async fn handshake(self) -> Result<Transport> {
        let socket = tokio_tungstenite::accept_async(MaybeTlsStream::Plain(self.0))
            .await
            .context("WebSocket handshake")?;
        Ok(from_socket(socket))
    }
}

struct WebSocketSink(SharedWrite);

impl FrameSink for WebSocketSink {
    fn send(&mut self, text: String) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            self.0
                .lock()
                .await
                .send(Message::Text(text.into()))
                .await
                .map_err(|error| format!("WebSocket write failed: {error}"))
        })
    }
}

struct WebSocketReader {
    read: SplitStream<Socket>,
    write: SharedWrite,
}

impl FrameStream for WebSocketReader {
    fn next(&mut self) -> BoxFuture<'_, Result<Option<Inbound>, RpcError>> {
        Box::pin(async move {
            while let Some(message) = self.read.next().await {
                match message {
                    Ok(Message::Text(text)) => return Ok(Some(Inbound::parse(text.as_ref()))),
                    Ok(Message::Close(_)) => return Ok(None),
                    Ok(Message::Ping(data)) => {
                        // Answered off the read path, so a stalled write cannot stop reading.
                        let write = self.write.clone();
                        tokio::spawn(async move {
                            let _ = write.lock().await.send(Message::Pong(data)).await;
                        });
                    }
                    Ok(_) => {}
                    Err(error) => {
                        return Err(RpcError::Transport(format!(
                            "WebSocket read failed: {error}"
                        )));
                    }
                }
            }
            Ok(None)
        })
    }
}

/// Parse one `-H 'Name: value'`. The error never contains the value.
pub fn parse_header(raw: &str) -> Result<(HeaderName, HeaderValue), String> {
    let (name, value) = raw
        .split_once(':')
        .ok_or_else(|| "a header must look like `Name: value`".to_owned())?;
    let name = name.trim();
    let header_name = HeaderName::from_bytes(name.as_bytes())
        .map_err(|_| format!("invalid header name `{name}`"))?;
    let header_value = HeaderValue::from_str(value.trim())
        .map_err(|_| format!("invalid value for header `{name}`"))?;
    Ok((header_name, header_value))
}

/// Read the certificates of a PEM file as DER, for `--cacert`.
pub fn load_cacert(path: &std::path::Path) -> Result<Vec<Vec<u8>>, String> {
    use rustls::pki_types::{CertificateDer, pem::PemObject};
    let mut certificates = Vec::new();
    let iter = CertificateDer::pem_file_iter(path)
        .map_err(|error| format!("read --cacert {}: {error}", path.display()))?;
    for certificate in iter {
        let certificate =
            certificate.map_err(|error| format!("parse --cacert {}: {error}", path.display()))?;
        certificates.push(certificate.as_ref().to_vec());
    }
    if certificates.is_empty() {
        return Err(format!(
            "--cacert {} holds no PEM certificate",
            path.display()
        ));
    }
    Ok(certificates)
}

/// The root store: the native certificates plus `extra` ones. With extra roots an empty native
/// store is fine; without them it is an error, as it has always been.
pub(crate) fn build_root_store(
    native: Vec<rustls::pki_types::CertificateDer<'static>>,
    native_errors: &dyn std::fmt::Debug,
    extra: &[Vec<u8>],
) -> Result<rustls::RootCertStore> {
    if native.is_empty() && extra.is_empty() {
        bail!("no native root CA certificates found (errors: {native_errors:?})");
    }
    let mut roots = rustls::RootCertStore::empty();
    let (added, _) = roots.add_parsable_certificates(native);
    let mut extra_added = 0;
    for certificate in extra {
        roots
            .add(rustls::pki_types::CertificateDer::from(certificate.clone()))
            .context("add --cacert certificate")?;
        extra_added += 1;
    }
    if added == 0 && extra_added == 0 {
        bail!("no usable native root CA certificates found");
    }
    Ok(roots)
}

pub(crate) fn native_tls_connector(extra_roots: &[Vec<u8>]) -> Result<Connector> {
    let certificates = rustls_native_certs::load_native_certs();
    let roots = build_root_store(certificates.certs, &certificates.errors, extra_roots)?;
    // Cargo features are additive. Select ring for this connection explicitly,
    // without relying on or changing the embedding application's global provider.
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .context("configure TLS protocol versions")?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(Connector::Rustls(Arc::new(config)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A throwaway self-signed certificate (no private key is kept anywhere).
    const TEST_CA: &str = "-----BEGIN CERTIFICATE-----
MIICFjCCAbwCCQDSK6w0prx26zAKBggqhkjOPQQDAjAYMRYwFAYDVQQDDA1xbWFj
cC10ZXN0LWNhMCAXDTI2MTIwNDEwNDAyN1oYDzIxMjYxMTEwMTA0MDI3WjAYMRYw
FAYDVQQDDA1xbWFjcC10ZXN0LWNhMIIBSzCCAQMGByqGSM49AgEwgfcCAQEwLAYH
KoZIzj0BAQIhAP////8AAAABAAAAAAAAAAAAAAAA////////////////MFsEIP//
//8AAAABAAAAAAAAAAAAAAAA///////////////8BCBaxjXYqjqT57PrvVV2mIa8
ZR0GsMxTsPY7zjw+J9JgSwMVAMSdNgiG5wSTamZ44ROdJreBn36QBEEEaxfR8uEs
Qkf4vOblY6RA8ncDfYEt6zOg9KE5RdiYwpZP40Li/hp/m47n60p8D54WK84zV2sx
Xs7LtkBoN79R9QIhAP////8AAAAA//////////+85vqtpxeehPO5ysL8YyVRAgEB
A0IABOmMJtSFeVvt/YfkCD+dbWgO9TZsoq3BLxM6vAZgVdQFRJ8vK4abciOc9QV6
VSmwpBMCvyDVMOi4ZZaabyyqeKAwCgYIKoZIzj0EAwIDSAAwRQIgKBlBG3S4ZHZC
gy1e0V9Lb4TwaHqgToRLqshrPdw/E2MCIQDHevQV2pAxw9y2rPYndECG6Y9jCWNa
HrUa617BrD8Y6A==
-----END CERTIFICATE-----
";

    #[test]
    fn cacert_works_without_system_roots() {
        let path = std::env::temp_dir().join(format!("qmacp-cacert-{}.pem", std::process::id()));
        std::fs::write(&path, TEST_CA).unwrap();
        let extra = load_cacert(&path).unwrap();
        assert_eq!(extra.len(), 1);
        // No native certificates at all: an error without --cacert, a store with it.
        let none: Vec<rustls::pki_types::CertificateDer<'static>> = Vec::new();
        assert!(build_root_store(none.clone(), &"no roots", &[]).is_err());
        let store = build_root_store(none, &"no roots", &extra).unwrap();
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn cacert_without_a_certificate_is_rejected() {
        let path = std::env::temp_dir().join(format!("qmacp-empty-{}.pem", std::process::id()));
        std::fs::write(&path, "not a certificate\n").unwrap();
        assert!(load_cacert(&path).is_err());
        assert!(load_cacert(std::path::Path::new("/nonexistent/ca.pem")).is_err());
    }

    #[test]
    fn headers_parse_and_errors_never_show_the_value() {
        let (name, value) = parse_header("X-Api-Key:  abc ").unwrap();
        assert_eq!(name.as_str(), "x-api-key");
        assert_eq!(value.to_str().unwrap(), "abc");
        assert!(parse_header("no colon").is_err());
        assert!(parse_header("bad name: v").is_err());
        let error = parse_header("X-A: s3cret\u{1}").unwrap_err();
        assert!(!error.contains("s3cret"), "{error}");
    }
}
