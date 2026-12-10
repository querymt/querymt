//! Live checks of the kept context on real models (tasks 5.3 and 7.4 of the change
//! `reuse-llama-cpp-context`). They are ignored and need a model:
//!
//! ```text
//! # text only:
//! QMT_RUN_LIVE_LLAMA_REUSE=1 QMT_LLAMA_REUSE_MODEL=/path/qwen35.gguf \
//!   cargo nextest run -p qmt-llama-cpp --no-default-features --features native \
//!   --run-ignored only --no-capture \
//!   -E 'test(/live_reuse/) & !test(/live_reuse_speculative/)'
//!
//! # speculative decoding, a model with MTP tensors:
//! QMT_RUN_LIVE_LLAMA_REUSE=1 QMT_LLAMA_REUSE_MTP_MODEL=/path/mtp.gguf \
//!   cargo nextest run -p qmt-llama-cpp --no-default-features --features native \
//!   --run-ignored only --no-capture -E 'test(/live_reuse_speculative/)'
//! ```
//!
//! With `QMT_RUN_LIVE_LLAMA_REUSE=1`, a selected test whose model variable is not
//! set fails instead of passing without running.
//!
//! `QMT_LLAMA_REUSE_STRICT=1` turns a difference between the greedy runs with and
//! without the cache into a failure; without it the difference is printed.

use crate::config::{LlamaCppConfig, SpeculativeConfig, SpeculativeType};
use crate::provider::LlamaCppProvider;
use crate::reuse::ContextOps;
use futures::executor::block_on;
use llama_cpp_2::context::LlamaContext;
use querymt::Usage;
use querymt::chat::{ChatCall, ChatMessage, ChatProvider};

fn gate() -> bool {
    if std::env::var("QMT_RUN_LIVE_LLAMA_REUSE").as_deref() == Ok("1") {
        true
    } else {
        eprintln!("skipped: set QMT_RUN_LIVE_LLAMA_REUSE=1");
        false
    }
}

/// The model of an opted-in test. A missing variable fails the test: it was
/// selected and opted in, so returning would report a pass without inference.
fn model(var: &str) -> String {
    std::env::var(var)
        .unwrap_or_else(|_| panic!("QMT_RUN_LIVE_LLAMA_REUSE=1 is set: set {var} to a local GGUF"))
}

fn config(model: String, cache_prompt: bool, speculative: bool) -> LlamaCppConfig {
    LlamaCppConfig {
        model,
        n_ctx: Some(8192),
        max_tokens: Some(64),
        temperature: Some(0.0),
        top_k: Some(1),
        seed: Some(1),
        cache_prompt: Some(cache_prompt),
        speculative: speculative.then_some(SpeculativeConfig {
            kind: SpeculativeType::Mtp,
            model: None,
            n_max: Some(3),
            n_min: None,
            p_min: None,
            n_gpu_layers: None,
            main_gpu: None,
        }),
        ..Default::default()
    }
}

/// A system prompt of about a thousand tokens, so that a reused start is visible.
fn system_prompt() -> String {
    let mut text = String::from("You are a careful assistant. Answer in one short sentence.\n");
    for i in 0..60 {
        text.push_str(&format!(
            "Rule {i}: keep answers factual, brief and free of decoration.\n"
        ));
    }
    text
}

fn ask(provider: &LlamaCppProvider, messages: &[ChatMessage]) -> (String, Usage) {
    let output = block_on(provider.chat(&ChatCall::new(messages))).expect("chat");
    (
        output.text().unwrap_or_default(),
        output.usage.unwrap_or_default(),
    )
}

/// The first request of a conversation.
fn first_request() -> Vec<ChatMessage> {
    vec![
        ChatMessage::user().text(system_prompt()).build(),
        ChatMessage::user()
            .text("Name one prime number above 100.")
            .build(),
    ]
}

