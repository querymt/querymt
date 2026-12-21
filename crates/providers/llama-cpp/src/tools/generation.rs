use crate::chat_format::{
    ParsedFormat, ToolFormat, parse_assistant_format_with_tools, parse_flint_reply,
};
use crate::common_chat::ChatTemplateResult;
use crate::config::LlamaCppConfig;
use crate::generation::{
    OutputParams, decode_token_piece, preserved_token_set, release_after_failure,
};
use crate::lora::Models;
use crate::multimodal::MediaInputs;
use crate::response::{GeneratedText, GenerationTermination};
use crate::reuse::Cancel;
use crate::text_context::TargetSlot;
use crate::tools::prefill::prefill_for_tool_generation;
use crate::tools::sampler::{SamplingParams, build_request_sampler};
use llama_cpp_2::llama_batch::LlamaBatch;
use querymt::Usage;
use querymt::error::LLMError;
use querymt_utils::str_utils::{truncate_str, truncate_str_tail};

/// Generate text with grammar-constrained sampling for tool calls.
pub(crate) fn generate_with_tools<'m>(
    models: Models<'m>,
    cfg: &LlamaCppConfig,
    result: &ChatTemplateResult,
    limits: OutputParams,
    media: MediaInputs<'_>,
    mut slot: Option<&mut TargetSlot<'m>>,
) -> Result<GeneratedText, LLMError> {
    let outcome =
        generate_with_tools_inner(models, cfg, result, limits, media, slot.as_deref_mut());
    release_after_failure(slot, &outcome);
    outcome
}

fn generate_with_tools_inner<'m>(
    models: Models<'m>,
    cfg: &LlamaCppConfig,
    result: &ChatTemplateResult,
    limits: OutputParams,
    media: MediaInputs<'_>,
    slot: Option<&mut TargetSlot<'m>>,
) -> Result<GeneratedText, LLMError> {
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
        let mut output = String::new();
        let mut reasoning = result.reasoning_counter();
        let mut decoder = encoding_rs::UTF_8.new_decoder();
        let preserved = preserved_token_set(model, &result.preserved_tokens);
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
            Cancel::never(),
            |token| {
                let piece = decode_token_piece(model, &mut decoder, &preserved, token)?;
                reasoning.observe(&piece);
                output.push_str(&piece);
                Ok(result
                    .additional_stops
                    .iter()
                    .any(|s| !s.is_empty() && output.ends_with(s))
                    .then_some(GenerationTermination::StopSequence))
            },
        )?;
        for stop in &result.additional_stops {
            if !stop.is_empty() && output.ends_with(stop) {
                output.truncate(output.len() - stop.len());
                break;
            }
        }
        let (output_tokens, reasoning_tokens) = reasoning.split(stats.output_tokens);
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
    let mut state = prefill_for_tool_generation(
        models,
        cfg,
        &result.prompt,
        limits,
        media,
        slot,
        Cancel::never(),
    )?;

    log::debug!(
        "Generating with tools: input_tokens={}, max_tokens={}, has_multimodal={}",
        state.input_tokens,
        max_tokens,
        mm_ctx.is_some() && !bitmaps.is_empty()
    );

    if max_tokens == 0 {
        return Ok(GeneratedText {
            text: String::new(),
            usage: Usage {
                input_tokens: state.input_tokens,
                output_tokens: 0,
                cache_read: state.cache_read,
                cache_write: 0,
                reasoning_tokens: 0,
                cache_write_tiers: None,
            },
            termination: GenerationTermination::MaxTokens,
        });
    }

    let mut batch = LlamaBatch::new(state.bounds.n_batch, 1);

    let preserved = preserved_token_set(model, &result.preserved_tokens);

    let params = SamplingParams::from_config(cfg, temperature);
    let mut sampler = build_request_sampler(model, cfg, result, &params)?;
    let mut output_tokens = 0u32;
    let mut reasoning = result.reasoning_counter();
    let mut output = String::new();
    let mut decoder = encoding_rs::UTF_8.new_decoder();
    let mut first_token_logged = false;
    let mut eog_hit = false;
    let mut termination = GenerationTermination::MaxTokens;
    let mut thinking_budget = crate::generation::thinking_budget_for(
        model,
        cfg.effective_thinking_budget(),
        result,
        state.max_tokens,
    );

    log::debug!(
        "generate_with_tools: sampler built, has_grammar={}, input_tokens={}, max_tokens={}",
        result.grammar.is_some(),
        state.input_tokens,
        max_tokens
    );

    let kept = state.holder.kept();
    while state.n_cur < state.bounds.n_len_total {
        let token = sampler.sample(&kept.ctx, batch.n_tokens() - 1);
        if model.vocab().is_eog(token) {
            eog_hit = true;
            termination = GenerationTermination::Eog;
            break;
        }

        let special = preserved.contains(&token);
        let chunk = decode_token_piece(model, &mut decoder, &preserved, token)?;

        if !first_token_logged {
            first_token_logged = true;
            log::debug!(
                "generate_with_tools: first token id={}, piece=<<<{}>>>, special={}",
                token,
                chunk,
                special
            );
        }

        output.push_str(&chunk);

        // Check additional stop sequences
        if result
            .additional_stops
            .iter()
            .any(|stop| !stop.is_empty() && output.ends_with(stop))
        {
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
            output.push_str(forced);
            output_tokens += added;
            reasoning.observe_forced(forced, added);
        }
    }

    // Trim matched stop sequences
    for stop in &result.additional_stops {
        if !stop.is_empty() && output.ends_with(stop) {
            let new_len = output.len().saturating_sub(stop.len());
            output.truncate(new_len);
            break;
        }
    }

    let head = truncate_str(&output, 400);
    let tail = if output.len() > 400 {
        truncate_str_tail(&output, 400)
    } else {
        ""
    };
    log::debug!(
        "generate_with_tools: done output_tokens={}, eog_hit={}, output_len={}, head=<<<{}>>>, tail=<<<{}>>>",
        output_tokens,
        eog_hit,
        output.len(),
        head,
        tail
    );

    let (output_tokens, reasoning_tokens) = reasoning.split(output_tokens);
    Ok(GeneratedText {
        text: output,
        usage: Usage {
            input_tokens: state.input_tokens,
            output_tokens,
            cache_read: state.cache_read,
            cache_write: 0,
            reasoning_tokens,
            cache_write_tiers: None,
        },
        termination,
    })
}

