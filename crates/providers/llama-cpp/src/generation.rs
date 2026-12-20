use crate::backend::llama_backend;
use crate::chat_format::ParsedDelta;
use crate::common_chat::ChatTemplateResult;
use crate::config::LlamaCppConfig;
use crate::context::{ContextSettings, estimate_context_memory};
use crate::lora::{Models, new_target_context};
use crate::messages;
use crate::multimodal::MediaInputs;
use crate::response::{GeneratedText, GenerationTermination};
use crate::reuse::{AbortProbe, Cancel};
use crate::text_context::{Holder, TargetKept, TargetSlot, TextContext, TextRequest, acquire_text};
use crate::tools::prefill::{MaxTokensSource, PrefillBounds, prefill_bounds};
use crate::tools::sampler::{SamplingParams, build_fallback_sampler, build_standard_sampler};
use futures::channel::mpsc;
use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::LlamaModel;
use llama_cpp_2::mtmd::{
    MtmdBitmap, MtmdContext, MtmdInputChunkType, MtmdInputChunks, MtmdInputText,
};
use querymt::Usage;
use querymt::chat::ChatMessage;
use querymt::error::LLMError;
use std::collections::HashSet;
use std::sync::Arc;

/// Build a raw prompt without chat template.
pub(crate) fn build_raw_prompt(
    cfg: &LlamaCppConfig,
    messages: &[ChatMessage],
) -> Result<String, LLMError> {
    // Use the unified messages_to_text function
    messages::messages_to_text(cfg, messages)
}

/// Generate text from a prompt, optionally with multimodal input.
///
/// When multimodal context and bitmaps are provided, uses MTMD tokenization
/// and evaluation. Otherwise falls back to standard text-only generation.
///
/// # Arguments
/// * `model` - The loaded LLM model
/// * `cfg` - Provider configuration
/// * `prompt` - Text prompt (may contain media markers if bitmaps provided)
/// * `max_tokens` - Maximum tokens to generate
/// * `temperature` - Sampling temperature (None for greedy)
/// * `mm_ctx` - Optional multimodal context (for vision/audio models)
/// * `bitmaps` - Image/audio bitmaps (must match marker count in prompt)
pub(crate) fn decode_token_piece(
    model: &Arc<LlamaModel>,
    decoder: &mut encoding_rs::Decoder,
    preserved: &HashSet<llama_cpp_2::token::LlamaToken>,
    token: llama_cpp_2::token::LlamaToken,
) -> Result<String, LLMError> {
    let bytes = model
        .vocab()
        .token_to_piece(token, preserved.contains(&token), None);
    decode_piece(decoder, &bytes)
}

/// Decode raw token bytes to text, buffering incomplete UTF-8 sequences in
/// `decoder` and replacing malformed bytes with U+FFFD.
pub(crate) fn decode_piece(
    decoder: &mut encoding_rs::Decoder,
    bytes: &[u8],
) -> Result<String, LLMError> {
    // Include space for an incomplete UTF-8 sequence retained from the previous token.
    let capacity = decoder
        .max_utf8_buffer_length(bytes.len())
        .ok_or_else(|| LLMError::ProviderError("token output is too large to decode".into()))?;
    let mut output = String::with_capacity(capacity);
    let (result, read, _) = decoder.decode_to_string(bytes, &mut output, false);
    if result != encoding_rs::CoderResult::InputEmpty || read != bytes.len() {
        return Err(LLMError::ProviderError(
            "UTF-8 decoder did not consume the complete token".into(),
        ));
    }
    Ok(output)
}

/// Build the thinking-budget tracker for one generation, capping the budget so
/// that the closing marker and at least one answer token always fit within
/// `max_tokens`. Returns `None` when no budget applies or none can fit.
pub(crate) fn thinking_budget_for(
    model: &LlamaModel,
    budget: Option<u32>,
    result: &ChatTemplateResult,
    max_tokens: u32,
) -> Option<crate::common_chat::ThinkingBudget> {
    use crate::common_chat::ThinkingBudget;
    let budget = budget?;
    let marker = ThinkingBudget::close_marker(result.reasoning_format);
    let marker_tokens = model.vocab().tokenize(marker.as_bytes(), false, true).len();
    let marker_tokens = u32::try_from(marker_tokens).unwrap_or(u32::MAX);
    let capped = ThinkingBudget::cap_budget(budget, max_tokens, marker_tokens)?;
    if capped < budget {
        log::debug!(
            "thinking_budget capped from {budget} to {capped} to fit max_tokens={max_tokens}"
        );
    }
    ThinkingBudget::new(Some(capped), result)
}

/// Where the decode loop may go: the size of its batches and the position it stops at.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DecodeBounds {
    pub(crate) n_batch: usize,
    pub(crate) n_len_total: i32,
}

