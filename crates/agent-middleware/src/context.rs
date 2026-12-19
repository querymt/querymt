use async_trait::async_trait;
use log::{debug, info, warn};
use querymt_agent_core::model::NoticeSource;
use querymt_agent_kernel::middleware::factory::MiddlewareFactory;
use querymt_agent_kernel::middleware::{
    ContextPolicy, HookCx, Middleware, ModelProfile, Result, StepVerdict, TurnInfo, TurnMiddleware,
};
use querymt_agent_services::model_info::ModelInfoSource;
use serde::Deserialize;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct ContextConfig {
    pub warn_at_percent: u32,
    /// Percentage of the context limit at which AI compaction is triggered preemptively.
    /// Must be greater than `warn_at_percent`. Defaults to 85.
    pub compact_at_percent: u32,
    pub auto_compact: bool,
    /// Source for context limit - default is FromSession (dynamic)
    pub context_source: ModelInfoSource,
    /// Fallback if model info not available
    pub fallback_max_tokens: usize,
}

impl Default for ContextConfig {
    fn default() -> Self {
        Self {
            warn_at_percent: 80,
            compact_at_percent: 85,
            auto_compact: true,
            context_source: ModelInfoSource::FromSession,
            fallback_max_tokens: 32_000,
        }
    }
}

impl ContextConfig {
    /// Use dynamic context limit from model constraints (default)
    pub fn with_dynamic_limits() -> Self {
        Self::default()
    }

    /// Use manual context limit
    pub fn with_manual_limit(max_tokens: usize) -> Self {
        Self {
            context_source: ModelInfoSource::manual().context_limit(max_tokens),
            ..Default::default()
        }
    }

    pub fn warn_at_percent(mut self, percent: u32) -> Self {
        self.warn_at_percent = percent;
        self
    }

    pub fn compact_at_percent(mut self, percent: u32) -> Self {
        assert!(
            self.warn_at_percent < percent,
            "compact_at_percent ({}) must be greater than warn_at_percent ({})",
            percent,
            self.warn_at_percent
        );
        self.compact_at_percent = percent;
        self
    }

    pub fn auto_compact(mut self, enabled: bool) -> Self {
        self.auto_compact = enabled;
        self
    }

    pub fn fallback_max_tokens(mut self, tokens: usize) -> Self {
        self.fallback_max_tokens = tokens;
        self
    }

    pub fn context_source(mut self, source: ModelInfoSource) -> Self {
        self.context_source = source;
        self
    }
}

/// Middleware that warns when the context fills up and sets when it is
/// compacted.
///
/// The warning is queued here, at the start of a step, from the usage the
/// last reply reported. Compaction is decided later, once the request is
/// built, by the loop (`transition_before_llm_call`): it sizes the request
/// that is about to go out, which this hook cannot see. This middleware only
/// supplies the threshold through [`Middleware::context_policy`].
pub struct ContextMiddleware {
    config: ContextConfig,
}

impl ContextMiddleware {
    pub fn new(config: ContextConfig) -> Self {
        info!(
            "Context middleware: warn_at_percent={}, compact_at_percent={}, auto_compact={}, \
             fallback_max_tokens={}, context_source={:?}",
            config.warn_at_percent,
            config.compact_at_percent,
            config.auto_compact,
            config.fallback_max_tokens,
            config.context_source
        );
        Self { config }
    }
}

impl Middleware for ContextMiddleware {
    fn name(&self) -> &'static str {
        "ContextMiddleware"
    }

    fn fallback_context_tokens(&self) -> Option<usize> {
        Some(self.config.fallback_max_tokens)
    }

    fn context_policy(&self) -> Option<ContextPolicy> {
        Some(ContextPolicy {
            compact_at_percent: self
                .config
                .auto_compact
                .then_some(self.config.compact_at_percent),
            fallback_window: self.config.fallback_max_tokens,
            // A manual source without a limit uses the fallback, as the
            // warning does (`ContextTurn::max_tokens`), not the model's window.
            manual_window: match &self.config.context_source {
                ModelInfoSource::Manual { context_limit, .. } => {
                    Some(context_limit.unwrap_or(self.config.fallback_max_tokens))
                }
                ModelInfoSource::FromSession => None,
            },
        })
    }

    fn supports_restricted_turns(&self) -> bool {
        true
    }

    fn begin_turn(&self, _turn: &TurnInfo<'_>) -> Box<dyn TurnMiddleware> {
        Box::new(ContextTurn {
            config: self.config.clone(),
            warned: false,
        })
    }
}

