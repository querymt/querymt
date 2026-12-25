//! Recipes in the model picker (design D12): recipe rows, Enter on a
//! recipe (use, download, cancel), the preview of a pasted reference, and the question about
//! a pinned build; the details of a recipe are in `details.rs`. State that outlives the
//! picker (downloads, the pending pick) is in `store::recipes`; everything here is behind
//! `supports_recipes`.

use std::collections::HashMap;
use std::time::Duration;

use serde_json::{Value, json};

use super::details::Details;
use super::*;
use crate::store::recipes::{
    PickTarget, RecipeInfo, RecipePin, RowState, free_size_text, size_text,
};

/// How long a pasted reference rests before it is read.
pub(super) const PREVIEW_DEBOUNCE: Duration = Duration::from_millis(300);

/// Most variants a row shows as buttons where the rest can be opened in the details.
const ROW_VARIANTS: usize = 4;

/// What makes model entries one row of the list: a recipe under a provider on a node. The
/// entry of the recipe as written and the entries of its variants share it.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct RecipeGroup<'a> {
    provider: &'a str,
    node_id: Option<&'a str>,
    id: &'a str,
}

impl<'a> RecipeGroup<'a> {
    /// `None` for a model that is not a recipe.
    pub(super) fn of(m: &'a Model) -> Option<Self> {
        Some(Self {
            provider: &m.provider,
            node_id: m.node_id.as_deref(),
            id: m.raw.pointer("/recipe/id")?.as_str()?,
        })
    }
}

pub(super) fn is_variant(m: &Model) -> bool {
    m.raw.pointer("/recipe/variant").is_some()
}

/// The entries of every row, each the recipe as written and then its variants.
pub(super) fn recipe_groups(models: &[Model]) -> HashMap<RecipeGroup<'_>, Vec<&Model>> {
    let mut groups: HashMap<RecipeGroup, Vec<&Model>> = HashMap::new();
    for m in models {
        if let Some(group) = RecipeGroup::of(m) {
            let entries = groups.entry(group).or_default();
            if is_variant(m) {
                entries.push(m);
            } else {
                entries.insert(0, m);
            }
        }
    }
    groups
}

/// The entries of the recipe of each model in `shown`, by the model's key.
pub(super) fn shown_recipe_entries<'a>(
    models: &[Model],
    shown: impl Iterator<Item = &'a Model>,
) -> HashMap<String, Vec<(String, RecipeInfo)>> {
    let groups = recipe_groups(models);
    shown
        .filter_map(|m| {
            let entries = groups.get(&RecipeGroup::of(m)?)?;
            let entries = entries.iter().filter_map(|m| Some((m.key(), m.recipe()?)));
            Some((m.key(), entries.collect()))
        })
        .collect()
}

/// The entry a recipe's row stands for, and so what Enter picks: the first of the
/// `preferred` keys it has ([`ModelPicker::preferred_entries`]), else the recipe as written,
/// else (when the provider does not support that) the first variant it does.
pub(super) fn row_entry<'a>(entries: &[&'a Model], preferred: &[String]) -> Option<&'a Model> {
    let supported = |m: &Model| m.recipe().is_some_and(|r| !r.unsupported());
    preferred
        .iter()
        .find_map(|key| entries.iter().find(|m| m.key() == *key))
        .or_else(|| entries.iter().find(|m| supported(m)))
        .or_else(|| entries.first())
        .copied()
}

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
    /// The provider type of the recipe.
    pub provider_type: String,
    /// The providers that run the recipe, supported ones first.
    pub targets: Vec<PreviewTarget>,
    pub problem: Option<String>,
    pub adding: bool,
}

/// One provider that runs a previewed recipe (an entry of the agent's `targets`).
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct PreviewTarget {
    pub provider: String,
    pub model_id: String,
    pub support: String,
    pub support_reason: Option<String>,
    pub pin: Option<RecipePin>,
}

impl PreviewTarget {
    fn parse(v: &Value) -> Option<Self> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        Some(Self {
            provider: s("provider")?,
            model_id: s("model_id")?,
            support: s("support").unwrap_or_else(|| "supported".into()),
            support_reason: s("support_reason"),
            pin: v.get("pin").and_then(RecipePin::parse),
        })
    }

    fn unsupported(&self) -> bool {
        self.support == "unsupported"
    }
}

