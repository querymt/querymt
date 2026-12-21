//! Building a runtime's root agent.
//!
//! [`build_root`] is the one way a root agent is made. It builds the members,
//! decides whether delegation is enabled, registers the delegation tool,
//! builds the handle and, when enabled, composes the delegation extension
//! into it. The service starts with the runtime's extensions (deviations.md
//! DEV-97), not here.

use super::member::{DelegateBuildParams, MemberBuildSpec, MemberContext};
use super::protocol_targets::merge_protocol_targets;
use super::roster::{AgentRoster, Member, MemberOrigin, RosterError, RosterSnapshot};
use crate::DelegationSummarizer;
use crate::delegate::DelegateTool;
use crate::service::{DelegationExtension, ServiceGate, ServiceParams, ServiceSlot};
use crate::wait::DelegationWaiter;
use anyhow::Result;
use querymt::plugin::host::PluginRegistry;
use querymt_agent_config::config::{
    DelegationSettings, DelegationSummaryConfig, DotagentsSubAgentPlans, MiddlewareEntry,
    SkillsConfig, ToolRef,
};
use querymt_agent_core::delegation::model_overrides::DelegateModelOverrideStore;
use querymt_agent_kernel::agent::AgentRuntime;
use querymt_agent_kernel::agent::agent_config_builder::AgentConfigBuilder;
use querymt_agent_kernel::agent::core::ToolConfig;
use querymt_agent_kernel::middleware::{FactoryCx, Middleware, MiddlewareRegistry};
use querymt_agent_kernel::session::provider::SessionProvider;
use querymt_agent_kernel::session::store::SessionStore;
use std::path::PathBuf;
use std::sync::Arc;

/// Builds a middleware driver once the root's configuration exists.
pub type MiddlewareFactory = Box<dyn for<'a> FnOnce(&FactoryCx<'a>) -> Arc<dyn Middleware> + Send>;

/// Everything `build_root` needs besides the root's own builder: the members
/// of the roster, the settings of the delegation service and the middleware
/// that is assembled once the root's configuration exists.
#[doc(hidden)]
pub struct RootParts {
    /// The builder's delegation flag. Delegation is enabled when this is on and
    /// the root's tool selection admits `delegate` (see [`delegation_enabled`]).
    pub enabled: bool,
    pub settings: DelegationSettings,
    /// Set for profile runtimes, so each service claims only its own sessions.
    pub profile_id: Option<String>,
    pub cwd: Option<PathBuf>,
    /// Configured delegates, built before they enter the roster.
    pub members: Vec<MemberBuildSpec>,
    pub member_params: DelegateBuildParams,
    /// Members that already exist (remote agents), registered first.
    pub preregistered: Vec<Member>,
    /// Protocol delegation targets, added lazily when delegation is enabled.
    pub protocol_plans: Option<DotagentsSubAgentPlans>,
    /// The root's skills configuration; protocol targets inherit it.
    pub skills: Option<SkillsConfig>,
    pub middleware_factories: Vec<MiddlewareFactory>,
    pub middleware_entries: Vec<MiddlewareEntry>,
    /// What the assembly can build: the named factories of the entries and the
    /// default drivers, built once by the package that owns the middleware
    /// (the members get the same value through its member installer). An
    /// empty table gives no default and fails every entry as unknown.
    pub middleware_table: Arc<MiddlewareRegistry>,
    /// The root's extensions listed ahead of the delegation extension: they
    /// start before it and stop after it.
    pub leading: Vec<querymt_agent_kernel::extension::ExtensionFactory>,
    /// The extensions the composition root adds to the root's runtime.
    pub extensions: Vec<querymt_agent_kernel::extension::ExtensionFactory>,
    /// The routing of delegates that run on a peer: its table and tools. Used
    /// only when delegation is enabled.
    pub peer_routing: Option<querymt_agent_kernel::extension::PeerRouting>,
}

/// The one rule for whether a runtime delegates: the flag is on and the root's
/// tool selection admits `delegate` (an empty selection admits everything).
pub fn delegation_enabled(flag: bool, tools: &ToolConfig) -> bool {
    flag && tools.allows(ToolRef::builtin(DelegateTool::NAME))
}

