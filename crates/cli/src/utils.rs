use colored::*;
use log::{Level, log_enabled};
use querymt::ToolCall;
use querymt::chat::{ChatMessage, MediaKind, MediaPart, MediaSource};
use querymt::{plugin::LLMProviderFactory, provider_config::ProviderConfigBuilder};
use querymt_provider_common::audio_file_mime;
use rustyline::{Config, Editor, error::ReadlineError};
use serde_json::Value;
use std::io::{Write, stdout};

use crate::secret_store::SecretStore;

#[derive(Clone, Debug)]
enum ToolAction {
    Accept,
    Deny,
    DenyWithReason,
}

impl ToolAction {
    fn from_key(key: char) -> Option<Self> {
        match key {
            'y' => Some(ToolAction::Accept),
            'n' => Some(ToolAction::Deny),
            'r' => Some(ToolAction::DenyWithReason),
            _ => None,
        }
    }
}

fn display_colored_prompt() -> String {
    format!(
        "{} {} {} {}",
        "??".bright_green(),
        "[y]es".bright_green().bold(),
        "[n]o".bright_red().bold(),
        "[r]eason of denial".bright_yellow().bold(),
    )
}

/// Get the API key for a provider.
///
/// Attempts to retrieve the API key in the following order:
/// 1. OAuth access token from the keyring (if valid/not expired)
/// 2. API key stored for this provider
/// 3. Environment variable, if allowed for this provider
pub async fn get_provider_api_key(
    provider_name: &str,
    factory: &dyn LLMProviderFactory,
    cfg: &ProviderConfigBuilder,
) -> Option<String> {
    let ambient = cfg.allows_ambient_auth(provider_name, factory);
    let api_key_name = cfg.stored_api_key_name(provider_name, factory);
    if !ambient && api_key_name.is_none() {
        return None;
    }
    let store = SecretStore::new_async().await.ok()?;
    let provider_name = provider_name.to_owned();
    store
        .run(move |store| {
            Ok(ambient
                .then(|| store.get_valid_access_token(&provider_name))
                .flatten()
                .or_else(|| {
                    let name = api_key_name?;
                    store
                        .get(&name)
                        .or_else(|| ambient.then(|| std::env::var(name).ok()).flatten())
                }))
        })
        .await
        .ok()
        .flatten()
}

/// parse raw `key=val` into `(String, Value)`
pub fn parse_kv(s: &str) -> Result<(String, Value), String> {
    let (key, raw) = s
        .split_once('=')
        .ok_or_else(|| format!("custom-option must be KEY=VALUE, got `{}`", s))?;
    match serde_json::from_str::<Value>(raw) {
        Ok(v) => Ok((key.to_string(), v)),
        Err(_) => Ok((key.to_string(), Value::String(raw.to_string()))),
    }
}

/// Detects an image or audio file from its leading bytes: its media kind and MIME type.
///
/// Images: jpeg, png, gif, webp. Audio: wav, mp3, flac, the formats llama.cpp's mtmd
/// helper decodes, by the rules the llama_cpp provider checks them with
/// ([`audio_file_mime`]): text that only starts like an mp3 stays text.
pub fn detect_media(data: &[u8]) -> Option<(MediaKind, &'static str)> {
    let riff = |form: &[u8]| data.len() >= 12 && data.starts_with(b"RIFF") && &data[8..12] == form;
    if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some((MediaKind::Image, "image/jpeg"))
    } else if data.starts_with(&[0x89, 0x50, 0x4E, 0x47]) {
        Some((MediaKind::Image, "image/png"))
    } else if data.starts_with(&[0x47, 0x49, 0x46]) {
        Some((MediaKind::Image, "image/gif"))
    } else if riff(b"WEBP") {
        Some((MediaKind::Image, "image/webp"))
    } else {
        audio_file_mime(data).map(|mime| (MediaKind::Audio, mime))
    }
}

/// Processes input data and creates appropriate chat messages
pub fn process_input(input: &[u8], prompt: String) -> Vec<ChatMessage> {
    let mut messages = Vec::new();
    if let Some((kind, mime)) = detect_media(input) {
        messages.push(ChatMessage::user().text(prompt).build());
        let media = MediaPart::new(
            kind,
            Some(mime.parse().expect("detected MIME is valid")),
            MediaSource::Inline {
                data: input.to_vec(),
            },
        )
        .expect("typed inline media satisfies media invariants");
        messages.push(ChatMessage::user().attachment(media).build());
    } else if !input.is_empty() {
        let input_str = String::from_utf8_lossy(input);
        messages.push(
            ChatMessage::user()
                .text(format!("{}\n\n{}", prompt, input_str))
                .build(),
        );
    } else {
        messages.push(ChatMessage::user().text(prompt).build());
    }
    messages
}

/// Prints a separator line
pub fn print_separator() {
    println!("{}", "─".repeat(50).bright_black());
}

