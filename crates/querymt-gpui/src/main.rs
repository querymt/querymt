//! QueryMT desktop — GPUI prototype.
//!
//! One UI, two targets:
//! - native: `main` (Wayland/X11/macOS/Windows window)
//! - web:    `web::start`, compiled to wasm32 and rendered into a <canvas>.
//!
//! Scope so far: the QueryMT shell, the Start page and the Agents page, wired
//! to real agents over ACP (local `qmtcode --acp` process or a local/remote
//! `qmtcode` WebSocket server).

// The browser starts through wasm-bindgen, not Rust's executable entry point.
#![cfg_attr(target_family = "wasm", no_main)]
// A GUI app on Windows: no console window behind it. Debug builds keep the
// console so `eprintln!` logs stay visible during development.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(not(target_family = "wasm"))]
mod agent_lifetime;
#[cfg(test)]
mod film;
mod highlight;
#[cfg(not(target_family = "wasm"))]
mod local_agent;
mod profile_templates;
#[cfg(not(target_family = "wasm"))]
mod quick;
mod rpc;
mod rpc_log;
mod search;
mod session;
#[cfg(test)]
mod source_budget_tests;
mod store;
mod telemetry;
mod theme;
mod transport;
mod ui;
mod update;
mod usage;
mod usage_data;
mod util;

use std::borrow::Cow;

use gpui_kit::*;

#[cfg(not(target_family = "wasm"))]
#[derive(clap::Parser)]
#[command(name = "querymt-gpui", version = env!("QMT_CLI_VERSION"), about = "QueryMT Desktop")]
struct CliArgs {
    /// Toggle the quick panel, or start with only the panel if enabled.
    #[arg(long)]
    quick: bool,

    /// Add a WebSocket agent (overrides QMT_AGENT).
    #[arg(long, value_name = "ADDRESS")]
    agent: Option<String>,

    /// Open a specific page at startup (overrides QMT_PAGE).
    #[arg(long, value_name = "PAGE")]
    page: Option<String>,

    /// An invite link (`qmt://mesh/join/…`) to open in the Join dialog. The
    /// operating system passes it when a link is opened.
    #[arg(value_name = "LINK")]
    link: Option<String>,
}

#[cfg(not(target_family = "wasm"))]
impl Global for CliArgs {}

#[cfg(not(target_family = "wasm"))]
fn main() {
    use clap::Parser as _;
    let args = CliArgs::parse();
    let quick = args.quick;
    let panel_enabled = store::persist::persisted_quick_prefs().enabled;
    // A link goes to the running instance, whether or not the panel is on;
    // with none running this launch keeps it until its window exists.
    if let Some(link) = &args.link
        && quick::instance::forward(
            &quick::instance::Endpoint::for_user(),
            quick::instance::Command::Join(link.clone()),
        )
    {
        return;
    }
    if panel_enabled {
        let command = if quick {
            quick::instance::Command::Quick
        } else {
            quick::instance::Command::Show
        };
        if quick::instance::forward(&quick::instance::Endpoint::for_user(), command) {
            return;
        }
    }
    telemetry::init(usage_data::persisted_effective());
    let app = gpui_kit::application().with_assets(AppAssets(gpui_kit::assets::AllAssets));
    // macOS hands a link to the running process instead of a second launch.
    app.on_open_urls(|urls| {
        for url in urls.into_iter().filter(|u| u.starts_with("qmt:")) {
            quick::links::submit(url);
        }
    });
    if let Some(link) = args.link.clone() {
        quick::links::submit(link);
    }
    run(app, args, quick && panel_enabled);
}

#[cfg(all(test, not(target_family = "wasm")))]
mod cli_tests {
    use super::CliArgs;
    use clap::{Parser, error::ErrorKind};

    #[test]
    fn parses_desktop_launch_options() {
        let args = CliArgs::try_parse_from([
            "querymt-gpui",
            "--quick",
            "--agent=localhost:3030",
            "--page",
            "sessions",
        ])
        .unwrap();
        assert!(args.quick);
        assert_eq!(args.agent.as_deref(), Some("localhost:3030"));
        assert_eq!(args.page.as_deref(), Some("sessions"));
    }

