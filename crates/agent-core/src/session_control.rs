//! Transport-neutral, persisted control state for a single session.

use std::collections::HashMap;

use querymt::chat::ReasoningEffort;
use serde::{Deserialize, Serialize};

use super::agent_mode::AgentMode;

/// Model and provider route selected for one session mode.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionModelBinding {
    pub model_id: String,
    pub provider: String,
    pub model: String,
    pub llm_config_id: i64,
    pub provider_node_id: Option<String>,
}

impl SessionModelBinding {
    pub fn mode_key(mode: AgentMode) -> String {
        mode.as_str().to_string()
    }
}

/// Authoritative control state owned by a session actor.
///
/// Serialized with reasoning effort `none` as a separate `reasoning_effort_none`
/// flag and no `reasoning_effort`, so a peer built before the level existed
/// still decodes the state (it reads no effort set); see
/// [`ReasoningEffort::split_legacy`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "SessionControlStateRepr", into = "SessionControlStateRepr")]
pub struct SessionControlState {
    pub revision: u64,
    pub active_mode: AgentMode,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub effective_model: SessionModelBinding,
    pub mode_models: HashMap<String, SessionModelBinding>,
}

/// The serialized form of [`SessionControlState`].
#[derive(Serialize, Deserialize)]
struct SessionControlStateRepr {
    revision: u64,
    active_mode: AgentMode,
    reasoning_effort: Option<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    reasoning_effort_none: bool,
    effective_model: SessionModelBinding,
    mode_models: HashMap<String, SessionModelBinding>,
}

impl From<SessionControlState> for SessionControlStateRepr {
    fn from(state: SessionControlState) -> Self {
        let (reasoning_effort, reasoning_effort_none) =
            ReasoningEffort::split_legacy(state.reasoning_effort);
        Self {
            revision: state.revision,
            active_mode: state.active_mode,
            reasoning_effort,
            reasoning_effort_none,
            effective_model: state.effective_model,
            mode_models: state.mode_models,
        }
    }
}

impl From<SessionControlStateRepr> for SessionControlState {
    fn from(repr: SessionControlStateRepr) -> Self {
        Self {
            revision: repr.revision,
            active_mode: repr.active_mode,
            reasoning_effort: ReasoningEffort::join_legacy(
                repr.reasoning_effort,
                repr.reasoning_effort_none,
            ),
            effective_model: repr.effective_model,
            mode_models: repr.mode_models,
        }
    }
}

impl SessionControlState {
    pub fn binding_for(&self, mode: AgentMode) -> Option<&SessionModelBinding> {
        self.mode_models.get(mode.as_str())
    }

    pub fn set_binding(&mut self, mode: AgentMode, binding: SessionModelBinding) {
        self.mode_models.insert(mode.as_str().to_string(), binding);
    }

    /// The `session_config_changed` event of this state, with the effort
    /// `levels` its model reported (`None`: every level).
    #[must_use]
    pub fn config_changed(
        &self,
        levels: Option<querymt::chat::ReasoningEffortLevels>,
    ) -> crate::events::AgentEventKind {
        crate::events::AgentEventKind::SessionConfigChanged {
            mode: self.active_mode,
            reasoning_effort: self.reasoning_effort.map(|effort| effort.to_string()),
            reasoning_effort_levels: levels,
        }
    }
}

/// Rust-native model selection used by ACP, dashboard, and direct callers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionModelSelection {
    pub model_id: String,
    pub provider_node_id: Option<String>,
}

/// The reasoning-effort levels each session's provider last reported, kept
/// with the id of the LLM config it was built for. In memory only: a restarted
/// node offers every level until the session's next run reports them again.
#[derive(Debug, Default)]
pub struct ReportedReasoningLevels(
    std::sync::Mutex<HashMap<String, (i64, querymt::chat::ReasoningEffortLevels)>>,
);

impl ReportedReasoningLevels {
    /// The process's record (session ids are unique across its agents).
    #[must_use]
    pub fn global() -> &'static Self {
        static REPORTED: std::sync::LazyLock<ReportedReasoningLevels> =
            std::sync::LazyLock::new(ReportedReasoningLevels::default);
        &REPORTED
    }

    /// The levels reported for `session_id` while `config_id` is its model.
    #[must_use]
    pub fn get(
        &self,
        session_id: &str,
        config_id: i64,
    ) -> Option<querymt::chat::ReasoningEffortLevels> {
        let reported = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reported
            .get(session_id)
            .filter(|(id, _)| *id == config_id)
            .map(|(_, levels)| *levels)
    }

    /// Records `levels` for `session_id`'s model `config_id`; `true` when they
    /// differ from its last report.
    pub fn report(
        &self,
        session_id: &str,
        config_id: i64,
        levels: querymt::chat::ReasoningEffortLevels,
    ) -> bool {
        let mut reported = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reported.insert(session_id.to_string(), (config_id, levels)) != Some((config_id, levels))
    }
}

