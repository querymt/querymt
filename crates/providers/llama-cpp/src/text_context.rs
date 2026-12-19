//! The one preparation path of the text generation entry points (design D4).
//!
//! `generate`, `generate_streaming_with_thinking` and
//! `prefill_for_tool_generation` call [`acquire_text`] to get a context that holds
//! their prompt: the kept context of the model, prepared by [`crate::reuse`], or a
//! context of their own when the request does not use the kept one.

use crate::config::LlamaCppConfig;
use crate::lora::{Models, TargetContextError, new_target_context};
use crate::pair::{Pair, SpecPair};
use crate::reuse::{
    AbortProbe, Cancel, Caps, ContextOps, Kept, PrepareError, PrepareOpts, Prepared, SeqRm, prepare,
};
use crate::slot::{ContextKey, ModelSlot};
use llama_cpp_2::context::LlamaContext;
use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::context::session::{LlamaStateSeqFlags, SeqState};
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::token::LlamaToken;
use querymt::error::LLMError;
use std::sync::atomic::{AtomicU64, Ordering};

/// The kept slot of a model: its context borrows the model of the worker. It holds a
/// target context, or the speculative pair.
pub(crate) type TargetSlot<'m> = ModelSlot<LlamaContext<'m>, Pair<SpecPair<'m>>>;

/// The kept pair of a speculative request.
pub(crate) type PairKept<'m> = Kept<Pair<SpecPair<'m>>>;

/// A kept context of the target model.
pub(crate) type TargetKept<'m> = Kept<LlamaContext<'m>>;

impl ContextOps for LlamaContext<'_> {
    type State = SeqState;

    fn clear(&mut self) {
        self.clear_kv_cache();
    }

    fn seq_rm_from(&mut self, from: i32) -> bool {
        u32::try_from(from)
            .ok()
            .and_then(|from| self.clear_kv_cache_seq(Some(0), Some(from), None).ok())
            .unwrap_or(false)
    }

    fn pos_min(&self) -> i32 {
        self.kv_cache_seq_pos_min(0)
    }

    fn pos_max(&self) -> i32 {
        self.kv_cache_seq_pos_max(0)
    }

    fn save_state(&mut self) -> Option<SeqState> {
        // The server saves with PARTIAL_ONLY: the part of the memory that cannot be
        // rolled back (recurrent state and sliding-window cells).
        match self.state_seq_get(0, LlamaStateSeqFlags::PARTIAL_ONLY) {
            Ok(state) => Some(state),
            Err(err) => {
                log::warn!("failed to save a context checkpoint: {err}");
                None
            }
        }
    }

    fn state_size(state: &SeqState) -> usize {
        state.byte_len()
    }

    fn restore_state(&mut self, data: &SeqState) -> bool {
        self.state_seq_set(data, 0).is_ok()
    }

    fn decode_prompt(
        &mut self,
        tokens: &[LlamaToken],
        first_pos: i32,
        want_logits: bool,
    ) -> Result<(), String> {
        let mut batch = LlamaBatch::new(tokens.len().max(1), 1);
        let last = tokens.len().saturating_sub(1);
        for (i, &token) in tokens.iter().enumerate() {
            batch
                .add(token, first_pos + i as i32, &[0], want_logits && i == last)
                .map_err(|e| e.to_string())?;
        }
        self.decode(&mut batch).map_err(|e| e.to_string())
    }

    fn set_abort_probe(&mut self, probe: Option<AbortProbe>) {
        match probe {
            Some(probe) => self.set_abort_callback(move || probe()),
            None => self.clear_abort_callback(),
        }
    }
}

/// Where the prepared context lives.
pub(crate) enum Holder<'a, 'm> {
    /// The kept context of the model.
    Slot(&'a mut TargetKept<'m>),
    /// A context of the request's own, freed when the request ends.
    Own(Box<TargetKept<'m>>),
}

impl<'m> Holder<'_, 'm> {
    /// A context of the request's own, which holds nothing the preparation knows of.
    pub(crate) fn own(ctx: LlamaContext<'m>) -> Self {
        let (n_batch, n_ubatch) = (ctx.n_batch() as usize, ctx.n_ubatch() as usize);
        Self::Own(Box::new(Kept::new(
            ctx,
            Caps::new(SeqRm::Part, 0, false),
            n_batch,
            n_ubatch,
        )))
    }

