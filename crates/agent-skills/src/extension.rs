//! The skills extension: the providers of `SessionTools` (the session-bound
//! `skill` tool and the notice about skills that could not be loaded),
//! `PromptExpansion` and `CommandCatalog` (design D6, deviations.md DEV-78,
//! DEV-80), and the owner of the catalog, the slash registry and the global
//! command watch that `KernelContext` held before task 7.4.

use super::{SkillCatalog, SkillTool};
use crate::slash_commands::{SlashCommandRegistry, try_expand, try_parse_invocation};
use crate::slash_reload::{AbortOnDrop, SlashCore, SlashSession, user_commands};
use async_trait::async_trait;
use querymt_agent_core::events::{
    AgentEventKind, SkillProblemInfo, SlashCommandEffect, SlashCommandRecord,
};
use querymt_agent_core::protocol::AvailableCommand;
use querymt_agent_runtime::config::{MemberBuildSpec, SlashCommandsConfig};
use querymt_agent_runtime::extension::{
    AgentRuntimeBuilder, CommandCatalog, Expansion, Extension, ExtensionError, ExtensionFactory,
    ExtensionId, InstallError, MemberBuilder, MemberInstaller, PromptExpansion, SessionTools,
    SessionToolsCx, SteerRejection, WeakAgentRuntime,
};
use querymt_agent_services::tools::Tool;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

/// What a skills extension is built from.
pub struct SkillsSetup {
    /// The agent's skill catalog; `None` offers no `skill` tool.
    pub catalog: Option<Arc<SkillCatalog>>,
    /// The agent-level slash registry, used by sessions without a registry of
    /// their own.
    pub registry: SlashCommandRegistry,
    /// The slash command discovery configuration, retained so sessions can
    /// resolve prompt sources from their own project root.
    pub slash_config: Option<SlashCommandsConfig>,
    /// The global command folder to watch while the extension runs, and what
    /// rebuilds the agent-level registry when it changes.
    pub global_watch: Option<GlobalCommandsWatch>,
}

impl SkillsSetup {
    /// A setup with a catalog and no slash commands (what a member gets).
    #[must_use]
    pub fn with_catalog(catalog: Arc<SkillCatalog>) -> Self {
        Self {
            catalog: Some(catalog),
            registry: SlashCommandRegistry::empty(),
            slash_config: None,
            global_watch: None,
        }
    }

    /// A setup with an agent-level registry and no catalog.
    #[must_use]
    pub fn with_registry(registry: SlashCommandRegistry) -> Self {
        Self {
            catalog: None,
            registry,
            slash_config: None,
            global_watch: None,
        }
    }
}

/// The global command folder and how to read it again.
pub struct GlobalCommandsWatch {
    /// The folder; it must exist.
    pub dir: PathBuf,
    /// Builds the agent-level registry from the sources.
    pub rebuild: Box<dyn Fn() -> SlashCommandRegistry + Send + Sync>,
}

/// What the skills extension keeps in the runtime's state, for the callers
/// that read the catalog or the agent-level registry.
pub struct SkillsState {
    /// The agent's skill catalog.
    pub catalog: Option<Arc<SkillCatalog>>,
    /// The agent-level slash registry.
    pub registry: Arc<arc_swap::ArcSwap<SlashCommandRegistry>>,
    /// The slash discovery configuration.
    pub slash_config: Option<SlashCommandsConfig>,
}

/// The factory of the skills extension for `setup`.
pub fn factory(setup: SkillsSetup) -> ExtensionFactory {
    Box::new(move |env| {
        let SkillsSetup {
            catalog,
            registry,
            slash_config,
            global_watch,
        } = setup;
        let state = env.state.get_or_init(|| SkillsState {
            catalog: catalog.clone(),
            registry: Arc::new(arc_swap::ArcSwap::from_pointee(registry)),
            slash_config: slash_config.clone(),
        });
        Arc::new(SkillsExtension {
            provider: Arc::new(Skills {
                catalog: state.catalog.clone(),
                slash: Arc::new(SlashCore {
                    registry: state.registry.clone(),
                    config: state.slash_config.clone(),
                }),
            }),
            global_watch: parking_lot::Mutex::new(global_watch),
            running_watch: parking_lot::Mutex::new(None),
        })
    })
}

