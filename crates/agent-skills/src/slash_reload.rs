//! Reading slash command files again while sessions are open.
//!
//! A session watches the workspace index of its project root for changes to
//! `<root>/.qmt/commands/*.md`; the agent watches the global command folder.
//! A matching change rebuilds the affected registries: the session's next
//! prompt expands from the new files, and the session's clients get a fresh
//! command list as an ephemeral [`AgentEventKind::SlashCommandsChanged`].
//!
//! The state of a session (its registry, the project root it came from, its
//! watch and the list its clients last heard of) is skills' entry in the
//! runtime's per-session map (design D7); the watch ends with the runtime.

use crate::slash_commands::SlashCommandRegistry;
use querymt_agent_core::protocol::AvailableCommand;
use querymt_agent_core::slash::builtin::Builtin;
use querymt_agent_index::{FileChangeKind, FileChangeSet};
use querymt_agent_kernel::extension::{SessionEmitter, SessionToolsCx};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use tokio::sync::broadcast::error::RecvError;

/// Aborts the task it owns when dropped, so a watcher ends with its owner.
pub(crate) struct AbortOnDrop(pub(crate) tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Whether `changes` touches a command file or its directory below `watch_root`.
fn touches_commands(changes: &FileChangeSet, commands_dir: &Path, watch_root: &Path) -> bool {
    let touches = |path: &Path| {
        let is_command =
            path.starts_with(commands_dir) && path.extension().is_some_and(|ext| ext == "md");
        // A new or moved subtree can arrive before the recursive watcher sees its files.
        let is_command_dir =
            path != watch_root && path.starts_with(watch_root) && commands_dir.starts_with(path);
        is_command || is_command_dir
    };
    changes.changes.iter().any(|change| {
        touches(&change.path)
            || matches!(&change.kind, FileChangeKind::Renamed { from } if touches(from))
    })
}

/// What the agent keeps for slash commands: the agent-level registry, which
/// sessions without a registry of their own follow, and the discovery
/// configuration, retained so sessions can resolve prompt sources from their
/// own project root.
pub(crate) struct SlashCore {
    /// Replaceable and shared, so a reload of the global command folder
    /// reaches every session.
    pub(crate) registry: Arc<arc_swap::ArcSwap<SlashCommandRegistry>>,
    pub(crate) config: Option<querymt_agent_config::config::SlashCommandsConfig>,
}

impl SlashCore {
    fn enabled_config(&self) -> Option<&querymt_agent_config::config::SlashCommandsConfig> {
        self.config.as_ref().filter(|config| config.enabled)
    }
}

/// A session's slash state: skills' entry in the runtime's per-session map.
pub(crate) struct SlashSession {
    /// Resolved from the session's project root (the managed checkout, else
    /// the Git root of its cwd, else the cwd itself) when the session
    /// opened. `None` when the session has no cwd or command discovery is
    /// off; such a session follows the agent-level registry. Replaceable: a
    /// changed command file swaps it; a turn loads it once.
    pub(crate) registry: arc_swap::ArcSwapOption<SlashCommandRegistry>,
    /// The project root `registry` was resolved from; what a reload rebuilds
    /// and watches.
    project_root: Option<PathBuf>,
    /// The task watching `project_root`; it ends with the runtime.
    watch: parking_lot::Mutex<Option<AbortOnDrop>>,
    /// The command list the session's clients last heard of. A reload
    /// announces only a different list. Never held across `.await`.
    announced: parking_lot::Mutex<serde_json::Value>,
}

/// The user commands of `registry`, never a reserved built-in name.
pub(crate) fn user_commands(registry: &SlashCommandRegistry) -> Vec<AvailableCommand> {
    let mut commands =
        crate::slash_commands::acp::registry_to_acp_update(registry).available_commands;
    commands.retain(|cmd| !Builtin::is_reserved(cmd.name.trim_start_matches('/')));
    commands
}

fn as_value(commands: &[AvailableCommand]) -> serde_json::Value {
    serde_json::to_value(commands).unwrap_or_default()
}

#[expect(
    clippy::multiple_inherent_impl,
    reason = "baseline debt; split, do not copy"
)]
impl SlashCore {
    /// The registry the session of `cx` expands with, and so advertises:
    /// the one resolved from its project root, else the agent-level one. A
    /// context without a runtime (an idle session) resolves from the
    /// working directory it names, by the rule `opened` uses.
    pub(crate) fn effective(&self, cx: &SessionToolsCx<'_>) -> Arc<SlashCommandRegistry> {
        if let Some(session) = cx.ext::<SlashSession>() {
            return session
                .registry
                .load_full()
                .unwrap_or_else(|| self.registry.load_full());
        }
        if !cx.is_live()
            && let (Some(config), Some(cwd)) = (self.enabled_config(), cx.cwd())
        {
            return Arc::new(SlashCommandRegistry::registry_for_session_cwd(config, cwd));
        }
        self.registry.load_full()
    }