    #[test]
    fn takes_one_invite_link_as_a_positional_argument() {
        let args = CliArgs::try_parse_from(["querymt-gpui", "qmt://mesh/join/ABCDEFGH"]).unwrap();
        assert_eq!(args.link.as_deref(), Some("qmt://mesh/join/ABCDEFGH"));
        assert!(
            CliArgs::try_parse_from(["querymt-gpui"])
                .unwrap()
                .link
                .is_none()
        );
        // The Windows handler runs `querymt-gpui.exe -- "%1"`: after `--`
        // a link is only ever the link, and a link broken into several
        // words by a stray quote cannot add options such as `--agent`.
        let args =
            CliArgs::try_parse_from(["querymt-gpui", "--", "qmt://mesh/join/ABCDEFGH"]).unwrap();
        assert_eq!(args.link.as_deref(), Some("qmt://mesh/join/ABCDEFGH"));
        assert!(args.agent.is_none());
        assert!(
            CliArgs::try_parse_from(["querymt-gpui", "--", "qmt://x", "--agent", "evil:3030"])
                .is_err()
        );
    }

    #[test]
    fn version_reports_build_revision() {
        for flag in ["--version", "-V"] {
            let Err(error) = CliArgs::try_parse_from(["querymt-gpui", flag]) else {
                panic!("expected a version response for {flag}");
            };
            assert_eq!(error.kind(), ErrorKind::DisplayVersion);
            assert_eq!(
                error.to_string(),
                concat!("querymt-gpui ", env!("QMT_CLI_VERSION"), "\n")
            );
        }
    }
}

gpui_kit::actions!(querymt, [Quit]);

const BRAND_SVG: &[u8] = include_bytes!("../assets/brand/querymt-stencil.svg");
const BRAND_DARK_SVG: &[u8] = include_bytes!("../assets/brand/querymt-stencil-dark.svg");
const BRAND_SMALL_SVG: &[u8] = include_bytes!("../assets/brand/querymt-small.svg");
/// The Model Context Protocol mark (Simple Icons, CC0), for MCP servers.
const MCP_SVG: &[u8] = include_bytes!("../assets/icons/mcp.svg");
/// Where [`AppAssets`] serves [`MCP_SVG`]; `ui::kit::mcp_icon` draws it.
pub const MCP_ICON_PATH: &str = "app/mcp.svg";

/// Provider logos (`providers/<id>.svg`), split from the desktop app's sprite.
macro_rules! provider_icons {
    ($($id:literal),* $(,)?) => {
        const PROVIDER_SVGS: &[(&str, &[u8])] = &[
            $(($id, include_bytes!(concat!("../assets/providers/", $id, ".svg")))),*
        ];
    };
}
provider_icons!(
    "openai",
    "anthropic",
    "google",
    "mistral",
    "groq",
    "xai",
    "deepseek",
    "openrouter",
    "alibaba",
    "moonshot",
    "kimi",
    "zai",
    "codex",
    "ollama",
    "llama-cpp",
    "mistral-rs",
    "izwi",
    "vllm-cpp",
);

/// Asset path of a provider's logo, if we ship one (runtime ids map onto sprite ids).
pub fn provider_icon_path(provider: &str) -> Option<String> {
    let key = provider.trim().to_lowercase();
    let id = match key.as_str() {
        "kimi-code" => "kimi",
        "llama.cpp" | "llama_cpp" => "llama-cpp",
        "mrs" | "mistral.rs" | "mistralrs" => "mistral-rs",
        "z.ai" => "zai",
        "vllm.cpp" => "vllm-cpp",
        other => other,
    };
    PROVIDER_SVGS
        .iter()
        .any(|(k, _)| *k == id)
        .then(|| format!("providers/{id}.svg"))
}

/// Icon assets plus app-specific assets (`brand/*`).
pub struct AppAssets<A: AssetSource>(pub A);

