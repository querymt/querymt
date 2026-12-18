//! Kernel-only stand-ins for the built-in middleware (task 8.8, deviations.md
//! DEV-149 tests point 1.2 and 1.3). A kernel test that needs only "some driver
//! that stops for compaction" or "some driver that queues a notice" uses one of
//! these, so it does not name the package's middleware. A stand-in decides
//! nothing a test asserts about: tests of what the real middleware decides use
//! the real one.

use crate::middleware::{
    ContextPolicy, FactoryCx, HookCx, Middleware, MiddlewareFactory, MiddlewareRegistry,
    PreparedBatch, PreparedCallVerdict, Result, StepVerdict, Stop, TurnInfo, TurnMiddleware,
    enabled_flag,
};
use async_trait::async_trait;
use querymt_agent_core::events::{SessionLimits, StopType};
use querymt_agent_core::model::NoticeSource;
use std::sync::Arc;

/// A driver that reports a fixed fallback context size and nothing else (the
/// kernel reads it for models with no published window; DEV-161 point 1).
pub struct FallbackSize {
    tokens: usize,
}

impl FallbackSize {
    /// A driver whose fallback context size is `tokens`.
    pub fn of(tokens: usize) -> Self {
        Self { tokens }
    }
}

impl Middleware for FallbackSize {
    fn name(&self) -> &'static str {
        "FallbackSize"
    }

    fn fallback_context_tokens(&self) -> Option<usize> {
        Some(self.tokens)
    }

    fn supports_restricted_turns(&self) -> bool {
        true
    }

    fn begin_turn(&self, _turn: &TurnInfo<'_>) -> Box<dyn TurnMiddleware> {
        Box::new(NoDecision)
    }
}

/// A driver that sets the loop's [`ContextPolicy`] and its fallback context
/// size and decides nothing: what the package's context middleware supplies,
/// for tests of what the loop does with the policy.
pub struct FixedContextPolicy {
    policy: ContextPolicy,
}

impl FixedContextPolicy {
    /// The policy of the context middleware's default configuration (85%,
    /// a fallback window of 32 000 tokens, no limit set by hand), with
    /// `compact_at_percent`.
    pub fn compacting_at(compact_at_percent: u32) -> Self {
        Self::of(ContextPolicy {
            compact_at_percent: Some(compact_at_percent),
            fallback_window: 32_000,
            manual_window: None,
        })
    }

    /// A driver that sets `policy`.
    pub fn of(policy: ContextPolicy) -> Self {
        Self { policy }
    }
}

impl Middleware for FixedContextPolicy {
    fn name(&self) -> &'static str {
        "FixedContextPolicy"
    }

    fn fallback_context_tokens(&self) -> Option<usize> {
        Some(self.policy.fallback_window)
    }

    fn context_policy(&self) -> Option<ContextPolicy> {
        Some(self.policy)
    }

    fn supports_restricted_turns(&self) -> bool {
        true
    }

    fn begin_turn(&self, _turn: &TurnInfo<'_>) -> Box<dyn TurnMiddleware> {
        Box::new(NoDecision)
    }
}

/// Has the loop compact a request that would fill 85% of a fixed window of
/// `max_tokens` (its [`ContextPolicy`]), and queues one usage notice at the
/// start of a step once the last reply reported 80% (once per run): the
/// trigger that compaction tests need, as the package's context middleware
/// sets it.
pub struct CompactionTrigger {
    max_tokens: usize,
}

impl CompactionTrigger {
    /// A trigger for a context window of `max_tokens`.
    pub fn at_window(max_tokens: usize) -> Self {
        Self { max_tokens }
    }
}

impl Middleware for CompactionTrigger {
    fn name(&self) -> &'static str {
        "CompactionTrigger"
    }

    fn fallback_context_tokens(&self) -> Option<usize> {
        Some(32_000)
    }

    fn context_policy(&self) -> Option<ContextPolicy> {
        Some(ContextPolicy {
            compact_at_percent: Some(85),
            fallback_window: 32_000,
            manual_window: Some(self.max_tokens),
        })
    }

    fn supports_restricted_turns(&self) -> bool {
        true
    }

    fn begin_turn(&self, _turn: &TurnInfo<'_>) -> Box<dyn TurnMiddleware> {
        Box::new(CompactionTriggerTurn {
            max_tokens: self.max_tokens,
            warned: false,
        })
    }
}

