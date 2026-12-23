//! The description of a member of a runtime: plain data built from
//! configuration (design D3). `delegation` builds members from it with
//! `derive_member`; the installers of the extensions read it.

use super::ToolPolicy;
use super::{
    DelegateConfig, ExecutionPolicy, HooksConfig, McpServerConfig, MiddlewareEntry, Permissions,
    RepositoryKnowledgeDeliveryOverride, SkillsConfig, ToolSpec,
};
use crate::template::TemplateVars;
use querymt::LLMParams;
use querymt_agent_core::agent_mode::AgentMode;
use querymt_agent_core::delegation::roster::{AgentId, AgentInfo};
use querymt_agent_services::tools::CapabilityRequirement;
use querymt_agent_services::tools::builtins::base_builtin_tools;
use querymt_agent_services::worktree::DelegationIsolation;
use std::collections::HashSet;

/// Builtin tool names that require filesystem access, computed from the
/// builtin tool definitions so it stays in sync with them.
static FILESYSTEM_TOOLS: std::sync::LazyLock<HashSet<String>> = std::sync::LazyLock::new(|| {
    // `delegate` is not in `base_builtin_tools()` (it needs a roster), and it
    // needs no filesystem capability, so this list is complete.
    base_builtin_tools()
        .into_iter()
        .filter(|tool| {
            tool.required_capabilities()
                .contains(&CapabilityRequirement::Filesystem)
        })
        .map(|tool| tool.name().to_string())
        .collect()
});

fn tool_requires_filesystem(tool_name: &str) -> bool {
    FILESYSTEM_TOOLS.contains(tool_name)
}

/// Every built-in tool name, with `delegate` in its historical place before
/// `delete_file`. Used by selector validation and capability inference.
pub fn builtin_tool_names() -> Vec<String> {
    let mut names: Vec<String> = base_builtin_tools()
        .iter()
        .map(|tool| tool.name().to_string())
        .collect();
    let at = names
        .iter()
        .position(|name| name == "delete_file")
        .unwrap_or(names.len());
    names.insert(at, super::DELEGATE_TOOL_NAME.to_string());
    names
}

/// Names of the tools a local member may select: the built-in tools, `skill`
/// and the repository knowledge tools. Whether repository knowledge is enabled
/// is checked separately (`check_member_against`, the config loader).
pub fn available_local_tool_names() -> HashSet<String> {
    let mut names: HashSet<String> = builtin_tool_names().into_iter().collect();
    names.insert(super::SKILL_TOOL_NAME.to_string());
    names.extend(
        querymt_agent_services::tools::builtins::REPOSITORY_TOOL_NAMES
            .iter()
            .map(|name| name.to_string()),
    );
    names
}

/// Capabilities the given tool selectors need from the host.
pub fn infer_required_capabilities(tools: &[ToolSpec]) -> HashSet<CapabilityRequirement> {
    let mut caps = HashSet::new();
    for tool in tools {
        if tool.as_builtin().is_some_and(tool_requires_filesystem) {
            caps.insert(CapabilityRequirement::Filesystem);
        }
    }
    caps
}

/// Whether a member takes what its runtime configures for every member:
/// snapshot policy, workspace service, repository knowledge, delegation
/// settings, mode, permissions and middleware.
///
/// `.agents` protocol targets are [`Standalone`](Self::Standalone): they must
/// not reconcile the parent's tasks or re-import its memories when built.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RuntimeScope {
    #[default]
    Inherit,
    Standalone,
}

/// Everything needed to build one member of a runtime.
#[doc(hidden)]
#[derive(Clone)]
pub struct MemberBuildSpec {
    pub id: AgentId,
    pub llm_config: Option<LLMParams>,
    pub capabilities: Vec<String>,
    pub tools: Vec<ToolSpec>,
    pub description: Option<String>,
    pub required_capabilities: Vec<CapabilityRequirement>,
    pub middleware: Vec<MiddlewareEntry>,
    pub execution: ExecutionPolicy,
    pub skills: Option<SkillsConfig>,
    pub mode: AgentMode,
    pub permissions: Permissions,
    /// The member's own hooks. Only a configured delegate declares them; the
    /// composition root installs them on the member, which runs them and not
    /// the root's `[agent.hooks]`. Empty for a member added at runtime or from
    /// a `.agents` profile.
    pub hooks: HooksConfig,
    /// MCP servers resolved for this agent, attached to its runtime through the
    /// existing stdio and streamable-http transports.
    pub mcp_servers: Vec<McpServerConfig>,
    /// Configured isolation for tasks delegated to this agent.
    pub isolation: DelegationIsolation,
    /// Tool policy, when it is not inferred from `tools` and `mcp_servers`.
    pub tool_policy: Option<ToolPolicy>,
    pub scope: RuntimeScope,
    /// User-declared template variables the member's system prompts read as
    /// `{{ vars.<name> }}. For a configured delegate these are the agent's
    /// vars overlaid with its own (merged when the config is loaded); a
    /// member added at runtime or from a `.agents` profile has none.
    pub template_vars: TemplateVars,
    /// Override of the profile's automatic repository knowledge delivery for
    /// this member.
    pub repository_delivery: RepositoryKnowledgeDeliveryOverride,
}