impl<A: AssetSource> AssetSource for AppAssets<A> {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match path {
            "brand/querymt.svg" => return Ok(Some(Cow::Borrowed(BRAND_SVG))),
            "brand/querymt-dark.svg" => return Ok(Some(Cow::Borrowed(BRAND_DARK_SVG))),
            "brand/querymt-small.svg" => return Ok(Some(Cow::Borrowed(BRAND_SMALL_SVG))),
            MCP_ICON_PATH => return Ok(Some(Cow::Borrowed(MCP_SVG))),
            _ => {}
        }
        if let Some(bytes) = ui::kit::boot_mark_asset(path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        if let Some(id) = path
            .strip_prefix("providers/")
            .and_then(|p| p.strip_suffix(".svg"))
            && let Some((_, bytes)) = PROVIDER_SVGS.iter().find(|(k, _)| *k == id)
        {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        self.0.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        self.0.list(path)
    }
}

pub(crate) fn install_fonts(cx: &mut App) {
    const FONTS: &[&[u8]] = &[
        include_bytes!(concat!(env!("OUT_DIR"), "/fonts/IBMPlexSans-Regular.ttf")),
        include_bytes!(concat!(env!("OUT_DIR"), "/fonts/IBMPlexSans-Medium.ttf")),
        include_bytes!(concat!(env!("OUT_DIR"), "/fonts/IBMPlexSans-SemiBold.ttf")),
        include_bytes!(concat!(env!("OUT_DIR"), "/fonts/IBMPlexSans-Bold.ttf")),
        include_bytes!(concat!(env!("OUT_DIR"), "/fonts/IBMPlexMono-Regular.ttf")),
    ];
    cx.text_system()
        .add_fonts(FONTS.iter().map(|f| Cow::Borrowed(*f)).collect())
        .expect("failed to load embedded fonts");
}

/// Shared app bootstrap for every target.
/// `panel_only`: open the quick panel and no main window (`--quick`).
fn run(
    app: Application,
    #[cfg(not(target_family = "wasm"))] args: CliArgs,
    panel_only: bool,
    #[cfg(target_family = "wasm")] clipboard: web_clipboard::BrowserClipboard,
) {
    app.run(move |cx: &mut App| {
        #[cfg(not(target_family = "wasm"))]
        cx.set_global(args);
        // Must run before any gpui-component widget is used.
        gpui_kit::init(cx);
        // IBM Plex is the QueryMT typeface; embed it so both targets match.
        install_fonts(cx);

        let store = cx.new(store::AgentsStore::new);
        #[cfg(target_family = "wasm")]
        let forced = web_sys::window()
            .and_then(|w| w.location().search().ok())
            .and_then(|s| {
                if s.contains("theme=dark") {
                    Some(true)
                } else if s.contains("theme=light") {
                    Some(false)
                } else {
                    None
                }
            });
        #[cfg(not(target_family = "wasm"))]
        let forced: Option<bool> = std::env::var("QMT_THEME").ok().map(|t| t == "dark");
        let dark = forced.or(store.read(cx).prefs().dark).unwrap_or_else(|| {
            matches!(
                cx.window_appearance(),
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            )
        });
        let appearance = store.read(cx).prefs().appearance(dark);
        let fonts = store.read(cx).prefs().fonts();
        theme::apply_with(appearance, &fonts, cx);

        ui::on_size_keys(&store, cx);
        cx.on_action(|_: &Quit, cx| cx.quit());
        #[cfg(not(target_family = "wasm"))]
        cx.on_app_quit(|_| async {
            // Saves are written on their own thread: the last ones land first.
            store::persist::flush_saves();
            // Local agents must not outlive the app (a leftover `qmtcode.exe`
            // also blocks the next Windows update).
            agent_lifetime::kill_all();
            telemetry::shutdown()
        })
        .detach();
        cx.bind_keys([
            KeyBinding::new("ctrl-q", Quit, None),
            KeyBinding::new("cmd-q", Quit, None),
        ]);
        ui::bind_keys(cx);

        #[cfg(target_family = "wasm")]
        {
            let _ = panel_only;
            // Opening is a task (gpui-kit 1.0): the browser console shows a panic.
            cx.spawn(async move |cx| {
                let before = web_clipboard::last_body_child();
                let opening = cx.update(|cx| ui::open_main_window(&store, cx));
                let (window, _) = opening.await.expect("failed to open window");
                cx.update(|cx| {
                    clipboard.install(before, window, cx);
                    cx.activate(true);
                });
            })
            .detach();
        }
        #[cfg(not(target_family = "wasm"))]
        open_at_startup(store, panel_only, cx);
    });
}

/// The native startup: `--quick` installs the host with no main window and
/// shows the panel; otherwise one task awaits the main window before the app
/// is activated and the host installed (design D3). On a refused window the
/// error names it, local agents are killed and the process exits 1 — a panic
/// in a spawned task does not end the process with a status.
#[cfg(not(target_family = "wasm"))]
fn open_at_startup(store: Entity<store::AgentsStore>, panel_only: bool, cx: &mut App) {
    if panel_only {
        let host = quick::QuickHost::install(store, None, cx);
        host.update(cx, |host, cx| host.show(cx));
        return;
    }
    cx.spawn(async move |cx| {
        let opening = cx.update(|cx| ui::open_main_window(&store, cx));
        match opening.await {
            Ok(main) => {
                cx.update(|cx| {
                    cx.activate(true);
                    quick::QuickHost::install(store, Some(main), cx);
                });
            }
            Err(error) => {
                eprintln!("{}", startup_failure(&error));
                store::persist::flush_saves();
                agent_lifetime::kill_all();
                std::process::exit(1);
            }
        }
    })
    .detach();
}

/// The startup error text: it names the main window and carries the error.
#[cfg(not(target_family = "wasm"))]
fn startup_failure(error: &dyn std::fmt::Display) -> String {
    format!("QueryMT Desktop could not open its main window at startup: {error}")
}

/// The icons the web build embeds: the stock wasm loader fetches lazily over
/// HTTP and never redraws, so every icon the app or its widgets draw must be
/// listed. On wasm this is the `WebIcons` asset source; in tests, the names,
/// so `web_icons_cover_the_app` catches an icon used but not listed.
macro_rules! web_icons {
    ($($icon:ident),* $(,)?) => {
        #[cfg(target_family = "wasm")]
        gpui_kit::assets::icon_assets!(WebIcons, [$($icon),*]);
        #[cfg(test)]
        const WEB_ICONS: &[&str] = &[$(stringify!($icon)),*];
    };
}

web_icons!(
    // Every icon the app names (`IconName::…`; a test keeps this in step).
    // Text and fonts settings.
    ALargeSmall,
    Archive,
    Download,
    // Quotes of messages.
    Quote,
    // Diff layout toggle.
    Columns2,
    Rows2,
    // Mesh sharing.
    Boxes,
    CircleOff,
    Hourglass,
    ShieldAlert,
    SquareCheckBig,
    WifiOff,
    ArchiveRestore,
    ArrowDownLeft,
    ArrowDownToLine,
    ArrowLeft,
    ArrowUpRight,
    ArrowUpToLine,
    AudioLines,
    BookmarkPlus,
    Bot,
    Braces,
    Brain,
    Bug,
    CalendarClock,
    Check,
    ChevronDown,
    ChevronLeft,
    ChevronRight,
    ChevronsDown,
    ChevronsDownUp,
    ChevronsUp,
    ChevronsUpDown,
    ChevronUp,
    Circle,
    CircleAlert,
    CircleArrowUp,
    CircleCheck,
    CircleCheckBig,
    CircleDashed,
    CircleDot,
    CircleQuestionMark,
    CircleStop,
    Clock,
    CloudOff,
    Copy,
    Diff,
    Ellipsis,
    EllipsisVertical,
    Eraser,
    ExternalLink,
    Eye,
    FileCode,
    FileCog,
    FilePenLine,
    FileText,
    FingerprintPattern,
    Folder,
    FolderClock,
    FolderOpen,
    FolderPlus,
    FolderSearch,
    FoldVertical,
    Gauge,
    GitBranch,
    GitBranchPlus,
    GitCommitHorizontal,
    GitFork,
    Globe,
    HardDrive,
    Image,
    Inbox,
    Info,
    Keyboard,
    KeyRound,
    LayoutDashboard,
    LayoutGrid,
    Link,
    List,
    ListChecks,
    ListTodo,
    Lock,
    LogIn,
    LogOut,
    MessageCircleQuestionMark,
    MessageSquare,
    MessageSquarePlus,
    MessagesSquare,
    Monitor,
    Moon,
    Navigation,
    Network,
    Palette,
    PanelLeftClose,
    PanelLeftOpen,
    Paperclip,
    Pause,
    Pencil,
    Pin,
    PinOff,
    Play,
    Plug,
    PlugZap,
    Plus,
    Power,
    PowerOff,
    QrCode,
    Redo2,
    RefreshCw,
    RotateCcw,
    Scissors,
    ScrollText,
    Search,
    SearchX,
    SendHorizontal,
    Settings,
    Settings2,
    SlidersHorizontal,
    Sparkles,
    Square,
    SquareSlash,
    SquareTerminal,
    Sun,
    Terminal,
    TextCursor,
    TextWrap,
    Ticket,
    Trash,
    TriangleAlert,
    Type,
    Undo2,
    Video,
    Wand,
    WandSparkles,
    Waypoints,
    WindowClose,
    WindowMaximize,
    WindowMinimize,
    WindowRestore,
    Wrench,
    X,
    Zap,
    // Used internally by gpui-kit / gpui-component widgets.
    ArrowDown,
    ArrowUp,
    Asterisk,
    Ban,
    BookOpen,
    Calendar,
    CaseSensitive,
    CircleX,
    Close,
    EyeOff,
    Github,
    Inspector,
    Loader,
    LoaderCircle,
    Maximize,
    Mic,
    Minimize,
    Minus,
    PanelBottom,
    PanelBottomOpen,
    PanelLeft,
    PanelRight,
    PanelRightClose,
    PanelRightOpen,
    Replace,
    SortAscending,
    SortDescending,
    Star,
    StarFill,
    User,
);

#[cfg(target_family = "wasm")]
mod web_clipboard;
#[cfg(any(target_family = "wasm", test))]
mod clipboard_cut {
    /// A keyboard cut is committed only when the clipboard accepts the selection.
    pub(crate) fn commit<T>(
        target: &mut T,
        copy: impl FnOnce(&mut T) -> bool,
        delete: impl FnOnce(&mut T),
    ) {
        if copy(target) {
            delete(target);
        }
    }

