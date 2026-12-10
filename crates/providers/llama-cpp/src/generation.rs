use crate::backend::llama_backend;
use crate::chat_format::ParsedDelta;
use crate::common_chat::ChatTemplateResult;
use crate::config::LlamaCppConfig;
use crate::context::{ContextSettings, DEFAULT_N_BATCH_CAP, estimate_context_memory};
use crate::lora::{Models, new_target_context};
use crate::messages;
use crate::multimodal::MediaInputs;
use crate::response::{GeneratedText, GenerationTermination};
use crate::text_context::{Holder, TargetSlot, TextContext, TextRequest, acquire_text};
use crate::tools::sampler::{SamplingParams, build_fallback_sampler, build_standard_sampler};
use futures::channel::mpsc;
use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::{LlamaChatMessage, LlamaModel};
use llama_cpp_2::mtmd::{MtmdBitmap, MtmdInputChunkType, MtmdInputText};
use querymt::Usage;
use querymt::chat::ChatMessage;
use querymt::error::LLMError;
use std::collections::HashSet;
use std::num::NonZeroU32;
use std::sync::Arc;

/// Build a prompt from chat messages using optional chat template.
pub(crate) fn build_prompt_with(
    model: &Arc<LlamaModel>,
    cfg: &LlamaCppConfig,
    messages: &[ChatMessage],
    use_chat_template: bool,
    media_marker: Option<&str>,
) -> Result<(String, bool), LLMError> {
    if !use_chat_template {
        let prompt = messages::messages_to_text(cfg, messages)?;
        return Ok((prompt, false));
    }

    // Try to use the JSON-based chat template approach for better consistency
    // with tool-aware conversations
    let (messages_json, _media_count) = messages::messages_to_json(cfg, messages, media_marker)?;
    let json_messages: Vec<serde_json::Value> = serde_json::from_str(&messages_json)
        .map_err(|e| LLMError::ProviderError(format!("Failed to parse messages JSON: {}", e)))?;

    // Convert JSON messages to LlamaChatMessage format
    let mut chat_messages = Vec::new();
    for json_msg in json_messages {
        let role = json_msg["role"]
            .as_str()
            .ok_or_else(|| LLMError::ProviderError("Missing role in message".into()))?
            .to_string();
        let content = json_msg["content"].as_str().unwrap_or("").to_string();
        chat_messages.push(
            LlamaChatMessage::new(role, content)
                .map_err(|e| LLMError::InvalidRequest(e.to_string()))?,
        );
    }

    if let Ok(template) = model.chat_template(cfg.chat_template.as_deref())
        && let Ok(prompt) = model.apply_chat_template(&template, &chat_messages, true)
    {
        return Ok((prompt, true));
    }

    // Fall back to simple text concatenation
    let prompt = messages::messages_to_text(cfg, messages)?;
    Ok((prompt, false))
}

/// Build a prompt using the configured use_chat_template setting.
pub(crate) fn build_prompt(
    model: &Arc<LlamaModel>,
    cfg: &LlamaCppConfig,
    messages: &[ChatMessage],
    media_marker: Option<&str>,
) -> Result<(String, bool), LLMError> {
    let use_chat_template = cfg.use_chat_template.unwrap_or(true);
    build_prompt_with(model, cfg, messages, use_chat_template, media_marker)
}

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

/// Feed `text` into the context as if the model had generated it, so the next
/// sampled token continues after it. Tokens are decoded in chunks of at most
/// `n_batch`. Returns the number of tokens added, or `None` when they would
/// not fit in the remaining output budget.
#[allow(clippy::too_many_arguments)]
pub(crate) fn force_text(
    model: &LlamaModel,
    ctx: &mut llama_cpp_2::context::LlamaContext<'_>,
    batch: &mut LlamaBatch,
    n_batch: usize,
    sampler: &mut impl crate::tools::sampler::AcceptToken,
    text: &str,
    n_cur: &mut i32,
    n_len_total: i32,
    held: &mut Vec<llama_cpp_2::token::LlamaToken>,
) -> Result<Option<u32>, LLMError> {
    let tokens = model.vocab().tokenize(text.as_bytes(), false, true);
    if tokens.is_empty() || *n_cur + tokens.len() as i32 >= n_len_total {
        return Ok(None);
    }
    let last = tokens.len() - 1;
    let mut index = 0;
    for chunk in tokens.chunks(n_batch.max(1)) {
        batch.clear();
        for token in chunk {
            batch
                .add(*token, *n_cur, &[0], index == last)
                .map_err(|e| LLMError::ProviderError(e.to_string()))?;
            *n_cur += 1;
            index += 1;
            sampler.accept_token(*token);
        }
        ctx.decode(batch).map_err(crate::context::decode_error)?;
        held.extend_from_slice(chunk);
    }
    log::debug!(
        "thinking_budget spent; forced end of reasoning ({} tokens)",
        tokens.len()
    );
    Ok(Some(tokens.len() as u32))
}

