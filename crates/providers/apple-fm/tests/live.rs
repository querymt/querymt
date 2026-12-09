//! Live tests against the real on-device model.
//!
//! They are `#[ignore]` and return early unless `QMT_RUN_LIVE_APPLE_FM=1`. Run them on an
//! Apple silicon Mac with Apple Intelligence enabled and the model downloaded:
//!
//! ```text
//! QMT_RUN_LIVE_APPLE_FM=1 cargo nextest run -p qmt-apple-fm --no-default-features \
//!     --features native --run-ignored only
//! ```
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]

use futures::StreamExt;
use futures::executor::block_on;
use qmt_apple_fm::{AppleFmFactory, create_provider};
use querymt::LLMProvider;
use querymt::chat::{
    ChatCall, ChatMessage, ChatOutput, FinishReason, FunctionTool, GenerationOptions,
    ReasoningEffort, StreamChunk, Tool, ToolResult,
};
use querymt::plugin::LLMProviderFactory;
use serde_json::{Value, json};

fn live() -> bool {
    let on = std::env::var("QMT_RUN_LIVE_APPLE_FM").is_ok_and(|v| v == "1");
    if !on {
        eprintln!("QMT_RUN_LIVE_APPLE_FM=1 is not set: skipping");
    }
    on
}

fn provider(config: Value) -> Box<dyn LLMProvider> {
    create_provider(serde_json::from_value(config).unwrap())
        .unwrap_or_else(|e| panic!("provider creation failed: {e}"))
}

fn user(text: &str) -> ChatMessage {
    ChatMessage::user().text(text).build()
}

fn ask(p: &dyn LLMProvider, text: &str) -> ChatOutput {
    block_on(p.chat(&ChatCall::new(&[user(text)]))).unwrap()
}

fn text(out: &ChatOutput) -> String {
    out.text().unwrap_or_default()
}

fn tool(name: &str, parameters: Value) -> Tool {
    Tool {
        tool_type: "function".into(),
        function: FunctionTool {
            name: name.into(),
            description: format!("Tool {name}"),
            parameters,
            strict: None,
        },
    }
}

fn weather_tool() -> Tool {
    Tool {
        tool_type: "function".into(),
        function: FunctionTool {
            name: "get_weather".into(),
            description: "Get the current weather for a city.".into(),
            parameters: json!({
                "type": "object",
                "properties": {"city": {"type": "string", "description": "City name"}},
                "required": ["city"]
            }),
            strict: None,
        },
    }
}

// ---- availability (3.3) ----

#[test]
#[ignore = "needs a Mac with Apple Intelligence"]
fn models_listed_on_a_ready_mac() {
    if !live() {
        return;
    }
    let models = block_on(AppleFmFactory::default().list_models("{}")).unwrap();
    assert_eq!(models, ["system", "content-tagging"]);
}

#[test]
#[ignore = "needs a Mac with Apple Intelligence"]
fn incompatible_adapter_rejected() {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let adapter = dir.path().join("corrupt.fmadapter");
    std::fs::write(&adapter, b"this is not an adapter").unwrap();
    let cfg = serde_json::from_value(json!({"adapter_path": adapter})).unwrap();
    let err = create_provider(cfg)
        .err()
        .expect("a corrupt adapter must be rejected");
    let msg = err.to_string();
    assert!(msg.contains("adapter_path"), "{msg}");
}

// ---- replay and options (4.4) ----

#[test]
#[ignore = "needs a Mac with Apple Intelligence"]
fn live_earlier_turns_inform_the_answer() {
    if !live() {
        return;
    }
    let p = provider(json!({"sampling": "greedy"}));
    let msgs = [
        user("My name is Ada."),
        ChatMessage::assistant()
            .text("Nice to meet you, Ada.")
            .build(),
        user("What is my name? Answer with the name only."),
    ];
    let out = block_on(p.chat(&ChatCall::new(&msgs))).unwrap();
    assert!(text(&out).contains("Ada"), "{}", text(&out));
    assert_eq!(out.finish_reason, Some(FinishReason::Stop));
    assert!(out.usage.is_none());
}

