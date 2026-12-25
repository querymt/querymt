use super::*;

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Persisted {
    pub(super) configs: Vec<AgentConfig>,
    #[serde(default)]
    pub(super) prefs: Prefs,
    /// Saved MCP servers: names, transport, command, URL host and the names of
    /// variables and headers. Never a secret value (see `mcp_secrets`).
    #[serde(default)]
    pub(super) mcp_servers: Vec<mcp_servers::SavedMcpServer>,
    /// agent id → session id → ids of the saved servers attached to it.
    #[serde(default)]
    pub(super) session_mcp: HashMap<String, HashMap<String, Vec<String>>>,
}

#[cfg(not(target_family = "wasm"))]
pub(crate) fn state_path() -> Option<std::path::PathBuf> {
    Some(dirs::config_dir()?.join("querymt-gpui").join("state.json"))
}

pub(super) fn load_persisted() -> Option<Persisted> {
    #[cfg(not(target_family = "wasm"))]
    let text = std::fs::read_to_string(state_path()?).ok()?;
    #[cfg(target_family = "wasm")]
    let text = web_sys::window()?
        .local_storage()
        .ok()??
        .get_item("querymt-gpui:state")
        .ok()??;
    serde_json::from_str(&text).ok()
}

/// The quick panel settings as saved, read before the app starts (a second
/// instance decides from them whether to forward its request).
#[cfg(not(target_family = "wasm"))]
pub fn persisted_quick_prefs() -> QuickPrefs {
    load_persisted().map(|p| p.prefs.quick).unwrap_or_default()
}

/// The usage data choice as saved, after the upgrade rule, read before the
/// app starts (the exporter is built before the store exists).
#[cfg(not(target_family = "wasm"))]
pub fn persisted_telemetry() -> Option<bool> {
    let loaded = load_persisted();
    let existed = loaded.is_some();
    crate::usage_data::after_load(existed, loaded.and_then(|p| p.prefs.telemetry))
}

pub(super) fn save_persisted(state: Persisted) {
    // Tests must never overwrite the user's state.
    if cfg!(test) {
        return;
    }
    #[cfg(not(target_family = "wasm"))]
    writer::save(state);
    #[cfg(target_family = "wasm")]
    if let Ok(text) = serde_json::to_string_pretty(&state)
        && let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten())
    {
        // Quota or private-mode failures are not actionable here; the next
        // successful save rewrites the whole state.
        let _ = storage.set_item("querymt-gpui:state", &text);
    }
}

/// Wait until every state saved so far is on disk. The app calls it as it
/// quits; a save only queues its state. (The browser's storage is written
/// at once.)
#[cfg(not(target_family = "wasm"))]
pub fn flush_saves() {
    writer::flush();
}

/// Saves on a thread of their own: the UI thread only leaves the state here. It
/// serialized and wrote the whole file itself, from 37 places, one of them
/// reached from a render. Of the states saved while one is written only the
/// newest is written, and not at all when the file already holds it. When the
/// thread is gone (a panic), the caller writes.
#[cfg(not(target_family = "wasm"))]
mod writer {
    use std::path::PathBuf;
    use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
    use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

    use super::{Persisted, state_path};

    enum Job {
        Save,
        Flush(SyncSender<()>),
    }

    pub(super) struct Writer {
        jobs: Sender<Job>,
        file: Arc<StateFile>,
    }

    struct StateFile {
        path: Option<PathBuf>,
        /// The newest state, until it is on disk.
        unsaved: Mutex<Option<Arc<Persisted>>>,
        /// What the file holds. Locked while writing, so an older state never
        /// replaces a newer one.
        written: Mutex<Option<String>>,
    }

