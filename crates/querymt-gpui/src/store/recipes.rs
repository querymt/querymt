//! Recipes in the store (design D12): what the agent lists on a model entry, the downloads
//! this app started, the one pick that waits for a download, and the requests the picker makes
//! (`querymt/recipes/*`). Everything is behind `supports_recipes`.

use std::collections::HashMap;

use gpui_kit::*;
use serde_json::{Value, json};

use super::{AgentsStore, Model};
use crate::rpc::RpcError;
use crate::session::open::{OpenSession, SessionKey};
use crate::store::delegates::{Route, RouteChange};

/// The method whose advertisement turns every recipe feature on.
pub(crate) const PREVIEW: &str = "querymt/recipes/preview";
/// The progress notification of a download.
pub(crate) const PROGRESS: &str = "querymt/recipes/downloadProgress";

/// The `recipe` object of a model entry.
#[derive(Clone, Debug, PartialEq, Default)]
pub(crate) struct RecipeInfo {
    pub id: String,
    pub title: String,
    /// `production`, `caveats` or `experimental`.
    pub status: String,
    pub origin: String,
    /// `yes`, `no` or `unknown`.
    pub fit: String,
    pub fit_reason: Option<String>,
    /// `ready`, `missing` or `downloading`.
    pub state: String,
    pub size_bytes: Option<u64>,
    pub caveat_count: u32,
    pub model_file: String,
    /// The Hugging Face repository of the model file (empty from an agent that does not say).
    pub model_repo: String,
    /// `(id, name)` on the entry of a variant.
    pub variant: Option<(String, String)>,
    /// `(bytes_done, bytes_total)` while the agent says it downloads.
    pub download: Option<(u64, Option<u64>)>,
    /// The provider type the recipe is for (`llama_cpp`, `llama_cpp+club3090`).
    pub provider_type: String,
    /// `supported`, `unsupported` or `unknown`: whether this row's provider's build takes
    /// every option of the recipe.
    pub support: String,
    /// Why the provider does not support the recipe, naming the option.
    pub support_reason: Option<String>,
    /// The artifact of a provider build this recipe pins, when this row is for it.
    pub pin: Option<RecipePin>,
}

/// The `pin` of a recipe entry or of a preview target.
#[derive(Clone, Debug, PartialEq, Default)]
pub(crate) struct RecipePin {
    pub artifact: String,
    /// The signer the recipe names.
    pub signer: Option<String>,
    pub trusted: bool,
}

impl RecipePin {
    pub(crate) fn parse(v: &Value) -> Option<Self> {
        Some(Self {
            artifact: v.get("artifact")?.as_str()?.to_owned(),
            signer: v.get("signer").and_then(Value::as_str).map(str::to_owned),
            trusted: v.get("trusted").and_then(Value::as_bool).unwrap_or(false),
        })
    }
}

impl RecipeInfo {
    fn parse(v: &Value) -> Option<Self> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        Some(Self {
            id: s("id")?,
            title: s("title").unwrap_or_default(),
            status: s("status").unwrap_or_default(),
            origin: s("origin").unwrap_or_default(),
            fit: s("fit").unwrap_or_else(|| "unknown".into()),
            fit_reason: s("fit_reason"),
            state: s("state").unwrap_or_else(|| "missing".into()),
            size_bytes: v.get("size_bytes").and_then(Value::as_u64),
            caveat_count: v
                .get("caveat_count")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(0),
            model_file: s("model_file").unwrap_or_default(),
            model_repo: s("model_repo").unwrap_or_default(),
            variant: v.get("variant").and_then(|variant| {
                Some((
                    variant.get("id")?.as_str()?.to_owned(),
                    variant.get("name")?.as_str()?.to_owned(),
                ))
            }),
            download: v.get("download").map(|d| {
                (
                    d.get("bytes_done").and_then(Value::as_u64).unwrap_or(0),
                    d.get("bytes_total").and_then(Value::as_u64),
                )
            }),
            provider_type: s("provider_type").unwrap_or_default(),
            support: s("support").unwrap_or_else(|| "supported".into()),
            support_reason: s("support_reason"),
            pin: v.get("pin").and_then(RecipePin::parse),
        })
    }

    /// A recipe another mesh node holds (`origin = "peer"`): the node's own state and fit, as it
    /// sent them. The row is read-only here: nothing is downloaded, trusted or changed on that
    /// node, and no file, repository or size is known.
    pub fn is_peer(&self) -> bool {
        self.origin == "peer"
    }

    /// The provider's build does not support the recipe: the row has no action.
    pub fn unsupported(&self) -> bool {
        self.support == "unsupported"
    }

    /// The pin of a provider build the host has not been told to trust.
    pub fn untrusted_pin(&self) -> Option<&RecipePin> {
        self.pin.as_ref().filter(|pin| !pin.trusted)
    }

    /// The row title: the recipe's, followed by the variant's name.
    pub fn row_title(&self) -> String {
        match &self.variant {
            Some((_, name)) => format!("{} · {name}", self.title),
            None => self.title.clone(),
        }
    }
}