struct CompactionTriggerTurn {
    max_tokens: usize,
    warned: bool,
}

#[async_trait]
impl TurnMiddleware for CompactionTriggerTurn {
    async fn on_step_start(&mut self, cx: &mut HookCx<'_>) -> Result<StepVerdict> {
        let current = cx.stats().context_tokens;
        if !self.warned && current >= self.max_tokens * 80 / 100 {
            self.warned = true;
            cx.queue_notice(
                NoticeSource::ContextUsage,
                format!(
                    "Warning: context usage is at {current} / {} tokens",
                    self.max_tokens
                ),
            );
        }
        Ok(StepVerdict::Proceed)
    }
}

/// Queues `note` as a parallel-edit notice for every batch of two or more tool
/// calls, and lets every call proceed.
pub struct BatchNote {
    note: String,
}

impl BatchNote {
    /// A note queued for each batch of two or more calls.
    pub fn of(note: &str) -> Self {
        Self {
            note: note.to_string(),
        }
    }
}

impl Middleware for BatchNote {
    fn name(&self) -> &'static str {
        "BatchNote"
    }

    fn supports_restricted_turns(&self) -> bool {
        true
    }

    fn begin_turn(&self, _turn: &TurnInfo<'_>) -> Box<dyn TurnMiddleware> {
        Box::new(BatchNoteTurn {
            note: self.note.clone(),
        })
    }
}

/// A driver that only reports a price cap through `limits()` (the kernel reads the
/// cap to refuse a dispatch that would exceed it, and to warn). Its turn decides
/// nothing: a test that needs the real middleware's own stop at a step uses the real one.
pub struct PriceCap {
    max_cost_usd: f64,
}

impl PriceCap {
    /// A driver that reports `max_cost_usd` as the session's price cap.
    pub fn at(max_cost_usd: f64) -> Self {
        Self { max_cost_usd }
    }
}

impl Middleware for PriceCap {
    fn name(&self) -> &'static str {
        "PriceCap"
    }

    fn begin_turn(&self, _turn: &TurnInfo<'_>) -> Box<dyn TurnMiddleware> {
        Box::new(NoDecision)
    }

    fn supports_restricted_turns(&self) -> bool {
        true
    }

    fn limits(&self) -> Option<SessionLimits> {
        Some(SessionLimits {
            max_steps: None,
            max_turns: None,
            max_cost_usd: Some(self.max_cost_usd),
        })
    }
}

/// Stops a run with `StopType::StepLimit` once `max_steps` steps have started, and
/// reports `max_steps` through `limits()`: the step limit of a fixture whose
/// `with_max_steps` the package's own driver enforces after 8.8 (deviations.md
/// DEV-128 point 5). The count is the run's own (`stats().steps`), as the real
/// limit reads it, so a second run on one session starts again; the text is the
/// real middleware's.
pub struct StepLimit {
    max_steps: usize,
}

impl StepLimit {
    /// A driver that stops a run after `max_steps` steps.
    pub fn after(max_steps: usize) -> Self {
        Self { max_steps }
    }
}

impl Middleware for StepLimit {
    fn name(&self) -> &'static str {
        "StepLimit"
    }

    fn begin_turn(&self, _turn: &TurnInfo<'_>) -> Box<dyn TurnMiddleware> {
        Box::new(StepLimitTurn {
            max_steps: self.max_steps,
        })
    }

    fn supports_restricted_turns(&self) -> bool {
        true
    }

    fn limits(&self) -> Option<SessionLimits> {
        Some(SessionLimits {
            max_steps: Some(u32::try_from(self.max_steps).unwrap_or(u32::MAX)),
            max_turns: None,
            max_cost_usd: None,
        })
    }
}

struct StepLimitTurn {
    max_steps: usize,
}

