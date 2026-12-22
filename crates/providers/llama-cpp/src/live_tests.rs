//! Live checks of the kept context on real models (tasks 5.3 and 7.4 of the change
//! `reuse-llama-cpp-context`). They are ignored and need a model:
//!
//! ```text
//! # text only (a model that answers without reasoning, see below):
//! QMT_RUN_LIVE_LLAMA_REUSE=1 QMT_LLAMA_REUSE_MODEL=/path/Qwen3.5-0.8B-Q4_0.gguf \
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
//!
//! Every reply must have text, so use a model that answers within the 64-token budget. The
//! plain Qwen3.5 GGUFs (for example `unsloth/Qwen3.5-0.8B-GGUF`) start with reasoning and
//! spend the whole budget on it: the reply text is then empty, and comparing two empty
//! strings proves nothing about the cache. `enable_thinking = false` does not help here, the
//! plain chat path does not render the template with it. The MTP GGUF of the same size
//! (`unsloth/Qwen3.5-0.8B-MTP-GGUF`, `Qwen3.5-0.8B-Q4_0.gguf`) answers directly and is the
//! model for both commands; it is a hybrid model, so the checkpoint assertions hold.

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
            probabilistic: None,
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

/// One request. The reply must have text: an empty reply (a model that only reasoned, or
/// ended at once) would make every comparison of replies pass without testing anything. Pick
/// a model that answers within the token budget (see the module docs).
fn ask(provider: &LlamaCppProvider, messages: &[ChatMessage]) -> (String, Usage) {
    let output = block_on(provider.chat(&ChatCall::new(messages))).expect("chat");
    let text = output.text().unwrap_or_default();
    assert!(
        !text.trim().is_empty(),
        "the reply has no text (thinking: {:?}); the replies of a test must be comparable",
        output.thinking()
    );
    (text, output.usage.unwrap_or_default())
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
    assert!(
        !with_cache.trim().is_empty() && !without_cache.trim().is_empty(),
        "{label}: comparing empty replies proves nothing"
    );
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

/// model-context-window / Fitted context with MTP is not smaller than before: the layer fit
/// with the linked draft's compute buffers counted once picks a context at least as large as
/// with both counted, and a provider with that size generates.
#[cfg(feature = "common")]
#[test]
#[ignore = "needs QMT_RUN_LIVE_LLAMA_REUSE=1 and QMT_LLAMA_REUSE_MTP_MODEL"]
fn fitted_context_with_mtp_is_not_smaller_than_before() {
    if !gate() {
        return;
    }
    use llama_cpp_2::LlamaBackendDeviceType::{Gpu, IntegratedGpu};
    let model = model("QMT_LLAMA_REUSE_MTP_MODEL");
    let model_mib = std::fs::metadata(&model).expect("model file").len() >> 20;
    let mut cfg = LlamaCppConfig {
        n_ctx: None,
        fit_min_ctx: Some(1024),
        ..config(model, false, true)
    };
    let (shared, both) = {
        // The guard is released before the provider takes the backend.
        let _backend = crate::backend::llama_backend().expect("backend");
        let Some(free_mib) = llama_cpp_2::list_llama_ggml_backend_devices()
            .iter()
            .find(|d| matches!(d.device_type, Gpu | IntegratedGpu))
            .map(|d| (d.memory_free >> 20) as u64)
        else {
            eprintln!("skipped: no GPU device, the fit has nothing to measure");
            return;
        };
        // Leave room for the weights and about 1.5 GiB more, so that the fit has to shorten
        // the context below the trained size and the compute buffers decide how far.
        cfg.fit_margin_mib = u32::try_from(free_mib.saturating_sub(model_mib + 1536)).ok();
        (
            crate::provider::fitted_n_ctx_for_test(&cfg, true).expect("a fitted size"),
            crate::provider::fitted_n_ctx_for_test(&cfg, false).expect("a fitted size"),
        )
    };
    eprintln!(
        "fitted n_ctx (fit_margin_mib {:?}): shared compute buffers {shared}, both counted {both}",
        cfg.fit_margin_mib
    );
    assert!(
        shared >= both,
        "n_ctx with shared compute buffers {shared} < with both counted {both}"
    );
    let provider = LlamaCppProvider::new(cfg).expect("provider");
    assert_eq!(
        provider.cfg.n_ctx,
        Some(shared),
        "the provider loads the fitted size"
    );
    // One reply: this model may spend the token budget on reasoning, which is output too.
    let output = block_on(provider.chat(&ChatCall::new(&first_request()))).expect("chat");
    assert!(
        output.text().is_some_and(|t| !t.trim().is_empty())
            || output.thinking().is_some_and(|t| !t.trim().is_empty()),
        "a reply was generated"
    );
}

/// llama-cpp-model-loading / A replaced model leaves memory before the next one is fitted:
/// after a swap the fit gets the context it gets alone, a load beside a held model is fitted
/// again once that memory is free, and a failed load leaves nothing cached.
///
/// QMT_LLAMA_SWAP_MODEL is the larger model that is replaced, QMT_LLAMA_REUSE_MODEL the one
/// that replaces it.
#[cfg(feature = "common")]
#[test]
#[ignore = "needs QMT_RUN_LIVE_LLAMA_REUSE=1, QMT_LLAMA_REUSE_MODEL and QMT_LLAMA_SWAP_MODEL"]
fn live_swap_fits_the_new_model_to_the_freed_memory() {
    if !gate() {
        return;
    }
    use crate::provider::SharedModelCache;
    use llama_cpp_2::LlamaBackendDeviceType::{Gpu, IntegratedGpu};
    use std::sync::Arc;

    let small = model("QMT_LLAMA_REUSE_MODEL");
    let large = model("QMT_LLAMA_SWAP_MODEL");
    let free_mib = {
        let _backend = crate::backend::llama_backend().expect("backend");
        llama_cpp_2::list_llama_ggml_backend_devices()
            .iter()
            .find(|d| matches!(d.device_type, Gpu | IntegratedGpu))
            .map(|d| (d.memory_free >> 20) as u64)
    };
    let Some(free_mib) = free_mib else {
        eprintln!("skipped: no GPU device, the fit has nothing to measure");
        return;
    };
    // Room for the small model's weights and about 1.5 GiB more: its context then depends
    // on what else is in memory.
    let small_mib = std::fs::metadata(&small).expect("model file").len() >> 20;
    let fitted = LlamaCppConfig {
        n_ctx: None,
        fit_min_ctx: Some(1024),
        fit_margin_mib: u32::try_from(free_mib.saturating_sub(small_mib + 1536)).ok(),
        ..config(small, false, false)
    };
    let replaced = config(large, false, false);
    let load = |cfg: &LlamaCppConfig, cache: &SharedModelCache| {
        LlamaCppProvider::new_with_cache(cfg.clone(), cache).expect("provider")
    };

    let alone = load(&fitted, &SharedModelCache::default()).cfg.n_ctx;

    // Swapped with no request holding the replaced model.
    let cache = SharedModelCache::default();
    drop(load(&replaced, &cache));
    let swapped = load(&fitted, &cache).cfg.n_ctx;
    eprintln!("fitted n_ctx: alone {alone:?}, after a swap {swapped:?}");
    assert_eq!(swapped, alone);
    drop(cache);

    // Swapped while the replaced model is held.
    let cache = SharedModelCache::default();
    let held = load(&replaced, &cache);
    let beside = load(&fitted, &cache);
    eprintln!("beside a held model {:?}", beside.cfg.n_ctx);
    assert!(beside.cfg.n_ctx < alone);
    drop(held);
    let while_used = load(&fitted, &cache);
    assert!(
        Arc::ptr_eq(&beside.model, &while_used.model),
        "a model in use is not loaded a second time"
    );
    drop((beside, while_used));
    assert_eq!(load(&fitted, &cache).cfg.n_ctx, alone, "fitted again");

    // A load that fails has already given the replaced model up.
    let broken = std::env::temp_dir().join(format!("qmt-swap-broken-{}.gguf", std::process::id()));
    std::fs::write(&broken, b"not a model").expect("write");
    let result = LlamaCppProvider::new_with_cache(
        LlamaCppConfig {
            model: broken.to_string_lossy().into_owned(),
            ..replaced.clone()
        },
        &cache,
    );
    let _ = std::fs::remove_file(&broken);
    assert!(result.is_err());
    assert!(!cache.lock().expect("cache").keeps_a_model());
}

/// One reply on `provider`: text or reasoning, since some models spend a short budget on
/// reasoning.
fn generate_once(provider: &LlamaCppProvider) {
    let messages = [ChatMessage::user().text("Say hi in one word.").build()];
    let output = block_on(provider.chat(&ChatCall::new(&messages))).expect("chat");
    eprintln!(
        "reply: {:?} / thinking: {:?}",
        output.text(),
        output.thinking()
    );
    assert!(
        output.text().is_some_and(|t| !t.trim().is_empty())
            || output.thinking().is_some_and(|t| !t.trim().is_empty()),
        "a reply was generated"
    );
}

/// The load plan of `cfg` (the params after both fits), with the backend held only for it.
#[cfg(feature = "common")]
fn plan(cfg: &LlamaCppConfig) -> crate::provider::LoadPlan {
    let _backend = crate::backend::llama_backend().expect("backend");
    crate::provider::load_plan_for_test(cfg).expect("load plan")
}

/// llama-cpp-moe-cache-fit / Model without experts is left unchanged
#[cfg(feature = "common")]
#[test]
#[ignore = "needs QMT_RUN_LIVE_LLAMA_REUSE=1 and QMT_LLAMA_REUSE_MODEL"]
fn model_without_experts_is_left_unchanged() {
    if !gate() {
        return;
    }
    let model = model("QMT_LLAMA_REUSE_MODEL");
    let unset = config(model, false, false);
    let fitted = LlamaCppConfig {
        moe_cache_fit: Some(true),
        ..unset.clone()
    };
    let (with, without) = (plan(&fitted), plan(&unset));
    eprintln!(
        "n_gpu_layers {} / {}, overrides {:?}, fitted {:?}",
        with.n_gpu_layers, without.n_gpu_layers, with.overrides, with.fitted_moe
    );
    assert!(with.fitted_moe.is_none(), "the fit changed nothing");
    assert_eq!(with.n_gpu_layers, without.n_gpu_layers);
    assert!(with.overrides.is_empty(), "no override");
    assert_eq!(with.overrides, without.overrides);
    assert_eq!(with.load_mode, without.load_mode);
    let provider = LlamaCppProvider::new(fitted).expect("provider");
    assert_eq!(provider.cfg.moe_cache_mib, None, "no cache");
    generate_once(&provider);
}

/// The live MoE tests. They need a local Mixture-of-Experts GGUF:
///
/// ```text
/// QMT_RUN_LIVE_LLAMA_MOE=1 QMT_LLAMA_MOE_MODEL=/path/Inkling-2-Mini-UD-Q4_K_XL.gguf \
///   cargo nextest run -p qmt-llama-cpp --no-default-features --features native --lib \
///   --run-ignored only --no-capture -E 'test(/live_moe_/)'
/// ```
///
/// "Larger than the device" is reached by setting `fit_margin_mib` so that only three quarters
/// of the model's file size are left free on the GPU; without a GPU device those tests are skipped.
#[cfg(feature = "common")]
mod live_moe {
    use super::*;

    /// The MoE model of an opted-in test, or `None` (skipped) without the gate.
    fn moe_model() -> Option<String> {
        if std::env::var("QMT_RUN_LIVE_LLAMA_MOE").as_deref() != Ok("1") {
            eprintln!("skipped: set QMT_RUN_LIVE_LLAMA_MOE=1");
            return None;
        }
        Some(std::env::var("QMT_LLAMA_MOE_MODEL").unwrap_or_else(|_| {
            panic!("QMT_RUN_LIVE_LLAMA_MOE=1 is set: set QMT_LLAMA_MOE_MODEL to a local GGUF")
        }))
    }

    fn moe_config(model: String) -> LlamaCppConfig {
        LlamaCppConfig {
            model,
            n_ctx: Some(8192),
            max_tokens: Some(64),
            temperature: Some(0.0),
            top_k: Some(1),
            seed: Some(1),
            moe_cache_fit: Some(true),
            ..Default::default()
        }
    }

    /// A margin that leaves three quarters of the model's size free on the first GPU: the model
    /// does not fit with it, its weights without the experts and a context do. `None` without a
    /// GPU device.
    fn too_small_margin(model: &str) -> Option<u32> {
        use llama_cpp_2::LlamaBackendDeviceType::{Gpu, IntegratedGpu};
        let model_mib = std::fs::metadata(model).expect("model file").len() >> 20;
        let _backend = crate::backend::llama_backend().expect("backend");
        let free_mib = llama_cpp_2::list_llama_ggml_backend_devices()
            .iter()
            .find(|d| matches!(d.device_type, Gpu | IntegratedGpu))
            .map(|d| (d.memory_free >> 20) as u64)?;
        let margin = free_mib.saturating_sub(model_mib * 3 / 4);
        eprintln!("GPU free {free_mib} MiB, model {model_mib} MiB: fit_margin_mib = {margin}");
        u32::try_from(margin).ok()
    }

    fn expert_override(overrides: &[String]) -> bool {
        overrides.iter().any(|p| p.contains("exps"))
    }

    /// llama-cpp-moe-cache-fit / Model larger than the device gets host experts and a cache
    #[test]
    #[ignore = "needs QMT_RUN_LIVE_LLAMA_MOE=1 and QMT_LLAMA_MOE_MODEL"]
    fn live_moe_model_larger_than_the_device_gets_host_experts_and_a_cache() {
        let Some(model) = moe_model() else { return };
        let Some(margin) = too_small_margin(&model) else {
            eprintln!("skipped: no GPU device");
            return;
        };
        let cfg = LlamaCppConfig {
            fit_margin_mib: Some(margin),
            fit: Some(false),
            ..moe_config(model)
        };
        let plan = plan(&cfg);
        eprintln!(
            "plan: overrides {:?}, fitted {:?}",
            plan.overrides, plan.fitted_moe
        );
        let fitted = plan.fitted_moe.expect("the fit chose something");
        assert!(fitted.experts_on_cpu && expert_override(&plan.overrides));
        let provider = LlamaCppProvider::new(cfg).expect("provider");
        assert!(
            provider.cfg.moe_cache_mib.is_some_and(|mib| mib > 0),
            "a cache: {:?}",
            provider.cfg.moe_cache_mib
        );
        generate_once(&provider);
    }

    /// llama-cpp-moe-cache-fit / Model that fits is left unchanged
    #[test]
    #[ignore = "needs QMT_RUN_LIVE_LLAMA_MOE=1 and QMT_LLAMA_MOE_MODEL"]
    fn live_moe_model_that_fits_is_left_unchanged() {
        let Some(model) = moe_model() else { return };
        let cfg = LlamaCppConfig {
            fit: Some(false),
            ..moe_config(model)
        };
        let plan = plan(&cfg);
        eprintln!(
            "plan: overrides {:?}, fitted {:?}",
            plan.overrides, plan.fitted_moe
        );
        assert!(plan.fitted_moe.is_none(), "the model fits: nothing changed");
        assert!(!expert_override(&plan.overrides));
        let provider = LlamaCppProvider::new(cfg).expect("provider");
        assert_eq!(provider.cfg.moe_cache_mib, None, "no cache");
        generate_once(&provider);
    }

    /// llama-cpp-moe-cache-fit / Configured tensor override keeps the placement
    #[test]
    #[ignore = "needs QMT_RUN_LIVE_LLAMA_MOE=1 and QMT_LLAMA_MOE_MODEL"]
    fn live_moe_configured_tensor_override_keeps_the_placement() {
        let Some(model) = moe_model() else { return };
        let Some(margin) = too_small_margin(&model) else {
            eprintln!("skipped: no GPU device");
            return;
        };
        let cfg = LlamaCppConfig {
            fit_margin_mib: Some(margin),
            fit: Some(false),
            override_tensor: vec!["per_layer_token_embd=CPU".into()],
            ..moe_config(model)
        };
        let plan = plan(&cfg);
        eprintln!(
            "plan: overrides {:?}, fitted {:?}",
            plan.overrides, plan.fitted_moe
        );
        assert_eq!(
            plan.overrides,
            ["per_layer_token_embd"],
            "exactly that override"
        );
        assert!(plan.fitted_moe.is_none_or(|f| !f.experts_on_cpu));
        let provider = LlamaCppProvider::new(cfg).expect("provider");
        generate_once(&provider);
    }

    /// llama-cpp-moe-cache-fit / Both fits run in order
    #[test]
    #[ignore = "needs QMT_RUN_LIVE_LLAMA_MOE=1 and QMT_LLAMA_MOE_MODEL"]
    fn live_moe_both_fits_run_in_order() {
        let Some(model) = moe_model() else { return };
        let Some(margin) = too_small_margin(&model) else {
            eprintln!("skipped: no GPU device");
            return;
        };
        let cfg = LlamaCppConfig {
            fit_margin_mib: Some(margin),
            n_ctx: Some(65_536),
            fit: None,
            ..moe_config(model)
        };
        let plan = plan(&cfg);
        eprintln!(
            "plan: n_gpu_layers {}, overrides {:?}, fit applied {}, fitted {:?}",
            plan.n_gpu_layers, plan.overrides, plan.fit_applied, plan.fitted_moe
        );
        let fitted = plan.fitted_moe.expect("the MoE cache fit chose something");
        assert!(fitted.experts_on_cpu && expert_override(&plan.overrides));
        assert!(
            plan.fit_applied,
            "the layer fit ran after it and kept the placement"
        );
        let provider = LlamaCppProvider::new(cfg).expect("provider");
        assert_eq!(provider.cfg.n_ctx, Some(65_536));
        assert_eq!(
            provider.cfg.moe_cache_mib, fitted.cache_mib,
            "the cache size is kept"
        );
        generate_once(&provider);
    }
}

/// #1385: a tool call from Inkling 2 comes back as a tool call, and its reasoning is not part of
/// the answer. Needs `QMT_LLAMA_INKLING_MODEL`, a GGUF of Inkling 2 that fits in memory:
///
/// ```text
/// QMT_RUN_LIVE_LLAMA_REUSE=1 QMT_LLAMA_INKLING_MODEL=/path/Inkling-2-Mini-UD-Q4_K_XL.gguf \
///   cargo nextest run -p qmt-llama-cpp --features metal --run-ignored only --no-capture \
///   -E 'test(/live_inkling/)'
/// ```
#[test]
#[ignore = "needs QMT_RUN_LIVE_LLAMA_REUSE=1 and QMT_LLAMA_INKLING_MODEL"]
fn live_inkling_calls_a_tool() {
    if !gate() {
        return;
    }
    let model = model("QMT_LLAMA_INKLING_MODEL");
    let mut cfg = config(model, true, false);
    cfg.n_ctx = Some(4096);
    cfg.max_tokens = Some(768);
    cfg.top_k = None;
    cfg.temperature = Some(0.0);
    let provider = LlamaCppProvider::new(cfg).expect("provider");

    let tools = [querymt::chat::Tool {
        tool_type: "function".to_string(),
        function: querymt::chat::FunctionTool {
            name: "shell".to_string(),
            description: "Run a shell command and return its output".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {"command": {"type": "string"}},
                "required": ["command"]
            }),
            strict: None,
        },
    }];
    let messages = [ChatMessage::user()
        .text("List the files in /tmp. Use the shell tool.")
        .build()];
    let output = block_on(provider.chat(&ChatCall::new(&messages).tools(&tools))).expect("chat");
    eprintln!("text: {:?}", output.text());
    eprintln!("thinking: {:?}", output.thinking());
    eprintln!("calls: {:?}", output.tool_calls());
    eprintln!("usage: {:?}", output.usage);

    let calls = output.tool_calls().expect("the model called a tool");
    assert_eq!(calls[0].function.name, "shell");
    let args: serde_json::Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
    assert!(
        args["command"].as_str().is_some_and(|c| c.contains("/tmp")),
        "{args}"
    );
    let text = output.text().unwrap_or_default();
    for marker in [
        "<|message_model|>",
        "<|content_invoke_tool_json|>",
        "<|end_message|>",
    ] {
        assert!(
            !text.contains(marker),
            "the answer text holds {marker}: {text:?}"
        );
    }
}