/// Feed `text` into the context as if the model had generated it, so the next
/// sampled token continues after it. Tokens are decoded in chunks of at most
/// `n_batch`. Returns the number of tokens added, or `None` when they would
/// not fit in the remaining output budget.
pub(crate) fn force_text(
    model: &LlamaModel,
    kept: &mut TargetKept<'_>,
    batch: &mut LlamaBatch,
    sampler: &mut impl crate::tools::sampler::AcceptToken,
    text: &str,
    n_cur: &mut i32,
    bounds: DecodeBounds,
) -> Result<Option<u32>, LLMError> {
    let tokens = model.vocab().tokenize(text.as_bytes(), false, true);
    if tokens.is_empty() || *n_cur + tokens.len() as i32 >= bounds.n_len_total {
        return Ok(None);
    }
    let last = tokens.len() - 1;
    let mut index = 0;
    for chunk in tokens.chunks(bounds.n_batch.max(1)) {
        batch.clear();
        for token in chunk {
            batch
                .add(*token, *n_cur, &[0], index == last)
                .map_err(|e| LLMError::ProviderError(e.to_string()))?;
            *n_cur += 1;
            index += 1;
            sampler.accept_token(*token);
        }
        kept.ctx
            .decode(batch)
            .map_err(crate::context::decode_error)?;
        kept.tokens.extend_from_slice(chunk);
    }
    log::debug!(
        "thinking_budget spent; forced end of reasoning ({} tokens)",
        tokens.len()
    );
    Ok(Some(tokens.len() as u32))
}

/// Tokenize the template's preserved tokens and keep those that map to a
/// single token, so they are rendered even when they are special tokens.
pub(crate) fn preserved_token_set(
    model: &Arc<LlamaModel>,
    preserved_tokens: &[String],
) -> HashSet<llama_cpp_2::token::LlamaToken> {
    let mut preserved = HashSet::new();
    for token_str in preserved_tokens {
        let tokens = model.vocab().tokenize(token_str.as_bytes(), false, true);
        if tokens.len() == 1 {
            preserved.insert(tokens[0]);
        }
    }
    preserved
}

/// The parameters of a context for one request.
pub(crate) struct RequestContext {
    pub(crate) params: LlamaContextParams,
    pub(crate) n_ctx: u32,
    pub(crate) n_batch: u32,
    /// The output budget the context was sized for: `max_tokens`, a default one capped at
    /// what the context has left after the prompt (see [`prefill_bounds`]).
    pub(crate) max_tokens: u32,
    /// The positions the request may fill: prompt plus `max_tokens`.
    pub(crate) n_len_total: i32,
}

/// Size a context for a prompt of `input` tokens and `max_tokens`: the configured
/// `n_ctx`, or else the request's size capped by the model's trained size, as tool
/// prefill does. A default `max_tokens` is capped at what is left after the prompt, one
/// set on the request must fit ([`prefill_bounds`]). A kept context that is already
/// large enough is reused regardless (see [`crate::slot::Slot::acquire`]).
pub(crate) fn request_context(
    cfg: &LlamaCppConfig,
    model: &LlamaModel,
    settings: &ContextSettings,
    input: usize,
    max_tokens: u32,
    source: MaxTokensSource,
    has_multimodal: bool,
) -> Result<RequestContext, LLMError> {
    let PrefillBounds {
        n_ctx,
        max_tokens,
        n_len_total,
    } = prefill_bounds(input, max_tokens, source, cfg.n_ctx, model.n_ctx_train())?;
    let n_batch = settings.n_batch(n_ctx.get());
    let n_ubatch = settings.n_ubatch(n_batch, has_multimodal);
    let params = crate::context::with_target_threads(
        LlamaContextParams::default()
            .with_n_ctx(Some(n_ctx))
            .with_n_batch(n_batch)
            .with_n_ubatch(n_ubatch),
        cfg,
    );
    Ok(RequestContext {
        params: settings.apply(params)?,
        n_ctx: n_ctx.get(),
        n_batch,
        max_tokens,
        n_len_total,
    })
}

/// Tokenize a text prompt; an empty result is refused.
fn tokenize_text(
    model: &LlamaModel,
    cfg: &LlamaCppConfig,
    prompt: &str,
) -> Result<Vec<llama_cpp_2::token::LlamaToken>, LLMError> {
    let tokens = model
        .vocab()
        .tokenize(prompt.as_bytes(), cfg.add_bos.unwrap_or(true), true);
    if tokens.is_empty() {
        return Err(LLMError::InvalidRequest(
            "Prompt tokenization resulted in an empty sequence".into(),
        ));
    }
    Ok(tokens)
}

/// Tokenize a prompt with media markers and its bitmaps.
pub(crate) fn tokenize_media(
    mm_ctx: &MtmdContext,
    prompt: &str,
    cfg: &LlamaCppConfig,
    bitmaps: &[MtmdBitmap],
) -> Result<MtmdInputChunks, LLMError> {
    let input_text = MtmdInputText {
        text: prompt.to_string(),
        add_special: cfg.add_bos.unwrap_or(true),
        parse_special: true,
    };
    let bitmap_refs: Vec<&MtmdBitmap> = bitmaps.iter().collect();
    mm_ctx
        .tokenize(input_text, &bitmap_refs)
        .map_err(|e| LLMError::ProviderError(format!("MTMD tokenization failed: {}", e)))
}

