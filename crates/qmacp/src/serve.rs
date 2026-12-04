//! `qmacp serve`: a scripted mock ACP agent, used as the fixture for client tests.
//!
//! The script is TOML with `version = 1`, an optional `initialize` table (the initialize result)
//! and `[[rule]]` tables, evaluated by the shared [`crate::rules`] module. The first rule, in file
//! order, whose method pattern and `match` table fit a message handles it.

use std::collections::VecDeque;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::error::CliError;
use crate::rules::{self, Pattern};
use crate::transport::{Inbound, Transport};

/// How long a rule waits for the client's answer to a request it sent.
const REQUEST_WAIT: Duration = Duration::from_secs(10);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawScript {
    version: i64,
    initialize: Option<Value>,
    #[serde(default)]
    rule: Vec<RawRule>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRule {
    method: String,
    #[serde(default, rename = "match")]
    match_: Map<String, Value>,
    result: Option<Value>,
    error: Option<RawError>,
    no_reply: Option<bool>,
    close: Option<bool>,
    exit: Option<i64>,
    #[serde(default)]
    delay_ms: i64,
    #[serde(default)]
    raw: Vec<String>,
    #[serde(default)]
    notifications: Vec<Value>,
    #[serde(default)]
    requests: Vec<RawRequest>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawError {
    code: i64,
    message: String,
    data: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRequest {
    method: String,
    #[serde(default)]
    params: Option<Value>,
}

/// What a rule does with the message once its side effects ran.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Result(Value),
    Error {
        code: i64,
        message: String,
        data: Option<Value>,
    },
    NoReply,
    Close,
    Exit(u8),
}

/// A request a rule sends to the client.
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptRequest {
    pub method: String,
    pub params: Value,
}

/// One validated rule.
#[derive(Debug, Clone)]
pub struct Rule {
    pub pattern: Pattern,
    pub match_table: Map<String, Value>,
    pub outcome: Outcome,
    pub delay: Duration,
    pub raw: Vec<String>,
    pub notifications: Vec<Value>,
    pub requests: Vec<ScriptRequest>,
}

/// A validated script.
#[derive(Debug, Clone)]
pub struct Script {
    pub initialize: Value,
    pub rules: Vec<Rule>,
}

impl Script {
    /// Parse and validate a script. Every problem is a usage error naming `origin`.
    pub fn parse(text: &str, origin: &str) -> Result<Self, CliError> {
        let fail = |message: String| CliError::Usage(format!("{origin}: {message}"));
        let raw: RawScript = toml::from_str(text).map_err(|error| fail(error.to_string()))?;
        if raw.version != 1 {
            return Err(fail(format!(
                "unsupported script version {} (expected 1)",
                raw.version
            )));
        }
        let initialize = match raw.initialize {
            Some(value) if value.is_object() => value,
            Some(_) => return Err(fail("`initialize` must be a table".into())),
            None => default_initialize(),
        };
        let mut rules = Vec::new();
        for (index, rule) in raw.rule.into_iter().enumerate() {
            let name = format!("rule[{index}] ({})", rule.method);
            rules.push(validate_rule(rule).map_err(|message| fail(format!("{name}: {message}")))?);
        }
        Ok(Self { initialize, rules })
    }

    fn find(&self, method: &str, params: &Value) -> Option<&Rule> {
        self.rules.iter().find(|rule| {
            rule.pattern.matches(method) && rules::match_fits(&rule.match_table, params)
        })
    }
}

fn default_initialize() -> Value {
    json!({
        "protocolVersion": 1,
        "agentCapabilities": {},
        "agentInfo": {"name": "qmacp-serve", "version": env!("CARGO_PKG_VERSION")},
    })
}

fn validate_rule(rule: RawRule) -> Result<Rule, String> {
    let pattern = Pattern::parse(&rule.method)?;
    let mut outcomes = Vec::new();
    if let Some(result) = rule.result {
        outcomes.push(Outcome::Result(result));
    }
    if let Some(error) = rule.error {
        outcomes.push(Outcome::Error {
            code: error.code,
            message: error.message,
            data: error.data,
        });
    }
    match rule.no_reply {
        Some(true) => outcomes.push(Outcome::NoReply),
        Some(false) => return Err("`no_reply` must be true when present".into()),
        None => {}
    }
    match rule.close {
        Some(true) => outcomes.push(Outcome::Close),
        Some(false) => return Err("`close` must be true when present".into()),
        None => {}
    }
    if let Some(code) = rule.exit {
        let code = u8::try_from(code).map_err(|_| "`exit` must be an integer 0-255".to_owned())?;
        outcomes.push(Outcome::Exit(code));
    }
    if outcomes.len() != 1 {
        return Err(format!(
            "a rule needs exactly one of result, error, no_reply, close, exit (found {})",
            outcomes.len()
        ));
    }
    if !(0..=600_000).contains(&rule.delay_ms) {
        return Err("`delay_ms` must be an integer 0-600000".into());
    }
    for frame in &rule.notifications {
        if !frame.is_object() {
            return Err("`notifications` entries must be tables".into());
        }
    }
    let requests = rule
        .requests
        .into_iter()
        .map(|request| ScriptRequest {
            method: request.method,
            params: request.params.unwrap_or_else(|| json!({})),
        })
        .collect();
    Ok(Rule {
        pattern,
        match_table: rule.match_,
        outcome: outcomes.remove(0),
        delay: Duration::from_millis(rule.delay_ms as u64),
        raw: rule.raw,
        notifications: rule.notifications,
        requests,
    })
}

/// How one connection ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionEnd {
    /// The client closed, or a `close` rule dropped the connection.
    Closed,
    /// An `exit` rule: end the whole process with this status.
    Exit(u8),
}

/// Serve one connection until it ends. `n` numbers the requests the script sends (`serve-N`).
pub async fn serve_connection(script: &Script, transport: Transport) -> ConnectionEnd {
    let Transport {
        mut sink,
        mut stream,
        ..
    } = transport;
    // Frames read while a rule waited for an answer, handled afterwards in order.
    let mut queued: VecDeque<Value> = VecDeque::new();
    let mut next_request = 1u64;
    loop {
        let frame = match queued.pop_front() {
            Some(frame) => frame,
            None => match stream.next().await {
                Ok(Some(Inbound::Frame { value: frame, .. })) => frame,
                // Unparseable text is not a message; ignore it.
                Ok(Some(Inbound::Raw { .. })) => continue,
                Ok(None) | Err(_) => return ConnectionEnd::Closed,
            },
        };
        let Some(method) = frame.get("method").and_then(Value::as_str) else {
            continue; // A response nobody is waiting for.
        };
        let id = frame.get("id").cloned();
        let params = frame.get("params").cloned().unwrap_or(Value::Null);
        let rule = script.find(method, &params);
        let Some(rule) = rule else {
            let Some(id) = id else { continue };
            let reply = if method == "initialize" {
                json!({"jsonrpc": "2.0", "id": id, "result": script.initialize})
            } else {
                crate::rpc::error_reply(id, -32601, format!("method not found: {method}"))
            };
            if sink.send(reply.to_string()).await.is_err() {
                return ConnectionEnd::Closed;
            }
            continue;
        };
        let substitution_id = id.clone().unwrap_or(Value::Null);
        if !rule.delay.is_zero() {
            tokio::time::sleep(rule.delay).await;
        }
        for line in &rule.raw {
            if sink.send(line.clone()).await.is_err() {
                return ConnectionEnd::Closed;
            }
        }
        for notification in &rule.notifications {
            let body = rules::substitute(notification, &params, &substitution_id);
            let mut body = body;
            if let Value::Object(map) = &mut body {
                map.entry("jsonrpc").or_insert_with(|| json!("2.0"));
            }
            if sink.send(body.to_string()).await.is_err() {
                return ConnectionEnd::Closed;
            }
        }
        for request in &rule.requests {
            let request_id = format!("serve-{next_request}");
            next_request += 1;
            let body = json!({
                "jsonrpc": "2.0",
                "id": request_id,
                "method": request.method,
                "params": rules::substitute(&request.params, &params, &substitution_id),
            });
            if sink.send(body.to_string()).await.is_err() {
                return ConnectionEnd::Closed;
            }
            let wait = async {
                loop {
                    match stream.next().await {
                        Ok(Some(Inbound::Frame { value: frame, .. })) => {
                            if frame.get("method").is_none()
                                && frame.get("id") == Some(&json!(request_id))
                            {
                                return true;
                            }
                            queued.push_back(frame);
                        }
                        Ok(Some(Inbound::Raw { .. })) => {}
                        Ok(None) | Err(_) => return false,
                    }
                }
            };
            match tokio::time::timeout(REQUEST_WAIT, wait).await {
                Ok(true) | Err(_) => {}
                Ok(false) => return ConnectionEnd::Closed,
            }
        }
        match &rule.outcome {
            Outcome::Result(result) => {
                if let Some(id) = id {
                    let reply = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": rules::substitute(result, &params, &substitution_id),
                    });
                    if sink.send(reply.to_string()).await.is_err() {
                        return ConnectionEnd::Closed;
                    }
                }
            }
            Outcome::Error {
                code,
                message,
                data,
            } => {
                if let Some(id) = id {
                    let mut reply = crate::rpc::error_reply(id, *code, message.clone());
                    if let Some(data) = data {
                        reply["error"]["data"] = rules::substitute(data, &params, &substitution_id);
                    }
                    if sink.send(reply.to_string()).await.is_err() {
                        return ConnectionEnd::Closed;
                    }
                }
            }
            Outcome::NoReply => {}
            Outcome::Close => return ConnectionEnd::Closed,
            Outcome::Exit(code) => return ConnectionEnd::Exit(*code),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Script, CliError> {
        Script::parse(text, "script.toml")
    }

    fn message(error: CliError) -> String {
        error.to_string()
    }

    #[test]
    fn minimal_script_gets_the_default_initialize_result() {
        let script = parse("version = 1\n").unwrap();
        assert_eq!(script.initialize["protocolVersion"], 1);
        assert_eq!(script.initialize["agentInfo"]["name"], "qmacp-serve");
        assert!(script.rules.is_empty());
    }

    #[test]
    fn version_is_required_and_must_be_one() {
        assert!(parse("").is_err());
        assert!(message(parse("version = 2\n").unwrap_err()).contains("version 2"));
        assert!(parse("version = \"1\"\n").is_err());
    }

    #[test]
    fn unknown_keys_and_wrong_types_are_rejected() {
        assert!(parse("version = 1\nnope = 1\n").is_err());
        assert!(parse("version = 1\n[[rule]]\nmethod = \"a\"\nresult = 1\nnope = 1\n").is_err());
        assert!(parse("version = 1\n[[rule]]\nmethod = 3\nresult = 1\n").is_err());
        assert!(parse("version = 1\ninitialize = 3\n").is_err());
        assert!(
            parse("version = 1\n[[rule]]\nmethod = \"a\"\nerror = {code = 1, message = \"m\", x = 1}\n")
                .is_err()
        );
    }

    #[test]
    fn a_rule_has_exactly_one_outcome() {
        let both = "version = 1\n[[rule]]\nmethod = \"a\"\nresult = 1\nerror = {code = 1, message = \"m\"}\n";
        assert!(message(parse(both).unwrap_err()).contains("exactly one"));
        assert!(parse("version = 1\n[[rule]]\nmethod = \"a\"\n").is_err());
        for outcome in [
            "result = {a = 1}",
            "error = {code = -32000, message = \"m\", data = {k = 1}}",
            "no_reply = true",
            "close = true",
            "exit = 255",
        ] {
            let text = format!("version = 1\n[[rule]]\nmethod = \"a\"\n{outcome}\n");
            assert!(parse(&text).is_ok(), "{outcome}");
        }
        for outcome in [
            "no_reply = false",
            "close = false",
            "exit = 256",
            "exit = -1",
        ] {
            let text = format!("version = 1\n[[rule]]\nmethod = \"a\"\n{outcome}\n");
            assert!(parse(&text).is_err(), "{outcome}");
        }
    }

    #[test]
    fn delay_and_method_patterns_are_checked() {
        let base = "version = 1\n[[rule]]\nmethod = \"a\"\nresult = 1\n";
        assert!(parse(&format!("{base}delay_ms = 600000\n")).is_ok());
        assert!(parse(&format!("{base}delay_ms = 600001\n")).is_err());
        assert!(parse(&format!("{base}delay_ms = -1\n")).is_err());
        assert!(parse("version = 1\n[[rule]]\nmethod = \"a*b\"\nresult = 1\n").is_err());
        assert!(parse("version = 1\n[[rule]]\nmethod = \"\"\nresult = 1\n").is_err());
    }

    #[test]
    fn side_effect_keys_default_to_empty_and_take_their_values() {
        let script = parse(
            "version = 1\n[[rule]]\nmethod = \"a\"\nresult = 1\nraw = [\"x\"]\n\
             notifications = [{method = \"n\"}]\nrequests = [{method = \"r\"}]\n\
             [rule.match]\n\"/sessionId\" = \"s\"\n",
        )
        .unwrap();
        let rule = &script.rules[0];
        assert_eq!(rule.raw, ["x"]);
        assert_eq!(rule.notifications.len(), 1);
        assert_eq!(rule.requests[0].params, json!({}));
        assert_eq!(rule.match_table["/sessionId"], "s");
        let plain = parse("version = 1\n[[rule]]\nmethod = \"a\"\nresult = 1\n").unwrap();
        assert!(plain.rules[0].raw.is_empty() && plain.rules[0].notifications.is_empty());
        assert!(plain.rules[0].delay.is_zero() && plain.rules[0].match_table.is_empty());
        assert!(parse("version = 1\n[[rule]]\nmethod = \"a\"\nresult = 1\nraw = [1]\n").is_err());
    }
}