    #[test]
    fn rejected_clipboard_write_keeps_selection() {
        let mut selected = String::from("keep this");
        commit(&mut selected, |_| false, String::clear);
        assert_eq!(selected, "keep this");
    }
}

/// Browser entry point. `wasm-bindgen` calls this when the module loads.
#[cfg(target_family = "wasm")]
mod web {
    use wasm_bindgen::prelude::*;

    #[wasm_bindgen(start)]
    pub fn start() {
        gpui_kit::platform::web_init();
        let (app, clipboard) = super::web_clipboard::application();
        super::run(
            app.with_assets(super::AppAssets(super::WebIcons)),
            false,
            clipboard,
        );
    }
}

#[cfg(test)]
mod web_icon_tests {
    /// Every `IconName::…` the app's source names is embedded in the web
    /// build: an icon missing from `web_icons!` draws nothing there.
    #[test]
    fn web_icons_cover_the_app() {
        fn sources(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    sources(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(path);
                }
            }
        }
        let mut files = Vec::new();
        sources(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut files,
        );
        let mut missing = std::collections::BTreeSet::new();
        for file in files {
            let text = std::fs::read_to_string(&file).unwrap();
            for (at, _) in text.match_indices("IconName::") {
                let name: String = text[at + "IconName::".len()..]
                    .chars()
                    .take_while(char::is_ascii_alphanumeric)
                    .collect();
                if name.starts_with(|c: char| c.is_ascii_uppercase())
                    && !super::WEB_ICONS.contains(&name.as_str())
                {
                    missing.insert(name);
                }
            }
        }
        assert!(
            missing.is_empty(),
            "add to web_icons! in src/main.rs: {missing:?}"
        );
    }
}

