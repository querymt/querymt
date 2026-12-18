//! The speculative pair as one kept context (design D11).
//!
//! A speculative request keeps the target context and the draft context together.
//! They move together: both are cleared, cut and checkpointed at the same positions,
//! and a checkpoint holds the target's and the draft's partial state and the
//! speculative state, as the server's `common_prompt_checkpoint` does
//! (`data_tgt`, `data_dft`, `data_spec`).
//!
//! [`Pair`] composes the operations of [`ContextOps`] over [`PairParts`], so the
//! decision logic of [`crate::reuse`] runs unchanged for the pair, and the composition
//! is tested on a fake pair without model weights.

use crate::reuse::{AbortProbe, ContextOps, Kept};
use llama_cpp_2::context::LlamaContext;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::speculative::MtpSpeculative;
use llama_cpp_2::token::LlamaToken;

/// What the pair is made of: two contexts and the speculative object that ties them.
pub(crate) trait PairParts {
    type Target: ContextOps;
    type Draft: ContextOps;

    fn target(&self) -> &Self::Target;
    fn target_mut(&mut self) -> &mut Self::Target;
    fn draft_mut(&mut self) -> &mut Self::Draft;

    /// The speculative state (`common_speculative_get_state`); `None` when it holds none.
    fn spec_state(&mut self) -> Result<Option<Vec<u8>>, String>;
    /// Restore the speculative state (`common_speculative_set_state`).
    fn set_spec_state(&mut self, data: &[u8]) -> Result<(), String>;
    /// Put the speculative state back to that of a new pair, so a prompt processed
    /// from the start does not carry state of the one before (for MTP, the hidden
    /// row the head carries into the next prompt's first token).
    fn reset_spec_state(&mut self);

    /// Decode a prompt batch in the target with an output at every position and sync
    /// the draft with it (the speculative object's `process`).
    fn process_prompt(&mut self, tokens: &[LlamaToken], first_pos: i32) -> Result<(), String>;
}

/// A checkpoint of the pair: target, draft and speculative state.
#[derive(Clone)]
pub(crate) struct PairState<T, D> {
    pub(crate) target: T,
    pub(crate) draft: D,
    pub(crate) spec: Option<Vec<u8>>,
}

/// The pair as one context.
pub(crate) struct Pair<P: PairParts>(pub(crate) P);

impl<P: PairParts> ContextOps for Pair<P> {
    type State = PairState<<P::Target as ContextOps>::State, <P::Draft as ContextOps>::State>;

    fn clear(&mut self) {
        self.0.target_mut().clear();
        self.0.draft_mut().clear();
        // A cleared pair processes its next prompt from the start, like a new one.
        self.0.reset_spec_state();
    }

    fn seq_rm_from(&mut self, from: i32) -> bool {
        // Both are tried, so a refusal by one does not leave the other untouched
        // for no reason; the caller clears both when this returns false.
        let target = self.0.target_mut().seq_rm_from(from);
        let draft = self.0.draft_mut().seq_rm_from(from);
        target && draft
    }

    fn pos_min(&self) -> i32 {
        self.0.target().pos_min()
    }

    fn pos_max(&self) -> i32 {
        self.0.target().pos_max()
    }

    fn save_state(&mut self) -> Option<Self::State> {
        let target = self.0.target_mut().save_state()?;
        let draft = self.0.draft_mut().save_state()?;
        let spec = match self.0.spec_state() {
            Ok(spec) => spec,
            Err(err) => {
                log::warn!("failed to save the speculative state: {err}");
                return None;
            }
        };
        Some(PairState {
            target,
            draft,
            spec,
        })
    }

    fn state_size(state: &Self::State) -> usize {
        <P::Target as ContextOps>::state_size(&state.target)
            + <P::Draft as ContextOps>::state_size(&state.draft)
            + state.spec.as_ref().map_or(0, Vec::len)
    }

    fn restore_state(&mut self, data: &Self::State) -> bool {
        // All three are set together; when one cannot be, the caller clears both
        // contexts and processes the whole prompt.
        if !self.0.target_mut().restore_state(&data.target) {
            return false;
        }
        if !self.0.draft_mut().restore_state(&data.draft) {
            log::warn!("the draft state of a checkpoint could not be restored");
            return false;
        }
        match &data.spec {
            Some(spec) => match self.0.set_spec_state(spec) {
                Ok(()) => true,
                Err(err) => {
                    log::warn!(
                        "the speculative state of a checkpoint could not be restored: {err}"
                    );
                    false
                }
            },
            None => true,
        }
    }

