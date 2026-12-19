use crate::backend::llama_backend;
use crate::config::LlamaCppConfig;
use crate::context::ContextSettings;
use crate::generation::{
    DecodeBounds, acquire_text_context, check_media_chunks, context_creation_error,
    request_context, tokenize_media,
};
use crate::lora::{Models, new_target_context};
use crate::multimodal::MediaInputs;
use crate::reuse::Cancel;
use crate::text_context::{Holder, TargetSlot};
use querymt::error::LLMError;
use std::num::NonZeroU32;

pub(crate) struct ToolPrefillState<'a, 'm> {
    /// The context that holds the prompt: the kept one, or one of the request's own.
    pub(crate) holder: Holder<'a, 'm>,
    /// Prompt tokens processed (`input_tokens` of the usage).
    pub(crate) input_tokens: u32,
    /// Prompt tokens the context already held (`cache_read` of the usage).
    pub(crate) cache_read: u32,
    /// The consumer went away before the prompt was done.
    pub(crate) cancelled: bool,
    pub(crate) n_cur: i32,
    pub(crate) bounds: DecodeBounds,
    /// The output budget: `max_tokens`, capped at what the context has left after the prompt.
    pub(crate) max_tokens: u32,
}

/// Build and prefill a llama context for tool generation.
///
/// This helper centralizes prompt prefill so both sync and streaming tool paths
/// share identical context sizing and multimodal behavior.
///
/// The text branch prepares the kept context of the model when there is a `slot`
/// (see [`acquire_text_context`]). The multimodal branch processes the whole prompt in
/// a context of its own, after the kept one is released. `cancelled` is checked before
/// each prompt batch of the text branch.
pub(crate) fn prefill_for_tool_generation<'a, 'm>(
    models: Models<'m>,
    cfg: &LlamaCppConfig,
    prompt: &str,
    max_tokens: u32,
    media: MediaInputs<'_>,
    slot: Option<&'a mut TargetSlot<'m>>,
    cancelled: Cancel<'_>,
) -> Result<ToolPrefillState<'a, 'm>, LLMError> {
    let model = models.target;
    let MediaInputs {
        ctx: mm_ctx,
        bitmaps,
    } = media;
    if !bitmaps.is_empty() && mm_ctx.is_none() {
        return Err(LLMError::InvalidRequest(
            "Images provided but model does not support multimodal input. \
             Configure mmproj_path or use a vision-capable model."
                .into(),
        ));
    }

    let backend = llama_backend()?;

    if let Some(mm_ctx) = mm_ctx.filter(|_| !bitmaps.is_empty()) {
        // Requests with media are processed whole in a context of their own. The prompt
        // is tokenized and checked first (so n_ctx autosizing is based on the true input
        // size, and a refused request leaves the kept context alone); the kept context
        // is released right before the new one is created, so two are never alive.
        let mut mm_ctx = mm_ctx.lock()?;
        let chunks = tokenize_media(&mm_ctx, prompt, cfg, bitmaps)?;

        // The context a request with media gets: its ubatch equals its batch size.
        let settings = ContextSettings::from_config(cfg);
        let own = request_context(
            cfg,
            model,
            &settings,
            chunks.total_tokens(),
            max_tokens,
            true,
        )?;
        let (n_ctx, n_batch, n_len_total, max_tokens) =
            (own.n_ctx, own.n_batch, own.n_len_total, own.max_tokens);
        // `request_context` checked that the prompt and the output fit in `u32` positions.
        let input_tokens = u32::try_from(chunks.total_tokens()).unwrap_or(u32::MAX);
        check_media_chunks(&mm_ctx, &chunks, settings.n_ubatch(n_batch, true) as usize)?;

        if let Some(slot) = slot {
            slot.release();
        }
        let mut ctx = new_target_context(models, &backend, own.params, None, &cfg.lora)
            .map_err(|err| err.into_llm_error(|e| context_creation_error(model, cfg, n_ctx, e)))?;

        check_context_fit(n_len_total.cast_unsigned(), ctx.n_ctx())?;

        let n_past = chunks
            .eval_chunks(&mut mm_ctx, &mut ctx, 0, 0, n_batch as i32, true)
            .map_err(|e| LLMError::ProviderError(format!("MTMD evaluation failed: {}", e)))?;

        return Ok(ToolPrefillState {
            holder: Holder::own(ctx),
            input_tokens,
            cache_read: 0,
            cancelled: false,
            n_cur: n_past,
            bounds: DecodeBounds {
                n_batch: n_batch as usize,
                n_len_total,
            },
            max_tokens,
        });
    }

    // Text-only path.
    let add_bos = cfg.add_bos.unwrap_or(true);
    let tokens = model.vocab().tokenize(prompt.as_bytes(), add_bos, true);

    if tokens.is_empty() {
        return Err(LLMError::InvalidRequest(
            "Prompt tokenization resulted in an empty sequence".into(),
        ));
    }

    let settings = ContextSettings::from_config(cfg);
    let own = request_context(cfg, model, &settings, tokens.len(), max_tokens, false)?;
    let (n_len_total, max_tokens) = (own.n_len_total, own.max_tokens);
    let text = acquire_text_context(models, cfg, &backend, own, &tokens, slot, cancelled)?;

    Ok(ToolPrefillState {
        input_tokens: u32::try_from(text.prepared.processed).unwrap_or(u32::MAX),
        cache_read: u32::try_from(text.prepared.reused).unwrap_or(u32::MAX),
        cancelled: text.prepared.cancelled,
        holder: text.holder,
        n_cur: tokens.len() as i32,
        bounds: DecodeBounds {
            n_batch: text.n_batch,
            n_len_total,
        },
        max_tokens,
    })
}

