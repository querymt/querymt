//! Film the real app offscreen, frame by frame, from a scene file (OpenSpec
//! changes `spike-gpui-demo-film` and `add-gpui-film-scenes`). Test-only; the
//! film tests are ignored (they need `ffmpeg`).
//!
//! Run: `QMT_FILM_SCENE=<scene.toml> cargo nextest run -p querymt-gpui --bins
//! --run-ignored only -E 'test(=film::film_scene)' --no-capture`
//!
//! The scene file is read at run time: editing it needs no recompile.

mod agent;
mod scene;
mod sessions;
mod timing;
mod track;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Entity, HeadlessAppContext, Modifiers, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput, ScrollDelta, ScrollEvent,
    ScrollSource, SharedString, TouchPhase, WindowBounds, WindowOptions, bounds, point, px, size,
};
use serde_json::json;

use self::agent::{FakeAgent, MeshWorld, Out, Reply};
use self::scene::{Action, PageName, Resolved, Scene, Step, Target, Theme, WindowName};
use self::timing::{Canvas, Event, Mark, Timing, TrackLog};
use self::track::{Encoder, Frame, PanelCodec};
use crate::quick::{MAX_HEIGHT, QuickHost, WIDTH};
use crate::rpc::RpcClient;
use crate::session::SessionView;
use crate::store::AgentsStore;
use crate::transport::{Connection, Inbound, Target as TransportTarget};
use crate::ui::{Page, QmtApp};

const AGENT: &str = "test-agent";
/// How long a seeded take waits for the agent's sessions and models.
const SEED_TIMEOUT: Duration = Duration::from_secs(20);

/// Where a clip goes: `$QMT_FILM_OUT/<name>/`, else `target/film/<name>/`.
fn out_dir(name: &str) -> PathBuf {
    let base = std::env::var_os("QMT_FILM_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/film"));
    let dir = base.join(name);
    std::fs::create_dir_all(&dir).expect("create the film output directory");
    dir
}

fn write_png(path: &Path, frame: &Frame) {
    let file = std::fs::File::create(path).expect("create png");
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), frame.width, frame.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().expect("png header");
    writer.write_image_data(&frame.rgba).expect("png data");
}

/// The agent a seeded world connects to: `$QMT_FILM_AGENT`.
fn agent_env() -> Option<String> {
    std::env::var("QMT_FILM_AGENT").ok()
}

struct Film {
    cx: HeadlessAppContext,
    store: Entity<AgentsStore>,
    main: AnyWindowHandle,
    /// The app in the main window.
    app: Entity<QmtApp>,
    host: Option<Entity<QuickHost>>,
    /// The fixture agent's connection; `None` in a seeded world.
    link: Option<Link>,
    /// The scripted `qmtcode` processes the app started (a restart of the
    /// bundled agent), see [`Spawned`].
    processes: Rc<RefCell<Vec<Spawned>>>,
    /// What the agent reports about the mesh, and whether this machine has
    /// joined the scene's invite yet.
    world: Option<Rc<RefCell<MeshWorld>>>,
    /// The fixture agent (before any restart) runs with `--mesh`.
    link_on: bool,
    /// Answers that wait for their delay: a join the inviter takes time over.
    later: Vec<Later>,
    /// The sessions the agent lists.
    sessions: Vec<scene::SessionCfg>,
    /// What the agent says as its sessions start and finish, in time order;
    /// the ones already sent are gone.
    timeline: std::collections::VecDeque<(f64, Out)>,
    /// A prompt a scripted process received that is still open: the request
    /// id, and the process's way back. Its answer (`end_turn`) goes there,
    /// not to the connection the fixture agent was started with.
    process_turn: Option<(serde_json::Value, async_channel::Sender<Inbound>)>,
    /// Film time at the end of the last advanced frame, in seconds.
    clock: f64,
    /// The scene's scripted answers, with how many requests each has answered.
    replies: Vec<(scene::ReplyCfg, u32)>,
    /// Methods the fixture agent has answered, without a leading `_`.
    seen: Vec<String>,
    /// Finds the elements a selector target (`label:Save`) names, as the UI driver does.
    driver: gpui_kit::driver::Session,
}

/// Does `have` contain everything `want` names (objects by key, the rest equal)?
fn contains(have: &serde_json::Value, want: &serde_json::Value) -> bool {
    match (have, want) {
        (serde_json::Value::Object(have), serde_json::Value::Object(want)) => want
            .iter()
            .all(|(k, v)| have.get(k).is_some_and(|h| contains(h, v))),
        _ => have == want,
    }
}

/// A scripted agent process the app connected to: the app's requests arrive
/// on `requests`, replies go out as inbound messages. It answers only once
/// `restart_delay` seconds have passed since it was started, which is how
/// long a restart takes on screen.
struct Spawned {
    command: String,
    requests: async_channel::Receiver<String>,
    incoming: async_channel::Sender<Inbound>,
    /// Film time the process was first seen, in seconds.
    born: Option<f64>,
    held: Vec<serde_json::Value>,
}

/// The fixture agent's end of the connection.
/// An answer held back until `due` (film seconds).
struct Later {
    due: f64,
    /// The process that asked; `None`: the fixture agent.
    to: Option<async_channel::Sender<Inbound>>,
    id: serde_json::Value,
    body: Result<serde_json::Value, String>,
    /// The join goes through when this is delivered.
    joins: bool,
    /// A notification sent every frame until `due`.
    progress: Option<Progress>,
}

/// The progress notification of a held-back answer.
struct Progress {
    start: f64,
    cfg: scene::ProgressCfg,
}

struct Link {
    rpc: Rc<RpcClient>,
    requests: async_channel::Receiver<String>,
    agent: FakeAgent,
}