#[async_trait]
impl TurnMiddleware for StepLimitTurn {
    async fn on_step_start(&mut self, cx: &mut HookCx<'_>) -> Result<StepVerdict> {
        if cx.stats().steps >= self.max_steps {
            return Ok(StepVerdict::Stop(Stop::new(
                StopType::StepLimit,
                format!("Max steps ({}) reached", self.max_steps),
            )));
        }
        Ok(StepVerdict::Proceed)
    }
}

struct NoDecision;

#[async_trait]
impl TurnMiddleware for NoDecision {}

/// A driver that has a name and decides nothing: what a stub factory or a
/// stub default builds, so the assembly's order and skip rules can be tested
/// without the package's middleware.
pub struct NamedDriver(pub &'static str);

impl Middleware for NamedDriver {
    fn name(&self) -> &'static str {
        self.0
    }

    fn begin_turn(&self, _turn: &TurnInfo<'_>) -> Box<dyn TurnMiddleware> {
        Box::new(NoDecision)
    }
}

struct StubFactory {
    type_name: &'static str,
    driver_name: &'static str,
}

impl MiddlewareFactory for StubFactory {
    fn type_name(&self) -> &'static str {
        self.type_name
    }

    fn create(
        &self,
        config: &serde_json::Value,
        _cx: &FactoryCx<'_>,
    ) -> anyhow::Result<Option<Arc<dyn Middleware>>> {
        Ok(enabled_flag(config)?
            .then(|| Arc::new(NamedDriver(self.driver_name)) as Arc<dyn Middleware>))
    }
}

/// Driver names of the stub table, the built-in ones (the kernel's tests name
/// them through these constants, not as strings of their own).
pub const DEDUP_DRIVER: &str = "DedupCheckMiddleware";
/// See [`DEDUP_DRIVER`].
pub const CONTEXT_DRIVER: &str = "ContextMiddleware";
/// See [`DEDUP_DRIVER`].
pub const RECOVERY_DRIVER: &str = "OutputLimitRecoveryMiddleware";
/// See [`DEDUP_DRIVER`].
pub const GUARD_DRIVER: &str = "ParallelEditGuard";

/// A table with the shape of the built-in one and drivers that decide
/// nothing: the named factories `dedup_check`, `context`,
/// `output_limit_recovery` and `parallel_edit_guard` (each honours
/// `enabled`), and the three defaults, context only under automatic
/// compaction, in the built-in order. The driver names are the built-in
/// ones, so a test can install a driver of such a name itself.
#[must_use]
pub fn stub_middleware_table() -> MiddlewareRegistry {
    let mut table = MiddlewareRegistry::empty();
    let kinds = [
        ("dedup_check", DEDUP_DRIVER),
        ("context", CONTEXT_DRIVER),
        ("output_limit_recovery", RECOVERY_DRIVER),
        ("parallel_edit_guard", GUARD_DRIVER),
    ];
    for (type_name, driver_name) in kinds {
        table.register(Arc::new(StubFactory {
            type_name,
            driver_name,
        }));
    }
    table.register_default(
        "context",
        CONTEXT_DRIVER,
        |config| config.execution_policy.compaction.auto,
        |_| Arc::new(NamedDriver(CONTEXT_DRIVER)),
    );
    for (entry_type, driver_name) in kinds[2..].iter().copied() {
        table.register_default(
            entry_type,
            driver_name,
            |_| true,
            move |_| Arc::new(NamedDriver(driver_name)),
        );
    }
    table
}

struct BatchNoteTurn {
    note: String,
}

#[async_trait]
impl TurnMiddleware for BatchNoteTurn {
    async fn on_prepared_tool_calls(
        &mut self,
        cx: &mut HookCx<'_>,
        batch: &PreparedBatch<'_>,
    ) -> Result<Vec<PreparedCallVerdict>> {
        if batch.calls.len() >= 2 {
            cx.queue_notice(NoticeSource::ParallelEdit, self.note.clone());
        }
        Ok(batch
            .calls
            .iter()
            .map(|_| PreparedCallVerdict::Proceed)
            .collect())
    }
}
