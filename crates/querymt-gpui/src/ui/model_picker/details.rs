//! The details of one recipe, in place of the list: the recipe and its variants to pick
//! from, what this node's document says about them, and for a saved recipe "Remove". A
//! peer's recipe has only its variants here.

use serde_json::{Value, json};

use super::recipes::{digest_of, option_text, pickable_entry, tag};
use super::*;
use crate::store::recipes::{CallError, RecipeInfo, RecipePin, size_text};

#[derive(Clone, Debug, PartialEq)]
pub(super) enum DetailsState {
    Loading,
    Failed(String),
    /// The result of `querymt/recipes/get`.
    Ready(Box<Value>),
    /// A peer's recipe: its document stays on that node, so only the model list says what
    /// it has.
    Peer,
}

/// The details of one recipe, in place of the list.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Details {
    pub id: String,
    /// The node the recipe is on; `None`: this one.
    pub node_id: Option<String>,
    /// The selection key of the row the details were opened from.
    pub key: String,
    pub state: DetailsState,
    /// 0: the recipe itself; n: its n-th variant.
    pub row: usize,
    pub confirm_remove: bool,
    pub copied: Option<&'static str>,
}

/// The provider facts of the details (`querymt/recipes/get` answer): the recipe's provider
/// type, the provider the row is for, and for a pinned build its artifact, signer and trust.
/// `row_pin` is the pin of the row the details were opened from.
pub(super) fn provider_lines(
    value: &Value,
    row_provider: Option<&str>,
    row_pin: Option<&RecipePin>,
) -> Vec<(&'static str, String)> {
    let text = |ptr: &str| {
        value
            .pointer(ptr)
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let mut lines = Vec::new();
    if let Some(kind) = text("/recipe/provider/factory") {
        lines.push(("Provider type", kind));
    }
    if let Some(provider) = row_provider {
        lines.push(("Provider", provider.to_string()));
    }
    if let Some(artifact) = text("/recipe/provider/pin/artifact") {
        let known = value
            .get("targets")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|t| t.get("pin").and_then(RecipePin::parse))
            .find(|pin| pin.artifact == artifact)
            .or_else(|| row_pin.filter(|pin| pin.artifact == artifact).cloned());
        lines.push(("Pinned artifact", artifact.clone()));
        if let Some(digest) = digest_of(&artifact) {
            lines.push(("Digest", digest.to_string()));
        }
        lines.push((
            "Signer",
            text("/recipe/provider/pin/signer").unwrap_or_else(|| "None named".to_string()),
        ));
        lines.push((
            "Trust",
            if known.is_some_and(|pin| pin.trusted) {
                "Trusted".to_string()
            } else {
                "Not trusted".to_string()
            },
        ));
    }
    lines
}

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

