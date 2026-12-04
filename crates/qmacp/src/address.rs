//! Where the agent is: one address syntax and a fixed resolution order.
//!
//! Resolution order (`qmacp-transports`): the `--agent`, `--url` or `--spawn` flag (at most one),
//! then `QMACP_AGENT`, then the config file's `default_agent`, then the shorthand `127.0.0.1`.

use crate::argv;
use crate::error::CliError;
use crate::url::{self, DEFAULT_HOST};

/// An agent to talk to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentAddress {
    /// A WebSocket URL, validated and kept exactly as written (the shorthand is expanded).
    WebSocket {
        url: String,
        /// Whether it was written as `HOST[:PORT][/PATH]`.
        shorthand: bool,
    },
    /// A program to start, speaking newline-delimited JSON-RPC on its stdin and stdout.
    Stdio { program: String, args: Vec<String> },
    /// `@NAME`: an entry of the config file, resolved by the caller.
    Named(String),
}

impl AgentAddress {
    /// Parse one address in any of the four forms.
    pub fn parse(value: &str, allow_insecure: bool) -> Result<Self, CliError> {
        let value = value.trim();
        if let Some(name) = value.strip_prefix('@') {
            if name.is_empty() {
                return Err(CliError::Usage("agent name after @ is empty".into()));
            }
            return Ok(Self::Named(name.to_owned()));
        }
        if let Some(command) = value.strip_prefix("stdio:") {
            let mut words = argv::split(command)
                .map_err(|error| CliError::Usage(format!("invalid stdio address: {error}")))?;
            if words.is_empty() {
                return Err(CliError::Usage(
                    "stdio address needs a program: stdio:PROGRAM ARGS".into(),
                ));
            }
            let program = words.remove(0);
            return Ok(Self::Stdio {
                program,
                args: words,
            });
        }
        let shorthand = !url::is_full_url(value);
        let url = url::normalize_acp_ws_url(value, allow_insecure)
            .map_err(|error| CliError::Usage(error.to_string()))?;
        Ok(Self::WebSocket { url, shorthand })
    }

    /// The text for logs and errors: the endpoint without credentials or query for WebSocket,
    /// and `stdio:PROGRAM` without its arguments for a child process.
    pub fn label(&self) -> String {
        match self {
            Self::WebSocket { url, .. } => {
                url::safe_endpoint_label(url).unwrap_or_else(|_| "websocket".into())
            }
            Self::Stdio { program, .. } => format!("stdio:{program}"),
            Self::Named(name) => format!("@{name}"),
        }
    }
}

/// The address-bearing inputs of one invocation.
#[derive(Clone, Copy, Debug, Default)]
pub struct AddressInputs<'a> {
    /// `-a/--agent`.
    pub agent: Option<&'a str>,
    /// `--url`.
    pub url: Option<&'a str>,
    /// `--spawn`.
    pub spawn: Option<&'a str>,
    /// `QMACP_AGENT`.
    pub env: Option<&'a str>,
    /// `default_agent` of the config file (a bare name, no `@`).
    pub default_agent: Option<&'a str>,
}

/// The address an invocation resolves to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedAddress {
    pub address: AgentAddress,
    /// True when nothing named an address and the built-in `127.0.0.1` shorthand was used.
    pub is_default: bool,
}