#[cfg(test)]
mod brand_asset_tests {
    use gpui_kit::AssetSource as _;

    /// Each title bar glyph the header names loads as an SVG.
    #[test]
    fn brand_glyphs_load() {
        let assets = super::AppAssets(gpui_kit::assets::AllAssets);
        for path in [
            "brand/querymt.svg",
            "brand/querymt-dark.svg",
            "brand/querymt-small.svg",
        ] {
            let svg = assets.load(path).unwrap().expect(path);
            assert!(svg.starts_with(b"<svg"), "{path}");
            assert_eq!(
                svg.windows(9).filter(|w| w == b"<polygon ").count(),
                7,
                "{path}"
            );
        }
    }

    /// The MCP mark loads as an SVG (the composer's servers button, the
    /// `+` menu item and the MCP dialog draw it). `AppAssets` serves it
    /// before its inner source, so the web build has it too.
    #[test]
    fn mcp_mark_loads() {
        let svg = super::AppAssets(gpui_kit::assets::AllAssets)
            .load(super::MCP_ICON_PATH)
            .unwrap()
            .expect("served");
        let text = std::str::from_utf8(&svg).expect("utf-8");
        assert!(text.starts_with("<svg"));
        assert!(text.contains("viewBox=\"0 0 24 24\""));
        assert!(text.trim_end().ends_with("</svg>"));
    }