    fn writer() -> &'static Writer {
        static WRITER: OnceLock<Writer> = OnceLock::new();
        WRITER.get_or_init(|| Writer::new(state_path()))
    }

    pub(super) fn save(state: Persisted) {
        writer().save(state);
    }

    pub(super) fn flush() {
        writer().flush();
    }

    impl Writer {
        fn new(path: Option<PathBuf>) -> Self {
            let (jobs, queue) = channel();
            let file = Arc::new(StateFile {
                path,
                unsaved: Mutex::default(),
                written: Mutex::default(),
            });
            let shared = file.clone();
            // When it does not start, nobody receives and the saves write.
            let _ = std::thread::Builder::new()
                .name("qmt-state-writer".into())
                .spawn(move || run(&queue, &shared));
            Self { jobs, file }
        }

        fn save(&self, state: Persisted) {
            *lock(&self.file.unsaved) = Some(Arc::new(state));
            if self.jobs.send(Job::Save).is_err() {
                self.file.write();
            }
        }

        fn flush(&self) {
            let (done, wait) = sync_channel(1);
            if self.jobs.send(Job::Flush(done)).is_err() || wait.recv().is_err() {
                self.file.write();
            }
        }
    }

    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn run(jobs: &Receiver<Job>, file: &StateFile) {
        while let Ok(first) = jobs.recv() {
            // Everything queued since: one write serves it.
            let jobs: Vec<Job> = std::iter::once(first).chain(jobs.try_iter()).collect();
            file.write();
            for job in jobs {
                if let Job::Flush(done) = job {
                    let _ = done.send(());
                }
            }
        }
    }

    impl StateFile {
        /// Write the newest state unless the file holds it already. It stays
        /// unsaved when that fails: the next save or flush tries again.
        fn write(&self) {
            let mut written = lock(&self.written);
            let Some(state) = lock(&self.unsaved).clone() else {
                return;
            };
            let Ok(text) = serde_json::to_string_pretty(&*state) else {
                return;
            };
            let Some(path) = &self.path else {
                return;
            };
            if written.as_ref() != Some(&text) {
                // Write a sibling file and rename it over the old one, so a crash or a
                // full disk mid-write never leaves a truncated state file behind.
                let result = (|| -> std::io::Result<()> {
                    if let Some(dir) = path.parent() {
                        std::fs::create_dir_all(dir)?;
                    }
                    let tmp = path.with_extension("json.tmp");
                    std::fs::write(&tmp, &text)?;
                    std::fs::rename(&tmp, path)
                })();
                if let Err(err) = result {
                    eprintln!("querymt-gpui: failed to save {}: {err}", path.display());
                    return;
                }
                *written = Some(text);
            }
            let mut unsaved = lock(&self.unsaved);
            if unsaved
                .as_ref()
                .is_some_and(|newest| Arc::ptr_eq(newest, &state))
            {
                *unsaved = None;
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn state(cwd: &str) -> Persisted {
            let mut state = Persisted::default();
            state.prefs.cwd = cwd.into();
            state
        }

        fn saved(writer: &Writer) -> String {
            let path = writer.file.path.as_ref().expect("a path");
            let text = std::fs::read_to_string(path).expect("a state file");
            serde_json::from_str::<Persisted>(&text)
                .expect("a state")
                .prefs
                .cwd
        }

        #[test]
        fn the_newest_state_is_on_disk_after_a_flush() {
            let dir = tempfile::tempdir().unwrap();
            let writer = Writer::new(Some(dir.path().join("state.json")));
            for n in 0..50 {
                writer.save(state(&n.to_string()));
            }
            writer.flush();
            assert_eq!(saved(&writer), "49");
        }

        #[test]
        fn settings_are_saved_after_the_writer_died() {
            let dir = tempfile::tempdir().unwrap();
            let mut writer = Writer::new(Some(dir.path().join("state.json")));
            let (jobs, queue) = channel();
            writer.jobs = jobs;
            // It dies with this state in its queue: closing the app writes it.
            writer.save(state("queued"));
            std::thread::scope(|scope| {
                scope.spawn(|| writer.flush());
                while !matches!(queue.recv(), Ok(Job::Flush(_))) {}
                drop(queue);
            });
            assert_eq!(saved(&writer), "queued");
            // From now on every change is written at once.
            writer.save(state("later"));
            assert_eq!(saved(&writer), "later");
            writer.flush();
            assert_eq!(saved(&writer), "later");
        }
    }
}

/// Agents to add on first run (or that the environment asks for).
pub(super) fn seed_configs(cx: &App) -> Vec<AgentConfig> {
    let mut seeds = Vec::new();
    #[cfg(not(target_family = "wasm"))]
    {
        let from_arg = cx
            .try_global::<crate::CliArgs>()
            .and_then(|args| args.agent.clone());
        if let Some(address) = from_arg.or_else(|| std::env::var("QMT_AGENT").ok())
            && let Ok((address, secure)) = normalize_address(&address)
        {
            seeds.push(AgentConfig {
                id: format!("ws-{address}"),
                name: address.clone(),
                endpoint: Endpoint::WebSocket { address, secure },
                auto_start: true,
                host_managed: false,
            });
        }
        let exe = std::env::current_exe().ok();
        let path_var = std::env::var_os("PATH");
        seeds.extend(local_qmtcode_seed(
            exe.as_deref(),
            path_var.as_deref(),
            std::env::consts::EXE_SUFFIX,
        ));
    }
    #[cfg(target_family = "wasm")]
    let _ = cx;
    #[cfg(target_family = "wasm")]
    if let Some(location) = web_sys::window().map(|w| w.location()) {
        // `?agent=host:port` points the page at a specific server; otherwise
        // the server serving this page is the agent (embedded mode).
        let query = location.search().unwrap_or_default();
        let requested = query
            .trim_start_matches('?')
            .split('&')
            .find_map(|kv| kv.strip_prefix("agent="))
            .map(|v| {
                js_sys::decode_uri_component(v)
                    .ok()
                    .and_then(|s| s.as_string())
                    .unwrap_or(v.into())
            });
        let protocol = location.protocol().unwrap_or_default();
        let (address, secure, host_managed) = match requested {
            Some(addr) => match normalize_address(&addr) {
                Ok((a, s)) => (Some(a), s, false),
                Err(_) => (None, false, false),
            },
            None if protocol == "http:" || protocol == "https:" => {
                (location.host().ok(), protocol == "https:", true)
            }
            None => (None, false, false),
        };
        if let Some(address) = address {
            seeds.push(AgentConfig {
                id: format!("ws-{address}"),
                name: if host_managed {
                    "This server".into()
                } else {
                    address.clone()
                },
                endpoint: Endpoint::WebSocket { address, secure },
                auto_start: true,
                host_managed,
            });
        }
    }
    seeds
}

/// Id of the seeded agent that runs the bundled (or PATH) qmtcode.
#[cfg(not(target_family = "wasm"))]
pub(super) const LOCAL_QMTCODE_ID: &str = "local-qmtcode";

/// "Local qmtcode", when a bundled copy exists or qmtcode is on PATH.
#[cfg(not(target_family = "wasm"))]
pub(super) fn local_qmtcode_seed(
    exe: Option<&std::path::Path>,
    path_var: Option<&std::ffi::OsStr>,
    exe_suffix: &str,
) -> Option<AgentConfig> {
    crate::local_agent::available_with_suffix(exe, path_var, exe_suffix).then(|| AgentConfig {
        id: LOCAL_QMTCODE_ID.into(),
        name: "Local qmtcode".into(),
        endpoint: Endpoint::Process {
            command: "qmtcode --acp".into(),
        },
        auto_start: true,
        host_managed: false,
    })
}

/// The agents, preferences and first-run flag a start begins with: the saved
/// state (if any) plus the seeds that are neither already present nor
/// dismissed.
pub(super) fn startup_state(
    loaded: Option<Persisted>,
    seeds: Vec<AgentConfig>,
) -> (Vec<AgentConfig>, Prefs, bool) {
    // No saved state: a fresh install, decided before anything is saved.
    // State saved before setup existed is an existing user: setup is done.
    let first_run = loaded.is_none();
    let mut persisted = loaded.unwrap_or_default();
    if !first_run && !persisted.prefs.onboarding.done() {
        persisted.prefs.onboarding = setup::Onboarding {
            version: setup::ONBOARDING_VERSION,
            completed_at: Some(crate::util::rfc3339_now()),
            skipped_at: None,
        };
    }
    // A state saved before the usage data choice existed is an existing user:
    // on, as the default says. A fresh install stays undecided.
    persisted.prefs.telemetry =
        crate::usage_data::after_load(!first_run, persisted.prefs.telemetry);
    // Before themes existed `orange` was what the Accent row saved while it
    // showed the default selected, not a choice: it is the theme's accent now.
    if persisted.prefs.appearance_version < AppearanceVersion::CURRENT {
        if persisted.prefs.accent == "orange" {
            persisted.prefs.accent.clear();
        }
        persisted.prefs.appearance_version = AppearanceVersion::CURRENT;
    }
    let mut configs = persisted.configs;
    for seed in seeds {
        if persisted.prefs.dismissed_seeds.contains(&seed.id) {
            continue;
        }
        if !configs
            .iter()
            .any(|c| c.id == seed.id || same_endpoint(&c.endpoint, &seed.endpoint))
        {
            configs.insert(0, seed);
        }
    }
    (configs, persisted.prefs, first_run)
}

impl AgentsStore {
    /// What `state.json` holds.
    pub(super) fn persisted(&self) -> Persisted {
        Persisted {
            configs: self.configs.clone(),
            prefs: self.prefs.clone(),
            mcp_servers: self.mcp.saved().to_vec(),
            session_mcp: self.mcp.attached_map().clone(),
        }
    }

    /// Forget everything this app stores (agent configurations, saved MCP
    /// servers with their secrets, preferences and the panic log) and start
    /// over like a fresh install. Sessions on the agents, provider sign-ins and
    /// project files are not touched.
    pub fn reset_app_data(&mut self, cx: &mut Context<Self>) {
        self.reset_with_seeds(seed_configs(cx), cx);
    }

    /// [`Self::reset_app_data`] over the given seeds. The preferences are
    /// replaced, so earlier dismissals no longer hide a seed.
    pub(super) fn reset_with_seeds(&mut self, seeds: Vec<AgentConfig>, cx: &mut Context<Self>) {
        let ids: Vec<String> = self.runtime.keys().cloned().collect();
        for id in &ids {
            self.disconnect(id, cx);
        }
        self.runtime.clear();
        self.requests.clear();
        self.open_sessions = OpenSessions::default();
        self.launch = LaunchState::default();
        self.prefs = Prefs::default();
        // Back to not asked yet: nothing is reported until the setup page.
        #[cfg(not(target_family = "wasm"))]
        crate::telemetry::set_user_choice(false);
        // The channel is back to the build's: an offer found (or a check
        // started) under the old one no longer applies.
        #[cfg(not(target_family = "wasm"))]
        self.updates.invalidate();
        self.configs = seeds;
        self.forget_mcp_servers(cx);
        #[cfg(not(target_family = "wasm"))]
        crate::panics::delete_log();
        // Starts over like a fresh install, setup included.
        self.first_run = true;
        self.save();
        let auto: Vec<String> = self
            .configs
            .iter()
            .filter(|c| c.auto_start)
            .map(|c| c.id.clone())
            .collect();
        #[cfg(not(target_family = "wasm"))]
        self.forget_install_marks();
        for id in auto {
            // The process of the agent before the reset may still be exiting:
            // the new one starts when it is gone.
            #[cfg(not(target_family = "wasm"))]
            if self.still_exiting(&id) {
                self.connect_after_exit(&id, cx);
                continue;
            }
            self.connect(&id, cx);
        }
        cx.notify();
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod seed_tests {
    use super::*;
    use std::ffi::OsString;
    use std::path::PathBuf;

    /// A temp dir with an app executable directory and a PATH directory.
    struct Env {
        root: tempfile::TempDir,
    }

    impl Env {
        fn new() -> Self {
            Self {
                root: tempfile::tempdir().unwrap(),
            }
        }

        fn touch(&self, rel: &str) {
            let path = self.root.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"").unwrap();
        }

        fn exe(&self) -> PathBuf {
            self.root.path().join("app").join("querymt-gpui")
        }

        fn path_var(&self) -> OsString {
            std::env::join_paths([self.root.path().join("bin")]).unwrap()
        }

        fn seed(&self, suffix: &str) -> Option<AgentConfig> {
            local_qmtcode_seed(Some(&self.exe()), Some(&self.path_var()), suffix)
        }
    }

    const SUFFIX: &str = std::env::consts::EXE_SUFFIX;

    fn ws_seed() -> AgentConfig {
        AgentConfig {
            id: "ws-host:1234".into(),
            name: "host:1234".into(),
            endpoint: Endpoint::WebSocket {
                address: "host:1234".into(),
                secure: false,
            },
            auto_start: true,
            host_managed: false,
        }
    }

    fn local_seed() -> AgentConfig {
        AgentConfig {
            id: LOCAL_QMTCODE_ID.into(),
            name: "Local qmtcode".into(),
            endpoint: Endpoint::Process {
                command: "qmtcode --acp".into(),
            },
            auto_start: false,
            host_managed: false,
        }
    }

    fn ids(configs: &[AgentConfig]) -> Vec<&str> {
        configs.iter().map(|c| c.id.as_str()).collect()
    }

    /// The app is renamed "QueryMT Desktop", but its state stays where the
    /// earlier builds wrote it: nothing in the path follows the bundle name
    /// or identifier.
    #[test]
    fn user_state_survives_the_rename() {
        let path = state_path().expect("a config directory");
        assert!(
            path.ends_with(std::path::Path::new("querymt-gpui").join("state.json")),
            "{}",
            path.display()
        );
    }

    #[test]
    fn bundled_qmtcode_seeds_the_local_agent() {
        let env = Env::new();
        env.touch(&format!("app/qmtcode{SUFFIX}"));
        let seed = env.seed(SUFFIX).expect("seeded");
        assert_eq!(seed.id, "local-qmtcode");
        assert_eq!(seed.name, "Local qmtcode");
        assert_eq!(
            seed.endpoint,
            Endpoint::Process {
                command: "qmtcode --acp".into()
            }
        );
        assert!(seed.auto_start);
        let (configs, ..) = startup_state(None, vec![seed]);
        assert_eq!(ids(&configs), ["local-qmtcode"]);
    }

    /// Mesh is a word in the local agent's command line: the same agent with
    /// mesh on must not be seeded a second time, whatever its id.
    #[test]
    fn the_local_agent_with_mesh_on_is_not_seeded_again() {
        let saved = |id: &str| Persisted {
            configs: vec![AgentConfig {
                id: id.into(),
                endpoint: Endpoint::Process {
                    command: "qmtcode --acp --mesh".into(),
                },
                ..local_seed()
            }],
            ..Default::default()
        };
        let (configs, ..) = startup_state(Some(saved("qmtcode-1700000000000")), vec![local_seed()]);
        assert_eq!(ids(&configs), ["qmtcode-1700000000000"]);
        // The seeded agent itself keeps its id when mesh is turned on.
        let (configs, ..) = startup_state(Some(saved(LOCAL_QMTCODE_ID)), vec![local_seed()]);
        assert_eq!(ids(&configs), [LOCAL_QMTCODE_ID]);
    }

    #[test]
    fn windows_path_qmtcode_seeds_the_local_agent() {
        let env = Env::new();
        // A suffix-less file is not a Windows executable.
        env.touch("bin/qmtcode");
        assert!(env.seed(".exe").is_none());
        env.touch("bin/qmtcode.exe");
        assert_eq!(env.seed(".exe").unwrap().id, "local-qmtcode");
    }

    #[test]
    fn nothing_to_seed_without_qmtcode() {
        let env = Env::new();
        assert!(env.seed(SUFFIX).is_none());
        let (configs, ..) = startup_state(None, Vec::new());
        assert!(configs.is_empty());
    }

    #[test]
    fn existing_installs_gain_the_local_agent() {
        let saved = Persisted {
            configs: vec![ws_seed()],
            prefs: Prefs::default(),
            ..Default::default()
        };
        let (configs, prefs, first_run) = startup_state(Some(saved), vec![local_seed()]);
        assert_eq!(ids(&configs), ["local-qmtcode", "ws-host:1234"]);
        assert!(!first_run);
        assert!(prefs.dismissed_seeds.is_empty());
    }

    #[test]
    fn older_state_files_load_without_dismissals() {
        // Written before dismissals existed.
        let text = r#"{"configs":[],"prefs":{"dark":true}}"#;
        let saved: Persisted = serde_json::from_str(text).unwrap();
        assert!(saved.prefs.dismissed_seeds.is_empty());
        let (configs, ..) = startup_state(Some(saved), vec![local_seed()]);
        assert_eq!(ids(&configs), ["local-qmtcode"], "nothing is dismissed");
    }

    fn load(text: &str) -> Persisted {
        serde_json::from_str(text).expect("state loads")
    }

    /// The preferences the next start would read after `prefs` was saved.
    fn reload(prefs: &Prefs) -> Prefs {
        let text = serde_json::to_string(&Persisted {
            configs: Vec::new(),
            prefs: prefs.clone(),
            ..Default::default()
        })
        .expect("state saves");
        startup_state(Some(load(&text)), Vec::new()).1
    }

    #[test]
    fn older_preferences_load_without_theme_keys() {
        let saved = load(r#"{"configs":[],"prefs":{"dark":false,"cwd":"/w","accent":"blue"}}"#);
        assert_eq!(saved.prefs.dark, Some(false));
        assert_eq!(saved.prefs.cwd, "/w");
        assert_eq!(saved.prefs.theme_id(true), crate::theme::ThemeId::QMT_DARK);
        assert_eq!(
            saved.prefs.theme_id(false),
            crate::theme::ThemeId::QMT_LIGHT
        );
        let (_, prefs, _) = startup_state(Some(saved), Vec::new());
        assert_eq!(prefs.accent, "blue", "a non-orange accent is kept");
        assert_eq!(prefs.accent_choice().id(), "blue");
    }

    #[test]
    fn font_preferences_default_to_none_and_roundtrip() {
        let saved = load(r#"{"configs":[],"prefs":{"dark":true}}"#);
        assert_eq!(saved.prefs.fonts(), crate::theme::FontPrefs::default());
        let prefs = Prefs {
            ui_font_family: Some("Inter".into()),
            ui_font_size: Some(17.5),
            mono_font_family: Some("JetBrains Mono".into()),
            mono_font_size: Some(14.),
            ..Prefs::default()
        };
        let back = reload(&prefs);
        assert_eq!(back.ui_font_family.as_deref(), Some("Inter"));
        assert_eq!(back.ui_font_size, Some(17.5));
        assert_eq!(back.mono_font_family.as_deref(), Some("JetBrains Mono"));
        assert_eq!(back.mono_font_size, Some(14.));
        assert_eq!(back.fonts(), prefs.fonts());
        // Unset stays unset (`None` is written as null).
        assert_eq!(
            reload(&Prefs::default()).fonts(),
            crate::theme::FontPrefs::default()
        );
    }

    #[test]
    fn malformed_font_preferences_read_as_unset_and_keep_the_rest() {
        let saved = load(
            r#"{"configs":[],"prefs":{"cwd":"/w","accent":"blue",
                "ui_font_family":42,"ui_font_size":"big",
                "mono_font_family":["x"],"mono_font_size":{"a":1}}}"#,
        );
        assert_eq!(saved.prefs.fonts(), crate::theme::FontPrefs::default());
        assert_eq!(saved.prefs.cwd, "/w");
        assert_eq!(saved.prefs.accent, "blue");
        // Blank names and null are unset too; numbers of any form read.
        let saved = load(
            r#"{"configs":[],"prefs":{"ui_font_family":"  ","ui_font_size":null,
                "mono_font_family":null,"mono_font_size":13}}"#,
        );
        assert_eq!(saved.prefs.ui_font_family, None);
        assert_eq!(saved.prefs.ui_font_size, None);
        assert_eq!(saved.prefs.mono_font_family, None);
        assert_eq!(saved.prefs.mono_font_size, Some(13.));
        // Reset app data clears the choices.
        assert_eq!(Prefs::default().fonts(), crate::theme::FontPrefs::default());
    }

    #[test]
    fn legacy_orange_accent_becomes_the_theme_accent() {
        let saved = load(r#"{"configs":[],"prefs":{"accent":"orange"}}"#);
        assert_eq!(saved.prefs.appearance_version, AppearanceVersion::legacy());
        let (_, prefs, _) = startup_state(Some(saved), Vec::new());
        assert_eq!(prefs.accent, "");
        assert_eq!(prefs.appearance_version, AppearanceVersion::CURRENT);
        assert_eq!(prefs.accent_choice(), crate::theme::Accent::Theme);
    }

    #[test]
    fn orange_picked_after_the_upgrade_is_kept() {
        let (_, mut prefs, _) = startup_state(None, Vec::new());
        prefs.accent = "orange".into();
        assert_eq!(reload(&prefs).accent, "orange");
        assert_eq!(reload(&reload(&prefs)).accent, "orange");
    }

    #[gpui_kit::test]
    fn orange_survives_reset_app_data(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let store = cx.new(|_| {
            let mut store = automations::schedule_ui_fixture();
            store.prefs.accent = "teal".into();
            store
        });
        cx.update(|cx| store.update(cx, |s, cx| s.reset_with_seeds(vec![local_seed()], cx)));
        let prefs = cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.update_prefs(|p| p.accent = "orange".into(), cx);
                s.prefs.clone()
            })
        });
        assert_eq!(prefs.appearance_version, AppearanceVersion::CURRENT);
        assert_eq!(reload(&prefs).accent, "orange");
    }

    #[test]
    fn invalid_version_does_not_rewrite_the_accent() {
        let saved =
            load(r#"{"configs":[],"prefs":{"accent":"orange","appearance_version":"two"}}"#);
        let (_, prefs, _) = startup_state(Some(saved), Vec::new());
        assert_eq!(prefs.accent, "orange");
        assert_eq!(prefs.appearance_version, AppearanceVersion::CURRENT);
    }

    #[test]
    fn a_fresh_install_has_not_chosen_usage_data_yet() {
        let (_, prefs, first_run) = startup_state(None, Vec::new());
        assert!(first_run);
        assert_eq!(prefs.telemetry, None, "nothing is shared before the page");
    }

    #[test]
    fn state_from_before_the_usage_data_choice_is_on() {
        let saved = load(r#"{"configs":[],"prefs":{}}"#);
        let (_, prefs, first_run) = startup_state(Some(saved), Vec::new());
        assert!(!first_run);
        assert_eq!(prefs.telemetry, Some(true));
    }

    #[test]
    fn a_saved_usage_data_choice_is_kept() {
        for choice in [true, false] {
            let saved = load(&format!(
                r#"{{"configs":[],"prefs":{{"telemetry":{choice}}}}}"#
            ));
            let (_, prefs, _) = startup_state(Some(saved), Vec::new());
            assert_eq!(prefs.telemetry, Some(choice));
        }
    }

    #[test]
    fn fresh_install_is_current() {
        let (_, prefs, first_run) = startup_state(None, Vec::new());
        assert!(first_run);
        assert_eq!(prefs.appearance_version, AppearanceVersion::CURRENT);
        assert_eq!(prefs.accent, "");
    }

    #[test]
    fn non_string_theme_value_is_unset() {
        let text = serde_json::json!({
            "configs": [local_seed()],
            "prefs": { "theme_light": 7, "theme_dark": "tokyo-night", "cwd": "/w" },
        })
        .to_string();
        let saved = load(&text);
        assert_eq!(saved.prefs.theme_light, "");
        assert_eq!(saved.prefs.theme_dark, "tokyo-night");
        assert_eq!(saved.prefs.cwd, "/w");
        assert_eq!(saved.configs.len(), 1, "agents still load");
    }

    #[test]
    fn unknown_theme_id_is_kept() {
        let saved = load(
            r#"{"configs":[],"prefs":{"theme_dark":"removed-theme","theme_light":"tokyo-night"}}"#,
        );
        let (_, prefs, _) = startup_state(Some(saved), Vec::new());
        // Resolved to the built-in themes, saved as it was.
        assert_eq!(prefs.theme_id(true), crate::theme::ThemeId::QMT_DARK);
        assert_eq!(prefs.theme_id(false), crate::theme::ThemeId::QMT_LIGHT);
        let again = reload(&prefs);
        assert_eq!(again.theme_dark, "removed-theme");
        assert_eq!(again.theme_light, "tokyo-night");
    }

    #[gpui_kit::test]
    fn deleted_local_agent_does_not_return(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let store = cx.new(|_| {
            let mut store = automations::schedule_ui_fixture();
            store.configs = vec![local_seed()];
            store
        });
        cx.update(|cx| store.update(cx, |s, cx| s.delete_config(LOCAL_QMTCODE_ID, cx)));
        // What the next start reads back.
        let saved = cx.update(|cx| {
            let s = store.read(cx);
            Persisted {
                configs: s.configs.clone(),
                prefs: s.prefs.clone(),
                ..Default::default()
            }
        });
        assert_eq!(saved.prefs.dismissed_seeds, ["local-qmtcode"]);
        let json = serde_json::to_string(&saved).unwrap();
        let reloaded: Persisted = serde_json::from_str(&json).unwrap();
        let (configs, ..) = startup_state(Some(reloaded), vec![local_seed()]);
        assert!(
            ids(&configs).is_empty(),
            "still deleted: {:?}",
            ids(&configs)
        );
    }

    #[gpui_kit::test]
    fn reset_app_data_restores_the_local_agent(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let store = cx.new(|_| {
            let mut store = automations::schedule_ui_fixture();
            store.configs = Vec::new();
            store.prefs.dismissed_seeds = vec!["local-qmtcode".into()];
            store.prefs.telemetry = Some(true);
            store
        });
        cx.update(|cx| store.update(cx, |s, cx| s.reset_with_seeds(vec![local_seed()], cx)));
        cx.update(|cx| {
            let s = store.read(cx);
            // Starts over like a fresh install: asked about usage data again.
            assert_eq!(s.prefs.telemetry, None);
            assert!(s.prefs.dismissed_seeds.is_empty());
            assert_eq!(ids(&s.configs), ["local-qmtcode"]);
        });
    }

    /// The panic log can hold parts of a chat. A second reset finds no file.
    #[gpui_kit::test]
    fn reset_app_data_deletes_the_panic_log(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("panic.log");
        std::fs::write(&log, "a chat text").unwrap();
        crate::panics::use_log_for_test(log.clone());
        let store = cx.new(|_| automations::schedule_ui_fixture());
        for _ in 0..2 {
            cx.update(|cx| store.update(cx, |s, cx| s.reset_with_seeds(Vec::new(), cx)));
            assert!(!log.exists());
        }
    }

    #[gpui_kit::test]
    fn requested_agent_returns_after_deletion(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        let store = cx.new(|_| {
            let mut store = automations::schedule_ui_fixture();
            store.configs = vec![ws_seed()];
            store
        });
        cx.update(|cx| store.update(cx, |s, cx| s.delete_config("ws-host:1234", cx)));
        let saved = cx.update(|cx| {
            let s = store.read(cx);
            assert!(s.configs.is_empty());
            Persisted {
                configs: s.configs.clone(),
                prefs: s.prefs.clone(),
                ..Default::default()
            }
        });
        assert!(saved.prefs.dismissed_seeds.is_empty(), "not dismissible");
        // The next start passes `--agent host:1234` again.
        let (configs, ..) = startup_state(Some(saved), vec![ws_seed()]);
        assert_eq!(ids(&configs), ["ws-host:1234"]);
    }
}