/// Connect the store's agent and wait, in wall time, until its session list
/// and model catalog have arrived.
fn seed(cx: &mut HeadlessAppContext, store: &Entity<AgentsStore>, address: &str) {
    use crate::store::ConnState;
    // The transport's thread wakes app tasks; the test scheduler only allows
    // that once parking is allowed.
    cx.allow_parking();
    let started = Instant::now();
    loop {
        cx.run_until_parked();
        let ready = cx.update(|cx| {
            let store = store.read(cx);
            match store.runtime(AGENT) {
                Some(rt) => match &rt.connection.state {
                    ConnState::Failed(err) => Err(err.clone()),
                    ConnState::Connected => {
                        Ok(rt.models_state.models_loaded && rt.catalog.sessions_loaded)
                    }
                    _ => Ok(false),
                },
                None => Ok(false),
            }
        });
        match ready {
            Ok(true) => break,
            Ok(false) => {}
            Err(err) => panic!("the agent at {address} failed: {err}"),
        }
        assert!(
            started.elapsed() < SEED_TIMEOUT,
            "no sessions and models from {address} within {SEED_TIMEOUT:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    // The model info calls that follow the catalog; give them a moment.
    for _ in 0..20 {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    cx.update(|cx| {
        let store = store.read(cx);
        let rt = store.runtime(AGENT).expect("connected");
        println!(
            "seeded in {:.2?}: agent {} {}, {} sessions, {} models",
            started.elapsed(),
            rt.connection.agent_title.as_deref().unwrap_or("?"),
            rt.connection.agent_version.as_deref().unwrap_or(""),
            rt.catalog.sessions.len(),
            rt.models_state.models.len()
        );
    });
}

/// A model of the scene as the agent's `models` list has it.
fn model_entry(m: &scene::ModelCfg) -> serde_json::Value {
    let mut raw = json!({ "id": m.id, "label": m.label, "provider": m.provider });
    if let Some(node) = &m.node_id {
        raw["node_id"] = json!(node);
    }
    if let Some(node) = &m.node {
        raw["node_label"] = json!(node);
    }
    if let Some(source) = &m.source {
        raw["source"] = json!(source);
    }
    if let Some(recipe) = &m.recipe {
        raw["recipe"] = recipe.clone();
        raw["source"] = raw.get("source").cloned().unwrap_or(json!("recipe"));
    }
    if let Some(extra) = m.extra.as_ref().and_then(|e| e.as_object()) {
        for (key, value) in extra {
            raw[key] = value.clone();
        }
    }
    raw
}

/// The store a scene starts from, and the fixture agent's link.
fn build_store(
    scene: &Scene,
    address: Option<&str>,
    cx: &mut gpui_kit::App,
) -> (Entity<AgentsStore>, Option<Link>) {
    let world = &scene.world;
    let mut link = None;
    let store = cx.new(|cx| {
        let mut store = match address {
            Some(address) => {
                let mut store = crate::store::launch::websocket_fixture(address);
                store.connect(AGENT, cx);
                store
            }
            None => {
                let mut store = crate::store::automations::schedule_ui_fixture();
                let (rpc, requests) = store.rpc_for_test(AGENT);
                link = Some(Link {
                    rpc,
                    requests,
                    agent: FakeAgent::new(
                        world.session.as_ref().map(|s| s.id.as_str()),
                        world.new_session.as_deref(),
                    )
                    .with_sessions(&world.sessions),
                });
                if let Some(title) = &world.agent_title {
                    // The Start page names the agent a new session runs on.
                    store.configs_mut()[0].name = title.clone();
                }
                let rt = store.runtime_mut_for_test(AGENT);
                if let Some(title) = &world.agent_title {
                    rt.connection.agent_title = Some(title.clone());
                }
                if let Some(command) = &world.process {
                    // The bundled local agent: without `--mesh` the Mesh page
                    // offers to turn it on.
                    let on = command.split_whitespace().any(|word| word == "--mesh");
                    rt.connection.capabilities = Some(match &world.mesh {
                        Some(mesh) => MeshWorld::new(mesh.clone()).capabilities(on),
                        None => json!({ "methods": [], "features": { "mesh": on } }),
                    });
                    let name = world
                        .agent_title
                        .clone()
                        .unwrap_or_else(|| "qmtcode".into());
                    store.mesh_switch = crate::store::mesh_toggle::MeshSwitch::new(true);
                    store.configs_mut()[0].name = name;
                    store.configs_mut()[0].endpoint = crate::store::Endpoint::Process {
                        command: command.clone(),
                    };
                }
                if let Some(caps) = &world.capabilities {
                    // What the scene advertises joins what the mesh and the
                    // process already set.
                    let rt = store.runtime_mut_for_test(AGENT);
                    let mut merged = rt
                        .connection
                        .capabilities
                        .take()
                        .unwrap_or_else(|| json!({ "methods": [] }));
                    let methods = merged["methods"].as_array_mut().expect("methods");
                    methods.extend(caps.methods.iter().map(|m| json!(m)));
                    if let Some(features) = caps.features.as_ref().and_then(|f| f.as_object()) {
                        for (key, value) in features {
                            merged["features"][key] = value.clone();
                        }
                    }
                    rt.connection.capabilities = Some(merged);
                }
                let rt = store.runtime_mut_for_test(AGENT);
                // A session that appears later comes with the agent's list.
                rt.catalog.sessions = world
                    .sessions
                    .iter()
                    .filter(|s| s.listed_at(0.0))
                    .map(|s| crate::store::SessionSummary {
                        agent_id: AGENT.into(),
                        id: s.id.clone(),
                        cwd: s.cwd.clone(),
                        title: s.title.clone(),
                        updated_at: s.updated.clone(),
                        phase: s.phase_at(0.0).to_owned(),
                        plans: crate::session::ListedPlan::parse_all(Some(&s.plans_json())),
                        root: true,
                        open: true,
                        remote: s.node.as_ref().map(|node| crate::store::RemoteOwner {
                            node_id: node.id.clone(),
                            label: node.label.clone(),
                            connected: true,
                        }),
                        ..Default::default()
                    })
                    .collect();
                rt.catalog.sessions_loaded = true;
                // The user chose to list the sessions of the scene's peers.
                let peers = sessions::nodes(&world.sessions);
                if !peers.is_empty() {
                    store.prefs_mut().show_remote_sessions = true;
                    store.prefs_mut().remote_session_peers = peers;
                }
                if !world.models.is_empty() {
                    let models: Vec<_> = world.models.iter().map(model_entry).collect();
                    crate::store::launch::add_models_for_test(
                        &mut store,
                        serde_json::Value::Array(models),
                    );
                    for m in world.models.iter().filter(|m| m.context.is_some()) {
                        crate::store::launch::set_model_context_for_test(
                            &mut store,
                            &m.id,
                            m.node_id.as_deref(),
                            m.context.unwrap_or_default(),
                        );
                    }
                    store.runtime_mut_for_test(AGENT).models_state.models_loaded = true;
                }
                store
            }
        };
        if let Some(cwd) = &world.cwd {
            store.prefs_mut().cwd = cwd.clone();
        }
        // The Start page is ready to use: the world's model is the one chosen
        // for new sessions, so "Finish setup" has nothing left to ask.
        if let (None, Some(model)) = (address, &world.model) {
            store
                .prefs_mut()
                .launch_models
                .insert(AGENT.into(), model.clone());
        }
        // In memory only: the window's appearance is the machine's, and the
        // clip must not depend on it.
        store.prefs_mut().dark = Some(scene.theme == Theme::Dark);
        store.prefs_mut().accent = scene.accent.clone();
        store.prefs_mut().theme_dark = scene.color_theme.clone();
        store.prefs_mut().theme_light = scene.color_theme.clone();
        store
    });
    (store, link)
}

fn open(resolved: &Resolved) -> Film {
    let scene = &resolved.scene;
    // `current_platform` builds a `MacPlatform`, which panics off the process
    // main thread (a test thread), so macOS takes CoreText directly.
    #[cfg(target_os = "macos")]
    let text: Arc<dyn gpui_kit::PlatformTextSystem> = Arc::new(gpui_apple::AppleTextSystem::new());
    #[cfg(not(target_os = "macos"))]
    let text = gpui_kit::platform::current_platform(true).text_system();
    let mut cx = HeadlessAppContext::with_platform(
        text,
        Arc::new(crate::AppAssets(gpui_kit::assets::AllAssets)),
        gpui_kit::platform::current_headless_renderer,
    );
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::install_fonts(cx);
        crate::theme::apply(scene.appearance(), cx);
        crate::ui::bind_keys(cx);
    });
    if let Some(text) = &scene.world.clipboard {
        let text = text.clone();
        cx.update(|cx| cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text)));
    }
    // The credential store is the mock one, whatever the machine has.
    if scene.world.mcp.is_some() {
        crate::store::mcp_secrets::testing::install_mock();
    }
    let (store, link) = cx.update(|cx| build_store(scene, resolved.address.as_deref(), cx));
    for server in scene.world.mcp.iter().flat_map(|m| &m.servers) {
        let form = crate::store::mcp_servers::McpForm {
            name: server.name.clone(),
            command: server.command.clone(),
            args: server.args.clone(),
            ..Default::default()
        };
        let saving = cx.update(|cx| store.update(cx, |s, cx| s.save_mcp_server(None, form, cx)));
        cx.run_until_parked();
        futures::executor::block_on(saving)
            .unwrap_or_else(|_| panic!("save the MCP server {}", server.name));
    }
    if let Some(address) = &resolved.address {
        seed(&mut cx, &store, address);
    }
    let opening = cx.update(|cx| {
        if let Some(open) = &scene.world.session {
            store.update(cx, |store, cx| {
                let cwd = scene
                    .world
                    .cwd
                    .clone()
                    .unwrap_or_else(|| "/workspace".to_owned());
                let mut view = SessionView::new(AGENT, &open.id, &cwd, &open.title);
                // The scene's model, else the agent's first, so the pill
                // names one.
                view.model = scene
                    .world
                    .model
                    .clone()
                    .or_else(|| store.models(AGENT).first().map(|m| m.id.clone()));
                store.install_main_for_test(view, cx);
            });
        }
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds(
                point(px(0.), px(0.)),
                size(px(scene.size[0] as f32), px(scene.size[1] as f32)),
            ))),
            show: false,
            focus: false,
            ..Default::default()
        };
        let shared = store.clone();
        gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| QmtApp::new(shared, window, cx))
        })
    });
    cx.run_until_parked();
    let (main, app) = crate::ui::test_window::ready(opening).expect(
        "open the window (on Linux this needs a Vulkan or GL driver, \
         e.g. mesa-vulkan-drivers for lavapipe)",
    );
    let has_session = scene.world.session.is_some();
    let page = scene.world.page.map(|page| match page {
        PageName::Start => Page::Start,
        PageName::Sessions => Page::Sessions,
        PageName::Agents => Page::Agents,
        PageName::Mesh => Page::Mesh,
        PageName::Settings => Page::Settings,
    });
    cx.update_window(main, |_, window, cx| {
        app.update(cx, |app, cx| {
            app.apply_theme(window, cx);
            if has_session {
                app.show_session_for_test(window, cx);
            }
            // The session stays open behind the page.
            if let Some(page) = page {
                app.show_page_for_test(page, cx);
            }
        });
    })
    .expect("show the session");
    // A restart of the bundled agent reaches a scripted process, never a
    // real `qmtcode`.
    let processes: Rc<RefCell<Vec<Spawned>>> = Rc::default();
    if resolved.scene.world.process.is_some() {
        let spawned = processes.clone();
        crate::transport::fake::install(move |target| {
            let TransportTarget::Command { command_line, .. } = target else {
                return None;
            };
            let (out_tx, requests) = async_channel::unbounded::<String>();
            let (incoming, in_rx) = async_channel::unbounded::<Inbound>();
            spawned.borrow_mut().push(Spawned {
                command: command_line.clone(),
                requests,
                incoming,
                born: None,
                held: Vec::new(),
            });
            Some(Connection {
                outgoing: out_tx,
                incoming: in_rx,
                pid: Some(4242),
                exit: None,
            })
        });
    }
    let host = resolved
        .uses_panel()
        .then(|| cx.update(|cx| QuickHost::install(store.clone(), Some((main, app.clone())), cx)));
    Film {
        cx,
        store,
        main,
        app,
        host,
        link,
        processes,
        world: scene
            .world
            .mesh
            .clone()
            .map(|m| Rc::new(RefCell::new(MeshWorld::new(m)))),
        link_on: scene
            .world
            .process
            .as_deref()
            .is_some_and(|c| c.split_whitespace().any(|w| w == "--mesh")),
        later: Vec::new(),
        sessions: scene.world.sessions.clone(),
        timeline: sessions::timeline(&scene.world.sessions).into(),
        process_turn: None,
        clock: 0.0,
        replies: scene.world.reply.iter().cloned().map(|r| (r, 0)).collect(),
        seen: Vec::new(),
        driver: {
            let mut driver = gpui_kit::driver::Session::new();
            driver.add_window(main);
            driver
        },
    }
}