/// Refuse an image that cannot be decoded: a projector that needs non-causal attention
/// on its images (`mtmd_decode_use_non_causal`: Gemma 3, the larger Gemma 4 and a few
/// others) must have each image in one physical micro-batch. Every other projector
/// (Qwen-VL, LLaVA, the Gemma 4 E2B/E4B, ...) decodes causally, and llama.cpp splits
/// its images across batches, so they have no limit here.
///
/// The load caps the image token budget of a non-causal projector at `n_ubatch` (see
/// [`crate::multimodal`]), as llama-server does, so this only catches images that
/// budget cannot shrink. Audio chunks decode causally with every projector llama.cpp has.
pub(crate) fn check_media_chunks(
    mm: &MtmdContext,
    chunks: &MtmdInputChunks,
    n_ubatch: usize,
) -> Result<(), LLMError> {
    if !mm.decode_use_non_causal() {
        return Ok(());
    }
    for i in 0..chunks.len() {
        if let Some(chunk) = chunks.get(i)
            && chunk.chunk_type() == MtmdInputChunkType::Image
        {
            let media_tokens = chunk.n_tokens();
            if media_tokens > n_ubatch {
                return Err(LLMError::InvalidRequest(format!(
                    "Image produces {media_tokens} tokens but n_ubatch is {n_ubatch}, and this \
                     model needs the whole image in one ubatch. Increase n_ubatch or use a \
                     lower-resolution image."
                )));
            }
        }
    }
    Ok(())
}

/// The error of a context that could not be created, with a memory estimate.
pub(crate) fn context_creation_error(
    model: &Arc<LlamaModel>,
    cfg: &LlamaCppConfig,
    n_ctx: u32,
    e: llama_cpp_2::LlamaContextLoadError,
) -> LLMError {
    let est = estimate_context_memory(model, cfg, n_ctx);
    LLMError::ProviderError(format!(
        "Failed to create context (n_ctx={n_ctx}): {e}. {}\n\
         Try reducing n_ctx or using KV cache quantization.",
        est.summary()
    ))
}

/// Decode a whole prompt in batches of `n_batch`, with the logits of its last token.
fn decode_prompt_tokens(
    ctx: &mut llama_cpp_2::context::LlamaContext<'_>,
    tokens: &[llama_cpp_2::token::LlamaToken],
    n_batch: usize,
    model: &Arc<LlamaModel>,
    cfg: &LlamaCppConfig,
) -> Result<(), LLMError> {
    let n_ctx = ctx.n_ctx();
    let mut batch = LlamaBatch::new(n_batch, 1);
    let last_index = tokens.len().saturating_sub(1);
    for chunk_start in (0..tokens.len()).step_by(n_batch.max(1)) {
        batch.clear();
        let chunk_end = (chunk_start + n_batch).min(tokens.len());
        for (i, &token) in tokens.iter().enumerate().take(chunk_end).skip(chunk_start) {
            batch
                .add(token, i as i32, &[0], i == last_index)
                .map_err(|e| LLMError::ProviderError(e.to_string()))?;
        }
        ctx.decode(&mut batch).map_err(|e| {
            let est = estimate_context_memory(model, cfg, n_ctx);
            LLMError::ProviderError(format!(
                "Failed to decode prompt batch (n_ctx={n_ctx}): {e}. {}",
                est.summary()
            ))
        })?;
    }
    Ok(())
}

/// Get a context that holds `tokens` for the text paths: the kept context prepared for
/// them, or a context of their own when there is no `slot`. Errors are worded like the
/// context creation and prompt decoding they replace.
pub(crate) fn acquire_text_context<'a, 'm>(
    models: Models<'m>,
    cfg: &LlamaCppConfig,
    backend: &llama_cpp_2::llama_backend::LlamaBackend,
    context: RequestContext,
    tokens: &[llama_cpp_2::token::LlamaToken],
    slot: Option<&'a mut TargetSlot<'m>>,
    cancelled: Cancel<'_>,
) -> Result<TextContext<'a, 'm>, LLMError> {
    let RequestContext {
        params: ctx_params,
        n_ctx: effective_n_ctx,
        max_tokens,
        ..
    } = context;
    let model = models.target;
    let needed = u32::try_from(tokens.len())
        .ok()
        .and_then(|n| n.checked_add(max_tokens))
        .filter(|n| i32::try_from(*n).is_ok())
        .ok_or_else(|| {
            LLMError::InvalidRequest(
                "prompt and output token count exceeds supported positions".into(),
            )
        })?;
    if cfg.n_ctx.is_some_and(|limit| needed > limit) {
        return Err(LLMError::InvalidRequest(
            "prompt and output exceed configured n_ctx".into(),
        ));
    }
    let n = if effective_n_ctx > 0 {
        effective_n_ctx
    } else {
        512
    };
    let request = TextRequest {
        models,
        cfg,
        backend,
        tokens,
        params: ctx_params,
        needed,
        cancelled,
    };
    acquire_text(&request, slot).map_err(|err| {
        err.into_llm_error(
            |e| {
                let est = estimate_context_memory(model, cfg, n);
                LLMError::ProviderError(format!(
                    "Failed to create context: {}. {}\nTry reducing n_ctx or using KV cache quantization.",
                    e,
                    est.summary()
                ))
            },
            |e| {
                let est = estimate_context_memory(model, cfg, n);
                LLMError::ProviderError(format!(
                    "Failed to decode prompt batch (n_ctx={}): {}. {}",
                    n,
                    e,
                    est.summary()
                ))
            },
        )
    })
}