impl Model {
    /// The recipe this entry stands for (`source = "recipe"`).
    pub(crate) fn recipe(&self) -> Option<RecipeInfo> {
        self.raw.get("recipe").and_then(RecipeInfo::parse)
    }

    /// One text of the `recipe` object, without reading all of it (rows look at every entry).
    pub(crate) fn recipe_text(&self, key: &str) -> Option<&str> {
        self.raw.get("recipe")?.get(key)?.as_str()
    }

    /// The model id of the recipe a cached file runs with.
    pub(crate) fn default_recipe(&self) -> Option<String> {
        self.raw
            .get("default_recipe")
            .and_then(Value::as_str)
            .map(str::to_owned)
    }

    /// The agent says recipes apply to this entry's provider (cached files only).
    pub(crate) fn takes_recipes(&self) -> bool {
        self.raw
            .get("takes_recipes")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    /// A cached GGUF file (the entries a recipe can cover).
    pub(crate) fn is_cached_file(&self) -> bool {
        self.raw.get("source").and_then(Value::as_str) == Some("cached")
    }
}

/// What the app knows of one recipe's download beyond the model list.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum DownloadView {
    Downloading { done: u64, total: Option<u64> },
    Failed(String),
    NoSpace { needed: u64, free: u64 },
}

/// How a recipe row is drawn.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum RowState {
    Ready,
    Missing,
    Downloading { done: u64, total: Option<u64> },
    Failed(String),
    NoSpace { needed: u64, free: u64 },
}

/// What the picker was choosing for when a download was started.
#[derive(Clone)]
pub(crate) enum PickTarget {
    /// The model of a session, which was `base` (a selection key) then.
    Session {
        session: Entity<OpenSession>,
        base: Option<String>,
    },
    /// The model new sessions get in `mode`, which was `base` then.
    Launch { mode: String, base: Option<String> },
    /// The route of `delegate` in the session `owner`, which was `base` then.
    Delegate {
        owner: SessionKey,
        delegate: String,
        base: Option<String>,
    },
}

impl PickTarget {
    /// Whether `self` and `other` choose for the same thing (session, mode or delegate),
    /// whatever its model was then.
    pub(crate) fn same_target(&self, other: &PickTarget) -> bool {
        match (self, other) {
            (Self::Session { session: a, .. }, Self::Session { session: b, .. }) => {
                a.entity_id() == b.entity_id()
            }
            (Self::Launch { mode: a, .. }, Self::Launch { mode: b, .. }) => a == b,
            (
                Self::Delegate {
                    owner: a,
                    delegate: da,
                    ..
                },
                Self::Delegate {
                    owner: b,
                    delegate: db,
                    ..
                },
            ) => a == b && da == db,
            _ => false,
        }
    }
}

/// The one pick that completes when a download does.
#[derive(Clone)]
pub(crate) struct PendingPick {
    pub recipe_id: String,
    /// Selection key of the recipe or variant to choose.
    pub key: String,
    pub target: PickTarget,
    /// For a delegate of the session that is starting: one picked during the
    /// start is for the session after it.
    pub starting: bool,
}

