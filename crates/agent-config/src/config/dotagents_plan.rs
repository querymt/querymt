//! The plain data of protocol sub-agent plans: what delegation reads from a
//! plan, in the configuration package below the delegation and dotagents
//! extensions (design D1, task 8.3). Building plans from a manifest is in
//! `dotagents::subagent` (`plans_from_manifest`).

use querymt_agent_core::config::mcp::McpServerConfig;
use querymt_agent_core::delegation::roster::AgentInfo;
use querymt_agent_core::dotagents::diagnostics::{DotagentsDiagnostic, DotagentsDiagnosticCode};
use querymt_agent_core::dotagents::layer::DotagentsSource;
use std::collections::{BTreeMap, HashMap};

/// Neutral LLM overlay produced from a selected protocol model preset.
///
/// The overlay records only what the preset represents. Applying it onto
/// existing [`querymt::LLMParams`] never drops unrelated base settings, and
/// `models.json` never installs providers: provider availability is validated
/// separately against the plugin registry.
#[derive(Debug, Clone, PartialEq)]
pub struct DotagentsLlmOverlay {
    pub provider: String,
    pub model: String,
    /// Credential with `${VAR}` references resolved at selection time.
    pub api_key: Option<String>,
    /// Provider parameters from the preset. Recognized keys are applied to
    /// typed LLM fields by [`DotagentsLlmOverlay::apply_to`]; everything else
    /// is added to `LLMParams::custom` without removing existing entries.
    pub parameters: BTreeMap<String, serde_json::Value>,
    /// Provenance of the selected preset.
    pub source: DotagentsSource,
}

impl DotagentsLlmOverlay {
    /// Overlay the preset onto existing LLM params.
    ///
    /// Only fields the preset represents are replaced; unrelated base
    /// settings (name, system parts, existing custom parameters, ...) are
    /// preserved. Recognized provider parameters map onto typed LLM fields;
    /// invalid values fail with a `ParseError` naming the parameter.
    ///
    /// The overlay is transactional: every parameter is validated before any
    /// field is written, so a rejected preset never leaves a partial overlay
    /// behind.
    pub fn apply_to(&self, params: &mut querymt::LLMParams) -> Result<(), DotagentsDiagnostic> {
        let invalid = |key: &str, value: &serde_json::Value, expected: &str| {
            DotagentsDiagnostic::error(
                DotagentsDiagnosticCode::ParseError,
                format!("model preset parameter `{key}` must be {expected}, found {value}"),
            )
            .with_source(self.source.clone())
        };

        // Phase 1: resolve every parameter into a typed value before touching
        // `params`. A failure anywhere leaves the caller's explicit base
        // configuration completely unchanged (no partial overlays).
        let mut temperature = None;
        let mut top_p = None;
        let mut top_k = None;
        let mut max_tokens = None;
        let mut timeout_seconds = None;
        let mut base_url = None;
        let mut custom: Vec<(String, serde_json::Value)> = Vec::new();

        for (key, value) in &self.parameters {
            match key.as_str() {
                "temperature" => {
                    temperature = Some(
                        value
                            .as_f64()
                            .map(|v| v as f32)
                            .ok_or_else(|| invalid(key, value, "a number"))?,
                    )
                }
                "top_p" => {
                    top_p = Some(
                        value
                            .as_f64()
                            .map(|v| v as f32)
                            .ok_or_else(|| invalid(key, value, "a number"))?,
                    )
                }
                "top_k" => {
                    top_k = Some(
                        value
                            .as_u64()
                            .and_then(|v| u32::try_from(v).ok())
                            .ok_or_else(|| invalid(key, value, "a non-negative integer"))?,
                    )
                }
                "max_tokens" => {
                    max_tokens = Some(
                        value
                            .as_u64()
                            .and_then(|v| u32::try_from(v).ok())
                            .ok_or_else(|| invalid(key, value, "a non-negative integer"))?,
                    )
                }
                "timeout_seconds" => {
                    timeout_seconds = Some(
                        value
                            .as_u64()
                            .ok_or_else(|| invalid(key, value, "a non-negative integer"))?,
                    )
                }
                "base_url" => {
                    let Some(text) = value.as_str() else {
                        return Err(invalid(key, value, "a string"));
                    };
                    base_url = Some(text.to_string());
                }
                _ => custom.push((key.clone(), value.clone())),
            }
        }

        // Phase 2: all parameters are valid, so commit the overlay.
        params.provider = Some(self.provider.clone());
        params.model = Some(self.model.clone());
        if let Some(api_key) = &self.api_key {
            params.api_key = Some(api_key.clone());
        }
        if let Some(value) = temperature {
            params.temperature = Some(value);
        }
        if let Some(value) = top_p {
            params.top_p = Some(value);
        }
        if let Some(value) = top_k {
            params.top_k = Some(value);
        }
        if let Some(value) = max_tokens {
            params.max_tokens = Some(value);
        }
        if let Some(value) = timeout_seconds {
            params.timeout_seconds = Some(value);
        }
        if let Some(value) = base_url {
            params.base_url = Some(value);
        }
        if !custom.is_empty() {
            let target = params.custom.get_or_insert_with(HashMap::new);
            for (key, value) in custom {
                target.insert(key, value);
            }
        }

        Ok(())
    }
}

/// A neutral, side-effect-free plan for one protocol sub-agent.
///
/// Constructing a plan never starts a runtime. Callers that decide to
/// materialize the target use the plan's fields to build an agent handle
/// through the normal QueryMT builders.
#[derive(Debug, Clone)]
pub struct DotagentsSubAgentPlan {
    /// Stable normalized target ID used for registry registration and
    /// collision resolution.
    pub id: String,
    /// Metadata advertised to delegation consumers.
    pub info: AgentInfo,
    /// The profile body, used as this target's agent-specific system prompt.
    /// Frontmatter is already stripped by the parser.
    pub system_prompt: String,
    /// Selected model overlay, when `config.json` names a resolvable preset.
    pub model: Option<DotagentsLlmOverlay>,
    /// Requested tool names, when the profile restricts tools.
    pub tools: Option<Vec<String>>,
    /// MCP server configurations this target may attach, ordered by name.
    ///
    /// Only entries referenced by `config.json` (or all enabled manifest
    /// servers when the profile does not restrict them) are included.
    pub mcp_servers: Vec<McpServerConfig>,
    /// Provenance of the profile that produced this plan.
    pub source: DotagentsSource,
    /// Diagnostics gathered while converting the profile.
    pub diagnostics: Vec<DotagentsDiagnostic>,
}

/// The outcome of converting every protocol agent profile in a manifest.
#[derive(Debug, Default, Clone)]
pub struct DotagentsSubAgentPlans {
    /// Plans keyed by normalized target ID, ordered by ID.
    pub plans: BTreeMap<String, DotagentsSubAgentPlan>,
    /// Diagnostics not attributable to a single skipped profile.
    pub diagnostics: Vec<DotagentsDiagnostic>,
}

impl DotagentsSubAgentPlans {
    /// Whether any plan was produced.
    pub fn is_empty(&self) -> bool {
        self.plans.is_empty()
    }

    /// Look up a plan by normalized ID.
    pub fn get(&self, id: &str) -> Option<&DotagentsSubAgentPlan> {
        self.plans.get(id)
    }
}