/// How much a reply may hold and how it is sampled.
#[derive(Debug, Clone, Copy)]
pub(crate) struct OutputParams {
    pub(crate) max_tokens: u32,
    /// Whether `max_tokens` was set on the request or is the config default: only a default
    /// is capped at the context ([`prefill_bounds`]).
    pub(crate) max_tokens_source: MaxTokensSource,
    /// `None`: the configured temperature.
    pub(crate) temperature: Option<f32>,
}

/// Generate a complete (non-streaming) completion for `prompt`, using MTP
/// speculative decoding when configured and no images are attached.
///
/// `reply` is the chat format the reply is written in: its preserved tokens (markers the reply
/// parser reads) are written out as text and its reasoning is counted in
/// [`Usage::reasoning_tokens`]. A raw completion passes `None`. The thinking budget is not
/// applied here.
pub(crate) fn generate<'m>(
    models: Models<'m>,
    cfg: &LlamaCppConfig,
    prompt: &str,
    reply: Option<&ChatTemplateResult>,
    limits: OutputParams,
    media: MediaInputs<'_>,
    mut slot: Option<&mut TargetSlot<'m>>,
) -> Result<GeneratedText, LLMError> {
    let result = generate_inner(
        models,
        cfg,
        prompt,
        reply,
        limits,
        media,
        slot.as_deref_mut(),
    );
    release_after_failure(slot, &result);
    result
}

/// A request that fails while it processes or generates leaves the kept context in an
/// unknown state: release it. A request that was refused before it touched the
/// context (`InvalidRequest`) leaves it alone.
pub(crate) fn release_after_failure<T>(
    slot: Option<&mut TargetSlot<'_>>,
    result: &Result<T, LLMError>,
) {
    if let (Some(slot), Err(err)) = (slot, result)
        && !matches!(err, LLMError::InvalidRequest(_))
    {
        slot.release();
    }
}

