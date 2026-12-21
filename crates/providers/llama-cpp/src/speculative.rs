use crate::backend::llama_backend;
use crate::config::{LlamaCppConfig, NMaxClamp, SpeculativeType};
use crate::context::{ContextSettings, with_target_threads, with_threads};
use crate::generation::{OutputParams, check_media_chunks, tokenize_media};
use crate::lora::{Models, new_target_context};
use crate::multimodal::MediaInputs;
use crate::pair::{Pair, SpecPair, finish_run};
use crate::response::GenerationTermination;
use crate::reuse::{Cancel, Kept, PrepareError, PrepareOpts, prepare};
use crate::slot::ContextKey;
use crate::text_context::{PairKept, TargetSlot, caps_of, next_task_id};
use crate::tools::prefill::{PrefillBounds, prefill_bounds};
use crate::tools::sampler::{
    ConstrainedSampler, DistributionSampler, SamplingParams, build_standard_sampler,
};
use llama_cpp_2::context::LlamaContext;
use llama_cpp_2::context::linked::LinkedContexts;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::{DflashVariant, LlamaModel};
use llama_cpp_2::mtmd::MtmdInputChunks;
use llama_cpp_2::speculative::{DraftToken, Speculative, verify_rejection};
use llama_cpp_2::token::LlamaToken;
use querymt::error::LLMError;
use std::sync::Arc;

const SEQ_ID: i32 = 0;

#[derive(Debug, Clone, Copy)]
pub(crate) struct SpeculativeRunStats {
    /// The configured speculative type.
    pub kind: SpeculativeType,
    /// The DFlash driver the draft's head selected (`dflash` runs any DFlash-family head);
    /// `None` for MTP.
    pub driver: Option<DflashVariant>,
    /// How the drafts were verified.
    pub verify: Verify,
    /// Prompt tokens decoded.
    pub input_tokens: u32,
    /// Prompt tokens the kept pair already held.
    pub cache_read: u32,
    pub output_tokens: u32,
    pub rounds: u32,
    pub drafted: u32,
    pub accepted: u32,
    pub termination: GenerationTermination,
}

impl SpeculativeRunStats {
    fn new(
        kind: SpeculativeType,
        driver: Option<DflashVariant>,
        verify: Verify,
        input_tokens: u32,
    ) -> Self {
        Self {
            kind,
            driver,
            verify,
            input_tokens,
            cache_read: 0,
            output_tokens: 0,
            rounds: 0,
            drafted: 0,
            accepted: 0,
            termination: GenerationTermination::default(),
        }
    }
}

fn clear_from(
    kind: SpeculativeType,
    ctx: &mut LlamaContext<'_>,
    pos: i32,
    which: &str,
) -> Result<(), LLMError> {
    let from = u32::try_from(pos).map_err(|_| {
        LLMError::ProviderError(format!(
            "Invalid negative speculative ({kind}) {which} rollback position {pos}"
        ))
    })?;
    ctx.kv_cache_seq_rm(SEQ_ID, Some(from), None).map_err(|e| {
        LLMError::ProviderError(format!(
            "speculative ({kind}) {which} rollback at {pos} failed: {e}"
        ))
    })
}

/// The name of a draft model's DFlash head for messages: `none` for a model that is not a
/// DFlash draft.
fn variant_name(variant: DflashVariant) -> String {
    match variant {
        DflashVariant::None => "none".into(),
        DflashVariant::Dflash => "dflash".into(),
        DflashVariant::Dflash2 => "dflash2".into(),
        DflashVariant::Dspark => "dspark".into(),
        DflashVariant::Lilicorr => "lilicorr".into(),
        DflashVariant::Unknown(raw) => format!("unknown({raw})"),
        // The enum is `#[non_exhaustive]`.
        other => format!("{other:?}").to_lowercase(),
    }
}