/// The streaming path of [`live_inkling_calls_a_tool`]: reasoning arrives as thinking chunks,
/// the call as a completed tool call, and no block marker reaches the text.
#[test]
#[ignore = "needs QMT_RUN_LIVE_LLAMA_REUSE=1 and QMT_LLAMA_INKLING_MODEL"]
fn live_inkling_streams_a_tool_call() {
    use futures::StreamExt;
    use querymt::chat::StreamChunk;
    if !gate() {
        return;
    }
    let model = model("QMT_LLAMA_INKLING_MODEL");
    let mut cfg = config(model, true, false);
    cfg.n_ctx = Some(4096);
    cfg.max_tokens = Some(768);
    cfg.top_k = None;
    let provider = LlamaCppProvider::new(cfg).expect("provider");
    let tools = [querymt::chat::Tool {
        tool_type: "function".to_string(),
        function: querymt::chat::FunctionTool {
            name: "shell".to_string(),
            description: "Run a shell command and return its output".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {"command": {"type": "string"}},
                "required": ["command"]
            }),
            strict: None,
        },
    }];
    let messages = [ChatMessage::user()
        .text("List the files in /tmp. Use the shell tool.")
        .build()];
    let chunks: Vec<StreamChunk> = block_on(async {
        let stream = provider
            .chat_stream(&ChatCall::new(&messages).tools(&tools))
            .await
            .expect("stream");
        stream.map(|chunk| chunk.expect("chunk")).collect().await
    });
    let (mut thinking, mut text, mut calls) = (String::new(), String::new(), Vec::new());
    for chunk in &chunks {
        match chunk {
            StreamChunk::Thinking(t) => thinking.push_str(t),
            StreamChunk::Text(t) => text.push_str(t),
            StreamChunk::ToolUseComplete { tool_call, .. } => calls.push(tool_call.clone()),
            _ => {}
        }
    }
    eprintln!("thinking: {thinking:?}\ntext: {text:?}\ncalls: {calls:?}");
    assert!(!thinking.is_empty(), "the reasoning streams as thinking");
    assert_eq!(calls.len(), 1, "one tool call");
    assert_eq!(calls[0].function.name, "shell");
    for marker in [
        "<|message_model|>",
        "<|content_thinking|>",
        "<|end_message|>",
    ] {
        assert!(
            !thinking.contains(marker) && !text.contains(marker),
            "{marker} leaked"
        );
    }
}