/// Check if a JSON value is considered empty
fn is_empty_value(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Null => true,
        serde_json::Value::String(s) => s.is_empty(),
        serde_json::Value::Array(arr) => arr.is_empty(),
        serde_json::Value::Object(obj) => obj.is_empty(),
        _ => false,
    }
}

/// Format tool arguments for display
fn format_tool_args(args_json: &str) -> String {
    if args_json.trim().is_empty() {
        return "".to_string();
    }
    match serde_json::from_str::<serde_json::Value>(args_json) {
        Ok(value) => {
            if is_empty_value(&value) {
                "".to_string()
            } else if let serde_json::Value::Object(map) = value {
                let mut formatted = Vec::new();
                let mut count = 0;
                let max_display = 3;

                for (key, value) in map.iter() {
                    if is_empty_value(value) {
                        continue;
                    }
                    if count >= max_display {
                        let remaining = map.len() - max_display;
                        if remaining > 0 {
                            formatted.push(format!("+{} more", remaining));
                        }
                        break;
                    }

                    let value_str = match value {
                        serde_json::Value::String(s) => {
                            querymt_utils::str_utils::truncate_with_ellipsis(s, 20)
                        }
                        serde_json::Value::Number(n) => n.to_string(),
                        serde_json::Value::Bool(b) => b.to_string(),
                        _ => format!("{:?}", value).chars().take(20).collect::<String>(),
                    };

                    formatted.push(format!("{}={}", key, value_str));
                    count += 1;
                }

                formatted.join(", ")
            } else {
                args_json.chars().take(50).collect::<String>()
            }
        }
        Err(_) => args_json.chars().take(50).collect::<String>(),
    }
}

/// Prompt user for tool execution approval with optional reason
/// Returns (approved, optional_reason)
pub fn prompt_tool_execution(tool: &ToolCall) -> Result<(bool, Option<String>), std::io::Error> {
    let formatted_args = format_tool_args(&tool.function.arguments);
    let prompt_line = if formatted_args.is_empty() {
        format!("{} {}", "$$".bright_yellow(), tool.function.name.bold())
    } else {
        format!(
            "{} {}({})",
            "$$".bright_yellow(),
            tool.function.name.bold(),
            formatted_args.bright_black()
        )
    };

    println!("{}", prompt_line);
    println!("{}", display_colored_prompt());

    // Create rustyline editor with config
    let config = Config::builder()
        .history_ignore_space(true)
        .completion_type(rustyline::CompletionType::List)
        .edit_mode(rustyline::EditMode::Emacs)
        .build();

    let mut rl: Editor<(), rustyline::history::DefaultHistory> =
        Editor::with_config(config).map_err(std::io::Error::other)?;

    let readline = rl.readline("");
    clear_prev_lines(3);
    match readline {
        Ok(input) => {
            let key = input.chars().next().unwrap_or(' ');
            match ToolAction::from_key(key) {
                Some(ToolAction::Accept) => Ok((true, None)),
                Some(ToolAction::Deny) => Ok((false, Some("Stop immediately.".to_string()))),
                Some(ToolAction::DenyWithReason) => {
                    match rl.readline(format!("{}: ", "reason".bright_yellow().bold()).as_str()) {
                        Ok(reason_input) => {
                            clear_prev_lines(1);
                            let reason = reason_input.trim();
                            if reason.is_empty() {
                                Ok((false, Some("No reason provided".to_string())))
                            } else {
                                Ok((false, Some(reason.to_string())))
                            }
                        }
                        Err(ReadlineError::Interrupted) | Err(ReadlineError::Eof) => {
                            Ok((false, Some("User cancelled".to_string())))
                        }
                        Err(err) => Err(std::io::Error::other(err)),
                    }
                }
                None => Ok((false, None)),
            }
        }
        Err(ReadlineError::Interrupted) | Err(ReadlineError::Eof) => {
            Ok((false, Some("User cancelled".to_string())))
        }
        Err(err) => Err(std::io::Error::other(err)),
    }
}

/// Visualize a tool call start/result
#[allow(dead_code)]
pub fn visualize_tool_call(tool: &ToolCall, result: Option<bool>) {
    let base = tool.function.name.bold();
    let (styled, suffix) = if let Some(ok) = result {
        let lines = if log_enabled!(Level::Debug) { 3 } else { 2 };
        clear_prev_lines(lines);
        (
            if ok {
                base.bright_green()
            } else {
                base.bright_red()
            },
            if ok { "generated" } else { "failed" },
        )
    } else {
        (base.bright_blue(), "calling...")
    };

    println!("┌─ {}", styled);
    if log_enabled!(Level::Debug) {
        println!("│ {}", tool.function.arguments);
    }
    println!("└─ {}", suffix);
}

pub fn clear_prev_lines(n: u16) {
    let mut out = stdout();
    let _ = write!(out, "\x1B[{}A", n); // Use `let _ = ...` to ignore the result
    for _ in 0..n {
        let _ = write!(out, "\x1B[2K\x1B[1B");
    }
    let _ = write!(out, "\x1B[{}A", n);
    // It's also good practice to flush stdout to ensure the writes are visible.
    let _ = out.flush();
}