    fn decode_prompt(
        &mut self,
        tokens: &[LlamaToken],
        first_pos: i32,
        _want_logits: bool,
    ) -> Result<(), String> {
        // Every position has an output, as the speculative object needs them.
        self.0.process_prompt(tokens, first_pos)
    }

    fn set_abort_probe(&mut self, probe: Option<AbortProbe>) {
        // Both process the prompt, so both are stopped.
        self.0.target_mut().set_abort_probe(probe.clone());
        self.0.draft_mut().set_abort_probe(probe);
    }
}

/// At the end of a run, cut both contexts back to the last committed position and keep
/// only the committed tokens (`kept.tokens`): draft tokens the target rejected, and
/// accepted drafts a stop cut off, do not stay. When a context cannot be cut, the whole
/// kept state is dropped so the next request processes its whole prompt.
///
/// Returns whether the pair was kept.
pub(crate) fn finish_run<P: PairParts>(kept: &mut Kept<Pair<P>>) -> bool {
    let committed = i32::try_from(kept.tokens.len()).unwrap_or(i32::MAX);
    if kept.ctx.seq_rm_from(committed) {
        true
    } else {
        log::warn!("failed to cut the speculative pair back to {committed}, dropping its state");
        kept.reset();
        false
    }
}

/// The real pair: the speculative object, which owns the target and the draft context.
pub(crate) struct SpecPair<'m> {
    pub(crate) spec: MtpSpeculative<'m>,
    /// The speculative state of the pair when it was created.
    initial_spec: Option<Vec<u8>>,
}

impl<'m> SpecPair<'m> {
    pub(crate) fn new(mut spec: MtpSpeculative<'m>) -> Self {
        let initial_spec = match spec.state() {
            Ok(state) => state,
            Err(err) => {
                log::warn!("failed to read the initial speculative state: {err}");
                None
            }
        };
        Self { spec, initial_spec }
    }
}

impl<'m> PairParts for SpecPair<'m> {
    type Target = LlamaContext<'m>;
    type Draft = LlamaContext<'m>;

    fn target(&self) -> &Self::Target {
        self.spec.target_context()
    }
    fn target_mut(&mut self) -> &mut Self::Target {
        self.spec.target_context_mut()
    }
    fn draft_mut(&mut self) -> &mut Self::Draft {
        self.spec.draft_context_mut()
    }
    fn spec_state(&mut self) -> Result<Option<Vec<u8>>, String> {
        self.spec.state().map_err(|e| e.to_string())
    }
    fn set_spec_state(&mut self, data: &[u8]) -> Result<(), String> {
        self.spec.set_state(data).map_err(|e| e.to_string())
    }
    fn reset_spec_state(&mut self) {
        if let Some(initial) = &self.initial_spec
            && let Err(err) = self.spec.set_state(initial)
        {
            log::warn!("failed to reset the speculative state: {err}");
        }
    }
    fn process_prompt(&mut self, tokens: &[LlamaToken], first_pos: i32) -> Result<(), String> {
        let mut batch = LlamaBatch::new(tokens.len().max(1), 1);
        for (i, &token) in tokens.iter().enumerate() {
            batch
                .add(token, first_pos + i as i32, &[0], true)
                .map_err(|e| e.to_string())?;
        }
        self.spec
            .target_context_mut()
            .decode(&mut batch)
            .map_err(|e| format!("MTP prompt decode failed: {e}"))?;
        self.spec
            .process(&batch)
            .map_err(|e| format!("MTP prompt sync failed: {e}"))
    }
}

#[cfg(test)]
pub(crate) mod fake {
    //! A pair of fake contexts that records what is asked of it.

    use super::PairParts;
    use crate::reuse::ContextOps;
    use crate::reuse::fake::{FakeContext, encode};
    use llama_cpp_2::token::LlamaToken;

    pub(crate) struct FakeParts {
        pub(crate) target: FakeContext,
        pub(crate) draft: FakeContext,
        /// The speculative state last set.
        pub(crate) spec_set: Vec<Vec<u8>>,
        pub(crate) fail_spec_set: bool,
        /// How many times the speculative state was reset to a new pair's.
        pub(crate) spec_resets: usize,
    }

    impl FakeParts {
        pub(crate) fn new(can_rewind: bool) -> Self {
            Self {
                target: FakeContext::new(can_rewind),
                draft: FakeContext::new(can_rewind),
                spec_set: Vec::new(),
                fail_spec_set: false,
                spec_resets: 0,
            }
        }
    }

    impl PairParts for FakeParts {
        type Target = FakeContext;
        type Draft = FakeContext;