/// The next request, which carries the reply to the first.
fn second_request(reply: &str) -> Vec<ChatMessage> {
    let mut messages = first_request();
    messages.push(ChatMessage::assistant().text(reply.to_owned()).build());
    messages.push(ChatMessage::user().text("And one above 200.").build());
    messages
}

/// The first request of a conversation and the next one, which carries the reply.
fn conversation(provider: &LlamaCppProvider) -> [(String, Usage); 2] {
    let first = ask(provider, &first_request());
    let second = ask(provider, &second_request(&first.0));
    [first, second]
}

/// The second request of one transcript, on a provider with the cache warmed by the
/// first request and on one without the cache: both see the same prompt.
fn greedy_pair(model: &str, speculative: bool) -> [(String, Usage); 2] {
    let cached =
        LlamaCppProvider::new(config(model.to_owned(), true, speculative)).expect("provider");
    let (reply, _) = ask(&cached, &first_request());
    let second = second_request(&reply);
    let with_cache = ask(&cached, &second);
    drop(cached);

    let plain =
        LlamaCppProvider::new(config(model.to_owned(), false, speculative)).expect("provider");
    let without_cache = ask(&plain, &second);
    assert!(with_cache.1.cache_read > 0, "the cached run reuses");
    assert_eq!(
        without_cache.1.cache_read, 0,
        "the control run reuses nothing"
    );
    [with_cache, without_cache]
}

/// Sizes of the checkpoints of the kept target context.
fn checkpoint_sizes(provider: &LlamaCppProvider) -> Option<Vec<(usize, usize)>> {
    let worker = provider.worker.peek()?;
    worker
        .run(|slot, _| {
            slot.text().kept_mut().map(|kept| {
                kept.checkpoints
                    .iter()
                    .map(|c| {
                        (
                            c.n_tokens,
                            <LlamaContext<'_> as ContextOps>::state_size(&c.data),
                        )
                    })
                    .collect::<Vec<_>>()
            })
        })
        .ok()
        .flatten()
}

/// Sizes of the checkpoints of the kept speculative pair, and its tokens.
fn pair_checkpoint_sizes(provider: &LlamaCppProvider) -> Option<(usize, Vec<(usize, usize)>)> {
    use crate::pair::{Pair, SpecPair};
    let worker = provider.worker.peek()?;
    worker
        .run(|slot, _| {
            slot.pair().kept_mut().map(|kept| {
                (
                    kept.tokens.len(),
                    kept.checkpoints
                        .iter()
                        .map(|c| {
                            (
                                c.n_tokens,
                                <Pair<SpecPair<'_>> as ContextOps>::state_size(&c.data),
                            )
                        })
                        .collect::<Vec<_>>(),
                )
            })
        })
        .ok()
        .flatten()
}

fn compare(label: &str, with_cache: &str, without_cache: &str) {
    if with_cache == without_cache {
        eprintln!(
            "{label}: the greedy replies are identical ({} chars)",
            with_cache.len()
        );
        return;
    }
    let same = with_cache
        .chars()
        .zip(without_cache.chars())
        .take_while(|(a, b)| a == b)
        .count();
    eprintln!(
        "{label}: the greedy replies differ after {same} chars\n  with the cache:    {with_cache:?}\n  without the cache: {without_cache:?}"
    );
    assert!(
        std::env::var("QMT_LLAMA_REUSE_STRICT").as_deref() != Ok("1"),
        "{label}: replies differ"
    );
}