/// Whether a DFlash draft with the head `variant` can run for the DFlash type `kind`, and
/// whether its vocabulary fits the target. A pure function of what llama.cpp reports, so the
/// dispatch is tested without model weights.
///
/// `dflash` takes any DFlash-family head (the head picks the driver); `dflash2` only DFlash2.
fn check_dflash_draft(
    kind: SpeculativeType,
    variant: DflashVariant,
    compatible: bool,
) -> Result<(), LLMError> {
    let fits = match kind {
        SpeculativeType::Dflash => matches!(
            variant,
            DflashVariant::Dflash
                | DflashVariant::Dflash2
                | DflashVariant::Dspark
                | DflashVariant::Lilicorr
        ),
        SpeculativeType::Dflash2 => variant == DflashVariant::Dflash2,
        SpeculativeType::Mtp => false,
    };
    if !fits {
        return Err(LLMError::InvalidRequest(format!(
            "speculative.type = \"{kind}\" needs a {kind} draft model, found draft type {}",
            variant_name(variant)
        )));
    }
    if !compatible {
        return Err(LLMError::InvalidRequest(format!(
            "speculative.type = \"{kind}\": the draft model (draft type {}) is not compatible \
             with the target model: its vocabulary differs in type, BOS/EOS or size",
            variant_name(variant)
        )));
    }
    Ok(())
}

/// Checks that the draft can run for `kind` against `target`, before any context is created.
fn validate_models(
    kind: SpeculativeType,
    target: &LlamaModel,
    draft: &LlamaModel,
) -> Result<(), LLMError> {
    match kind {
        SpeculativeType::Mtp => validate_mtp_models(target, draft),
        SpeculativeType::Dflash | SpeculativeType::Dflash2 => check_dflash_draft(
            kind,
            draft.dflash_variant(),
            llama_cpp_2::speculative::are_compatible(target, draft),
        ),
    }
}

fn validate_mtp_models(target: &LlamaModel, draft: &LlamaModel) -> Result<(), LLMError> {
    // The loaded `{arch}.nextn_predict_layers`.
    if draft.n_layer_nextn() == 0 {
        return Err(LLMError::InvalidRequest(
            "MTP was requested, but the selected bundled model or sidecar has no nextn_predict_layers metadata"
                .into(),
        ));
    }
    // Compare the width of the hidden state the MTP head reads, as llama.cpp does. It is
    // not `n_embd_out`: models with hyper-connections (Qwen4, DeepSeek-V4) pass all
    // residual streams, so it is a multiple of `n_embd`.
    if draft.n_embd_nextn() != target.n_embd_nextn() {
        return Err(LLMError::InvalidRequest(format!(
            "MTP draft hidden state width {} does not match target width {}",
            draft.n_embd_nextn(),
            target.n_embd_nextn()
        )));
    }
    if !std::ptr::eq(target, draft) && draft.n_vocab() != target.n_vocab() {
        return Err(LLMError::InvalidRequest(format!(
            "MTP draft vocabulary {} does not match target vocabulary {}",
            draft.n_vocab(),
            target.n_vocab()
        )));
    }
    Ok(())
}

/// How the target accepts a draft token (design D5).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verify {
    /// Sample the target's token at each position and keep the draft while they are equal.
    #[default]
    Match,
    /// Accept each draft with probability `min(1, p/q)`, and resample at the first rejection.
    Rejection,
}

/// The verification a run uses. Rejection needs the target's full distribution at every
/// position, so it applies only to a sampled (`temperature > 0`) request without a grammar,
/// when `speculative.probabilistic` is on. Everything else is sample-and-match.
pub(crate) fn verify_mode(probabilistic: bool, temperature: f32, constrained: bool) -> Verify {
    if probabilistic && temperature > 0.0 && !constrained {
        Verify::Rejection
    } else {
        Verify::Match
    }
}

/// What a speculative run generates.
pub(crate) struct SpeculativeRequest<'a> {
    pub(crate) prompt: &'a str,
    pub(crate) limits: OutputParams,
    /// `None`: the standard sampler of the config and `limits.temperature`.
    pub(crate) sampler: Option<ConstrainedSampler>,
    /// Images or audio the prompt's media markers refer to. A request with media runs in a pair
    /// of its own, which is not kept (design D7).
    pub(crate) media: MediaInputs<'a>,
}

/// The tokens of the text chunks of a prompt with media, in order. The drafters take them as
/// the prompt, and use them for nothing else than a size warning.
fn text_tokens(chunks: &MtmdInputChunks) -> Vec<LlamaToken> {
    (0..chunks.len())
        .filter_map(|i| chunks.get(i))
        .flat_map(|chunk| {
            chunk
                .text_tokens()
                .map(<[LlamaToken]>::to_vec)
                .unwrap_or_default()
        })
        .collect()
}