/// Live checks of the speculative types, probabilistic verification and media requests (the
/// change `add-dflash-speculative`). They need models, set by these variables:
///
/// ```text
/// QMT_LLAMA_DFLASH_TARGET   target model of the DFlash drafts
/// QMT_LLAMA_DFLASH_MODEL    a plain DFlash draft of that target
/// QMT_LLAMA_DFLASH2_MODEL   a DFlash2 draft of that target
/// QMT_LLAMA_REUSE_MTP_MODEL a model with MTP tensors (probabilistic checks)
/// QMT_LLAMA_VISION_MTP_MODEL / QMT_LLAMA_VISION_MTP_MMPROJ  a vision model with MTP tensors
///
/// QMT_RUN_LIVE_LLAMA_REUSE=1 QMT_LLAMA_DFLASH_TARGET=... QMT_LLAMA_DFLASH_MODEL=... \
///   QMT_LLAMA_DFLASH2_MODEL=... QMT_LLAMA_REUSE_MODEL=... \
///   cargo nextest run -p qmt-llama-cpp --no-default-features --features native \
///   --run-ignored only --no-capture -E 'test(/live_speculative/)'
/// ```
mod live_speculative {
    use super::*;
    use crate::generation::OutputParams;
    use crate::multimodal::MediaInputs;
    use crate::reuse::Cancel;
    use crate::speculative::{SpeculativeRequest, SpeculativeRunStats, Verify, run_speculative};
    use crate::tools::prefill::MaxTokensSource;
    use llama_cpp_2::model::DflashVariant;
    use querymt::error::LLMError;

