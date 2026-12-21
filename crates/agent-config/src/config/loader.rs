use super::*;

/// Only interpolates strings; leaves comments untouched (they're stripped during parsing)
pub(crate) fn interpolate_toml_value(value: &mut toml::Value) -> Result<()> {
    match value {
        toml::Value::String(s) => {
            *s = interpolate_env_vars(s)?;
        }
        toml::Value::Array(arr) => {
            for item in arr {
                interpolate_toml_value(item)?;
            }
        }
        toml::Value::Table(table) => {
            for (_key, val) in table {
                interpolate_toml_value(val)?;
            }
        }
        // Other types (Integer, Float, Boolean, Datetime) don't contain env vars
        _ => {}
    }
    Ok(())
}

/// Source for loading agent configuration.
#[derive(Debug, Clone)]
pub enum ConfigSource {
    /// Load TOML from a file path.
    Path(PathBuf),
    /// Load TOML directly from a string.
    Toml(String),
}

impl<T> From<T> for ConfigSource
where
    T: AsRef<Path>,
{
    fn from(value: T) -> Self {
        Self::Path(value.as_ref().to_path_buf())
    }
}

enum PromptResolution {
    ResolveFiles { base_path: PathBuf },
    RejectFileRefs,
}

pub(crate) fn ensure_inline_system_parts(
    parts: &[SystemPart],
    context: &str,
    declared: &[&str],
) -> Result<()> {
    if let Some(SystemPart::File { file } | SystemPart::CachedFile { file, .. }) =
        parts.iter().find(|part| {
            matches!(
                part,
                SystemPart::File { .. } | SystemPart::CachedFile { .. }
            )
        })
    {
        return Err(anyhow!(
            "{context} contains unsupported file reference '{file:?}' in inline TOML config; inline prompt text directly instead"
        ));
    }

    // Validate template syntax and variable names for all inline strings.
    for part in parts {
        if let Some(s) = part.resolved() {
            crate::template::validate_template(s.text(), declared).map_err(|e| {
                anyhow!("Failed to validate {context} inline system prompt template: {e}")
            })?;
        }
    }

    Ok(())
}

/// Logged once for every load of a `[quorum]` configuration.
pub(crate) const QUORUM_DEPRECATION_NOTICE: &str = "`[quorum]` and `[planner]` configuration is deprecated: \
     use `[agent]` for the root agent, `[[delegates]]` for its delegates and \
     `[agent.delegation]` for the delegation settings";