#[test]
#[ignore = "needs a Mac with Apple Intelligence"]
fn live_requests_are_independent() {
    if !live() {
        return;
    }
    let p = provider(json!({"sampling": "greedy"}));
    let first = ask(&*p, "The code word is PINEAPPLE. Repeat it.");
    assert!(
        text(&first).to_uppercase().contains("PINEAPPLE"),
        "{}",
        text(&first)
    );
    let second = ask(&*p, "What is the capital of France? Answer with one word.");
    assert!(
        !text(&second).to_uppercase().contains("PINEAPPLE"),
        "{}",
        text(&second)
    );
}

#[test]
#[ignore = "needs a Mac with Apple Intelligence"]
fn live_system_messages_become_instructions() {
    if !live() {
        return;
    }
    let p = provider(json!({"system": ["Answer only in French."], "sampling": "greedy"}));
    let out = ask(&*p, "Say hello.");
    let reply = text(&out).to_lowercase();
    assert!(
        reply.contains("bonjour") || reply.contains("salut"),
        "{reply}"
    );
}

#[test]
#[ignore = "needs a Mac with Apple Intelligence"]
fn live_greedy_sampling_is_deterministic() {
    if !live() {
        return;
    }
    let p = provider(json!({"sampling": "greedy"}));
    let a = text(&ask(&*p, "Name three colours."));
    let b = text(&ask(&*p, "Name three colours."));
    assert!(!a.is_empty());
    assert_eq!(a, b);
}

#[test]
#[ignore = "needs a Mac with Apple Intelligence"]
fn live_per_request_max_tokens_override() {
    if !live() {
        return;
    }
    let p = provider(json!({"max_tokens": 500}));
    let msgs = [user(
        "Write a long essay about the ocean, at least 400 words.",
    )];
    let capped = block_on(
        p.chat(&ChatCall::new(&msgs).options(GenerationOptions::NONE.with_max_tokens(20))),
    )
    .unwrap();
    assert_eq!(
        capped.finish_reason,
        Some(FinishReason::Length),
        "{}",
        text(&capped)
    );
    let uncapped = block_on(p.chat(&ChatCall::new(&msgs))).unwrap();
    assert!(
        text(&uncapped).len() > text(&capped).len() * 2,
        "the next request uses the configured 500 again"
    );
}

#[test]
#[ignore = "needs a Mac with Apple Intelligence"]
fn live_reasoning_effort_ignored() {
    if !live() {
        return;
    }
    let p = provider(json!({}));
    let msgs = [user("Say OK.")];
    let opts = GenerationOptions::NONE.with_reasoning_effort(ReasoningEffort::High);
    let out = block_on(p.chat(&ChatCall::new(&msgs).options(opts))).unwrap();
    assert!(!text(&out).is_empty());
}

// ---- tools and structured output (5.4) ----

#[test]
#[ignore = "needs a Mac with Apple Intelligence"]
fn live_model_calls_a_tool() {
    if !live() {
        return;
    }
    let p = provider(json!({}));
    let tools = [weather_tool()];
    let msgs = [user("What is the weather in Oslo?")];
    let out = block_on(p.chat(&ChatCall::new(&msgs).tools(&tools))).unwrap();
    assert_eq!(out.finish_reason, Some(FinishReason::ToolCalls), "{out:?}");
    let calls: Vec<_> = out.function_calls().collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "get_weather");
    assert!(calls[0].call_id.starts_with("call_"));
    let args = calls[0].parse_arguments().unwrap();
    assert!(args["city"].is_string(), "{args}");
}

#[test]
#[ignore = "needs a Mac with Apple Intelligence"]
fn live_tool_result_continues_the_conversation() {
    if !live() {
        return;
    }
    let p = provider(json!({"sampling": "greedy"}));
    let tools = [weather_tool()];
    let msgs = [
        user("What is the weather in Oslo?"),
        ChatMessage::assistant()
            .tool_use("call_1", "get_weather", json!({"city": "Oslo"}))
            .build(),
        ChatMessage::user()
            .tool_result_value(ToolResult::text("call_1", "12°C, cloudy"))
            .build(),
    ];
    let out = block_on(p.chat(&ChatCall::new(&msgs).tools(&tools))).unwrap();
    assert_eq!(out.finish_reason, Some(FinishReason::Stop), "{out:?}");
    assert!(text(&out).contains("12"), "{}", text(&out));
}