/// A line for the notification shown when a download ends with the picker closed.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RecipeNotice {
    pub text: String,
    pub failed: bool,
}

/// Per agent.
#[derive(Default)]
pub struct RecipeState {
    pub(crate) downloads: HashMap<String, DownloadView>,
    pub(crate) pending: Option<PendingPick>,
    /// Downloads this app started: recipe id -> title.
    pub(crate) started: HashMap<String, String>,
    pub(crate) notices: Vec<RecipeNotice>,
    /// What each recipe sets, by id; `None` while it is read, or when it could not be.
    pub(super) settings: HashMap<String, Option<super::recipe_settings::RecipeSettings>>,
}

/// A failed request, as the picker shows it.
#[derive(Clone, Debug, PartialEq, Default)]
pub(crate) struct CallError {
    pub message: String,
    /// The stable code of the agent's `error` (`recipe_exists`, `not_enough_disk_space` ...).
    pub code: Option<String>,
    pub data: Value,
}

impl CallError {
    fn from_rpc(e: &RpcError) -> Self {
        let data = e
            .raw()
            .and_then(|raw| raw.get("data"))
            .cloned()
            .unwrap_or(Value::Null);
        let message = data
            .get("message")
            .and_then(Value::as_str)
            .map_or_else(|| e.to_string(), str::to_owned);
        Self {
            message,
            code: data.get("error").and_then(Value::as_str).map(str::to_owned),
            data,
        }
    }
}

/// `14.4 GB` for 15,408,000,000 bytes: binary units, one decimal rounded up, no trailing `.0`.
pub(crate) fn size_text(bytes: u64) -> String {
    // Rounded up: the figure is what the download needs.
    sized(bytes, |x| (x - 1e-6).ceil())
}

/// Free space, as [`size_text`] but rounded down, so it never reads as more than there is.
pub(crate) fn free_size_text(bytes: u64) -> String {
    sized(bytes, |x| (x + 1e-6).floor())
}

fn sized(bytes: u64, round: impl Fn(f64) -> f64) -> String {
    let gib = bytes as f64 / (1u64 << 30) as f64;
    if gib >= 1.0 {
        let rounded = round(gib * 10.0) / 10.0;
        let text = format!("{rounded:.1}");
        format!("{} GB", text.strip_suffix(".0").unwrap_or(&text))
    } else {
        format!("{:.0} MB", bytes as f64 / (1u64 << 20) as f64)
    }
}

impl AgentsStore {
    /// Whether the agent advertises the recipe methods.
    pub(crate) fn supports_recipes(&self, agent: &str) -> bool {
        self.runtime(agent)
            .is_some_and(|rt| rt.supports_method(PREVIEW))
    }

    /// The recipe that downloads, with its title: the agent's own state (another client may have
    /// started it) or a download of this app.
    pub(crate) fn recipe_downloading(&self, agent: &str) -> Option<(String, String)> {
        let rt = self.runtime(agent)?;
        if let Some((id, _)) = rt
            .models_state
            .recipes
            .downloads
            .iter()
            .find(|(_, v)| matches!(v, DownloadView::Downloading { .. }))
        {
            let title = rt
                .models_state
                .models
                .iter()
                .filter_map(Model::recipe)
                .find(|r| r.id == *id)
                .map_or_else(|| id.clone(), |r| r.title);
            return Some((id.clone(), title));
        }
        rt.models_state
            .models
            .iter()
            .filter(|m| m.recipe_text("state") == Some("downloading"))
            .find_map(Model::recipe)
            .map(|r| (r.id, r.title))
    }