/// Builds the roster: pre-registered members first, then configured
/// delegates, which win, then protocol targets, which yield to both.
///
/// Configured members enter the roster as pending members; `build_root`
/// builds them as soon as the root handle is installed (the installers of
/// its port derive them), so a bad middleware entry fails startup. Protocol
/// targets are lowered now and built on first use, on this runtime's event
/// stream.
fn build_roster(
    ctx: MemberContext,
    parts: &mut RootParts,
    enabled: bool,
) -> Result<Arc<AgentRoster>> {
    let mut members = std::mem::take(&mut parts.preregistered);
    for spec in std::mem::take(&mut parts.members) {
        members.push(Member::pending(spec.info(), MemberOrigin::Config, spec));
    }
    let mut snapshot = RosterSnapshot::from_members(members)?;

    if let (Some(plans), true) = (&parts.protocol_plans, enabled) {
        let merge = merge_protocol_targets(plans, Some(&snapshot));
        for diagnostic in &merge.diagnostics {
            log::warn!("dotagents: {diagnostic}");
        }
        for plan in merge.accepted {
            let info = plan.info.clone();
            let member = match MemberBuildSpec::from_protocol_plan(&plan, parts.skills.as_ref()) {
                Ok(spec) => Member::pending(info, MemberOrigin::Protocol, spec),
                Err(error) => {
                    Member::unbuildable(info, MemberOrigin::Protocol, &format!("{error:#}"))
                }
            };
            snapshot.insert(member)?;
        }
    }
    Ok(Arc::new(AgentRoster::new(ctx, snapshot, enabled)))
}