fn generate_inner<'a, 'm>(
    models: Models<'m>,
    cfg: &LlamaCppConfig,
    prompt: &str,
    reply: Option<&ChatTemplateResult>,
    limits: OutputParams,
    media: MediaInputs<'_>,
    slot: Option<&'a mut TargetSlot<'m>>,
) -> Result<GeneratedText, LLMError> {
    let OutputParams {
        max_tokens,
        max_tokens_source,
        temperature,
    } = limits;
    let model = models.target;
    let MediaInputs {
        ctx: mm_ctx,
        bitmaps,
    } = media;
    let preserved_tokens = reply.map_or(&[][..], |reply| reply.preserved_tokens.as_slice());
    let mut reasoning = reply.map(ChatTemplateResult::reasoning_counter);
    if cfg.speculative.is_some() && bitmaps.is_empty() {
        let mut output = String::new();
        let mut decoder = encoding_rs::UTF_8.new_decoder();
        let preserved = preserved_token_set(model, preserved_tokens);
        let stats = crate::mtp::run_mtp(
            models,
            cfg,
            crate::mtp::MtpRequest {
                prompt,
                limits,
                sampler: None,
            },
            slot,
            Cancel::never(),
            |token| {
                let piece = decode_token_piece(model, &mut decoder, &preserved, token)?;
                if let Some(reasoning) = reasoning.as_mut() {
                    reasoning.observe(&piece);
                }
                output.push_str(&piece);
                Ok(None)
            },
        )?;
        let (output_tokens, reasoning_tokens) = split_reasoning(&reasoning, stats.output_tokens);
        return Ok(GeneratedText {
            text: output,
            usage: Usage {
                input_tokens: stats.input_tokens,
                output_tokens,
                cache_read: stats.cache_read,
                cache_write: 0,
                reasoning_tokens,
                cache_write_tiers: None,
            },
            termination: stats.termination,
        });
    }
    if cfg.speculative.is_some() && !bitmaps.is_empty() {
        log::warn!("MTP is disabled for multimodal requests");
    }
    let backend = llama_backend()?;

    // Validate: if bitmaps provided, must have mm_ctx
    if !bitmaps.is_empty() && mm_ctx.is_none() {
        return Err(LLMError::InvalidRequest(
            "Images provided but model does not support multimodal input. \
             Configure mmproj_path or use a vision-capable model."
                .into(),
        ));
    }

    let settings = ContextSettings::from_config(cfg);
    let sampling_params = SamplingParams::from_config(cfg, temperature);
    let backend_sampling = cfg.backend_sampling.unwrap_or(false);
    let media_run = mm_ctx.is_some() && !bitmaps.is_empty();
    let n_batch: usize;
    // `max_tokens`; a default one capped at what the context has left after the prompt.
    let output_budget: u32;
    let n_past: i32;
    let input_tokens: usize;
    let cache_read: usize;
    let mut holder: Holder<'_, 'm>;

    if media_run || backend_sampling {
        // Requests the prompt cache does not cover are processed whole in a context
        // of their own. The prompt is tokenized and checked first: the context is
        // sized from it, and a refused request leaves the kept context alone. The
        // kept context is released right before the new one is created, so two are
        // never alive.
        let mut mm_guard = match mm_ctx.filter(|_| media_run) {
            Some(mm_ctx) => Some(mm_ctx.lock()?),
            None => None,
        };
        let (chunks, tokens) = match mm_guard.as_deref() {
            Some(mm) => (Some(tokenize_media(mm, prompt, cfg, bitmaps)?), Vec::new()),
            None => (None, tokenize_text(model, cfg, prompt)?),
        };
        let total_tokens = chunks
            .as_ref()
            .map_or(tokens.len(), |chunks| chunks.total_tokens());

        // Early exit for max_tokens=0
        if max_tokens == 0 {
            return Ok(GeneratedText {
                text: String::new(),
                usage: Usage {
                    input_tokens: total_tokens as u32,
                    output_tokens: 0,
                    cache_read: 0,
                    cache_write: 0,
                    reasoning_tokens: 0,
                    cache_write_tiers: None,
                },
                termination: GenerationTermination::MaxTokens,
            });
        }

        let own = request_context(
            cfg,
            model,
            &settings,
            total_tokens,
            max_tokens,
            max_tokens_source,
            mm_ctx.is_some(),
        )?;
        output_budget = own.max_tokens;
        if let (Some(chunks), Some(mm)) = (&chunks, mm_guard.as_deref()) {
            check_media_chunks(mm, chunks, settings.n_ubatch(own.n_batch, true) as usize)?;
        }
        if let Some(slot) = slot {
            slot.release();
        }
        let samplers = backend_sampling.then(|| build_standard_sampler(model, &sampling_params));
        let mut ctx = new_target_context(models, &backend, own.params, samplers, &cfg.lora)
            .map_err(|err| {
                err.into_llm_error(|e| context_creation_error(model, cfg, own.n_ctx, e))
            })?;

        // Evaluate the prompt (text and media encoding).
        let n_past_own = match (&chunks, mm_guard.as_deref_mut()) {
            (Some(chunks), Some(mm)) => chunks
                .eval_chunks(
                    mm,
                    &mut ctx,
                    0, // n_past starts at 0
                    0, // seq_id
                    own.n_batch as i32,
                    true, // logits_last
                )
                .map_err(|e| LLMError::ProviderError(format!("MTMD evaluation failed: {}", e)))?,
            _ => {
                decode_prompt_tokens(&mut ctx, &tokens, own.n_batch as usize, model, cfg)?;
                tokens.len() as i32
            }
        };
        n_batch = own.n_batch as usize;
        n_past = n_past_own;
        input_tokens = total_tokens;
        cache_read = 0;
        holder = Holder::own(ctx);
    } else {
        let tokens = tokenize_text(model, cfg, prompt)?;
        // Early exit for max_tokens=0
        if max_tokens == 0 {
            return Ok(GeneratedText {
                text: String::new(),
                usage: Usage {
                    input_tokens: tokens.len() as u32,
                    output_tokens: 0,
                    cache_read: 0,
                    cache_write: 0,
                    reasoning_tokens: 0,
                    cache_write_tiers: None,
                },
                termination: GenerationTermination::MaxTokens,
            });
        }
        let own = request_context(
            cfg,
            model,
            &settings,
            tokens.len(),
            max_tokens,
            max_tokens_source,
            mm_ctx.is_some(),
        )?;
        output_budget = own.max_tokens;
        let text =
            acquire_text_context(models, cfg, &backend, own, &tokens, slot, Cancel::never())?;
        n_batch = text.n_batch;
        n_past = tokens.len() as i32;
        input_tokens = text.prepared.processed;
        cache_read = text.prepared.reused;
        holder = text.holder;
    }

    // UNIFIED GENERATION PHASE (identical for both paths)

    let params = sampling_params;
    let mut sampler = build_standard_sampler(model, &params);
    let allow_fallback = !backend_sampling && !params.is_explicit();
    let mut fallback_used = false;

    let kept = holder.kept();
    let mut n_cur = n_past;
    let n_len_total = n_cur + output_budget as i32;
    let mut batch = LlamaBatch::new(n_batch, 1);
    let mut output_tokens = 0u32;
    let mut output = String::new();
    let mut termination = GenerationTermination::MaxTokens;
    let mut decoder = encoding_rs::UTF_8.new_decoder();
    let preserved = preserved_token_set(model, preserved_tokens);
    while n_cur < n_len_total {
        let token = if backend_sampling {
            kept.ctx
                .sampled_token_ith(batch.n_tokens() - 1)
                .ok_or_else(|| {
                    LLMError::ProviderError("Backend sampler did not produce a token".into())
                })?
        } else {
            sampler.sample(&kept.ctx, batch.n_tokens() - 1)
        };
        if model.vocab().is_eog(token) {
            if output_tokens == 0 && allow_fallback && !fallback_used {
                sampler = build_fallback_sampler(params.seed);
                fallback_used = true;
                continue;
            }
            termination = GenerationTermination::Eog;
            break;
        }

        let chunk = decode_token_piece(model, &mut decoder, &preserved, token)?;
        if let Some(reasoning) = reasoning.as_mut() {
            reasoning.observe(&chunk);
        }
        output.push_str(&chunk);

        batch.clear();
        batch
            .add(token, n_cur, &[0], true)
            .map_err(|e| LLMError::ProviderError(e.to_string()))?;
        n_cur += 1;
        output_tokens += 1;

        kept.ctx
            .decode(&mut batch)
            .map_err(crate::context::decode_error)?;
        // The token is part of the context now.
        kept.tokens.push(token);
    }

    let (output_tokens, reasoning_tokens) = split_reasoning(&reasoning, output_tokens);
    Ok(GeneratedText {
        text: output,
        usage: Usage {
            input_tokens: input_tokens as u32,
            output_tokens,
            cache_read: cache_read as u32,
            cache_write: 0,
            reasoning_tokens,
            cache_write_tiers: None,
        },
        termination,
    })
}