impl Film {
    fn deliver(&mut self, out: Out) {
        match out {
            Out::Notify { method, params } => {
                let store = self.store.clone();
                self.cx.update(|cx| {
                    store.update(cx, |store, cx| {
                        store.notify_for_test(AGENT, &method, params, cx);
                    })
                });
            }
            Out::Reply { id, result } => {
                if self
                    .process_turn
                    .as_ref()
                    .is_some_and(|(turn, _)| *turn == id)
                {
                    let (_, back) = self.process_turn.take().expect("checked above");
                    let reply = json!({ "jsonrpc": "2.0", "id": id, "result": result });
                    let _ = back.try_send(Inbound::Message(reply.to_string()));
                    return;
                }
                let link = self.link.as_ref().expect("a fixture agent");
                link.rpc
                    .handle(&json!({ "id": id, "result": result }).to_string());
            }
        }
    }

    /// Send the fake agent's output; only a fixture world has one.
    fn agent_out(&mut self, make: impl FnOnce(&mut FakeAgent) -> Vec<Out>) {
        let link = self
            .link
            .as_mut()
            .expect("agent steps need a fixture world");
        for out in make(&mut link.agent) {
            self.deliver(out);
        }
    }

    /// Send an answer to the process that asked, or to the fixture agent's
    /// link.
    fn send_reply(
        &mut self,
        to: Option<&async_channel::Sender<Inbound>>,
        id: &serde_json::Value,
        body: &Result<serde_json::Value, String>,
    ) {
        let message = match body {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err(message) => {
                json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32000, "message": message } })
            }
        };
        match to {
            Some(sender) => {
                let _ = sender.try_send(Inbound::Message(message.to_string()));
            }
            None => {
                let link = self.link.as_ref().expect("a fixture agent");
                link.rpc.handle(&message.to_string());
            }
        }
    }

    /// Tell the app the join went through (a notification, like the agent's).
    fn send_joined(&mut self, to: Option<&async_channel::Sender<Inbound>>) {
        let params = json!({ "peer_id": "film", "transport": "iroh" });
        match to {
            Some(sender) => {
                let note = json!({
                    "jsonrpc": "2.0",
                    "method": "_querymt/mesh/joined",
                    "params": params,
                });
                let _ = sender.try_send(Inbound::Message(note.to_string()));
            }
            None => self.deliver(Out::Notify {
                method: "_querymt/mesh/joined".into(),
                params,
            }),
        }
    }

    /// Hold `reply` for its delay, or send it now. A join marks the world
    /// as joined when it is delivered.
    fn settle(
        &mut self,
        to: Option<async_channel::Sender<Inbound>>,
        id: serde_json::Value,
        reply: Reply,
    ) -> bool {
        if reply.delay > 0.0 {
            self.later.push(Later {
                due: self.clock + reply.delay,
                to,
                id,
                body: reply.body,
                joins: reply.joins,
                progress: None,
            });
            return false;
        }
        if reply.joins
            && let Some(world) = &self.world
        {
            world.borrow_mut().joined = true;
        }
        self.send_reply(to.as_ref(), &id, &reply.body);
        if reply.joins {
            self.send_joined(to.as_ref());
        }
        true
    }

    /// Deliver the answers whose delay has passed. Whether any was.
    fn flush_later(&mut self) -> bool {
        let now = self.clock;
        // A held-back answer with progress says how far it is, every frame.
        let mut notes = Vec::new();
        for held in &self.later {
            if let Some(p) = &held.progress
                && held.due > now + 1e-9
            {
                let span = (held.due - p.start).max(1e-9);
                let done = (((now - p.start) / span).clamp(0.0, 1.0) * p.cfg.total as f64) as u64;
                let mut params = p.cfg.params.clone();
                params[&p.cfg.field] = json!(done);
                notes.push(Out::Notify {
                    method: p.cfg.method.clone(),
                    params,
                });
            }
        }
        for note in notes {
            self.deliver(note);
        }
        let (due, rest): (Vec<Later>, Vec<Later>) = std::mem::take(&mut self.later)
            .into_iter()
            .partition(|l| l.due <= now + 1e-9);
        self.later = rest;
        let any = !due.is_empty();
        for held in due {
            if held.joins
                && let Some(world) = &self.world
            {
                world.borrow_mut().joined = true;
            }
            self.send_reply(held.to.as_ref(), &held.id, &held.body);
            if held.joins {
                self.send_joined(held.to.as_ref());
            }
        }
        any
    }

    /// Answer what the app asked the scripted processes it started. A
    /// process holds its answers until its restart delay has passed. Whether
    /// anything was answered.
    fn answer_processes(&mut self) -> bool {
        let delay = self
            .world
            .as_ref()
            .map_or(0.0, |w| w.borrow().cfg.restart_delay);
        let mut answered = self.flush_later();
        // What the fixture agent says in answer to requests that reached a
        // process; delivered once the processes are no longer borrowed.
        let mut notifications = Vec::new();
        // Answers that wait for their delay: `(sender, id, reply)`.
        let mut held_back = Vec::new();
        let now = self.clock;
        let processes = self.processes.clone();
        for process in processes.borrow_mut().iter_mut() {
            let born = *process.born.get_or_insert(now);
            while let Ok(text) = process.requests.try_recv() {
                process
                    .held
                    .push(serde_json::from_str(&text).expect("a JSON request"));
            }
            if now + 1e-9 < born + delay {
                continue;
            }
            for request in std::mem::take(&mut process.held) {
                // Notifications (no id) get no answer.
                if request.get("id").is_none() {
                    continue;
                }
                let mut world = self.world.as_ref().map(|w| w.borrow_mut());
                let handled = match sessions::answer(&self.sessions, &request, now) {
                    Some(list) => Reply::ok(list),
                    None => agent::process_answer(
                        &process.command,
                        world.as_deref_mut(),
                        &self.sessions,
                        &request,
                    ),
                };
                drop(world);
                let send = |id: &serde_json::Value, result: serde_json::Value| {
                    let reply = json!({ "jsonrpc": "2.0", "id": id, "result": result });
                    let _ = process
                        .incoming
                        .try_send(Inbound::Message(reply.to_string()));
                };
                match (handled, self.link.as_mut()) {
                    (Some(reply), _) => {
                        held_back.push((process.incoming.clone(), request["id"].clone(), reply))
                    }
                    // Without a fixture agent nothing else is known.
                    (None, None) => send(&request["id"], json!({})),
                    // A prompt, a new session: the same turn state and
                    // scripted steps as before the restart.
                    (None, Some(link)) => {
                        if request["method"] == "session/prompt" {
                            self.process_turn =
                                Some((request["id"].clone(), process.incoming.clone()));
                        }
                        for out in link.agent.answer(&request) {
                            match out {
                                Out::Reply { id, result } => send(&id, result),
                                notify => notifications.push(notify),
                            }
                        }
                    }
                }
                answered = true;
            }
        }
        for (to, id, reply) in held_back {
            self.settle(Some(to), id, reply);
        }
        for notify in notifications {
            self.deliver(notify);
        }
        answered
    }

    /// Answer what the app asked the fake agent since the last call.
    fn answer_requests(&mut self) {
        loop {
            self.cx.run_until_parked();
            let processed = self.answer_processes();
            let Some(link) = self.link.as_mut() else {
                if processed {
                    continue;
                }
                return;
            };
            let requests: Vec<serde_json::Value> =
                std::iter::from_fn(|| link.requests.try_recv().ok())
                    .map(|text| serde_json::from_str(&text).expect("a JSON request"))
                    .collect();
            if requests.is_empty() {
                if processed {
                    continue;
                }
                return;
            }
            for request in requests {
                // The mesh of the scene answers its own requests.
                let mesh_reply = self
                    .world
                    .as_ref()
                    .and_then(|w| w.borrow_mut().answer(self.link_on, &request));
                if let Some(reply) = mesh_reply {
                    self.settle(None, request["id"].clone(), reply);
                    continue;
                }
                // Then the scene's own scripted answers.
                if self.scripted(&request) {
                    continue;
                }
                // Then the session list, when the scene scripts it.
                if let Some(list) = sessions::answer(&self.sessions, &request, self.clock) {
                    if let Some(link) = self.link.as_mut() {
                        let method = request["method"].as_str().unwrap_or_default();
                        link.agent
                            .log
                            .push((method.to_owned(), request["params"].clone()));
                    }
                    self.send_reply(None, &request["id"], &Ok(list));
                    continue;
                }
                let out = self
                    .link
                    .as_mut()
                    .map(|l| l.agent.answer(&request))
                    .unwrap_or_default();
                for out in out {
                    self.deliver(out);
                }
            }
        }
    }

    /// Answer `request` from the scene's `[[world.reply]]` list. Whether one did.
    fn scripted(&mut self, request: &serde_json::Value) -> bool {
        let method = request["method"].as_str().unwrap_or_default();
        let bare = method.trim_start_matches('_').to_owned();
        let params = &request["params"];
        let found = self.replies.iter().position(|(r, used)| {
            r.method.trim_start_matches('_') == bare
                && r.times.is_none_or(|t| *used < t)
                && r.after
                    .as_deref()
                    .is_none_or(|a| self.seen.iter().any(|s| s == a.trim_start_matches('_')))
                && r.when.as_ref().is_none_or(|w| contains(params, w))
        });
        let Some(ix) = found else {
            // Notifications and unscripted methods are the agent's.
            self.seen.push(bare);
            return false;
        };
        self.replies[ix].1 += 1;
        let cfg = self.replies[ix].0.clone();
        let body = match &cfg.error {
            Some(message) => Err(message.clone()),
            None => Ok(cfg.result.clone()),
        };
        let id = request["id"].clone();
        if cfg.delay > 0.0 {
            self.later.push(Later {
                due: self.clock + cfg.delay,
                to: None,
                id,
                body,
                joins: false,
                progress: cfg.progress.map(|cfg| Progress {
                    start: self.clock,
                    cfg,
                }),
            });
        } else {
            self.send_reply(None, &id, &body);
        }
        self.seen.push(bare);
        true
    }

    /// Advance the fake clock to the end of frame `n`, settle tasks.
    fn advance(&mut self, n: u64, fps: u32) {
        let fps = u64::from(fps);
        // Cumulative, so 1/fps s does not drift.
        let from = n * 1_000_000_000 / fps;
        let to = (n + 1) * 1_000_000_000 / fps;
        self.cx.advance_clock(Duration::from_nanos(to - from));
        self.clock = (n + 1) as f64 / fps as f64;
        // The agent's sessions start and finish on their own schedule.
        while self
            .timeline
            .front()
            .is_some_and(|(at, _)| *at <= self.clock + 1e-9)
        {
            let (_, out) = self.timeline.pop_front().expect("checked above");
            self.deliver(out);
        }
        self.answer_requests();
    }

    fn with_window<R>(
        &mut self,
        handle: AnyWindowHandle,
        f: impl FnOnce(&mut gpui_kit::Window, &mut gpui_kit::App) -> R,
    ) -> R {
        self.cx
            .update_window(handle, |_, window, cx| f(window, cx))
            .expect("the window is open")
    }

    fn draw(&mut self, handle: AnyWindowHandle) {
        // The panel asks for its height from a next-frame callback (`window.on_next_frame`);
        // a real platform runs it after the frame, the headless one only when told to. The
        // main window has no such callback that a clip depends on, and stays as filmed.
        let panel = handle != self.main;
        self.with_window(handle, |window, cx| {
            // The headless platform window changes its size on `resize` but
            // never tells GPUI, which keeps laying out at the old viewport
            // (the quick panel grows with its chat). A real platform calls
            // this from its resize callback.
            if window.viewport_size() != window.bounds().size {
                window.bounds_changed(cx);
            }
            window.render_frame(cx);
            if panel {
                window.simulate_next_frame(cx);
            }
        });
    }

    fn capture(&mut self, handle: AnyWindowHandle) -> Frame {
        let image = self.cx.capture_screenshot(handle).expect("capture");
        Frame {
            width: image.width(),
            height: image.height(),
            rgba: image.into_raw(),
        }
    }

    /// The quick panel's window, while it is open.
    fn panel(&mut self) -> Option<(AnyWindowHandle, Entity<crate::quick::QuickPanel>)> {
        let host = self.host.clone()?;
        self.cx.update(|cx| host.read(cx).panel_for_test())
    }

    fn handle_of(&mut self, window: WindowName) -> AnyWindowHandle {
        match window {
            WindowName::Main => self.main,
            WindowName::Panel => self.panel().expect("the panel is open").0,
        }
    }

    /// One line of the driver's protocol against the app's windows: its reply, or its error.
    fn driver_line(&mut self, line: &str) -> Result<serde_json::Value, String> {
        let driver = &mut self.driver;
        let reply = self
            .cx
            .update(|cx| driver.execute(line, cx))
            .ok_or_else(|| format!("the driver ignored {line:?}"))?;
        let reply: serde_json::Value =
            serde_json::from_str(&reply).map_err(|e| format!("driver reply {reply:?}: {e}"))?;
        if reply["ok"].as_bool() == Some(true) {
            Ok(reply)
        } else {
            Err(reply["error"]
                .as_str()
                .unwrap_or("the driver failed")
                .to_owned())
        }
    }

    /// The bounds `[x, y, width, height]`, in the window's logical pixels, of the one element a
    /// driver selector names in `window`.
    fn selector_bounds(&mut self, window: WindowName, selector: &str) -> Result<[f32; 4], String> {
        let handle = self.handle_of(window);
        // The panel is a new window each time it opens: the driver learns of it here.
        self.driver.add_window(handle);
        self.driver_line(&format!("target {}", handle.window_id().as_u64()))?;
        let found = self.driver_line(&format!("find {selector}"))?;
        pick_element(&found, selector)
    }

    /// The bounds of a target in `window`. A target that is not there fails the film: the scene
    /// is wrong, or the app changed under it.
    fn bounds_of(&mut self, window: WindowName, target: &Target) -> [f32; 4] {
        match target {
            Target::Id(id) => {
                let handle = self.handle_of(window);
                self.with_window(handle, |window, _| {
                    rect_of(window.find(element_id(id)).bounds())
                })
            }
            Target::Selector(selector) => self
                .selector_bounds(window, selector)
                .unwrap_or_else(|error| panic!("target {selector}: {error}")),
            Target::Point { point } => [point[0], point[1], 0.0, 0.0],
        }
    }

    /// [`Self::bounds_of`], or `None` when the target is not on screen (or is a point).
    fn find_bounds(&mut self, window: WindowName, target: &Target) -> Option<[f32; 4]> {
        match target {
            Target::Id(id) => {
                let handle = self.handle_of(window);
                self.with_window(handle, |window, _| {
                    window
                        .try_find(element_id(id))
                        .map(|found| rect_of(found.bounds()))
                })
            }
            Target::Selector(selector) => self.selector_bounds(window, selector).ok(),
            Target::Point { .. } => None,
        }
    }
}

