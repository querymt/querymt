//! The `with_*` helpers of the built-in middleware on `AgentConfigBuilder`
//! (deviations.md DEV-128: they left the kernel builder with the package's
//! types). They only push a driver through the builder's public
//! `push_middleware`.

use std::sync::Arc;

use querymt_agent_runtime::agent::agent_config_builder::AgentConfigBuilder;

use crate::{
    AgentModeMiddleware, ContextConfig, ContextMiddleware, LimitsConfig, LimitsMiddleware,
};

/// Adds the built-in middleware to an [`AgentConfigBuilder`].
pub trait MiddlewareBuilderExt: Sized {
    /// Adds limits middleware.
    #[must_use]
    fn with_limits(self, config: LimitsConfig) -> Self;

    /// Adds context management middleware.
    #[must_use]
    fn with_context_management(self, config: ContextConfig) -> Self;

    /// Adds agent mode middleware with a custom plan-mode reminder.
    #[must_use]
    fn with_agent_mode_middleware<T: Into<String>>(self, reminder: T) -> Self;
}

impl MiddlewareBuilderExt for AgentConfigBuilder {
    fn with_limits(mut self, config: LimitsConfig) -> Self {
        self.push_middleware(Arc::new(LimitsMiddleware::new(config)));
        self
    }

    fn with_context_management(mut self, config: ContextConfig) -> Self {
        self.push_middleware(Arc::new(ContextMiddleware::new(config)));
        self
    }

    fn with_agent_mode_middleware<T: Into<String>>(mut self, reminder: T) -> Self {
        self.push_middleware(Arc::new(AgentModeMiddleware::new(reminder.into())));
        self
    }
}