/// Tokenize the template's preserved tokens and keep those that map to a
/// single token, so they are rendered even when they are special tokens.
fn preserved_token_set(
    model: &Arc<LlamaModel>,
    result: Option<&ChatTemplateResult>,
) -> HashSet<llama_cpp_2::token::LlamaToken> {
    let mut preserved = HashSet::new();
    if let Some(result) = result {
        for token_str in &result.preserved_tokens {
            let tokens = model.vocab().tokenize(token_str.as_bytes(), false, true);
            if tokens.len() == 1 {
                preserved.insert(tokens[0]);
            }
        }
    }
    preserved
}

/// Get a context that holds `tokens` for the text paths: the kept context prepared for
/// them, or a context of their own when there is no `slot`. Errors are worded like the
/// context creation and prompt decoding they replace.
#[allow(clippy::too_many_arguments)]
pub(crate) fn acquire_text_context<'a, 'm>(
    models: Models<'m>,
    cfg: &LlamaCppConfig,
    backend: &llama_cpp_2::llama_backend::LlamaBackend,
    ctx_params: LlamaContextParams,
    effective_n_ctx: u32,
    tokens: &[llama_cpp_2::token::LlamaToken],
    max_tokens: u32,
    slot: Option<&'a mut TargetSlot<'m>>,
    cancelled: &dyn Fn() -> bool,
) -> Result<TextContext<'a, 'm>, LLMError> {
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

/// Generate a complete (non-streaming) completion for `prompt`, using MTP
/// speculative decoding when configured and no images are attached.
pub(crate) fn generate<'m>(
    models: Models<'m>,
    cfg: &LlamaCppConfig,
    prompt: &str,
    max_tokens: u32,
    temperature: Option<f32>,
    media: MediaInputs<'_>,
    mut slot: Option<&mut TargetSlot<'m>>,
) -> Result<GeneratedText, LLMError> {
    let result = generate_inner(
        models,
        cfg,
        prompt,
        max_tokens,
        temperature,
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
    max_tokens: u32,
    temperature: Option<f32>,
    media: MediaInputs<'_>,
    slot: Option<&'a mut TargetSlot<'m>>,
) -> Result<GeneratedText, LLMError> {
    let model = models.target;
    let MediaInputs {
        ctx: mm_ctx,
        bitmaps,
    } = media;
    if cfg.speculative.is_some() && bitmaps.is_empty() {
        let mut output = String::new();
        let mut decoder = encoding_rs::UTF_8.new_decoder();
        let preserved = preserved_token_set(model, None);
        let stats = crate::mtp::run_mtp(
            models,
            cfg,
            prompt,
            max_tokens,
            temperature,
            None,
            slot,
            &|| false,
            |token| {
                output.push_str(&decode_token_piece(model, &mut decoder, &preserved, token)?);
                Ok(None)
            },
        )?;
        return Ok(GeneratedText {
            text: output,
            usage: Usage {
                input_tokens: stats.input_tokens,
                output_tokens: stats.output_tokens,
                cache_read: stats.cache_read,
                cache_write: 0,
                reasoning_tokens: 0,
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
    let mut ctx_params = LlamaContextParams::default();
    let effective_n_ctx;
    let effective_n_batch;
    if let Some(n_ctx) = cfg.n_ctx {
        let n_ctx = NonZeroU32::new(n_ctx)
            .ok_or_else(|| LLMError::InvalidRequest("n_ctx must be greater than zero".into()))?;
        let n_batch = settings.n_batch(n_ctx.get());
        let n_ubatch = settings.n_ubatch(n_batch, mm_ctx.is_some());
        ctx_params = ctx_params.with_n_ctx(Some(n_ctx));
        ctx_params = ctx_params.with_n_batch(n_batch);
        ctx_params = ctx_params.with_n_ubatch(n_ubatch);
        effective_n_ctx = n_ctx.get();
        effective_n_batch = n_batch;
    } else {
        effective_n_ctx = 0; // will use llama.cpp default
        effective_n_batch = DEFAULT_N_BATCH_CAP;
    }
    if let Some(n_threads) = cfg.n_threads {
        ctx_params = ctx_params.with_n_threads(n_threads);
    }
    if let Some(n_threads_batch) = cfg.n_threads_batch {
        ctx_params = ctx_params.with_n_threads_batch(n_threads_batch);
    }
    ctx_params = settings.apply(ctx_params)?;

    let sampling_params = SamplingParams::from_config(cfg, temperature);
    let backend_sampling = cfg.backend_sampling.unwrap_or(false);
    let samplers = backend_sampling.then(|| build_standard_sampler(model, &sampling_params));
    let media_run = mm_ctx.is_some() && !bitmaps.is_empty();
    let n_batch: usize;
    let n_past: i32;
    let input_tokens: usize;
    let cache_read: usize;
    let mut holder: Holder<'_, 'm>;

    if media_run || backend_sampling {
        // Requests the prompt cache does not cover are processed whole in a context
        // of their own. The kept context is released first, so two are never alive.
        if let Some(slot) = slot {
            slot.release();
        }
        let mut ctx = new_target_context(models, &backend, ctx_params, samplers, &cfg.lora).map_err(
        |err| {
            err.into_llm_error(|e| {
                let n = if effective_n_ctx > 0 {
                    effective_n_ctx
                } else {
                    512
                };
                let est = estimate_context_memory(model, cfg, n);
                LLMError::ProviderError(format!(
                    "Failed to create context: {}. {}\nTry reducing n_ctx or using KV cache quantization.",
                    e,
                    est.summary()
                ))
            })
        },
    )?;

        let n_ctx_total_old = ctx.n_ctx() as i32;
        let n_batch_old = settings.n_batch(n_ctx_total_old as u32);

        // UNIFIED TOKENIZATION AND EVALUATION
        let (n_past_old, input_tokens_old) = if let Some(mm_ctx) =
            mm_ctx.filter(|_| !bitmaps.is_empty())
        {
            // Multimodal path: use MTMD tokenization
            let input_text = MtmdInputText {
                text: prompt.to_string(),
                add_special: cfg.add_bos.unwrap_or(true),
                parse_special: true,
            };

            let bitmap_refs: Vec<&MtmdBitmap> = bitmaps.iter().collect();
            let mut mm_ctx = mm_ctx.lock()?;
            let chunks = mm_ctx
                .tokenize(input_text, &bitmap_refs)
                .map_err(|e| LLMError::ProviderError(format!("MTMD tokenization failed: {}", e)))?;

            let total_tokens = chunks.total_tokens();

            // Validate that each media chunk fits within n_ubatch.
            // Vision models (Qwen-VL, LLaVA, etc.) use non-causal attention for
            // image decoding, requiring all image tokens in a single ubatch.
            let n_ubatch = settings.n_ubatch(effective_n_batch, true) as usize;
            for i in 0..chunks.len() {
                if let Some(chunk) = chunks.get(i)
                    && chunk.chunk_type() != MtmdInputChunkType::Text
                {
                    let img_tokens = chunk.n_tokens();
                    if img_tokens > n_ubatch {
                        return Err(LLMError::InvalidRequest(format!(
                            "Image produces {img_tokens} tokens but n_ubatch is {n_ubatch}. \
                         Increase n_batch/n_ubatch or use a lower-resolution image."
                        )));
                    }
                }
            }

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

            // Check if we fit in context
            let n_len_total = total_tokens as i32 + max_tokens as i32;
            if n_len_total > n_ctx_total_old {
                return Err(LLMError::InvalidRequest(format!(
                    "Prompt + max_tokens ({}) exceeds context window ({})",
                    n_len_total, n_ctx_total_old
                )));
            }

            // Evaluate chunks (handles both text and image encoding)
            let n_past = chunks
                .eval_chunks(
                    &mut mm_ctx,
                    &mut ctx,
                    0, // n_past starts at 0
                    0, // seq_id
                    n_batch_old as i32,
                    true, // logits_last
                )
                .map_err(|e| LLMError::ProviderError(format!("MTMD evaluation failed: {}", e)))?;

            (n_past, total_tokens)
        } else {
            // Text-only path: standard tokenization
            let add_bos = cfg.add_bos.unwrap_or(true);
            let tokens = model.vocab().tokenize(prompt.as_bytes(), add_bos, true);

            if tokens.is_empty() {
                return Err(LLMError::InvalidRequest(
                    "Prompt tokenization resulted in an empty sequence".into(),
                ));
            }

            let input_tokens = tokens.len();

            // Early exit for max_tokens=0
            if max_tokens == 0 {
                return Ok(GeneratedText {
                    text: String::new(),
                    usage: Usage {
                        input_tokens: input_tokens as u32,
                        output_tokens: 0,
                        cache_read: 0,
                        cache_write: 0,
                        reasoning_tokens: 0,
                        cache_write_tiers: None,
                    },
                    termination: GenerationTermination::MaxTokens,
                });
            }

            // Check if we fit in context
            let n_len_total = tokens.len() as i32 + max_tokens as i32;
            if n_len_total > n_ctx_total_old {
                return Err(LLMError::InvalidRequest(format!(
                    "Prompt + max_tokens ({}) exceeds context window ({})",
                    n_len_total, n_ctx_total_old
                )));
            }

            // Decode prompt in chunks (standard batched decode)
            let mut batch = LlamaBatch::new(n_batch_old as usize, 1);
            let last_index = tokens.len().saturating_sub(1);

            for chunk_start in (0..tokens.len()).step_by(n_batch_old as usize) {
                batch.clear();
                let chunk_end = (chunk_start + n_batch_old as usize).min(tokens.len());
                for (i, &token) in tokens.iter().enumerate().take(chunk_end).skip(chunk_start) {
                    let is_last = i == last_index;
                    batch
                        .add(token, i as i32, &[0], is_last)
                        .map_err(|e| LLMError::ProviderError(e.to_string()))?;
                }
                ctx.decode(&mut batch).map_err(|e| {
                    let est = estimate_context_memory(model, cfg, n_ctx_total_old as u32);
                    LLMError::ProviderError(format!(
                        "Failed to decode prompt batch (n_ctx={}): {}. {}",
                        n_ctx_total_old,
                        e,
                        est.summary()
                    ))
                })?;
            }

            (tokens.len() as i32, input_tokens)
        };
        let (past, input) = (n_past_old, input_tokens_old);
        n_batch = n_batch_old as usize;
        n_past = past;
        input_tokens = input;
        cache_read = 0;
        holder = Holder::own(ctx);
    } else {
        let add_bos = cfg.add_bos.unwrap_or(true);
        let tokens = model.vocab().tokenize(prompt.as_bytes(), add_bos, true);
        if tokens.is_empty() {
            return Err(LLMError::InvalidRequest(
                "Prompt tokenization resulted in an empty sequence".into(),
            ));
        }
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
        let text = acquire_text_context(
            models,
            cfg,
            &backend,
            ctx_params,
            effective_n_ctx,
            &tokens,
            max_tokens,
            slot,
            &|| false,
        )?;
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
    let n_len_total = n_cur + max_tokens as i32;
    let mut batch = LlamaBatch::new(n_batch, 1);
    let mut output_tokens = 0u32;
    let mut output = String::new();
    let mut termination = GenerationTermination::MaxTokens;
    let mut decoder = encoding_rs::UTF_8.new_decoder();
    let preserved = preserved_token_set(model, None);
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

    Ok(GeneratedText {
        text: output,
        usage: Usage {
            input_tokens: input_tokens as u32,
            output_tokens,
            cache_read: cache_read as u32,
            cache_write: 0,
            reasoning_tokens: 0,
            cache_write_tiers: None,
        },
        termination,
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
/// The prompt in `result` must already contain the media marker tokens at the correct
/// positions (injected by `messages_to_json` → `apply_template_for_thinking`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn generate_streaming_with_thinking<'m>(
    models: Models<'m>,
    cfg: &LlamaCppConfig,
    result: &ChatTemplateResult,
    max_tokens: u32,
    temperature: Option<f32>,
    tx: &mpsc::UnboundedSender<Result<querymt::chat::StreamChunk, LLMError>>,
    media: MediaInputs<'_>,
    mut slot: Option<&mut TargetSlot<'m>>,
) -> Result<(Usage, GenerationTermination), LLMError> {
    let outcome = generate_streaming_inner(
        models,
        cfg,
        result,
        max_tokens,
        temperature,
        tx,
        media,
        slot.as_deref_mut(),
    );
    release_after_failure(slot, &outcome);
    outcome
}

#[allow(clippy::too_many_arguments)]
fn generate_streaming_inner<'a, 'm>(
    models: Models<'m>,
    cfg: &LlamaCppConfig,
    result: &ChatTemplateResult,
    max_tokens: u32,
    temperature: Option<f32>,
    tx: &mpsc::UnboundedSender<Result<querymt::chat::StreamChunk, LLMError>>,
    media: MediaInputs<'_>,
    slot: Option<&'a mut TargetSlot<'m>>,
) -> Result<(Usage, GenerationTermination), LLMError> {
    let model = models.target;
    let MediaInputs {
        ctx: mm_ctx,
        bitmaps,
    } = media;
    if cfg.speculative.is_some() && bitmaps.is_empty() {
        let mut stream_state = result.streaming_state();
        let mut reasoning = result.reasoning_counter();
        let mut decoder = encoding_rs::UTF_8.new_decoder();
        let preserved = preserved_token_set(model, Some(result));
        let stats = crate::mtp::run_mtp(
            models,
            cfg,
            &result.prompt,
            max_tokens,
            temperature,
            None,
            slot,
            // The consumer is checked before each prompt batch.
            &|| tx.is_closed(),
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
    let mut ctx_params = LlamaContextParams::default();
    let effective_n_ctx;
    let effective_n_batch;
    if let Some(n_ctx) = cfg.n_ctx {
        let n_ctx = NonZeroU32::new(n_ctx)
            .ok_or_else(|| LLMError::InvalidRequest("n_ctx must be greater than zero".into()))?;
        let n_batch = settings.n_batch(n_ctx.get());
        let n_ubatch = settings.n_ubatch(n_batch, mm_ctx.is_some());
        ctx_params = ctx_params.with_n_ctx(Some(n_ctx));
        ctx_params = ctx_params.with_n_batch(n_batch);
        ctx_params = ctx_params.with_n_ubatch(n_ubatch);
        effective_n_ctx = n_ctx.get();
        effective_n_batch = n_batch;
    } else {
        effective_n_ctx = 0; // will use llama.cpp default
        effective_n_batch = DEFAULT_N_BATCH_CAP;
    }
    if let Some(n_threads) = cfg.n_threads {
        ctx_params = ctx_params.with_n_threads(n_threads);
    }
    if let Some(n_threads_batch) = cfg.n_threads_batch {
        ctx_params = ctx_params.with_n_threads_batch(n_threads_batch);
    }
    ctx_params = settings.apply(ctx_params)?;

    let n_batch: usize;
    let n_past: i32;
    let input_tokens: usize;
    let cache_read: usize;
    let mut holder: Holder<'_, 'm>;
    // Checked before each prompt batch: a consumer that has gone stops the preparation.
    let gone = || tx.is_closed();

    if let Some(mm_ctx) = mm_ctx.filter(|_| !bitmaps.is_empty()) {
        // Requests with media are processed whole in a context of their own. The kept
        // context is released first, so two are never alive.
        if let Some(slot) = slot {
            slot.release();
        }
        let mut ctx =
            new_target_context(models, &backend, ctx_params, None, &cfg.lora).map_err(|err| {
                err.into_llm_error(|e| {
                    let n = if effective_n_ctx > 0 {
                        effective_n_ctx
                    } else {
                        512
                    };
                    let est = estimate_context_memory(model, cfg, n);
                    LLMError::ProviderError(format!(
                        "Failed to create context: {}. {}\n\
                     Try reducing n_ctx or using KV cache quantization.",
                        e,
                        est.summary()
                    ))
                })
            })?;

        let n_ctx_total = ctx.n_ctx() as i32;
        let n_batch_local = settings.n_batch(n_ctx_total as u32) as usize;
        let (past, input) = {
            // Multimodal path: use MTMD tokenization so image embeddings are encoded.
            let input_text = MtmdInputText {
                text: result.prompt.clone(),
                add_special: cfg.add_bos.unwrap_or(true),
                parse_special: true,
            };

            let bitmap_refs: Vec<&MtmdBitmap> = bitmaps.iter().collect();
            log::debug!(
                "generate_streaming_with_thinking: MTMD tokenization with {} bitmap(s)",
                bitmap_refs.len()
            );
            let mut mm_ctx = mm_ctx.lock()?;
            let chunks = mm_ctx
                .tokenize(input_text, &bitmap_refs)
                .map_err(|e| LLMError::ProviderError(format!("MTMD tokenization failed: {}", e)))?;

            let total_tokens = chunks.total_tokens();

            // Validate that each media chunk fits within n_ubatch.
            // Vision models (Qwen-VL, LLaVA, etc.) use non-causal attention for
            // image decoding, requiring all image tokens in a single ubatch.
            let n_ubatch = settings.n_ubatch(effective_n_batch, true) as usize;
            for i in 0..chunks.len() {
                if let Some(chunk) = chunks.get(i)
                    && chunk.chunk_type() != MtmdInputChunkType::Text
                {
                    let img_tokens = chunk.n_tokens();
                    if img_tokens > n_ubatch {
                        return Err(LLMError::InvalidRequest(format!(
                            "Image produces {img_tokens} tokens but n_ubatch is {n_ubatch}. \
                         Increase n_batch/n_ubatch or use a lower-resolution image."
                        )));
                    }
                }
            }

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

            let n_len_total = total_tokens as i32 + max_tokens as i32;
            if n_len_total > n_ctx_total {
                return Err(LLMError::InvalidRequest(format!(
                    "Prompt + max_tokens ({n_len_total}) exceeds context window ({n_ctx_total})"
                )));
            }

            let n_past = chunks
                .eval_chunks(
                    &mut mm_ctx,
                    &mut ctx,
                    0, // n_past starts at 0
                    0, // seq_id
                    n_batch_local as i32,
                    true, // logits_last
                )
                .map_err(|e| LLMError::ProviderError(format!("MTMD evaluation failed: {}", e)))?;

            (n_past, total_tokens)
        };
        n_batch = n_batch_local;
        n_past = past;
        input_tokens = input;
        cache_read = 0;
        holder = Holder::own(ctx);
    } else {
        // Text-only path: standard tokenization.
        let add_bos = cfg.add_bos.unwrap_or(true);
        let tokens = model
            .vocab()
            .tokenize(result.prompt.as_bytes(), add_bos, true);
        if tokens.is_empty() {
            return Err(LLMError::InvalidRequest(
                "Prompt tokenization resulted in an empty sequence".into(),
            ));
        }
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
        let text = acquire_text_context(
            models,
            cfg,
            &backend,
            ctx_params,
            effective_n_ctx,
            &tokens,
            max_tokens,
            slot,
            &gone,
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
    let n_len_total = n_past + max_tokens as i32;
    let mut output_tokens = 0u32;
    let mut reasoning = result.reasoning_counter();
    let mut termination = GenerationTermination::MaxTokens;
    let mut decoder = encoding_rs::UTF_8.new_decoder();
    let preserved = preserved_token_set(model, Some(result));
    let mut thinking_budget =
        thinking_budget_for(model, cfg.effective_thinking_budget(), result, max_tokens);

    while n_cur < n_len_total {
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
                &mut kept.ctx,
                &mut batch,
                n_batch,
                &mut sampler,
                forced,
                &mut n_cur,
                n_len_total,
                &mut kept.tokens,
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