/// The session's reasoning-effort option (the picker). With the `levels` the
/// session's model reports (`ChatCapabilities::reasoning_effort_levels`), it
/// offers `auto`, those levels and the current value; without them, every level.
pub fn reasoning_effort_config_option(
    effort: Option<ReasoningEffort>,
    levels: Option<querymt::chat::ReasoningEffortLevels>,
) -> crate::protocol::SessionConfigOption {
    use crate::protocol::{
        SessionConfigOption, SessionConfigOptionCategory, SessionConfigSelectOption,
    };
    let choice = |value: &'static str, name: &'static str, description: &'static str| {
        SessionConfigSelectOption::new(value, name).description(description)
    };
    let mut choices = vec![choice("auto", "Auto", "Use model-specific defaults")];
    for level in ReasoningEffort::ALL {
        if levels.is_some_and(|levels| !levels.contains(level)) && effort != Some(level) {
            continue;
        }
        choices.push(match level {
            ReasoningEffort::None => choice(
                "none",
                "None",
                "No thinking, where the model can turn it off",
            ),
            ReasoningEffort::Low => choice("low", "Low", "Minimal thinking, fastest responses"),
            ReasoningEffort::Medium => choice("medium", "Medium", "Balanced thinking"),
            ReasoningEffort::High => choice("high", "High", "Thorough thinking"),
            ReasoningEffort::Max => choice("max", "Max", "Deepest thinking, highest budget"),
        });
    }
    let current = effort.map_or("auto", ReasoningEffort::as_str);
    SessionConfigOption::select("reasoning_effort", "Reasoning Effort", current, choices)
        .description("Controls reasoning depth for this session")
        .category(SessionConfigOptionCategory::ThoughtLevel)
}

/// Replaces the reasoning-effort option of `options` with one that offers
/// only `levels` (see [`reasoning_effort_config_option`]); no-op without levels.
pub fn narrow_reasoning_effort_option(
    options: &mut [crate::protocol::SessionConfigOption],
    effort: Option<ReasoningEffort>,
    levels: Option<querymt::chat::ReasoningEffortLevels>,
) {
    if levels.is_none() {
        return;
    }
    for option in options {
        if option.id.0.as_ref() == "reasoning_effort" {
            *option = reasoning_effort_config_option(effort, levels);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choices(option: &crate::protocol::SessionConfigOption) -> Vec<String> {
        serde_json::to_value(option).unwrap()["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|choice| choice["value"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn effort_picker_offers_none_and_hides_unreported_levels() {
        let all = reasoning_effort_config_option(None, None);
        assert_eq!(
            choices(&all),
            ["auto", "none", "low", "medium", "high", "max"]
        );
        let gemma: querymt::chat::ReasoningEffortLevels =
            [ReasoningEffort::None].into_iter().collect();
        let narrowed = reasoning_effort_config_option(Some(ReasoningEffort::Max), Some(gemma));
        // The current value stays selectable.
        assert_eq!(choices(&narrowed), ["auto", "none", "max"]);
        let mut options = vec![all];
        narrow_reasoning_effort_option(&mut options, None, Some(gemma));
        assert_eq!(choices(&options[0]), ["auto", "none"]);
    }

    fn state(effort: Option<ReasoningEffort>) -> SessionControlState {
        let binding = SessionModelBinding {
            model_id: "p/m".into(),
            provider: "p".into(),
            model: "m".into(),
            llm_config_id: 1,
            provider_node_id: None,
        };
        SessionControlState {
            revision: 3,
            active_mode: AgentMode::Build,
            reasoning_effort: effort,
            effective_model: binding.clone(),
            mode_models: HashMap::from([("build".to_string(), binding)]),
        }
    }

    /// The state as a peer built before reasoning effort `none` decodes it.
    #[derive(Deserialize)]
    #[allow(dead_code)]
    struct OldState {
        revision: u64,
        reasoning_effort: Option<OldEffort>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "snake_case")]
    #[allow(dead_code)]
    enum OldEffort {
        Low,
        Medium,
        High,
        Max,
    }

    #[test]
    fn effort_none_round_trips_and_an_old_peer_reads_no_effort() {
        let none = state(Some(ReasoningEffort::None));
        // The mesh wire (named MessagePack) and JSON.
        let old: OldState = rmp_serde::from_slice(&rmp_serde::to_vec_named(&none).unwrap())
            .expect("old peer decodes the state");
        assert_eq!(old.revision, 3);
        assert!(old.reasoning_effort.is_none());
        let old: OldState = serde_json::from_value(serde_json::to_value(&none).unwrap())
            .expect("old peer decodes the state");
        assert!(old.reasoning_effort.is_none());
        let decoded: SessionControlState =
            rmp_serde::from_slice(&rmp_serde::to_vec_named(&none).unwrap()).unwrap();
        assert_eq!(decoded, none);
    }

    #[test]
    fn other_efforts_serialize_as_before() {
        let high = state(Some(ReasoningEffort::High));
        let json = serde_json::to_value(&high).unwrap();
        assert_eq!(json["reasoning_effort"], "high");
        assert!(json.get("reasoning_effort_none").is_none());
        // A state written before the level existed still loads.
        let decoded: SessionControlState = serde_json::from_value(json).unwrap();
        assert_eq!(decoded, high);
    }
}

/// Result returned by every typed session-control operation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionControlTransition {
    pub previous: SessionControlState,
    pub current: SessionControlState,
}