/// Build typed config from a parsed TOML value.
#[expect(clippy::too_many_lines, reason = "baseline debt; split, do not copy")]
async fn build_config_from_toml_value(
    mut value: toml::Value,
    resolution: PromptResolution,
) -> Result<Config> {
    // Top-level [profile] is catalog-only metadata. Strip it before strict runtime
    // deserialization so it cannot affect agent behavior; all other unknown fields stay rejected.
    if let Some(table) = value.as_table_mut() {
        table.remove("profile");
    }

    // `[agent]` is the one way to describe an agent. A file that also has the
    // deprecated `[quorum]` or `[planner]` would have two roots.
    if value.get("agent").is_some() {
        for table in ["quorum", "planner"] {
            if value.get(table).is_some() {
                return Err(anyhow!(
                    "Invalid config file: `[{table}]` cannot be combined with `[agent]`; \
                     describe delegates with `[[delegates]]` and their settings with \
                     `[agent.delegation]`"
                ));
            }
        }
    }

    let config = if value.get("agent").is_some() {
        // Single agent config
        let mut config: SingleAgentConfig = value
            .try_into()
            .with_context(|| "Failed to deserialize single agent config")?;

        // Step 4: Validate
        validate_mcp_servers(&config.mcp)?;
        validate_permissions(
            "agent",
            &config.agent.tools,
            &config.agent.permissions,
            &config.mcp.iter().collect::<Vec<_>>(),
        )?;
        validate_agent_delegation(&config)?;
        validate_compaction("agent", &config.agent.execution.compaction)?;
        for delegate in &config.delegates {
            validate_compaction(
                &format!("delegate '{}'", delegate.id),
                &delegate.execution.compaction,
            )?;
        }

        // Vars: anchor `file` paths (or reject them in an inline config), then
        // give each delegate the agent's vars overlaid with its own.
        match &resolution {
            PromptResolution::ResolveFiles { base_path } => {
                anchor_vars(&mut config.agent.vars, base_path, "agent")?;
                for delegate in &mut config.delegates {
                    let context = format!("delegate '{}'", delegate.id);
                    anchor_vars(&mut delegate.vars, base_path, &context)?;
                }
            }
            PromptResolution::RejectFileRefs => {
                reject_file_vars(&config.agent.vars, "agent")?;
                for delegate in &config.delegates {
                    reject_file_vars(&delegate.vars, &format!("delegate '{}'", delegate.id))?;
                }
            }
        }
        for delegate in &mut config.delegates {
            delegate.vars = merge_vars(&config.agent.vars, &delegate.vars);
        }
        let agent_var_names: Vec<&str> = config.agent.vars.keys().map(String::as_str).collect();

        // Step 5: Resolve system prompt file references
        match &resolution {
            PromptResolution::ResolveFiles { base_path } => {
                let resolved = resolve_system_parts(
                    &config.agent.system,
                    base_path,
                    "agent",
                    &agent_var_names,
                )
                .await?;
                config.agent.system = resolved.into_iter().map(SystemPart::from).collect();
                for delegate in &mut config.delegates {
                    let context = format!("delegate '{}'", delegate.id);
                    let names: Vec<&str> = delegate.vars.keys().map(String::as_str).collect();
                    let resolved =
                        resolve_system_parts(&delegate.system, base_path, &context, &names).await?;
                    delegate.system = resolved.into_iter().map(SystemPart::from).collect();
                }
            }
            PromptResolution::RejectFileRefs => {
                ensure_inline_system_parts(&config.agent.system, "agent.system", &agent_var_names)?;
                for delegate in &config.delegates {
                    let context = format!("delegate '{}'.system", delegate.id);
                    let names: Vec<&str> = delegate.vars.keys().map(String::as_str).collect();
                    ensure_inline_system_parts(&delegate.system, &context, &names)?;
                }
            }
        }

        if let PromptResolution::ResolveFiles { base_path } = &resolution {
            config.agent.workspace =
                std::mem::take(&mut config.agent.workspace).anchored_at(base_path);
            config.agent.hooks.base_dir = std::path::absolute(base_path).ok();
            for delegate in &mut config.delegates {
                delegate.hooks.base_dir = std::path::absolute(base_path).ok();
            }
            config.agent.repository_knowledge =
                std::mem::take(&mut config.agent.repository_knowledge).anchored_at(base_path);
        }

        Config::Single(Box::new(config))
    } else if value.get("quorum").is_some() || value.get("planner").is_some() {
        // Multi-agent config
        let mut config: QuorumConfig = value
            .try_into()
            .with_context(|| "Failed to deserialize quorum config")?;

        // Step 4: Validate
        for delegate in &config.delegates {
            if !delegate.vars.is_empty() {
                return Err(anyhow!(
                    "delegate '{}' declares `vars`, which a deprecated `[quorum]` configuration \
                     does not support; use an `[agent]` configuration with `[agent.vars]`",
                    delegate.id
                ));
            }
        }
        validate_mcp_servers(&config.mcp)?;
        for delegate in &config.delegates {
            validate_mcp_servers(&delegate.mcp)?;
            validate_delegate_hooks(delegate)?;
        }
        validate_peer_delegates(&config.delegates, &config.mesh)?;
        validate_compaction("planner", &config.planner.execution.compaction)?;
        for delegate in &config.delegates {
            validate_compaction(
                &format!("delegate '{}'", delegate.id),
                &delegate.execution.compaction,
            )?;
        }
        validate_permissions(
            "planner",
            &config.planner.tools,
            &config.planner.permissions,
            &config.mcp.iter().collect::<Vec<_>>(),
        )?;
        for delegate in &config.delegates {
            validate_permissions(
                &format!("delegate '{}'", delegate.id),
                &delegate.tools,
                &delegate.permissions,
                &config.mcp.iter().chain(&delegate.mcp).collect::<Vec<_>>(),
            )?;
        }

        // Step 5: Resolve system prompt file references
        match &resolution {
            PromptResolution::ResolveFiles { base_path } => {
                let resolved =
                    resolve_system_parts(&config.planner.system, base_path, "planner", &[]).await?;
                config.planner.system = resolved.into_iter().map(SystemPart::from).collect();
                for delegate in &mut config.delegates {
                    let context = format!("delegate '{}'", delegate.id);
                    let resolved =
                        resolve_system_parts(&delegate.system, base_path, &context, &[]).await?;
                    delegate.system = resolved.into_iter().map(SystemPart::from).collect();
                }
            }
            PromptResolution::RejectFileRefs => {
                ensure_inline_system_parts(&config.planner.system, "planner.system", &[])?;
                for delegate in &config.delegates {
                    let context = format!("delegate '{}'.system", delegate.id);
                    ensure_inline_system_parts(&delegate.system, &context, &[])?;
                }
            }
        }

        if let PromptResolution::ResolveFiles { base_path } = &resolution {
            config.quorum.workspace =
                std::mem::take(&mut config.quorum.workspace).anchored_at(base_path);
            for delegate in &mut config.delegates {
                delegate.hooks.base_dir = std::path::absolute(base_path).ok();
            }
            config.quorum.repository_knowledge =
                std::mem::take(&mut config.quorum.repository_knowledge).anchored_at(base_path);
        }
        validate_delegate_isolation(&config)?;
        log::warn!("{QUORUM_DEPRECATION_NOTICE}");

        Config::Multi(Box::new(config))
    } else {
        return Err(anyhow!(
            "Invalid config file: must contain [agent] for single agent or [quorum]/[planner] for multi-agent"
        ));
    };

    Ok(config)
}