    /// Resolve the session's commands, record what its clients know and
    /// watch its project root.
    pub(crate) fn open(self: &Arc<Self>, cx: &SessionToolsCx<'_>) {
        let (root, registry) = match (self.enabled_config(), cx.cwd()) {
            (Some(config), Some(cwd)) => {
                let (root, registry) =
                    SlashCommandRegistry::registry_with_root_for_session_cwd(config, cwd);
                (Some(root), Some(Arc::new(registry)))
            }
            _ => (None, None),
        };
        let effective = registry
            .clone()
            .unwrap_or_else(|| self.registry.load_full());
        let announced = as_value(&user_commands(&effective));
        let session = cx.ext_or_insert_with(|| SlashSession {
            registry: arc_swap::ArcSwapOption::new(registry),
            project_root: root.clone(),
            watch: parking_lot::Mutex::new(None),
            announced: parking_lot::Mutex::new(announced),
        });
        let Some(root) = root else {
            return;
        };
        // Command files of the project root are read again when they change;
        // the watcher ends with the runtime.
        let task = tokio::spawn(watch_session(
            self.clone(),
            Arc::downgrade(&session),
            cx.emitter(),
            cx.workspace_manager(),
            root,
        ));
        *session.watch.lock() = Some(AbortOnDrop(task));
    }

    /// Rebuild a session's commands and announce them when the list changed.
    ///
    /// A session with a project root rebuilds its own registry from that root
    /// and stores it (so an edited template is used by the next prompt even
    /// when the list is unchanged). A session without one follows the
    /// agent-level registry. The event is sent only when the advertised list
    /// differs from the one the session's clients last heard of.
    pub(crate) async fn reload(&self, session: &SlashSession, emitter: &SessionEmitter) {
        let after = match (session.project_root.clone(), self.enabled_config().cloned()) {
            (Some(root), Some(config)) => {
                let rebuilt = tokio::task::spawn_blocking(move || {
                    SlashCommandRegistry::registry_for_workspace(&config, &root)
                })
                .await;
                let Ok(rebuilt) = rebuilt else {
                    return;
                };
                let rebuilt = Arc::new(rebuilt);
                session.registry.store(Some(rebuilt.clone()));
                rebuilt
            }
            _ => self.registry.load_full(),
        };
        let commands = user_commands(&after);
        {
            let mut announced = session.announced.lock();
            let value = as_value(&commands);
            if *announced == value {
                return;
            }
            *announced = value;
        }
        emitter.commands_changed(commands);
    }
}

async fn watch_session(
    core: Arc<SlashCore>,
    session: Weak<SlashSession>,
    emitter: SessionEmitter,
    workspace_manager: kameo::actor::ActorRef<querymt_agent_index::WorkspaceIndexManagerActor>,
    root: PathBuf,
) {
    // The index reports canonical paths, so it is keyed and filtered by the
    // canonical root.
    let Ok(watch_root) = std::fs::canonicalize(&root) else {
        return;
    };
    let handle = match querymt_agent_index::get_or_create_workspace_with_timeout(
        &workspace_manager,
        watch_root,
    )
    .await
    {
        Ok(handle) => handle,
        Err(error) => {
            log::warn!("slash commands: cannot watch {}: {error}", root.display());
            return;
        }
    };
    let watcher = &handle.file_watcher;
    let watch_root = watcher.root();
    let commands_dir = watch_root.join(".qmt/commands");
    let mut changes = watcher.subscribe_changes();

    loop {
        let Some(session) = session.upgrade() else {
            return;
        };
        // Also catch changes made before subscribing, without bypassing the
        // watcher's ignore rules. Ignored project folders are read on open.
        if watcher.tracks_path(&commands_dir, true) {
            core.reload(&session, &emitter).await;
        }
        drop(session);

        loop {
            match changes.recv().await {
                Ok(set) if !touches_commands(&set, &commands_dir, watch_root) => continue,
                // A lagged receiver lost changes, which may include ours.
                Ok(_) | Err(RecvError::Lagged(_)) => break,
                Err(RecvError::Closed) => return,
            }
        }
    }
}

