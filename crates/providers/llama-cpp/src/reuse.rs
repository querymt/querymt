//! Reuse of a kept llama.cpp context between requests.
//!
//! This is a port of how llama.cpp's server prepares a slot for a new prompt
//! (`tools/server/server-context.cpp`, `server_prompt::get_reuse` in
//! `server-slot-sched.cpp`): take the tokens the kept context shares with the new
//! prompt, restore a checkpoint when the state cannot be rewound, remove what the
//! new prompt does not share, then decode the rest while taking checkpoints.
//!
//! The decision logic runs against [`ContextOps`], so it is tested without model
//! weights. The provider implements the trait for `LlamaContext`.

use llama_cpp_2::token::LlamaToken;
use std::sync::Arc;

/// A check that the consumer of a request is gone, which a backend may run on one of
/// its threads while it computes a batch (see [`ContextOps::set_abort_probe`]).
pub(crate) type AbortProbe = Arc<dyn Fn() -> bool + Send + Sync>;

/// How a request learns that its consumer is gone.
///
/// It is always checked between prompt batches. With an [`AbortProbe`], the batch being
/// computed is also stopped, on the backends that poll llama.cpp's abort callback.
#[derive(Clone, Copy)]
pub(crate) struct Cancel<'a> {
    poll: &'a dyn Fn() -> bool,
    probe: Option<&'a AbortProbe>,
}

impl<'a> Cancel<'a> {
    /// A request that is never cancelled.
    pub(crate) fn never() -> Cancel<'static> {
        fn no() -> bool {
            false
        }
        Cancel {
            poll: &no,
            probe: None,
        }
    }

    /// Checked between prompt batches only.
    #[cfg(test)]
    pub(crate) fn between_batches(poll: &'a dyn Fn() -> bool) -> Self {
        Self { poll, probe: None }
    }

    /// Checked between prompt batches, and polled by the backend while it computes one.
    pub(crate) fn with_probe(probe: &'a AbortProbe) -> Self {
        Self {
            poll: &**probe,
            probe: Some(probe),
        }
    }

    /// Whether the consumer is gone.
    pub(crate) fn is_cancelled(self) -> bool {
        (self.poll)()
    }

    fn abort_probe(self) -> Option<AbortProbe> {
        self.probe.cloned()
    }
}

/// The server's `checkpoint_min_step`: the least spacing, in tokens, between two
/// checkpoints once the list is full.
pub(crate) const CHECKPOINT_MIN_STEP: i64 = 8192;

/// A checkpoint is taken this many tokens before the end of a prompt, and again
/// `n_ubatch` earlier (ref: llama.cpp PR 20288).
pub(crate) const CHECKPOINT_TAIL: usize = 4;

/// What a context can do when the end of a sequence is removed. Mirrors
/// `common_context_seq_rm_type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SeqRm {
    /// Not supported; the model cannot be used with a kept context.
    No,
    /// Any end of a sequence can be removed.
    Part,
    /// Only whole sequences can be removed.
    Full,
    /// Partial removal bounded by the recurrent-state history.
    Bounded,
}

impl From<llama_cpp_2::context::SeqRmSupport> for SeqRm {
    fn from(value: llama_cpp_2::context::SeqRmSupport) -> Self {
        use llama_cpp_2::context::SeqRmSupport as S;
        match value {
            S::None => Self::No,
            S::Partial => Self::Part,
            S::WholeSequencesOnly => Self::Full,
            S::Bounded => Self::Bounded,
        }
    }
}

/// What the preparation needs to know about the model and the context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Caps {
    /// Whether checkpoints are taken (the server's `do_checkpoint` condition,
    /// without the limit): whole-sequence or bounded removal, or a sliding window
    /// that is not kept in full.
    pub(crate) checkpoints: bool,
    /// The server's `n_swa_reuse`: the sliding window, `0` for a recurrent or hybrid
    /// model (whose minimum position is that of its recurrent state) and with
    /// `swa_full`.
    pub(crate) n_swa_reuse: i32,
}

impl Caps {
    /// `n_swa` is the model's window, already `0` with `swa_full`.
    pub(crate) fn new(seq_rm: SeqRm, n_swa: i32, recurrent_or_hybrid: bool) -> Self {
        Self {
            checkpoints: matches!(seq_rm, SeqRm::Full | SeqRm::Bounded) || n_swa > 0,
            n_swa_reuse: if recurrent_or_hybrid { 0 } else { n_swa },
        }
    }
}

/// A saved state that cannot be rewound to, as the server's `common_prompt_checkpoint`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Checkpoint<S> {
    /// Tokens the context held when the checkpoint was taken.
    pub(crate) n_tokens: usize,
    pub(crate) pos_min: i32,
    pub(crate) pos_max: i32,
    /// The request that took it (the server's `id_task`).
    pub(crate) id_task: u64,
    pub(crate) data: S,
}

/// The operations the preparation needs from a context (a target context, or a
/// target and draft pair that move together).
pub(crate) trait ContextOps {
    /// What a checkpoint holds: the part of the state that cannot be rewound. For a
    /// speculative pair, the target's and the draft's states and the speculative state.
    type State: Clone;

    /// Drop everything the context holds (target and draft).
    fn clear(&mut self);
    /// Remove positions `from..` of sequence 0. `false` when the memory cannot.
    fn seq_rm_from(&mut self, from: i32) -> bool;
    /// Smallest position held, `-1` when empty.
    fn pos_min(&self) -> i32;
    /// Largest position held, `-1` when empty.
    fn pos_max(&self) -> i32;
    /// Save the part of the state that cannot be rewound.
    /// `None` when the state could not be saved; no checkpoint is taken then.
    fn save_state(&mut self) -> Option<Self::State>;
    /// Size of a saved state, for logs.
    fn state_size(state: &Self::State) -> usize;
    /// Restore a saved state. `false` when it cannot be restored; the caller then
    /// clears the context.
    fn restore_state(&mut self, data: &Self::State) -> bool;
    /// Decode `tokens` at positions `first_pos..`. `want_logits` is set for the batch
    /// that ends the prompt, which needs the logits of its last token.
    fn decode_prompt(
        &mut self,
        tokens: &[LlamaToken],
        first_pos: i32,
        want_logits: bool,
    ) -> Result<(), String>;
    /// Let the backend poll `probe` while it computes a batch, and stop the batch when it
    /// returns `true` (`None` removes it). Only the prompt batches of [`prepare`] run
    /// with a probe.
    fn set_abort_probe(&mut self, _probe: Option<AbortProbe>) {}
}

/// A kept context with the tokens it holds and its checkpoints.
pub(crate) struct Kept<C: ContextOps> {
    pub(crate) ctx: C,
    /// The tokens whose state the context holds, in position order.
    pub(crate) tokens: Vec<LlamaToken>,
    pub(crate) checkpoints: Vec<Checkpoint<C::State>>,
    pub(crate) caps: Caps,
    pub(crate) n_batch: usize,
    pub(crate) n_ubatch: usize,
}

impl<C: ContextOps> Kept<C> {
    pub(crate) fn new(ctx: C, caps: Caps, n_batch: usize, n_ubatch: usize) -> Self {
        Self {
            ctx,
            tokens: Vec::new(),
            checkpoints: Vec::new(),
            caps,
            n_batch: n_batch.max(1),
            n_ubatch: n_ubatch.max(1),
        }
    }

