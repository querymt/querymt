//! "About this recipe": what this machine's document says of one recipe, in place of the
//! list, and for a saved recipe "Remove". Its options are chosen on its row (`options.rs`).

use serde_json::{Value, json};

use super::recipes::{digest_of, option_text, tag};
use super::*;
use crate::store::recipes::{CallError, RecipePin, size_text};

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
    /// Which opening of the details this is: an answer to a request of another one does not
    /// change them, also when they are of a recipe with the same id.
    pub seq: u64,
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

impl ModelPicker {
    // ---- recipe details -----------------------------------------------------------------

    /// Cmd/Ctrl+I: the details of the highlighted recipe. Only the main window's picker has
    /// them.
    pub(super) fn open_details(&mut self, cx: &mut Context<Self>) {
        if !self.is_dialog.get() || !self.recipes_on(cx) || self.details_shown() {
            return;
        }
        if let Some((key, _)) = self.highlighted_recipe(cx) {
            self.open_details_of(key, cx);
        }
    }

    /// The details of the recipe of the row `key`. A recipe of another machine has none: its
    /// document stays there.
    pub(super) fn open_details_of(&mut self, key: String, cx: &mut Context<Self>) {
        let Some(agent) = self.agent(cx) else { return };
        let Some((_, info)) = self.recipe_of_key(&key, cx) else {
            return;
        };
        if info.is_peer() {
            return;
        }
        let request = self.store.read(cx).recipe_call(
            &agent,
            "querymt/recipes/get",
            json!({ "id": info.id }),
        );
        let Some(request) = request else { return };
        self.recipe_ui.options = None;
        self.recipe_ui.details_seq += 1;
        let seq = self.recipe_ui.details_seq;
        self.recipe_ui.details = Some(Details {
            id: info.id,
            key,
            state: DetailsState::Loading,
            seq,
            confirm_remove: false,
            copied: None,
        });
        self.scroll.scroll_to_item(0);
        cx.spawn(async move |this, cx| {
            let result = request.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(details) = this.details_opened_as(seq) {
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

    /// The details shown, when they are still those opened as `seq`.
    fn details_opened_as(&mut self, seq: u64) -> Option<&mut Details> {
        self.recipe_ui.details.as_mut().filter(|d| d.seq == seq)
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
        let Some((id, seq)) = self
            .recipe_ui
            .details
            .as_ref()
            .map(|d| (d.id.clone(), d.seq))
        else {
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
                        if this.details_opened_as(seq).is_some() {
                            this.leave_details(cx);
                        }
                        // Its list changed, whatever the picker shows by now.
                        this.store.update(cx, |s, cx| {
                            s.forget_recipe_settings(&agent, &id);
                            s.reload_models(&agent, cx)
                        });
                    }
                    Err(CallError { message, .. }) => {
                        if let Some(details) = this.details_opened_as(seq) {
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
                        .w(kit::rpx(96.))
                        .flex_none()
                        .text_color(p.dim)
                        .child(label.to_string()),
                )
                .child(div().flex_1().min_w_0().child(text))
        };
        let saved = text("/origin") == "saved";
        // The details show everything in full: text wraps, nothing is cut with an ellipsis.
        let back = kit::flat_btn("recipe-back", true, true, p)
            .child(kit::icon(IconName::ArrowLeft, 13., p.text))
            .child("Back to the list")
            .on_click(cx.listener(|this, _, _, cx| {
                this.leave_details(cx);
            }));
        let about = h_flex()
            .gap_1p5()
            .text_xs()
            .font_semibold()
            .text_color(p.dim)
            .child(kit::icon(IconName::Info, 13., p.dim))
            .child("About this recipe");
        let mut head = v_flex().p_3().gap_1p5().child(h_flex().child(back)).child(
            h_flex()
                .gap_2()
                .items_start()
                .child(div().min_w_0().font_semibold().child(text("/recipe/title")))
                .child(tag(&text("/recipe/status"), p.dim)),
        );
        head = head.child(about);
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
        out.push(actions.into_any_element());
        out.extend(confirm.map(IntoElement::into_any_element));
        out
    }
}