/// Parsed assistant output: content, thinking, tool calls and finish reason.
type ParsedToolResponse = (
    String,
    Option<String>,
    Option<Vec<querymt::ToolCall>>,
    querymt::chat::FinishReason,
);

/// Parse the generated response using the ChatTemplateResult to extract tool calls.
///
/// Returns (content, thinking, tool_calls, finish_reason).
pub(crate) fn parse_tool_response(
    result: &ChatTemplateResult,
    text: &str,
) -> Result<ParsedToolResponse, LLMError> {
    log::debug!("Parsing tool response: text_len={}", text.len());
    log::debug!("Raw generated text: {}", text);

    let parsed = if result
        .grammar
        .as_ref()
        .is_some_and(|g| g.format == ToolFormat::Flint)
    {
        parse_flint_reply(text, result.starts_in_thinking, &result.tools)
    } else {
        parse_assistant_format_with_tools(
            text,
            result.reasoning_format,
            result.starts_in_thinking,
            &result.tools,
        )
    };
    parsed_tool_response(parsed)
}

/// The answer of a reply sampled under a JSON schema. The schema constrains the reply from its
/// first token and thinking is off, so the whole reply is the JSON the sampler accepted. It is
/// returned as is: reasoning or tool-call markers inside its strings are data, and reading them
/// as framing would change the value or break the schema.
pub(crate) fn structured_output_text(text: &str) -> String {
    text.trim().to_string()
}