/// The middle of `[x, y, width, height]`.
fn centre(rect: [f32; 4]) -> [f32; 2] {
    [rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0]
}

fn rect_of(b: gpui_kit::Bounds<gpui_kit::Pixels>) -> [f32; 4] {
    [
        f32::from(b.origin.x),
        f32::from(b.origin.y),
        f32::from(b.size.width),
        f32::from(b.size.height),
    ]
}

/// The element a driver `find` reply names, chosen as the driver chooses a click target: the
/// only match, else the only visible one. Its bounds `[x, y, width, height]`.
fn pick_element(found: &serde_json::Value, selector: &str) -> Result<[f32; 4], String> {
    let elements = found["elements"].as_array().map_or(&[][..], Vec::as_slice);
    let chosen = match elements {
        [] => return Err("no element matches; try `find` in the driver for what is there".into()),
        [one] => one,
        many => {
            let visible: Vec<_> = many
                .iter()
                .filter(|e| e["visible"].as_bool() == Some(true))
                .collect();
            match visible.as_slice() {
                [one] => *one,
                _ => {
                    let paths: Vec<String> = many.iter().map(|e| e["path"].to_string()).collect();
                    return Err(format!(
                        "{} elements match `{selector}`; add role:, within= or nth=. Paths: {}",
                        many.len(),
                        paths.join(", ")
                    ));
                }
            }
        }
    };
    if chosen["visible"].as_bool() != Some(true) {
        return Err(format!("`{selector}` is not visible"));
    }
    let number = |key: &str| chosen["bounds"][key].as_f64().unwrap_or_default() as f32;
    Ok([number("x"), number("y"), number("width"), number("height")])
}