    /// How many providers list the recipe `id`: its rows show the provider's name when more
    /// than one does.
    ///
    /// Only the rows of one node are counted (`node_id`: `None` for the agent's own): the same
    /// id on a peer is another recipe, not another provider of this one.
    pub(crate) fn recipe_provider_count(
        &self,
        agent: &str,
        id: &str,
        node_id: Option<&str>,
    ) -> usize {
        let mut providers: Vec<&str> = self
            .models(agent)
            .iter()
            .filter(|m| m.node_id.as_deref() == node_id)
            .filter(|m| m.recipe_text("id") == Some(id))
            .map(|m| m.provider.as_str())
            .collect();
        providers.sort_unstable();
        providers.dedup();
        providers.len()
    }

    /// The agent trusts `artifact`: its rows say so until the list is read again.
    pub(crate) fn mark_pin_trusted(&mut self, agent: &str, artifact: &str) {
        let Some(rt) = self.runtime.get_mut(agent) else {
            return;
        };
        for model in &mut rt.models_state.models {
            let pin = model.raw.pointer_mut("/recipe/pin");
            if let Some(pin) = pin
                && pin.get("artifact").and_then(Value::as_str) == Some(artifact)
            {
                pin["trusted"] = json!(true);
            }
        }
    }

    /// The state a recipe row shows.
    pub(crate) fn recipe_row_state(&self, agent: &str, info: &RecipeInfo) -> RowState {
        // A peer's recipe is what the peer said: a download of this app, of a recipe with the
        // same id on this node, says nothing about it.
        if info.is_peer() {
            return match info.state.as_str() {
                "ready" => RowState::Ready,
                _ => RowState::Missing,
            };
        }
        let own = self
            .runtime(agent)
            .and_then(|rt| rt.models_state.recipes.downloads.get(&info.id));
        match own {
            Some(DownloadView::Downloading { done, total }) => {
                return RowState::Downloading {
                    done: *done,
                    total: total.or(info.size_bytes),
                };
            }
            Some(DownloadView::Failed(cause)) if info.state != "ready" => {
                return RowState::Failed(cause.clone());
            }
            Some(DownloadView::NoSpace { needed, free }) if info.state != "ready" => {
                return RowState::NoSpace {
                    needed: *needed,
                    free: *free,
                };
            }
            _ => {}
        }
        match info.state.as_str() {
            "ready" => RowState::Ready,
            "downloading" => {
                let (done, total) = info.download.unwrap_or((0, None));
                RowState::Downloading {
                    done,
                    total: total.or(info.size_bytes),
                }
            }
            _ => RowState::Missing,
        }
    }

    /// Ask the agent to download `recipe_id`. `target` is what to choose when it completes.
    /// `false` when another recipe is downloading (nothing is sent).
    pub(crate) fn start_recipe_download(
        &mut self,
        agent: &str,
        recipe: &RecipeInfo,
        key: String,
        target: Option<PickTarget>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self
            .recipe_downloading(agent)
            .is_some_and(|(running, _)| running != recipe.id)
        {
            return false;
        }
        let Some(rt) = self.runtime.get_mut(agent) else {
            return false;
        };
        let Some(rpc) = rt.connection.rpc.clone() else {
            return false;
        };
        let id = recipe.id.clone();
        rt.models_state.recipes.downloads.insert(
            id.clone(),
            DownloadView::Downloading {
                done: 0,
                total: recipe.size_bytes,
            },
        );
        rt.models_state
            .recipes
            .started
            .insert(id.clone(), recipe.title.clone());
        rt.models_state.recipes.pending = target.map(|target| PendingPick {
            recipe_id: id.clone(),
            key,
            target,
            starting: false,
        });
        cx.notify();
        let (agent, generation) = (agent.to_string(), rt.connection.generation);
        let request = rpc.request_detailed("_querymt/recipes/download", json!({ "id": id }));
        let task = cx.spawn(async move |this, cx| {
            let result = request.await;
            let _ = this.update(cx, |s, cx| {
                if s.live(&agent, generation).is_none() {
                    return;
                }
                match result {
                    Ok(answer) => {
                        if answer.get("state").and_then(Value::as_str) == Some("ready") {
                            s.recipe_download_completed(&agent, &id, cx);
                        }
                    }
                    Err(e) => s.recipe_download_refused(&agent, &id, &CallError::from_rpc(&e)),
                }
                cx.notify();
            });
        });
        rt.connection.tasks.push(task);
        true
    }

