//! Session configuration options folded from durable session events.
//!
//! One projection serves the live ACP translation and the last-known options
//! of a remote session that is served from its local copy.

use crate::acp::protocol::SessionConfigOption;
use crate::agent::session_registry::{
    config_options as session_config_options, model_config_option,
};
use querymt_agent_core::events::AgentEventKind;

/// The mode, reasoning-effort and model options a session's events last set.
#[derive(Default)]
pub struct SessionConfigProjection {
    /// The options as last set (the ACP translator seeds them).
    pub options: Vec<SessionConfigOption>,
}

impl SessionConfigProjection {
    fn merge(&mut self, options: impl IntoIterator<Item = SessionConfigOption>) {
        for option in options {
            if let Some(current) = self
                .options
                .iter_mut()
                .find(|current| current.id == option.id)
            {
                *current = option;
            } else {
                self.options.push(option);
            }
        }
    }

    pub fn observe(&mut self, kind: &AgentEventKind) {
        match kind {
            AgentEventKind::SessionConfigChanged {
                mode,
                reasoning_effort,
            } => {
                self.merge(session_config_options(
                    *mode,
                    reasoning_effort.as_deref().and_then(parse_reasoning_effort),
                ));
            }
            AgentEventKind::SessionModeChanged { mode } => {
                self.merge(session_config_options(*mode, None).into_iter().take(1));
            }
            AgentEventKind::ProviderChanged {
                provider,
                model,
                provider_node_id,
                model_id,
                ..
            } => {
                self.merge([model_config_option(
                    provider,
                    model,
                    provider_node_id.as_deref(),
                    model_id.as_deref(),
                )]);
            }
            _ => {}
        }
    }

    pub fn snapshot(&self) -> Option<Vec<SessionConfigOption>> {
        // Do not replace client state with a partial snapshot or guessed defaults.
        ["mode", "reasoning_effort", "model"]
            .iter()
            .all(|id| {
                self.options
                    .iter()
                    .any(|option| option.id.0.as_ref() == *id)
            })
            .then(|| self.options.clone())
    }
}

/// Parses a reasoning-effort wire string (`"auto"` maps to no override).
fn parse_reasoning_effort(value: &str) -> Option<querymt::chat::ReasoningEffort> {
    if value == "auto" {
        return None;
    }
    serde_json::from_value(serde_json::json!(value)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::core::AgentMode;

    fn provider_changed(model: &str) -> AgentEventKind {
        AgentEventKind::ProviderChanged {
            provider: "anthropic".into(),
            model: model.into(),
            config_id: 1,
            context_limit: None,
            provider_node_id: Some("nas".into()),
            model_id: None,
            compact_at: None,
        }
    }

    #[test]
    fn partial_projection_has_no_snapshot() {
        let mut projection = SessionConfigProjection::default();
        projection.observe(&AgentEventKind::SessionModeChanged {
            mode: AgentMode::Plan,
        });
        assert!(projection.snapshot().is_none());
    }

    #[test]
    fn complete_projection_holds_the_last_values() {
        let mut projection = SessionConfigProjection::default();
        projection.observe(&AgentEventKind::SessionConfigChanged {
            mode: AgentMode::Build,
            reasoning_effort: Some("high".into()),
        });
        projection.observe(&provider_changed("claude-sonnet-4"));
        projection.observe(&AgentEventKind::SessionModeChanged {
            mode: AgentMode::Plan,
        });
        let options = projection.snapshot().expect("all three options recorded");
        let ids: Vec<_> = options.iter().map(|option| option.id.0.as_ref()).collect();
        assert!(
            ids.contains(&"mode") && ids.contains(&"reasoning_effort") && ids.contains(&"model")
        );
    }
}

/// Test-support accessor (`pub` under `test-support` only), kept for the tests
/// that read the options through it; the field is `pub` since task 9.3.
#[cfg(any(test, feature = "test-support"))]
mod test_access {
    use super::*;

    #[expect(
        clippy::multiple_inherent_impl,
        reason = "baseline debt; split, do not copy"
    )]
    impl SessionConfigProjection {
        /// The options as last set.
        #[must_use]
        pub fn options(&self) -> &[SessionConfigOption] {
            &self.options
        }
    }
}