/// The digest of an artifact reference (`oci://host/name@sha256:...`).
pub(super) fn digest_of(artifact: &str) -> Option<&str> {
    artifact.split_once('@').map(|(_, digest)| digest)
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
            provider_type: s("/recipe/provider/factory").unwrap_or_default(),
            targets: {
                let mut targets: Vec<PreviewTarget> = v
                    .get("targets")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(PreviewTarget::parse)
                    .collect();
                targets.sort_by(|a, b| {
                    (a.unsupported(), &a.provider).cmp(&(b.unsupported(), &b.provider))
                });
                targets
            },
            problem: s("/problem"),
            adding: false,
        }
    }

    /// The only provider the recipe can be used on now, when there is just one: Enter on the
    /// preview then acts on it. With several (or an unsupported one) Enter only saves.
    pub(super) fn single(&self) -> Option<&PreviewTarget> {
        match self.targets.as_slice() {
            [only] if !only.unsupported() => Some(only),
            _ => None,
        }
    }

    /// Enter on the preview does something.
    pub(super) fn enterable(&self) -> bool {
        !self.targets.is_empty() && self.problem.is_none()
    }

    /// The row info of the recipe on `target`.
    fn info(&self, target: Option<&PreviewTarget>) -> RecipeInfo {
        RecipeInfo {
            provider_type: self.provider_type.clone(),
            support: target.map_or_else(|| "supported".into(), |t| t.support.clone()),
            support_reason: target.and_then(|t| t.support_reason.clone()),
            pin: target.and_then(|t| t.pin.clone()),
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

    /// `Add and use`, `Replace and download 14.4 GB`; just `Add` when no single provider
    /// takes the recipe.
    pub(super) fn action(&self) -> String {
        let verb = if self.conflict { "Replace" } else { "Add" };
        if self.single().is_none() {
            verb.to_string()
        } else if self.state == "ready" {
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

/// The question about a pinned provider build, in place of the list (design D12, `TrustPin`).
#[derive(Clone, Debug, PartialEq)]
pub(super) struct TrustPrompt {
    /// The selection key of the row Enter was pressed on.
    pub key: String,
    pub info: RecipeInfo,
    pub artifact: String,
    pub digest: String,
    /// The signer the recipe names.
    pub signer: Option<String>,
    /// `verified`, `not_verified` or `unchecked`, as the agent says.
    pub signature: String,
    pub signed_by: Option<String>,
    /// Why the artifact cannot be trusted at all (the agent refused for another reason).
    pub problem: Option<String>,
    /// "Trust and continue" was sent.
    pub asking: bool,
    /// The button Enter activates: "Trust and continue" when set, else "Cancel" (the
    /// default, so an Enter meant for the row never trusts). The arrow keys switch it.
    pub on_confirm: bool,
}

impl TrustPrompt {
    /// What the signature check found, in words.
    pub(super) fn signature_text(&self) -> String {
        match (self.signature.as_str(), &self.signed_by) {
            ("verified", Some(by)) => format!("Signed by {by}"),
            ("verified", None) => "Signature verified".to_string(),
            ("not_verified", _) => "No signature verified".to_string(),
            _ => "The signature could not be checked".to_string(),
        }
    }
}

#[derive(Default)]
pub(super) struct RecipeUi {
    pub preview: Option<Preview>,
    /// The confirmation of a pinned provider build.
    pub trust: Option<TrustPrompt>,
    /// A `trustProvider` request is out.
    pub trusting: bool,
    /// The trust operation in progress; bumped when the picker opens, closes or picks another
    /// model, so a late answer to an abandoned operation does nothing.
    pub trust_seq: u64,
    last_query: String,
    /// The search text of the last change event.
    pub seen_value: String,
    /// The preview shown; bumped when it changes and when the picker opens or closes, so a late
    /// answer to an abandoned one does nothing.
    pub preview_seq: u64,
    inflight: bool,
    pub details: Option<Details>,
    /// Counts the openings of the details ([`Details::seq`]).
    pub details_seq: u64,
    /// Set by the frame: only the main window's picker offers details.
    pub details_allowed: Cell<bool>,
    /// The entries (by selection key, one per recipe) the user made their rows stand for:
    /// a variant to download, or one the arrow keys moved to. Only while the picker is open.
    pub marked: Vec<String>,
    /// The row to put the highlight on once the list has it (a recipe just added: the
    /// agent's list does not have it until it is read again).
    pub wanted: RefCell<Option<String>>,
}

pub(super) fn tag(text: &str, color: Hsla) -> Div {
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

pub(super) fn option_text(value: &Value) -> String {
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
    /// The provider's name, shown when the recipe is listed under several providers.
    pub provider: Option<String>,
    /// "Not supported: <reason>"; the row has no action.
    pub unsupported: Option<String>,
    /// The node a peer's recipe is on, by name: the row says `on <node>`.
    pub node: Option<String>,
}

/// What a peer's recipe that is not ready says: the files are on the peer's disk, not here.
pub(super) fn not_downloaded_on(node: Option<&str>) -> String {
    match node {
        Some(node) => format!("Not downloaded on {node}"),
        None => "Not downloaded".to_string(),
    }
}

/// `provider` is the row's provider when the recipe is listed under more than one; `node` the
/// name of the node a peer's recipe is on.
pub(super) fn row_facts(
    info: &RecipeInfo,
    state: &RowState,
    provider: Option<&str>,
    node: Option<&str>,
) -> RowFacts {
    let node = node.filter(|_| info.is_peer());
    let unsupported = info.unsupported().then(|| {
        match info.support_reason.as_deref().filter(|r| !r.is_empty()) {
            Some(reason) => format!("Not supported: {reason}"),
            None => "Not supported".to_string(),
        }
    });
    let state_text = match state {
        _ if unsupported.is_some() => unsupported.clone(),
        RowState::Ready | RowState::Downloading { .. } => None,
        RowState::Missing if info.is_peer() => Some(not_downloaded_on(node)),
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
    let mut badges = match info.status.as_str() {
        "experimental" => vec!["Experimental"],
        "caveats" => vec!["Caveats"],
        _ => Vec::new(),
    };
    if info.untrusted_pin().is_some() {
        badges.push("Pinned provider");
    }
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
        provider: provider.map(str::to_owned),
        unsupported,
        node: node.map(str::to_owned),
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
    if !data.provider_type.is_empty() {
        lines.push(("Provider type", data.provider_type.clone()));
    }
    if !data.targets.is_empty() {
        let names: Vec<String> = data
            .targets
            .iter()
            .map(|t| match t.unsupported() {
                true => format!("{} (not supported)", t.provider),
                false => t.provider.clone(),
            })
            .collect();
        lines.push(("Runs on", names.join(", ")));
    }
    if let Some(pin) = data.targets.iter().find_map(|t| t.pin.as_ref()) {
        lines.push(("Pinned artifact", pin.artifact.clone()));
        if let Some(digest) = digest_of(&pin.artifact) {
            lines.push(("Digest", digest.to_string()));
        }
        if let Some(signer) = &pin.signer {
            lines.push(("Signer", signer.clone()));
        }
    }
    lines.extend(data.caveats.iter().map(|c| ("Caveat", c.clone())));
    lines
}

/// The note under a preview of a recipe whose id is saved with other content.
pub(super) const CONFLICT_NOTE: &str = "A different recipe with this id is saved.";

/// The buttons of a row's recipe and variants (`entries`, the recipe first): a click picks
/// that one when its files are on the disk, else the row stands for it
/// ([`ModelPicker::choose_variant`]). `current` is the entry the row stands for; it is marked
/// when it is a variant or the chosen model. With `details`, variants beyond
/// [`ROW_VARIANTS`] are behind "N more…"; without (the quick panel) all are buttons.
fn variant_buttons(
    entries: &[(String, RecipeInfo)],
    current: &str,
    selected: Option<&str>,
    row_key: &str,
    details: bool,
    p: &Palette,
    cx: &mut Context<ModelPicker>,
) -> Div {
    let limit = if details {
        ROW_VARIANTS + 1
    } else {
        entries.len()
    };
    let mut shown: Vec<&(String, RecipeInfo)> = entries.iter().take(limit).collect();
    // The row's own entry is always one of them.
    if !shown.iter().any(|(key, _)| key == current)
        && let Some(entry) = entries.iter().find(|(key, _)| key == current)
        && let Some(last) = shown.last_mut()
    {
        *last = entry;
    }
    let more = entries.len() - shown.len();
    let buttons: Vec<_> = shown
        .into_iter()
        .map(|(key, info)| {
            let marked =
                key == current && (info.variant.is_some() || selected == Some(key.as_str()));
            let name = info
                .variant
                .as_ref()
                .map_or("Default", |(_, name)| name.as_str());
            let reason = info
                .unsupported()
                .then(|| info.support_reason.clone())
                .flatten();
            let id = kit::keyed("recipe-variant-button", format!("{row_key}:{key}"));
            let enabled = pickable_entry(info);
            let (key, info) = (key.clone(), info.clone());
            kit::segment(id, marked, p)
                .label(name.to_owned())
                .inactive(!enabled)
                // The segment's own text colour hides the disabled one.
                .when(!enabled, |button| button.opacity(0.4))
                .when_some(reason, |button, reason| {
                    button.tooltip(format!("Not supported: {reason}"))
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.choose_variant(key.clone(), info.clone(), cx)
                }))
        })
        .collect();
    let more = (more > 0).then(|| {
        let id = kit::keyed("recipe-variants-more", row_key.to_owned());
        let current = current.to_owned();
        kit::segment(id, false, p)
            .label(format!("{more} more…"))
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                if let Some((_, info)) = this.recipe_of_key(&current, cx) {
                    this.open_details_on(current.clone(), info, cx);
                }
            }))
    });
    h_flex().pt_1().child(
        kit::segment_bar(p)
            .id(kit::keyed("recipe-variants", row_key.to_owned()))
            .h_auto()
            .flex_shrink_1()
            .min_w_0()
            .flex_wrap()
            // A click that no button takes (a disabled one, the gaps) does not pick the row.
            .on_click(|_, _, cx| cx.stop_propagation())
            .children(buttons)
            .children(more),
    )
}

/// The button that starts the download of `info`, with its size, `height` tall; `again`
/// after a failure.
pub(super) fn download_button(
    id: ElementId,
    info: &RecipeInfo,
    again: bool,
    height: impl Into<DefiniteLength>,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let size = info
        .size_bytes
        .map_or_else(|| "Download".to_string(), size_text);
    let label = if again {
        format!("Try again · {size}")
    } else {
        size
    };
    kit::flat_btn(id, true, true, p)
        // Found by its name in a test or a film scene.
        .test_support()
        .aria_label(format!("Download {}", info.row_title()))
        .h(height.into())
        .px_2()
        .child(kit::icon(IconName::Download, 13., p.text))
        .child(label)
        .on_click(on_click)
        .into_any_element()
}

/// Whether picking the entry does anything: a peer's recipe that is not ready there, or one
/// its provider does not support, has no action.
pub(super) fn pickable_entry(info: &RecipeInfo) -> bool {
    !info.unsupported() && !(info.is_peer() && info.state != "ready")
}

/// Whether the picker still chooses for the same thing; `None` is a target no download can be
/// picked for.
fn same_target(then: Option<&PickTarget>, now: Option<&PickTarget>) -> bool {
    match (then, now) {
        (Some(then), Some(now)) => then.same_target(now),
        (None, None) => true,
        _ => false,
    }
}

impl ModelPicker {
    pub(super) fn recipes_on(&self, cx: &App) -> bool {
        self.agent(cx)
            .is_some_and(|agent| self.store.read(cx).supports_recipes(&agent))
    }

    /// A cached file no recipe covers shows the "Untuned" mark, when the agent says recipes
    /// apply to it (`takes_recipes`).
    pub(super) fn untuned(&self, m: &Model, cx: &App) -> bool {
        m.is_cached_file()
            && m.takes_recipes()
            && m.default_recipe().is_none()
            && self.recipes_on(cx)
    }

    /// The recipe info of the model with selection key `key`.
    pub(super) fn recipe_of_key(&self, key: &str, cx: &App) -> Option<(Model, RecipeInfo)> {
        let agent = self.agent(cx)?;
        let model =
            crate::store::types::model::find_model_exact(self.store.read(cx).models(&agent), key)?;
        let info = model.recipe()?;
        Some((model.clone(), info))
    }

    /// The name of the node the model with selection key `key` is served by (a peer's recipe).
    pub(super) fn recipe_node_name(&self, key: &str, cx: &App) -> Option<String> {
        let agent = self.agent(cx)?;
        let store = self.store.read(cx);
        let model = crate::store::types::model::find_model_exact(store.models(&agent), key)?;
        store.model_node_name(&agent, model)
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

    /// The question about a pinned provider build replaces the list.
    pub(super) fn trust_shown(&self) -> bool {
        self.recipe_ui.trust.is_some()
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
    ///
    /// `node` is the name of the node a peer's recipe is on.
    pub(super) fn recipe_action(&self, info: &RecipeInfo, node: Option<&str>, cx: &App) -> String {
        let Some(agent) = self.agent(cx) else {
            return String::new();
        };
        if info.unsupported() {
            return match info.support_reason.as_deref().filter(|r| !r.is_empty()) {
                Some(reason) => format!("Not supported: {reason}"),
                None => "Not supported".to_string(),
            };
        }
        let store = self.store.read(cx);
        let state = store.recipe_row_state(&agent, info);
        if info.is_peer() {
            // Use it when the peer has it ready; nothing else can be done to a peer's recipe.
            return match state {
                RowState::Ready => "Use".to_string(),
                _ => not_downloaded_on(node),
            };
        }
        let base = self.recipe_base_action(&agent, info, &state, cx);
        if info.untrusted_pin().is_some() && !matches!(state, RowState::Downloading { .. }) {
            let mut chars = base.chars();
            let lowered = chars
                .next()
                .map(|c| c.to_lowercase().chain(chars).collect::<String>())
                .unwrap_or_default();
            return format!("Trust provider, then {lowered}");
        }
        base
    }

    /// The action of a row whose provider is usable.
    fn recipe_base_action(
        &self,
        agent: &str,
        info: &RecipeInfo,
        state: &RowState,
        cx: &App,
    ) -> String {
        let store = self.store.read(cx);
        match state.clone() {
            RowState::Ready => "Use".to_string(),
            RowState::Downloading { done, total } => match percent(done, total) {
                Some(pct) => format!("Downloading {pct}%"),
                None => "Downloading".to_string(),
            },
            state => {
                if let Some((_, title)) = store
                    .recipe_downloading(agent)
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

    /// The entries rows stand for before any other, by selection key: those the user marked,
    /// the chosen model, and the one that is chosen here when its download ends.
    pub(super) fn preferred_entries(&self, agent: &str, cx: &App) -> Vec<String> {
        let pending = self
            .pick_target(cx)
            .and_then(|target| self.store.read(cx).pending_pick_key(agent, &target));
        let marked = self.recipe_ui.marked.iter().cloned();
        marked
            .chain(self.selected_key(agent, cx))
            .chain(pending)
            .collect()
    }

    /// The entries of the recipe of the entry `key` that can be chosen, the recipe first.
    fn sibling_entries(&self, key: &str, cx: &App) -> Vec<(String, RecipeInfo)> {
        let (Some(agent), Some((model, _))) = (self.agent(cx), self.recipe_of_key(key, cx)) else {
            return Vec::new();
        };
        let models = self.store.read(cx).models(&agent);
        let mut entries = shown_recipe_entries(models, std::iter::once(&model))
            .remove(key)
            .unwrap_or_default();
        entries.retain(|(_, info)| pickable_entry(info));
        entries
    }

    /// The row of its recipe stands for the entry `key` from now on, and that is what a
    /// download of the recipe that already runs for this target chooses when it ends (the
    /// variants of a recipe share its files).
    pub(super) fn mark_variant(&mut self, key: String, info: &RecipeInfo, cx: &mut Context<Self>) {
        let siblings = self.sibling_entries(&key, cx);
        let marked = &mut self.recipe_ui.marked;
        marked.retain(|m| !siblings.iter().any(|(sibling, _)| sibling == m));
        marked.push(key.clone());
        *self.cursor.get_mut() = Some(key.clone());
        if let Some(agent) = self.agent(cx)
            && let Some(target) = self.pick_target(cx)
        {
            self.store.update(cx, |s, _| {
                s.change_pending_pick(&agent, &info.id, &target, key)
            });
        }
        cx.notify();
    }

    /// A click on the variant `key`: pick it when the recipe is on the disk. Otherwise only
    /// the row changes: a download starts with its button or Enter, never with a variant.
    pub(super) fn choose_variant(&mut self, key: String, info: RecipeInfo, cx: &mut Context<Self>) {
        let Some(agent) = self.agent(cx) else { return };
        if !pickable_entry(&info) {
            return;
        }
        if self.store.read(cx).recipe_row_state(&agent, &info) == RowState::Ready {
            self.activate_recipe(key, info, cx);
        } else {
            self.mark_variant(key, &info, cx);
        }
    }

    /// Left and Right in the search field: the highlighted row stands for the next or
    /// previous variant of its recipe, for Enter. False when there is none; the caret then
    /// moves.
    pub(super) fn move_variant(&mut self, right: bool, cx: &mut Context<Self>) -> bool {
        if self.trust_shown() || self.details_shown() || self.preview_shown() {
            return false;
        }
        let Some((key, _)) = self.highlighted_recipe(cx) else {
            return false;
        };
        let entries = self.sibling_entries(&key, cx);
        let at = entries.iter().position(|(entry, _)| *entry == key);
        let to = at.and_then(|at| {
            if right {
                Some(at + 1)
            } else {
                at.checked_sub(1)
            }
        });
        let Some((key, info)) = to.and_then(|to| entries.into_iter().nth(to)) else {
            return false;
        };
        self.mark_variant(key, &info, cx);
        true
    }

    /// A click on the row of the entry `key`: pick it when it is on the disk; a download
    /// takes its button.
    fn click_recipe(&mut self, key: String, info: RecipeInfo, cx: &mut Context<Self>) {
        let Some(agent) = self.agent(cx) else { return };
        if self.store.read(cx).recipe_row_state(&agent, &info) == RowState::Ready {
            self.activate_recipe(key, info, cx);
        } else {
            *self.cursor.get_mut() = Some(key);
            cx.notify();
        }
    }

    /// Enter on the recipe entry `key`, or a click that acts on it: pick it when ready, start its download when
    /// not, nothing while it downloads, another recipe does or the provider's build does not
    /// support the recipe. A provider build pinned by the recipe is trusted first.
    pub(super) fn activate_recipe(
        &mut self,
        key: String,
        info: RecipeInfo,
        cx: &mut Context<Self>,
    ) {
        let Some(agent) = self.agent(cx) else { return };
        // Nothing is downloaded, trusted or cancelled on another node, so a peer's recipe that
        // is not ready does nothing.
        if !pickable_entry(&info) {
            return;
        }
        if info.is_peer() {
            self.pick_model(key, cx);
            return;
        }
        let state = self.store.read(cx).recipe_row_state(&agent, &info);
        if let Some(pin) = info.untrusted_pin().cloned()
            && !matches!(state, RowState::Downloading { .. })
        {
            self.ask_trust(key, info, pin, false, cx);
            return;
        }
        self.act_on_recipe(key, info, cx);
    }

    /// Ask the agent to trust `pin`. It answers that it does, or that the user must confirm
    /// (the prompt replaces the list), or refuses.
    fn ask_trust(
        &mut self,
        key: String,
        info: RecipeInfo,
        pin: RecipePin,
        confirm: bool,
        cx: &mut Context<Self>,
    ) {
        if self.recipe_ui.trusting {
            return;
        }
        let Some(agent) = self.agent(cx) else { return };
        let request = self.store.read(cx).recipe_call(
            &agent,
            "querymt/recipes/trustProvider",
            json!({ "artifact": pin.artifact, "confirm": confirm }),
        );
        let Some(request) = request else { return };
        self.recipe_ui.trusting = true;
        self.recipe_ui.trust_seq += 1;
        let seq = self.recipe_ui.trust_seq;
        if let Some(prompt) = self.recipe_ui.trust.as_mut() {
            prompt.asking = true;
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = request.await;
            let _ = this.update(cx, |this, cx| {
                this.recipe_ui.trusting = false;
                // The user left this operation (closed or reopened the picker, or chose another
                // model): the answer must not act on the old recipe.
                if this.recipe_ui.trust_seq != seq {
                    cx.notify();
                    return;
                }
                // The prompt was cancelled (or the picker left) meanwhile: the answer is moot.
                if confirm && this.recipe_ui.trust.is_none() {
                    return;
                }
                match result {
                    Ok(_) => {
                        this.recipe_ui.trust = None;
                        let agent = this.agent(cx);
                        if let Some(agent) = agent {
                            this.store.update(cx, |s, cx| {
                                s.mark_pin_trusted(&agent, &pin.artifact);
                                s.reload_models(&agent, cx);
                            });
                        }
                        let mut info = info;
                        if let Some(pin) = info.pin.as_mut() {
                            pin.trusted = true;
                        }
                        *this.cursor.get_mut() = Some(key.clone());
                        this.act_on_recipe(key, info, cx);
                    }
                    Err(e) => {
                        let data = &e.data;
                        let text = |k: &str| data.get(k).and_then(Value::as_str).map(str::to_owned);
                        let confirmation =
                            e.code.as_deref() == Some("provider_confirmation_required");
                        this.recipe_ui.trust = Some(TrustPrompt {
                            key,
                            info,
                            artifact: text("artifact").unwrap_or_else(|| pin.artifact.clone()),
                            digest: text("digest")
                                .or_else(|| digest_of(&pin.artifact).map(str::to_owned))
                                .unwrap_or_default(),
                            signer: pin.signer.clone(),
                            signature: text("signature").unwrap_or_default(),
                            signed_by: text("signed_by"),
                            problem: (!confirmation || confirm).then(|| e.message.clone()),
                            asking: false,
                            on_confirm: false,
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// "Trust and continue": ask the agent to trust the artifact with the user's confirmation.
    pub(super) fn confirm_trust(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = self.recipe_ui.trust.clone() else {
            return;
        };
        if prompt.problem.is_some() || prompt.asking {
            return;
        }
        let Some(pin) = prompt.info.pin.clone() else {
            return;
        };
        self.ask_trust(prompt.key, prompt.info, pin, true, cx);
    }

    /// Up and Down in the question: switch the button Enter activates. "Cancel" only when the
    /// artifact cannot be trusted.
    pub(super) fn move_trust_choice(&mut self, cx: &mut Context<Self>) {
        if let Some(prompt) = self.recipe_ui.trust.as_mut()
            && prompt.problem.is_none()
        {
            prompt.on_confirm = !prompt.on_confirm;
            cx.notify();
        }
    }

    /// Enter in the question: the button the keyboard is on.
    pub(super) fn enter_trust(&mut self, cx: &mut Context<Self>) {
        match self.recipe_ui.trust.as_ref().map(|p| p.on_confirm) {
            Some(true) => self.confirm_trust(cx),
            Some(false) => {
                self.leave_trust(cx);
            }
            None => {}
        }
    }

    /// "Cancel" or Escape in the question: the list again, the highlight on that recipe;
    /// nothing is trusted or downloaded.
    pub(super) fn leave_trust(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(prompt) = self.recipe_ui.trust.take() else {
            return false;
        };
        *self.cursor.get_mut() = Some(prompt.key);
        self.reveal_cursor.set(true);
        cx.notify();
        true
    }

    /// What a recipe row's state allows, once its provider is usable.
    fn act_on_recipe(&mut self, key: String, info: RecipeInfo, cx: &mut Context<Self>) {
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
        if let Some(prompt) = &self.recipe_ui.trust {
            return Some(
                if prompt.on_confirm && prompt.problem.is_none() {
                    "Trust and continue"
                } else {
                    "Cancel"
                }
                .to_string(),
            );
        }
        if let Some(Preview {
            state: PreviewState::Ready(data),
            ..
        }) = &self.recipe_ui.preview
            && !data.saved
            && data.enterable()
        {
            return Some(data.action());
        }
        if self.details_shown() {
            return None;
        }
        let (key, info) = self.highlighted_recipe(cx)?;
        let node = self.recipe_node_name(&key, cx);
        Some(self.recipe_action(&info, node.as_deref(), cx))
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
        if self.recipe_ui.details.take().is_some() | self.recipe_ui.trust.take().is_some() {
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

    /// Whether the "Add" of the preview shown is out.
    fn set_preview_adding(&mut self, adding: bool) {
        if let Some(Preview {
            state: PreviewState::Ready(data),
            ..
        }) = self.recipe_ui.preview.as_mut()
        {
            data.adding = adding;
        }
    }

    /// Enter on a valid preview: save the recipe, then act as Enter on its row.
    pub(super) fn enter_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(preview) = self.recipe_ui.preview.as_ref() else {
            return;
        };
        let reference = preview.query.clone();
        let PreviewState::Ready(data) = &preview.state else {
            return;
        };
        if data.adding || !data.enterable() {
            return;
        }
        // One provider that supports the recipe: act on it. Otherwise the recipe is only
        // saved, and the highlight goes to its first row.
        let single = data.single().cloned();
        let first = data.targets[0].model_id.clone();
        let (digest, replace) = (data.digest.clone(), data.conflict);
        let acting = single.map(|target| (target.model_id.clone(), data.info(Some(&target))));
        let Some(agent) = self.agent(cx) else { return };
        let request = self.store.read(cx).recipe_call(
            &agent,
            "querymt/recipes/add",
            json!({ "reference": reference, "digest": digest, "replace": replace }),
        );
        let Some(request) = request else { return };
        self.set_preview_adding(true);
        let seq = self.recipe_ui.preview_seq;
        let target = self.pick_target(cx);
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            let _ = this.update_in(cx, |this, window, cx| match result {
                // The user left this preview, or the picker now chooses for something else: the
                // recipe is saved, but it is not picked and the search stays as it is. A failure
                // is shown while its preview is.
                result
                    if this.recipe_ui.preview_seq != seq
                        || (result.is_ok()
                            && !same_target(target.as_ref(), this.pick_target(cx).as_ref())) =>
                {
                    if result.is_ok() {
                        this.store.update(cx, |s, cx| s.reload_models(&agent, cx));
                    }
                    // The preview is still shown: Enter works on it again.
                    if this.recipe_ui.preview_seq == seq {
                        this.set_preview_adding(false);
                        cx.notify();
                    }
                }
                Ok(_) => {
                    this.recipe_ui.preview = None;
                    this.recipe_ui.preview_seq += 1;
                    this.clear_query(window, cx);
                    this.store.update(cx, |s, cx| s.reload_models(&agent, cx));
                    // The model list has not heard of it yet: act on what the preview knew.
                    if let Some((model_id, info)) = acting.clone() {
                        this.activate_recipe(model_id, info, cx);
                    }
                    *this.cursor.get_mut() = Some(first.clone());
                    *this.recipe_ui.wanted.borrow_mut() = Some(first.clone());
                    cx.notify();
                }
                Err(e) => {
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
                        // The whole title: a pasted recipe's is read here before it is added.
                        .child(div().min_w_0().font_semibold().child(data.title.clone()))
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

    // ---- the question about a pinned provider build ---------------------------------------

    /// The artifact, its digest, the signer and the signature result, with "Trust and
    /// continue" and "Cancel", in place of the list.
    pub(super) fn trust_rows(&self, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(prompt) = self.recipe_ui.trust.clone() else {
            return Vec::new();
        };
        let mono = kit::mono_family(cx);
        let line = |label: &str, value: String, mono_text: bool| {
            let value = div().flex_1().min_w_0().child(value);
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
                .child(if mono_text {
                    value.font_family(mono.clone())
                } else {
                    value
                })
        };
        let mut card = v_flex()
            .id("recipe-trust")
            .debug_selector(|| "recipe-trust".into())
            .p_3()
            .gap_1p5()
            .child(div().font_semibold().child(format!(
                "Trust the provider build for \"{}\"?",
                prompt.info.title
            )))
            .child(line("Artifact", prompt.artifact.clone(), true))
            .child(line("Digest", prompt.digest.clone(), true))
            .child(line(
                "Signer",
                prompt
                    .signer
                    .clone()
                    .unwrap_or_else(|| "None named".to_string()),
                false,
            ));
        let buttons = h_flex().gap_2().pt_1();
        // The button Enter activates has the accent border (the arrow keys switch it).
        let chosen = |on: bool| {
            move |el: gpui::Stateful<gpui::Div>| {
                if on { el.border_color(p.accent) } else { el }
            }
        };
        let on_confirm = prompt.on_confirm && prompt.problem.is_none();
        let cancel = kit::flat_btn("recipe-trust-cancel", true, true, p)
            .map(chosen(!on_confirm))
            .debug_selector(|| "recipe-trust-cancel".into())
            .child("Cancel")
            .on_click(cx.listener(|this, _, _, cx| {
                this.leave_trust(cx);
            }));
        match &prompt.problem {
            Some(problem) => {
                card = card
                    .child(div().text_xs().text_color(p.danger).child(problem.clone()))
                    .child(buttons.child(cancel));
            }
            None => {
                card = card
                    .child(line("Signature", prompt.signature_text(), false))
                    .child(div().text_xs().text_color(p.dim).child(
                        "This build runs native code in your session. Nothing is fetched until you continue.",
                    ))
                    .child(
                        buttons
                            .child(
                                kit::flat_btn("recipe-trust-confirm", true, true, p)
                                    .map(chosen(on_confirm))
                                    .debug_selector(|| "recipe-trust-confirm".into())
                                    .child("Trust and continue")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.confirm_trust(cx);
                                    })),
                            )
                            .child(cancel),
                    );
            }
        }
        vec![card.into_any_element()]
    }

    // ---- rows ---------------------------------------------------------------------------

    /// The row of a recipe (or a variant of one).
    pub(super) fn recipe_row(
        &self,
        m: &Model,
        info: &RecipeInfo,
        shape: RowShape,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = m.key();
        let RowShape {
            selected,
            cursor,
            entries,
            ..
        } = shape;
        // The chosen model's row stays the chosen one while the arrow keys pass its variants.
        let is_selected = selected.is_some_and(|selected| {
            selected == key || entries.iter().any(|(entry, _)| entry == selected)
        });
        let is_cursor = cursor == Some(key.as_str());
        let agent = self.agent(cx).unwrap_or_default();
        let state = self.store.read(cx).recipe_row_state(&agent, info);
        let row_key = key.clone();
        let hover_key = key.clone();
        let click_key = key.clone();
        let click_info = info.clone();
        let hover = p.card_hover;
        let p = *p;
        let detail_color = if is_selected { p.muted } else { p.dim };
        let details_allowed = self.recipe_ui.details_allowed.get();
        let (cancel_id, details_key) = (info.id.clone(), key.clone());
        // A peer's recipe has no details beyond its variants.
        let details_ok = details_allowed && (!info.is_peer() || entries.len() > 1);
        // The variants are buttons on the row, which then names the recipe alone: the marked
        // button says which variant the row stands for.
        let variants = (entries.len() > 1)
            .then(|| variant_buttons(entries, &key, selected, &row_key, details_allowed, &p, cx));
        let title = match &variants {
            Some(_) => info.title.clone(),
            None => info.row_title(),
        };

        let store = self.store.read(cx);
        // The provider's name tells rows of one recipe apart when several providers list it.
        let provider = (store.recipe_provider_count(&agent, &info.id, m.node_id.as_deref()) > 1)
            .then(|| m.provider.clone());
        let node = store.model_node_name(&agent, m);
        let facts = row_facts(info, &state, provider.as_deref(), node.as_deref());
        // Enter does something on this row (pick it, or start its download).
        let peer_blocked = info.is_peer() && state != RowState::Ready;
        let actionable = !info.unsupported() && !peer_blocked;
        let unsupported = facts.unsupported.is_some();
        // What a recipe that is not on the disk costs is on its download button, unless
        // nothing can be downloaded now.
        let failed = matches!(state, RowState::Failed(_) | RowState::NoSpace { .. });
        let downloadable = actionable
            && (failed || state == RowState::Missing)
            && store.recipe_downloading(&agent).is_none();
        let state_text = facts.state.filter(|_| failed || !downloadable);
        let state_text: Option<(String, Hsla)> = state_text.map(|text| {
            let danger = unsupported || failed;
            (text, if danger { p.danger } else { detail_color })
        });
        let fit_reason = facts.fit_reason;

        h_flex()
            .id(kit::keyed("model-row", row_key.clone()))
            // Found like the plain row: `role:listboxoption label:"<title>"`.
            .test_support()
            .role(Role::ListBoxOption)
            .aria_label(facts.title.clone())
            .aria_selected(is_selected)
            .when(actionable, |el| el.cursor_pointer())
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
                                    // A peer's recipe that is not ready reads as disabled:
                                    // quieter, and its state is said in words beside it.
                                    .when(peer_blocked, |el| el.text_color(p.dim))
                                    .when(is_selected, |el| el.text_color(p.accent))
                                    .child(title),
                            )
                            .when(is_selected, |el| {
                                el.child(kit::icon(IconName::Check, 12., p.accent))
                            })
                            .children(facts.provider.iter().map(|name| tag(name, p.dim)))
                            .children(facts.node.iter().map(|name| {
                                let text = format!("on {name}");
                                let selector = format!("recipe-node:{key}:{text}");
                                tag(&text, p.dim).debug_selector(move || selector)
                            }))
                            .children(facts.badges.iter().map(|badge| tag(badge, p.warn))),
                    )
                    .when(!facts.file.is_empty(), |el| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(p.dim)
                                .font_family(kit::mono_family(cx))
                                .truncate()
                                .child(facts.file),
                        )
                    })
                    .children(
                        fit_reason.map(|reason| {
                            div().text_xs().text_color(p.warn).truncate().child(reason)
                        }),
                    )
                    .children(variants),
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
                    .when(downloadable, |el| {
                        let (key, clicked) = (key.clone(), info.clone());
                        el.child(download_button(
                            kit::keyed("recipe-download", row_key.clone()),
                            info,
                            failed,
                            kit::rpx(24.),
                            &p,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.activate_recipe(key.clone(), clicked.clone(), cx)
                            }),
                        ))
                    })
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
                                        this.open_details_on(key, info, cx);
                                    }
                                },
                            )),
                        )
                    }),
            )
            .on_mouse_move(cx.listener(move |this, _, _, cx| this.point_at(&hover_key, cx)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.click_recipe(click_key.clone(), click_info.clone(), cx)
            }))
            .into_any_element()
    }
}