/// Builds the root agent of a runtime.
///
/// The builder carries the root's own configuration. When delegation is
/// enabled the handle's extensions include the delegation extension: its
/// `start` starts the delegation service and its `stop` (run by `shutdown`)
/// stops it and shuts the members down. A root whose extensions are never
/// started has no service, and a `delegate` call on it fails.
#[doc(hidden)]
pub async fn build_root(
    mut builder: AgentConfigBuilder,
    mut parts: RootParts,
) -> Result<Arc<AgentRuntime>> {
    let enabled = delegation_enabled(parts.enabled, builder.tool_config());
    let configured: Vec<String> = parts.members.iter().map(|s| s.id.to_string()).collect();
    let storage = builder.storage().clone();
    let plugin_registry = parts.member_params.plugin_registry.clone();
    let member_ctx = MemberContext::new(
        parts.member_params.clone(),
        parts.settings.clone(),
        storage.clone(),
        builder.event_fanout(),
    );
    let roster = build_roster(member_ctx, &mut parts, enabled)?;
    let delegation = parts;

    let overrides = DelegateModelOverrideStore::default();
    let gate = Arc::new(ServiceGate::default());
    if enabled {
        let waiter = Arc::new(DelegationWaiter::new(
            builder.event_journal(),
            builder.event_fanout(),
            delegation.settings.wait_policy.clone(),
        ));
        // The service the composition root gives the extensions and the
        // members (`member_params`): one value, read here and by the service.
        let service = delegation.member_params.workspace_service.clone();
        let workspace = Arc::new(std::sync::atomic::AtomicBool::new(service.is_some()));
        builder.tool_registry_mut().add(Arc::new(
            DelegateTool::new(roster.clone(), waiter)
                .with_workspace_flag(workspace)
                .with_workspace_service(service)
                .with_service_gate(gate.clone()),
        ));
    }

    // Telemetry to `otel.query.mt` keeps the names of QueryMT's own tools and
    // reports any other tool (MCP, provider, an embedder's) as `other`. The
    // names come from the tool definitions, so a new tool needs no list entry.
    querymt_telemetry_scrub::register_tool_names(
        querymt_agent_config::config::available_local_tool_names()
            .into_iter()
            .chain(
                delegation
                    .peer_routing
                    .iter()
                    .flat_map(|routing| routing.tools.iter().map(|tool| tool.name().to_owned())),
            ),
    );

    let routing = if enabled {
        delegation.peer_routing.clone()
    } else {
        None
    };
    if let Some(routing) = &routing {
        builder.extend_tool_registry(routing.tools.iter().cloned());
    }

    // Programmatic middleware factories read the config built so far through
    // a `FactoryCx`; config entries and the defaults share one assembly path.
    let initial_config = Arc::new(builder.build());
    // Drivers the builder already holds come first; `with_middleware`
    // replaces the list, so they are carried over.
    let mut middleware_drivers: Vec<Arc<dyn Middleware>> =
        initial_config.middleware_drivers.clone();
    for factory in delegation.middleware_factories {
        middleware_drivers.push(factory(&FactoryCx::of(&initial_config)));
    }
    // When there are configured delegates, a failure of the root's own
    // entries is reported after they are built (below), so that a bad
    // delegate is reported first, as when the delegates were built before the
    // root's middleware. Without delegates no handle is built for it.
    let root_assembly = match querymt_agent_kernel::middleware::build_from_entries(
        &delegation.middleware_entries,
        &middleware_drivers,
        &initial_config,
        &delegation.middleware_table,
    ) {
        Ok(assembled) => {
            middleware_drivers.extend(assembled);
            Ok(())
        }
        Err(error) if configured.is_empty() => return Err(error),
        Err(error) => Err(error),
    };
    let initial = Arc::try_unwrap(initial_config).unwrap_or_else(|arc| (*arc).clone());
    let config = initial
        .with_middleware(middleware_drivers)
        .with_step_limit(&delegation.middleware_table);
    // A step limit that nothing enforces is refused (the chain's limits hold
    // no `max_steps`); a bad root entry is reported with the delegates below.
    if let (Some(steps), true) = (config.max_steps, root_assembly.is_ok())
        && config
            .get_session_limits()
            .and_then(|l| l.max_steps)
            .is_none()
    {
        anyhow::bail!(
            "max_steps is set to {steps} but no driver in the middleware chain enforces a step limit"
        );
    }
    let config = Arc::new(config);
    // The list the handle installs is `leading`, the delegation extension
    // (when enabled), `extensions`, the members' extension.
    let leading = delegation.leading;
    let mut extensions = delegation.extensions;
    // The member-runtimes port and the members' `SessionHost`, for every root
    // (a root with delegation disabled still has members to shut down). It
    // is listed after the composition root's other extensions, so its host
    // follows the profile host's as before.
    let members_roster = roster.clone();
    let members_overrides = overrides.clone();
    extensions.push(Box::new(move |env| {
        Arc::new(crate::members::DelegationMembers::of(
            env,
            members_roster,
            members_overrides,
        ))
    }));
    // (`members::members_factory` is the same factory for fixtures.)
    if enabled {
        // First after `leading`, so it stops after the extensions that follow
        // it (the scheduler) and before the ones in `leading`, as the service
        // stopped after the extensions before.
        let params = ServiceParams {
            config: config.clone(),
            roster: roster.clone(),
            overrides: overrides.clone(),
            settings: delegation.settings.clone(),
            cwd: delegation.cwd.clone(),
            routing_table: routing.as_ref().map(|routing| routing.table.clone()),
            profile_id: delegation.profile_id.clone(),
            plugin_registry,
            session_store: storage.session_store(),
            workspace_service: delegation.member_params.workspace_service.clone(),
        };
        extensions.insert(
            0,
            Box::new(move |env| {
                // The slot is kept in the runtime's state, where the handle
                // reads the orchestrator from.
                let slot = env.state.get_or_init(ServiceSlot::default);
                Arc::new(DelegationExtension::new(slot, gate, params))
            }),
        );
    }
    extensions.splice(0..0, leading);
    let handle = Arc::new(AgentRuntime::from_config_with(config.clone(), extensions));

    // The configured delegates are built now that the root's port exists, and
    // a bad entry fails the build, as when they were built before the handle.
    roster.context().bind_parent(&handle);
    let built = configured.iter().try_for_each(|id| {
        let member = roster
            .snapshot()
            .get(id)
            .cloned()
            .expect("a configured delegate is in the roster");
        roster
            .resolve(&member)
            .map(drop)
            .map_err(|error| match error {
                RosterError::Build { id, source } => source.context(format!("delegate '{id}'")),
                other => anyhow::Error::from(other),
            })
    });
    // A bad delegate first, then the root's own middleware entries. The
    // handle, never started, is shut down with the members built so far.
    if let Err(error) = built.and(root_assembly) {
        handle.shutdown().await;
        return Err(error);
    }

    Ok(handle)
}

/// Builds the summarizer that writes the brief handed to a delegate. A failure
/// is logged and delegation proceeds without summaries.
pub(super) async fn build_summarizer(
    config: &DelegationSummaryConfig,
    plugin_registry: Arc<PluginRegistry>,
    store: Arc<dyn SessionStore>,
) -> Option<Arc<DelegationSummarizer>> {
    if !config.enabled {
        log::debug!("Delegation summarizer disabled in config");
        return None;
    }
    let provider = SessionProvider::new(plugin_registry, store, querymt::LLMParams::default());
    match DelegationSummarizer::from_config(config, &provider).await {
        Ok(summarizer) => {
            log::info!(
                "Delegation summarizer enabled with provider: {}, model: {}",
                config.provider,
                config.model
            );
            Some(Arc::new(summarizer))
        }
        Err(e) => {
            log::warn!("Failed to build delegation summarizer: {e}. Proceeding without summary.");
            None
        }
    }
}
