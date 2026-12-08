//! Recipes in the model picker (design D12): the "Recipes" group and recipe rows, Enter on a
//! recipe (use, download, cancel), the preview of a pasted reference, and the details of a
//! recipe. State that outlives the picker (downloads, the pending pick) is in
//! `store::recipes`; everything here is behind `supports_recipes`.

use std::time::Duration;

use serde_json::{Value, json};

use super::*;
use crate::store::recipes::{
    CallError, PickTarget, RecipeInfo, RowState, free_size_text, size_text,
};

/// How long a pasted reference rests before it is read.
pub(super) const PREVIEW_DEBOUNCE: Duration = Duration::from_millis(300);

/// A pasted reference is an `https://` URL or a `qmt://recipe/` link.
pub(super) fn is_reference(text: &str) -> bool {
    text.starts_with("https://") || text.starts_with("qmt://recipe/")
}

/// What a preview of a pasted reference knows.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct PreviewData {
    pub digest: String,
    pub id: String,
    pub title: String,
    pub origin: String,
    pub model_file: String,
    pub repo: String,
    pub size_bytes: Option<u64>,
    pub status: String,
    pub fit: String,
    pub fit_reason: Option<String>,
    pub state: String,
    pub caveats: Vec<String>,
    /// A saved recipe has this id and digest: it is shown as its row.
    pub saved: bool,
    /// A different recipe is saved under this id.
    pub conflict: bool,
    pub model_id: Option<String>,
    pub problem: Option<String>,
    pub adding: bool,
}

impl PreviewData {
    fn parse(v: &Value) -> Self {
        let s = |p: &str| v.pointer(p).and_then(Value::as_str).map(str::to_owned);
        Self {
            digest: s("/digest").unwrap_or_default(),
            id: s("/recipe/id").unwrap_or_default(),
            title: s("/recipe/title").unwrap_or_default(),
            origin: s("/origin").unwrap_or_default(),
            model_file: s("/recipe/model/file").unwrap_or_default(),
            repo: s("/recipe/model/repo").unwrap_or_default(),
            size_bytes: v
                .pointer("/recipe/model/size_bytes")
                .and_then(Value::as_u64),
            status: s("/recipe/status").unwrap_or_default(),
            fit: s("/fit").unwrap_or_else(|| "unknown".into()),
            fit_reason: s("/fit_reason"),
            state: s("/state").unwrap_or_else(|| "missing".into()),
            caveats: v
                .pointer("/recipe/caveats")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            saved: v.get("saved").and_then(Value::as_bool).unwrap_or(false),
            conflict: v
                .get("saved_conflict")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            model_id: s("/model_id"),
            problem: s("/problem"),
            adding: false,
        }
    }

    fn info(&self) -> RecipeInfo {
        RecipeInfo {
            id: self.id.clone(),
            title: self.title.clone(),
            status: self.status.clone(),
            fit: self.fit.clone(),
            fit_reason: self.fit_reason.clone(),
            state: self.state.clone(),
            size_bytes: self.size_bytes,
            model_file: self.model_file.clone(),
            model_repo: self.repo.clone(),
            ..RecipeInfo::default()
        }
    }