        fn target(&self) -> &FakeContext {
            &self.target
        }
        fn target_mut(&mut self) -> &mut FakeContext {
            &mut self.target
        }
        fn draft_mut(&mut self) -> &mut FakeContext {
            &mut self.draft
        }
        fn spec_state(&mut self) -> Result<Option<Vec<u8>>, String> {
            Ok(Some(encode(&self.target.tokens)))
        }
        fn set_spec_state(&mut self, data: &[u8]) -> Result<(), String> {
            if self.fail_spec_set {
                return Err("refused".into());
            }
            self.spec_set.push(data.to_vec());
            Ok(())
        }
        fn reset_spec_state(&mut self) {
            self.spec_resets += 1;
        }
        fn process_prompt(&mut self, tokens: &[LlamaToken], first_pos: i32) -> Result<(), String> {
            self.target.decode_prompt(tokens, first_pos, true)?;
            self.draft.decode_prompt(tokens, first_pos, true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeParts;
    use super::*;
    use crate::reuse::fake::{Call, encode};
    use crate::reuse::{Cancel, Caps, PrepareOpts, Prepared, SeqRm, prepare};

    const N_BATCH: usize = 64;
    const N_UBATCH: usize = 16;

    type FakePair = Pair<FakeParts>;

    fn toks(range: std::ops::Range<i32>) -> Vec<LlamaToken> {
        range.map(LlamaToken).collect()
    }

    fn pair(can_rewind: bool) -> Kept<FakePair> {
        let caps = if can_rewind {
            Caps::new(SeqRm::Part, 0, false)
        } else {
            Caps::new(SeqRm::Full, 0, true)
        };
        Kept::new(Pair(FakeParts::new(can_rewind)), caps, N_BATCH, N_UBATCH)
    }

    fn run(kept: &mut Kept<FakePair>, prompt: &[LlamaToken], task: u64) -> Prepared {
        let opts = PrepareOpts {
            ctx_checkpoints: 32,
            task_id: task,
            cancelled: Cancel::never(),
        };
        let done = prepare(kept, prompt, &opts).unwrap();
        // After preparation both stand at the same position and hold the prompt.
        assert_eq!(kept.ctx.0.target.tokens, prompt, "target holds the prompt");
        assert_eq!(kept.ctx.0.draft.tokens, prompt, "draft holds the prompt");
        assert_eq!(kept.tokens, prompt);
        assert_eq!(done.reused + done.processed, prompt.len());
        done
    }

    /// One speculative round: the pending token, its drafts, of which the first
    /// `accepted` are accepted. Everything is decoded in both contexts; only the
    /// committed tokens are kept.
    fn round(kept: &mut Kept<FakePair>, pending: i32, drafts: &[i32], accepted: usize) {
        let first = kept.ctx.0.target.tokens.len() as i32;
        let mut all = vec![LlamaToken(pending)];
        all.extend(drafts.iter().map(|t| LlamaToken(*t)));
        kept.ctx.0.process_prompt(&all, first).unwrap();
        kept.tokens.push(LlamaToken(pending));
        kept.tokens
            .extend(drafts.iter().take(accepted).map(|t| LlamaToken(*t)));
    }

    /// reuse / Speculative request continues a conversation
    #[test]
    fn speculative_request_continues_a_conversation() {
        for (name, mut kept) in [("rewindable", pair(true)), ("cannot rewind", pair(false))] {
            let first = toks(0..8_238);
            let done = run(&mut kept, &first, 1);
            assert_eq!((done.reused, done.processed), (0, 8_238), "{name}");
            round(&mut kept, 60_000, &[60_001, 60_002], 2);
            assert!(finish_run(&mut kept), "{name}");

            let mut second = first.clone();
            second.extend(toks(60_000..60_003));
            second.extend(toks(70_000..70_281));
            let done = run(&mut kept, &second, 2);
            assert_eq!((done.reused, done.processed), (8_241, 281), "{name}");
        }
    }

    /// reuse / Hybrid model continues a conversation, for the pair
    #[test]
    fn hybrid_model_continues_a_conversation() {
        let mut kept = pair(false);
        let first = toks(0..200);
        run(&mut kept, &first, 1);
        let at: Vec<usize> = kept.checkpoints.iter().map(|c| c.n_tokens).collect();
        assert_eq!(at, [200 - 4 - N_UBATCH, 200 - 4]);
        // Each checkpoint holds the target's and draft's state and the speculative state.
        let last = kept.checkpoints.last().unwrap();
        assert_eq!(last.data.spec, Some(encode(&first[..196])));
        assert_eq!(
            <FakePair as ContextOps>::state_size(&last.data),
            3 * 196 * 4
        );

        round(&mut kept, 900, &[901, 902], 2);
        assert!(finish_run(&mut kept));
        let mut second = first.clone();
        second.extend(toks(5_000..5_030));
        let done = run(&mut kept, &second, 2);
        assert_eq!(done.reused, 196);
        assert!(200 - done.reused <= N_UBATCH + 4);
        // All three states are set together.
        assert!(kept.ctx.0.target.calls().contains(&Call::Restore));
        assert!(kept.ctx.0.draft.calls().contains(&Call::Restore));
        assert_eq!(kept.ctx.0.spec_set, [encode(&first[..196])]);
    }

    /// reuse / Draft state cannot be restored
    #[test]
    fn draft_state_cannot_be_restored() {
        for failing in ["draft", "speculative"] {
            let mut kept = pair(false);
            let first = toks(0..200);
            run(&mut kept, &first, 1);
            round(&mut kept, 900, &[901], 1);
            assert!(finish_run(&mut kept));
            match failing {
                "draft" => kept.ctx.0.draft.fail_restore = true,
                _ => kept.ctx.0.fail_spec_set = true,
            }
            let mut second = first.clone();
            second.extend(toks(5_000..5_030));
            // The whole prompt is processed for target and draft (`run` asserts both
            // hold exactly the prompt), and the request goes on.
            let done = run(&mut kept, &second, 2);
            assert_eq!((done.reused, done.processed), (0, 230), "{failing}");
            assert!(kept.ctx.0.target.calls().contains(&Call::Clear));
            assert!(kept.ctx.0.draft.calls().contains(&Call::Clear));
        }
    }

    /// reuse / Rejected drafts are not kept
    #[test]
    fn rejected_drafts_are_not_kept() {
        let mut kept = pair(true);
        let first = toks(0..100);
        run(&mut kept, &first, 1);
        // The target accepted one of three drafts: pending 500, accepted 501, rejected 777 and 778.
        round(&mut kept, 500, &[501, 777, 778], 1);
        assert_eq!(
            kept.ctx.0.target.tokens.len(),
            104,
            "the rejected are decoded"
        );
        assert!(finish_run(&mut kept));

        let mut expected = first.clone();
        expected.extend(toks(500..502));
        assert_eq!(
            kept.tokens, expected,
            "the prompt and the accepted reply only"
        );
        assert_eq!(kept.ctx.0.target.tokens, expected);
        assert_eq!(kept.ctx.0.draft.tokens, expected);

        // The next request is prepared from exactly those.
        let mut next = expected.clone();
        next.extend(toks(9_000..9_010));
        let done = run(&mut kept, &next, 2);
        assert_eq!((done.reused, done.processed), (102, 10));
    }

    /// A prompt that shares nothing with the kept one starts from a fresh speculative
    /// state, while a usable checkpoint still restores all three states.
    #[test]
    fn an_unrelated_prompt_starts_from_a_fresh_speculative_state() {
        let mut kept = pair(false);
        run(&mut kept, &toks(0..200), 1);
        round(&mut kept, 900, &[901], 1);
        assert!(finish_run(&mut kept));
        let before = kept.ctx.0.spec_resets;
        run(&mut kept, &toks(10_000..10_100), 2);
        assert!(
            kept.ctx.0.spec_resets > before,
            "the full prefill resets the speculative state"
        );
        assert!(kept.ctx.0.spec_set.is_empty(), "no checkpoint was restored");

        // A prompt that shares its start resumes from a checkpoint: no reset.
        round(&mut kept, 900, &[901], 1);
        assert!(finish_run(&mut kept));
        let before = kept.ctx.0.spec_resets;
        let mut next = toks(10_000..10_100);
        next.extend(toks(20_000..20_030));
        let done = run(&mut kept, &next, 3);
        assert!(done.reused > 0);
        assert_eq!(kept.ctx.0.spec_resets, before);
        assert_eq!(
            kept.ctx.0.spec_set.len(),
            1,
            "the checkpoint's state is set"
        );
    }

    #[test]
    fn a_pair_that_cannot_be_cut_back_is_dropped() {
        let mut kept = pair(false);
        run(&mut kept, &toks(0..100), 1);
        round(&mut kept, 500, &[501], 0);
        // The recurrent target cannot drop the end of its sequence.
        assert!(!finish_run(&mut kept));
        assert!(kept.tokens.is_empty() && kept.checkpoints.is_empty());
        assert!(kept.ctx.0.target.tokens.is_empty());
        assert!(kept.ctx.0.draft.tokens.is_empty());
    }
}
