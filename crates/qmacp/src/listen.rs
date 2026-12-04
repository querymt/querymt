//! The `--listen` value shared by `serve` and `proxy`: `-` or `ws://HOST:PORT[/PATH]`.

use std::net::{IpAddr, SocketAddr};

use crate::error::CliError;

/// Where a stream command accepts its client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Listen {
    /// qmacp's own stdin and stdout.
    Stdio,
    /// WebSocket clients on a TCP address.
    WebSocket { addr: SocketAddr, path: String },
}

impl Listen {
    /// Parse and check the `--listen-public` rule: a non-loopback address needs the flag.
    pub fn parse(value: &str, listen_public: bool) -> Result<Self, CliError> {
        let value = value.trim();
        if value == "-" {
            return Ok(Self::Stdio);
        }
        let rest = value
            .strip_prefix("ws://")
            .ok_or_else(|| CliError::Usage("--listen takes `-` or ws://HOST:PORT[/PATH]".into()))?;
        let (authority, path) = match rest.find('/') {
            Some(index) => (&rest[..index], &rest[index..]),
            None => (rest, "/"),
        };
        let authority = if let Some(port) = authority.strip_prefix("localhost:") {
            format!("127.0.0.1:{port}")
        } else {
            authority.to_owned()
        };
        let addr: SocketAddr = authority.parse().map_err(|_| {
            CliError::Usage("--listen address must be IP:PORT, for example ws://127.0.0.1:0".into())
        })?;
        if !is_loopback(addr.ip()) && !listen_public {
            return Err(CliError::Usage(
                "listening on a non-loopback address exposes the agent without authentication; \
                 pass --listen-public to allow it"
                    .into(),
            ));
        }
        Ok(Self::WebSocket {
            addr,
            path: path.to_owned(),
        })
    }
}

fn is_loopback(ip: IpAddr) -> bool {
    ip.is_loopback()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listen_accepts_stdio_and_loopback_websocket_addresses() {
        assert_eq!(Listen::parse("-", false).unwrap(), Listen::Stdio);
        assert_eq!(
            Listen::parse("ws://127.0.0.1:0/acp", false).unwrap(),
            Listen::WebSocket {
                addr: "127.0.0.1:0".parse().unwrap(),
                path: "/acp".into()
            }
        );
        assert!(matches!(
            Listen::parse("ws://localhost:9000", false).unwrap(),
            Listen::WebSocket { path, .. } if path == "/"
        ));
    }

    #[test]
    fn public_listener_requires_an_explicit_flag() {
        assert!(Listen::parse("ws://0.0.0.0:9000/acp", false).is_err());
        assert!(Listen::parse("ws://0.0.0.0:9000/acp", true).is_ok());
        assert!(Listen::parse("http://127.0.0.1:1", true).is_err());
        assert!(Listen::parse("ws://nohost:1", true).is_err());
    }
}