/// Parse server and tool names for proxied servers
/// If proxied through `hyper-mcp`, it uses scoped tools separated by `::` (e.g., "server::tool").
/// Returns Some((effective_server, effective_tool)) or None if invalid format
pub fn parse_tool_names<'a>(
    server_name: &'a str,
    tool_name: &'a str,
) -> Option<(&'a str, &'a str)> {
    match server_name {
        "hyper-mcp" => {
            let parts: Vec<&str> = tool_name.split("::").collect();
            if parts.len() == 2 {
                Some((parts[0], parts[1]))
            } else {
                None
            }
        }
        _ => Some((server_name, tool_name)),
    }
}

#[derive(Debug, Default)]
pub struct ToolLoadingStats {
    pub total_servers: usize,
    pub total_tools: usize,
    pub enabled_tools: usize,
    pub disabled_tools: usize,
}

impl ToolLoadingStats {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn increment_server(&mut self) {
        self.total_servers += 1;
    }

    pub fn increment_tool(&mut self, enabled: bool) {
        self.total_tools += 1;
        if enabled {
            self.enabled_tools += 1;
        } else {
            self.disabled_tools += 1;
        }
    }

    pub fn log_summary(&self) {
        log::info!(
            "MCP tools loaded: {} servers, {} total tools ({} enabled, {} disabled)",
            self.total_servers,
            self.total_tools,
            self.enabled_tools,
            self.disabled_tools
        );
    }
}

#[cfg(test)]
mod media_tests {
    use super::*;

    fn riff(form: &[u8]) -> Vec<u8> {
        let mut data = b"RIFF\x24\0\0\0".to_vec();
        data.extend_from_slice(form);
        data.extend_from_slice(b"fmt ");
        data
    }

    #[test]
    fn stdin_media_is_detected_by_its_leading_bytes() {
        let cases = [
            (
                vec![0xFF, 0xD8, 0xFF, 0xE0],
                Some((MediaKind::Image, "image/jpeg")),
            ),
            (
                b"\x89PNG\r\n\x1a\n".to_vec(),
                Some((MediaKind::Image, "image/png")),
            ),
            (b"GIF89a".to_vec(), Some((MediaKind::Image, "image/gif"))),
            (riff(b"WEBP"), Some((MediaKind::Image, "image/webp"))),
            (riff(b"WAVE"), Some((MediaKind::Audio, "audio/wav"))),
            (
                b"fLaC\0\0\0\x22\x10\0\x10\0".to_vec(),
                Some((MediaKind::Audio, "audio/flac")),
            ),
            (
                b"ID3\x04\0\0\0\0\x04\x57\0\0".to_vec(),
                Some((MediaKind::Audio, "audio/mpeg")),
            ),
            (
                vec![0xFF, 0xFB, 0x90, 0x64, 0, 0, 0, 0, 0, 0, 0, 0],
                Some((MediaKind::Audio, "audio/mpeg")),
            ),
            (b"Describe this.".to_vec(), None),
            // Text is not audio: a note that starts with "ID3", a UTF-16LE file with its BOM.
            (b"ID3 tag notes: artist, title\n".to_vec(), None),
            (
                [0xFF, 0xFE]
                    .into_iter()
                    .chain("hello, world".encode_utf16().flat_map(u16::to_le_bytes))
                    .collect(),
                None,
            ),
        ];
        for (data, expected) in cases {
            assert_eq!(detect_media(&data), expected, "{data:?}");
        }
        // A RIFF file of another form (AVI) and a truncated header are not media.
        assert_eq!(detect_media(&riff(b"AVI ")), None);
        assert_eq!(detect_media(b"RIFF"), None);
    }

    #[test]
    fn piped_audio_becomes_an_audio_attachment_after_the_prompt() {
        let wav = riff(b"WAVE");
        let messages = process_input(&wav, "Transcribe this audio.".into());
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].text(), "Transcribe this audio.");
        let parts = messages[1].portable_input_parts();
        let [querymt::chat::ChatInputPart::Attachment(media)] = parts.as_slice() else {
            panic!("expected one attachment, got {parts:?}");
        };
        assert_eq!(media.kind, MediaKind::Audio);
        assert_eq!(
            media.media_type().map(|t| t.to_string()),
            Some("audio/wav".into())
        );
        assert!(matches!(media.source(), MediaSource::Inline { data } if *data == wav));
    }

    /// A text file that begins with "ID3" is piped in as text, appended to the prompt.
    #[test]
    fn piped_text_starting_with_id3_stays_text() {
        let messages = process_input(b"ID3 tag notes\nartist: x\n", "Summarize.".into());
        assert_eq!(messages.len(), 1);
        assert_eq!(
            messages[0].text(),
            "Summarize.\n\nID3 tag notes\nartist: x\n"
        );
    }

    #[test]
    fn piped_text_stays_text() {
        let messages = process_input(b"some notes", "Summarize.".into());
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].text(), "Summarize.\n\nsome notes");
    }
}