/// The context checks of one run.
struct ContextTurn {
    config: ContextConfig,
    /// The usage warning was stored in this run.
    warned: bool,
}

impl ContextTurn {
    /// Get max tokens for this context: a manual limit, else the model's
    /// effective window (the provider's report, then the catalog), else the
    /// configured fallback.
    fn max_tokens(&self, profile: &ModelProfile, provider: &str, model: &str) -> usize {
        match &self.config.context_source {
            ModelInfoSource::FromSession => profile
                .context_window(provider, model)
                .map(|window| usize::try_from(window.get()).unwrap_or(usize::MAX))
                .unwrap_or_else(|| {
                    warn!(
                        "No context limit found for {}/{}, using fallback: {}",
                        provider, model, self.config.fallback_max_tokens
                    );
                    self.config.fallback_max_tokens
                }),
            ModelInfoSource::Manual { context_limit, .. } => {
                context_limit.unwrap_or(self.config.fallback_max_tokens)
            }
        }
    }

    /// The usage warning, once per run, when usage reaches the threshold.
    fn warning(&mut self, current_tokens: usize, max_tokens: usize) -> Option<String> {
        if max_tokens == 0 || self.config.warn_at_percent == 0 || self.warned {
            return None;
        }

        let threshold =
            (max_tokens as f64 * (self.config.warn_at_percent.min(100) as f64 / 100.0)) as usize;
        if current_tokens < threshold {
            return None;
        }

        self.warned = true;
        let percent = (current_tokens as f64 / max_tokens as f64) * 100.0;
        Some(format!(
            "Warning: context usage is at {:.0}% ({} / {} tokens)",
            percent, current_tokens, max_tokens
        ))
    }
}

#[async_trait]
impl TurnMiddleware for ContextTurn {
    async fn on_step_start(&mut self, cx: &mut HookCx<'_>) -> Result<StepVerdict> {
        let max_tokens = self.max_tokens(cx.profile(), cx.provider(), cx.model());
        if max_tokens == 0 {
            return Ok(StepVerdict::Proceed);
        }

        let current_tokens = cx.stats().context_tokens;

        if let Some(warning) = self.warning(current_tokens, max_tokens) {
            debug!(
                "ContextMiddleware: usage warning queued for session {}",
                cx.session_id()
            );
            cx.queue_notice(NoticeSource::ContextUsage, warning);
        }

        Ok(StepVerdict::Proceed)
    }
}

/// Factory for creating ContextMiddleware from config
pub(crate) struct ContextFactory;

/// Configuration structure for ContextMiddleware
#[derive(Debug, Deserialize)]
#[serde(default)]
struct ContextFactoryConfig {
    enabled: bool,
    warn_at_percent: u32,
    compact_at_percent: u32,
    fallback_max_tokens: usize,
}

impl Default for ContextFactoryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            warn_at_percent: 80,
            compact_at_percent: 85,
            fallback_max_tokens: 32_000,
        }
    }
}

