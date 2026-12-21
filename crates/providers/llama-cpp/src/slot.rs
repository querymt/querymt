//! The one kept context of a loaded model, and what identifies it (design D7, D8).

use crate::config::{LlamaCppConfig, SpeculativeConfig, SpeculativeType};
use crate::context::ContextSettings;
use crate::reuse::{ContextOps, Kept, PrepareError, PrepareOpts, Prepared, prepare};

/// Everything that shapes a context. A kept context is reused only by a request
/// whose key equals the one it was created with.
///
/// Sampling options, `max_tokens` and `reasoning_effort` are not part of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ContextKey {
    /// Context size, batch sizes, flash attention, KV cache types, `swa_full` and the
    /// MoE cache, as configured. `settings.n_ctx` is `None` when neither the config
    /// nor the fit fixed the size; the context then follows the request.
    pub(crate) settings: ContextSettings,
    pub(crate) n_threads: Option<i32>,
    pub(crate) n_threads_batch: Option<i32>,
    /// Adapter paths and scales (as `f32` bits, so the key stays `Eq`).
    pub(crate) adapters: Vec<(String, u32)>,
    /// Speculative settings: the kept context of a speculative request holds a pair.
    pub(crate) speculative: Option<SpecKey>,
}

/// The speculative settings that shape the kept pair (`p_min` as bits, so the key
/// stays `Eq`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SpecKey {
    kind: SpeculativeType,
    model: Option<String>,
    n_max: Option<u32>,
    n_min: Option<u32>,
    p_min: Option<u32>,
    n_gpu_layers: Option<u32>,
    main_gpu: Option<u32>,
    probabilistic: bool,
}

impl SpecKey {
    fn from_config(cfg: &SpeculativeConfig) -> Self {
        Self {
            kind: cfg.kind,
            model: cfg.model.clone(),
            n_max: cfg.n_max,
            n_min: cfg.n_min,
            p_min: cfg.p_min.map(f32::to_bits),
            n_gpu_layers: cfg.n_gpu_layers,
            main_gpu: cfg.main_gpu,
            probabilistic: cfg.probabilistic(),
        }
    }
}

impl ContextKey {
    pub(crate) fn from_config(cfg: &LlamaCppConfig) -> Self {
        Self {
            settings: ContextSettings::from_config(cfg),
            n_threads: cfg.target_n_threads(),
            n_threads_batch: cfg.target_n_threads_batch(),
            adapters: cfg
                .lora
                .iter()
                .map(|a| (a.path.clone(), a.scale.get().to_bits()))
                .collect(),
            speculative: cfg.speculative.as_ref().map(SpecKey::from_config),
        }
    }

    /// Whether the context size follows each request.
    pub(crate) fn is_unsized(&self) -> bool {
        self.settings.n_ctx.is_none()
    }
}

/// Why a request does not use the kept context (design D8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Bypass {
    /// The request carries images or audio.
    Media,
    /// `backend_sampling = true`.
    BackendSampling,
    /// `cache_prompt = false`.
    PromptCacheOff,
}

/// The reason a request must run in a context of its own, if any.
pub(crate) fn bypass_reason(cfg: &LlamaCppConfig, has_media: bool) -> Option<Bypass> {
    if has_media {
        Some(Bypass::Media)
    } else if cfg.backend_sampling.unwrap_or(false) {
        Some(Bypass::BackendSampling)
    } else if !cfg.cache_prompt_enabled() {
        Some(Bypass::PromptCacheOff)
    } else {
        None
    }
}

/// The kept context of a loaded model: a target context, or the speculative pair
/// (design D11). Never both: asking for one releases the other first, so a request
/// that switches speculative decoding on or off starts from an empty context and the
/// provider never holds two contexts on the model.
pub(crate) struct ModelSlot<T: ContextOps, P: ContextOps> {
    text: Slot<T>,
    pair: Slot<P>,
}

impl<T: ContextOps, P: ContextOps> Default for ModelSlot<T, P> {
    fn default() -> Self {
        Self {
            text: Slot::default(),
            pair: Slot::default(),
        }
    }
}

impl<T: ContextOps, P: ContextOps> ModelSlot<T, P> {
    /// The slot of a request without speculative decoding; the pair is released.
    pub(crate) fn text(&mut self) -> &mut Slot<T> {
        self.pair.release();
        &mut self.text
    }