    /// The model picker names local providers by their provider IDs
    /// (`llama_cpp`, `mistralrs`).
    #[test]
    fn local_provider_ids_have_their_logos() {
        assert_eq!(
            super::provider_icon_path("llama_cpp").as_deref(),
            Some("providers/llama-cpp.svg")
        );
        assert_eq!(
            super::provider_icon_path("mistralrs").as_deref(),
            Some("providers/mistral-rs.svg")
        );
    }
}

/// The native startup (spec `desktop-windows`): windows open asynchronously,
/// so the host is installed only once the main window exists.
#[cfg(all(test, not(target_family = "wasm")))]
mod startup_tests {
    use super::{open_at_startup, quick, startup_failure, store, theme};
    use gpui_kit::{AppContext as _, Entity, TestAppContext};

    fn new_store(cx: &mut TestAppContext) -> Entity<store::AgentsStore> {
        cx.update(|cx| {
            gpui_kit::init(cx);
            theme::apply(theme::Appearance::builtin(true), cx);
            let store = store::automations::schedule_ui_fixture();
            cx.new(|_| store)
        })
    }

    #[gpui_kit::test]
    fn normal_start_opens_the_main_window(cx: &mut TestAppContext) {
        let store = new_store(cx);
        cx.update(|cx| open_at_startup(store, false, cx));
        // Nothing is installed before the window has opened.
        assert!(cx.update(|cx| quick::QuickHost::global(cx).is_none()));
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 1, "one window after the executor runs");
        let host = cx
            .update(|cx| quick::QuickHost::global(cx))
            .expect("the quick host is installed");
        assert!(host.read_with(cx, |host, _| host.main_for_test().is_some()));
    }

    #[gpui_kit::test]
    fn panel_only_start_opens_no_main_window(cx: &mut TestAppContext) {
        let store = new_store(cx);
        cx.update(|cx| open_at_startup(store, true, cx));
        cx.run_until_parked();
        let host = cx
            .update(|cx| quick::QuickHost::global(cx))
            .expect("the quick host is installed");
        assert!(host.read_with(cx, |host, _| host.main_for_test().is_none()));
        assert!(host.read_with(cx, |host, _| host.panel_for_test().is_some()));
        assert_eq!(cx.windows().len(), 1, "the panel is the only window");
    }

    /// The refusal itself cannot be produced on the test platform; the exit
    /// branch of `open_at_startup` is checked by reading it. The message it
    /// prints is checked here.
    #[test]
    fn startup_failure_names_the_window() {
        let text = startup_failure(&"no GPU found");
        assert!(text.contains("main window"), "{text}");
        assert!(text.contains("no GPU found"), "{text}");
    }
}

/// desktop-ui-driver / Packaged app: the `driver` feature is for developers.
/// No command that builds the shipped app (the native release build and the
/// web build) may name it.
#[cfg(test)]
mod packaging_tests {
    /// The lines of `text` that build `querymt-gpui` and name `driver`.
    fn driver_builds(text: &str) -> Vec<&str> {
        text.lines()
            .filter(|line| line.contains("cargo") && line.contains("querymt-gpui"))
            .filter(|line| line.contains("driver"))
            .collect()
    }

    #[test]
    fn packaged_app_builds_without_the_driver() {
        for (name, text) in [
            (
                ".github/workflows/build.yml",
                include_str!("../../../.github/workflows/build.yml"),
            ),
            ("web/build.sh", include_str!("../web/build.sh")),
        ] {
            assert!(
                text.contains("querymt-gpui"),
                "{name} no longer builds querymt-gpui; update this test"
            );
            let found = driver_builds(text);
            assert!(found.is_empty(), "{name} builds with the driver: {found:?}");
        }
    }

    #[test]
    fn the_check_sees_a_driver_build() {
        let line = "run: cargo build -p querymt-gpui --features driver --release";
        assert_eq!(driver_builds(line), [line]);
    }
}