impl MiddlewareFactory for ContextFactory {
    fn type_name(&self) -> &'static str {
        "context"
    }

    fn create(
        &self,
        config: &serde_json::Value,
        cx: &querymt_agent_kernel::middleware::factory::FactoryCx<'_>,
    ) -> anyhow::Result<Option<Arc<dyn Middleware>>> {
        let cfg: ContextFactoryConfig = serde_json::from_value(config.clone())?;

        if !cfg.enabled {
            return Ok(None);
        }

        if cfg.warn_at_percent >= cfg.compact_at_percent {
            return Err(anyhow::anyhow!(
                "context middleware: warn_at_percent ({}) must be less than compact_at_percent ({})",
                cfg.warn_at_percent,
                cfg.compact_at_percent
            ));
        }

        // Read auto_compact from agent config's execution policy
        let auto_compact = cx.execution_policy().compaction.auto;

        let context_config = ContextConfig {
            warn_at_percent: cfg.warn_at_percent,
            compact_at_percent: cfg.compact_at_percent,
            auto_compact,
            context_source: ModelInfoSource::FromSession,
            fallback_max_tokens: cfg.fallback_max_tokens,
        };

        Ok(Some(Arc::new(ContextMiddleware::new(context_config))))
    }
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use querymt_agent_kernel::agent::execution::{Stage, Step};
    use querymt_agent_kernel::middleware::{PendingNotice, TurnStack};
    use querymt_agent_kernel::test_utils::HookRig;

    // ========================================================================
    // Fixtures for ContextMiddleware Tests
    // ========================================================================

    struct ContextMiddlewareFixture {
        middleware: ContextMiddleware,
        config: ContextConfig,
        stack: tokio::sync::Mutex<TurnStack>,
    }

    /// What one step of a run came to: the state the loop moves to and the
    /// notices the middleware queued.
    struct Stepped {
        state: Step,
        queued: Vec<PendingNotice>,
    }

    impl ContextMiddlewareFixture {
        fn from_config(config: ContextConfig) -> Self {
            let middleware = ContextMiddleware::new(config.clone());
            let stack = HookRig::stack_of(ContextMiddleware::new(config.clone()));
            Self {
                middleware,
                config,
                stack: tokio::sync::Mutex::new(stack),
            }
        }

        fn with_defaults() -> Self {
            Self::from_config(ContextConfig::default())
        }

        fn with_warn_percent(warn_at_percent: u32) -> Self {
            Self::from_config(ContextConfig::default().warn_at_percent(warn_at_percent))
        }

        fn with_manual_limit_and_auto_compact(max_tokens: usize, auto_compact: bool) -> Self {
            Self::from_config(
                ContextConfig::with_manual_limit(max_tokens).auto_compact(auto_compact),
            )
        }

        fn with_manual_limit(max_tokens: usize) -> Self {
            Self::from_config(ContextConfig::with_manual_limit(max_tokens))
        }

        fn with_manual_limit_compact_and_warn_percent(
            max_tokens: usize,
            compact_percent: u32,
            warn_percent: u32,
        ) -> Self {
            Self::from_config(
                ContextConfig::with_manual_limit(max_tokens)
                    .compact_at_percent(compact_percent)
                    .warn_at_percent(warn_percent),
            )
        }

        fn with_manual_limit_and_warn_percent(max_tokens: usize, warn_percent: u32) -> Self {
            Self::from_config(
                ContextConfig::with_manual_limit(max_tokens).warn_at_percent(warn_percent),
            )
        }

        /// The state of one run's checks, for the unit tests of its helpers.
        fn turn(&self) -> ContextTurn {
            ContextTurn {
                config: self.config.clone(),
                warned: false,
            }
        }

        /// One step of the fixture's run, with `context_tokens` in use.
        async fn run_step(&self, context_tokens: usize) -> Result<Stepped> {
            self.run_step_on("mock-model", context_tokens).await
        }

        /// One step on a provider that reports `window`.
        async fn run_step_reporting(&self, window: u64, context_tokens: usize) -> Result<Stepped> {
            let mut stack = self.stack.lock().await;
            let mut rig = HookRig::at_step("test-session", 0);
            rig.profile = Arc::new(reporting(window));
            rig.stats.context_tokens = context_tokens;
            let state = rig.step_start(&mut stack).await?;
            Ok(Stepped {
                state,
                queued: rig.pending,
            })
        }

        /// One step of the fixture's run on `model`.
        async fn run_step_on(&self, model: &str, context_tokens: usize) -> Result<Stepped> {
            let mut stack = self.stack.lock().await;
            let mut rig = HookRig::at_step("test-session", 0);
            rig.model = model.to_string();
            rig.stats.context_tokens = context_tokens;
            let state = rig.step_start(&mut stack).await?;
            Ok(Stepped {
                state,
                queued: rig.pending,
            })
        }
    }

    /// A profile of a provider that reports `window`.
    fn reporting(window: u64) -> ModelProfile {
        ModelProfile {
            capabilities: querymt::chat::ChatCapabilities::NONE
                .with_context_window(std::num::NonZeroU64::new(window).unwrap()),
            ..Default::default()
        }
    }

    // ========================================================================
    // ContextConfig Tests
    // ========================================================================

    #[test]
    fn test_context_config_default_values() {
        let config = ContextConfig::default();
        assert_eq!(config.warn_at_percent, 80);
        assert_eq!(config.compact_at_percent, 85);
        assert!(config.auto_compact);
        assert_eq!(config.fallback_max_tokens, 32_000);
        // Verify it's FromSession
        assert!(matches!(
            config.context_source,
            ModelInfoSource::FromSession
        ));
    }

    #[test]
    fn test_context_config_with_dynamic_limits() {
        let config = ContextConfig::with_dynamic_limits();
        matches!(config.context_source, ModelInfoSource::FromSession);
        // Just verify it's FromSession (we can't use assert_eq without PartialEq)
    }

    #[test]
    fn test_context_config_with_manual_limit() {
        let config = ContextConfig::with_manual_limit(50_000);
        if let ModelInfoSource::Manual { context_limit, .. } = config.context_source {
            assert_eq!(context_limit, Some(50_000));
        } else {
            panic!("Expected Manual context source");
        }
    }

    #[test]
    fn test_context_config_builder_warn_at_percent() {
        let config = ContextConfig::default().warn_at_percent(50);
        assert_eq!(config.warn_at_percent, 50);
    }

    #[test]
    fn test_context_config_builder_auto_compact() {
        let config = ContextConfig::default().auto_compact(false);
        assert!(!config.auto_compact);
    }

    #[test]
    fn test_context_config_builder_fallback_max_tokens() {
        let config = ContextConfig::default().fallback_max_tokens(100_000);
        assert_eq!(config.fallback_max_tokens, 100_000);
    }

    #[test]
    fn test_context_config_builder_chaining() {
        let config = ContextConfig::default()
            .warn_at_percent(60)
            .compact_at_percent(90)
            .auto_compact(false)
            .fallback_max_tokens(64_000);

        assert_eq!(config.warn_at_percent, 60);
        assert_eq!(config.compact_at_percent, 90);
        assert!(!config.auto_compact);
        assert_eq!(config.fallback_max_tokens, 64_000);
    }

    // ========================================================================
    // ContextMiddleware Tests
    // ========================================================================

    #[test]
    fn test_should_warn_below_threshold() {
        let fixture = ContextMiddlewareFixture::with_warn_percent(80);
        let mut turn = fixture.turn();

        // 50% usage, threshold is 80% -> should not warn
        let result = turn.warning(5000, 10000);
        assert!(result.is_none(), "Should not warn below threshold");
    }

    #[test]
    fn test_should_warn_at_threshold() {
        let fixture = ContextMiddlewareFixture::with_warn_percent(80);
        let mut turn = fixture.turn();

        // 80% usage -> should warn
        let result = turn.warning(8000, 10000);
        assert!(result.is_some(), "Should warn at or above threshold");
        assert!(result.unwrap().contains("80"));
    }

    #[test]
    fn test_should_warn_only_once_per_session() {
        let fixture = ContextMiddlewareFixture::with_warn_percent(80);
        let mut turn = fixture.turn();

        // First call at 80% -> should warn
        let first_warning = turn.warning(8000, 10000);
        assert!(first_warning.is_some());

        // Second call at 90% -> should NOT warn again (already warned for session)
        let second_warning = turn.warning(9000, 10000);
        assert!(
            second_warning.is_none(),
            "Should only warn once per session"
        );
    }

    #[test]
    fn test_should_warn_zero_max_tokens_skips() {
        let fixture = ContextMiddlewareFixture::with_defaults();
        let mut turn = fixture.turn();

        let result = turn.warning(5000, 0);
        assert!(result.is_none(), "Should skip warning if max_tokens is 0");
    }

    #[test]
    fn test_should_warn_zero_percent_skips() {
        let fixture = ContextMiddlewareFixture::with_warn_percent(0);
        let mut turn = fixture.turn();

        let result = turn.warning(5000, 10000);
        assert!(
            result.is_none(),
            "Should skip warning if warn_at_percent is 0"
        );
    }

    #[tokio::test]
    async fn test_on_step_start_below_threshold_passes_through() {
        let fixture = ContextMiddlewareFixture::with_manual_limit(10000);

        // 5000 tokens: below the 80% threshold.
        let result = fixture.run_step(5000).await.unwrap();
        assert!(matches!(result.state, Step::Continue(Stage::BeforeRequest)));
    }

    /// Compaction is decided by the loop once the request is built, against
    /// the size of that request. The step-start hook only warns: it sees the
    /// previous reply's usage, which misses everything appended since.
    #[tokio::test]
    async fn test_on_step_start_never_stops_for_compaction() {
        // compact_at_percent=85, limit=10000 -> 8500 is the threshold.
        let fixture =
            ContextMiddlewareFixture::with_manual_limit_compact_and_warn_percent(10000, 85, 70);

        for tokens in [8499, 8500, 10_000, 20_000] {
            let result = fixture.run_step(tokens).await.unwrap();
            assert!(
                matches!(result.state, Step::Continue(Stage::BeforeRequest)),
                "{tokens} tokens must not stop the step"
            );
        }
    }

    #[test]
    fn context_policy_carries_the_compaction_threshold() {
        let fixture = ContextMiddlewareFixture::from_config(
            ContextConfig::default()
                .warn_at_percent(70)
                .compact_at_percent(80)
                .fallback_max_tokens(262_144),
        );

        assert_eq!(
            fixture.middleware.context_policy(),
            Some(ContextPolicy {
                compact_at_percent: Some(80),
                fallback_window: 262_144,
                manual_window: None,
            })
        );
    }

    #[test]
    fn context_policy_uses_the_fallback_for_a_manual_source_without_a_limit() {
        let mut source = ModelInfoSource::manual();
        if let ModelInfoSource::Manual {
            ref mut context_limit,
            ..
        } = source
        {
            *context_limit = None;
        }
        let fixture = ContextMiddlewareFixture::from_config(
            ContextConfig::default()
                .fallback_max_tokens(32_000)
                .context_source(source),
        );

        assert_eq!(
            fixture
                .middleware
                .context_policy()
                .and_then(|policy| policy.manual_window),
            Some(32_000)
        );
    }

    #[test]
    fn context_policy_has_no_threshold_when_auto_compaction_is_off() {
        let fixture =
            ContextMiddlewareFixture::from_config(ContextConfig::default().auto_compact(false));

        assert_eq!(
            fixture
                .middleware
                .context_policy()
                .and_then(|policy| policy.compact_at_percent),
            None
        );
    }

    #[tokio::test]
    async fn test_on_step_start_warn_fires_before_compact() {
        // warn=70%, compact=85%, limit=10000
        // At 75% (7500 tokens): warn fires, compact does not
        let fixture =
            ContextMiddlewareFixture::with_manual_limit_compact_and_warn_percent(10000, 85, 70);

        let result = fixture.run_step(7500).await.unwrap();

        // Should queue a warning, not stop for compaction
        assert!(
            matches!(result.state, Step::Continue(Stage::BeforeRequest)),
            "Should not compact below compact_at_percent threshold"
        );
        assert_eq!(
            result.queued.len(),
            1,
            "Should queue warning notice before compact threshold"
        );
    }

    #[tokio::test]
    async fn test_on_step_start_at_threshold_without_auto_compact() {
        // Use manual limit for predictable threshold, but auto_compact=false
        let fixture = ContextMiddlewareFixture::with_manual_limit_and_auto_compact(10000, false);

        // 9000 tokens (90% of 10000) -> triggers warning at 80% threshold
        let result = fixture.run_step(9000).await.unwrap();

        // Should not stop, but should queue a warning instead
        assert!(
            matches!(result.state, Step::Continue(Stage::BeforeRequest)),
            "Should not stop when auto_compact=false"
        );
        assert_eq!(result.queued.len(), 1, "Should queue warning notice");
    }

    #[tokio::test]
    async fn test_on_step_start_injects_warning_message() {
        // Use manual limit with 50% warning threshold
        let fixture = ContextMiddlewareFixture::with_manual_limit_and_warn_percent(10000, 50);

        // 60% of 10000, exceeds the 50% threshold
        let result = fixture.run_step(6000).await.unwrap();

        assert!(matches!(result.state, Step::Continue(Stage::BeforeRequest)));
        // The warning is queued as a `context_usage` notice.
        assert_eq!(result.queued.len(), 1);
        assert_eq!(
            result.queued[0].source,
            querymt_agent_core::model::NoticeSource::ContextUsage
        );
    }

    #[test]
    fn test_middleware_name() {
        let fixture = ContextMiddlewareFixture::with_defaults();
        assert_eq!(fixture.middleware.name(), "ContextMiddleware");
    }

    #[test]
    #[should_panic(expected = "compact_at_percent")]
    fn test_compact_at_percent_equal_to_warn_panics() {
        // warn=80, compact=80 -> must panic
        ContextConfig::default()
            .warn_at_percent(80)
            .compact_at_percent(80);
    }

    #[test]
    #[should_panic(expected = "compact_at_percent")]
    fn test_compact_at_percent_less_than_warn_panics() {
        // warn=80, compact=70 -> must panic
        ContextConfig::default()
            .warn_at_percent(80)
            .compact_at_percent(70);
    }

    #[test]
    fn test_compact_at_percent_greater_than_warn_ok() {
        // warn=80, compact=85 -> valid
        let config = ContextConfig::default()
            .warn_at_percent(80)
            .compact_at_percent(85);
        assert_eq!(config.warn_at_percent, 80);
        assert_eq!(config.compact_at_percent, 85);
    }

    #[test]
    fn test_get_max_tokens_with_manual_source() {
        let fixture = ContextMiddlewareFixture::with_manual_limit(50_000);

        let max_tokens = fixture
            .turn()
            .max_tokens(&ModelProfile::default(), "mock", "mock-model");
        assert_eq!(max_tokens, 50_000);
    }

    #[tokio::test]
    async fn context_warning_uses_the_provider_reported_window() {
        // warn at 80% of 16,384 = 13,107; compaction starts at 85% = 13,926.
        let fixture = ContextMiddlewareFixture::with_defaults();

        let result = fixture.run_step_reporting(16_384, 13_500).await.unwrap();

        assert!(matches!(result.state, Step::Continue(Stage::BeforeRequest)));
        assert_eq!(result.queued.len(), 1);
        assert_eq!(
            result.queued[0].source,
            querymt_agent_core::model::NoticeSource::ContextUsage
        );
        assert!(
            result.queued[0].content.contains("/ 16384 tokens"),
            "{}",
            result.queued[0].content
        );
    }

    #[test]
    fn manual_limit_is_kept() {
        let fixture = ContextMiddlewareFixture::with_manual_limit(8_000);

        let max_tokens = fixture
            .turn()
            .max_tokens(&reporting(16_384), "mock", "mock-model");

        assert_eq!(max_tokens, 8_000);
    }

    #[test]
    fn unknown_window_keeps_the_middleware_fallback() {
        let fixture = ContextMiddlewareFixture::from_config(
            ContextConfig::default().fallback_max_tokens(32_000),
        );

        let max_tokens = fixture
            .turn()
            .max_tokens(&ModelProfile::default(), "mock", "mock-model");

        assert_eq!(max_tokens, 32_000);
    }

    #[test]
    fn test_get_max_tokens_uses_fallback_when_model_info_missing() {
        let fixture = ContextMiddlewareFixture::with_defaults();

        let max_tokens = fixture
            .turn()
            .max_tokens(&ModelProfile::default(), "mock", "mock-model");
        // Should use fallback since we don't have real model info
        assert_eq!(max_tokens, ContextConfig::default().fallback_max_tokens);
    }

    #[tokio::test]
    async fn a_new_run_warns_again() {
        let fixture = ContextMiddlewareFixture::with_manual_limit(10_000);

        let first_run = fixture.run_step(8_200).await.unwrap();
        let same_run = fixture.run_step(8_200).await.unwrap();
        let next_run = ContextMiddlewareFixture::with_manual_limit(10_000)
            .run_step(8_200)
            .await
            .unwrap();

        assert_eq!(
            (
                first_run.queued.len(),
                same_run.queued.len(),
                next_run.queued.len()
            ),
            (1, 0, 1)
        );
    }

    #[tokio::test]
    async fn model_change_within_a_run_does_not_warn_again() {
        let fixture = ContextMiddlewareFixture::with_manual_limit(10_000);

        let first = fixture.run_step_on("model-1", 8_200).await.unwrap();
        let second = fixture.run_step_on("model-2", 8_200).await.unwrap();

        assert_eq!(first.queued.len(), 1);
        assert_eq!(second.queued.len(), 0, "one warning per run");
    }
}