/// Load and parse config from either a file path or inline TOML content.
pub async fn load_config(source: impl Into<ConfigSource>) -> Result<Config> {
    match source.into() {
        ConfigSource::Path(path) => {
            let content = tokio::fs::read_to_string(&path)
                .await
                .with_context(|| format!("Failed to read config file: {:?}", path))?;

            // Step 1: Parse TOML to strip comments and get structured data
            let mut value: toml::Value = toml::from_str(&content)
                .with_context(|| format!("Failed to parse TOML config file: {:?}", path))?;

            // Step 2: Interpolate environment variables only in string values
            interpolate_toml_value(&mut value)?;

            // Step 3+: Detect config type, deserialize, validate, and resolve system prompt files
            let base_path = path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            build_config_from_toml_value(value, PromptResolution::ResolveFiles { base_path })
                .await
                .with_context(|| format!("Failed to load config file: {:?}", path))
        }
        ConfigSource::Toml(content) => {
            // Step 1: Parse TOML to strip comments and get structured data
            let mut value: toml::Value =
                toml::from_str(&content).context("Failed to parse inline TOML config")?;

            // Step 2: Interpolate environment variables only in string values
            interpolate_toml_value(&mut value)?;

            // Step 3+: Detect config type, deserialize, validate; file prompt refs are rejected
            build_config_from_toml_value(value, PromptResolution::RejectFileRefs).await
        }
    }
}