    /// A config for a DFlash type: `target` with the draft `draft`.
    pub(super) fn spec_config(
        target: String,
        kind: SpeculativeType,
        draft: Option<String>,
    ) -> LlamaCppConfig {
        LlamaCppConfig {
            speculative: Some(SpeculativeConfig {
                kind,
                model: draft,
                n_max: None,
                n_min: None,
                p_min: None,
                n_gpu_layers: None,
                main_gpu: None,
                probabilistic: None,
            }),
            // `QMT_LLAMA_LIVE_LOG=1` shows llama.cpp's own messages, for a load that fails.
            log: std::env::var_os("QMT_LLAMA_LIVE_LOG")
                .map(|_| crate::config::LlamaCppLogMode::Stderr),
            ..config(target, true, false)
        }
    }

    /// Run the speculative loop on `provider` for a plain prompt, and return what it reports
    /// and the tokens it delivered.
    pub(super) fn run(
        provider: &LlamaCppProvider,
        cfg: &LlamaCppConfig,
        temperature: Option<f32>,
    ) -> (Result<SpeculativeRunStats, LLMError>, Vec<i32>) {
        let mut delivered = Vec::new();
        let result = run_speculative(
            provider.models(),
            cfg,
            SpeculativeRequest {
                prompt: "The first ten prime numbers are: 2, 3, 5, 7,",
                limits: OutputParams {
                    max_tokens: 48,
                    max_tokens_source: MaxTokensSource::Request,
                    temperature,
                },
                sampler: None,
                media: MediaInputs::default(),
            },
            None,
            Cancel::never(),
            |token| {
                delivered.push(token.0);
                Ok(None)
            },
        );
        (result, delivered)
    }