/// `(output_tokens, reasoning_tokens)`; without a reply format nothing is reasoning.
fn split_reasoning(
    reasoning: &Option<crate::common_chat::ReasoningTokenCounter>,
    output_tokens: u32,
) -> (u32, u32) {
    reasoning.as_ref().map_or((output_tokens, 0), |reasoning| {
        reasoning.split(output_tokens)
    })
}

/// Generate text with streaming, routing thinking tokens to `StreamChunk::Thinking`.
///
/// Uses a Rust-side incremental parser so `<think>` protocol text is emitted as
/// [`querymt::chat::StreamChunk::Thinking`] while regular content is emitted as
/// [`querymt::chat::StreamChunk::Text`]. No grammar or tool-call handling is performed.
///
/// When `mm_ctx` and `bitmaps` are provided the function uses MTMD tokenization and
/// evaluation so that image data is encoded into the KV-cache before generation begins.
/// A probe for a consumer of `tx` that is gone (its receiver dropped), which llama.cpp may
/// poll from a backend thread while it computes a prompt batch.
///
/// The probe holds a clone of the sender, and the receiver sees the end of the stream only
/// once every sender is dropped: it must not outlive the request. The preparation removes
/// it from the context before it returns.
pub(crate) fn consumer_gone<T: Send + 'static>(tx: &mpsc::UnboundedSender<T>) -> AbortProbe {
    let tx = tx.clone();
    Arc::new(move || tx.is_closed())
}

/// The prompt in `result` must already contain the media marker tokens at the correct
/// positions (injected by `messages_to_json` → `apply_template_for_thinking`).
pub(crate) fn generate_streaming_with_thinking<'m>(
    models: Models<'m>,
    cfg: &LlamaCppConfig,
    result: &ChatTemplateResult,
    limits: OutputParams,
    tx: &mpsc::UnboundedSender<Result<querymt::chat::StreamChunk, LLMError>>,
    media: MediaInputs<'_>,
    mut slot: Option<&mut TargetSlot<'m>>,
) -> Result<(Usage, GenerationTermination), LLMError> {
    let outcome =
        generate_streaming_inner(models, cfg, result, limits, tx, media, slot.as_deref_mut());
    release_after_failure(slot, &outcome);
    outcome
}

