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
                reasoning_effort_levels: levels,
            } => {
                let effort = reasoning_effort.as_deref().and_then(parse_reasoning_effort);
                let mut options = session_config_options(*mode, effort);
                querymt_agent_core::session_control::narrow_reasoning_effort_option(
                    &mut options,
                    effort,
                    *levels,
                );
                self.merge(options);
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
            reasoning_effort_levels: None,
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

    fn effort_choices(projection: &SessionConfigProjection) -> Vec<String> {
        let option = projection
            .options
            .iter()
            .find(|option| option.id.0.as_ref() == "reasoning_effort")
            .expect("effort option");
        let value = serde_json::to_value(option).unwrap();
        value["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|choice| choice["value"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn reported_levels_narrow_the_effort_choices() {
        let mut projection = SessionConfigProjection::default();
        let changed = |effort: Option<&str>, levels: Option<&[&str]>| {
            serde_json::from_value::<AgentEventKind>(serde_json::json!({
                "type": "session_config_changed",
                "data": {"mode": "build", "reasoning_effort": effort,
                         "reasoning_effort_levels": levels}
            }))
            .unwrap()
        };
        projection.observe(&changed(None, None));
        assert_eq!(
            effort_choices(&projection),
            ["auto", "none", "low", "medium", "high", "max"]
        );
        // Gemma 4 reads no effort: only `none` changes it. A name this build does not
        // know is skipped; the current value stays selectable.
        projection.observe(&changed(Some("high"), Some(&["none", "unknown-level"])));
        assert_eq!(effort_choices(&projection), ["auto", "none", "high"]);
        projection.observe(&changed(Some("none"), Some(&["none"])));
        assert_eq!(effort_choices(&projection), ["auto", "none"]);
        // Without levels (another model, or one that reports none) every level is offered.
        projection.observe(&changed(Some("none"), None));
        assert_eq!(
            effort_choices(&projection),
            ["auto", "none", "low", "medium", "high", "max"]
        );
    }

    /// An event written before the field existed decodes with no levels.
    #[test]
    fn config_event_without_levels_decodes() {
        let kind: AgentEventKind = serde_json::from_value(serde_json::json!({
            "type": "session_config_changed",
            "data": {"mode": "build", "reasoning_effort": "high"}
        }))
        .unwrap();
        let AgentEventKind::SessionConfigChanged {
            reasoning_effort_levels,
            ..
        } = kind
        else {
            panic!("session_config_changed");
        };
        assert_eq!(reasoning_effort_levels, None);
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