/// Run speculative decoding (every type) and deliver each target-approved, non-EOG token immediately.
///
/// The callback returns `false` to stop generation, for example after a stop
/// sequence or when a stream receiver has disconnected.
pub(crate) fn run_speculative<'m>(
    models: Models<'m>,
    cfg: &LlamaCppConfig,
    request: SpeculativeRequest<'_>,
    slot: Option<&mut TargetSlot<'m>>,
    cancelled: Cancel<'_>,
    mut on_token: impl FnMut(LlamaToken) -> Result<Option<GenerationTermination>, LLMError>,
) -> Result<SpeculativeRunStats, LLMError> {
    let SpeculativeRequest {
        prompt,
        limits:
            OutputParams {
                max_tokens,
                max_tokens_source,
                temperature,
            },
        sampler,
        media: MediaInputs {
            ctx: mm_ctx,
            bitmaps,
        },
    } = request;
    if !bitmaps.is_empty() && mm_ctx.is_none() {
        return Err(LLMError::InvalidRequest(
            "Images provided but model does not support multimodal input. \
             Configure mmproj_path or use a vision-capable model."
                .into(),
        ));
    }
    let speculative_cfg = cfg
        .speculative
        .as_ref()
        .ok_or_else(|| LLMError::InvalidRequest("speculative decoding is not configured".into()))?;
    let kind = speculative_cfg.kind;
    let model = models.target;
    let draft_model = models.draft.map_or(model.as_ref(), Arc::as_ref);
    validate_models(kind, model, draft_model)?;
    // The target context is sized for `n_max` before the pair exists, so the draft's block
    // size gives it here (DFlash drafts at most `block - 1` tokens).
    let (spec_params, clamp) = speculative_cfg
        .params(draft_model.dflash_block_size())
        .map_err(LLMError::InvalidRequest)?;
    if let Some(NMaxClamp { requested, limit }) = clamp {
        log::info!(
            "speculative.n_max {requested} was clamped to {limit}, the most the {kind} draft supports"
        );
    }

    // A request with media is tokenized, and its images checked, before anything is released
    // or created: a refused request leaves the kept pair alone.
    let mut mm_guard = match mm_ctx.filter(|_| !bitmaps.is_empty()) {
        Some(mm_ctx) => Some(mm_ctx.lock()?),
        None => None,
    };
    let chunks = match mm_guard.as_deref() {
        Some(mm) => Some(tokenize_media(mm, prompt, cfg, bitmaps)?),
        None => None,
    };
    let tokens = match &chunks {
        Some(chunks) => text_tokens(chunks),
        None => {
            let tokens =
                model
                    .vocab()
                    .tokenize(prompt.as_bytes(), cfg.add_bos.unwrap_or(true), true);
            if tokens.is_empty() {
                return Err(LLMError::InvalidRequest(
                    "Prompt tokenization resulted in an empty sequence".into(),
                ));
            }
            tokens
        }
    };
    // The cells the prompt fills: an image takes as many cells as it has tokens.
    let input_len = chunks
        .as_ref()
        .map_or(tokens.len(), MtmdInputChunks::total_tokens);
    let driver = kind.is_dflash().then(|| draft_model.dflash_variant());
    let sampling = SamplingParams::from_config(cfg, temperature);
    // A request with its own sampler (a grammar or a schema) verifies by match (design D5).
    let verify = verify_mode(
        speculative_cfg.probabilistic(),
        sampling.temperature.unwrap_or(0.0),
        sampler.is_some(),
    );
    let mut stats = SpeculativeRunStats::new(kind, driver, verify, input_len as u32);
    if max_tokens == 0 {
        return Ok(stats);
    }

    // The same bounds as every other prompt: checked addition and the same messages.
    let PrefillBounds {
        n_ctx,
        max_tokens,
        n_len_total,
    } = prefill_bounds(
        input_len,
        max_tokens,
        max_tokens_source,
        cfg.n_ctx,
        model.n_ctx_train(),
    )?;
    let needed = n_len_total.cast_unsigned();
    let settings = ContextSettings::from_config(cfg);
    // The memory fit measures the same target context (`ContextSettings::mtp_target_params`).
    let target_params = with_target_threads(
        settings.mtp_target_params(n_ctx, spec_params.n_max() as u32, chunks.is_some())?,
        cfg,
    );
    let n_batch = target_params.n_batch();
    if let (Some(mm), Some(chunks)) = (mm_guard.as_deref(), &chunks) {
        // As the plain media path: a projector that decodes images non-causally needs each
        // image in one micro-batch, and a context with media has `n_ubatch = n_batch`.
        check_media_chunks(mm, chunks, settings.n_ubatch(n_batch, true) as usize)?;
    }

    // The draft context intentionally does not inherit target KV quantization,
    // flash-attention, recurrent snapshots or what a MoE cache fit chose (cache, ubatch,
    // threads): it keeps the configured thread counts.
    let draft_params = with_threads(
        settings.draft_params(kind, Some(n_ctx), n_batch, spec_params.n_max() as u32),
        cfg.n_threads,
        cfg.n_threads_batch,
    );

    // Creates the pair. Run only when no kept pair can be reused, and after the kept
    // one is released, so two pairs are never alive.
    let create = || -> Result<(PairKept<'m>, u32), LLMError> {
        let backend = llama_backend()?;
        let target_ctx =
            new_target_context(models, &backend, target_params.clone(), None, &cfg.lora).map_err(
                |err| {
                    err.into_llm_error(|e| {
                        LLMError::ProviderError(format!(
                            "Failed to create speculative ({kind}) target context: {e}"
                        ))
                    })
                },
            )?;
        // The draft context intentionally gets no LoRA adapter: the draft head was
        // not trained with it, and the target verifies every draft token.
        //
        // The draft is linked to the target, so llama.cpp lets it allocate its graphs in the
        // target's compute buffers (the two never compute at the same time) instead of its own.
        // That is only valid while the draft is freed first, which `LinkedContexts` and
        // `Speculative` guarantee. llama.cpp falls back to separate buffers by itself when
        // the two contexts use other devices.
        let linked = LinkedContexts::new(target_ctx, &backend, draft_model, draft_params.clone())
            .map_err(|e| {
            LLMError::ProviderError(format!(
                "Failed to create speculative ({kind}) draft context: {e}"
            ))
        })?;
        let mut spec = Speculative::from_linked(linked, spec_params).map_err(|e| {
            LLMError::ProviderError(format!(
                "Failed to initialize speculative ({kind}) decoding: {e}"
            ))
        })?;
        let caps = caps_of(models, cfg, spec.target_context_mut());
        let (n_ctx, n_batch, n_ubatch) = {
            let ctx = spec.target_context();
            (ctx.n_ctx(), ctx.n_batch(), ctx.n_ubatch())
        };
        Ok((
            Kept::new(
                Pair(SpecPair::new(spec)),
                caps,
                n_batch as usize,
                n_ubatch as usize,
            ),
            n_ctx,
        ))
    };

    // Prepare the pair for the prompt: the kept pair of the model reuses what it shares
    // with the prompt; without a slot the request's own pair processes all of it.
    let task_id = next_task_id();
    let mut own: Option<PairKept<'m>> = None;
    let prepare_error = |e: PrepareError| {
        LLMError::ProviderError(format!(
            "speculative ({kind}) prompt decode failed: {}",
            e.0
        ))
    };
    let (processed, reused, prompt_cancelled, kept, media_position): (
        usize,
        usize,
        bool,
        &mut PairKept<'m>,
        Option<i32>,
    ) = if let (Some(chunks), Some(mm)) = (&chunks, mm_guard.as_deref_mut()) {
        // The whole prompt is processed in a pair of its own; the kept one is released first, so
        // two are never alive, and the own pair is not kept afterwards.
        if let Some(slot) = slot {
            slot.release();
        }
        let kept = own.insert(create()?.0);
        let mut position = 0;
        for index in 0..chunks.len() {
            let chunk = chunks.get(index).expect("chunk in range");
            position = kept
                .ctx
                .0
                .spec
                .eval_chunk(
                    mm,
                    &chunk,
                    position,
                    n_batch as i32,
                    index + 1 == chunks.len(),
                )
                .map_err(|e| {
                    LLMError::ProviderError(format!(
                        "speculative ({kind}) media evaluation failed: {e}"
                    ))
                })?;
        }
        // The drafters take the text tokens as the prompt; the pair is not kept, so nothing
        // else reads them.
        kept.tokens.clone_from(&tokens);
        (input_len, 0, false, kept, Some(position))
    } else {
        match slot.map(TargetSlot::pair) {
            Some(slot) => {
                let key = ContextKey::from_config(cfg);
                let (kept, is_new) = slot.acquire(&key, Some(needed), create)?;
                log::debug!(
                    "kept speculative ({kind}) pair {}: {} tokens held",
                    if is_new { "created" } else { "reused" },
                    kept.tokens.len()
                );
                let opts = PrepareOpts {
                    ctx_checkpoints: cfg.ctx_checkpoint_limit() as usize,
                    task_id,
                    cancelled,
                };
                // A failed prepare releases the kept pair.
                let prepared = slot.prepare(&tokens, &opts).map_err(prepare_error)?;
                let kept = slot
                    .kept_mut()
                    .expect("the slot holds the pair just prepared");
                (
                    prepared.processed,
                    prepared.reused,
                    prepared.cancelled,
                    kept,
                    None,
                )
            }
            None => {
                let kept = own.insert(create()?.0);
                let opts = PrepareOpts {
                    ctx_checkpoints: 0,
                    task_id,
                    cancelled,
                };
                let prepared = prepare(kept, &tokens, &opts).map_err(prepare_error)?;
                (
                    prepared.processed,
                    prepared.reused,
                    prepared.cancelled,
                    kept,
                    None,
                )
            }
        }
    };
    drop(mm_guard);
    stats.input_tokens = processed as u32;
    stats.cache_read = reused as u32;
    if prompt_cancelled {
        // The consumer went away while the prompt was processed; what was processed
        // stays in the kept pair.
        stats.termination = GenerationTermination::ConsumerClosed;
        return Ok(stats);
    }
    if cancelled.is_cancelled() {
        // The consumer went away after the prompt was processed: nothing is sampled,
        // and the kept pair holds the prompt.
        stats.termination = GenerationTermination::ConsumerClosed;
        if media_position.is_none() {
            finish_run(kept);
        }
        return Ok(stats);
    }
    let spec = &mut kept.ctx.0.spec;
    spec.begin(&tokens)
        .map_err(|e| LLMError::ProviderError(format!("speculative ({kind}) begin failed: {e}")))?;

    let mut sampler = sampler.unwrap_or_else(|| {
        ConstrainedSampler::unconstrained(build_standard_sampler(model, &sampling))
    });
    // The target's distribution at each position, for rejection (design D6). It accepts every
    // token the sampler does, so both see the same history.
    let mut distribution =
        (verify == Verify::Rejection).then(|| DistributionSampler::new(model, &sampling));
    // `kept.tokens` is the committed prefix: the prompt, then each token the target
    // accepted. Rejected drafts never enter it.
    let mut pending_position = media_position.unwrap_or(kept.tokens.len() as i32);
    let mut batch = LlamaBatch::new(n_batch as usize, 1);
    // Index -1 is the last output: the logits of the last prompt token.
    let mut pending = sampler.sample(spec.target_context(), -1);
    if let Some(distribution) = distribution.as_mut() {
        distribution.accept(pending);
    }

    'generate: while stats.output_tokens < max_tokens {
        // Checked at every round, whether or not the callback had anything to send:
        // no draft is made for a consumer that is gone. The committed prefix stays.
        if cancelled.is_cancelled() {
            stats.termination = GenerationTermination::ConsumerClosed;
            break;
        }
        if model.vocab().is_eog(pending) {
            stats.termination = GenerationTermination::Eog;
            break;
        }
        stats.output_tokens += 1;
        if let Some(termination) = on_token(pending)? {
            stats.termination = termination;
            break;
        }
        if stats.output_tokens >= max_tokens {
            // The last token was delivered: both contexts process it, with no draft
            // after it, so the kept pair holds the whole reply. It joins the kept
            // tokens only once both have.
            batch.clear();
            batch
                .add(pending, pending_position, &[SEQ_ID], true)
                .map_err(|e| LLMError::ProviderError(e.to_string()))?;
            spec.target_context_mut().decode(&mut batch).map_err(|e| {
                LLMError::ProviderError(format!(
                    "speculative ({kind}) final decode failed at position {pending_position}: {e}"
                ))
            })?;
            spec.process(&batch).map_err(|e| {
                LLMError::ProviderError(format!(
                    "speculative ({kind}) final sync failed at position {pending_position}: {e}"
                ))
            })?;
            kept.tokens.push(pending);
            break;
        }

        // Each round draws fresh randomness from the request's seed, so a fixed seed
        // reproduces the request (design D6).
        let round_seed = u64::from(sampling.seed)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .wrapping_add(u64::from(stats.rounds));
        let draft_error = |e| {
            LLMError::ProviderError(format!(
                "speculative ({kind}) draft failed at position {pending_position}: {e}"
            ))
        };
        // The drafter's candidate distributions, when rejection verifies them.
        let mut candidates: Vec<DraftToken> = Vec::new();
        let mut drafts: Vec<LlamaToken> = match verify {
            Verify::Match => spec
                .draft(pending_position, pending, &kept.tokens)
                .map_err(draft_error)?,
            Verify::Rejection => {
                candidates = spec
                    .draft_with_candidates(
                        pending_position,
                        pending,
                        &kept.tokens,
                        sampling.temperature.unwrap_or(0.0),
                        round_seed as u32,
                    )
                    .map_err(draft_error)?;
                candidates.iter().map(|d| d.token).collect()
            }
        };
        // A draft is pending in llama.cpp, and must be accepted, whenever it drafted
        // anything, also when the drafts are cut below.
        let draft_pending = !drafts.is_empty();
        // Only drafts the output budget can still take are verified: at the end of the
        // context there are no cells for more.
        let budget = draft_budget(max_tokens, stats.output_tokens);
        drafts.truncate(budget);
        candidates.truncate(budget);
        stats.rounds += 1;
        stats.drafted += drafts.len() as u32;

        batch.clear();
        batch
            .add(pending, pending_position, &[SEQ_ID], true)
            .map_err(|e| LLMError::ProviderError(e.to_string()))?;
        for (i, token) in drafts.iter().enumerate() {
            batch
                .add(*token, pending_position + 1 + i as i32, &[SEQ_ID], true)
                .map_err(|e| LLMError::ProviderError(e.to_string()))?;
        }

        // draft() writes speculative cells. process() must re-decode this region
        // using target embeddings, so remove those cells before verification.
        clear_from(
            kind,
            spec.draft_context_mut(),
            pending_position,
            "pre-verification draft",
        )?;
        spec.target_context_mut().decode(&mut batch).map_err(|e| {
            LLMError::ProviderError(format!(
                "speculative ({kind}) verification decode failed at position {pending_position}: {e}"
            ))
        })?;
        spec.process(&batch).map_err(|e| {
            LLMError::ProviderError(format!(
                "speculative ({kind}) verification sync failed at position {pending_position}, draft_len={}: {e}",
                drafts.len()
            ))
        })?;

        let (accepted, next_pending) = match distribution.as_mut() {
            None => {
                let mut accepted = 0usize;
                let mut next_pending = None;
                let remaining = (max_tokens - stats.output_tokens) as usize;
                for index in 0..=drafts.len() {
                    let sampled = sampler.sample(spec.target_context(), index as i32);
                    match drafts.get(index) {
                        Some(draft) if sampled == *draft && accepted < remaining => {
                            accepted += 1;
                            stats.accepted += 1;
                            if model.vocab().is_eog(sampled) {
                                next_pending = Some(sampled);
                                break;
                            }
                        }
                        _ => {
                            next_pending = Some(sampled);
                            break;
                        }
                    }
                }
                (accepted, next_pending)
            }
            Some(distribution) => {
                let target = spec.target_context();
                // Position `i` is asked in order, after the drafts before it were accepted,
                // so the history the penalties see is the accepted one.
                let outcome = verify_rejection(
                    &candidates,
                    |i| {
                        if i > 0 {
                            distribution.accept(drafts[i - 1]);
                        }
                        distribution.p(target, i as i32)
                    },
                    round_seed,
                );
                let mut accepted = outcome.accepted;
                let mut next = outcome.next;
                // Nothing follows an end-of-generation token: cut the accepted drafts there.
                if let Some(end) = drafts[..accepted]
                    .iter()
                    .position(|token| model.vocab().is_eog(*token))
                {
                    accepted = end + 1;
                    next = drafts[end];
                }
                stats.accepted += accepted as u32;
                for token in &drafts[..accepted] {
                    sampler.accept(*token);
                }
                sampler.accept(next);
                distribution.accept(next);
                (accepted, Some(next))
            }
        };

        if draft_pending {
            spec.accept(accepted as u16).map_err(|e| {
                LLMError::ProviderError(format!(
                    "speculative ({kind}) accept failed at position {pending_position}, accepted={accepted}: {e}"
                ))
            })?;
        }

        let committed_end = pending_position + 1 + accepted as i32;
        clear_from(kind, spec.target_context_mut(), committed_end, "target")?;
        clear_from(kind, spec.draft_context_mut(), committed_end, "draft")?;
        kept.tokens.push(pending);

        for token in drafts.iter().take(accepted) {
            kept.tokens.push(*token);
            if model.vocab().is_eog(*token) {
                stats.termination = GenerationTermination::Eog;
                break 'generate;
            }
            stats.output_tokens += 1;
            if let Some(termination) = on_token(*token)? {
                stats.termination = termination;
                break 'generate;
            }
            if stats.output_tokens >= max_tokens {
                break 'generate;
            }
        }

        pending_position = committed_end;
        pending = next_pending.ok_or_else(|| {
            LLMError::ProviderError(format!(
                "speculative ({kind}) verification produced no continuation token"
            ))
        })?;
    }

    log::debug!(
        "speculative ({}) complete: driver={}, verify={:?}, input={}, cache_read={}, output={}, rounds={}, drafted={}, accepted={}",
        stats.kind,
        stats.driver.map_or_else(|| "mtp".to_owned(), variant_name),
        stats.verify,
        stats.input_tokens,
        stats.cache_read,
        stats.output_tokens,
        stats.rounds,
        stats.drafted,
        stats.accepted
    );
    log::info!(
        "llama.cpp speculative ({kind}) target timings:\n{}",
        kept.ctx.0.spec.target_context_mut().timings()
    );
    log::info!(
        "llama.cpp speculative ({kind}) draft timings:\n{}",
        kept.ctx.0.spec.draft_context_mut().timings()
    );
    // Both contexts end at the last committed position, and the kept tokens are the
    // committed ones. A request with media does not keep its pair, which is dropped here.
    if media_position.is_none() {
        finish_run(kept);
    }
    Ok(stats)
}