/// Where a window's canvas places it: logical offset, and the canvas size.
#[derive(Clone, Copy)]
struct Placement {
    offset: [f32; 2],
    canvas: [u32; 2],
}

/// Everything that depends on the output mode, for one frame.
struct Layout {
    scene_size: [u32; 2],
    composite: bool,
    anchor: scene::Anchor,
    /// Device pixels per logical pixel, from the first capture.
    scale: f32,
}

impl Layout {
    /// The logical size of the panel window, from its captured image.
    fn panel_size(&self, image: &Frame) -> [f32; 2] {
        [
            image.width as f32 / self.scale,
            image.height as f32 / self.scale,
        ]
    }

    fn placement(&self, window: WindowName, panel: Option<[f32; 2]>) -> Placement {
        match (window, panel) {
            (WindowName::Panel, Some([w, h])) if self.composite => {
                let [mw, mh] = self.scene_size.map(|v| v as f32);
                Placement {
                    offset: [
                        self.anchor.x as f32 * mw - w / 2.0,
                        mh - self.anchor.bottom as f32 * mh - h,
                    ],
                    canvas: self.scene_size,
                }
            }
            (WindowName::Panel, Some([w, h])) => Placement {
                offset: [(WIDTH - w) / 2.0, MAX_HEIGHT - h],
                canvas: [WIDTH as u32, MAX_HEIGHT as u32],
            },
            _ => Placement {
                offset: [0.0, 0.0],
                canvas: self.scene_size,
            },
        }
    }
}

/// A scene's element id. `name|key` is a keyed id (`kit::keyed(name, key)`), as the
/// rows of a list have; anything else is a plain name.
fn element_id(id: &str) -> gpui_kit::ElementId {
    match id.split_once('|') {
        Some((name, key)) => gpui_kit::ElementId::from((
            gpui_kit::ElementId::from(SharedString::from(name.to_owned())),
            SharedString::from(key.to_owned()),
        )),
        None => gpui_kit::ElementId::from(SharedString::from(id.to_owned())),
    }
}

/// A drag of the left button from `from` to `to`, as raw mouse events with a
/// frame drawn after each: a drag hit-tests what the last frame painted.
fn drag(film: &mut Film, handle: AnyWindowHandle, from: [f32; 2], to: [f32; 2]) {
    let at = |p: [f32; 2]| point(px(p[0]), px(p[1]));
    let modifiers = Modifiers::default();
    let events = [
        PlatformInput::MouseMove(MouseMoveEvent {
            position: at(from),
            pressed_button: None,
            modifiers,
        }),
        PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Left,
            position: at(from),
            modifiers,
            click_count: 1,
            first_mouse: false,
        }),
        PlatformInput::MouseMove(MouseMoveEvent {
            position: at(to),
            pressed_button: Some(MouseButton::Left),
            modifiers,
        }),
        PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position: at(to),
            modifiers,
            click_count: 1,
        }),
    ];
    for event in events {
        film.with_window(handle, |window, cx| {
            window.dispatch_event(event, cx);
        });
        film.draw(handle);
    }
}

/// A click, right click, hover or scroll at a point, as raw mouse events.
fn dispatch_at(window: &mut gpui_kit::Window, cx: &mut gpui_kit::App, at: [f32; 2], what: &Action) {
    let position = point(px(at[0]), px(at[1]));
    let modifiers = Modifiers::default();
    let mut send = |event: PlatformInput| {
        window.dispatch_event(event, cx);
    };
    send(PlatformInput::MouseMove(MouseMoveEvent {
        position,
        pressed_button: None,
        modifiers,
    }));
    let button = if matches!(what, Action::RightClick(_)) {
        MouseButton::Right
    } else {
        MouseButton::Left
    };
    match what {
        Action::Click(_) | Action::RightClick(_) => {
            send(PlatformInput::MouseDown(MouseDownEvent {
                button,
                position,
                modifiers,
                click_count: 1,
                first_mouse: false,
            }));
            send(PlatformInput::MouseUp(MouseUpEvent {
                button,
                position,
                modifiers,
                click_count: 1,
            }));
        }
        Action::Scroll(spec) => {
            send(PlatformInput::Scroll(ScrollEvent {
                position,
                delta: ScrollDelta::Pixels(point(px(spec.dx), px(spec.dy))),
                modifiers,
                touch_phase: TouchPhase::Moved,
                source: ScrollSource::Pointer,
            }));
        }
        _ => {}
    }
}

/// A `type` or `stream` step that is still delivering.
struct Ongoing {
    step: usize,
    chunks: Vec<String>,
}

/// What a run produced.
struct Report {
    dir: PathBuf,
    timing: Timing,
    requests: Vec<(String, serde_json::Value)>,
}