    fn invalid(result: Result<SpeculativeRunStats, LLMError>) -> String {
        match result {
            Err(LLMError::InvalidRequest(msg)) => msg,
            other => panic!("expected an invalid-request error, got {other:?}"),
        }
    }

    /// llama-cpp-speculative-decoding / Non-DFlash draft rejected
    #[test]
    #[ignore = "needs QMT_RUN_LIVE_LLAMA_REUSE=1, QMT_LLAMA_DFLASH_TARGET and QMT_LLAMA_REUSE_MODEL"]
    fn non_dflash_draft_rejected() {
        if !gate() {
            return;
        }
        let target = model("QMT_LLAMA_DFLASH_TARGET");
        let draft = model("QMT_LLAMA_REUSE_MODEL");
        let cfg = spec_config(target, SpeculativeType::Dflash, Some(draft));
        let provider = LlamaCppProvider::new(cfg.clone()).expect("provider");
        let (result, delivered) = run(&provider, &cfg, Some(0.0));
        let msg = invalid(result);
        eprintln!("{msg}");
        assert!(
            msg.contains("\"dflash\"") && msg.contains("found draft type none"),
            "{msg}"
        );
        assert!(delivered.is_empty(), "no output token is produced");
    }

    /// llama-cpp-speculative-decoding / DFlash draft for dflash2 rejected
    #[test]
    #[ignore = "needs QMT_RUN_LIVE_LLAMA_REUSE=1, QMT_LLAMA_DFLASH_TARGET and QMT_LLAMA_DFLASH_MODEL"]
    fn dflash_draft_for_dflash2_rejected() {
        if !gate() {
            return;
        }
        let target = model("QMT_LLAMA_DFLASH_TARGET");
        let draft = model("QMT_LLAMA_DFLASH_MODEL");
        let cfg = spec_config(target, SpeculativeType::Dflash2, Some(draft));
        let provider = LlamaCppProvider::new(cfg.clone()).expect("provider");
        let (result, delivered) = run(&provider, &cfg, Some(0.0));
        let msg = invalid(result);
        eprintln!("{msg}");
        assert!(
            msg.contains("\"dflash2\"") && msg.contains("found draft type dflash"),
            "{msg}"
        );
        assert!(delivered.is_empty(), "no output token is produced");
    }