/// The sizes of one request's context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PrefillBounds {
    /// The context size: the configured `n_ctx`, else the request's size capped at the
    /// model's trained size.
    pub(crate) n_ctx: NonZeroU32,
    /// The output budget: `max_tokens`, capped at what the context has left after the prompt.
    pub(crate) max_tokens: u32,
    /// The positions the request may fill: the prompt plus `max_tokens`.
    pub(crate) n_len_total: i32,
}

/// Size the context of a request with a prompt of `input` tokens and `max_tokens` of output.
/// Both tokenizers feed this check before allocating a native context.
///
/// As llama-server does, only a prompt that leaves no room for output is refused
/// (`server-context.cpp`: "request (%d tokens) exceeds the available context size").
/// A request for no output (`max_tokens = 0`, the tool paths' prefill) needs no room
/// after its prompt, so a prompt that fills the context exactly is accepted.
/// The message keeps the words "exceeds context window", which
/// [`LLMError::is_context_overflow`] recognizes, so an agent still compacts and retries.
/// A `max_tokens` beyond the rest of the context is not an error: generation stops when
/// the context is full, which ends the request like reaching `max_tokens` (finish reason
/// `length`).
pub(crate) fn prefill_bounds(
    input: usize,
    max_tokens: u32,
    configured_ctx: Option<u32>,
    trained_ctx: u32,
) -> Result<PrefillBounds, LLMError> {
    let input = u32::try_from(input)
        .map_err(|_| LLMError::InvalidRequest("prompt token count exceeds u32".into()))?;
    let wanted = input.saturating_add(max_tokens);
    let n_ctx = NonZeroU32::new(configured_ctx.unwrap_or(wanted.min(trained_ctx)))
        .ok_or_else(|| LLMError::InvalidRequest("n_ctx must be greater than zero".into()))?;
    // A request for no output (max_tokens = 0) only needs its prompt to fit.
    if input > n_ctx.get() || (input == n_ctx.get() && max_tokens > 0) {
        return Err(LLMError::InvalidRequest(format!(
            "Prompt ({input} tokens) exceeds context window ({} tokens) and leaves no room \
             for output; try increasing n_ctx",
            n_ctx.get()
        )));
    }
    let max_tokens = max_tokens.min(n_ctx.get() - input);
    let n_len_total = i32::try_from(input + max_tokens).map_err(|_| {
        LLMError::InvalidRequest("prompt and output token count exceeds supported positions".into())
    })?;
    Ok(PrefillBounds {
        n_ctx,
        max_tokens,
        n_len_total,
    })
}