    /// Empty the context and everything kept with it.
    pub(crate) fn reset(&mut self) {
        self.ctx.clear();
        self.tokens.clear();
        self.checkpoints.clear();
    }
}

/// Options of one preparation.
pub(crate) struct PrepareOpts<'a> {
    /// `ctx_checkpoints`.
    pub(crate) ctx_checkpoints: usize,
    /// Identifies the request, so its own checkpoints are not evicted by it.
    pub(crate) task_id: u64,
    /// Checked before each prompt batch, and during it when it has a probe; a gone
    /// consumer stops the preparation.
    pub(crate) cancelled: Cancel<'a>,
}

/// What a preparation did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Prepared {
    /// Prompt tokens the context already held (`cache_read`).
    pub(crate) reused: usize,
    /// Prompt tokens decoded (`input_tokens`).
    pub(crate) processed: usize,
    /// The consumer went away before the prompt was done.
    pub(crate) cancelled: bool,
}

/// Why a preparation failed. The kept context must be released.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PrepareError(pub(crate) String);

/// Result of [`plan_reuse`], the server's `server_prompt_reuse`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReusePlan {
    pub(crate) n_past: usize,
    pub(crate) pos_next: i32,
    /// Index of the checkpoint to restore.
    pub(crate) ckpt: Option<usize>,
}

/// Port of `server_prompt::get_reuse`: decide between the live state, a checkpoint
/// and a full run.
///
/// * `n_prefix`: tokens shared with the new prompt (`> 0`).
/// * `has_new_tokens`: the new prompt is longer than `n_prefix`.
/// * `n_swa`: `0` when a state must end right before the next token.
/// * `pos_min`: minimum position of the live state.
/// * `kept_len`: tokens the context holds (text tokens take one position each).
pub(crate) fn plan_reuse<S>(
    n_prefix: usize,
    has_new_tokens: bool,
    n_swa: i32,
    pos_min: i32,
    checkpoints: &[Checkpoint<S>],
    kept_len: usize,
) -> ReusePlan {
    let mut res = ReusePlan {
        n_past: n_prefix,
        pos_next: n_prefix as i32,
        ckpt: None,
    };

    // The first evaluated token attends to the positions > pos_eval - n_swa, so a SWA
    // state starting at pos_eval - n_swa + 1 is enough, while a state without SWA must
    // end before pos_eval.
    let pos_eval = res.pos_next - i32::from(!has_new_tokens);

    // A state or a checkpoint is useful when its pos_min is below this threshold.
    let pos_min_thold = if n_swa > 0 {
        (pos_eval - n_swa + 2).max(0)
    } else {
        pos_eval.max(0)
    };

    if pos_min < pos_min_thold {
        return res;
    }

    let found = checkpoints.iter().enumerate().rev().find(|(_, cur)| {
        // workaround for [TAG_CHECKPOINTS_FIX_POS_MIN]
        if cur.pos_max > res.pos_next {
            return false;
        }
        // guarantees that a checkpoint results in at least one token being processed
        cur.pos_min < pos_min_thold || cur.pos_min == 0
    });

    let Some((index, cur)) = found else {
        res.n_past = 0;
        res.pos_next = 0;
        return res;
    };

    res.pos_next = res.pos_next.min((cur.pos_min + 1).max(cur.pos_max));
    res.n_past = (res.pos_next.max(0) as usize)
        .min(kept_len)
        .min(cur.n_tokens);
    res.ckpt = Some(index);
    res
}

fn common_prefix(a: &[LlamaToken], b: &[LlamaToken]) -> usize {
    a.iter().zip(b).take_while(|(x, y)| x == y).count()
}

/// The server's checkpoint eviction, bringing the list down to `max_len`: first the
/// checkpoints within min-step of a previous one, unless request `task_id` created
/// them, then the oldest.
fn evict_checkpoints<C: ContextOps>(kept: &mut Kept<C>, max_len: usize, task_id: u64) {
    // Only when the list is full, otherwise short prompts keep just the oldest
    // checkpoint.
    let mut last: i64 = -1;
    let mut i = 0;
    while kept.checkpoints.len() >= max_len && i < kept.checkpoints.len() {
        let cur = &kept.checkpoints[i];
        if cur.id_task != task_id && last >= 0 && cur.n_tokens as i64 <= last + CHECKPOINT_MIN_STEP
        {
            log::trace!(
                "erasing context checkpoint too close to an earlier one (n_tokens = {})",
                cur.n_tokens
            );
            kept.checkpoints.remove(i);
            continue;
        }
        last = cur.n_tokens as i64;
        i += 1;
    }

    while kept.checkpoints.len() > max_len {
        let cur = kept.checkpoints.remove(0);
        log::debug!(
            "erasing old context checkpoint (n_tokens = {}, size = {} bytes)",
            cur.n_tokens,
            C::state_size(&cur.data)
        );
    }
}

/// Port of the server's `create_checkpoint`, with `n_tokens_start` the tokens the
/// context holds before the batch is decoded.
///
/// The state is saved before any checkpoint is evicted: when the save fails, the
/// existing checkpoints, including one at the same `n_tokens`, stay usable.
fn create_checkpoint<C: ContextOps>(
    kept: &mut Kept<C>,
    n_tokens_start: usize,
    pos_min: i32,
    pos_max: i32,
    limit: usize,
    task_id: u64,
) {
    let Some(data) = kept.ctx.save_state() else {
        log::debug!("failed to save a context checkpoint at {n_tokens_start} tokens");
        return;
    };

    // Room for the new checkpoint.
    evict_checkpoints(kept, limit.saturating_sub(1), task_id);

    // Replace an existing checkpoint at the same n_tokens instead of appending a duplicate.
    kept.checkpoints.retain(|c| c.n_tokens != n_tokens_start);

    log::trace!(
        "created context checkpoint {} of {} (pos_min = {pos_min}, pos_max = {pos_max}, n_tokens = {n_tokens_start}, size = {} bytes)",
        kept.checkpoints.len() + 1,
        limit,
        C::state_size(&data)
    );
    kept.checkpoints.push(Checkpoint {
        n_tokens: n_tokens_start,
        pos_min,
        pos_max,
        id_task: task_id,
        data,
    });
}

/// Empty the context and everything kept with it.
fn reset<C: ContextOps>(kept: &mut Kept<C>) {
    kept.reset();
}

