//! `--permission ask`: a responder for `session/request_permission` that asks a person on the
//! terminal (D5). The terminal is opened once, before connecting, so a missing terminal is a
//! usage error with nothing sent.

use std::io::{BufRead, Write};
use std::sync::{Arc, Mutex};

use agent_client_protocol::{JsonRpcMessage, JsonRpcResponse, v1::schema as acp};
use futures_util::future::BoxFuture;
use serde_json::Value;

use qmacp::error::CliError;
use qmacp::policy;
use qmacp::rpc::{Answer, Answered, Responder};

struct Terminal {
    reader: Box<dyn BufRead + Send>,
    writer: Box<dyn Write + Send>,
}

/// Asks on a reader and writer. The mutex serializes prompts, so two requests never interleave
/// on screen.
pub struct AskResponder {
    terminal: Arc<Mutex<Terminal>>,
}

impl AskResponder {
    /// Open the controlling terminal (`/dev/tty`, or `CONIN$` and `CONOUT$` on Windows).
    pub fn open_terminal() -> Result<Self, CliError> {
        let no_terminal = |error: std::io::Error| {
            CliError::Usage(format!(
                "--permission ask needs a terminal, and none could be opened: {error}"
            ))
        };
        #[cfg(unix)]
        let (input, output) = {
            let input = std::fs::OpenOptions::new()
                .read(true)
                .open("/dev/tty")
                .map_err(no_terminal)?;
            let output = std::fs::OpenOptions::new()
                .write(true)
                .open("/dev/tty")
                .map_err(no_terminal)?;
            (input, output)
        };
        #[cfg(windows)]
        let (input, output) = {
            let input = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open("CONIN$")
                .map_err(no_terminal)?;
            let output = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open("CONOUT$")
                .map_err(no_terminal)?;
            (input, output)
        };
        Ok(Self::with_io(
            Box::new(std::io::BufReader::new(input)),
            Box::new(output),
        ))
    }

    /// Ask over any reader and writer (the tests use in-memory ones).
    pub fn with_io(reader: Box<dyn BufRead + Send>, writer: Box<dyn Write + Send>) -> Self {
        Self {
            terminal: Arc::new(Mutex::new(Terminal { reader, writer })),
        }
    }
}

/// What the person chose.
enum Choice {
    Option(usize),
    Cancel,
}