fn check_context_fit(needed: u32, n_ctx: u32) -> Result<(), LLMError> {
    if needed > n_ctx {
        return Err(LLMError::InvalidRequest(format!(
            "Prompt + max_tokens ({needed}) exceeds context window ({n_ctx})"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds(n_ctx: u32, max_tokens: u32, n_len_total: i32) -> PrefillBounds {
        PrefillBounds {
            n_ctx: NonZeroU32::new(n_ctx).unwrap(),
            max_tokens,
            n_len_total,
        }
    }

    #[test]
    fn context_is_sized_to_the_request_when_n_ctx_is_not_set() {
        assert_eq!(
            prefill_bounds(512, 128, None, 1024).unwrap(),
            bounds(640, 128, 640)
        );
    }

    /// llama-server lets a request whose `max_tokens` does not fit run until the context is
    /// full. These requests were refused before (#1410).
    #[test]
    fn max_tokens_is_capped_at_the_rest_of_the_context() {
        // Configured context: the recipe's max_tokens = 32768 with n_ctx = 32768.
        assert_eq!(
            prefill_bounds(405, 32768, Some(32768), 262144).unwrap(),
            bounds(32768, 32363, 32768)
        );
        assert_eq!(
            prefill_bounds(512, 128, Some(639), 1024).unwrap(),
            bounds(639, 127, 639)
        );
        // Autosized context: capped at the trained size.
        assert_eq!(
            prefill_bounds(512, 128, None, 639).unwrap(),
            bounds(639, 127, 639)
        );
        // A max_tokens near u32::MAX does not overflow.
        assert_eq!(
            prefill_bounds(512, u32::MAX, None, 1024).unwrap(),
            bounds(1024, 512, 1024)
        );
    }

    #[test]
    fn a_prompt_that_leaves_no_room_for_output_is_refused() {
        for (input, configured, trained) in [(639, Some(639), 1024), (700, None, 639)] {
            let err = prefill_bounds(input, 1, configured, trained).unwrap_err();
            assert!(matches!(err, LLMError::InvalidRequest(_)), "{err:?}");
            assert!(err.is_context_overflow(), "{err:?}");
        }
        assert!(prefill_bounds(638, 1, Some(639), 1024).is_ok());
    }

    /// A prompt with no output requested fits a context of its own size, as before #1410:
    /// without n_ctx the context is sized to the prompt, so the tool paths' max_tokens = 0
    /// requests must not be refused.
    #[test]
    fn a_prompt_without_output_may_fill_the_context() {
        assert_eq!(
            prefill_bounds(512, 0, None, 1024).unwrap(),
            bounds(512, 0, 512)
        );
        assert_eq!(
            prefill_bounds(639, 0, Some(639), 1024).unwrap(),
            bounds(639, 0, 639)
        );
        // Larger than the context is still refused, also without output.
        let err = prefill_bounds(640, 0, Some(639), 1024).unwrap_err();
        assert!(err.is_context_overflow(), "{err:?}");
        let err = prefill_bounds(700, 0, None, 639).unwrap_err();
        assert!(err.is_context_overflow(), "{err:?}");
    }

    #[test]
    fn positions_beyond_i32_are_refused() {
        assert!(matches!(
            prefill_bounds(512, u32::MAX, Some(u32::MAX), u32::MAX),
            Err(LLMError::InvalidRequest(_))
        ));
        assert!(matches!(
            prefill_bounds(0, 1, Some(0), 1024),
            Err(LLMError::InvalidRequest(_))
        ));
    }
}