    /// The agent refused to start (or continue) the download of `id`.
    fn recipe_download_refused(&mut self, agent: &str, id: &str, error: &CallError) {
        let Some(rt) = self.runtime.get_mut(agent) else {
            return;
        };
        let view = match error.code.as_deref() {
            Some("not_enough_disk_space") => DownloadView::NoSpace {
                needed: error
                    .data
                    .get("needed_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                free: error
                    .data
                    .get("free_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            },
            _ => DownloadView::Failed(error.message.clone()),
        };
        rt.models_state
            .recipes
            .downloads
            .insert(id.to_string(), view);
        rt.models_state.recipes.started.remove(id);
        if rt
            .models_state
            .recipes
            .pending
            .as_ref()
            .is_some_and(|p| p.recipe_id == id)
        {
            rt.models_state.recipes.pending = None;
        }
    }

    /// The download of `id` is complete: choose the recipe when a pick waits for it and nothing
    /// else was chosen meanwhile, and note it for the notification.
    fn recipe_download_completed(&mut self, agent: &str, id: &str, cx: &mut Context<Self>) {
        let Some(rt) = self.runtime.get_mut(agent) else {
            return;
        };
        rt.models_state.recipes.downloads.remove(id);
        let title = rt.models_state.recipes.started.remove(id);
        let pending = rt
            .models_state
            .recipes
            .pending
            .take_if(|p| p.recipe_id == id);
        let mut chosen = false;
        if let Some(pending) = pending {
            chosen = self.apply_pending_pick(agent, &pending, cx);
        }
        if let Some(title) = title
            && let Some(rt) = self.runtime.get_mut(agent)
        {
            rt.models_state.recipes.notices.push(RecipeNotice {
                text: if chosen {
                    format!("\"{title}\" is ready and now in use.")
                } else {
                    format!("\"{title}\" is ready.")
                },
                failed: false,
            });
        }
        self.reload_models(agent, cx);
    }

    /// Choose the pending recipe for its target, unless the target's model changed since.
    fn apply_pending_pick(
        &mut self,
        agent: &str,
        pending: &PendingPick,
        cx: &mut Context<Self>,
    ) -> bool {
        match &pending.target {
            PickTarget::Session { session, base } => {
                let now = self.session_model_key(&session.read(cx).view);
                if now != *base {
                    return false;
                }
                self.set_session_option(session, "model", &pending.key, cx);
                true
            }
            PickTarget::Launch { mode, base } => {
                let now = self.launch_model(agent, mode).map(Model::key);
                if now != *base {
                    return false;
                }
                self.choose_launch_model(agent, mode, pending.key.clone(), cx);
                true
            }
            PickTarget::Delegate {
                owner,
                delegate,
                base,
            } => {
                if self.delegate_route_key(owner, delegate) != *base {
                    return false;
                }
                let Some(model) =
                    super::find_model(self.models(owner.agent.as_str()), &pending.key)
                else {
                    return false;
                };
                let change = RouteChange {
                    route: Some(Route::of(model)),
                    reasoning: None,
                };
                self.set_delegate_route(owner, delegate, change, cx);
                true
            }
        }
    }

    /// The user chose another model for `target`: the pick that waits for a download for that
    /// same target no longer applies. A pick waiting for another target is kept. (The download
    /// itself goes on.)
    pub(crate) fn forget_pending_pick(&mut self, agent: &str, target: &PickTarget) {
        if let Some(rt) = self.runtime.get_mut(agent) {
            rt.models_state
                .recipes
                .pending
                .take_if(|p| p.target.same_target(target));
        }
    }

    /// What is chosen for `target` when the recipe that downloads is ready.
    pub(crate) fn pending_pick_key(&self, agent: &str, target: &PickTarget) -> Option<String> {
        let pending = self.runtime(agent)?.models_state.recipes.pending.as_ref()?;
        pending
            .target
            .same_target(target)
            .then(|| pending.key.clone())
    }

    /// The user marked another variant (`key`) of the recipe `id` that downloads for
    /// `target`: it is chosen in place of the one the download was started with.
    pub(crate) fn change_pending_pick(
        &mut self,
        agent: &str,
        id: &str,
        target: &PickTarget,
        key: String,
    ) {
        if let Some(rt) = self.runtime.get_mut(agent)
            && let Some(pending) = rt.models_state.recipes.pending.as_mut()
            && pending.recipe_id == id
            && pending.target.same_target(target)
        {
            pending.key = key;
        }
    }

    /// Stop the download of `id` (the row's button, Cmd/Ctrl+Backspace). The recipe is not
    /// chosen.
    pub(crate) fn cancel_recipe_download(&mut self, agent: &str, id: &str, cx: &mut Context<Self>) {
        let Some(rt) = self.runtime.get_mut(agent) else {
            return;
        };
        rt.models_state.recipes.downloads.remove(id);
        rt.models_state.recipes.started.remove(id);
        if rt
            .models_state
            .recipes
            .pending
            .as_ref()
            .is_some_and(|p| p.recipe_id == id)
        {
            rt.models_state.recipes.pending = None;
        }
        if let Some(rpc) = rt.connection.rpc.clone() {
            let request = rpc.request("_querymt/recipes/cancelDownload", json!({ "id": id }));
            let task = cx.spawn(async move |_, _| {
                let _ = request.await;
            });
            rt.connection.tasks.push(task);
        }
        cx.notify();
    }

    /// `querymt/recipes/downloadProgress` from `agent`.
    pub(crate) fn on_recipe_progress(
        &mut self,
        agent: &str,
        params: &Value,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = params.get("id").and_then(Value::as_str) else {
            return;
        };
        let state = params.get("state").and_then(Value::as_str).unwrap_or("");
        let done = params
            .get("bytes_done")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let total = params.get("bytes_total").and_then(Value::as_u64);
        match state {
            "downloading" => {
                if let Some(rt) = self.runtime.get_mut(agent) {
                    rt.models_state
                        .recipes
                        .downloads
                        .insert(id.to_string(), DownloadView::Downloading { done, total });
                }
            }
            "completed" => self.recipe_download_completed(agent, id, cx),
            "failed" => {
                let cause = params
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown cause")
                    .to_string();
                if let Some(rt) = self.runtime.get_mut(agent) {
                    if let Some(title) = rt.models_state.recipes.started.remove(id) {
                        rt.models_state.recipes.notices.push(RecipeNotice {
                            text: format!("Download of \"{title}\" failed: {cause}"),
                            failed: true,
                        });
                    }
                    if rt
                        .models_state
                        .recipes
                        .pending
                        .as_ref()
                        .is_some_and(|p| p.recipe_id == id)
                    {
                        rt.models_state.recipes.pending = None;
                    }
                    rt.models_state
                        .recipes
                        .downloads
                        .insert(id.to_string(), DownloadView::Failed(cause));
                }
            }
            "cancelled" => {
                if let Some(rt) = self.runtime.get_mut(agent) {
                    rt.models_state.recipes.downloads.remove(id);
                    rt.models_state.recipes.started.remove(id);
                    if rt
                        .models_state
                        .recipes
                        .pending
                        .as_ref()
                        .is_some_and(|p| p.recipe_id == id)
                    {
                        rt.models_state.recipes.pending = None;
                    }
                }
            }
            _ => return,
        }
        cx.notify();
    }

    /// The notices of finished downloads since the last call.
    pub(crate) fn take_recipe_notices(&mut self) -> Vec<RecipeNotice> {
        self.runtime
            .values_mut()
            .flat_map(|rt| std::mem::take(&mut rt.models_state.recipes.notices))
            .collect()
    }

    /// A request of the recipe methods (`method` without the leading underscore). `None`
    /// without a connection.
    pub(crate) fn recipe_call(
        &self,
        agent: &str,
        method: &str,
        params: Value,
    ) -> Option<impl std::future::Future<Output = Result<Value, CallError>> + 'static + use<>> {
        let rpc = self.runtime(agent)?.connection.rpc.clone()?;
        let request = rpc.request_detailed(&format!("_{method}"), params);
        Some(async move { request.await.map_err(|e| CallError::from_rpc(&e)) })
    }
}

#[cfg(test)]
mod tests {
    use super::{PickTarget, RecipeNotice, free_size_text, size_text};
    use crate::store::AgentsStore;
    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use serde_json::json;

    const AGENT: &str = "test-agent";
    const GEMMA: &str = "llama_cpp/recipe:gemma4";
    const O3: &str = "openai/o3";

    #[test]
    fn free_space_is_rounded_down() {
        assert_eq!(free_size_text(15_408_000_000), "14.3 GB");
        assert_eq!(free_size_text(4 << 30), "4 GB");
    }

    #[test]
    fn sizes_read_as_the_rows_do() {
        assert_eq!(size_text(15_408_000_000), "14.4 GB");
        assert_eq!(size_text(4 << 30), "4 GB");
        assert_eq!(size_text(15 << 30), "15 GB");
        assert_eq!(size_text(800 << 20), "800 MB");
    }

    /// A store whose agent lists a recipe `gemma4` that is not downloaded, and `openai/o3`.
    fn store(cx: &mut TestAppContext) -> Entity<AgentsStore> {
        let mut store = crate::store::launch::models_fixture(0);
        let (_rpc, requests) = store.rpc_for_test(AGENT);
        std::mem::forget(requests);
        let rt = store.runtime_mut_for_test(AGENT);
        rt.connection.capabilities = Some(json!({"methods": ["querymt/recipes/preview"]}));
        rt.models_state
            .models
            .extend(crate::store::parse_models(&json!({"models": [{
                "id": GEMMA, "label": "Gemma 4", "provider": "llama_cpp", "model": "recipe:gemma4",
                "source": "recipe",
                "recipe": {"id": "gemma4", "title": "Gemma 4 31B", "status": "production",
                    "origin": "saved", "fit": "yes", "state": "missing", "model_file": "g.gguf"},
            }]})));
        cx.update(|cx| cx.new(|_| store))
    }

    fn recipe(cx: &mut TestAppContext, store: &Entity<AgentsStore>) -> super::RecipeInfo {
        store.read_with(cx, |s, _| {
            s.models(AGENT)
                .iter()
                .find_map(crate::store::Model::recipe)
                .unwrap()
        })
    }

    /// Start the download of `gemma4` for new sessions in the current mode.
    fn start(cx: &mut TestAppContext, store: &Entity<AgentsStore>) -> String {
        let info = recipe(cx, store);
        store.update(cx, |s, cx| {
            let mode = s.prefs.mode().to_string();
            let base = s.launch_model(AGENT, &mode).map(crate::store::Model::key);
            let target = PickTarget::Launch {
                mode: mode.clone(),
                base,
            };
            assert!(s.start_recipe_download(AGENT, &info, GEMMA.into(), Some(target), cx));
            mode
        })
    }

    fn progress(cx: &mut TestAppContext, store: &Entity<AgentsStore>, state: &str) {
        store.update(cx, |s, cx| {
            s.on_recipe_progress(
                AGENT,
                &json!({"id": "gemma4", "state": state, "error": "disk full"}),
                cx,
            )
        });
        cx.run_until_parked();
    }

    fn launch(cx: &mut TestAppContext, store: &Entity<AgentsStore>) -> Option<String> {
        store.read_with(cx, |s, _| s.prefs.launch_models.get(AGENT).cloned())
    }

    #[gpui_kit::test]
    fn completed_download_becomes_the_launch_model(cx: &mut TestAppContext) {
        let store = store(cx);
        start(cx, &store);
        assert_eq!(launch(cx, &store), None, "not before it completes");
        progress(cx, &store, "completed");
        assert_eq!(launch(cx, &store).as_deref(), Some(GEMMA));
        let notices = store.update(cx, |s, _| s.take_recipe_notices());
        assert_eq!(
            notices,
            [RecipeNotice {
                text: "\"Gemma 4 31B\" is ready and now in use.".into(),
                failed: false
            }]
        );
    }

    #[gpui_kit::test]
    fn another_model_chosen_meanwhile_is_kept(cx: &mut TestAppContext) {
        let store = store(cx);
        let mode = start(cx, &store);
        store.update(cx, |s, cx| {
            s.choose_launch_model(AGENT, &mode, O3.into(), cx)
        });
        progress(cx, &store, "completed");
        assert_eq!(launch(cx, &store).as_deref(), Some(O3));
        let notices = store.update(cx, |s, _| s.take_recipe_notices());
        assert_eq!(
            notices[0].text, "\"Gemma 4 31B\" is ready.",
            "ready, not in use"
        );
    }

    /// A pick made through the picker forgets the pending one even when the model it chose is
    /// not yet the target's (a session's model is confirmed by the agent later).
    #[gpui_kit::test]
    fn forgetting_the_pending_pick_keeps_the_download(cx: &mut TestAppContext) {
        let store = store(cx);
        let mode = start(cx, &store);
        let target = PickTarget::Launch {
            mode,
            base: Some(O3.into()),
        };
        store.update(cx, |s, _| s.forget_pending_pick(AGENT, &target));
        progress(cx, &store, "completed");
        assert_eq!(launch(cx, &store), None);
        assert_eq!(
            store.update(cx, |s, _| s.take_recipe_notices())[0].text,
            "\"Gemma 4 31B\" is ready."
        );
    }

    /// A pick for another target (another mode here; another session or delegate alike) keeps
    /// the pending pick: the recipe still becomes the model of what it was downloaded for.
    #[gpui_kit::test]
    fn a_pick_for_another_target_keeps_the_pending_pick(cx: &mut TestAppContext) {
        let store = store(cx);
        start(cx, &store);
        let other = PickTarget::Launch {
            mode: "some-other-mode".into(),
            base: None,
        };
        store.update(cx, |s, _| s.forget_pending_pick(AGENT, &other));
        progress(cx, &store, "completed");
        assert_eq!(launch(cx, &store).as_deref(), Some(GEMMA));
    }

    #[gpui_kit::test]
    fn cancelled_download_is_not_chosen(cx: &mut TestAppContext) {
        let store = store(cx);
        start(cx, &store);
        store.update(cx, |s, cx| s.cancel_recipe_download(AGENT, "gemma4", cx));
        progress(cx, &store, "completed");
        assert_eq!(launch(cx, &store), None);
        assert!(store.update(cx, |s, _| s.take_recipe_notices()).is_empty());
    }

    #[gpui_kit::test]
    fn failed_download_notice_names_the_recipe_and_the_cause(cx: &mut TestAppContext) {
        let store = store(cx);
        start(cx, &store);
        progress(cx, &store, "failed");
        assert_eq!(launch(cx, &store), None);
        assert_eq!(
            store.update(cx, |s, _| s.take_recipe_notices()),
            [RecipeNotice {
                text: "Download of \"Gemma 4 31B\" failed: disk full".into(),
                failed: true
            }]
        );
        // A late completion does not choose a recipe whose download failed.
        progress(cx, &store, "completed");
        assert_eq!(launch(cx, &store), None);
    }

    #[gpui_kit::test]
    fn a_second_pending_pick_replaces_the_first(cx: &mut TestAppContext) {
        let store = store(cx);
        let mode = start(cx, &store);
        let info = recipe(cx, &store);
        // Restarted (a retry) for another target: the newest target wins.
        store.update(cx, |s, cx| {
            let target = PickTarget::Launch {
                mode: mode.clone(),
                base: s.launch_model(AGENT, &mode).map(crate::store::Model::key),
            };
            s.start_recipe_download(AGENT, &info, GEMMA.into(), Some(target), cx);
        });
        progress(cx, &store, "completed");
        assert_eq!(launch(cx, &store).as_deref(), Some(GEMMA));
    }
}