fn parsed_tool_response(parsed: ParsedFormat) -> Result<ParsedToolResponse, LLMError> {
    let finish_reason = if parsed.tool_calls.is_some() {
        querymt::chat::FinishReason::ToolCalls
    } else {
        querymt::chat::FinishReason::Stop
    };

    log::debug!(
        "Parsed response: content_len={}, thinking={}, tool_calls={}, finish_reason={:?}",
        parsed.content.len(),
        parsed.thinking.as_ref().map(|t| t.len()).unwrap_or(0),
        parsed
            .tool_calls
            .as_ref()
            .map(|tc: &Vec<querymt::ToolCall>| tc.len())
            .unwrap_or(0),
        finish_reason
    );

    Ok((
        parsed.content,
        parsed.thinking,
        parsed.tool_calls,
        finish_reason,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use querymt::chat::FinishReason;

    fn extract_parsed_response(
        text: &str,
        reasoning_format: crate::common_chat::ReasoningFormat,
        starts_in_thinking: bool,
        tools: &[querymt::chat::Tool],
    ) -> Result<ParsedToolResponse, LLMError> {
        parsed_tool_response(parse_assistant_format_with_tools(
            text,
            reasoning_format,
            starts_in_thinking,
            tools,
        ))
    }

    /// Markers of any reply format inside the JSON's strings stay in the answer.
    #[test]
    fn structured_output_keeps_format_markers_in_json() {
        let json = serde_json::json!({
            "a": "[THINK]x[/THINK]",
            "b": "[THINK]open",
            "c": "[TOOL_CALLS]f[ARGS]{}",
            "d": "<think>y</think>",
        })
        .to_string();
        let text = structured_output_text(&format!("{json}\n"));
        assert_eq!(text, json);
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["b"], "[THINK]open");
    }

    #[test]
    fn parses_plain_text_response() {
        let (content, thinking, tool_calls, finish_reason) = extract_parsed_response(
            "Here is my answer.",
            crate::common_chat::ReasoningFormat::ThinkTags,
            false,
            &[],
        )
        .unwrap();

        assert_eq!(content, "Here is my answer.");
        assert!(thinking.is_none());
        assert!(tool_calls.is_none());
        assert_eq!(finish_reason, FinishReason::Stop);
    }

    #[test]
    fn parses_thinking_and_qwen_tool_call() {
        let input = r#"<think>Need a file search.</think>
<tool_call>{"name":"glob","arguments":{"pattern":"**/*.rs"}}</tool_call>"#;
        let (content, thinking, tool_calls, finish_reason) = extract_parsed_response(
            input,
            crate::common_chat::ReasoningFormat::ThinkTags,
            false,
            &[],
        )
        .unwrap();

        assert!(content.is_empty());
        assert_eq!(thinking.as_deref(), Some("Need a file search."));
        assert_eq!(finish_reason, FinishReason::ToolCalls);
        let calls = tool_calls.expect("tool_calls should be Some");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].function.name, "glob");
        let args: serde_json::Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
        assert_eq!(args["pattern"], "**/*.rs");
    }

    #[test]
    fn parses_qwen_function_tool_call() {
        let input = "<tool_call>\n<function=get_weather>\n<parameter=city>\nCopenhagen\n</parameter>\n</function>\n</tool_call>";
        let (_, _, tool_calls, finish_reason) = extract_parsed_response(
            input,
            crate::common_chat::ReasoningFormat::ThinkTags,
            false,
            &[],
        )
        .unwrap();

        assert_eq!(finish_reason, FinishReason::ToolCalls);
        let calls = tool_calls.expect("tool_calls should be Some");
        assert_eq!(calls[0].function.name, "get_weather");
        let args: serde_json::Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
        assert_eq!(args["city"], "Copenhagen");
    }

    #[test]
    fn parses_open_prompt_thinking_then_tool_call() {
        let input = "Thinking Process:\n1. analyze\n</think><tool_call>{\"name\":\"glob\",\"arguments\":{\"pattern\":\"**/*.rs\"}}</tool_call>";
        let (content, thinking, tool_calls, finish_reason) = extract_parsed_response(
            input,
            crate::common_chat::ReasoningFormat::ThinkTags,
            true,
            &[],
        )
        .unwrap();

        assert!(content.is_empty());
        assert_eq!(thinking.as_deref(), Some("Thinking Process:\n1. analyze"));
        assert_eq!(finish_reason, FinishReason::ToolCalls);
        assert_eq!(tool_calls.unwrap()[0].function.name, "glob");
    }

    #[test]
    fn parses_gemma_channel_tool_response() {
        let input = "<|channel>thought\nReview tool usage<channel|><|tool_call>call:glob{pattern:<|\"|>**/*.rs<|\"|>}<tool_call|>";
        let (content, thinking, tool_calls, finish_reason) = extract_parsed_response(
            input,
            crate::common_chat::ReasoningFormat::GemmaChannel {
                implicit_leading_reasoning_prefix: false,
            },
            false,
            &[],
        )
        .unwrap();

        assert!(content.is_empty());
        assert_eq!(thinking.as_deref(), Some("Review tool usage"));
        assert_eq!(finish_reason, FinishReason::ToolCalls);
        assert_eq!(tool_calls.unwrap()[0].function.name, "glob");
    }
}