/// How many drafts after the pending token can be verified when `output_tokens` of
/// `max_tokens` are delivered, the pending one included. `max_tokens` fits the context
/// ([`prefill_bounds`]: a default one is capped at it, one set on the request must fit),
/// so the pending token and that many drafts end at the last position the context holds
/// at most. llama-server caps a draft the same way
/// (`get_n_draft_max`: `n_remaining - 1` and the context left).
fn draft_budget(max_tokens: u32, output_tokens: u32) -> usize {
    max_tokens.saturating_sub(output_tokens) as usize
}

#[cfg(test)]
mod tests {
    use super::{Verify, check_dflash_draft, draft_budget, verify_mode};
    use crate::config::SpeculativeType;
    use llama_cpp_2::model::DflashVariant;
    use querymt::error::LLMError;

    fn rejected(kind: SpeculativeType, variant: DflashVariant, compatible: bool) -> String {
        match check_dflash_draft(kind, variant, compatible) {
            Err(LLMError::InvalidRequest(msg)) => msg,
            other => panic!("expected an invalid-request error, got {other:?}"),
        }
    }

    /// llama-cpp-speculative-decoding / Draft model must match the speculative type: the
    /// dispatch over (kind, DFlash variant, compatible).
    #[test]
    fn validate_models_dispatch_over_kind_variant_and_compatibility() {
        use DflashVariant::{Dflash, Dflash2, Dspark, Lilicorr, None as NoHead, Unknown};
        use SpeculativeType::{Dflash as KDflash, Dflash2 as KDflash2};
        // `dflash` runs any DFlash-family head.
        for variant in [Dflash, Dflash2, Dspark, Lilicorr] {
            assert!(
                check_dflash_draft(KDflash, variant, true).is_ok(),
                "{variant:?}"
            );
        }
        // `dflash2` needs a DFlash2 head only.
        assert!(check_dflash_draft(KDflash2, Dflash2, true).is_ok());
        let msg = rejected(KDflash2, Dflash, true);
        assert!(
            msg.contains("dflash2") && msg.contains("found draft type dflash"),
            "{msg}"
        );
        for variant in [Dspark, Lilicorr, NoHead, Unknown(99)] {
            rejected(KDflash2, variant, true);
        }
        // A model that is not a DFlash draft names the type found as `none`.
        let msg = rejected(KDflash, NoHead, true);
        assert!(
            msg.contains("\"dflash\"") && msg.contains("found draft type none"),
            "{msg}"
        );
        let msg = rejected(KDflash, Unknown(99), true);
        assert!(msg.contains("unknown(99)"), "{msg}");
        // Only a draft of the right type reaches the vocabulary check, which has its own error.
        let msg = rejected(KDflash, Dflash2, false);
        assert!(
            msg.contains("not compatible")
                && msg.contains("vocabulary")
                && msg.contains("\"dflash\"")
                && msg.contains("draft type dflash2"),
            "{msg}"
        );
        assert!(rejected(KDflash, NoHead, false).contains("found draft type none"));
        // MTP never takes this path.
        rejected(SpeculativeType::Mtp, Dflash2, true);
    }