/// The member's skill catalog, from its own `skills` configuration and tool
/// selection (every scope).
struct SkillsMember {
    project_root: PathBuf,
}

impl MemberInstaller for SkillsMember {
    fn install_member(
        &self,
        member: &MemberBuildSpec,
        builder: &mut MemberBuilder,
    ) -> Result<(), InstallError> {
        if let Some(catalog) =
            SkillCatalog::for_agent(member.skills.as_ref(), &member.tools, &self.project_root)
        {
            builder.extension(factory(SkillsSetup::with_catalog(catalog)));
        }
        Ok(())
    }
}

/// What the skills give a member (design D3, task 7.8): the installer that
/// derives its catalog. The composition root lists it in every root; a
/// runtime that derives no members never runs it.
struct MemberSkills {
    project_root: PathBuf,
}

impl Extension for MemberSkills {
    fn id(&self) -> ExtensionId {
        ExtensionId::new("member skills")
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        b.ports().member_installer(Arc::new(SkillsMember {
            project_root: self.project_root.clone(),
        }));
        Ok(())
    }
}

/// The installer of the members' skill catalogs, discovering skills from
/// `project_root` (what a roster that belongs to no runtime gets in tests).
#[must_use]
pub fn member_installer(project_root: PathBuf) -> Arc<dyn MemberInstaller> {
    Arc::new(SkillsMember { project_root })
}

/// The factory of the extension that registers the members' skills
/// installer; it reads the folder the runtime discovers skills in from the
/// runtime's configuration.
pub fn member_factory() -> ExtensionFactory {
    Box::new(|env| {
        Arc::new(MemberSkills {
            project_root: env.config.project_root.clone(),
        })
    })
}

/// A skill grant set: the callable skill ids the user allowed for the rest
/// of one session. Never held across `.await`, never shared with another
/// session.
struct SkillGrants(Arc<parking_lot::Mutex<HashSet<String>>>);

/// Fingerprint of the skill problem list last announced to a session's
/// clients; `None` when none was announced or the last one was empty.
struct AnnouncedSkillProblems(parking_lot::Mutex<Option<querymt_agent_core::hash::RapidHash>>);

/// The provider of the three ports.
struct Skills {
    catalog: Option<Arc<SkillCatalog>>,
    slash: Arc<SlashCore>,
}

impl SessionTools for Skills {
    fn bind(&self, cx: &SessionToolsCx<'_>) -> Vec<Arc<dyn Tool>> {
        let Some(catalog) = &self.catalog else {
            return Vec::new();
        };
        let (Some(mcp), Some(tool_config)) = (cx.mcp_tools(), cx.tool_config()) else {
            return Vec::new();
        };
        let grants = cx
            .ext_or_insert_with(|| SkillGrants(Arc::new(parking_lot::Mutex::new(HashSet::new()))));
        vec![Arc::new(catalog.bind(
            cx.cwd(),
            Arc::clone(mcp),
            tool_config.clone(),
            Arc::clone(&grants.0),
        ))]
    }