/// Film a scene into `<out>/<name>/`.
fn film(resolved: &Resolved) -> Report {
    let started = Instant::now();
    let scene = &resolved.scene;
    let dir = out_dir(&scene.name);
    let mut film = open(resolved);
    let fps = scene.fps;
    let composite = scene.panel == scene::PanelMode::Composite;
    let codec = PanelCodec::from_env(std::env::var("QMT_FILM_PANEL_CODEC").ok().as_deref());

    // Frame 0 tells the device size, hence the scale.
    film.draw(film.main);
    let first = film.capture(film.main);
    let scale = first.width as f32 / scene.size[0] as f32;
    println!(
        "captured size: {}x{} (scale {scale})",
        first.width, first.height
    );
    let layout = Layout {
        scene_size: scene.size,
        composite,
        anchor: scene.anchor,
        scale,
    };
    let device = |v: f32| (v * scale).round() as u32;
    let (panel_w, panel_h) = (device(WIDTH), device(MAX_HEIGHT));

    let mut main_encoder = Encoder::main(&dir.join("main.mp4"), first.width, first.height, fps);
    let panel_track = resolved.uses_panel() && !composite;
    let mut panel_encoder = panel_track
        .then(|| Encoder::panel(&dir.join(codec.file_name()), panel_w, panel_h, fps, codec));
    let mut main_log = TrackLog::default();
    let mut panel_log = TrackLog::default();
    let mut events: Vec<Event> = Vec::new();
    let mut marks: Vec<Mark> = Vec::new();
    let mut captions: Vec<(String, f64)> = Vec::new();
    let mut ongoing: Vec<Ongoing> = Vec::new();
    let mut next = 0;
    let mut capture_time = Duration::ZERO;

    for n in 0..resolved.frames {
        // 1. The steps due at this frame.
        while next < resolved.steps.len() && resolved.steps[next].frame <= n {
            let step = &resolved.steps[next];
            if let Some(text) = &step.caption {
                captions.push((text.clone(), step.start));
            }
            apply_step(
                &mut film,
                step,
                next,
                &layout,
                &mut ongoing,
                &mut events,
                &mut marks,
                n,
            );
            next += 1;
        }
        // 2. Typing and streaming go one chunk per frame.
        for o in &mut ongoing {
            let step = &resolved.steps[o.step];
            let chunk = o.chunks[(n - step.frame) as usize].clone();
            if chunk.is_empty() {
                continue;
            }
            match &step.action {
                Action::Type { .. } => {
                    let handle = film.handle_of(step.window);
                    film.with_window(handle, |window, cx| window.input(&chunk, cx));
                }
                Action::Stream { .. } => film.agent_out(|agent| vec![agent.stream(&chunk)]),
                _ => {}
            }
        }
        ongoing.retain(|o| {
            let step = &resolved.steps[o.step];
            n + 1 < step.frame + o.chunks.len() as u64
        });
        // 3. One frame of time passes; the agent's requests are answered.
        film.advance(n, fps);

        // 4. Every open window is drawn and captured.
        film.draw(film.main);
        let timer = Instant::now();
        let mut main_frame = film.capture(film.main);
        let panel = film.panel();
        let mut panel_frame = None;
        if let Some((handle, _)) = &panel {
            film.draw(*handle);
            panel_frame = Some(film.capture(*handle));
        }
        capture_time += timer.elapsed();
        main_log.frame(
            n,
            Some([0.0, 0.0, scene.size[0] as f32, scene.size[1] as f32]),
        );
        match panel_frame {
            Some(mut image) => {
                track::apply_mask(&mut image, crate::quick::chrome::RADIUS * scale);
                let size = layout.panel_size(&image);
                let place = layout.placement(WindowName::Panel, Some(size));
                panel_log.frame(
                    n,
                    Some([place.offset[0], place.offset[1], size[0], size[1]]),
                );
                if composite {
                    let x = (place.offset[0] * scale).round() as i64;
                    let y = (place.offset[1] * scale).round() as i64;
                    track::composite(
                        &mut main_frame,
                        &image,
                        x,
                        y,
                        crate::quick::chrome::RADIUS * scale,
                        scale,
                    );
                } else if let Some(encoder) = &mut panel_encoder {
                    let (canvas, _) = track::place_bottom_center(&image, panel_w, panel_h);
                    encoder.write(&canvas);
                }
            }
            None => {
                panel_log.frame(n, None);
                if let Some(encoder) = &mut panel_encoder {
                    encoder.write(&Frame::transparent(panel_w, panel_h));
                }
            }
        }
        if scene.stills.contains(&n) {
            write_png(&dir.join(format!("still-{n:03}.png")), &main_frame);
        }
        main_encoder.write(&main_frame);
    }
    let render_done = started.elapsed();
    let main_wait = main_encoder.finish();
    let panel_wait = panel_encoder.map(Encoder::finish);

    let mut tracks = vec![main_log.into_info("main", Some("main.mp4".into()), scene.size, None)];
    if resolved.uses_panel() {
        tracks.push(panel_log.into_info(
            "panel",
            (!composite).then(|| codec.file_name().to_owned()),
            [WIDTH as u32, MAX_HEIGHT as u32],
            Some(scene.anchor),
        ));
    }
    let scene_end = resolved.frames as f64 / f64::from(fps);
    let timing = Timing {
        version: 1,
        name: scene.name.clone(),
        fps,
        frames: resolved.frames,
        scale: scale.round() as u32,
        canvas: Canvas {
            width: scene.size[0],
            height: scene.size[1],
        },
        tracks,
        events,
        marks,
        captions: timing::caption_spans(&captions, scene_end),
    };
    std::fs::write(dir.join(format!("{}.film.json", scene.name)), timing.json())
        .expect("write the timing file");
    std::fs::write(dir.join("film.js"), timing.js()).expect("write film.js");

    println!("frames: {}", resolved.frames);
    println!("total wall time: {:.2?}", started.elapsed());
    println!("render + capture + pipe: {render_done:.2?}");
    println!(
        "mean capture per frame: {:.1} ms",
        capture_time.as_secs_f64() * 1000.0 / resolved.frames as f64
    );
    println!("ffmpeg wait after last frame (main): {main_wait:.2?}");
    if let Some(wait) = panel_wait {
        println!("ffmpeg wait after last frame (panel): {wait:.2?}");
    }
    let requests = film
        .link
        .as_ref()
        .map(|l| l.agent.log.clone())
        .unwrap_or_default();
    for (method, _) in &requests {
        println!("request: {method}");
    }
    println!("clip: {}", dir.display());
    Report {
        dir,
        timing,
        requests,
    }
}

/// Run one step at frame `n`.
#[expect(
    clippy::too_many_arguments,
    reason = "debt: group the parameters into a view struct (ARGUMENT_DEBT in source_budget_tests.rs)"
)]
fn apply_step(
    film: &mut Film,
    step: &Step,
    index: usize,
    layout: &Layout,
    ongoing: &mut Vec<Ongoing>,
    events: &mut Vec<Event>,
    marks: &mut Vec<Mark>,
    n: u64,
) {
    let window = step.window.as_str();
    let mut event = Event::new(n, step.start, "", window);
    // The target's bounds, where the step has one, in canvas pixels.
    let resolve = |film: &mut Film, target: &Target| -> ([f32; 4], Placement) {
        let handle = film.handle_of(step.window);
        let rect = film.bounds_of(step.window, target);
        let panel_size = (step.window == WindowName::Panel)
            .then(|| film.capture(handle))
            .map(|image| layout.panel_size(&image));
        (rect, layout.placement(step.window, panel_size))
    };
    let place_event = |mut event: Event, target: &Target, rect: [f32; 4], p: Placement| {
        let canvas_rect = [
            rect[0] + p.offset[0],
            rect[1] + p.offset[1],
            rect[2],
            rect[3],
        ];
        event = event.at(&target.label(), canvas_rect, p.canvas);
        event
    };
    match &step.action {
        Action::Wait | Action::End => return,
        Action::Type { text, into } => {
            event.kind = "type".into();
            event.text = Some(text.clone());
            event.until = Some(step.end);
            // The composer, or the scene's field, when it can be found, is where
            // the text goes.
            let target = into
                .clone()
                .unwrap_or_else(|| Target::Id("composer-input".into()));
            let handle = film.handle_of(step.window);
            if let Some(rect) = film.find_bounds(step.window, &target) {
                let panel_size = (step.window == WindowName::Panel)
                    .then(|| film.capture(handle))
                    .map(|image| layout.panel_size(&image));
                event = place_event(
                    event,
                    &target,
                    rect,
                    layout.placement(step.window, panel_size),
                );
            }
            ongoing.push(Ongoing {
                step: index,
                chunks: scene::type_chunks(text, step.frames),
            });
        }
        Action::Stream { text } => {
            event.kind = "stream".into();
            event.text = Some(text.clone());
            event.until = Some(step.end);
            ongoing.push(Ongoing {
                step: index,
                chunks: scene::stream_chunks(text, step.frames),
            });
        }
        Action::Press(key) => {
            event.kind = "press".into();
            event.key = Some(key.clone());
            let handle = film.handle_of(step.window);
            film.with_window(handle, |window, cx| window.press(key, cx));
        }
        Action::Click(target) | Action::Hover(target) => {
            let click = matches!(step.action, Action::Click(_));
            event.kind = if click { "click" } else { "hover" }.into();
            event.no_zoom = click && !step.zoom;
            let (rect, placement) = resolve(film, target);
            event = place_event(event, target, rect, placement);
            let handle = film.handle_of(step.window);
            film.with_window(handle, |window, cx| match target {
                Target::Id(id) if click => window.click(element_id(id), cx),
                Target::Id(id) => window.hover(element_id(id), cx),
                Target::Selector(_) => dispatch_at(window, cx, centre(rect), &step.action),
                Target::Point { point } => dispatch_at(window, cx, *point, &step.action),
            });
        }
        Action::RightClick(target) => {
            event.kind = "right_click".into();
            let (rect, placement) = resolve(film, target);
            event = place_event(event, target, rect, placement);
            let at = match target {
                Target::Point { point } => *point,
                _ => centre(rect),
            };
            let handle = film.handle_of(step.window);
            film.with_window(handle, |window, cx| {
                dispatch_at(window, cx, at, &step.action)
            });
        }
        Action::Drag(spec) => {
            event.kind = "drag".into();
            let (from, _) = resolve(film, &spec.from);
            let (rect, placement) = resolve(film, &spec.to);
            event = place_event(event, &spec.to, rect, placement);
            let at = |target: &Target, rect: [f32; 4]| match target {
                Target::Point { point } => *point,
                _ => centre(rect),
            };
            let handle = film.handle_of(step.window);
            drag(film, handle, at(&spec.from, from), at(&spec.to, rect));
        }
        Action::Scroll(spec) => {
            event.kind = "scroll".into();
            let (rect, placement) = resolve(film, &spec.target);
            event = place_event(event, &spec.target, rect, placement);
            let handle = film.handle_of(step.window);
            film.with_window(handle, |window, cx| match &spec.target {
                Target::Id(id) => window.scroll(
                    element_id(id),
                    ScrollDelta::Pixels(point(px(spec.dx), px(spec.dy))),
                    cx,
                ),
                Target::Selector(_) => dispatch_at(window, cx, centre(rect), &step.action),
                Target::Point { point } => dispatch_at(window, cx, *point, &step.action),
            });
        }
        Action::QuickOpen => {
            event.kind = "quick_open".into();
            let host = film.host.clone().expect("the world has a quick host");
            film.cx
                .update(|cx| host.update(cx, |host, cx| host.show(cx)));
            film.cx.run_until_parked();
            let (handle, panel) = film.panel().expect("the panel opened");
            // The panel's composer takes the keyboard focus.
            film.with_window(handle, |window, cx| {
                let pane = panel.read(cx).pane_for_test().clone();
                pane.update(cx, |pane, cx| pane.focus_composer(window, cx));
            });
        }
        Action::QuickClose => {
            event.kind = "quick_close".into();
            let host = film.host.clone().expect("the world has a quick host");
            film.cx
                .update(|cx| host.update(cx, |host, cx| host.hide(cx)));
            film.cx.run_until_parked();
        }
        Action::ToolCall(call) => {
            event.kind = "tool_call".into();
            event.text = Some(call.title.clone());
            film.agent_out(|agent| vec![agent.tool_call(call)]);
        }
        Action::State(state) => {
            event.kind = "state".into();
            event.text = Some(state.clone());
            film.agent_out(|agent| vec![agent.state(state)]);
        }
        Action::EndTurn(reason) => {
            event.kind = "end_turn".into();
            event.text = Some(reason.clone());
            film.agent_out(|agent| agent.end_turn(reason));
        }
        Action::Notify(spec) => {
            event.kind = "notify".into();
            event.text = Some(spec.method.clone());
            film.agent_out(|agent| vec![agent.notify(spec)]);
        }
        Action::Mark(spec) => {
            let (rect, placement) = resolve(film, &spec.target);
            let marked = place_event(event, &spec.target, rect, placement);
            marks.push(Mark {
                name: spec.name.clone(),
                frame: n,
                window: window.to_owned(),
                rect: marked.rect.expect("a mark has bounds"),
                pct: marked.pct.expect("a mark has bounds"),
            });
            return;
        }
    }
    events.push(event);
}