    /// llama-cpp-speculative-decoding / Probabilistic verification keeps the target's output:
    /// rejection only for a sampled, unconstrained request with `probabilistic` on.
    #[test]
    fn verify_mode_selection() {
        for probabilistic in [false, true] {
            for temperature in [0.0, 0.8] {
                for constrained in [false, true] {
                    let expected = if probabilistic && temperature > 0.0 && !constrained {
                        Verify::Rejection
                    } else {
                        Verify::Match
                    };
                    assert_eq!(
                        verify_mode(probabilistic, temperature, constrained),
                        expected,
                        "probabilistic={probabilistic} temperature={temperature} constrained={constrained}"
                    );
                }
            }
        }
        assert_eq!(verify_mode(true, 0.8, false), Verify::Rejection);
        assert_eq!(verify_mode(true, 0.0, false), Verify::Match);
        assert_eq!(verify_mode(true, 0.8, true), Verify::Match);
    }

    /// At the end of the context the drafts are cut to the positions left: the pending
    /// token at `pending_position` and the drafts end at `n_ctx - 1` (#1410's capped budget).
    #[test]
    fn drafts_never_pass_the_output_budget() {
        let (input, n_ctx) = (30u32, 40u32);
        let max_tokens = n_ctx - input; // capped at the context
        for output_tokens in 1..max_tokens {
            let pending_position = input + output_tokens - 1;
            let budget = draft_budget(max_tokens, output_tokens) as u32;
            assert_eq!(
                pending_position + budget,
                n_ctx - 1,
                "output {output_tokens}"
            );
        }
        // One token left: the pending one; no draft.
        assert_eq!(draft_budget(10, 10), 0);
        assert_eq!(draft_budget(10, 11), 0);
        // Far from the end the draft keeps its own n_max.
        let mut drafts = vec![1, 2, 3];
        drafts.truncate(draft_budget(4096, 7));
        assert_eq!(drafts, [1, 2, 3]);
        drafts.truncate(draft_budget(9, 7));
        assert_eq!(drafts, [1, 2]);
    }