    /// `Add and use`, `Replace and download 14.4 GB`.
    pub(super) fn action(&self) -> String {
        let verb = if self.conflict { "Replace" } else { "Add" };
        if self.state == "ready" {
            format!("{verb} and use")
        } else {
            match self.size_bytes {
                Some(bytes) => format!("{verb} and download {}", size_text(bytes)),
                None => format!("{verb} and download"),
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum PreviewState {
    Reading,
    Failed(String),
    Ready(Box<PreviewData>),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Preview {
    /// The search text this preview answers.
    pub query: String,
    pub state: PreviewState,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum DetailsState {
    Loading,
    Failed(String),
    /// The result of `querymt/recipes/get`.
    Ready(Box<Value>),
}

/// The details of one recipe, in place of the list.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Details {
    pub id: String,
    /// The selection key of the row the details were opened from.
    pub key: String,
    pub state: DetailsState,
    /// 0: the recipe itself; n: its n-th variant.
    pub row: usize,
    pub confirm_remove: bool,
    pub copied: Option<&'static str>,
}

#[derive(Default)]
pub(super) struct RecipeUi {
    pub preview: Option<Preview>,
    last_query: String,
    /// The search text of the last change event.
    pub seen_value: String,
    preview_seq: u64,
    inflight: bool,
    pub details: Option<Details>,
    /// Set by the frame: only the main window's picker offers details.
    pub details_allowed: Cell<bool>,
    /// The row to put the highlight on once the list has it (a recipe just added: the
    /// agent's list does not have it until it is read again).
    pub wanted: RefCell<Option<String>>,
}

fn tag(text: &str, color: Hsla) -> Div {
    div()
        .px_1()
        .rounded(px(4.))
        .border_1()
        .border_color(color)
        .text_color(color)
        .text_xs()
        .flex_none()
        .child(text.to_string())
}

fn progress_bar(done: u64, total: Option<u64>, p: &Palette) -> Div {
    let fraction = total
        .filter(|t| *t > 0)
        .map_or(0.0, |t| (done as f32 / t as f32).clamp(0.0, 1.0));
    div()
        .w(px(72.))
        .h(px(4.))
        .rounded(px(2.))
        .bg(p.card_hover)
        .child(
            div()
                .h_full()
                .rounded(px(2.))
                .bg(p.accent)
                .w(relative(fraction)),
        )
}

fn percent(done: u64, total: Option<u64>) -> Option<u32> {
    total
        .filter(|t| *t > 0)
        .map(|t| ((done as f64 / t as f64) * 100.0).clamp(0.0, 100.0) as u32)
}

fn option_text(value: &Value) -> String {
    match value {
        Value::String(s) => format!("\"{s}\""),
        other => other.to_string(),
    }
}

/// What a recipe row says, in words (what `recipe_row` draws).
pub(super) struct RowFacts {
    pub title: String,
    pub file: String,
    /// The state text: the size, "Not downloaded", the failure, the disk space; none when ready
    /// or downloading.
    pub state: Option<String>,
    /// "43%" (or "Downloading") while downloading.
    pub progress: Option<String>,
    pub badges: Vec<&'static str>,
    pub fit_reason: Option<String>,
}

pub(super) fn row_facts(info: &RecipeInfo, state: &RowState) -> RowFacts {
    let state_text = match state {
        RowState::Ready | RowState::Downloading { .. } => None,
        RowState::Missing => Some(
            info.size_bytes
                .map_or_else(|| "Not downloaded".to_string(), size_text),
        ),
        RowState::Failed(cause) => Some(format!("Download failed: {cause}")),
        RowState::NoSpace { needed, free } => Some(format!(
            "Needs {} free; {} available",
            size_text(*needed),
            free_size_text(*free)
        )),
    };
    let progress = match state {
        RowState::Downloading { done, total } => Some(match percent(*done, *total) {
            Some(pct) => format!("{pct}%"),
            None => "Downloading".to_string(),
        }),
        _ => None,
    };
    let badges = match info.status.as_str() {
        "experimental" => vec!["Experimental"],
        "caveats" => vec!["Caveats"],
        _ => Vec::new(),
    };
    RowFacts {
        title: info.row_title(),
        file: info.model_file.clone(),
        state: state_text,
        progress,
        badges,
        fit_reason: (info.fit == "no").then(|| {
            format!(
                "Does not fit: {}",
                info.fit_reason.clone().unwrap_or_default()
            )
        }),
    }
}

/// The lines of a pasted recipe's preview, label and text.
pub(super) fn preview_lines(data: &PreviewData) -> Vec<(&'static str, String)> {
    let origin = match data.origin.as_str() {
        "link" => "From a link".to_string(),
        "saved" => "Saved".to_string(),
        other => format!("From {other}"),
    };
    let size = data
        .size_bytes
        .map_or_else(|| "Not stated".to_string(), size_text);
    let fit = match (data.fit.as_str(), &data.fit_reason) {
        ("no", Some(reason)) => format!("Does not fit: {reason}"),
        ("no", None) => "Does not fit".to_string(),
        ("yes", _) => "Fits this machine".to_string(),
        _ => "Fit unknown".to_string(),
    };
    let mut lines = vec![
        ("Source", origin),
        ("Model file", data.model_file.clone()),
        ("Repository", data.repo.clone()),
        ("Download size", size),
        ("Status", data.status.clone()),
        ("Fit", fit),
    ];
    lines.extend(data.caveats.iter().map(|c| ("Caveat", c.clone())));
    lines
}

/// The note under a preview of a recipe whose id is saved with other content.
pub(super) const CONFLICT_NOTE: &str = "A different recipe with this id is saved.";

/// The facts block of the details (`querymt/recipes/get` answer), label and text.
pub(super) fn details_lines(value: &Value) -> Vec<(&'static str, String)> {
    let text = |ptr: &str| {
        value
            .pointer(ptr)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let origin = match text("/origin").as_str() {
        "saved" => "Saved on this machine".to_string(),
        "link" => "From a link".to_string(),
        other => other
            .strip_prefix("catalog:")
            .map_or_else(|| format!("From {other}"), |name| format!("Catalog {name}")),
    };
    let mut files = vec![text("/recipe/model/ref")];
    files.extend(
        ["/recipe/model/mmproj", "/recipe/model/draft"]
            .iter()
            .map(|ptr| text(ptr))
            .filter(|t| !t.is_empty()),
    );
    let size = value
        .pointer("/recipe/model/size_bytes")
        .and_then(Value::as_u64)
        .map_or_else(|| "Not stated".to_string(), size_text);
    let state = match text("/state").as_str() {
        "ready" => "Ready",
        "downloading" => "Downloading",
        _ => "Not downloaded",
    };
    let fit = match (
        text("/fit").as_str(),
        value.get("fit_reason").and_then(Value::as_str),
    ) {
        ("no", Some(reason)) => format!("Does not fit: {reason}"),
        ("no", None) => "Does not fit".to_string(),
        ("yes", _) => "Fits this machine".to_string(),
        _ => "Fit unknown".to_string(),
    };
    let mut lines = vec![("Origin", origin)];
    let source = text("/recipe/source");
    if !source.is_empty() {
        lines.push(("Source", source));
    }
    lines.push(("Files", files.join("\n")));
    lines.push(("Size", format!("{size} · {state}")));
    lines.push(("Fit", fit));
    if let Some(requires) = value.pointer("/recipe/requires").filter(|r| !r.is_null()) {
        let mut parts = Vec::new();
        if let Some(v) = requires.get("vram_gb").and_then(Value::as_f64) {
            parts.push(format!("{v} GB GPU memory"));
        }
        if let Some(n) = requires
            .get("gpus")
            .and_then(Value::as_u64)
            .filter(|n| *n > 1)
        {
            parts.push(format!("{n} GPUs"));
        }
        if let Some(v) = requires.get("ram_gb").and_then(Value::as_f64) {
            parts.push(format!("{v} GB RAM"));
        }
        lines.push(("Requires", parts.join(", ")));
    }
    if let Some(sets) = value.pointer("/recipe/sets").and_then(Value::as_object) {
        lines.extend(
            sets.iter()
                .map(|(name, v)| ("Sets", format!("{name} = {}", option_text(v)))),
        );
    }
    lines.extend(
        value
            .pointer("/recipe/caveats")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|c| ("Caveat", c.to_string())),
    );
    for m in value
        .pointer("/recipe/measured")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let mut parts = vec![
            m.get("hardware")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        ];
        if let Some(t) = m.get("tokens_per_second").and_then(Value::as_f64) {
            parts.push(format!("{t} tokens/s"));
        }
        if let Some(v) = m.get("vram_mib").and_then(Value::as_u64) {
            parts.push(format!("{v} MiB"));
        }
        lines.push(("Measured", parts.join(" · ")));
    }
    lines
}

/// The rows of the details the arrow keys move through: the recipe as written, then each
/// variant with what it changes, as `(name, changes)`.
pub(super) fn variant_changes(value: &Value) -> Vec<(String, String)> {
    let mut rows: Vec<(String, String)> = vec![("The recipe as written".into(), String::new())];
    for variant in value
        .pointer("/recipe/variants")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let changes = variant
            .get("sets")
            .and_then(Value::as_object)
            .map(|o| {
                o.iter()
                    .map(|(k, v)| format!("{k} = {}", option_text(v)))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        rows.push((
            variant
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            changes,
        ));
    }
    rows
}

impl ModelPicker {
    pub(super) fn recipes_on(&self, cx: &App) -> bool {
        self.agent(cx)
            .is_some_and(|agent| self.store.read(cx).supports_recipes(&agent))
    }

    /// A cached file no recipe covers shows the "Untuned" mark (only with recipe support).
    pub(super) fn untuned(&self, m: &Model, cx: &App) -> bool {
        m.is_cached_file() && m.default_recipe().is_none() && self.recipes_on(cx)
    }

    /// The recipe info of the model with selection key `key`.
    pub(super) fn recipe_of_key(&self, key: &str, cx: &App) -> Option<(Model, RecipeInfo)> {
        let agent = self.agent(cx)?;
        let model = crate::store::find_model_exact(self.store.read(cx).models(&agent), key)?;
        let info = model.recipe()?;
        Some((model.clone(), info))
    }

    /// The id of the saved recipe a preview shows as its row.
    pub(super) fn saved_preview_id(&self) -> Option<String> {
        match &self.recipe_ui.preview {
            Some(Preview {
                state: PreviewState::Ready(data),
                ..
            }) if data.saved && !data.conflict => Some(data.id.clone()),
            _ => None,
        }
    }

    /// A preview replaces the list (the row of a saved recipe is the list).
    pub(super) fn preview_shown(&self) -> bool {
        self.recipe_ui.preview.is_some() && self.saved_preview_id().is_none()
    }

    pub(super) fn details_shown(&self) -> bool {
        self.recipe_ui.details.is_some()
    }

    // ---- Enter on a recipe row ---------------------------------------------------------

    pub(super) fn pick_target(&self, cx: &App) -> Option<PickTarget> {
        let agent = self.agent(cx)?;
        let store = self.store.read(cx);
        match self.target.as_ref()? {
            Target::Session(session) => Some(PickTarget::Session {
                session: session.clone(),
                base: store.session_model_key(&session.read(cx).view),
            }),
            Target::Launch {
                delegate: Some((owner, delegate)),
                ..
            } => Some(PickTarget::Delegate {
                owner: owner.clone(),
                delegate: delegate.clone(),
                base: store.delegate_route_key(owner, delegate),
            }),
            Target::Launch {
                mode: Some(mode), ..
            } => Some(PickTarget::Launch {
                mode: mode.clone(),
                base: store.launch_model(&agent, mode).map(Model::key),
            }),
            Target::Launch { mode: None, .. } => None,
        }
    }

    /// What a recipe row's action is now, in words ("Use", "Download 14.4 GB", ...).
    pub(super) fn recipe_action(&self, info: &RecipeInfo, cx: &App) -> String {
        let Some(agent) = self.agent(cx) else {
            return String::new();
        };
        let store = self.store.read(cx);
        match store.recipe_row_state(&agent, info) {
            RowState::Ready => "Use".to_string(),
            RowState::Downloading { done, total } => match percent(done, total) {
                Some(pct) => format!("Downloading {pct}%"),
                None => "Downloading".to_string(),
            },
            state => {
                if let Some((_, title)) = store
                    .recipe_downloading(&agent)
                    .filter(|(id, _)| *id != info.id)
                {
                    return format!("\"{title}\" is downloading");
                }
                let again = matches!(state, RowState::Failed(_) | RowState::NoSpace { .. });
                let base = match info.size_bytes {
                    Some(bytes) => format!("Download {}", size_text(bytes)),
                    None => "Download".to_string(),
                };
                if again {
                    format!("Try again: {base}")
                } else {
                    base
                }
            }
        }
    }

    /// Enter or a click on the recipe entry `key`: pick it when ready, start its download when
    /// not, nothing while it downloads or another recipe does.
    pub(super) fn activate_recipe(
        &mut self,
        key: String,
        info: RecipeInfo,
        cx: &mut Context<Self>,
    ) {
        let Some(agent) = self.agent(cx) else { return };
        let state = self.store.read(cx).recipe_row_state(&agent, &info);
        match state {
            RowState::Ready => self.pick_model(key, cx),
            RowState::Downloading { .. } => {}
            _ => {
                let target = self.pick_target(cx);
                self.store.update(cx, |s, cx| {
                    s.start_recipe_download(&agent, &info, key.clone(), target, cx);
                });
                *self.cursor.get_mut() = Some(key);
                cx.notify();
            }
        }
    }

    /// Cmd/Ctrl+Backspace and the row's "Cancel": stop the download of the highlighted recipe.
    pub(super) fn cancel_highlighted(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(agent) = self.agent(cx) else {
            return false;
        };
        let Some((_, info)) = self.highlighted_recipe(cx) else {
            return false;
        };
        if !matches!(
            self.store.read(cx).recipe_row_state(&agent, &info),
            RowState::Downloading { .. }
        ) {
            return false;
        }
        self.cancel_download(info.id, cx);
        true
    }

    pub(super) fn cancel_download(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(agent) = self.agent(cx) else { return };
        self.store
            .update(cx, |s, cx| s.cancel_recipe_download(&agent, &id, cx));
        cx.notify();
    }

    pub(super) fn highlighted_recipe(&self, cx: &App) -> Option<(String, RecipeInfo)> {
        let pickable = self.pickable(cx);
        let at = self.cursor_at(&pickable, cx);
        let key = pickable.get(at)?.key.clone();
        let (_, info) = self.recipe_of_key(&key, cx)?;
        Some((key, info))
    }

    /// The action line under the list for the highlighted recipe (or the preview).
    pub(crate) fn recipe_action_text(&self, cx: &App) -> Option<String> {
        if !self.recipes_on(cx) {
            return None;
        }
        if let Some(Preview {
            state: PreviewState::Ready(data),
            ..
        }) = &self.recipe_ui.preview
            && !data.saved
            && data.model_id.is_some()
        {
            return Some(data.action());
        }
        if self.details_shown() {
            return None;
        }
        let (_, info) = self.highlighted_recipe(cx)?;
        Some(self.recipe_action(&info, cx))
    }

    // ---- the preview of a pasted reference ---------------------------------------------

    /// The search text changed: read a pasted reference after a rest, drop an older answer.
    pub(super) fn on_query_changed(&mut self, cx: &mut Context<Self>) {
        let query = self.query.read(cx).value().trim().to_string();
        // Also called from the frame: the field may have been set without a change event.
        if self.recipe_ui.last_query == query {
            return;
        }
        self.recipe_ui.last_query = query.clone();
        if self.recipe_ui.details.take().is_some() {
            cx.notify();
        }
        if !(self.recipes_on(cx) && is_reference(&query)) {
            if self.recipe_ui.preview.take().is_some() {
                self.recipe_ui.preview_seq += 1;
            }
            return;
        }
        if self
            .recipe_ui
            .preview
            .as_ref()
            .is_some_and(|p| p.query == query)
        {
            return;
        }
        self.recipe_ui.preview = Some(Preview {
            query,
            state: PreviewState::Reading,
        });
        self.recipe_ui.preview_seq += 1;
        let seq = self.recipe_ui.preview_seq;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PREVIEW_DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| this.start_preview(seq, cx));
        })
        .detach();
    }

    /// Send the request of the newest query, one at a time.
    fn start_preview(&mut self, seq: u64, cx: &mut Context<Self>) {
        if seq != self.recipe_ui.preview_seq || self.recipe_ui.inflight {
            return;
        }
        let Some(query) = self
            .recipe_ui
            .preview
            .as_ref()
            .filter(|p| p.state == PreviewState::Reading)
            .map(|p| p.query.clone())
        else {
            return;
        };
        let Some(agent) = self.agent(cx) else { return };
        let request = self.store.read(cx).recipe_call(
            &agent,
            "querymt/recipes/preview",
            json!({ "reference": query }),
        );
        let Some(request) = request else {
            self.recipe_ui.preview = Some(Preview {
                query,
                state: PreviewState::Failed("The agent is not connected.".into()),
            });
            cx.notify();
            return;
        };
        self.recipe_ui.inflight = true;
        cx.spawn(async move |this, cx| {
            let result = request.await;
            let _ = this.update(cx, |this, cx| {
                this.recipe_ui.inflight = false;
                // An answer to an older query is not shown.
                if let Some(preview) = this.recipe_ui.preview.as_mut()
                    && preview.query == query
                {
                    preview.state = match result {
                        Ok(v) => PreviewState::Ready(Box::new(PreviewData::parse(&v))),
                        Err(e) => PreviewState::Failed(e.message),
                    };
                }
                // The newest query is still waiting for its turn.
                let seq = this.recipe_ui.preview_seq;
                this.start_preview(seq, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Enter on a valid preview: save the recipe, then act as Enter on its row.
    pub(super) fn enter_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(preview) = self.recipe_ui.preview.as_mut() else {
            return;
        };
        let reference = preview.query.clone();
        let PreviewState::Ready(data) = &mut preview.state else {
            return;
        };
        let Some(model_id) = data
            .model_id
            .clone()
            .filter(|_| !data.adding && data.problem.is_none())
        else {
            return;
        };
        data.adding = true;
        let (digest, replace, info) = (data.digest.clone(), data.conflict, data.info());
        let Some(agent) = self.agent(cx) else { return };
        let request = self.store.read(cx).recipe_call(
            &agent,
            "querymt/recipes/add",
            json!({ "reference": reference, "digest": digest, "replace": replace }),
        );
        let Some(request) = request else { return };
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(_) => {
                    let agent = this.agent(cx);
                    this.recipe_ui.preview = None;
                    this.recipe_ui.preview_seq += 1;
                    this.clear_query(window, cx);
                    if let Some(agent) = agent {
                        this.store.update(cx, |s, cx| s.reload_models(&agent, cx));
                    }
                    // The model list has not heard of it yet: act on what the preview knew.
                    this.activate_recipe(model_id.clone(), info.clone(), cx);
                    *this.cursor.get_mut() = Some(model_id.clone());
                    *this.recipe_ui.wanted.borrow_mut() = Some(model_id.clone());
                    cx.notify();
                }
                Err(e) => {
                    if let Some(Preview {
                        state: PreviewState::Ready(data),
                        ..
                    }) = this.recipe_ui.preview.as_mut()
                    {
                        data.adding = false;
                    }
                    if let Some(preview) = this.recipe_ui.preview.as_mut() {
                        preview.state = PreviewState::Failed(match e.code.as_deref() {
                            Some("recipe_changed") => {
                                "The recipe changed since it was read. Paste it again.".into()
                            }
                            _ => e.message,
                        });
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn preview_rows(&self, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(preview) = &self.recipe_ui.preview else {
            return Vec::new();
        };
        let note = |text: String, color: Hsla| {
            div()
                .p_6()
                .text_sm()
                .text_color(color)
                .text_center()
                .child(text)
                .into_any_element()
        };
        match &preview.state {
            PreviewState::Reading => vec![note("Reading recipe…".into(), p.dim)],
            PreviewState::Failed(cause) => vec![note(cause.clone(), p.danger)],
            PreviewState::Ready(data) => {
                let mono = kit::mono_family(cx);
                let line = |label: &str, value: String| {
                    h_flex()
                        .gap_2()
                        .text_xs()
                        .child(
                            div()
                                .w(px(88.))
                                .flex_none()
                                .text_color(p.dim)
                                .child(label.to_string()),
                        )
                        .child(div().flex_1().min_w_0().child(value))
                };
                let mut card = v_flex().p_3().gap_1p5().child(
                    h_flex()
                        .gap_2()
                        .child(div().font_semibold().truncate().child(data.title.clone()))
                        .when(data.status == "experimental", |el| {
                            el.child(tag("Experimental", p.warn))
                        })
                        .when(data.status == "caveats", |el| {
                            el.child(tag("Caveats", p.warn))
                        }),
                );
                for (label, content) in preview_lines(data) {
                    let row = line(label, content);
                    card = card.child(if matches!(label, "Model file" | "Repository") {
                        row.font_family(mono.clone())
                    } else {
                        row
                    });
                }
                if data.conflict {
                    card = card.child(div().text_xs().text_color(p.warn).child(CONFLICT_NOTE));
                }
                if let Some(problem) = &data.problem {
                    card = card.child(div().text_xs().text_color(p.danger).child(problem.clone()));
                }
                vec![card.into_any_element()]
            }
        }
    }

    // ---- recipe details -----------------------------------------------------------------

    /// Cmd/Ctrl+I or the row's button: the details of the highlighted recipe. Only the main
    /// window's picker has them.
    pub(super) fn open_details(&mut self, cx: &mut Context<Self>) {
        if !self.recipe_ui.details_allowed.get() || !self.recipes_on(cx) || self.details_shown() {
            return;
        }
        let Some((key, info)) = self.highlighted_recipe(cx) else {
            return;
        };
        let row = info
            .variant
            .as_ref()
            .and_then(|(variant, _)| self.variant_position(&info.id, variant, cx))
            .unwrap_or(0);
        self.open_details_of(key, info.id, row, cx);
    }

    fn variant_position(&self, id: &str, variant: &str, cx: &App) -> Option<usize> {
        self.variants_of(id, cx)
            .iter()
            .position(|(vid, _)| vid == variant)
            .map(|at| at + 1)
    }

    /// `(variant id, variant name)` of the recipe `id`, from the model list.
    fn variants_of(&self, id: &str, cx: &App) -> Vec<(String, String)> {
        let Some(agent) = self.agent(cx) else {
            return Vec::new();
        };
        self.store
            .read(cx)
            .models(&agent)
            .iter()
            .filter_map(Model::recipe)
            .filter(|r| r.id == id)
            .filter_map(|r| r.variant)
            .collect()
    }

    pub(super) fn open_details_of(
        &mut self,
        key: String,
        id: String,
        row: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(agent) = self.agent(cx) else { return };
        let request =
            self.store
                .read(cx)
                .recipe_call(&agent, "querymt/recipes/get", json!({ "id": id }));
        let Some(request) = request else { return };
        self.recipe_ui.details = Some(Details {
            id: id.clone(),
            key,
            state: DetailsState::Loading,
            row,
            confirm_remove: false,
            copied: None,
        });
        cx.spawn(async move |this, cx| {
            let result = request.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(details) = this.recipe_ui.details.as_mut()
                    && details.id == id
                {
                    details.state = match result {
                        Ok(v) => DetailsState::Ready(Box::new(v)),
                        Err(e) => DetailsState::Failed(e.message),
                    };
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Escape in the details: back to the list, the highlight on that recipe.
    pub(super) fn leave_details(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(details) = self.recipe_ui.details.take() else {
            return false;
        };
        *self.cursor.get_mut() = Some(details.key);
        self.reveal_cursor.set(true);
        cx.notify();
        true
    }

    /// The model key of row `row` of the details (0: the recipe, n: its n-th variant).
    fn details_row_key(&self, row: usize, cx: &App) -> Option<(String, RecipeInfo)> {
        let details = self.recipe_ui.details.as_ref()?;
        let agent = self.agent(cx)?;
        let store = self.store.read(cx);
        let variants = self.variants_of(&details.id, cx);
        let wanted = row
            .checked_sub(1)
            .and_then(|at| variants.get(at))
            .map(|v| v.0.clone());
        store.models(&agent).iter().find_map(|m| {
            let info = m.recipe()?;
            (info.id == details.id && info.variant.as_ref().map(|v| v.0.clone()) == wanted)
                .then(|| (m.key(), info))
        })
    }

    /// Enter in the details: pick (or start the download of) the row's recipe or variant.
    pub(super) fn pick_details_row(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.recipe_ui.details.as_ref().map(|d| d.row) else {
            return;
        };
        if let Some((key, info)) = self.details_row_key(row, cx) {
            self.recipe_ui.details = None;
            self.activate_recipe(key, info, cx);
        }
    }

    pub(super) fn move_details_row(&mut self, down: bool, cx: &mut Context<Self>) {
        let Some(id) = self.recipe_ui.details.as_ref().map(|d| d.id.clone()) else {
            return;
        };
        let rows = self.variants_of(&id, cx).len() + 1;
        if let Some(details) = self.recipe_ui.details.as_mut() {
            details.row = if down {
                (details.row + 1) % rows
            } else {
                (details.row + rows - 1) % rows
            };
        }
        cx.notify();
    }

    fn details_value(&self) -> Option<&Value> {
        match &self.recipe_ui.details.as_ref()?.state {
            DetailsState::Ready(v) => Some(v),
            _ => None,
        }
    }

    /// "Copy link": the recipe's `qmt://recipe/` link to the clipboard.
    pub(super) fn copy_link(&mut self, cx: &mut Context<Self>) {
        self.copy_field("link", "link", cx);
    }

    /// "Copy as TOML": the recipe's document to the clipboard.
    pub(super) fn copy_toml(&mut self, cx: &mut Context<Self>) {
        self.copy_field("toml", "toml", cx);
    }

    fn copy_field(&mut self, field: &str, label: &'static str, cx: &mut Context<Self>) {
        let Some(text) = self
            .details_value()
            .and_then(|v| v.get(field))
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        if let Some(details) = self.recipe_ui.details.as_mut() {
            details.copied = Some(label);
        }
        cx.notify();
    }

    /// "Remove" asks in place; confirming deletes the saved recipe and returns to the list.
    pub(super) fn ask_remove(&mut self, cx: &mut Context<Self>) {
        if let Some(details) = self.recipe_ui.details.as_mut() {
            details.confirm_remove = true;
            cx.notify();
        }
    }

    pub(super) fn cancel_remove(&mut self, cx: &mut Context<Self>) {
        if let Some(details) = self.recipe_ui.details.as_mut() {
            details.confirm_remove = false;
            cx.notify();
        }
    }

    pub(super) fn confirm_remove(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.recipe_ui.details.as_ref().map(|d| d.id.clone()) else {
            return;
        };
        let Some(agent) = self.agent(cx) else { return };
        let Some(request) =
            self.store
                .read(cx)
                .recipe_call(&agent, "querymt/recipes/remove", json!({ "id": id }))
        else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = request.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(_) => {
                        this.leave_details(cx);
                        if let Some(agent) = this.agent(cx) {
                            this.store.update(cx, |s, cx| s.reload_models(&agent, cx));
                        }
                    }
                    Err(CallError { message, .. }) => {
                        if let Some(details) = this.recipe_ui.details.as_mut() {
                            details.confirm_remove = false;
                            details.state = DetailsState::Failed(message);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The details, in place of the list.
    pub(super) fn details_rows(&self, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(details) = self.recipe_ui.details.clone() else {
            return Vec::new();
        };
        let note = |text: String, color: Hsla| {
            vec![
                div()
                    .p_6()
                    .text_sm()
                    .text_color(color)
                    .text_center()
                    .child(text)
                    .into_any_element(),
            ]
        };
        let value = match &details.state {
            DetailsState::Loading => return note("Reading recipe…".into(), p.dim),
            DetailsState::Failed(cause) => return note(cause.clone(), p.danger),
            DetailsState::Ready(value) => value.as_ref().clone(),
        };
        let mono = kit::mono_family(cx);
        let text = |ptr: &str| {
            value
                .pointer(ptr)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let line = |label: &str, text: String| {
            h_flex()
                .gap_2()
                .text_xs()
                .child(
                    div()
                        .w(px(96.))
                        .flex_none()
                        .text_color(p.dim)
                        .child(label.to_string()),
                )
                .child(div().flex_1().min_w_0().child(text))
        };
        let saved = text("/origin") == "saved";
        let mut head = v_flex().p_3().gap_1p5().child(
            h_flex()
                .gap_2()
                .child(
                    div()
                        .font_semibold()
                        .truncate()
                        .child(text("/recipe/title")),
                )
                .child(tag(&text("/recipe/status"), p.dim)),
        );
        for (label, content) in details_lines(&value) {
            let row = line(label, content);
            head = head.child(if matches!(label, "Files" | "Sets") {
                row.font_family(mono.clone())
            } else {
                row
            });
        }
        // The recipe and its variants: rows the arrow keys move through.
        let rows = variant_changes(&value);
        let hover = p.card_hover;
        let variant_rows = rows.into_iter().enumerate().map(|(ix, (name, changes))| {
            let current = ix == details.row;
            h_flex()
                .id(kit::keyed("recipe-variant", ix.to_string()))
                .gap_3()
                .px_2p5()
                .py_1p5()
                .rounded(px(8.))
                .when(current, |el| el.bg(hover))
                .child(
                    div()
                        .w(px(160.))
                        .flex_none()
                        .text_sm()
                        .font_semibold()
                        .truncate()
                        .child(name),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .text_color(p.dim)
                        .font_family(mono.clone())
                        .truncate()
                        .child(changes),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(details) = this.recipe_ui.details.as_mut() {
                        details.row = ix;
                    }
                    this.pick_details_row(cx);
                }))
                .into_any_element()
        });

        let copied = details.copied;
        let title = text("/recipe/title");
        let actions = h_flex()
            .gap_2()
            .p_3()
            .child(
                kit::flat_btn("recipe-copy-link", true, true, p)
                    .debug_selector(|| "recipe-copy-link".into())
                    .child(if copied == Some("link") {
                        "Link copied"
                    } else {
                        "Copy link"
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.copy_link(cx))),
            )
            .child(
                kit::flat_btn("recipe-copy-toml", true, true, p)
                    .debug_selector(|| "recipe-copy-toml".into())
                    .child(if copied == Some("toml") {
                        "Copied"
                    } else {
                        "Copy as TOML"
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.copy_toml(cx))),
            )
            .when(saved && !details.confirm_remove, |el| {
                el.child(
                    kit::flat_btn("recipe-remove", true, true, p)
                        .debug_selector(|| "recipe-remove".into())
                        .child("Remove")
                        .on_click(cx.listener(|this, _, _, cx| this.ask_remove(cx))),
                )
            });
        let confirm = (saved && details.confirm_remove).then(|| {
            v_flex()
                .p_3()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .font_semibold()
                        .child(format!("Remove \"{title}\"?")),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(p.dim)
                        .child("Downloaded files are kept."),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            kit::flat_btn("recipe-remove-confirm", true, true, p)
                                .debug_selector(|| "recipe-remove-confirm".into())
                                .child("Remove")
                                .on_click(cx.listener(|this, _, _, cx| this.confirm_remove(cx))),
                        )
                        .child(
                            kit::flat_btn("recipe-remove-cancel", true, true, p)
                                .debug_selector(|| "recipe-remove-cancel".into())
                                .child("Cancel")
                                .on_click(cx.listener(|this, _, _, cx| this.cancel_remove(cx))),
                        ),
                )
        });
        let mut out = vec![head.into_any_element()];
        out.extend(variant_rows);
        out.push(actions.into_any_element());
        out.extend(confirm.map(IntoElement::into_any_element));
        out
    }

    // ---- rows ---------------------------------------------------------------------------

    /// The row of a recipe (or a variant of one).
    pub(super) fn recipe_row(
        &self,
        m: &Model,
        info: &RecipeInfo,
        label: &str,
        shape: RowShape,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = m.key();
        let RowShape {
            selected, cursor, ..
        } = shape;
        let is_selected = selected == Some(key.as_str());
        let is_cursor = cursor == Some(key.as_str());
        let agent = self.agent(cx).unwrap_or_default();
        let state = self.store.read(cx).recipe_row_state(&agent, info);
        let row_key = format!("{label}:{key}");
        let hover_key = key.clone();
        let click_key = key.clone();
        let click_info = info.clone();
        let hover = p.card_hover;
        let p = *p;
        let detail_color = if is_selected { p.muted } else { p.dim };
        let details_ok = self.recipe_ui.details_allowed.get();
        let (cancel_id, details_key) = (info.id.clone(), key.clone());

        let facts = row_facts(info, &state);
        let state_text: Option<(String, Hsla)> = facts.state.map(|text| {
            let danger = matches!(state, RowState::Failed(_) | RowState::NoSpace { .. });
            (text, if danger { p.danger } else { detail_color })
        });
        let fit_reason = facts.fit_reason;

        h_flex()
            .id(kit::keyed("model-row", row_key.clone()))
            .cursor_pointer()
            .gap_3()
            .px_2p5()
            .py_1p5()
            .rounded(px(8.))
            .items_start()
            .when(is_selected, |el| el.bg(p.card))
            .when(is_cursor, |el| el.bg(hover))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_sm()
                                    .font_semibold()
                                    .truncate()
                                    .min_w_0()
                                    .when(is_selected, |el| el.text_color(p.accent))
                                    .child(facts.title.clone()),
                            )
                            .when(is_selected, |el| {
                                el.child(kit::icon(IconName::Check, 12., p.accent))
                            })
                            .children(facts.badges.iter().map(|badge| tag(badge, p.warn))),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.dim)
                            .font_family(kit::mono_family(cx))
                            .truncate()
                            .child(facts.file),
                    )
                    .children(
                        fit_reason.map(|reason| {
                            div().text_xs().text_color(p.warn).truncate().child(reason)
                        }),
                    ),
            )
            .child(
                v_flex()
                    .items_end()
                    .gap_1()
                    .flex_none()
                    .max_w(px(220.))
                    .text_xs()
                    .text_color(detail_color)
                    .children(state_text.map(|(text, color)| {
                        div()
                            .text_color(color)
                            .max_w(px(220.))
                            .truncate()
                            .child(text)
                    }))
                    .when_some(
                        match &state {
                            RowState::Downloading { done, total } => Some((*done, *total)),
                            _ => None,
                        },
                        |el, (done, total)| {
                            el.child(
                                h_flex()
                                    .gap_2()
                                    .child(progress_bar(done, total, &p))
                                    .child(facts.progress.clone().unwrap_or_default()),
                            )
                            .child(
                                kit::flat_btn(
                                    kit::keyed("recipe-cancel", row_key.clone()),
                                    true,
                                    true,
                                    &p,
                                )
                                .child("Cancel")
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.cancel_download(cancel_id.clone(), cx);
                                    },
                                )),
                            )
                        },
                    )
                    .when(details_ok, |el| {
                        el.child(
                            kit::icon_button(
                                kit::keyed("recipe-details", row_key.clone()),
                                IconName::Info,
                                "Details",
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    let key = details_key.clone();
                                    if let Some((_, info)) = this.recipe_of_key(&key, cx) {
                                        let row = info
                                            .variant
                                            .as_ref()
                                            .and_then(|(v, _)| {
                                                this.variant_position(&info.id, v, cx)
                                            })
                                            .unwrap_or(0);
                                        this.open_details_of(key, info.id, row, cx);
                                    }
                                },
                            )),
                        )
                    }),
            )
            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                if this.cursor.get_mut().as_deref() != Some(hover_key.as_str()) {
                    *this.cursor.get_mut() = Some(hover_key.clone());
                    // The user moved the highlight: a recipe just added no longer takes it.
                    *this.recipe_ui.wanted.get_mut() = None;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.activate_recipe(click_key.clone(), click_info.clone(), cx)
            }))
            .into_any_element()
    }
}