fn generate_streaming_inner<'a, 'm>(
    models: Models<'m>,
    cfg: &LlamaCppConfig,
    result: &ChatTemplateResult,
    limits: OutputParams,
    tx: &mpsc::UnboundedSender<Result<querymt::chat::StreamChunk, LLMError>>,
    media: MediaInputs<'_>,
    slot: Option<&'a mut TargetSlot<'m>>,
) -> Result<(Usage, GenerationTermination), LLMError> {
    let OutputParams {
        max_tokens,
        max_tokens_source,
        temperature,
    } = limits;
    let model = models.target;
    let MediaInputs {
        ctx: mm_ctx,
        bitmaps,
    } = media;
    if cfg.speculative.is_some() && bitmaps.is_empty() {
        let mut stream_state = result.streaming_state();
        let mut reasoning = result.reasoning_counter();
        let mut decoder = encoding_rs::UTF_8.new_decoder();
        let preserved = preserved_token_set(model, &result.preserved_tokens);
        let gone = consumer_gone(tx);
        let stats = crate::mtp::run_mtp(
            models,
            cfg,
            crate::mtp::MtpRequest {
                prompt: &result.prompt,
                limits,
                sampler: None,
            },
            slot,
            // The consumer is checked before and during each prompt batch.
            Cancel::with_probe(&gone),
            |token| {
                let piece = decode_token_piece(model, &mut decoder, &preserved, token)?;
                reasoning.observe(&piece);
                for delta in stream_state.update(&piece, true) {
                    let chunk = match delta {
                        ParsedDelta::Content(v) => querymt::chat::StreamChunk::Text(v),
                        ParsedDelta::Thinking(v) => querymt::chat::StreamChunk::Thinking(v),
                    };
                    if tx.unbounded_send(Ok(chunk)).is_err() {
                        return Ok(Some(GenerationTermination::ConsumerClosed));
                    }
                }
                Ok(None)
            },
        )?;
        for delta in stream_state.finish() {
            let chunk = match delta {
                ParsedDelta::Content(v) => querymt::chat::StreamChunk::Text(v),
                ParsedDelta::Thinking(v) => querymt::chat::StreamChunk::Thinking(v),
            };
            let _ = tx.unbounded_send(Ok(chunk));
        }
        let (output_tokens, reasoning_tokens) = reasoning.split(stats.output_tokens);
        return Ok((
            Usage {
                input_tokens: stats.input_tokens,
                output_tokens,
                cache_read: stats.cache_read,
                cache_write: 0,
                reasoning_tokens,
                cache_write_tiers: None,
            },
            stats.termination,
        ));
    }
    let backend = llama_backend()?;

    // Validate: bitmaps require a multimodal context.
    if !bitmaps.is_empty() && mm_ctx.is_none() {
        return Err(LLMError::InvalidRequest(
            "Images provided but model does not support multimodal input. \
             Configure mmproj_path or use a vision-capable model."
                .into(),
        ));
    }

    let settings = ContextSettings::from_config(cfg);
    let n_batch: usize;
    // `max_tokens`; a default one capped at what the context has left after the prompt.
    let output_budget: u32;
    let n_past: i32;
    let input_tokens: usize;
    let cache_read: usize;
    let mut holder: Holder<'_, 'm>;
    // Checked before and during each prompt batch: a consumer that has gone stops the
    // preparation.
    let gone = consumer_gone(tx);

    if let Some(mm_ctx) = mm_ctx.filter(|_| !bitmaps.is_empty()) {
        // Requests with media are processed whole in a context of their own. The
        // prompt is tokenized and checked first: the context is sized from it, and a
        // refused request leaves the kept context alone. The kept context is released
        // right before the new one is created, so two are never alive.
        log::debug!(
            "generate_streaming_with_thinking: MTMD tokenization with {} bitmap(s)",
            bitmaps.len()
        );
        let mut mm_ctx = mm_ctx.lock()?;
        let chunks = tokenize_media(&mm_ctx, &result.prompt, cfg, bitmaps)?;
        let total_tokens = chunks.total_tokens();

        if max_tokens == 0 {
            return Ok((
                Usage {
                    input_tokens: total_tokens as u32,
                    output_tokens: 0,
                    cache_read: 0,
                    cache_write: 0,
                    reasoning_tokens: 0,
                    cache_write_tiers: None,
                },
                GenerationTermination::MaxTokens,
            ));
        }

        let own = request_context(
            cfg,
            model,
            &settings,
            total_tokens,
            max_tokens,
            max_tokens_source,
            true,
        )?;
        output_budget = own.max_tokens;
        check_media_chunks(
            &mm_ctx,
            &chunks,
            settings.n_ubatch(own.n_batch, true) as usize,
        )?;
        if let Some(slot) = slot {
            slot.release();
        }
        let mut ctx =
            new_target_context(models, &backend, own.params, None, &cfg.lora).map_err(|err| {
                err.into_llm_error(|e| context_creation_error(model, cfg, own.n_ctx, e))
            })?;

        let past = chunks
            .eval_chunks(
                &mut mm_ctx,
                &mut ctx,
                0, // n_past starts at 0
                0, // seq_id
                own.n_batch as i32,
                true, // logits_last
            )
            .map_err(|e| LLMError::ProviderError(format!("MTMD evaluation failed: {}", e)))?;
        n_batch = own.n_batch as usize;
        n_past = past;
        input_tokens = total_tokens;
        cache_read = 0;
        holder = Holder::own(ctx);
    } else {
        // Text-only path: standard tokenization.
        let tokens = tokenize_text(model, cfg, &result.prompt)?;
        if max_tokens == 0 {
            return Ok((
                Usage {
                    input_tokens: tokens.len() as u32,
                    output_tokens: 0,
                    cache_read: 0,
                    cache_write: 0,
                    reasoning_tokens: 0,
                    cache_write_tiers: None,
                },
                GenerationTermination::MaxTokens,
            ));
        }
        let own = request_context(
            cfg,
            model,
            &settings,
            tokens.len(),
            max_tokens,
            max_tokens_source,
            mm_ctx.is_some(),
        )?;
        output_budget = own.max_tokens;
        let text = acquire_text_context(
            models,
            cfg,
            &backend,
            own,
            &tokens,
            slot,
            Cancel::with_probe(&gone),
        )?;
        n_batch = text.n_batch;
        n_past = tokens.len() as i32;
        input_tokens = text.prepared.processed;
        cache_read = text.prepared.reused;
        let cancelled = text.prepared.cancelled;
        holder = text.holder;
        if cancelled {
            // The consumer went away while the prompt was processed; what was
            // processed stays in the kept context.
            return Ok((
                Usage {
                    input_tokens: input_tokens as u32,
                    output_tokens: 0,
                    cache_read: cache_read as u32,
                    cache_write: 0,
                    reasoning_tokens: 0,
                    cache_write_tiers: None,
                },
                GenerationTermination::ConsumerClosed,
            ));
        }
    }
    let mut batch = LlamaBatch::new(n_batch, 1);

    let mut stream_state = result.streaming_state();

    let params = SamplingParams::from_config(cfg, temperature);
    let mut sampler = build_standard_sampler(model, &params);
    let allow_fallback = !params.is_explicit();
    let mut fallback_used = false;

    let kept = holder.kept();
    let mut n_cur = n_past;
    let n_len_total = n_past + output_budget as i32;
    let mut output_tokens = 0u32;
    let mut reasoning = result.reasoning_counter();
    let mut termination = GenerationTermination::MaxTokens;
    let mut decoder = encoding_rs::UTF_8.new_decoder();
    let preserved = preserved_token_set(model, &result.preserved_tokens);
    let mut thinking_budget = thinking_budget_for(
        model,
        cfg.effective_thinking_budget(),
        result,
        output_budget,
    );

    while n_cur < n_len_total {
        // Checked at every token, not only when the parser has text to send: tokens
        // the parser holds back (a partial marker, thinking it buffers) would
        // otherwise keep generating for a consumer that is gone. What was decoded
        // stays in the context.
        if tx.is_closed() {
            termination = GenerationTermination::ConsumerClosed;
            break;
        }
        let token = sampler.sample(&kept.ctx, batch.n_tokens() - 1);
        if model.vocab().is_eog(token) {
            if output_tokens == 0 && allow_fallback && !fallback_used {
                sampler = build_fallback_sampler(params.seed);
                fallback_used = true;
                continue;
            }
            termination = GenerationTermination::Eog;
            break;
        }

        let chunk = decode_token_piece(model, &mut decoder, &preserved, token)?;

        for delta in stream_state.update(&chunk, true) {
            let stream_chunk = match delta {
                ParsedDelta::Content(content) => querymt::chat::StreamChunk::Text(content),
                ParsedDelta::Thinking(thinking) => querymt::chat::StreamChunk::Thinking(thinking),
            };
            if tx.unbounded_send(Ok(stream_chunk)).is_err() {
                let (output_tokens, reasoning_tokens) = reasoning.split(output_tokens);
                return Ok((
                    Usage {
                        input_tokens: input_tokens as u32,
                        output_tokens,
                        cache_read: cache_read as u32,
                        cache_write: 0,
                        reasoning_tokens,
                        cache_write_tiers: None,
                    },
                    GenerationTermination::ConsumerClosed,
                ));
            }
        }

        batch.clear();
        batch
            .add(token, n_cur, &[0], true)
            .map_err(|e| LLMError::ProviderError(e.to_string()))?;
        n_cur += 1;
        output_tokens += 1;
        reasoning.observe(&chunk);

        kept.ctx
            .decode(&mut batch)
            .map_err(crate::context::decode_error)?;
        // The token is part of the context now.
        kept.tokens.push(token);

        if let Some(forced) = thinking_budget.as_mut().and_then(|b| b.observe(&chunk))
            && let Some(added) = force_text(
                model,
                kept,
                &mut batch,
                &mut sampler,
                forced,
                &mut n_cur,
                DecodeBounds {
                    n_batch,
                    n_len_total,
                },
            )?
        {
            output_tokens += added;
            reasoning.observe_forced(forced, added);
            for delta in stream_state.update(forced, true) {
                let stream_chunk = match delta {
                    ParsedDelta::Content(content) => querymt::chat::StreamChunk::Text(content),
                    ParsedDelta::Thinking(thinking) => {
                        querymt::chat::StreamChunk::Thinking(thinking)
                    }
                };
                let _ = tx.unbounded_send(Ok(stream_chunk));
            }
        }
    }

    for delta in stream_state.finish() {
        let stream_chunk = match delta {
            ParsedDelta::Content(content) => querymt::chat::StreamChunk::Text(content),
            ParsedDelta::Thinking(thinking) => querymt::chat::StreamChunk::Thinking(thinking),
        };
        if tx.unbounded_send(Ok(stream_chunk)).is_err() {
            break;
        }
    }

    let (output_tokens, reasoning_tokens) = reasoning.split(output_tokens);
    Ok((
        Usage {
            input_tokens: input_tokens as u32,
            output_tokens,
            cache_read: cache_read as u32,
            cache_write: 0,
            reasoning_tokens,
            cache_write_tiers: None,
        },
        termination,
    ))
}