/// Agent-supplied text as one line: control characters (newlines, escape sequences) are shown
/// escaped, so an option name cannot draw extra lines or fake another choice.
fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() {
                c.escape_default().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// Show the request and its options. Fails when the terminal cannot be written, so nothing is
/// chosen on an answer to choices the person may not have seen.
fn show(terminal: &mut Terminal, request: &acp::RequestPermissionRequest) -> std::io::Result<()> {
    let title = request
        .tool_call
        .fields
        .title
        .clone()
        .unwrap_or_else(|| request.tool_call.tool_call_id.to_string());
    writeln!(
        terminal.writer,
        "\nPermission requested in session {}: {}",
        one_line(&request.session_id.to_string()),
        one_line(&title)
    )?;
    for (index, option) in request.options.iter().enumerate() {
        writeln!(
            terminal.writer,
            "  {}) {} ({})",
            index + 1,
            one_line(&option.name),
            one_line(&option.option_id.to_string())
        )?;
    }
    Ok(())
}

fn prompt(terminal: &mut Terminal, request: &acp::RequestPermissionRequest) -> Choice {
    if show(terminal, request).is_err() {
        return Choice::Cancel;
    }
    loop {
        let shown = write!(
            terminal.writer,
            "Choose 1-{}, empty to cancel: ",
            request.options.len()
        )
        .and_then(|()| terminal.writer.flush());
        if shown.is_err() {
            return Choice::Cancel;
        }
        let mut line = String::new();
        match terminal.reader.read_line(&mut line) {
            // End of input cancels, like an empty answer.
            Ok(0) | Err(_) => return Choice::Cancel,
            Ok(_) => {}
        }
        let answer = line.trim();
        if answer.is_empty() {
            return Choice::Cancel;
        }
        match answer.parse::<usize>() {
            Ok(number) if (1..=request.options.len()).contains(&number) => {
                return Choice::Option(number - 1);
            }
            _ => {
                let _ = writeln!(terminal.writer, "Not an option: {}", one_line(answer));
            }
        }
    }
}

impl Responder for AskResponder {
    fn matches(&self, method: &str) -> bool {
        acp::RequestPermissionRequest::matches_method(method)
    }

    fn answer<'a>(&'a self, frame: &'a Value) -> BoxFuture<'a, Answered> {
        Box::pin(async move {
            let method = frame["method"].as_str().unwrap_or_default();
            let params = frame.get("params").cloned().unwrap_or(Value::Null);
            let request = match acp::RequestPermissionRequest::parse_message(method, &params) {
                Ok(request) => request,
                Err(error) => {
                    return Answer::Error {
                        code: -32602,
                        message: format!("invalid params: {error}"),
                        data: None,
                    }
                    .into();
                }
            };
            let terminal = self.terminal.clone();
            let method = method.to_owned();
            // A person answers on a blocking read; the reader task must not wait for it.
            let outcome = tokio::task::spawn_blocking(move || {
                let mut terminal = terminal.lock().unwrap_or_else(|e| e.into_inner());
                let (response, event) = match prompt(&mut terminal, &request) {
                    Choice::Option(index) => {
                        policy::permission_selected(&request, &request.options[index])
                    }
                    Choice::Cancel => policy::permission_cancelled(&request),
                };
                response.into_json(&method).map(|result| (result, event))
            })
            .await;
            match outcome {
                Ok(Ok((result, event))) => Answered {
                    answer: Answer::Result(result),
                    event: Some(event),
                },
                Ok(Err(error)) => Answer::Error {
                    code: -32603,
                    message: format!("internal error: {error}"),
                    data: None,
                }
                .into(),
                Err(error) => Answer::Error {
                    code: -32603,
                    message: format!("internal error: {error}"),
                    data: None,
                }
                .into(),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A writer the test can read back.
    #[derive(Clone, Default)]
    struct Shared(Arc<Mutex<Vec<u8>>>);

    impl Write for Shared {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn frame() -> Value {
        json!({
            "jsonrpc": "2.0", "id": 3, "method": "session/request_permission",
            "params": {
                "sessionId": "s1",
                "toolCall": {"toolCallId": "t1", "title": "Run tests"},
                "options": [
                    {"optionId": "no", "name": "Reject", "kind": "reject_once"},
                    {"optionId": "yes", "name": "Allow", "kind": "allow_once"},
                ],
            },
        })
    }

    fn responder(input: &str) -> (AskResponder, Shared) {
        let screen = Shared::default();
        let reader = std::io::Cursor::new(input.as_bytes().to_vec());
        (
            AskResponder::with_io(Box::new(reader), Box::new(screen.clone())),
            screen,
        )
    }

    #[tokio::test]
    async fn ask_selects_the_chosen_option() {
        // A bad answer is asked again.
        let (ask, screen) = responder("9\n2\n");
        let answered = ask.answer(&frame()).await;
        assert_eq!(
            answered.answer,
            Answer::Result(json!({"outcome": {"outcome": "selected", "optionId": "yes"}}))
        );
        let event = answered.event.unwrap();
        assert_eq!(event["type"], "permission");
        assert_eq!(event["optionId"], "yes");
        assert_eq!(event["kind"], "allowOnce");
        let screen = String::from_utf8(screen.0.lock().unwrap().clone()).unwrap();
        assert!(screen.contains("Run tests") && screen.contains("2) Allow"));
        assert!(screen.contains("Not an option: 9"));
    }

    #[tokio::test]
    async fn ask_treats_an_empty_answer_as_cancel() {
        for input in ["\n", ""] {
            let (ask, _) = responder(input);
            let answered = ask.answer(&frame()).await;
            assert_eq!(
                answered.answer,
                Answer::Result(json!({"outcome": {"outcome": "cancelled"}}))
            );
            let event = answered.event.unwrap();
            assert_eq!(event["cancelled"], true);
            assert_eq!(event["sessionId"], "s1");
        }
    }

    #[tokio::test]
    async fn ask_answers_malformed_params_with_invalid_params() {
        let (ask, _) = responder("1\n");
        let mut bad = frame();
        bad["params"] = json!({"sessionId": 1});
        match ask.answer(&bad).await.answer {
            Answer::Error { code, .. } => assert_eq!(code, -32602),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn ask_shows_agent_text_on_one_line() {
        let (ask, screen) = responder("\n");
        let mut tricky = frame();
        tricky["params"]["options"][0]["name"] = json!("Reject\n  2) Allow\u{1b}[2K");
        ask.answer(&tricky).await;
        let screen = String::from_utf8(screen.0.lock().unwrap().clone()).unwrap();
        assert!(
            screen.contains("1) Reject\\n  2) Allow\\u{1b}[2K (no)"),
            "{screen}"
        );
        assert_eq!(screen.matches("\n  2) ").count(), 1, "{screen}");
    }

    #[tokio::test]
    async fn ask_cancels_when_the_prompt_cannot_be_shown() {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("gone"))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Err(std::io::Error::other("gone"))
            }
        }
        let reader = std::io::Cursor::new(b"2\n".to_vec());
        let ask = AskResponder::with_io(Box::new(reader), Box::new(Broken));
        assert_eq!(
            ask.answer(&frame()).await.answer,
            Answer::Result(json!({"outcome": {"outcome": "cancelled"}}))
        );
    }
}