/// The recipe and its variants as rows the arrow keys move through, `(name, changes)` each.
fn variant_list(
    rows: Vec<(String, String)>,
    current: usize,
    p: &Palette,
    cx: &mut Context<ModelPicker>,
) -> Vec<AnyElement> {
    let mono = kit::mono_family(cx);
    let hover = p.card_hover;
    let dim = p.dim;
    rows.into_iter()
        .enumerate()
        .map(|(ix, (name, changes))| {
            h_flex()
                .id(kit::keyed("recipe-variant", ix.to_string()))
                .gap_3()
                .items_start()
                .px_2p5()
                .py_1p5()
                .rounded(px(8.))
                .when(ix == current, |el| el.bg(hover))
                .child(
                    div()
                        .w(px(160.))
                        .flex_none()
                        .text_sm()
                        .font_semibold()
                        .child(name),
                )
                // What a variant changes can be long (`a = 1, b = 2, ...`): it wraps.
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .text_color(dim)
                        .font_family(mono.clone())
                        .child(changes),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(details) = this.recipe_ui.details.as_mut() {
                        details.row = ix;
                    }
                    this.pick_details_row(cx);
                }))
                .into_any_element()
        })
        .collect()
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
        self.open_details_on(key, info, cx);
    }

    /// The details of the recipe of the row `key`, on the row's own variant. A peer's recipe
    /// without variants has nothing more to show than its row.
    pub(super) fn open_details_on(
        &mut self,
        key: String,
        info: RecipeInfo,
        cx: &mut Context<Self>,
    ) {
        let Some((model, _)) = self.recipe_of_key(&key, cx) else {
            return;
        };
        let node = model.node_id.as_deref();
        if info.is_peer() && self.variants_of(&info.id, node, cx).is_empty() {
            return;
        }
        let row = info
            .variant
            .as_ref()
            .and_then(|(variant, _)| {
                self.variants_of(&info.id, node, cx)
                    .iter()
                    .position(|(id, _)| id == variant)
            })
            .map_or(0, |at| at + 1);
        self.open_details_of(key, info.id, row, cx);
    }

    /// `(variant id, variant name)` of the recipe `id` on `node` (`None`: this one), from the
    /// model list.
    fn variants_of(&self, id: &str, node: Option<&str>, cx: &App) -> Vec<(String, String)> {
        let Some(agent) = self.agent(cx) else {
            return Vec::new();
        };
        // A recipe listed under several providers lists each variant once.
        let mut variants: Vec<(String, String)> = Vec::new();
        for variant in self
            .store
            .read(cx)
            .models(&agent)
            .iter()
            .filter(|m| m.node_id.as_deref() == node)
            .filter_map(Model::recipe)
            .filter(|r| r.id == id)
            .filter_map(|r| r.variant)
        {
            if !variants.iter().any(|(known, _)| *known == variant.0) {
                variants.push(variant);
            }
        }
        variants
    }

    pub(super) fn open_details_of(
        &mut self,
        key: String,
        id: String,
        row: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(agent) = self.agent(cx) else { return };
        let Some((model, info)) = self.recipe_of_key(&key, cx) else {
            return;
        };
        let mut details = Details {
            id: id.clone(),
            node_id: model.node_id,
            key,
            state: DetailsState::Peer,
            row,
            confirm_remove: false,
            copied: None,
        };
        if info.is_peer() {
            self.recipe_ui.details = Some(details);
            cx.notify();
            return;
        }
        let request =
            self.store
                .read(cx)
                .recipe_call(&agent, "querymt/recipes/get", json!({ "id": id }));
        let Some(request) = request else { return };
        details.state = DetailsState::Loading;
        self.recipe_ui.details = Some(details);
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
        let node = details.node_id.as_deref();
        let variants = self.variants_of(&details.id, node, cx);
        let wanted = row
            .checked_sub(1)
            .and_then(|at| variants.get(at))
            .map(|v| v.0.clone());
        // The row the details were opened from names the provider; its variants are on it.
        let provider = store
            .models(&agent)
            .iter()
            .find(|m| m.key() == details.key)
            .map(|m| m.provider.clone());
        let of_row = |m: &Model| {
            let info = m.recipe()?;
            (info.id == details.id
                && m.node_id.as_deref() == node
                && info.variant.as_ref().map(|v| v.0.clone()) == wanted)
                .then(|| (m.key(), info))
        };
        store
            .models(&agent)
            .iter()
            .filter(|m| Some(&m.provider) == provider.as_ref())
            .find_map(of_row)
            .or_else(|| store.models(&agent).iter().find_map(of_row))
    }

    /// Enter in the details: pick (or start the download of) the row's recipe or variant.
    pub(super) fn pick_details_row(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.recipe_ui.details.as_ref().map(|d| d.row) else {
            return;
        };
        if let Some((key, info)) = self.details_row_key(row, cx) {
            if !pickable_entry(&info) {
                return;
            }
            self.recipe_ui.details = None;
            self.activate_recipe(key, info, cx);
        }
    }

    pub(super) fn move_details_row(&mut self, down: bool, cx: &mut Context<Self>) {
        let Some(details) = self.recipe_ui.details.as_ref() else {
            return;
        };
        let rows = self
            .variants_of(&details.id, details.node_id.as_deref(), cx)
            .len()
            + 1;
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
            DetailsState::Peer => return self.peer_details_rows(&details, p, cx),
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
        // The details show everything in full: text wraps, nothing is cut with an ellipsis.
        let mut head = v_flex().p_3().gap_1p5().child(
            h_flex()
                .gap_2()
                .items_start()
                .child(div().min_w_0().font_semibold().child(text("/recipe/title")))
                .child(tag(&text("/recipe/status"), p.dim)),
        );
        let row_model = self.recipe_of_key(&details.key, cx);
        let mut lines = details_lines(&value);
        lines.splice(
            1..1,
            provider_lines(
                &value,
                row_model.as_ref().map(|(m, _)| m.provider.as_str()),
                row_model.as_ref().and_then(|(_, info)| info.pin.as_ref()),
            ),
        );
        for (label, content) in lines {
            let row = line(label, content);
            head = head.child(
                if matches!(label, "Files" | "Sets" | "Pinned artifact" | "Digest") {
                    row.font_family(mono.clone())
                } else {
                    row
                },
            );
        }
        let variant_rows = variant_list(variant_changes(&value), details.row, p, cx);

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

    /// A peer's recipe: its title, node and status, and the recipe and its variants to pick
    /// from. Nothing here changes anything on that node.
    fn peer_details_rows(
        &self,
        details: &Details,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let node = self.recipe_node_name(&details.key, cx);
        let Some((_, info)) = self.recipe_of_key(&details.key, cx) else {
            return vec![
                div()
                    .p_6()
                    .text_sm()
                    .text_color(p.dim)
                    .text_center()
                    .child("This recipe is no longer listed.")
                    .into_any_element(),
            ];
        };
        let head = h_flex()
            .p_3()
            .gap_2()
            .items_start()
            .child(div().min_w_0().font_semibold().child(info.title.clone()))
            .children(node.map(|name| tag(&format!("on {name}"), p.dim)))
            .child(tag(&info.status, p.dim));
        let variants = self.variants_of(&details.id, details.node_id.as_deref(), cx);
        let rows = std::iter::once(("The recipe as written".to_string(), String::new()))
            .chain(variants.into_iter().map(|(_, name)| (name, String::new())))
            .collect();
        let mut out = vec![head.into_any_element()];
        out.extend(variant_list(rows, details.row, p, cx));
        out
    }
}