#[cfg(test)]
mod decoding_tests {
    use super::decode_piece;

    #[test]
    fn preserves_utf8_split_across_tokens() {
        let mut decoder = encoding_rs::UTF_8.new_decoder();
        assert_eq!(decode_piece(&mut decoder, &[0xf0, 0x9f]).unwrap(), "");
        assert_eq!(decode_piece(&mut decoder, &[]).unwrap(), "");
        assert_eq!(
            decode_piece(&mut decoder, &[0x98, 0x80]).unwrap(),
            "\u{1f600}"
        );
        assert_eq!(decode_piece(&mut decoder, b" done").unwrap(), " done");
    }

    #[test]
    fn decodes_long_piece_after_incomplete_sequence() {
        let mut decoder = encoding_rs::UTF_8.new_decoder();
        assert_eq!(decode_piece(&mut decoder, &[0xe2]).unwrap(), "");
        let mut bytes = vec![0x82, 0xac];
        bytes.extend_from_slice(&vec![b'a'; 1024]);
        assert_eq!(
            decode_piece(&mut decoder, &bytes).unwrap(),
            format!("\u{20ac}{}", "a".repeat(1024))
        );
    }

    #[test]
    fn replaces_malformed_utf8_without_losing_following_text() {
        let mut decoder = encoding_rs::UTF_8.new_decoder();
        assert_eq!(
            decode_piece(&mut decoder, &[0xff, b'a']).unwrap(),
            "\u{fffd}a"
        );
        assert_eq!(decode_piece(&mut decoder, b"b").unwrap(), "b");
    }

    #[test]
    fn empty_piece_produces_no_text() {
        let mut decoder = encoding_rs::UTF_8.new_decoder();
        assert_eq!(decode_piece(&mut decoder, &[]).unwrap(), "");
    }
}