    /// The slot of a speculative request; the target-only context is released.
    pub(crate) fn pair(&mut self) -> &mut Slot<P> {
        self.text.release();
        &mut self.pair
    }

    /// Drop the kept context. `true` when there was one.
    pub(crate) fn release(&mut self) -> bool {
        let text = self.text.release();
        let pair = self.pair.release();
        text || pair
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.text.is_empty() && self.pair.is_empty()
    }
}

/// The kept context of a model, if any, with the key it was created with.
pub(crate) struct Slot<C: ContextOps> {
    current: Option<Current<C>>,
}

struct Current<C: ContextOps> {
    key: ContextKey,
    /// The context's size in tokens.
    n_ctx: u32,
    kept: Kept<C>,
}

impl<C: ContextOps> Default for Slot<C> {
    fn default() -> Self {
        Self { current: None }
    }
}

impl<C: ContextOps> Slot<C> {
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.current.is_none()
    }

    /// Prepare the kept context for `prompt` (see [`prepare`]). A failure releases it,
    /// because its state is unknown.
    pub(crate) fn prepare(
        &mut self,
        prompt: &[llama_cpp_2::token::LlamaToken],
        opts: &PrepareOpts<'_>,
    ) -> Result<Prepared, PrepareError> {
        let Some(cur) = self.current.as_mut() else {
            return Err(PrepareError("no kept context".into()));
        };
        let result = prepare(&mut cur.kept, prompt, opts);
        if result.is_err() {
            self.current = None;
        }
        result
    }

    /// The kept context, if any.
    pub(crate) fn kept_mut(&mut self) -> Option<&mut Kept<C>> {
        self.current.as_mut().map(|c| &mut c.kept)
    }

    /// Drop the kept context. `true` when there was one.
    pub(crate) fn release(&mut self) -> bool {
        self.current.take().is_some()
    }

    /// The kept context for a request with `key` that needs `needed` positions
    /// (prompt and `max_tokens`), or a new one made by `create`.
    ///
    /// A kept context is reused when its key equals `key` and, for a context whose
    /// size follows the request, when it is large enough. Otherwise it is released
    /// before `create` runs, so two contexts are never held at once. `create`
    /// returns the new context and its size. Returns the context and whether it is new.
    ///
    /// # Errors
    ///
    /// Whatever `create` returns; the slot is then empty.
    pub(crate) fn acquire<E>(
        &mut self,
        key: &ContextKey,
        needed: Option<u32>,
        create: impl FnOnce() -> Result<(Kept<C>, u32), E>,
    ) -> Result<(&mut Kept<C>, bool), E> {
        let reusable = self.current.as_ref().is_some_and(|cur| {
            cur.key == *key && (!key.is_unsized() || needed.is_none_or(|n| n <= cur.n_ctx))
        });
        if reusable {
            let cur = self.current.as_mut().expect("checked above");
            return Ok((&mut cur.kept, false));
        }
        // Release before creating.
        self.current = None;
        let (kept, n_ctx) = create()?;
        let cur = self.current.insert(Current {
            key: key.clone(),
            n_ctx,
            kept,
        });
        Ok((&mut cur.kept, true))
    }

    /// Release the kept context, then run a request that cannot use it, so the two
    /// are never alive together.
    #[cfg(test)]
    pub(crate) fn release_for<R>(&mut self, _why: Bypass, run: impl FnOnce() -> R) -> R {
        self.release();
        run()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reuse::fake::FakeContext;
    use crate::reuse::{Caps, SeqRm};
    use std::cell::RefCell;
    use std::rc::Rc;

    type Log = Rc<RefCell<Vec<&'static str>>>;

    /// A fake context that logs when it is dropped.
    struct Logged {
        inner: FakeContext,
        log: Log,
    }

    impl ContextOps for Logged {
        type State = Vec<u8>;
        fn clear(&mut self) {
            self.inner.clear()
        }
        fn seq_rm_from(&mut self, from: i32) -> bool {
            self.inner.seq_rm_from(from)
        }
        fn pos_min(&self) -> i32 {
            self.inner.pos_min()
        }
        fn pos_max(&self) -> i32 {
            self.inner.pos_max()
        }
        fn save_state(&mut self) -> Option<Vec<u8>> {
            self.inner.save_state()
        }
        fn state_size(state: &Vec<u8>) -> usize {
            state.len()
        }
        fn restore_state(&mut self, data: &Vec<u8>) -> bool {
            self.inner.restore_state(data)
        }
        fn decode_prompt(
            &mut self,
            tokens: &[llama_cpp_2::token::LlamaToken],
            first_pos: i32,
            want_logits: bool,
        ) -> Result<(), String> {
            self.inner.decode_prompt(tokens, first_pos, want_logits)
        }
    }

    impl Drop for Logged {
        fn drop(&mut self) {
            self.log.borrow_mut().push("context dropped");
        }
    }

    fn cfg(extra: &str) -> LlamaCppConfig {
        serde_json::from_str(&format!(r#"{{"model": "m.gguf"{extra}}}"#)).unwrap()
    }

    fn key(extra: &str) -> ContextKey {
        ContextKey::from_config(&cfg(extra))
    }

    fn create(log: &Log, n_ctx: u32) -> Result<(Kept<Logged>, u32), ()> {
        log.borrow_mut().push("context created");
        Ok((
            Kept::new(
                Logged {
                    inner: FakeContext::new(true),
                    log: Rc::clone(log),
                },
                Caps::new(SeqRm::Part, 0, false),
                64,
                16,
            ),
            n_ctx,
        ))
    }

    /// Acquire and report whether a new context was made.
    fn acquire(slot: &mut Slot<Logged>, log: &Log, key: &ContextKey, needed: Option<u32>) -> bool {
        slot.acquire(key, needed, || create(log, 8192)).unwrap().1
    }

    /// reuse / KV cache type changed between requests
    #[test]
    fn kv_cache_type_changed_between_requests() {
        let log = Log::default();
        let mut slot = Slot::default();
        assert!(acquire(
            &mut slot,
            &log,
            &key(r#", "kv_cache_type_k": "q8_0""#),
            None
        ));
        assert!(!acquire(
            &mut slot,
            &log,
            &key(r#", "kv_cache_type_k": "q8_0""#),
            None
        ));
        // Another type: released, then a new context.
        assert!(acquire(
            &mut slot,
            &log,
            &key(r#", "kv_cache_type_k": "q4_0""#),
            None
        ));
        assert_eq!(
            *log.borrow(),
            ["context created", "context dropped", "context created"],
            "the old context is dropped before the new one is created"
        );
        // And the following request with the new type reuses.
        assert!(!acquire(
            &mut slot,
            &log,
            &key(r#", "kv_cache_type_k": "q4_0""#),
            None
        ));
    }

    /// reuse / Adapter scale changed between requests
    #[test]
    fn adapter_scale_changed_between_requests() {
        let log = Log::default();
        let mut slot = Slot::default();
        let lora = |scale: f32| format!(r#", "lora": [{{"path": "/a.gguf", "scale": {scale}}}]"#);
        assert!(acquire(&mut slot, &log, &key(&lora(1.0)), None));
        assert!(!acquire(&mut slot, &log, &key(&lora(1.0)), None));
        assert!(acquire(&mut slot, &log, &key(&lora(0.5)), None));
        // Another adapter path is another key as well.
        let other = r#", "lora": [{"path": "/b.gguf", "scale": 0.5}]"#;
        assert!(acquire(&mut slot, &log, &key(other), None));
    }

    /// reuse / Sampling options changed between requests
    #[test]
    fn sampling_options_changed_between_requests() {
        let log = Log::default();
        let mut slot = Slot::default();
        let base = key(r#", "temperature": 0.2, "top_p": 0.9, "max_tokens": 100"#);
        assert!(acquire(&mut slot, &log, &base, None));
        for other in [
            r#", "temperature": 0.9"#,
            r#", "top_p": 0.5"#,
            r#", "max_tokens": 4000"#,
            r#", "reasoning_effort": "high""#,
            r#", "top_k": 5, "min_p": 0.1"#,
        ] {
            assert!(!acquire(&mut slot, &log, &key(other), None), "{other}");
        }
        assert!(!acquire(
            &mut slot,
            &log,
            &key(r#", "temperature": 0.2, "top_p": 0.9"#),
            None
        ));
    }

    /// reuse / Unsized context large enough for the request
    #[test]
    fn unsized_context_large_enough_for_the_request() {
        let log = Log::default();
        let mut slot = Slot::default();
        let k = key("");
        assert!(k.is_unsized());
        // The kept context has 8,192 positions.
        assert!(
            slot.acquire(&k, Some(8_000), || create(&log, 8192))
                .unwrap()
                .1
        );
        // A request needing 6,000 positions reuses it.
        assert!(
            !slot
                .acquire(&k, Some(6_000), || create(&log, 8192))
                .unwrap()
                .1
        );
    }

    /// reuse / Unsized context too small for the request
    #[test]
    fn unsized_context_too_small_for_the_request() {
        let log = Log::default();
        let mut slot = Slot::default();
        let k = key("");
        assert!(
            slot.acquire(&k, Some(3_000), || create(&log, 4096))
                .unwrap()
                .1
        );
        let (_, created) = slot
            .acquire(&k, Some(6_000), || create(&log, 8192))
            .unwrap();
        assert!(created, "a larger context is created and kept");
        assert_eq!(
            *log.borrow(),
            ["context created", "context dropped", "context created"]
        );
        assert!(
            !slot
                .acquire(&k, Some(6_000), || create(&log, 8192))
                .unwrap()
                .1
        );

        // A configured size is never compared with the request.
        let sized = key(r#", "n_ctx": 4096"#);
        let mut slot = Slot::default();
        assert!(
            slot.acquire(&sized, Some(9_000), || create(&log, 4096))
                .unwrap()
                .1
        );
        assert!(
            !slot
                .acquire(&sized, Some(9_000), || create(&log, 4096))
                .unwrap()
                .1
        );
    }

    #[test]
    fn a_failed_creation_leaves_the_slot_empty() {
        let log = Log::default();
        let mut slot = Slot::default();
        assert!(acquire(&mut slot, &log, &key(""), None));
        let k = key(r#", "n_ctx": 1024"#);
        let result = slot.acquire(&k, None, || Err::<(Kept<Logged>, u32), _>("no memory"));
        assert!(result.is_err());
        assert!(slot.is_empty(), "the old context was released first");
    }

    fn bypass(extra: &str, media: bool) -> Option<Bypass> {
        bypass_reason(&cfg(extra), media)
    }

    /// reuse / Request with an image
    #[test]
    fn request_with_an_image() {
        let log = Log::default();
        let mut slot = Slot::default();
        acquire(&mut slot, &log, &key(""), None);
        assert_eq!(bypass("", true), Some(Bypass::Media));
        slot.release_for(Bypass::Media, || {
            log.borrow_mut().push("request context created")
        });
        assert_eq!(
            *log.borrow(),
            [
                "context created",
                "context dropped",
                "request context created"
            ]
        );
        assert!(slot.is_empty());
    }

    /// reuse / Request with backend sampling
    #[test]
    fn request_with_backend_sampling() {
        let log = Log::default();
        let mut slot = Slot::default();
        acquire(&mut slot, &log, &key(""), None);
        assert_eq!(
            bypass(r#", "backend_sampling": true"#, false),
            Some(Bypass::BackendSampling)
        );
        slot.release_for(Bypass::BackendSampling, || {
            log.borrow_mut().push("request context created")
        });
        assert_eq!(
            log.borrow()[1..],
            ["context dropped", "request context created"]
        );
        assert!(slot.is_empty(), "no context is kept after it");
    }

    /// reuse / Prompt cache turned off
    #[test]
    fn prompt_cache_turned_off() {
        let log = Log::default();
        let mut slot = Slot::default();
        acquire(&mut slot, &log, &key(""), None);
        assert_eq!(
            bypass(r#", "cache_prompt": false"#, false),
            Some(Bypass::PromptCacheOff)
        );
        slot.release_for(Bypass::PromptCacheOff, || {
            log.borrow_mut().push("request context created")
        });
        assert_eq!(
            log.borrow()[1..],
            ["context dropped", "request context created"]
        );
        assert!(slot.is_empty());
        assert_eq!(bypass("", false), None, "on by default");
    }

    /// `speculative.probabilistic` changes how the drafter samples, so a kept pair made with
    /// the other value is not reused. Unset and `false` are the same setting.
    #[test]
    fn probabilistic_is_part_of_the_kept_context_key() {
        let off = key(r#", "speculative": {"type": "mtp"}"#);
        let off_explicit = key(r#", "speculative": {"type": "mtp", "probabilistic": false}"#);
        let on = key(r#", "speculative": {"type": "mtp", "probabilistic": true}"#);
        assert_eq!(off, off_explicit);
        assert_ne!(off, on);
    }

    /// reuse / Changing the speculative type releases the kept context
    #[test]
    fn changing_the_speculative_type_releases_the_kept_context() {
        let spec = |kind: &str| {
            format!(r#", "speculative": {{"type": "{kind}", "model": "/models/draft.gguf"}}"#)
        };
        let (mtp, dflash, dflash2) = (
            key(&spec("mtp")),
            key(&spec("dflash")),
            key(&spec("dflash2")),
        );
        // Everything but the type is equal, so the type alone tells the keys apart.
        assert_ne!(mtp, dflash);
        assert_ne!(dflash, dflash2);
        assert_ne!(mtp, dflash2);
        // The documented alias is the same type.
        assert_eq!(dflash, key(&spec("draft-dflash")));

        let log = Log::default();
        let mut slot = ModelSlot::<Logged, Logged>::default();
        let acquire = |slot: &mut ModelSlot<Logged, Logged>, key: &ContextKey| {
            slot.pair()
                .acquire(key, None, || create(&log, 8192))
                .unwrap()
                .1
        };
        assert!(acquire(&mut slot, &dflash), "the first pair is created");
        assert!(!acquire(&mut slot, &dflash), "the same type reuses it");
        assert!(
            acquire(&mut slot, &dflash2),
            "another type creates a new pair"
        );
        assert_eq!(
            *log.borrow(),
            ["context created", "context dropped", "context created"],
            "the kept pair is released before the new one is created"
        );
    }

    /// reuse / Switching speculative decoding on or off
    #[test]
    fn switching_speculative_decoding_on_or_off() {
        let log = Log::default();
        let mut slot = ModelSlot::<Logged, Logged>::default();
        let spec = r#", "speculative": {"type": "mtp"}"#;
        // Speculative decoding no longer bypasses the kept context.
        assert_eq!(bypass(spec, false), None);
        assert_ne!(
            key(""),
            key(spec),
            "the speculative settings are in the key"
        );
        assert_ne!(
            key(spec),
            key(r#", "speculative": {"type": "mtp", "n_max": 5}"#)
        );

        let new = |slot: &mut ModelSlot<Logged, Logged>, speculative: bool| {
            let k = key(if speculative { spec } else { "" });
            let s = if speculative {
                slot.pair()
            } else {
                slot.text()
            };
            s.acquire(&k, None, || create(&log, 8192)).unwrap().1
        };
        assert!(new(&mut slot, false));
        assert!(!new(&mut slot, false), "the same kind reuses");
        // One without, then one with: released, the whole prompt is processed.
        assert!(new(&mut slot, true));
        assert_eq!(
            *log.borrow(),
            ["context created", "context dropped", "context created"],
            "the target-only context is dropped before the pair is created"
        );
        assert!(!new(&mut slot, true));
        // And the other way round.
        assert!(new(&mut slot, false));
        assert_eq!(
            log.borrow()[3..],
            ["context dropped", "context created"],
            "the pair is dropped before the target-only context is created"
        );
        assert!(slot.release());
        assert!(slot.is_empty());
    }

    #[test]
    fn requests_with_media_and_the_cache_on_bypass_first() {
        // Media wins over every other reason: it is the first one reported.
        assert_eq!(
            bypass(r#", "cache_prompt": false"#, true),
            Some(Bypass::Media)
        );
    }

    #[test]
    fn the_logged_context_is_a_fake() {
        // Guards the helper above: the wrapped context records calls like the fake.
        let log = Log::default();
        let (kept, _) = create(&log, 1).unwrap();
        assert!(kept.checkpoints.is_empty());
        assert_eq!(kept.ctx.inner.calls(), []);
    }
}
