use crate::backend::llama_backend;
use crate::config::LlamaCppConfig;
use crate::context::ContextSettings;
use crate::generation::{
    DecodeBounds, OutputParams, acquire_text_context, check_media_chunks, context_creation_error,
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
    /// The output budget: `max_tokens`; a default one capped at what the context has left.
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
    limits: OutputParams,
    media: MediaInputs<'_>,
    slot: Option<&'a mut TargetSlot<'m>>,
    cancelled: Cancel<'_>,
) -> Result<ToolPrefillState<'a, 'm>, LLMError> {
    let OutputParams {
        max_tokens,
        max_tokens_source,
        ..
    } = limits;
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
            max_tokens_source,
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
    let own = request_context(
        cfg,
        model,
        &settings,
        tokens.len(),
        max_tokens,
        max_tokens_source,
        false,
    )?;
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
    /// The output budget: `max_tokens`, or for a default one what the context has left after
    /// the prompt when it is smaller.
    pub(crate) max_tokens: u32,
    /// The positions the request may fill: the prompt plus `max_tokens`.
    pub(crate) n_len_total: i32,
}

/// Where a request's `max_tokens` comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MaxTokensSource {
    /// Set on the request (`GenerationOptions::max_tokens`, a completion's `max_tokens`).
    Request,
    /// The provider config's (a recipe's) `max_tokens`, or the provider default.
    Default,
}

/// Size the context of a request with a prompt of `input` tokens and `max_tokens` of output.
/// Both tokenizers feed this check before allocating a native context.
///
/// A request whose prompt and `max_tokens` do not fit is refused with "Prompt + max_tokens
/// (N) exceeds context window (M)", which [`LLMError::is_context_overflow`] recognizes, so an
/// agent compacts and retries. Only a default `max_tokens` ([`MaxTokensSource::Default`]) is
/// capped instead at what the context has left after the prompt: a recipe whose `max_tokens`
/// equals its `n_ctx` then still answers, and stops when the context is full. A prompt that
/// leaves no room for output is refused either way.
pub(crate) fn prefill_bounds(
    input: usize,
    max_tokens: u32,
    source: MaxTokensSource,
    configured_ctx: Option<u32>,
    trained_ctx: u32,
) -> Result<PrefillBounds, LLMError> {
    let input = u32::try_from(input)
        .map_err(|_| LLMError::InvalidRequest("prompt token count exceeds u32".into()))?;
    let wanted = input.saturating_add(max_tokens);
    let n_ctx = NonZeroU32::new(configured_ctx.unwrap_or(wanted.min(trained_ctx)))
        .ok_or_else(|| LLMError::InvalidRequest("n_ctx must be greater than zero".into()))?;
    let max_tokens = match source {
        MaxTokensSource::Default if wanted > n_ctx.get() && input < n_ctx.get() => {
            n_ctx.get() - input
        }
        _ => max_tokens,
    };
    let (needed, n_len_total) = input
        .checked_add(max_tokens)
        .and_then(|needed| Some((needed, i32::try_from(needed).ok()?)))
        .ok_or_else(|| {
            LLMError::InvalidRequest(
                "prompt and output token count exceeds supported positions".into(),
            )
        })?;
    check_context_fit(needed, n_ctx.get())?;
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
    use super::MaxTokensSource::{Default, Request};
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
        for source in [Request, Default] {
            assert_eq!(
                prefill_bounds(512, 128, source, None, 1024).unwrap(),
                bounds(640, 128, 640)
            );
        }
    }

    /// #1410: a recipe's `max_tokens = 32768` with `n_ctx = 32768` answers; a default that
    /// does not fit runs until the context is full.
    #[test]
    fn a_default_max_tokens_is_capped_at_the_rest_of_the_context() {
        assert_eq!(
            prefill_bounds(405, 32768, Default, Some(32768), 262144).unwrap(),
            bounds(32768, 32363, 32768)
        );
        assert_eq!(
            prefill_bounds(512, 128, Default, Some(639), 1024).unwrap(),
            bounds(639, 127, 639)
        );
        // Autosized context: capped at the trained size.
        assert_eq!(
            prefill_bounds(512, 128, Default, None, 639).unwrap(),
            bounds(639, 127, 639)
        );
        // A default near u32::MAX does not overflow.
        assert_eq!(
            prefill_bounds(512, u32::MAX, Default, None, 1024).unwrap(),
            bounds(1024, 512, 1024)
        );
        // One that fits is kept as it is.
        assert_eq!(
            prefill_bounds(512, 100, Default, Some(1024), 4096).unwrap(),
            bounds(1024, 100, 612)
        );
    }

    /// A `max_tokens` set on the request is refused when it does not fit, with the wording
    /// the agent's compact-and-retry recognizes (#109, #1381).
    #[test]
    fn a_request_max_tokens_that_does_not_fit_is_refused() {
        for (configured, trained) in [(Some(639), 1024), (None, 639)] {
            let err = prefill_bounds(512, 128, Request, configured, trained).unwrap_err();
            let LLMError::InvalidRequest(message) = &err else {
                panic!("{err:?}");
            };
            assert_eq!(
                message,
                "Prompt + max_tokens (640) exceeds context window (639)"
            );
            assert!(err.is_context_overflow(), "{err:?}");
        }
        assert_eq!(
            prefill_bounds(405, 32768, Request, Some(32768), 262144)
                .unwrap_err()
                .to_string(),
            "Invalid Request: Prompt + max_tokens (33173) exceeds context window (32768)"
        );
    }

    #[test]
    fn a_prompt_that_does_not_fit_is_refused_either_way() {
        for source in [Request, Default] {
            for (input, configured, trained) in [(639, Some(639), 1024), (700, None, 639)] {
                let err = prefill_bounds(input, 1, source, configured, trained).unwrap_err();
                assert!(err.is_context_overflow(), "{source:?} {input}: {err:?}");
            }
            // A request for no output fits a context of its own size.
            assert_eq!(
                prefill_bounds(512, 0, source, None, 1024).unwrap(),
                bounds(512, 0, 512)
            );
        }
    }

    #[test]
    fn positions_beyond_i32_are_refused() {
        assert!(matches!(
            prefill_bounds(512, i32::MAX as u32, Request, None, 1024),
            Err(LLMError::InvalidRequest(_))
        ));
        assert!(matches!(
            prefill_bounds(512, u32::MAX, Request, Some(u32::MAX), u32::MAX),
            Err(LLMError::InvalidRequest(_))
        ));
        assert!(matches!(
            prefill_bounds(0, 1, Default, Some(0), 1024),
            Err(LLMError::InvalidRequest(_))
        ));
    }
}