    /// llama-cpp-speculative-decoding / dflash runs a DFlash2 draft
    #[test]
    #[ignore = "needs QMT_RUN_LIVE_LLAMA_REUSE=1, QMT_LLAMA_DFLASH_TARGET and QMT_LLAMA_DFLASH2_MODEL"]
    fn dflash_runs_a_dflash2_draft() {
        if !gate() {
            return;
        }
        let target = model("QMT_LLAMA_DFLASH_TARGET");
        let draft = model("QMT_LLAMA_DFLASH2_MODEL");
        let cfg = spec_config(target, SpeculativeType::Dflash, Some(draft));
        let provider = LlamaCppProvider::new(cfg.clone()).expect("provider");
        let (result, delivered) = run(&provider, &cfg, Some(0.0));
        let stats = result.expect("speculative run");
        eprintln!("{stats:?}");
        assert_eq!(stats.driver, Some(DflashVariant::Dflash2));
        assert_eq!(stats.kind, SpeculativeType::Dflash);
        assert!(stats.rounds >= 1, "{stats:?}");
        assert!(!delivered.is_empty(), "tokens were generated");
    }

    /// `dflash` and `dflash2` both run a plain DFlash draft: its head selects the driver, and the
    /// debug summary names it.
    #[test]
    #[ignore = "needs QMT_RUN_LIVE_LLAMA_REUSE=1, QMT_LLAMA_DFLASH_TARGET and QMT_LLAMA_DFLASH_MODEL"]
    fn dflash_runs_a_plain_dflash_draft() {
        if !gate() {
            return;
        }
        let target = model("QMT_LLAMA_DFLASH_TARGET");
        let draft = model("QMT_LLAMA_DFLASH_MODEL");
        let cfg = spec_config(target, SpeculativeType::Dflash, Some(draft));
        let provider = LlamaCppProvider::new(cfg.clone()).expect("provider");
        let (result, delivered) = run(&provider, &cfg, Some(0.0));
        let stats = result.expect("speculative run");
        eprintln!("{stats:?}");
        assert_eq!(stats.driver, Some(DflashVariant::Dflash));
        assert!(stats.rounds >= 1 && stats.drafted >= 1, "{stats:?}");
        assert!(stats.accepted <= stats.drafted);
        assert!(!delivered.is_empty(), "tokens were generated");
    }