/// A scene path: relative to the repository root, or absolute.
fn scene_path(path: &str) -> PathBuf {
    let path = Path::new(path);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(path)
    }
}

fn film_file(path: &Path) -> Report {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("read the scene {}: {e}", path.display()));
    let resolved = scene::parse(&text, agent_env().as_deref())
        .unwrap_or_else(|e| panic!("scene {}: {e}", path.display()));
    film(&resolved)
}

/// Film the scene at `$QMT_FILM_SCENE` (a path relative to the repository
/// root, or absolute) into `$QMT_FILM_OUT/<name>/`.
#[test]
#[ignore = "films a demo clip; needs ffmpeg and QMT_FILM_SCENE"]
fn film_scene() {
    let path = std::env::var("QMT_FILM_SCENE").expect(
        "set QMT_FILM_SCENE to a scene file, e.g. crates/querymt-gpui/film/scenes/smoke.toml",
    );
    film_file(&scene_path(&path));
}

/// The change's own end-to-end check: films `film/scenes/smoke.toml`.
#[test]
#[ignore = "films a demo clip; needs ffmpeg"]
fn smoke_scene() {
    let report = film_file(&Path::new(env!("CARGO_MANIFEST_DIR")).join("film/scenes/smoke.toml"));
    let timing = &report.timing;
    assert_eq!(timing.name, "smoke");
    assert!(report.dir.join("main.mp4").is_file());
    assert!(report.dir.join("smoke.film.json").is_file());
    assert!(report.dir.join("film.js").is_file());
    assert!(
        timing
            .events
            .iter()
            .any(|e| e.kind == "click" && e.rect.is_some())
    );
    assert!(
        timing
            .events
            .iter()
            .any(|e| e.kind == "type" && e.until.is_some())
    );
    // The prompt went out through the composer's real send path.
    assert!(report.requests.iter().any(|(m, _)| m == "session/prompt"));
}

/// A driver selector finds an element through the film harness, as it does in the running
/// app: by id, and (the composer's input is labelled) by role; a miss is an error.
#[test]
fn a_selector_target_resolves_through_the_driver() {
    let text = r#"
version = 1
name = "selector"
[world]
cwd = "/w"
session = { id = "film", title = "Film" }
[[step]]
at = 1.0
end = true
"#;
    let resolved = scene::parse(text, None).expect("valid");
    let mut film = open(&resolved);
    film.draw(film.main);
    let by_id = film
        .selector_bounds(WindowName::Main, "id:composer-input")
        .expect("id:composer-input");
    assert!(by_id[2] > 0.0 && by_id[3] > 0.0, "{by_id:?}");
    let exact = film.with_window(film.main, |window, _| {
        rect_of(window.find(element_id("composer-input")).bounds())
    });
    assert_eq!(by_id, exact, "the driver and the exact lookup agree");
    let miss = film
        .selector_bounds(WindowName::Main, "label:\"No such element\"")
        .expect_err("nothing has that label");
    assert!(miss.contains("no element matches"), "{miss}");
}

/// A kit `Button` registers itself under its own id: a scene or a test targets
/// `mesh-confirm-ok`, not a wrapper div.
#[gpui_kit::test]
fn a_kit_button_is_found_by_its_own_id(cx: &mut gpui_kit::TestAppContext) {
    struct Probe;
    impl gpui_kit::Render for Probe {
        fn render(
            &mut self,
            _: &mut gpui_kit::Window,
            _: &mut gpui_kit::Context<Self>,
        ) -> impl gpui_kit::IntoElement {
            crate::ui::kit::button("probe").label("Go")
        }
    }
    cx.update(gpui_kit::init);
    let (handle, _) = crate::ui::test_window::open(cx, None, |_, cx| cx.new(|_| Probe));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find(element_id("probe")).is_some());
    })
    .expect("the window is open");
}

/// The composer can be targeted by id.
#[test]
fn the_composer_has_an_element_id() {
    let text = r#"
version = 1
name = "composer-id"
[world]
cwd = "/w"
session = { id = "film", title = "Film" }
[[step]]
at = 1.0
end = true
"#;
    let resolved = scene::parse(text, None).expect("valid");
    let mut film = open(&resolved);
    film.draw(film.main);
    let found = film.with_window(film.main, |window, _| {
        window.try_find(element_id("composer-input")).is_some()
    });
    assert!(found, "try_find(\"composer-input\") after one frame");
}

/// Capture the real picker with grant-only, host-only, combined and blocked rows.
#[test]
#[ignore = "writes review screenshots"]
fn remote_usage_previews() {
    for theme in ["dark", "light"] {
        let scene = format!(
            "version=1\nname=\"remote-usage\"\nsize=[960,690]\ntheme=\"{theme}\"\n[world]\ncwd=\"/fixture\"\n[[step]]\nat=1.0\nend=true"
        );
        let mut film = open(&scene::parse(&scene, None).unwrap());
        film.store.update(&mut film.cx, |s, cx| {
            crate::store::remote_usage::fixtures::seed(s, AGENT, crate::util::now_ms());
            cx.notify();
        });
        film.draw(film.main);
        film.with_window(film.main, |w, cx| w.press("ctrl-m", cx));
        film.draw(film.main);
        film.draw(film.main);
        let dir = scene_path("target/account-ui-preview");
        std::fs::create_dir_all(&dir).unwrap();
        let shot = film.capture(film.main);
        assert!(shot.width <= 2000 && shot.height <= 2000);
        write_png(&dir.join(format!("remote-picker-{theme}.png")), &shot);
    }
}