#[test]
#[ignore = "needs a Mac with Apple Intelligence"]
fn live_optional_property_may_be_omitted() {
    if !live() {
        return;
    }
    let p = provider(json!({}));
    let tools = [tool(
        "list_files",
        json!({
            "type": "object",
            "properties": {"path": {"type": "string"}, "limit": {"type": "integer"}},
            "required": ["path"]
        }),
    )];
    let msgs = [user(
        "List the files in the directory /tmp using the list_files tool.",
    )];
    let out = block_on(p.chat(&ChatCall::new(&msgs).tools(&tools))).unwrap();
    let calls: Vec<_> = out.function_calls().collect();
    assert_eq!(calls.len(), 1, "{out:?}");
    let args = calls[0].parse_arguments().unwrap();
    assert!(args["path"].is_string(), "path is always present: {args}");
    if let Some(limit) = args.get("limit") {
        assert!(limit.is_number(), "{args}");
    }
}

#[test]
#[ignore = "needs a Mac with Apple Intelligence"]
fn live_response_matches_the_requested_schema() {
    if !live() {
        return;
    }
    let p = provider(json!({
        "json_schema": {"name": "out", "schema": {
            "type": "object",
            "properties": {"title": {"type": "string"}, "tags": {"type": "array", "items": {"type": "string"}}},
            "required": ["title", "tags"]
        }}
    }));
    for prompt in [
        "Describe a rainy day in Paris.",
        "Summarise the plot of Cinderella.",
    ] {
        let out = ask(&*p, prompt);
        let value: Value = serde_json::from_str(&text(&out))
            .unwrap_or_else(|e| panic!("not JSON ({e}): {}", text(&out)));
        assert!(value["title"].is_string(), "{value}");
        assert!(
            value["tags"]
                .as_array()
                .is_some_and(|t| t.iter().all(Value::is_string)),
            "{value}"
        );
    }
}

// ---- cancellation (6.3) ----

#[test]
#[ignore = "needs a Mac with Apple Intelligence"]
fn live_dropped_stream_stops_generation() {
    if !live() {
        return;
    }
    let p = provider(json!({}));
    let msgs = [user(
        "Write a very long story about a dragon, at least 800 words.",
    )];
    block_on(async {
        let mut stream = p.chat_stream(&ChatCall::new(&msgs)).await.unwrap();
        loop {
            match stream.next().await.expect("stream ended early").unwrap() {
                StreamChunk::Text(_) => break,
                StreamChunk::Done { .. } => panic!("finished before the first delta"),
                _ => {}
            }
        }
        drop(stream);
    });
    // A new request starts without waiting for the old one to finish.
    let started = std::time::Instant::now();
    let out = ask(&*p, "Say OK.");
    assert!(!text(&out).is_empty());
    assert!(
        started.elapsed().as_secs() < 60,
        "took {:?}",
        started.elapsed()
    );
}

#[test]
#[ignore = "needs a Mac with Apple Intelligence"]
fn live_streamed_deltas_equal_the_response() {
    if !live() {
        return;
    }
    let p = provider(json!({"sampling": "greedy"}));
    let msgs = [user("Name three colours, one per line.")];
    let (streamed, finish) = block_on(async {
        let mut stream = p.chat_stream(&ChatCall::new(&msgs)).await.unwrap();
        let mut acc = String::new();
        let mut finish = None;
        while let Some(chunk) = stream.next().await {
            match chunk.unwrap() {
                StreamChunk::Text(t) => acc.push_str(&t),
                StreamChunk::Done { finish_reason } => finish = Some(finish_reason),
                _ => {}
            }
        }
        (acc, finish)
    });
    assert_eq!(finish, Some(FinishReason::Stop));
    let plain = text(&block_on(p.chat(&ChatCall::new(&msgs))).unwrap());
    assert_eq!(streamed, plain);
}

// ---- Spotlight (7.3), macOS 27 with `--features spotlight` ----

