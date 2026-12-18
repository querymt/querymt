use crate::chat_format::ParsedDelta;
use crate::common_chat::ChatTemplateResult;
use crate::config::LlamaCppConfig;
use crate::generation::{decode_token_piece, release_after_failure};
use crate::lora::Models;
use crate::multimodal::MediaInputs;
use crate::response::GenerationTermination;
use crate::text_context::TargetSlot;
use crate::tools::generation::parse_tool_response;
use crate::tools::prefill::prefill_for_tool_generation;
use crate::tools::sampler::{SamplingParams, build_structured_sampler, build_tool_sampler};
use futures::channel::mpsc;
use llama_cpp_2::llama_batch::LlamaBatch;
use querymt::Usage;
use querymt::error::LLMError;
use std::collections::HashSet;

/// Generate text with streaming and grammar-constrained sampling for tool calls.
/// Returns usage, termination, and whether tool calls were made.
#[allow(clippy::too_many_arguments)]
pub(crate) fn generate_streaming_with_tools<'m>(
    models: Models<'m>,
    cfg: &LlamaCppConfig,
    result: &ChatTemplateResult,
    max_tokens: u32,
    temperature: Option<f32>,
    tx: &mpsc::UnboundedSender<Result<querymt::chat::StreamChunk, LLMError>>,
    media: MediaInputs<'_>,
    mut slot: Option<&mut TargetSlot<'m>>,
) -> Result<(Usage, GenerationTermination, bool), LLMError> {
    let outcome = generate_streaming_with_tools_inner(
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
fn generate_streaming_with_tools_inner<'m>(
    models: Models<'m>,
    cfg: &LlamaCppConfig,
    result: &ChatTemplateResult,
    max_tokens: u32,
    temperature: Option<f32>,
    tx: &mpsc::UnboundedSender<Result<querymt::chat::StreamChunk, LLMError>>,
    media: MediaInputs<'_>,
    slot: Option<&mut TargetSlot<'m>>,
) -> Result<(Usage, GenerationTermination, bool), LLMError> {
    let model = models.target;
    let MediaInputs {
        ctx: mm_ctx,
        bitmaps,
    } = media;
    if cfg.speculative.is_some() && bitmaps.is_empty() {
        let params = SamplingParams::from_config(cfg, temperature);
        let sampler = if let Some(schema) = cfg.structured_schema() {
            build_structured_sampler(model, schema, &params)?
        } else {
            build_tool_sampler(
                model,
                result,
                &params,
                cfg.grammar_backend.unwrap_or_default(),
            )?
        };
        let mut text = String::new();
        let mut decoder = encoding_rs::UTF_8.new_decoder();
        let mut preserved = HashSet::new();
        for value in &result.preserved_tokens {
            let tokens = model.vocab().tokenize(value.as_bytes(), false, true);
            if tokens.len() == 1 {
                preserved.insert(tokens[0]);
            }
        }
        let mut stream_state = result.streaming_state();
        let mut reasoning = result.reasoning_counter();
        let stats = crate::mtp::run_mtp(
            models,
            cfg,
            &result.prompt,
            max_tokens,
            temperature,
            Some(sampler),
            slot,
            &|| tx.is_closed(),
            |token| {
                if tx.is_closed() {
                    return Ok(Some(GenerationTermination::ConsumerClosed));
                }

                let piece = decode_token_piece(model, &mut decoder, &preserved, token)?;
                reasoning.observe(&piece);
                text.push_str(&piece);
                let stop_now = result
                    .additional_stops
                    .iter()
                    .any(|s| !s.is_empty() && text.ends_with(s));
                for delta in stream_state.update(&piece, !stop_now) {
                    if let ParsedDelta::Thinking(thinking) = delta
                        && tx
                            .unbounded_send(Ok(querymt::chat::StreamChunk::Thinking(thinking)))
                            .is_err()
                    {
                        return Ok(Some(GenerationTermination::ConsumerClosed));
                    }
                }
                Ok(stop_now.then_some(GenerationTermination::StopSequence))
            },
        )?;
        let (mtp_output, mtp_reasoning) = reasoning.split(stats.output_tokens);
        if stats.termination == GenerationTermination::ConsumerClosed {
            return Ok((
                Usage {
                    input_tokens: stats.input_tokens,
                    output_tokens: mtp_output,
                    cache_read: stats.cache_read,
                    cache_write: 0,
                    reasoning_tokens: mtp_reasoning,
                    cache_write_tiers: None,
                },
                stats.termination,
                false,
            ));
        }

        for stop in &result.additional_stops {
            if !stop.is_empty() && text.ends_with(stop) {
                text.truncate(text.len() - stop.len());
                break;
            }
        }
        let (content, thinking, calls, _) = parse_tool_response(result, &text)?;
        if let Some(thinking) = thinking {
            let _ = tx.unbounded_send(Ok(querymt::chat::StreamChunk::Thinking(thinking)));
        }
        let has_calls = calls.is_some();
        if let Some(calls) = calls {
            for (index, tool_call) in calls.into_iter().enumerate() {
                let _ = tx.unbounded_send(Ok(querymt::chat::StreamChunk::ToolUseComplete {
                    index,
                    tool_call,
                    extensions: Default::default(),
                }));
            }
        } else if !content.is_empty() {
            let _ = tx.unbounded_send(Ok(querymt::chat::StreamChunk::Text(content)));
        }
        return Ok((
            Usage {
                input_tokens: stats.input_tokens,
                output_tokens: mtp_output,
                cache_read: stats.cache_read,
                cache_write: 0,
                reasoning_tokens: mtp_reasoning,
                cache_write_tiers: None,
            },
            stats.termination,
            has_calls,
        ));
    }
    // The consumer is checked before each prompt batch.
    let mut state = prefill_for_tool_generation(
        models,
        cfg,
        &result.prompt,
        max_tokens,
        media,
        slot,
        &|| tx.is_closed(),
    )?;
    if state.cancelled {
        return Ok((
            Usage {
                input_tokens: state.input_tokens,
                output_tokens: 0,
                cache_read: state.cache_read,
                cache_write: 0,
                reasoning_tokens: 0,
                cache_write_tiers: None,
            },
            GenerationTermination::ConsumerClosed,
            false,
        ));
    }

    log::debug!(
        "Streaming generation with tools: input_tokens={}, max_tokens={}, has_multimodal={}",
        state.input_tokens,
        max_tokens,
        mm_ctx.is_some() && !bitmaps.is_empty()
    );

    if max_tokens == 0 {
        return Ok((
            Usage {
                input_tokens: state.input_tokens,
                output_tokens: 0,
                cache_read: state.cache_read,
                cache_write: 0,
                reasoning_tokens: 0,
                cache_write_tiers: None,
            },
            GenerationTermination::MaxTokens,
            false,
        ));
    }

    let mut batch = LlamaBatch::new(state.n_batch, 1);

    let mut preserved = HashSet::new();
    for token_str in &result.preserved_tokens {
        let tokens = model.vocab().tokenize(token_str.as_bytes(), false, true);
        if tokens.len() == 1 {
            preserved.insert(tokens[0]);
        }
    }

    let mut stream_state = result.streaming_state();
    let params = SamplingParams::from_config(cfg, temperature);
    let mut sampler = if let Some(schema) = cfg.structured_schema() {
        build_structured_sampler(model, schema, &params)?
    } else {
        build_tool_sampler(
            model,
            result,
            &params,
            cfg.grammar_backend.unwrap_or_default(),
        )?
    };
    let mut output_tokens = 0u32;
    let mut reasoning = result.reasoning_counter();
    let mut generated_text = String::new();
    let mut termination = GenerationTermination::MaxTokens;
    let mut decoder = encoding_rs::UTF_8.new_decoder();
    let mut thinking_budget = crate::generation::thinking_budget_for(
        model,
        cfg.effective_thinking_budget(),
        result,
        max_tokens,
    );

    let kept = state.holder.kept();
    while state.n_cur < state.n_len_total {
        if tx.is_closed() {
            let (output_tokens, reasoning_tokens) = reasoning.split(output_tokens);
            return Ok((
                Usage {
                    input_tokens: state.input_tokens,
                    output_tokens,
                    cache_read: state.cache_read,
                    cache_write: 0,
                    reasoning_tokens,
                    cache_write_tiers: None,
                },
                GenerationTermination::ConsumerClosed,
                false,
            ));
        }

        let token = sampler.sample(&kept.ctx, batch.n_tokens() - 1);
        if model.vocab().is_eog(token) {
            termination = GenerationTermination::Eog;
            break;
        }

        let chunk = decode_token_piece(model, &mut decoder, &preserved, token)?;
        generated_text.push_str(&chunk);

        let stop_now = result
            .additional_stops
            .iter()
            .any(|stop| !stop.is_empty() && generated_text.ends_with(stop));

        for delta in stream_state.update(&chunk, !stop_now) {
            // In tool-capable streaming, buffer normal text until final parse so
            // partially generated tool syntax never leaks to the UI.
            if let ParsedDelta::Thinking(thinking) = delta
                && tx
                    .unbounded_send(Ok(querymt::chat::StreamChunk::Thinking(thinking)))
                    .is_err()
            {
                let (output_tokens, reasoning_tokens) = reasoning.split(output_tokens);
                return Ok((
                    Usage {
                        input_tokens: state.input_tokens,
                        output_tokens,
                        cache_read: state.cache_read,
                        cache_write: 0,
                        reasoning_tokens,
                        cache_write_tiers: None,
                    },
                    GenerationTermination::ConsumerClosed,
                    false,
                ));
            }
        }

        if stop_now {
            termination = GenerationTermination::StopSequence;
            break;
        }

        batch.clear();
        batch
            .add(token, state.n_cur, &[0], true)
            .map_err(|e| LLMError::ProviderError(e.to_string()))?;
        state.n_cur += 1;
        output_tokens += 1;
        reasoning.observe(&chunk);

        kept.ctx
            .decode(&mut batch)
            .map_err(crate::context::decode_error)?;
        // The token is part of the context now.
        kept.tokens.push(token);

        if let Some(forced) = thinking_budget.as_mut().and_then(|b| b.observe(&chunk))
            && let Some(added) = crate::generation::force_text(
                model,
                &mut kept.ctx,
                &mut batch,
                state.n_batch,
                &mut sampler,
                forced,
                &mut state.n_cur,
                state.n_len_total,
                &mut kept.tokens,
            )?
        {
            generated_text.push_str(forced);
            output_tokens += added;
            reasoning.observe_forced(forced, added);
            for delta in stream_state.update(forced, true) {
                if let ParsedDelta::Thinking(thinking) = delta {
                    let _ = tx.unbounded_send(Ok(querymt::chat::StreamChunk::Thinking(thinking)));
                }
            }
        }
    }

    for stop in &result.additional_stops {
        if !stop.is_empty() && generated_text.ends_with(stop) {
            let new_len = generated_text.len().saturating_sub(stop.len());
            generated_text.truncate(new_len);
            break;
        }
    }

    for delta in stream_state.finish() {
        if let ParsedDelta::Thinking(thinking) = delta
            && tx
                .unbounded_send(Ok(querymt::chat::StreamChunk::Thinking(thinking)))
                .is_err()
        {
            let (output_tokens, reasoning_tokens) = reasoning.split(output_tokens);
            return Ok((
                Usage {
                    input_tokens: state.input_tokens,
                    output_tokens,
                    cache_read: state.cache_read,
                    cache_write: 0,
                    reasoning_tokens,
                    cache_write_tiers: None,
                },
                GenerationTermination::ConsumerClosed,
                false,
            ));
        }
    }

    let (output_tokens, reasoning_tokens) = reasoning.split(output_tokens);
    if tx.is_closed() {
        return Ok((
            Usage {
                input_tokens: state.input_tokens,
                output_tokens,
                cache_read: state.cache_read,
                cache_write: 0,
                reasoning_tokens,
                cache_write_tiers: None,
            },
            GenerationTermination::ConsumerClosed,
            false,
        ));
    }

    let (content, _, tool_calls, _) = parse_tool_response(result, &generated_text)?;
    let has_tool_calls = if let Some(calls) = tool_calls {
        for (index, call) in calls.into_iter().enumerate() {
            if tx
                .unbounded_send(Ok(querymt::chat::StreamChunk::ToolUseComplete {
                    index,
                    tool_call: call,
                    extensions: Default::default(),
                }))
                .is_err()
            {
                break;
            }
        }
        true
    } else {
        if !content.is_empty() {
            let _ = tx.unbounded_send(Ok(querymt::chat::StreamChunk::Text(content)));
        }
        false
    };

    Ok((
        Usage {
            input_tokens: state.input_tokens,
            output_tokens,
            cache_read: state.cache_read,
            cache_write: 0,
            reasoning_tokens,
            cache_write_tiers: None,
        },
        termination,
        has_tool_calls,
    ))
}