/// Prepare the kept context for `prompt` (design D1): reuse what it shares, remove
/// the rest, decode the remaining tokens and take checkpoints on the way.
///
/// When this returns, and the prompt was not cancelled, the context holds exactly
/// `prompt` and `kept.tokens == prompt`, with the logits of the last prompt token
/// available.
///
/// # Errors
///
/// A decode failure. The state of the context is then unknown and the caller must
/// release it (see [`prepare_slot`]).
pub(crate) fn prepare<C: ContextOps>(
    kept: &mut Kept<C>,
    prompt: &[LlamaToken],
    opts: &PrepareOpts<'_>,
) -> Result<Prepared, PrepareError> {
    // A consumer gone before anything changed leaves the kept context as it is.
    if opts.cancelled.is_cancelled() {
        return Ok(Prepared {
            reused: 0,
            processed: 0,
            cancelled: true,
        });
    }

    // A kept context reused under `ctx_checkpoints = 0` keeps none, and restores none.
    // The live state is untouched, so a shared prefix is still reused. A positive
    // lower limit is applied once the checkpoints the prompt cannot use are gone.
    if opts.ctx_checkpoints == 0 {
        kept.checkpoints.clear();
    }

    let n_tokens = prompt.len();

    // Tokens shared with the kept tokens.
    let mut n_past = common_prefix(&kept.tokens, prompt);
    let n_prefix = n_past;
    let mut pos_next = n_past as i32;
    let has_new_tokens = n_past < n_tokens;

    if n_past > 0 && n_past <= kept.tokens.len() {
        let pos_min = kept.ctx.pos_min();
        if pos_min < 0 {
            // The tokens say the context holds something, the memory says it does not.
            log::warn!(
                "kept context is empty but holds {} tokens",
                kept.tokens.len()
            );
            reset(kept);
            n_past = 0;
            pos_next = 0;
        } else {
            let mut reuse = plan_reuse(
                n_past,
                has_new_tokens,
                kept.caps.n_swa_reuse,
                pos_min,
                &kept.checkpoints,
                kept.tokens.len(),
            );
            if let Some(index) = reuse.ckpt {
                let restored = kept.ctx.restore_state(&kept.checkpoints[index].data);
                if !restored {
                    log::warn!(
                        "failed to restore a context checkpoint, processing the whole prompt"
                    );
                    kept.ctx.clear();
                    kept.checkpoints.clear();
                    reuse = ReusePlan {
                        n_past: 0,
                        pos_next: 0,
                        ckpt: None,
                    };
                }
            }
            if reuse.n_past == 0 && reuse.ckpt.is_none() {
                log::trace!(
                    "forcing full prompt re-processing due to lack of cache data (SWA or hybrid/recurrent memory)"
                );
            }
            pos_next = reuse.pos_next;
            n_past = reuse.n_past;
        }
    }

    // Erase checkpoints that lie after the new position or cover tokens the new prompt
    // does not share.
    kept.checkpoints
        .retain(|c| !(c.pos_max > pos_next || c.n_tokens > n_prefix));

    // A kept context reused under a lower `ctx_checkpoints` keeps no more than the
    // current limit, evicted from what the prompt can still use.
    if kept.checkpoints.len() > opts.ctx_checkpoints {
        evict_checkpoints(kept, opts.ctx_checkpoints, opts.task_id);
    }

    // At least one token must be evaluated, to have the logits of the prompt end.
    if n_past == n_tokens && n_past > 0 {
        n_past -= 1;
    }

    kept.tokens.truncate(n_past);
    if n_past == 0 {
        // Nothing is kept of the earlier state, and checkpoints of it are useless.
        kept.checkpoints.clear();
        kept.ctx.clear();
        pos_next = 0;
    } else {
        pos_next = n_past as i32;
    }

    // Remove what the new prompt does not share. The server aborts when this fails;
    // here the context is emptied and the whole prompt processed instead.
    let reused_checked = if n_past > 0 && !kept.ctx.seq_rm_from(pos_next) {
        log::warn!("failed to remove positions from {pos_next}, processing the whole prompt");
        reset(kept);
        0
    } else {
        n_past
    };
    n_past = reused_checked;

    let reused = n_past;
    let mut processed = 0usize;
    let do_checkpoint_capable = kept.caps.checkpoints && opts.ctx_checkpoints > 0;

    // While the prompt is decoded, the backend polls the probe and stops a batch for a
    // consumer that is gone. It is removed before this returns.
    let probe = opts.cancelled.abort_probe().filter(|_| n_past < n_tokens);
    let armed = probe.is_some();
    if armed {
        kept.ctx.set_abort_probe(probe);
    }
    let decoded = decode_prompt_batches(
        kept,
        prompt,
        opts,
        n_past,
        armed,
        do_checkpoint_capable,
        &mut processed,
    );
    if armed {
        kept.ctx.set_abort_probe(None);
    }

    Ok(Prepared {
        reused,
        processed,
        cancelled: decoded?,
    })
}

/// The batch loop of [`prepare`]: decode `prompt[n_past..]`, taking checkpoints on the
/// way. Returns whether the consumer went away before the prompt was done.
fn decode_prompt_batches<C: ContextOps>(
    kept: &mut Kept<C>,
    prompt: &[LlamaToken],
    opts: &PrepareOpts<'_>,
    n_past: usize,
    armed: bool,
    do_checkpoint_capable: bool,
    processed: &mut usize,
) -> Result<bool, PrepareError> {
    let n_tokens = prompt.len();
    let n_batch = kept.n_batch;
    let n_ubatch = kept.n_ubatch;

    let mut pos = n_past;
    while pos < n_tokens {
        if opts.cancelled.is_cancelled() {
            return Ok(true);
        }

        // The batch: up to n_batch tokens, ending early where a checkpoint is wanted:
        // 4 + n_ubatch and 4 tokens before the end of the prompt.
        let start = pos;
        let mut end = start;
        while end < n_tokens && end - start < n_batch {
            end += 1;
            if do_checkpoint_capable {
                let hit = [CHECKPOINT_TAIL + n_ubatch, CHECKPOINT_TAIL]
                    .into_iter()
                    .any(|offset| n_tokens == end + n_batch.min(offset));
                if hit {
                    break;
                }
            }
        }

        let complete = end == n_tokens;
        let near_prompt_end = n_tokens < end + n_ubatch;

        let mut do_checkpoint = do_checkpoint_capable;
        // Skip ordinary mid-prompt checkpoints, unless near the end of the prompt.
        if !complete && !near_prompt_end {
            do_checkpoint = false;
        }
        let pos_min = kept.ctx.pos_min();
        let pos_max = kept.ctx.pos_max();
        // Nothing to checkpoint yet.
        if do_checkpoint && pos_min < 0 {
            do_checkpoint = false;
        }
        // No need for checkpoints too close together, unless near the end.
        do_checkpoint = do_checkpoint
            && (kept.checkpoints.is_empty()
                || near_prompt_end
                || start as i64
                    > kept.checkpoints.last().map_or(0, |c| c.n_tokens as i64)
                        + CHECKPOINT_MIN_STEP);

        // The checkpoint is taken before the batch is decoded, so the batch is not part of it.
        if do_checkpoint {
            create_checkpoint(
                kept,
                start,
                pos_min,
                pos_max,
                opts.ctx_checkpoints,
                opts.task_id,
            );
        }

        if let Err(err) = kept
            .ctx
            .decode_prompt(&prompt[start..end], start as i32, complete)
        {
            if armed && opts.cancelled.is_cancelled() {
                // The backend stopped the batch for a consumer that is gone. The ubatches
                // it finished stay in the memory past the kept tokens: remove them, or drop
                // the state when the memory cannot.
                log::debug!("prompt batch at {start} stopped: the consumer is gone");
                if !kept.ctx.seq_rm_from(start as i32) {
                    log::debug!("failed to remove the stopped batch, dropping the kept state");
                    reset(kept);
                }
                return Ok(true);
            }
            return Err(PrepareError(err));
        }
        // The kept tokens follow each batch that decoded.
        kept.tokens.extend_from_slice(&prompt[start..end]);
        *processed += end - start;
        pos = end;
    }
    Ok(false)
}

#[cfg(test)]
/// [`prepare`] for a slot that may be empty. A failure releases the kept context,
/// because its state is unknown.
pub(crate) fn prepare_slot<C: ContextOps>(
    slot: &mut Option<Kept<C>>,
    prompt: &[LlamaToken],
    opts: &PrepareOpts<'_>,
) -> Result<Prepared, PrepareError> {
    let Some(kept) = slot.as_mut() else {
        return Err(PrepareError("no kept context".into()));
    };
    let result = prepare(kept, prompt, opts);
    if result.is_err() {
        *slot = None;
    }
    result
}