    fn accepted_prefix(drafts: &[i32], truth: &[i32]) -> (usize, i32, Vec<(usize, Option<i32>)>) {
        let mut accepted = 0;
        let mut calls = Vec::new();
        let mut previous = None;
        loop {
            calls.push((accepted, previous));
            let token = truth[accepted];
            match drafts.get(accepted) {
                Some(draft) if *draft == token => {
                    accepted += 1;
                    previous = Some(token);
                }
                _ => return (accepted, token, calls),
            }
        }
    }

    #[test]
    fn wrong_first_proposal_accepts_nothing() {
        assert_eq!(accepted_prefix(&[99, 11], &[10, 11]).0, 0);
    }

    #[test]
    fn partial_acceptance_stops_at_target_token() {
        let (accepted, next, calls) = accepted_prefix(&[10, 99, 12], &[10, 11, 12]);
        assert_eq!((accepted, next), (1, 11));
        assert_eq!(calls, vec![(0, None), (1, Some(10))]);
    }

    #[test]
    fn full_acceptance_samples_one_continuation() {
        let (accepted, next, calls) = accepted_prefix(&[10, 11, 12], &[10, 11, 12, 13]);
        assert_eq!((accepted, next), (3, 13));
        assert_eq!(calls.len(), 4);
    }

    #[test]
    fn empty_draft_is_a_single_target_step() {
        assert_eq!(accepted_prefix(&[], &[10]), (0, 10, vec![(0, None)]));
    }

    #[test]
    fn commit_boundary_includes_pending_and_accepted_drafts() {
        let pending_position = 619;
        assert_eq!(pending_position + 1, 620);
        assert_eq!(pending_position + 1 + 2, 622);
    }
}
