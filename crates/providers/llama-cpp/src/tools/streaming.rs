use crate::chat_format::ParsedDelta;
use crate::common_chat::ChatTemplateResult;
use crate::config::LlamaCppConfig;
use crate::generation::{
    OutputParams, consumer_gone, decode_token_piece, preserved_token_set, release_after_failure,
};
use crate::lora::Models;
use crate::multimodal::MediaInputs;
use crate::response::GenerationTermination;
use crate::reuse::Cancel;
use crate::text_context::TargetSlot;
use crate::tools::generation::parse_tool_response;
use crate::tools::prefill::prefill_for_tool_generation;
use crate::tools::sampler::{SamplingParams, build_request_sampler};
use futures::channel::mpsc;
use llama_cpp_2::llama_batch::LlamaBatch;
use querymt::Usage;
use querymt::error::LLMError;

/// Generate text with streaming and grammar-constrained sampling for tool calls.
/// Returns usage, termination, and whether tool calls were made.
pub(crate) fn generate_streaming_with_tools<'m>(
    models: Models<'m>,
    cfg: &LlamaCppConfig,
    result: &ChatTemplateResult,
    limits: OutputParams,
    tx: &mpsc::UnboundedSender<Result<querymt::chat::StreamChunk, LLMError>>,
    media: MediaInputs<'_>,
    mut slot: Option<&mut TargetSlot<'m>>,
) -> Result<(Usage, GenerationTermination, bool), LLMError> {
    let outcome = generate_streaming_with_tools_inner(
        models,
        cfg,
        result,
        limits,
        tx,
        media,
        slot.as_deref_mut(),
    );
    release_after_failure(slot, &outcome);
    outcome
}