/// Interpolate environment variables in config content
/// Supports ${VAR} and ${VAR:-default} syntax
pub fn interpolate_env_vars(content: &str) -> Result<String> {
    let re = Regex::new(r"\$\{([A-Z_][A-Z0-9_]*)(?::-([^}]*))?\}")
        .context("Failed to compile env var regex")?;

    let mut errors = Vec::new();

    let result = re.replace_all(content, |caps: &Captures| {
        let var_name = &caps[1];
        let default = caps.get(2).map(|m| m.as_str());

        match (std::env::var(var_name), default) {
            (Ok(val), _) => val,
            (Err(_), Some(default)) => default.to_string(),
            (Err(_), None) => {
                errors.push(var_name.to_string());
                String::new() // Placeholder, will error below
            }
        }
    });

    if !errors.is_empty() {
        return Err(anyhow!(
            "Required environment variables not set: {}",
            errors.join(", ")
        ));
    }

    Ok(result.into_owned())
}

/// Validate that delegates with `peer` set require `[mesh] enabled = true`.
///
/// If any delegate specifies a `peer`, the mesh must be enabled — otherwise
/// the routing cannot function and the user has a misconfiguration.
pub(crate) fn validate_peer_delegates(
    delegates: &[DelegateConfig],
    mesh: &MeshTomlConfig,
) -> Result<()> {
    for delegate in delegates {
        if let Some(ref peer_name) = delegate.peer
            && !mesh.enabled
        {
            return Err(anyhow!(
                "delegate '{}' has `peer = \"{}\"` but `[mesh] enabled = false` (or mesh section absent). \
                     Set `[mesh] enabled = true` to enable mesh-routed LLM calls.",
                delegate.id,
                peer_name,
            ));
        }
    }
    Ok(())
}

/// The delegates and delegation settings of an `[agent]` configuration.
///
/// Fails at load time, naming the offender, for a duplicate delegate ID, a
/// delegate configured `isolated` without `[agent.workspace] enabled = true`,
/// a `peer` without an enabled mesh, an invalid MCP server or approval list,
/// a repository knowledge tool selected while the feature is disabled, and
/// `max_parallel = 0`.
pub(crate) fn validate_agent_delegation(config: &SingleAgentConfig) -> Result<()> {
    if let Some(policy) = config.agent.snapshot_policy.as_deref() {
        policy
            .parse::<querymt_agent_core::config::execution::SnapshotPolicy>()
            .map_err(|error| anyhow!("`[agent] snapshot_policy`: {error}"))?;
    }
    let mut seen = HashSet::new();
    for delegate in &config.delegates {
        if !seen.insert(delegate.id.as_str()) {
            return Err(anyhow!("duplicate delegate id '{}'", delegate.id));
        }
        validate_mcp_servers(&delegate.mcp)?;
        validate_delegate_hooks(delegate)?;
        validate_permissions(
            &format!("delegate '{}'", delegate.id),
            &delegate.tools,
            &delegate.permissions,
            &config.mcp.iter().chain(&delegate.mcp).collect::<Vec<_>>(),
        )?;
    }
    validate_peer_delegates(&config.delegates, &config.mesh)?;
    validate_delegate_repository_tools(
        &config.delegates,
        config.agent.repository_knowledge.enabled,
        "agent.repository_knowledge",
    )?;
    if !config.agent.workspace.enabled
        && let Some(delegate) = config.delegates.iter().find(|d| {
            d.isolation == querymt_agent_services::worktree::DelegationIsolation::Isolated
        })
    {
        return Err(anyhow!(
            "delegate '{}' has `isolation = \"isolated\"` but `[agent.workspace] enabled` is false; \
             enable the workspace service or use `inherit`/`shared`",
            delegate.id
        ));
    }
    Ok(())
}

/// A delegate's `hooks` follow the rules of `[agent.hooks]`; the error names
/// the delegate.
pub(crate) fn validate_delegate_hooks(delegate: &DelegateConfig) -> Result<()> {
    delegate
        .hooks
        .validate()
        .map_err(|error| anyhow!("delegate '{}' hooks: {error}", delegate.id))
}