#[cfg(test)]
pub(crate) mod fake {
    //! A context that records what is asked of it, for tests without model weights.

    use super::{AbortProbe, ContextOps};
    use llama_cpp_2::token::LlamaToken;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) enum Call {
        Clear,
        SeqRm(i32),
        Save,
        Restore,
        Decode {
            start: i32,
            end: i32,
        },
        /// An abort probe set (`true`) or removed (`false`).
        SetAbort(bool),
    }

    /// The abort probe a fake context polls once per decode, after the first half of the
    /// batch, like a backend between two ubatches.
    pub(crate) struct Probe(pub(crate) AbortProbe);

    impl std::fmt::Debug for Probe {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Probe(..)")
        }
    }

    /// Shared with the test, so it can be read while the context is borrowed.
    #[derive(Debug, Default)]
    pub(crate) struct Shared {
        pub(crate) calls: RefCell<Vec<Call>>,
        pub(crate) decodes: Cell<usize>,
    }

    #[derive(Debug)]
    pub(crate) struct FakeContext {
        /// Position `i` holds `tokens[i]`.
        pub(crate) tokens: Vec<LlamaToken>,
        /// `false`: like a recurrent model, only whole sequences can be removed and the
        /// minimum position is that of the single state.
        pub(crate) can_rewind: bool,
        /// Fail the decode call with this 1-based index.
        pub(crate) fail_decode_at: Option<usize>,
        /// Refuse to restore a state.
        pub(crate) fail_restore: bool,
        /// Refuse to save a state.
        pub(crate) fail_save: bool,
        pub(crate) probe: Option<Probe>,
        pub(crate) shared: Rc<Shared>,
    }

    impl FakeContext {
        pub(crate) fn new(can_rewind: bool) -> Self {
            Self {
                tokens: Vec::new(),
                can_rewind,
                fail_decode_at: None,
                fail_restore: false,
                fail_save: false,
                probe: None,
                shared: Rc::default(),
            }
        }

        pub(crate) fn calls(&self) -> Vec<Call> {
            self.shared.calls.borrow().clone()
        }

        pub(crate) fn decoded_ranges(&self) -> Vec<(i32, i32)> {
            self.calls()
                .into_iter()
                .filter_map(|c| match c {
                    Call::Decode { start, end } => Some((start, end)),
                    _ => None,
                })
                .collect()
        }

        fn record(&self, call: Call) {
            self.shared.calls.borrow_mut().push(call);
        }
    }

    pub(crate) fn encode(tokens: &[LlamaToken]) -> Vec<u8> {
        tokens.iter().flat_map(|t| t.0.to_le_bytes()).collect()
    }

    pub(crate) fn decode_state(bytes: &[u8]) -> Vec<LlamaToken> {
        bytes
            .chunks(4)
            .map(|c| LlamaToken(i32::from_le_bytes(c.try_into().expect("4 bytes"))))
            .collect()
    }

    impl ContextOps for FakeContext {
        type State = Vec<u8>;

        fn clear(&mut self) {
            self.record(Call::Clear);
            self.tokens.clear();
        }

        fn seq_rm_from(&mut self, from: i32) -> bool {
            self.record(Call::SeqRm(from));
            let from = from.max(0) as usize;
            if from >= self.tokens.len() {
                return true;
            }
            if self.can_rewind || from == 0 {
                self.tokens.truncate(from);
                return true;
            }
            false
        }

        fn pos_min(&self) -> i32 {
            if self.tokens.is_empty() {
                -1
            } else if self.can_rewind {
                0
            } else {
                self.tokens.len() as i32 - 1
            }
        }

        fn pos_max(&self) -> i32 {
            self.tokens.len() as i32 - 1
        }

        fn save_state(&mut self) -> Option<Vec<u8>> {
            self.record(Call::Save);
            (!self.fail_save).then(|| encode(&self.tokens))
        }

        fn state_size(state: &Vec<u8>) -> usize {
            state.len()
        }

        fn restore_state(&mut self, data: &Vec<u8>) -> bool {
            self.record(Call::Restore);
            if self.fail_restore {
                return false;
            }
            self.tokens = decode_state(data);
            true
        }

        fn decode_prompt(
            &mut self,
            tokens: &[LlamaToken],
            first_pos: i32,
            _want_logits: bool,
        ) -> Result<(), String> {
            let n = self.shared.decodes.get() + 1;
            self.shared.decodes.set(n);
            if self.fail_decode_at == Some(n) {
                return Err("decode failed".into());
            }
            assert_eq!(
                first_pos as usize,
                self.tokens.len(),
                "a batch must continue where the context ends"
            );
            if let Some(Probe(probe)) = &self.probe
                && tokens.len() > 1
                && probe()
            {
                // Stopped after the first half: that half stays in the memory.
                let half = tokens.len() / 2;
                self.record(Call::Decode {
                    start: first_pos,
                    end: first_pos + half as i32,
                });
                self.tokens.extend_from_slice(&tokens[..half]);
                return Err("aborted".into());
            }
            self.record(Call::Decode {
                start: first_pos,
                end: first_pos + tokens.len() as i32,
            });
            self.tokens.extend_from_slice(tokens);
            Ok(())
        }

        fn set_abort_probe(&mut self, probe: Option<AbortProbe>) {
            self.record(Call::SetAbort(probe.is_some()));
            self.probe = probe.map(Probe);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{Call, FakeContext, decode_state};
    use super::*;

    const N_BATCH: usize = 64;
    const N_UBATCH: usize = 16;

    fn toks(range: std::ops::Range<i32>) -> Vec<LlamaToken> {
        range.map(LlamaToken).collect()
    }

    fn opts(limit: usize, task_id: u64) -> PrepareOpts<'static> {
        PrepareOpts {
            ctx_checkpoints: limit,
            task_id,
            cancelled: Cancel::never(),
        }
    }

    /// A kept context on a model that can be rewound.
    fn rewindable() -> Kept<FakeContext> {
        Kept::new(
            FakeContext::new(true),
            Caps::new(SeqRm::Part, 0, false),
            N_BATCH,
            N_UBATCH,
        )
    }

    /// A kept context on a hybrid model: whole sequences only.
    fn hybrid() -> Kept<FakeContext> {
        Kept::new(
            FakeContext::new(false),
            Caps::new(SeqRm::Full, 0, true),
            N_BATCH,
            N_UBATCH,
        )
    }

    /// The reply of a request: tokens decoded one by one, which the kept tokens follow.
    fn generate(kept: &mut Kept<FakeContext>, reply: &[LlamaToken]) {
        for &token in reply {
            let pos = kept.ctx.tokens.len() as i32;
            kept.ctx.decode_prompt(&[token], pos, true).unwrap();
            kept.tokens.push(token);
        }
    }

    fn run(
        kept: &mut Kept<FakeContext>,
        prompt: &[LlamaToken],
        limit: usize,
        task: u64,
    ) -> Prepared {
        let done = prepare(kept, prompt, &opts(limit, task)).unwrap();
        assert!(!done.cancelled);
        // The requirement "The context holds exactly the prompt before generation".
        assert_eq!(kept.ctx.tokens, prompt, "the context holds the prompt");
        assert_eq!(kept.tokens, prompt, "the kept tokens are the prompt");
        assert_eq!(done.reused + done.processed, prompt.len());
        done
    }

    // ---- 3.1: the fake's own tests ----

    #[test]
    fn fake_context_records_calls_and_holds_tokens() {
        let mut ctx = FakeContext::new(true);
        ctx.decode_prompt(&toks(0..3), 0, false).unwrap();
        assert_eq!(ctx.pos_min(), 0);
        assert_eq!(ctx.pos_max(), 2);
        assert!(ctx.seq_rm_from(1));
        assert_eq!(ctx.tokens, toks(0..1));
        ctx.clear();
        assert_eq!(ctx.pos_min(), -1);
        assert_eq!(
            ctx.calls(),
            [
                Call::Decode { start: 0, end: 3 },
                Call::SeqRm(1),
                Call::Clear
            ]
        );
    }

    #[test]
    fn fake_context_cannot_rewind_refuses_partial_removal() {
        let mut ctx = FakeContext::new(false);
        ctx.decode_prompt(&toks(0..5), 0, false).unwrap();
        assert_eq!(
            ctx.pos_min(),
            4,
            "a recurrent state sits at its last position"
        );
        assert!(!ctx.seq_rm_from(2));
        assert_eq!(ctx.tokens.len(), 5, "a refused removal changes nothing");
        assert!(ctx.seq_rm_from(5), "nothing to remove");
        assert!(ctx.seq_rm_from(0), "whole sequence");
        assert!(ctx.tokens.is_empty());
    }

    #[test]
    fn fake_context_saves_and_restores_a_state() {
        let mut ctx = FakeContext::new(false);
        ctx.decode_prompt(&toks(0..4), 0, false).unwrap();
        let saved = ctx.save_state().unwrap();
        ctx.decode_prompt(&toks(4..6), 4, false).unwrap();
        assert!(ctx.restore_state(&saved));
        assert_eq!(ctx.tokens, toks(0..4));
        assert_eq!(decode_state(&saved), toks(0..4));
        ctx.fail_restore = true;
        assert!(!ctx.restore_state(&saved));
    }

    #[test]
    fn fake_context_fails_the_chosen_decode() {
        let mut ctx = FakeContext::new(true);
        ctx.fail_decode_at = Some(2);
        assert!(ctx.decode_prompt(&toks(0..2), 0, false).is_ok());
        assert!(ctx.decode_prompt(&toks(2..4), 2, false).is_err());
        assert_eq!(ctx.tokens.len(), 2);
    }

    // ---- 3.2: plan and preparation on a context that can be rewound ----

    /// reuse / First request on a model
    #[test]
    fn first_request_on_a_model() {
        let mut kept = rewindable();
        let prompt = toks(0..100);
        let done = run(&mut kept, &prompt, 32, 1);
        assert_eq!((done.reused, done.processed), (0, 100));
        assert_eq!(kept.ctx.decoded_ranges(), [(0, 64), (64, 100)]);
        assert!(kept.checkpoints.is_empty());
    }

    /// reuse / Prompt that shares nothing
    #[test]
    fn prompt_that_shares_nothing() {
        let mut kept = rewindable();
        run(&mut kept, &toks(0..50), 32, 1);
        let other = toks(1000..1070);
        let done = run(&mut kept, &other, 32, 2);
        assert_eq!((done.reused, done.processed), (0, 70));
    }

    /// reuse / Same prompt sent twice
    #[test]
    fn same_prompt_sent_twice() {
        let mut kept = rewindable();
        let prompt = toks(0..100);
        run(&mut kept, &prompt, 32, 1);
        let before = kept.ctx.decoded_ranges().len();
        let done = run(&mut kept, &prompt, 32, 2);
        assert_eq!(
            (done.reused, done.processed),
            (99, 1),
            "one token is processed"
        );
        assert_eq!(kept.ctx.decoded_ranges()[before..], [(99, 100)]);
    }

    /// reuse / History edited before the end
    #[test]
    fn history_edited_before_the_end() {
        let mut kept = rewindable();
        run(&mut kept, &toks(0..12_000), 32, 1);
        let mut prompt = toks(0..8_100);
        prompt.extend(toks(50_000..50_020));
        let before = kept.ctx.decoded_ranges().len();
        let done = run(&mut kept, &prompt, 32, 2);
        assert_eq!((done.reused, done.processed), (8_100, 20));
        // Nothing of the earlier tokens after position 8,100 is left (run() asserts the
        // context equals the prompt); the first decoded position is 8,100.
        assert_eq!(kept.ctx.decoded_ranges()[before], (8_100, 8_100 + 20));
    }

    /// reuse / Shorter prompt than the kept one
    #[test]
    fn shorter_prompt_than_the_kept_one() {
        let mut kept = rewindable();
        run(&mut kept, &toks(0..120), 32, 1);
        let prompt = toks(0..60);
        let done = run(&mut kept, &prompt, 32, 2);
        assert_eq!((done.reused, done.processed), (59, 1));
        assert!(kept.ctx.calls().contains(&Call::SeqRm(59)));
    }

    /// reuse / Next step of a conversation
    #[test]
    fn next_step_of_a_conversation() {
        for (name, mut kept) in [("rewindable", rewindable()), ("cannot rewind", hybrid())] {
            let first = toks(0..8_238);
            let done = run(&mut kept, &first, 32, 1);
            assert_eq!(done.processed, 8_238, "{name}");
            // The reply is kept, and the next prompt carries it and adds 281 tokens.
            let reply = toks(60_000..60_010);
            generate(&mut kept, &reply);
            let mut second = first.clone();
            second.extend(&reply);
            second.extend(toks(70_000..70_281));
            let done = run(&mut kept, &second, 32, 2);
            assert_eq!((done.reused, done.processed), (8_248, 281), "{name}");
        }
    }

    /// reuse / Next step of a conversation, when the reply is not part of the next prompt
    #[test]
    fn next_step_after_a_reply_the_prompt_does_not_carry() {
        for (name, mut kept) in [("rewindable", rewindable()), ("cannot rewind", hybrid())] {
            let first = toks(0..8_238);
            run(&mut kept, &first, 32, 1);
            generate(&mut kept, &toks(60_000..60_010));
            let mut second = first.clone();
            second.extend(toks(70_000..70_281));
            let done = run(&mut kept, &second, 32, 2);
            if name == "rewindable" {
                assert_eq!((done.reused, done.processed), (8_238, 281), "{name}");
            } else {
                // Resumes from the checkpoint 4 tokens before the end of the first prompt.
                assert_eq!((done.reused, done.processed), (8_234, 285), "{name}");
            }
        }
    }

    // ---- 3.3: checkpoints while a prompt is decoded ----

    /// reuse / Hybrid model continues a conversation
    #[test]
    fn hybrid_model_continues_a_conversation() {
        let mut kept = hybrid();
        let first = toks(0..200);
        run(&mut kept, &first, 32, 1);
        // Checkpoints 4 + n_ubatch and 4 tokens before the end of the prompt.
        let at: Vec<usize> = kept.checkpoints.iter().map(|c| c.n_tokens).collect();
        assert_eq!(at, [200 - 4 - N_UBATCH, 200 - 4]);

        // The reply is kept; the next prompt re-renders the end, so the kept state
        // (at 210 tokens) cannot be used and processing resumes from a checkpoint.
        generate(&mut kept, &toks(900..910));
        let mut second = first.clone();
        second.extend(toks(5_000..5_030));
        let done = run(&mut kept, &second, 32, 2);
        assert_eq!(done.reused, 196);
        assert!(200 - done.reused <= N_UBATCH + 4);
        assert!(kept.ctx.calls().contains(&Call::Restore));
    }

    /// reuse / Model that can be rewound takes no checkpoint
    #[test]
    fn model_that_can_be_rewound_takes_no_checkpoint() {
        let mut kept = rewindable();
        let first = toks(0..200);
        run(&mut kept, &first, 32, 1);
        assert!(kept.checkpoints.is_empty());
        assert!(!kept.ctx.calls().contains(&Call::Save));
        let mut second = first.clone();
        second.extend(toks(5_000..5_030));
        let done = run(&mut kept, &second, 32, 2);
        assert_eq!((done.reused, done.processed), (200, 30));
    }

    fn checkpoint_at(n: usize, task: u64) -> Checkpoint<Vec<u8>> {
        Checkpoint {
            n_tokens: n,
            pos_min: n as i32 - 1,
            pos_max: n as i32 - 1,
            id_task: task,
            data: super::fake::encode(&toks(0..n as i32)),
        }
    }

    /// reuse / Limit reached during a long conversation
    #[test]
    fn limit_reached_during_a_long_conversation() {
        // Four checkpoints more than the minimum step apart: the oldest goes.
        let mut kept = hybrid();
        kept.ctx.tokens = toks(0..40_000);
        for n in [1_000, 10_000, 20_000, 30_000] {
            kept.checkpoints.push(checkpoint_at(n, 1));
        }
        create_checkpoint(&mut kept, 39_990, 39_989, 39_989, 4, 2);
        let at: Vec<usize> = kept.checkpoints.iter().map(|c| c.n_tokens).collect();
        assert_eq!(at, [10_000, 20_000, 30_000, 39_990]);

        // Four checkpoints closer than the minimum step: those close to an earlier one go.
        let mut kept = hybrid();
        kept.ctx.tokens = toks(0..100);
        for n in [10, 20, 30, 40] {
            kept.checkpoints.push(checkpoint_at(n, 1));
        }
        create_checkpoint(&mut kept, 90, 89, 89, 4, 2);
        let at: Vec<usize> = kept.checkpoints.iter().map(|c| c.n_tokens).collect();
        assert!(at.len() <= 4);
        assert_eq!(at.last(), Some(&90), "the new one is kept");
        assert_eq!(at.first(), Some(&10), "the first is kept");
    }

    /// A failed save keeps the checkpoints there were, including one at the same
    /// position and the oldest one of a full list.
    #[test]
    fn a_failed_save_keeps_the_existing_checkpoints() {
        let mut kept = hybrid();
        kept.ctx.tokens = toks(0..40_000);
        for n in [1_000, 10_000, 20_000, 30_000] {
            kept.checkpoints.push(checkpoint_at(n, 1));
        }
        kept.ctx.fail_save = true;
        create_checkpoint(&mut kept, 30_000, 29_999, 29_999, 4, 2);
        let at: Vec<usize> = kept.checkpoints.iter().map(|c| c.n_tokens).collect();
        assert_eq!(at, [1_000, 10_000, 20_000, 30_000]);

        // The save succeeds: the one at the same position is replaced.
        kept.ctx.fail_save = false;
        create_checkpoint(&mut kept, 30_000, 29_999, 29_999, 4, 2);
        let at: Vec<usize> = kept.checkpoints.iter().map(|c| c.n_tokens).collect();
        assert_eq!(at, [10_000, 20_000, 30_000]);
        assert_eq!(kept.checkpoints.last().unwrap().id_task, 2);
    }

    /// A kept context reused with `ctx_checkpoints = 0` drops its checkpoints and still
    /// reuses its live state.
    #[test]
    fn a_lower_checkpoint_limit_applies_to_a_reused_context() {
        let mut kept = rewindable();
        let first = toks(0..200);
        run(&mut kept, &first, 32, 1);
        kept.checkpoints.push(checkpoint_at(100, 1));
        kept.checkpoints.push(checkpoint_at(150, 1));
        let next = toks(0..250);
        let done = run(&mut kept, &next, 0, 2);
        assert!(kept.checkpoints.is_empty(), "the limit of zero keeps none");
        assert_eq!(done.reused, 200, "the live state is still reused");

        // A positive limit evicts the oldest.
        let mut kept = hybrid();
        kept.ctx.tokens = toks(0..40_000);
        kept.tokens = kept.ctx.tokens.clone();
        for n in [1_000, 10_000, 20_000, 30_000] {
            kept.checkpoints.push(checkpoint_at(n, 1));
        }
        let cancel = || true;
        let opts = PrepareOpts {
            ctx_checkpoints: 2,
            task_id: 2,
            cancelled: Cancel::between_batches(&cancel),
        };
        // Cancelled at once: nothing changes but the limit.
        let _ = prepare(&mut kept, &toks(0..40_000), &opts).unwrap();
        assert_eq!(
            kept.checkpoints.len(),
            4,
            "a cancelled request changes nothing"
        );
        let opts = PrepareOpts {
            ctx_checkpoints: 2,
            task_id: 2,
            cancelled: Cancel::never(),
        };
        let _ = prepare(&mut kept, &toks(0..40_001), &opts).unwrap();
        let at: Vec<usize> = kept.checkpoints.iter().map(|c| c.n_tokens).collect();
        assert!(at.len() <= 2, "{at:?}");
        assert!(!at.contains(&1_000), "the oldest goes first: {at:?}");
    }

    /// A lower limit is applied after the checkpoints past the shared prefix are gone,
    /// so it does not evict the checkpoint the prompt can restore.
    #[test]
    fn a_lower_checkpoint_limit_keeps_the_checkpoint_the_prompt_uses() {
        let mut kept = hybrid();
        kept.ctx.tokens = toks(0..40_000);
        kept.tokens = kept.ctx.tokens.clone();
        for n in [1_000, 10_000, 20_000, 30_000] {
            kept.checkpoints.push(checkpoint_at(n, 1));
        }
        // Shares 15_000 tokens: only the checkpoints at 1_000 and 10_000 are usable,
        // and evicting the oldest two first would leave neither.
        let done = run(&mut kept, &toks(0..15_000), 2, 2);
        assert!(kept.ctx.calls().contains(&Call::Restore));
        assert_eq!(
            done.reused, 10_000,
            "restored from the checkpoint at 10_000"
        );
        assert!(kept.checkpoints.len() <= 2, "{:?}", kept.checkpoints.len());
    }

    /// A consumer that is gone before preparation starts leaves the kept context as
    /// it is.
    #[test]
    fn stream_dropped_before_preparation_changes_nothing() {
        let mut kept = hybrid();
        let first = toks(0..200);
        run(&mut kept, &first, 32, 1);
        let checkpoints = kept.checkpoints.len();
        let calls = kept.ctx.calls().len();
        let gone = || true;
        let opts = PrepareOpts {
            ctx_checkpoints: 32,
            task_id: 2,
            cancelled: Cancel::between_batches(&gone),
        };
        // A prompt that shares only the start would otherwise cut the kept tokens.
        let done = prepare(&mut kept, &toks(0..50), &opts).unwrap();
        assert!(done.cancelled);
        assert_eq!((done.reused, done.processed), (0, 0));
        assert_eq!(kept.tokens, first);
        assert_eq!(kept.ctx.tokens, first);
        assert_eq!(kept.checkpoints.len(), checkpoints);
        assert_eq!(kept.ctx.calls().len(), calls, "no call reached the context");
    }

    /// reuse / Checkpoint limit of zero
    #[test]
    fn checkpoint_limit_of_zero() {
        let mut kept = hybrid();
        run(&mut kept, &toks(0..200), 0, 1);
        assert!(kept.checkpoints.is_empty());
        assert!(!kept.ctx.calls().contains(&Call::Save));
        // Without checkpoints the batches are not split at the prompt tail.
        assert_eq!(
            kept.ctx.decoded_ranges(),
            [(0, 64), (64, 128), (128, 192), (192, 200)]
        );
    }

    /// reuse / Checkpoint limit default (the count kept)
    #[test]
    fn checkpoint_limit_default_keeps_32() {
        let limit = crate::config::DEFAULT_CTX_CHECKPOINTS as usize;
        assert_eq!(limit, 32);
        let mut kept = hybrid();
        kept.ctx.tokens = toks(0..400_000);
        for i in 1..=40usize {
            // 10,000 tokens apart: more than the minimum step.
            create_checkpoint(
                &mut kept,
                i * 10_000,
                i as i32 * 10_000 - 1,
                i as i32 * 10_000 - 1,
                limit,
                i as u64,
            );
        }
        assert_eq!(kept.checkpoints.len(), 32);
        assert_eq!(kept.checkpoints.last().unwrap().n_tokens, 400_000);
        assert_eq!(kept.checkpoints.first().unwrap().n_tokens, 90_000);
    }

    // ---- 3.4: restoring, dropping and falling back ----

    /// reuse / Hybrid model with no usable checkpoint
    #[test]
    fn hybrid_model_with_no_usable_checkpoint() {
        let mut kept = hybrid();
        run(&mut kept, &toks(0..200), 32, 1);
        assert!(!kept.checkpoints.is_empty());
        // Shares only 100 tokens; every checkpoint lies after them.
        let mut prompt = toks(0..100);
        prompt.extend(toks(7_000..7_050));
        let done = run(&mut kept, &prompt, 32, 2);
        assert_eq!((done.reused, done.processed), (0, 150));
    }

    /// reuse / Hybrid model without checkpoints
    #[test]
    fn hybrid_model_without_checkpoints() {
        let mut kept = hybrid();
        let first = toks(0..200);
        run(&mut kept, &first, 0, 1);
        generate(&mut kept, &toks(900..905));
        // Differs before the end of the kept tokens.
        let mut second = first.clone();
        second.extend(toks(5_000..5_010));
        let done = run(&mut kept, &second, 0, 2);
        assert_eq!((done.reused, done.processed), (0, 210));
    }

    /// reuse / Checkpoint past an edit is dropped
    #[test]
    fn checkpoint_past_an_edit_is_dropped() {
        let mut kept = hybrid();
        kept.ctx.tokens = toks(0..12_000);
        kept.tokens = toks(0..12_000);
        for n in [7_700, 8_200, 11_900] {
            kept.checkpoints.push(checkpoint_at(n, 1));
        }
        let mut prompt = toks(0..8_100);
        prompt.extend(toks(50_000..50_050));
        let done = run(&mut kept, &prompt, 32, 2);
        assert_eq!(done.reused, 7_700, "the checkpoint at 7,700 is used");
        let at: Vec<usize> = kept
            .checkpoints
            .iter()
            .map(|c| c.n_tokens)
            .filter(|n| *n <= 8_200 || *n == 11_900)
            .collect();
        assert!(!at.contains(&8_200) && !at.contains(&11_900), "{at:?}");
        assert!(at.contains(&7_700));
    }

    #[test]
    fn hybrid_model_restores_the_state_it_resumes_from() {
        let mut kept = hybrid();
        run(&mut kept, &toks(0..200), 32, 1);
        generate(&mut kept, &toks(900..910));
        let mut second = toks(0..200);
        second.extend(toks(5_000..5_030));
        run(&mut kept, &second, 32, 2);
        assert!(kept.ctx.calls().contains(&Call::Restore));
    }

    /// reuse / Draft state cannot be restored (and any restore that fails)
    #[test]
    fn a_state_that_cannot_be_restored_means_the_whole_prompt() {
        let mut kept = hybrid();
        run(&mut kept, &toks(0..200), 32, 1);
        generate(&mut kept, &toks(900..910));
        kept.ctx.fail_restore = true;
        let mut second = toks(0..200);
        second.extend(toks(5_000..5_030));
        let done = run(&mut kept, &second, 32, 2);
        assert_eq!((done.reused, done.processed), (0, 230));
    }

    // ---- 3.5: counts, cancellation, failure ----

    /// reuse / Usage of a request that reused
    #[test]
    fn usage_of_a_request_that_reused() {
        let mut kept = Kept::new(
            FakeContext::new(true),
            Caps::new(SeqRm::Part, 0, false),
            4096,
            512,
        );
        run(&mut kept, &toks(0..8_234), 32, 1);
        let done = run(&mut kept, &toks(0..8_519), 32, 2);
        assert_eq!((done.reused, done.processed), (8_234, 285));
    }

    /// reuse / Usage of a request that reused nothing
    #[test]
    fn usage_of_a_request_that_reused_nothing() {
        let mut kept = Kept::new(
            FakeContext::new(true),
            Caps::new(SeqRm::Part, 0, false),
            4096,
            512,
        );
        let done = run(&mut kept, &toks(0..8_238), 32, 1);
        assert_eq!((done.reused, done.processed), (0, 8_238));
    }

    /// reuse / Stream dropped during prompt processing
    #[test]
    fn stream_dropped_during_prompt_processing() {
        let mut kept = rewindable();
        let prompt = toks(0..200);
        let shared = kept.ctx.shared.clone();
        let gone = move || shared.decodes.get() >= 1;
        let cancelled = PrepareOpts {
            ctx_checkpoints: 32,
            task_id: 1,
            cancelled: Cancel::between_batches(&gone),
        };
        let done = prepare(&mut kept, &prompt, &cancelled).unwrap();
        assert!(done.cancelled);
        assert_eq!(done.processed, N_BATCH, "no batch after the first");
        assert_eq!(kept.ctx.decoded_ranges(), [(0, 64)]);
        assert_eq!(kept.tokens, toks(0..64), "the kept tokens match the state");
        assert_eq!(kept.ctx.tokens, kept.tokens);

        // A following request with the same prompt reuses the first batch.
        let done = run(&mut kept, &prompt, 32, 2);
        assert_eq!((done.reused, done.processed), (64, 136));
    }

    /// A probe that turns `true` at its `n`th poll. The preparation polls it once at the
    /// start and once before each batch, and the fake context once during the batch.
    fn gone_at_poll(n: usize) -> AbortProbe {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let polls = AtomicUsize::new(0);
        Arc::new(move || polls.fetch_add(1, Ordering::Relaxed) + 1 >= n)
    }

    /// The probe is set while the prompt is decoded, and removed after.
    #[test]
    fn abort_probe_set_for_the_prompt_only() {
        let mut kept = rewindable();
        let probe: AbortProbe = Arc::new(|| false);
        let opts = PrepareOpts {
            ctx_checkpoints: 32,
            task_id: 1,
            cancelled: Cancel::with_probe(&probe),
        };
        let done = prepare(&mut kept, &toks(0..100), &opts).unwrap();
        assert!(!done.cancelled);
        let calls = kept.ctx.calls();
        let first_decode = calls
            .iter()
            .position(|c| matches!(c, Call::Decode { .. }))
            .unwrap();
        let set = calls
            .iter()
            .position(|c| *c == Call::SetAbort(true))
            .unwrap();
        assert!(set < first_decode, "{calls:?}");
        assert_eq!(calls.last(), Some(&Call::SetAbort(false)), "{calls:?}");
        assert!(kept.ctx.probe.is_none());
    }

    /// A batch stopped for a gone consumer is removed from a context that can rewind;
    /// the batches before it are kept.
    #[test]
    fn batch_stopped_by_the_probe_is_removed() {
        let mut kept = rewindable();
        let prompt = toks(0..200);
        // Poll 1: at the start; 2: before batch 1; 3: during it; 4: before batch 2;
        // 5: during it.
        let probe = gone_at_poll(5);
        let opts = PrepareOpts {
            ctx_checkpoints: 32,
            task_id: 1,
            cancelled: Cancel::with_probe(&probe),
        };
        let done = prepare(&mut kept, &prompt, &opts).unwrap();
        assert!(done.cancelled);
        assert_eq!(done.processed, N_BATCH, "only the first batch counts");
        assert_eq!(kept.ctx.decoded_ranges(), [(0, 64), (64, 96)]);
        assert!(kept.ctx.calls().contains(&Call::SeqRm(64)));
        assert_eq!(kept.tokens, toks(0..64));
        assert_eq!(kept.ctx.tokens, kept.tokens, "the stopped half is gone");
        assert_eq!(kept.ctx.calls().last(), Some(&Call::SetAbort(false)));

        // The next request reuses the first batch.
        let done = run(&mut kept, &prompt, 32, 2);
        assert_eq!((done.reused, done.processed), (64, 136));
    }

    /// When the stopped batch cannot be removed (a recurrent memory), the kept state is
    /// dropped, so the tokens never disagree with the memory.
    #[test]
    fn batch_stopped_by_the_probe_drops_a_state_that_cannot_rewind() {
        let mut kept = hybrid();
        let prompt = toks(0..200);
        let probe = gone_at_poll(5);
        let opts = PrepareOpts {
            ctx_checkpoints: 32,
            task_id: 1,
            cancelled: Cancel::with_probe(&probe),
        };
        let done = prepare(&mut kept, &prompt, &opts).unwrap();
        assert!(done.cancelled);
        assert!(kept.tokens.is_empty());
        assert!(kept.ctx.tokens.is_empty());
        assert!(kept.checkpoints.is_empty());
        assert_eq!(kept.ctx.calls().last(), Some(&Call::SetAbort(false)));
    }

    /// A decode that fails while the consumer is still there is an error, probe or not.
    #[test]
    fn failure_with_a_probe_is_still_an_error() {
        let mut slot = Some(rewindable());
        slot.as_mut().unwrap().ctx.fail_decode_at = Some(2);
        let probe: AbortProbe = Arc::new(|| false);
        let opts = PrepareOpts {
            ctx_checkpoints: 32,
            task_id: 1,
            cancelled: Cancel::with_probe(&probe),
        };
        let err = prepare_slot(&mut slot, &toks(0..200), &opts).unwrap_err();
        assert_eq!(err, PrepareError("decode failed".into()));
    }

    /// reuse / Request fails while processing
    #[test]
    fn request_fails_while_processing() {
        let mut slot = Some(rewindable());
        run(slot.as_mut().unwrap(), &toks(0..100), 32, 1);
        slot.as_mut().unwrap().ctx.fail_decode_at = Some(3);
        let err = prepare_slot(&mut slot, &toks(0..300), &opts(32, 2)).unwrap_err();
        assert_eq!(err, PrepareError("decode failed".into()));
        assert!(slot.is_none(), "the kept context is released");

        // The next request starts from an empty context.
        let mut slot = Some(rewindable());
        let done = prepare_slot(&mut slot, &toks(0..10), &opts(32, 3));
        assert_eq!(done.unwrap().reused, 0);
    }

    /// reuse / Prompt cache is on by default
    #[test]
    fn prompt_cache_is_on_by_default() {
        let cfg: crate::config::LlamaCppConfig =
            serde_json::from_str(r#"{"model": "m.gguf"}"#).unwrap();
        assert_eq!(crate::slot::bypass_reason(&cfg, false), None);
        // The second request with the same prompt start reuses tokens of the first.
        let mut kept = rewindable();
        let first = toks(0..300);
        run(&mut kept, &first, cfg.ctx_checkpoint_limit() as usize, 1);
        let mut second = first.clone();
        second.extend(toks(9_000..9_020));
        let done = run(&mut kept, &second, cfg.ctx_checkpoint_limit() as usize, 2);
        assert!(done.reused > 0);
        assert_eq!((done.reused, done.processed), (300, 20));
    }

    /// reuse / Stream dropped during generation
    #[test]
    fn stream_dropped_during_generation() {
        for (name, mut kept) in [("rewindable", rewindable()), ("cannot rewind", hybrid())] {
            let prompt = toks(0..200);
            run(&mut kept, &prompt, 32, 1);
            // The consumer goes away after 5 generated tokens: the loop stops, and the
            // kept tokens are the prompt and the tokens decoded so far.
            let reply = toks(800..805);
            generate(&mut kept, &reply);
            let mut expected = prompt.clone();
            expected.extend(&reply);
            assert_eq!(kept.tokens, expected, "{name}");
            assert_eq!(kept.ctx.tokens, expected, "{name}");

            // A following request reuses the prompt and the tokens its prompt shares.
            let mut next = expected.clone();
            next.extend(toks(5_000..5_030));
            let done = run(&mut kept, &next, 32, 2);
            assert_eq!((done.reused, done.processed), (205, 30), "{name}");
        }
    }

    /// reuse / Two conversations share a system prompt
    #[test]
    fn two_conversations_share_a_system_prompt() {
        let mut kept = rewindable();
        let system = toks(0..8_100);
        let mut a = system.clone();
        a.extend(toks(20_000..20_300));
        run(&mut kept, &a, 32, 1);
        generate(&mut kept, &toks(30_000..30_010));

        let mut b = system.clone();
        b.extend(toks(40_000..40_150));
        let done = run(&mut kept, &b, 32, 2);
        assert_eq!((done.reused, done.processed), (8_100, 150));
        // The kept context now holds B's prompt, none of A's.
        assert_eq!(kept.tokens, b);
        assert_eq!(kept.ctx.tokens, b);
    }

    #[test]
    fn plan_reuse_without_a_checkpoint_resets_the_position() {
        let plan = plan_reuse::<()>(100, true, 0, 100, &[], 100);
        assert_eq!(
            plan,
            ReusePlan {
                n_past: 0,
                pos_next: 0,
                ckpt: None
            }
        );
        // A live state that ends before the next token is used as is.
        let plan = plan_reuse::<()>(100, true, 0, 99, &[], 100);
        assert_eq!((plan.n_past, plan.pos_next, plan.ckpt), (100, 100, None));
    }

    #[test]
    fn sliding_window_threshold_accepts_a_window_that_covers_the_next_token() {
        // n_swa = 32: a state whose oldest position is within the window is usable.
        let plan = plan_reuse::<()>(100, true, 32, 69, &[], 100);
        assert_eq!(plan.n_past, 100);
        let plan = plan_reuse::<()>(100, true, 32, 70, &[], 100);
        assert_eq!(plan.n_past, 0);
    }
}