#[cfg(feature = "spotlight")]
mod spotlight {
    use super::*;
    use std::path::Path;
    use std::process::Command;
    use std::time::{Duration, Instant};

    /// A temp dir under `$HOME` with a visible name (Spotlight skips dot-directories).
    fn visible_tempdir() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("qmt-apple-fm-live-")
            .tempdir_in(std::env::var("HOME").unwrap())
            .unwrap()
    }

    /// Imports `dir` into Spotlight and waits until `word` is found there.
    fn index(dir: &Path, word: &str) -> bool {
        let _ = Command::new("mdimport").arg(dir).status();
        let deadline = Instant::now() + Duration::from_secs(90);
        while Instant::now() < deadline {
            let out = Command::new("mdfind")
                .arg("-onlyin")
                .arg(dir)
                .arg(word)
                .output()
                .unwrap();
            if !out.stdout.is_empty() {
                return true;
            }
            std::thread::sleep(Duration::from_secs(3));
        }
        false
    }

    #[test]
    #[ignore = "needs a Mac with Apple Intelligence and the macOS 27 SDK"]
    fn live_answer_grounded_in_local_files() {
        if !live() {
            return;
        }
        let root = visible_tempdir();
        let scope = root.path().join("scope");
        std::fs::create_dir_all(&scope).unwrap();
        std::fs::write(
            scope.join("quokka-notes.txt"),
            "The quokkamigration plan moves all quokka servers to the new cluster in March.",
        )
        .unwrap();
        assert!(
            index(&scope, "quokkamigration"),
            "Spotlight did not index the fixture in time"
        );
        let p = provider(json!({"spotlight": {"scopes": [scope], "limit": 10}}));
        let out = ask(
            &*p,
            "Which files mention the quokkamigration plan? Use the search tool.",
        );
        assert_eq!(out.function_calls().count(), 0);
        let sources = out.extensions["apple_fm.spotlight_sources"]
            .as_array()
            .unwrap_or_else(|| panic!("no sources reported: {out:?}"));
        assert!(
            sources
                .iter()
                .any(|s| s.as_str().is_some_and(|p| p.ends_with("quokka-notes.txt"))),
            "{sources:?}"
        );
    }

    #[test]
    #[ignore = "needs a Mac with Apple Intelligence and the macOS 27 SDK"]
    /// Scenario "Scopes are advisory": `scopes` is passed to the framework, which may not
    /// enforce it (DEV-7). The request must succeed without a search function call; a
    /// file outside the scope may or may not be listed, so that is only reported.
    fn live_scopes_are_advisory() {
        if !live() {
            return;
        }
        let root = visible_tempdir();
        let scope = root.path().join("scope");
        let outside = root.path().join("outside");
        std::fs::create_dir_all(&scope).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(scope.join("a.txt"), "ordinary notes about gardening").unwrap();
        std::fs::write(
            outside.join("secret.txt"),
            "the zebrafinch protocol lives here",
        )
        .unwrap();
        assert!(
            index(&outside, "zebrafinch"),
            "Spotlight did not index the fixture in time"
        );
        let p = provider(json!({"spotlight": {"scopes": [scope], "limit": 10}}));
        let out = ask(
            &*p,
            "Which files mention the zebrafinch protocol? Use the search tool.",
        );
        assert_eq!(out.function_calls().count(), 0, "{out:?}");
        let listed = match out.extensions.get("apple_fm.spotlight_sources") {
            None => Vec::new(),
            Some(v) => v
                .as_array()
                .unwrap_or_else(|| panic!("sources are not an array: {v:?}"))
                .clone(),
        };
        // Sources, when reported, are non-empty paths, URLs or file names, each once.
        let names: Vec<&str> = listed
            .iter()
            .map(|s| s.as_str().unwrap_or_else(|| panic!("{listed:?}")))
            .collect();
        assert!(names.iter().all(|s| !s.is_empty()), "{names:?}");
        let mut unique = names.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), names.len(), "duplicate sources: {names:?}");
        let outside_listed = names.iter().any(|s| s.ends_with("secret.txt"));
        eprintln!(
            "file outside the scope listed: {outside_listed} (scopes are advisory); sources: {names:?}"
        );
    }
}