/// reuse / Next step of a conversation, Hybrid model continues a conversation and
/// Usage of a request that reused, on a real context.
#[test]
#[ignore = "needs QMT_RUN_LIVE_LLAMA_REUSE=1 and QMT_LLAMA_REUSE_MODEL"]
fn live_reuse_two_request_conversation() {
    if !gate() {
        return;
    }
    let model = model("QMT_LLAMA_REUSE_MODEL");
    let provider = LlamaCppProvider::new(config(model, true, false)).expect("provider");
    let [(_, first), (_, second)] = conversation(&provider);
    eprintln!("first:  {first:?}");
    eprintln!("second: {second:?}");
    assert_eq!(first.cache_read, 0, "the first request reuses nothing");
    assert!(first.input_tokens > 500, "the prompt was processed");
    assert!(second.cache_read > 0, "the second request reuses");
    assert!(
        second.input_tokens < first.input_tokens,
        "and processes less than the first"
    );

    let sizes = checkpoint_sizes(&provider).expect("a kept context");
    for (n_tokens, bytes) in &sizes {
        eprintln!("checkpoint at {n_tokens} tokens: {bytes} bytes");
    }
    assert!(
        !sizes.is_empty(),
        "a qwen35 model cannot be rewound, so checkpoints are taken"
    );
}

/// reuse / Prompt cache turned off, on a real context.
#[test]
#[ignore = "needs QMT_RUN_LIVE_LLAMA_REUSE=1 and QMT_LLAMA_REUSE_MODEL"]
fn live_reuse_prompt_cache_turned_off() {
    if !gate() {
        return;
    }
    let model = model("QMT_LLAMA_REUSE_MODEL");
    let provider = LlamaCppProvider::new(config(model, false, false)).expect("provider");
    let [(_, first), (_, second)] = conversation(&provider);
    assert_eq!(first.cache_read, 0);
    assert_eq!(second.cache_read, 0, "nothing is reused");
    assert!(second.input_tokens > first.input_tokens);
    assert!(
        checkpoint_sizes(&provider).is_none(),
        "no context is held after the request"
    );
}

/// The first 64 greedy tokens of the second request with and without the cache.
#[test]
#[ignore = "needs QMT_RUN_LIVE_LLAMA_REUSE=1 and QMT_LLAMA_REUSE_MODEL"]
fn live_reuse_greedy_reply_matches_without_the_cache() {
    if !gate() {
        return;
    }
    let model = model("QMT_LLAMA_REUSE_MODEL");
    let [(with_cache, _), (without_cache, _)] = greedy_pair(&model, false);
    compare("text", &with_cache, &without_cache);
}

/// reuse / Speculative request continues a conversation, on real contexts.
#[test]
#[ignore = "needs QMT_RUN_LIVE_LLAMA_REUSE=1 and QMT_LLAMA_REUSE_MTP_MODEL"]
fn live_reuse_speculative_conversation() {
    if !gate() {
        return;
    }
    let model = model("QMT_LLAMA_REUSE_MTP_MODEL");
    let provider = LlamaCppProvider::new(config(model, true, true)).expect("provider");
    let [(_, first), (_, second)] = conversation(&provider);
    eprintln!("first:  {first:?}");
    eprintln!("second: {second:?}");
    assert_eq!(first.cache_read, 0);
    assert!(
        second.cache_read > 0,
        "the second speculative request reuses"
    );
    assert!(second.input_tokens < first.input_tokens);

    let (tokens, sizes) = pair_checkpoint_sizes(&provider).expect("a kept pair");
    eprintln!("the kept pair holds {tokens} tokens");
    for (n_tokens, bytes) in &sizes {
        eprintln!(
            "pair checkpoint at {n_tokens} tokens: {bytes} bytes (target, draft and speculative state)"
        );
    }
}

/// The first 64 greedy tokens of a speculative second request with and without the cache.
#[test]
#[ignore = "needs QMT_RUN_LIVE_LLAMA_REUSE=1 and QMT_LLAMA_REUSE_MTP_MODEL"]
fn live_reuse_speculative_greedy_reply_matches_without_the_cache() {
    if !gate() {
        return;
    }
    let model = model("QMT_LLAMA_REUSE_MTP_MODEL");
    let [(with_cache, _), (without_cache, _)] = greedy_pair(&model, true);
    compare("speculative", &with_cache, &without_cache);
}