/// Capture the live session approval card through the GPUI Kit driver.
#[test]
#[ignore = "writes review screenshots"]
fn approval_card_previews() {
    let dir = PathBuf::from(std::env::var_os("QMT_PREVIEW_OUT").expect("QMT_PREVIEW_OUT"));
    std::fs::create_dir_all(&dir).unwrap();
    let script = "set -eu\n\nfor report in summary details; do\n    printf 'Checking %s\\n' \"$report\"\n    printf 'No files changed\\n'\ndone\n\nprintf 'Review complete\\n'\n";
    for theme in ["light", "dark"] {
        let scene = format!(
            "version=1\nname=\"approval-card\"\nsize=[960,720]\ntheme=\"{theme}\"\n\
             [world]\ncwd=\"/workspace\"\nsession={{id=\"film\",title=\"Review report script\"}}\n\
             [[step]]\nat=1.0\nend=true"
        );
        let mut film = open(&scene::parse(&scene, None).unwrap());
        film.store.update(&mut film.cx, |s, cx| {
            s.request_for_test(
                AGENT,
                901,
                "session/request_permission",
                json!({
                    "sessionId": "film",
                    "toolCall": { "toolCallId": "preview", "title": "Run shell", "kind": "execute",
                        "rawInput": { "command": script, "cwd": "/workspace", "timeout": 30 } },
                    "options": [
                        { "optionId": "allow", "name": "Allow once", "kind": "allow_once" },
                        { "optionId": "reject", "name": "Reject", "kind": "reject_once" }
                    ]
                }),
                cx,
            );
        });
        for _ in 0..3 {
            film.cx.run_until_parked();
            film.draw(film.main);
        }
        let path = dir.join(format!("{theme}.png"));
        let command = format!("screenshot '{}'", path.display());
        let reply = film
            .cx
            .update(|cx| film.driver.execute(&command, cx))
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&reply).unwrap()["ok"],
            true,
            "{reply}"
        );
    }
}

/// Capture the stepped question card: the session pane's card and the Inbox
/// card on the first question, the last question (Submit), the second after
/// going back, and a single question. `QMT_PREVIEW_OUT` names the directory.
#[test]
#[ignore = "writes review screenshots"]
fn question_stepper_previews() {
    let dir = std::env::var_os("QMT_PREVIEW_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| scene_path("../../target/question-stepper-preview"));
    std::fs::create_dir_all(&dir).unwrap();
    let choices = |labels: &[(&str, &str)]| -> serde_json::Value {
        labels
            .iter()
            .map(|(l, d)| json!({ "const": l, "title": l, "_meta": { "querymt": { "description": d } } }))
            .collect()
    };
    let database = json!({ "type": "string", "title": "Database",
        "description": "Which database should the cache use?",
        "oneOf": choices(&[("Postgres", "Shared server, already deployed"),
                           ("SQLite", "One file next to the service")]) });
    let three = json!({
        "sessionId": "film", "mode": "form", "message": "Please answer 3 questions.",
        "requestedSchema": { "type": "object", "properties": {
            "q0": database,
            "q1": { "type": "array", "title": "Targets", "description": "Which targets should CI build?",
                    "items": { "anyOf": choices(&[("Linux", "x86_64 and aarch64"),
                                                  ("macOS", "Apple silicon"),
                                                  ("Windows", "x86_64 MSVC")]) } },
            "q2": { "type": "string", "title": "Licence", "description": "Which licence for the new crate?",
                    "oneOf": choices(&[("MIT", "Same as the workspace"),
                                       ("Apache-2.0", "With the patent grant")]) },
        }, "required": ["q0", "q1", "q2"] },
        "_meta": { "querymt": { "elicitation_id": "preview-three", "source": "builtin:question" } }
    });
    let single = json!({
        "sessionId": "film", "mode": "form", "message": "Which database should the cache use?",
        "requestedSchema": { "type": "object", "properties": { "q0": database }, "required": ["q0"] },
        "_meta": { "querymt": { "elicitation_id": "preview-single", "source": "builtin:question" } }
    });
    let set = |film: &mut Film, key: &str, field: usize, value: serde_json::Value| {
        let draft = crate::store::requests::FieldDraft {
            value,
            custom: None,
        };
        film.store
            .update(&mut film.cx, |s, cx| s.set_draft(key, field, draft, cx));
    };
    let shoot = |film: &mut Film, name: &str| {
        for _ in 0..3 {
            film.cx.run_until_parked();
            film.draw(film.main);
        }
        let shot = film.capture(film.main);
        write_png(&dir.join(format!("{name}.png")), &shot);
    };
    for theme in ["dark", "light"] {
        let scene = format!(
            "version=1\nname=\"question-stepper\"\nsize=[960,820]\ntheme=\"{theme}\"\n\
             [world]\ncwd=\"/fixture\"\nsession = {{ id = \"film\", title = \"Choose the cache\" }}\n\
             [[step]]\nat=1.0\nend=true"
        );
        let resolved = scene::parse(&scene, None).unwrap();
        let mut film = open(&resolved);
        film.store.update(&mut film.cx, |s, cx| {
            s.request_for_test(AGENT, 901, "elicitation/create", three.clone(), cx)
        });
        let key = film
            .store
            .read_with(&film.cx, |s, _| s.requests()[0].key.clone());
        shoot(&mut film, &format!("session-pane-first-{theme}"));

        let app = film.app.clone();
        app.update(&mut film.cx, |app, cx| {
            app.show_page_for_test(Page::Inbox, cx)
        });
        shoot(&mut film, &format!("inbox-first-{theme}"));

        set(&mut film, &key, 0, json!("SQLite"));
        set(&mut film, &key, 1, json!(["Linux", "macOS"]));
        app.update(&mut film.cx, |app, cx| app.inbox_step_for_test(&key, 2, cx));
        shoot(&mut film, &format!("inbox-last-submit-{theme}"));

        app.update(&mut film.cx, |app, cx| app.inbox_step_for_test(&key, 1, cx));
        shoot(&mut film, &format!("inbox-second-after-back-{theme}"));

        let mut film = open(&resolved);
        film.store.update(&mut film.cx, |s, cx| {
            s.request_for_test(AGENT, 902, "elicitation/create", single.clone(), cx)
        });
        let app = film.app.clone();
        app.update(&mut film.cx, |app, cx| {
            app.show_page_for_test(Page::Inbox, cx)
        });
        shoot(&mut film, &format!("inbox-single-{theme}"));

        // Selected rows in the session pane: a single question with its
        // choice, and a stepped card on its several-choices question.
        let mut film = open(&resolved);
        film.store.update(&mut film.cx, |s, cx| {
            s.request_for_test(AGENT, 904, "elicitation/create", single.clone(), cx)
        });
        let key = film
            .store
            .read_with(&film.cx, |s, _| s.requests()[0].key.clone());
        set(&mut film, &key, 0, json!("SQLite"));
        shoot(&mut film, &format!("session-pane-single-selected-{theme}"));

        let mut film = open(&resolved);
        film.store.update(&mut film.cx, |s, cx| {
            s.request_for_test(AGENT, 905, "elicitation/create", three.clone(), cx)
        });
        let key = film
            .store
            .read_with(&film.cx, |s, _| s.requests()[0].key.clone());
        set(&mut film, &key, 0, json!("SQLite"));
        set(&mut film, &key, 1, json!(["Linux", "Windows"]));
        let app = film.app.clone();
        app.update(&mut film.cx, |app, cx| {
            app.session_step_for_test(&key, 1, cx)
        });
        shoot(&mut film, &format!("session-pane-multi-selected-{theme}"));

        // A long question that wraps, in a narrow and a wide window: the
        // progress bar stays above the text.
        let mut long = three.clone();
        long["requestedSchema"]["properties"]["q0"]["description"] = json!(
            "Which database should the cache use, given that the service already talks to a \
             shared Postgres server, runs on small machines with little memory, and has to keep \
             working while the network is down for several minutes at a time?"
        );
        for (width, name) in [(720, "narrow"), (1440, "wide")] {
            let scene = format!(
                "version=1\nname=\"question-stepper\"\nsize=[{width},820]\ntheme=\"{theme}\"\n\
                 [world]\ncwd=\"/fixture\"\nsession = {{ id = \"film\", title = \"Choose the cache\" }}\n\
                 [[step]]\nat=1.0\nend=true"
            );
            let mut film = open(&scene::parse(&scene, None).unwrap());
            film.store.update(&mut film.cx, |s, cx| {
                s.request_for_test(AGENT, 903, "elicitation/create", long.clone(), cx)
            });
            shoot(&mut film, &format!("session-pane-long-{name}-{theme}"));
            let app = film.app.clone();
            app.update(&mut film.cx, |app, cx| {
                app.show_page_for_test(Page::Inbox, cx)
            });
            shoot(&mut film, &format!("inbox-long-{name}-{theme}"));
        }
    }
}