/// Apply the resolution order. More than one of `--agent`, `--url` and `--spawn` is a usage
/// error, as is a `--url` that is not a WebSocket address.
pub fn resolve(
    inputs: AddressInputs<'_>,
    allow_insecure: bool,
) -> Result<ResolvedAddress, CliError> {
    let flags = [inputs.agent, inputs.url, inputs.spawn]
        .iter()
        .filter(|flag| flag.is_some())
        .count();
    if flags > 1 {
        return Err(CliError::Usage(
            "pass only one of --agent, --url and --spawn".into(),
        ));
    }
    let known = |address: AgentAddress, is_default| ResolvedAddress {
        address,
        is_default,
    };
    if let Some(value) = inputs.agent {
        return Ok(known(AgentAddress::parse(value, allow_insecure)?, false));
    }
    if let Some(value) = inputs.url {
        return match AgentAddress::parse(value, allow_insecure)? {
            address @ AgentAddress::WebSocket { .. } => Ok(known(address, false)),
            _ => Err(CliError::Usage(
                "--url takes a WebSocket address; use --agent for stdio: or @NAME".into(),
            )),
        };
    }
    if let Some(value) = inputs.spawn {
        return Ok(known(
            AgentAddress::parse(&format!("stdio:{value}"), allow_insecure)?,
            false,
        ));
    }
    if let Some(value) = inputs.env.filter(|value| !value.trim().is_empty()) {
        return Ok(known(AgentAddress::parse(value, allow_insecure)?, false));
    }
    if let Some(name) = inputs.default_agent {
        return Ok(known(AgentAddress::Named(name.to_owned()), false));
    }
    Ok(known(
        AgentAddress::parse(DEFAULT_HOST, allow_insecure)?,
        true,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve_one(inputs: AddressInputs<'_>) -> Result<ResolvedAddress, CliError> {
        resolve(inputs, false)
    }

    #[test]
    fn default_address_is_the_local_querymt_server() {
        let resolved = resolve_one(AddressInputs::default()).unwrap();
        assert!(resolved.is_default);
        assert_eq!(
            resolved.address,
            AgentAddress::WebSocket {
                url: "ws://127.0.0.1:3030/acp/ws".into(),
                shorthand: true
            }
        );
    }

    #[test]
    fn flag_beats_environment_beats_default_agent() {
        let both = AddressInputs {
            agent: Some("stdio:mock --stdio"),
            env: Some("ws://127.0.0.1:1/"),
            default_agent: Some("lab"),
            ..Default::default()
        };
        assert_eq!(
            resolve_one(both).unwrap().address,
            AgentAddress::Stdio {
                program: "mock".into(),
                args: vec!["--stdio".into()]
            }
        );
        let env = AddressInputs {
            env: Some("ws://127.0.0.1:1/"),
            default_agent: Some("lab"),
            ..Default::default()
        };
        assert_eq!(
            resolve_one(env).unwrap().address,
            AgentAddress::WebSocket {
                url: "ws://127.0.0.1:1/".into(),
                shorthand: false
            }
        );
        let named = AddressInputs {
            default_agent: Some("lab"),
            ..Default::default()
        };
        assert_eq!(
            resolve_one(named).unwrap().address,
            AgentAddress::Named("lab".into())
        );
    }

    #[test]
    fn spawn_equals_a_stdio_agent_and_excludes_the_other_flags() {
        let spawn = AddressInputs {
            spawn: Some("mock-agent --stdio 'a b'"),
            ..Default::default()
        };
        assert_eq!(
            resolve_one(spawn).unwrap().address,
            AgentAddress::Stdio {
                program: "mock-agent".into(),
                args: vec!["--stdio".into(), "a b".into()]
            }
        );
        let both = AddressInputs {
            spawn: Some("x"),
            url: Some("127.0.0.1"),
            ..Default::default()
        };
        assert!(matches!(resolve_one(both), Err(CliError::Usage(_))));
    }

    #[test]
    fn url_flag_rejects_non_websocket_addresses() {
        for value in ["stdio:x", "@lab"] {
            let inputs = AddressInputs {
                url: Some(value),
                ..Default::default()
            };
            assert!(matches!(resolve_one(inputs), Err(CliError::Usage(_))));
        }
    }

    #[test]
    fn unknown_scheme_is_rejected() {
        assert!(AgentAddress::parse("http://127.0.0.1:3030/", false).is_err());
        assert!(AgentAddress::parse("stdio:", false).is_err());
        assert!(AgentAddress::parse("stdio:'open", false).is_err());
    }

    #[test]
    fn labels_never_show_stdio_arguments_or_url_secrets() {
        let stdio = AgentAddress::parse("stdio:agent --token=secret", false).unwrap();
        assert_eq!(stdio.label(), "stdio:agent");
        let ws = AgentAddress::parse("wss://u:secret@h.example:9/p?t=secret", false).unwrap();
        assert_eq!(ws.label(), "wss://h.example:9/p");
    }
}