    /// Tell the session's clients about the skill problems of its workspace
    /// when the list differs from the one last announced to this session.
    ///
    /// Runs right after tool collection, where the `skill` tool's definition
    /// has just refreshed the catalog, and only when that tool is offered. An
    /// empty list is announced only to a session that was told about a
    /// problem.
    fn offered(&self, cx: &SessionToolsCx<'_>, tools: &[querymt::chat::Tool]) {
        let Some(catalog) = &self.catalog else {
            return;
        };
        if !tools
            .iter()
            .any(|tool| tool.function.name == SkillTool::NAME)
        {
            return;
        }
        let workspace = cx.cwd().unwrap_or_else(|| catalog.project_root());
        if let Some(stats) = catalog.last_refresh_stats(workspace) {
            cx.record_collect_span("skill_refresh_us", stats.elapsed.as_micros() as u64);
            cx.record_collect_span("skill_refresh_entries", stats.visited_entries as u64);
        }
        let problems: Vec<SkillProblemInfo> = catalog
            .problems(workspace)
            .into_iter()
            .map(|problem| SkillProblemInfo {
                path: problem.path.display().to_string(),
                source: problem.source.display().to_string(),
                kind: problem.kind.as_str().to_string(),
                message: problem.message,
            })
            .collect();
        let current = (!problems.is_empty())
            .then(|| serde_json::to_vec(&problems).ok())
            .flatten()
            .map(|bytes| querymt_agent_core::hash::RapidHash::new(&bytes));
        let announced =
            cx.ext_or_insert_with(|| AnnouncedSkillProblems(parking_lot::Mutex::new(None)));
        {
            let mut announced = announced.0.lock();
            if *announced == current {
                return;
            }
            *announced = current;
        }
        cx.emit(AgentEventKind::SkillProblemsChanged { problems });
    }
}

impl PromptExpansion for Skills {
    fn expand(&self, cx: &SessionToolsCx<'_>, text: &str) -> Expansion {
        // Loaded once: the turn keeps the commands it started with.
        let registry = self.slash.effective(cx);
        let Some(expansion) = try_expand(text, &registry) else {
            return Expansion {
                text: text.to_owned(),
                record: None,
            };
        };
        let record = registry
            .get(&expansion.invocation.name)
            .map(|command| SlashCommandRecord {
                name: expansion.invocation.name.clone(),
                arguments: expansion.invocation.arguments.clone(),
                source: command.source.wire(),
                effect: SlashCommandEffect::Prompt,
                client_prompt_id: None,
            });
        Expansion {
            text: expansion.prompt_text,
            record,
        }
    }

    fn reject_steered(&self, cx: &SessionToolsCx<'_>, text: &str) -> Result<(), SteerRejection> {
        match try_parse_invocation(text, &self.slash.effective(cx)) {
            Some(invocation) => Err(SteerRejection {
                name: invocation.name,
            }),
            None => Ok(()),
        }
    }
}

#[async_trait]
impl CommandCatalog for Skills {
    fn advertised(&self, cx: &SessionToolsCx<'_>) -> Vec<AvailableCommand> {
        user_commands(&self.slash.effective(cx))
    }

    fn opened(&self, cx: &SessionToolsCx<'_>) {
        self.slash.open(cx);
    }

    async fn reload(&self, cx: &SessionToolsCx<'_>) {
        if let Some(session) = cx.ext::<SlashSession>() {
            self.slash.reload(&session, &cx.emitter()).await;
        }
    }
}

struct SkillsExtension {
    provider: Arc<Skills>,
    global_watch: parking_lot::Mutex<Option<GlobalCommandsWatch>>,
    running_watch: parking_lot::Mutex<Option<AbortOnDrop>>,
}

#[async_trait]
impl Extension for SkillsExtension {
    fn id(&self) -> ExtensionId {
        ExtensionId::new("skills")
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        b.ports().session_tools(self.provider.clone());
        b.ports().prompt_expansion(self.provider.clone())?;
        b.ports().command_catalog(self.provider.clone());
        Ok(())
    }

    /// Command files of the global folder are read again when they change.
    /// The folder is not created: one that appears later is read at the next
    /// start.
    async fn start(&self, runtime: &WeakAgentRuntime) -> Result<(), ExtensionError> {
        let Some(watch) = self.global_watch.lock().take() else {
            return Ok(());
        };
        match crate::slash_reload::watch_global_commands(
            runtime.clone(),
            self.provider.slash.registry.clone(),
            watch.dir.clone(),
            watch.rebuild,
        )
        .await
        {
            Ok(guard) => *self.running_watch.lock() = Some(guard),
            Err(error) => log::warn!(
                "Not watching global slash commands in {}: {error}",
                watch.dir.display()
            ),
        }
        Ok(())
    }

    async fn stop(&self) -> Result<(), ExtensionError> {
        self.running_watch.lock().take();
        Ok(())
    }
}