impl MemberBuildSpec {
    pub fn new(id: AgentId) -> Self {
        Self {
            id,
            llm_config: None,
            capabilities: Vec::new(),
            tools: Vec::new(),
            description: None,
            required_capabilities: Vec::new(),
            middleware: Vec::new(),
            execution: ExecutionPolicy::default(),
            skills: None,
            mode: AgentMode::default(),
            permissions: Permissions::default(),
            hooks: HooksConfig::default(),
            mcp_servers: Vec::new(),
            isolation: DelegationIsolation::default(),
            tool_policy: None,
            scope: RuntimeScope::Inherit,
            template_vars: TemplateVars::default(),
            repository_delivery: RepositoryKnowledgeDeliveryOverride::default(),
        }
    }

    /// The roster entry for this member.
    pub fn info(&self) -> AgentInfo {
        AgentInfo {
            isolation: self.isolation,
            id: self.id.clone(),
            name: self.id.to_string(),
            description: self.description.clone().unwrap_or_default(),
            capabilities: self.capabilities.clone(),
            required_capabilities: self.required_capabilities.clone(),
            meta: None,
        }
    }

    /// Lowers a `.agents` delegation target. Fails when the profile's model
    /// preset cannot be applied (the plan was diagnosed at plan time).
    pub fn from_protocol_plan(
        plan: &super::DotagentsSubAgentPlan,
        skills: Option<&SkillsConfig>,
    ) -> anyhow::Result<Self> {
        let mut params = LLMParams::new();
        // The profile body is this target's agent-specific system prompt.
        // Frontmatter was already stripped by the parser.
        if !plan.system_prompt.trim().is_empty() {
            params = params.system(plan.system_prompt.clone());
        }
        if let Some(overlay) = &plan.model {
            overlay
                .apply_to(&mut params)
                .map_err(|d| anyhow::anyhow!("model preset of `{}`: {}", plan.id, d.message))?;
        }

        let mut spec = Self::new(plan.info.id.clone());
        spec.llm_config = Some(params);
        spec.description = Some(plan.info.description.clone());
        spec.capabilities.clone_from(&plan.info.capabilities);
        spec.required_capabilities
            .clone_from(&plan.info.required_capabilities);
        spec.isolation = plan.info.isolation;
        spec.mcp_servers.clone_from(&plan.mcp_servers);
        spec.skills = skills.cloned();
        spec.scope = RuntimeScope::Standalone;
        match plan.tools.as_ref().filter(|tools| !tools.is_empty()) {
            Some(tools) => {
                spec.tools = tools
                    .iter()
                    .filter_map(|tool| match tool.parse() {
                        Ok(tool_spec) => Some(tool_spec),
                        Err(error) => {
                            log::warn!("dotagents: ignoring tool `{tool}`: {error}");
                            None
                        }
                    })
                    .collect();
            }
            None => spec.tool_policy = Some(ToolPolicy::default()),
        }
        Ok(spec)
    }

    /// Lowers a configured delegate. The one conversion used for delegates
    /// from TOML, from the Rust builders and from `querymt/agents/add`.
    ///
    /// `top_level_mcp` are the runtime's own MCP servers, which a tool
    /// selector may name besides the delegate's own `mcp`. `peer` is not part
    /// of the spec: the caller reads it before lowering.
    pub fn from_delegate_config(
        delegate: DelegateConfig,
        top_level_mcp: &[McpServerConfig],
        local_tool_names: &HashSet<String>,
    ) -> anyhow::Result<Self> {
        let mut spec = Self::new(AgentId::try_from(delegate.id.as_str())?);
        let mut llm = LLMParams::new()
            .provider(delegate.provider)
            .model(delegate.model);
        for part in delegate.system {
            if let Some(system) = part.resolved() {
                llm = llm.system(system);
            }
        }
        if let Some(api_key) = delegate.api_key {
            llm = llm.api_key(api_key);
        }
        for (key, value) in delegate.parameters.into_iter().flatten() {
            llm = llm.parameter(key, value);
        }
        spec.llm_config = Some(llm);
        spec.description = delegate.description;
        spec.capabilities = delegate.capabilities;

        let resolved = super::resolve_tools(
            &delegate.tools,
            top_level_mcp,
            &delegate.mcp,
            local_tool_names,
        )?;
        spec.tools = resolved.runtime_tool_selectors();
        spec.mcp_servers = resolved
            .mcp_servers
            .values()
            .map(|(config, _)| config.clone())
            .collect();
        spec.required_capabilities = infer_required_capabilities(&spec.tools)
            .into_iter()
            .collect();
        spec.mode = delegate.mode;
        spec.middleware = delegate.middleware;
        spec.execution = delegate.execution;
        spec.skills = Some(delegate.skills);
        spec.permissions = delegate.permissions.to_permissions();
        spec.hooks = delegate.hooks;
        spec.isolation = delegate.isolation;
        spec.template_vars = TemplateVars::new(delegate.vars, None)
            .map_err(|error| anyhow::anyhow!("delegate '{}': {error}", spec.id))?;
        spec.repository_delivery = delegate.repository_knowledge.delivery;
        Ok(spec)
    }

    /// The LLM parameters, or an error when `.provider()` was never called.
    pub fn llm_params(&self) -> anyhow::Result<LLMParams> {
        self.llm_config
            .clone()
            .ok_or_else(|| anyhow::anyhow!("LLM configuration required (call .provider() first)"))
    }
}