    /// An MTP config on the model of `QMT_LLAMA_REUSE_MTP_MODEL`, with `speculative.probabilistic`
    /// set to `probabilistic`.
    fn mtp_config(probabilistic: bool) -> LlamaCppConfig {
        let mut cfg = spec_config(
            model("QMT_LLAMA_REUSE_MTP_MODEL"),
            SpeculativeType::Mtp,
            None,
        );
        cfg.speculative
            .as_mut()
            .expect("speculative config")
            .probabilistic = Some(probabilistic);
        cfg
    }

    /// llama-cpp-speculative-decoding / Greedy request ignores probabilistic drafting
    #[test]
    #[ignore = "needs QMT_RUN_LIVE_LLAMA_REUSE=1 and QMT_LLAMA_REUSE_MTP_MODEL"]
    fn greedy_request_ignores_probabilistic_drafting() {
        if !gate() {
            return;
        }
        let run_with = |probabilistic: bool| {
            let cfg = mtp_config(probabilistic);
            let provider = LlamaCppProvider::new(cfg.clone()).expect("provider");
            let (result, delivered) = run(&provider, &cfg, Some(0.0));
            (result.expect("speculative run"), delivered)
        };
        let (on, with) = run_with(true);
        let (off, without) = run_with(false);
        eprintln!("probabilistic on:  {on:?}\nprobabilistic off: {off:?}");
        assert_eq!(on.verify, Verify::Match, "{on:?}");
        assert_eq!(off.verify, Verify::Match, "{off:?}");
        assert!(!with.is_empty(), "tokens were generated");
        assert_eq!(with, without, "greedy output does not depend on the option");
    }

    /// llama-cpp-speculative-decoding / Sampled request accepts drafts by rejection
    #[test]
    #[ignore = "needs QMT_RUN_LIVE_LLAMA_REUSE=1 and QMT_LLAMA_REUSE_MTP_MODEL"]
    fn sampled_request_accepts_drafts_by_rejection() {
        if !gate() {
            return;
        }
        let cfg = mtp_config(true);
        let provider = LlamaCppProvider::new(cfg.clone()).expect("provider");
        let (result, delivered) = run(&provider, &cfg, Some(0.8));
        let stats = result.expect("speculative run");
        eprintln!("{stats:?}");
        assert_eq!(stats.verify, Verify::Rejection, "{stats:?}");
        assert!(stats.rounds >= 1 && stats.drafted >= 1, "{stats:?}");
        assert!(stats.accepted <= stats.drafted, "{stats:?}");
        assert_eq!(delivered.len() as u32, stats.output_tokens);
        assert!(!delivered.is_empty(), "tokens were generated");
    }

    /// One request, with the reasoning of the reply counted as part of it. The models of the
    /// DFlash drafts (Qwen3.5) start with reasoning and spend the 64-token budget on it, so the
    /// text may be empty; reasoning is output too, and greedy replies must still match.
    fn ask_any(provider: &LlamaCppProvider, messages: &[ChatMessage]) -> (String, Usage) {
        let output = block_on(provider.chat(&ChatCall::new(messages))).expect("chat");
        let mut reply = output.thinking().unwrap_or_default();
        reply.push_str(&output.text().unwrap_or_default());
        assert!(
            !reply.trim().is_empty(),
            "the reply has no text or reasoning"
        );
        (reply, output.usage.unwrap_or_default())
    }

    /// llama-cpp-context-reuse / DFlash request continues a conversation
    #[test]
    #[ignore = "needs QMT_RUN_LIVE_LLAMA_REUSE=1, QMT_LLAMA_DFLASH_TARGET and QMT_LLAMA_DFLASH2_MODEL"]
    fn dflash_request_continues_a_conversation() {
        if !gate() {
            return;
        }
        let target = model("QMT_LLAMA_DFLASH_TARGET");
        let draft = model("QMT_LLAMA_DFLASH2_MODEL");
        let spec = |cache: bool| LlamaCppConfig {
            cache_prompt: Some(cache),
            ..spec_config(target.clone(), SpeculativeType::Dflash, Some(draft.clone()))
        };
        let cached = LlamaCppProvider::new(spec(true)).expect("provider");
        let (reply, first) = ask_any(&cached, &first_request());
        let request = second_request(&reply);
        let (second_reply, second) = ask_any(&cached, &request);
        eprintln!("first:  {first:?}\nsecond: {second:?}");
        assert_eq!(first.cache_read, 0);
        assert!(second.cache_read > 0, "the second DFlash request reuses");
        assert!(second.input_tokens < first.input_tokens);
        let (tokens, sizes) = pair_checkpoint_sizes(&cached).expect("a kept pair");
        eprintln!(
            "the kept pair holds {tokens} tokens, {} checkpoints",
            sizes.len()
        );

        // The same second request without the cache gives the same greedy reply.
        drop(cached);
        let plain = LlamaCppProvider::new(spec(false)).expect("provider");
        let (without_cache, control) = ask_any(&plain, &request);
        assert_eq!(control.cache_read, 0);
        compare("dflash", &second_reply, &without_cache);
    }