    pub(crate) fn kept(&mut self) -> &mut TargetKept<'m> {
        match self {
            Self::Slot(kept) => kept,
            Self::Own(kept) => kept,
        }
    }
}

/// A context that holds the request's prompt, and what it took to get there.
pub(crate) struct TextContext<'a, 'm> {
    pub(crate) holder: Holder<'a, 'm>,
    pub(crate) prepared: Prepared,
    /// The context's logical batch size.
    pub(crate) n_batch: usize,
}

/// Why a context could not be prepared.
pub(crate) enum TextError {
    Create(TargetContextError),
    Decode(String),
    /// The prompt and `max_tokens` do not fit in the context.
    DoesNotFit {
        needed: u32,
        n_ctx: u32,
    },
}

impl TextError {
    /// `create` words a context-creation failure, `decode` a failed prompt batch.
    pub(crate) fn into_llm_error(
        self,
        create: impl FnOnce(llama_cpp_2::LlamaContextLoadError) -> LLMError,
        decode: impl FnOnce(String) -> LLMError,
    ) -> LLMError {
        match self {
            Self::Create(err) => err.into_llm_error(create),
            Self::Decode(msg) => decode(msg),
            Self::DoesNotFit { needed, n_ctx } => LLMError::InvalidRequest(format!(
                "Prompt + max_tokens ({needed}) exceeds context window ({n_ctx})"
            )),
        }
    }
}

impl From<PrepareError> for TextError {
    fn from(err: PrepareError) -> Self {
        Self::Decode(err.0)
    }
}

/// A request for a prepared context.
pub(crate) struct TextRequest<'r, 'm> {
    pub(crate) models: Models<'m>,
    pub(crate) cfg: &'r LlamaCppConfig,
    pub(crate) backend: &'r LlamaBackend,
    /// The prompt, tokenized.
    pub(crate) tokens: &'r [LlamaToken],
    /// How a new context is made; the same for the kept and the own context.
    pub(crate) params: LlamaContextParams,
    /// Positions the request needs: prompt and `max_tokens`.
    pub(crate) needed: u32,
    /// Checked before each prompt batch (and during it, with a probe); a gone consumer
    /// stops the preparation.
    pub(crate) cancelled: Cancel<'r>,
}

static TASK_ID: AtomicU64 = AtomicU64::new(1);

/// A number that identifies one request's preparation (the server's `id_task`).
pub(crate) fn next_task_id() -> u64 {
    TASK_ID.fetch_add(1, Ordering::Relaxed)
}

pub(crate) fn caps_of(
    models: Models<'_>,
    cfg: &LlamaCppConfig,
    ctx: &mut LlamaContext<'_>,
) -> Caps {
    let model = models.target;
    let seq_rm = SeqRm::from(ctx.can_seq_rm());
    let n_swa = if cfg.swa_full.unwrap_or(false) {
        0
    } else {
        model.n_swa()
    };
    let caps = Caps::new(seq_rm, n_swa, model.is_recurrent() || model.is_hybrid());
    log::debug!(
        "kept context: seq_rm = {seq_rm:?}, n_swa = {n_swa}, checkpoints = {}",
        caps.checkpoints
    );
    caps
}

fn create_context<'m>(req: &TextRequest<'_, 'm>) -> Result<LlamaContext<'m>, TextError> {
    new_target_context(
        req.models,
        req.backend,
        req.params.clone(),
        None,
        &req.cfg.lora,
    )
    .map_err(TextError::Create)
}