/// The first repository knowledge tool a delegate's `tools` list selects.
pub(crate) fn selected_repository_tool(delegate: &DelegateConfig) -> Option<&str> {
    delegate
        .tools
        .iter()
        .filter_map(ToolSpec::as_builtin)
        .find(|name| querymt_agent_services::tools::builtins::REPOSITORY_TOOL_NAMES.contains(name))
}

/// A delegate that selects a repository knowledge tool needs the feature to be
/// enabled for the runtime. `table` is the settings table named in the error.
fn validate_delegate_repository_tools(
    delegates: &[DelegateConfig],
    enabled: bool,
    table: &str,
) -> Result<()> {
    if enabled {
        return Ok(());
    }
    match delegates
        .iter()
        .find_map(|d| selected_repository_tool(d).map(|tool| (d, tool)))
    {
        Some((delegate, tool)) => Err(anyhow!(
            "delegate '{}' selects the repository knowledge tool `{tool}` but `[{table}] enabled` is false; \
             enable repository knowledge or remove the tool from the delegate's `tools`",
            delegate.id
        )),
        None => Ok(()),
    }
}

/// A delegate configured `isolated` needs the quorum's workspace service; fail
/// at load time rather than at the first delegation.
pub(crate) fn validate_delegate_isolation(config: &QuorumConfig) -> Result<()> {
    validate_delegate_repository_tools(
        &config.delegates,
        config.quorum.repository_knowledge.enabled,
        "quorum.repository_knowledge",
    )?;
    if config.quorum.workspace.enabled {
        return Ok(());
    }
    match config
        .delegates
        .iter()
        .find(|d| d.isolation == querymt_agent_services::worktree::DelegationIsolation::Isolated)
    {
        Some(delegate) => Err(anyhow!(
            "delegate '{}' has `isolation = \"isolated\"` but `[quorum.workspace] enabled` is false; \
             enable the workspace service or use `inherit`/`shared`",
            delegate.id
        )),
        None => Ok(()),
    }
}

/// Check an agent's approval lists against its configured MCP servers and its
/// `tools` selection.
///
/// An MCP selector must name a configured server, and when `tools` is
/// non-empty every listed selector must also be selected by `tools`, because a
/// tool the agent cannot see can never be approved.
///
/// # Errors
///
/// Names the agent (`context`), the offending list entry and the field to fix.
pub(crate) fn validate_permissions(
    context: &str,
    tools: &[ToolSpec],
    permissions: &PermissionsConfig,
    servers: &[&McpServerConfig],
) -> Result<()> {
    let available: ToolSet = tools.iter().cloned().collect();
    for (field, spec) in permissions.selectors() {
        if let Some(server) = spec.server()
            && !servers.iter().any(|s| s.name() == server)
        {
            return Err(anyhow!(
                "{context}: `{field}` entry `{spec}` names MCP server `{server}`, which is not configured"
            ));
        }
        if !tools.is_empty() && !available.covers(spec) {
            return Err(anyhow!(
                "{context}: `{field}` entry `{spec}` is not selected by `tools`; add it to `tools` or remove it"
            ));
        }
    }
    Ok(())
}

/// Validate MCP servers have unique names and consistent settings
/// A compaction `provider` needs a `model` (see
/// [`crate::config::CompactionConfig::validate`]). Refused here, when the file
/// loads, and not when the policy deserializes: sessions store their policy.
pub(crate) fn validate_compaction(
    context: &str,
    compaction: &crate::config::CompactionConfig,
) -> Result<()> {
    compaction
        .validate()
        .map_err(|error| anyhow!("{context}.execution.compaction: {error}"))
}

pub(crate) fn validate_mcp_servers(servers: &[McpServerConfig]) -> Result<()> {
    let mut seen = HashSet::new();
    for server in servers {
        let name = server.name();
        if !seen.insert(name) {
            return Err(anyhow!("Duplicate MCP server name: {}", name));
        }
        crate::config::validate_mcp_server(server)?;
    }
    Ok(())
}