    /// An MTP config on `QMT_LLAMA_VISION_MTP_MODEL` with its projector
    /// `QMT_LLAMA_VISION_MTP_MMPROJ`.
    fn vision_config() -> LlamaCppConfig {
        LlamaCppConfig {
            mmproj_path: Some(model("QMT_LLAMA_VISION_MTP_MMPROJ")),
            ..spec_config(
                model("QMT_LLAMA_VISION_MTP_MODEL"),
                SpeculativeType::Mtp,
                None,
            )
        }
    }

    /// A request with a picture: the text of `question` after the image of the fixture.
    fn image_request(system: &str, question: &str) -> Vec<ChatMessage> {
        use querymt::chat::{ChatInputPart, MediaKind, MediaPart, MediaSource};
        let image = MediaPart::new(
            MediaKind::Image,
            Some("image/webp".parse().expect("media type")),
            MediaSource::Inline {
                data: include_bytes!("../tests/fixtures/lossy_128x96.webp").to_vec(),
            },
        )
        .expect("inline attachment");
        vec![
            ChatMessage::user().text(system.to_owned()).build(),
            ChatMessage::from_user_parts(vec![
                ChatInputPart::attachment(image),
                ChatInputPart::text(question),
            ]),
        ]
    }

    /// llama-cpp-speculative-decoding / Image request decodes speculatively
    #[test]
    #[ignore = "needs QMT_RUN_LIVE_LLAMA_REUSE=1, QMT_LLAMA_VISION_MTP_MODEL and QMT_LLAMA_VISION_MTP_MMPROJ"]
    fn image_request_decodes_speculatively() {
        if !gate() {
            return;
        }
        let cfg = vision_config();
        let provider = LlamaCppProvider::new(cfg.clone()).expect("provider");
        let mm = provider.multimodal.as_ref().expect("the projector loaded");

        // The speculative loop runs on the prompt with its image, and does not fall back.
        let pixels: Vec<u8> = (0..64u32 * 64)
            .flat_map(|i| [(i % 64 * 4) as u8, (i / 64 * 4) as u8, 160])
            .collect();
        let bitmap =
            llama_cpp_2::mtmd::MtmdBitmap::from_image_data(64, 64, &pixels).expect("bitmap");
        let prompt = format!(
            "<|im_start|>user\n{}Describe the picture.<|im_end|>\n<|im_start|>assistant\n<think>\n\n</think>\n\n",
            mm.marker
        );
        let mut delivered = Vec::new();
        let stats = run_speculative(
            provider.models(),
            &cfg,
            SpeculativeRequest {
                prompt: &prompt,
                limits: OutputParams {
                    max_tokens: 48,
                    max_tokens_source: MaxTokensSource::Request,
                    temperature: Some(0.0),
                },
                sampler: None,
                media: MediaInputs {
                    ctx: Some(mm),
                    bitmaps: std::slice::from_ref(&bitmap),
                },
            },
            None,
            Cancel::never(),
            |token| {
                delivered.push(token.0);
                Ok(None)
            },
        )
        .expect("a request with an image runs speculatively");
        eprintln!("{stats:?}");
        assert!(stats.rounds >= 1, "{stats:?}");
        assert_eq!(stats.cache_read, 0, "{stats:?}");
        assert!(
            stats.input_tokens > 16,
            "the image counts as input: {stats:?}"
        );
        assert!(!delivered.is_empty(), "tokens were generated");

        // The same request through the provider (the three generation paths share the branch).
        let (reply, usage) = ask_any(
            &provider,
            &image_request("Answer briefly.", "What is this?"),
        );
        eprintln!("{reply:?}\n{usage:?}");
        assert_eq!(usage.cache_read, 0);
        assert!(usage.input_tokens > 16);
    }

    /// llama-cpp-speculative-decoding / Media request does not keep its pair
    #[test]
    #[ignore = "needs QMT_RUN_LIVE_LLAMA_REUSE=1, QMT_LLAMA_VISION_MTP_MODEL and QMT_LLAMA_VISION_MTP_MMPROJ"]
    fn media_request_does_not_keep_its_pair() {
        if !gate() {
            return;
        }
        let provider = LlamaCppProvider::new(vision_config()).expect("provider");
        let text = first_request();
        let (_, first) = ask_any(&provider, &text);
        let (_, again) = ask_any(&provider, &text);
        eprintln!("first: {first:?}\nagain: {again:?}");
        assert_eq!(first.cache_read, 0);
        assert!(again.cache_read > 0, "the text request reuses its pair");

        // The request with an image runs in a pair of its own, after the kept one is released.
        let (_, image) = ask_any(&provider, &image_request(&system_prompt(), "What is this?"));
        eprintln!("image: {image:?}");
        assert_eq!(image.cache_read, 0);

        // Nothing is kept: the text request that shares its leading text starts again.
        let (_, after) = ask_any(&provider, &text);
        eprintln!("after: {after:?}");
        assert_eq!(after.cache_read, 0, "the media request kept no pair");
    }
}