/// Watch the global command folder until the returned guard is dropped: a
/// matching change replaces the agent-level registry with `rebuild()`'s
/// result and reloads every live local session of `handle`.
///
/// The folder must exist: it is not created, and one created later is read
/// at the next start.
pub(crate) async fn watch_global_commands<F>(
    handle: Weak<querymt_agent_kernel::agent::handle::AgentRuntime>,
    registry: Arc<arc_swap::ArcSwap<SlashCommandRegistry>>,
    dir: PathBuf,
    rebuild: F,
) -> Result<AbortOnDrop, querymt_agent_index::FileIndexError>
where
    F: Fn() -> SlashCommandRegistry + Send + Sync + 'static,
{
    // Gitignore rules belong to repositories, not to the global folder.
    let config = querymt_agent_index::FileIndexConfig {
        respect_gitignore: false,
        ignore_patterns: Vec::new(),
        ..Default::default()
    };
    let dir = std::fs::canonicalize(&dir).unwrap_or(dir);
    let watcher = querymt_agent_index::FileIndexWatcher::with_config(dir, config).await?;
    let mut changes = watcher.subscribe_changes();
    let commands_dir = watcher.root().clone();
    let task = tokio::spawn(async move {
        // Keeps the watcher alive as long as this task runs.
        let _watcher = watcher;
        let rebuild = Arc::new(rebuild);
        loop {
            match changes.recv().await {
                Ok(set) if !touches_commands(&set, &commands_dir, &commands_dir) => continue,
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return,
            }
            let Some(handle) = handle.upgrade() else {
                return;
            };
            let rebuild = rebuild.clone();
            let Ok(rebuilt) = tokio::task::spawn_blocking(move || rebuild()).await else {
                continue;
            };
            registry.store(Arc::new(rebuilt));
            handle.reload_slash_commands().await;
        }
    });
    Ok(AbortOnDrop(task))
}

#[cfg(test)]
mod tests {
    use super::*;
    use querymt_agent_index::file_index::FileChange;

    fn change(path: &str, kind: FileChangeKind) -> FileChange {
        FileChange {
            path: PathBuf::from(path),
            kind,
            is_dir: false,
        }
    }

    fn set(changes: Vec<FileChange>) -> FileChangeSet {
        FileChangeSet {
            changes,
            timestamp: 0,
        }
    }

    #[test]
    fn only_markdown_files_in_the_commands_folder_count() {
        let dir = Path::new("/p/.qmt/commands");
        let hit = |path: &str| {
            touches_commands(
                &set(vec![change(path, FileChangeKind::Modified)]),
                dir,
                Path::new("/p"),
            )
        };
        assert!(hit("/p/.qmt/commands/explain.md"));
        assert!(hit("/p/.qmt/commands/sub/nested.md"));
        assert!(!hit("/p/.qmt/commands/notes.txt"));
        assert!(!hit("/p/.qmt/other/explain.md"));
        assert!(!hit("/p/src/main.rs"));
    }

    #[test]
    fn a_command_directory_can_arrive_without_child_events() {
        let root = Path::new("/p");
        let dir = root.join(".qmt/commands");
        let changes = set(vec![FileChange {
            is_dir: true,
            ..change("/p/.qmt", FileChangeKind::Created)
        }]);
        assert!(touches_commands(&changes, &dir, root));
    }

    #[test]
    fn a_rename_out_of_the_commands_folder_counts() {
        let renamed = FileChangeKind::Renamed {
            from: PathBuf::from("/p/.qmt/commands/old.md"),
        };
        assert!(touches_commands(
            &set(vec![change("/p/elsewhere/old.md", renamed)]),
            Path::new("/p/.qmt/commands"),
            Path::new("/p"),
        ));
    }
}