/// Get a context that holds `req.tokens` and has their logits ready.
///
/// With a `slot` the kept context is used and prepared: the shared start of the
/// prompt is reused and the rest decoded. Without one (the request does not use the
/// kept context, or the kept context is busy) a new context is created and the whole
/// prompt is decoded in it.
///
/// A failure while the kept context is prepared releases it.
pub(crate) fn acquire_text<'a, 'm>(
    req: &TextRequest<'_, 'm>,
    slot: Option<&'a mut TargetSlot<'m>>,
) -> Result<TextContext<'a, 'm>, TextError> {
    let task_id = next_task_id();
    let Some(slot) = slot.map(TargetSlot::text) else {
        let ctx = create_context(req)?;
        let (n_ctx, n_batch, n_ubatch) = (ctx.n_ctx(), ctx.n_batch(), ctx.n_ubatch());
        if req.needed > n_ctx {
            return Err(TextError::DoesNotFit {
                needed: req.needed,
                n_ctx,
            });
        }
        let mut kept = Box::new(Kept::new(
            ctx,
            Caps::new(SeqRm::Part, 0, false),
            n_batch as usize,
            n_ubatch as usize,
        ));
        let opts = PrepareOpts {
            ctx_checkpoints: 0,
            task_id,
            cancelled: req.cancelled,
        };
        let prepared = prepare(&mut kept, req.tokens, &opts)?;
        return Ok(TextContext {
            holder: Holder::Own(kept),
            prepared,
            n_batch: n_batch as usize,
        });
    };

    let key = ContextKey::from_config(req.cfg);
    let mut created = false;
    // A context that cannot be made leaves the slot empty (the old one is released first).
    let (kept, is_new) = slot.acquire(&key, Some(req.needed), || {
        let mut ctx = create_context(req)?;
        let caps = caps_of(req.models, req.cfg, &mut ctx);
        let (n_ctx, n_batch, n_ubatch) = (ctx.n_ctx(), ctx.n_batch(), ctx.n_ubatch());
        Ok::<_, TextError>((
            Kept::new(ctx, caps, n_batch as usize, n_ubatch as usize),
            n_ctx,
        ))
    })?;
    created |= is_new;
    log::debug!(
        "kept context {}: {} tokens held",
        if created { "created" } else { "reused" },
        kept.tokens.len()
    );
    let (n_ctx, n_batch) = (kept.ctx.n_ctx(), kept.n_batch);
    if req.needed > n_ctx {
        return Err(TextError::DoesNotFit {
            needed: req.needed,
            n_ctx,
        });
    }

    let opts = PrepareOpts {
        ctx_checkpoints: req.cfg.ctx_checkpoint_limit() as usize,
        task_id,
        cancelled: req.cancelled,
    };
    // `prepare_slot` works on the slot's option; reborrow through the slot.
    let prepared = slot.prepare(req.tokens, &opts)?;
    let kept = slot
        .kept_mut()
        .expect("the slot holds the context just prepared");
    Ok(TextContext {
        holder: Holder::Slot(kept),
        prepared,
        n_batch,
    })
}

/// What the worker thread of a loaded model owns: its own clones of the models and the
/// adapters. The kept slot borrows from it.
pub(crate) struct ModelEnv {
    pub(crate) model: std::sync::Arc<llama_cpp_2::model::LlamaModel>,
    pub(crate) mtp_model: Option<std::sync::Arc<llama_cpp_2::model::LlamaModel>>,
    pub(crate) loras: std::sync::Arc<crate::lora::LoraSet>,
}

impl ModelEnv {
    pub(crate) fn models(&self) -> Models<'_> {
        Models {
            target: &self.model,
            draft: self.mtp_model.as_ref(),
            loras: &self.loras,
            // The worker's own requests use the kept slot.
            release_kept: None,
        }
    }
}

impl crate::worker::Env for ModelEnv {
    type Slot<'e> = TargetSlot<'e>;

    fn new_slot<'e>(&'e self) -> TargetSlot<'e> {
        ModelSlot::default()
    }
}

/// The worker of a loaded model, shared by every provider built on it.
pub(crate) type ModelWorker = crate::worker::SharedWorker<ModelEnv>;