fn generate_streaming_with_tools_inner<'m>(
    models: Models<'m>,
    cfg: &LlamaCppConfig,
    result: &ChatTemplateResult,
    limits: OutputParams,
    tx: &mpsc::UnboundedSender<Result<querymt::chat::StreamChunk, LLMError>>,
    media: MediaInputs<'_>,
    slot: Option<&mut TargetSlot<'m>>,
) -> Result<(Usage, GenerationTermination, bool), LLMError> {
    let OutputParams {
        max_tokens,
        temperature,
        ..
    } = limits;
    let model = models.target;
    let MediaInputs {
        ctx: mm_ctx,
        bitmaps,
    } = media;
    if cfg.speculative.is_some() {
        let params = SamplingParams::from_config(cfg, temperature);
        let sampler = build_request_sampler(model, cfg, result, &params)?;
        let mut text = String::new();
        let mut decoder = encoding_rs::UTF_8.new_decoder();
        let preserved = preserved_token_set(model, &result.preserved_tokens);
        let mut stream_state = result.streaming_state();
        let content_live = stream_state.content_is_call_free();
        let mut reasoning = result.reasoning_counter();
        let gone = consumer_gone(tx);
        let stats = crate::speculative::run_speculative(
            models,
            cfg,
            crate::speculative::SpeculativeRequest {
                prompt: &result.prompt,
                limits,
                sampler: Some(sampler),
                media,
            },
            slot,
            Cancel::with_probe(&gone),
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
                    if let Some(chunk) = live_chunk(delta, content_live)
                        && tx.unbounded_send(Ok(chunk)).is_err()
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
        // The reasoning was streamed as it came; only what the parser still holds is left.
        for delta in stream_state.finish() {
            if let Some(chunk) = live_chunk(delta, content_live) {
                let _ = tx.unbounded_send(Ok(chunk));
            }
        }
        let (content, _, calls, _) = parse_tool_response(result, &text)?;
        let has_calls = send_reply(tx, unsent(content, content_live), calls);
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
    // The consumer is checked before and during each prompt batch.
    let gone = consumer_gone(tx);
    let mut state = prefill_for_tool_generation(
        models,
        cfg,
        &result.prompt,
        limits,
        media,
        slot,
        Cancel::with_probe(&gone),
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

    let mut batch = LlamaBatch::new(state.bounds.n_batch, 1);

    let preserved = preserved_token_set(model, &result.preserved_tokens);

    let mut stream_state = result.streaming_state();
    let content_live = stream_state.content_is_call_free();
    let params = SamplingParams::from_config(cfg, temperature);
    let mut sampler = build_request_sampler(model, cfg, result, &params)?;
    let mut output_tokens = 0u32;
    let mut reasoning = result.reasoning_counter();
    let mut generated_text = String::new();
    let mut termination = GenerationTermination::MaxTokens;
    let mut decoder = encoding_rs::UTF_8.new_decoder();
    let mut thinking_budget = crate::generation::thinking_budget_for(
        model,
        cfg.effective_thinking_budget(),
        result,
        state.max_tokens,
    );

    let kept = state.holder.kept();
    while state.n_cur < state.bounds.n_len_total {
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
            if let Some(chunk) = live_chunk(delta, content_live)
                && tx.unbounded_send(Ok(chunk)).is_err()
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
                kept,
                &mut batch,
                &mut sampler,
                forced,
                &mut state.n_cur,
                state.bounds,
            )?
        {
            generated_text.push_str(forced);
            output_tokens += added;
            reasoning.observe_forced(forced, added);
            for delta in stream_state.update(forced, true) {
                if let Some(chunk) = live_chunk(delta, content_live) {
                    let _ = tx.unbounded_send(Ok(chunk));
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
        if let Some(chunk) = live_chunk(delta, content_live)
            && tx.unbounded_send(Ok(chunk)).is_err()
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
    let has_tool_calls = send_reply(tx, unsent(content, content_live), tool_calls);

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

/// The chunk to stream for `delta` while the reply is generated: reasoning always, content only
/// when the parser keeps tool-call syntax out of it (`content_live`, Muse Glimmer, whose
/// commentary then arrives before the call it announces, as llama.cpp streams it). Other
/// content waits for the final parse, so partial call syntax never reaches the client.
fn live_chunk(delta: ParsedDelta, content_live: bool) -> Option<querymt::chat::StreamChunk> {
    match delta {
        ParsedDelta::Thinking(thinking) => Some(querymt::chat::StreamChunk::Thinking(thinking)),
        ParsedDelta::Content(content) if content_live => {
            Some(querymt::chat::StreamChunk::Text(content))
        }
        ParsedDelta::Content(_) => None,
    }
}

/// The final parse's content that was not streamed yet: none when it was sent live.
fn unsent(content: String, content_live: bool) -> String {
    if content_live { String::new() } else { content }
}

/// Send the end of a tool-enabled reply: its content first (text the model wrote before or
/// between its tool calls, such as Muse Glimmer's commentary, as llama.cpp streams it), then
/// each complete tool call. Returns whether the reply has tool calls.
fn send_reply(
    tx: &mpsc::UnboundedSender<Result<querymt::chat::StreamChunk, LLMError>>,
    content: String,
    calls: Option<Vec<querymt::ToolCall>>,
) -> bool {
    if !content.is_empty() {
        let _ = tx.unbounded_send(Ok(querymt::chat::StreamChunk::Text(content)));
    }
    let Some(calls) = calls else {
        return false;
    };
    for (index, tool_call) in calls.into_iter().enumerate() {
        let chunk = querymt::chat::StreamChunk::ToolUseComplete {
            index,
            tool_call,
            extensions: Default::default(),
        };
        if tx.unbounded_send(Ok(chunk)).is_err() {
            break;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;

    #[test]
    fn muse_commentary_streams_before_the_call_is_complete() {
        use crate::common_chat::{ChatStreamingState, ReasoningFormat};
        let mut state = ChatStreamingState::new(ReasoningFormat::MuseGlimmer, false);
        let live = state.content_is_call_free();
        assert!(live);
        let partial = concat!(
            " to=self<|message|>Plan.<|eom|>",
            "<|start|>assistant to=commentary<|message|>Listing the directory.<|eom|>",
            "<|start|>assistant to=ls<|message|><atem:function_calls>\n<atem:invoke name=\"ls\">",
        );
        let sent: Vec<_> = state
            .update(partial, true)
            .into_iter()
            .filter_map(|delta| live_chunk(delta, live))
            .collect();
        assert!(
            matches!(&sent[..], [
                querymt::chat::StreamChunk::Thinking(plan),
                querymt::chat::StreamChunk::Text(note),
            ] if plan == "Plan." && note == "Listing the directory."),
            "{sent:?}"
        );
        // The final emission does not send it again.
        assert_eq!(unsent("Listing the directory.".into(), live), "");

        // Other formats keep their content (it may hold call syntax) for the final parse.
        let tagged = ChatStreamingState::new(ReasoningFormat::ThinkTags, false);
        assert!(!tagged.content_is_call_free());
        assert!(live_chunk(ParsedDelta::Content("<tool_call>".into()), false).is_none());
        assert_eq!(unsent("text".into(), false), "text");
    }

    #[test]
    fn content_written_with_tool_calls_is_streamed_before_them() {
        let (tx, mut rx) = mpsc::unbounded();
        let call = querymt::ToolCall {
            id: "call_0".into(),
            call_type: "function".into(),
            function: querymt::FunctionCall {
                name: "ls".into(),
                arguments: "{}".into(),
            },
        };
        assert!(send_reply(
            &tx,
            "Listing the directory.".into(),
            Some(vec![call])
        ));
        drop(tx);
        let chunks: Vec<_> = futures::executor::block_on(rx.by_ref().collect::<Vec<_>>())
            .into_iter()
            .map(Result::unwrap)
            .collect();
        assert!(
            matches!(&chunks[..], [
                querymt::chat::StreamChunk::Text(text),
                querymt::chat::StreamChunk::ToolUseComplete { index: 0, .. },
            ] if text == "Listing the directory."),
            "{chunks:?}"
        );
    }
}
