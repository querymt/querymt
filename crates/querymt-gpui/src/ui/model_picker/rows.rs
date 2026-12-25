use std::collections::HashSet;

use super::recipes::{RecipeGroup, recipe_groups, row_entry, shown_recipe_entries};
use super::*;

/// A group heading among the list's rows.
#[derive(Clone)]
pub(super) struct Heading {
    /// Index among the list's children.
    pub(super) row: usize,
    pub(super) label: String,
    /// Provider whose icon it shows; `None`: the Recent group.
    provider: Option<String>,
    count: usize,
    /// The provider's account, when it reported one and the group lists the
    /// agent's own models (a mesh peer's run on the peer's account).
    account: Option<querymt::plugin::ProviderAccount>,
    /// A mesh peer's group, when this machine pays: what all its models share.
    remote: Option<crate::store::remote_usage::RemoteUsage>,
}

/// A group of models before the list cuts it.
pub(super) struct Section {
    pub(super) label: String,
    pub(super) kind: Kind,
    pub(super) models: Vec<Model>,
}

/// How a model row differs from its neighbours.
pub(super) struct RowShape<'a> {
    /// Name the provider (the flat search list has no headings).
    pub(super) show_provider: bool,
    /// The key shown as chosen, and the key the highlight is on.
    pub(super) selected: Option<&'a str>,
    pub(super) cursor: Option<&'a str>,
    /// The usage meter at the row's end, when the row carries one.
    pub(super) usage: Option<AnyElement>,
    /// The entries of the recipe a recipe row stands for: as written, then its variants.
    pub(super) entries: &'a [(String, crate::store::recipes::RecipeInfo)],
}

impl ModelPicker {
    /// Models for the picker: "Recent" first (when not searching), then
    /// grouped by provider (and node). While searching, models and groups
    /// follow the match order, best first.
    pub(super) fn sections(&self, cx: &App) -> Vec<Section> {
        let query = self.query.read(cx).value().trim().to_string();
        let Some(agent) = self.agent(cx) else {
            return vec![];
        };
        let store = self.store.read(cx);
        // Rows and headings name a node by its name, else its short peer id.
        let named = |m: &Model| Model {
            node: store.model_node_name(&agent, m),
            ..m.clone()
        };
        let mut sections: Vec<Section> = Vec::new();
        let mut taken = std::collections::HashSet::new();
        let recipes_on = store.supports_recipes(&agent);
        // A recipe and its variants are one row (their buttons are on it), so the list
        // holds one of their entries.
        let groups = recipe_groups(store.models(&agent));
        let selected = self.selected_key(&agent, cx);
        let entry_of = |group: &RecipeGroup| {
            groups
                .get(group)
                .and_then(|entries| row_entry(entries, selected.as_deref()))
        };
        let same_recipe = |a: &Model, b: &Model| {
            RecipeGroup::of(a).is_some_and(|group| RecipeGroup::of(b) == Some(group))
        };
        // A previewed recipe that is already saved is shown as its row.
        if let Some(id) = self.saved_preview_id() {
            let models: Vec<Model> = store
                .models(&agent)
                .iter()
                .filter(|m| {
                    m.recipe()
                        .is_some_and(|r| r.id == id && r.variant.is_none())
                })
                .map(named)
                .collect();
            return vec![Section {
                label: String::new(),
                kind: Kind::Flat,
                models,
            }];
        }
        // A cached file whose default recipe is listed has no row of its own; recipes are
        // rows of the "Recipes" group (and, while searching, of the flat list).
        let listed: std::collections::HashSet<&str> =
            store.models(&agent).iter().map(|m| m.id.as_str()).collect();
        let covered = |m: &Model| {
            recipes_on
                && m.default_recipe()
                    .is_some_and(|id| listed.contains(id.as_str()))
        };
        if query.is_empty() {
            // The current model first, then the delegate's own recent models
            // or the agent's recent picks. A covered file stays as the current model (a
            // profile's own model runs as the file), but not as a recent pick.
            let mut models: Vec<Model> = Vec::new();
            let current = self.selected_key(&agent, cx).and_then(|key| {
                crate::store::types::model::find_model(store.models(&agent), &key).cloned()
            });
            if let Some(current) = current {
                models.push(named(&current));
            }
            let candidates: Vec<Model> = match &self.recent {
                Some(recent) => recent.clone(),
                None => store.recent_models(&agent).into_iter().cloned().collect(),
            };
            for m in candidates {
                if models.len() == RECENT_MODELS {
                    break;
                }
                if covered(&m)
                    || models
                        .iter()
                        .any(|x| x.key() == m.key() || same_recipe(x, &m))
                {
                    continue;
                }
                // A recipe's row stands for the same entry here as in its own group, not for
                // the variant picked back then.
                let row = RecipeGroup::of(&m).and_then(|group| entry_of(&group));
                models.push(named(row.unwrap_or(&m)));
            }
            if !models.is_empty() {
                taken.extend(models.iter().map(Model::key));
                sections.push(Section {
                    label: RECENT.to_string(),
                    kind: Kind::Recent,
                    models,
                });
            }
        }
        if recipes_on && query.is_empty() {
            let mut ready: Vec<Model> = Vec::new();
            let mut missing: Vec<Model> = Vec::new();
            // Rows whose provider's build does not support the recipe come last.
            let mut unsupported: Vec<Model> = Vec::new();
            // A recipe already listed as recent has its row there.
            let mut listed_recipes: HashSet<RecipeGroup> = store
                .models(&agent)
                .iter()
                .filter(|m| taken.contains(&m.key()))
                .filter_map(RecipeGroup::of)
                .collect();
            for m in store.models(&agent) {
                let Some(group) = RecipeGroup::of(m) else {
                    continue;
                };
                if !listed_recipes.insert(group) {
                    continue;
                }
                let Some(m) = entry_of(&group) else {
                    continue;
                };
                let Some(info) = m.recipe() else {
                    continue;
                };
                let on_disk =
                    store.recipe_row_state(&agent, &info) == crate::store::recipes::RowState::Ready;
                // A peer's recipe is shown whatever its fit: the fit is the peer's, and the row
                // says it.
                if !on_disk && !info.is_peer() && info.fit == "no" && info.state != "downloading" {
                    continue;
                }
                if info.unsupported() {
                    unsupported.push(named(m));
                } else if on_disk {
                    ready.push(named(m));
                } else {
                    missing.push(named(m));
                }
            }
            let title = |m: &Model| {
                (
                    m.recipe()
                        .map(|r| r.title.to_lowercase())
                        .unwrap_or_default(),
                    m.provider.clone(),
                )
            };
            ready.sort_by_key(|m| title(m));
            missing.sort_by_key(|m| title(m));
            unsupported.sort_by_key(|m| title(m));
            ready.extend(missing);
            ready.extend(unsupported);
            if !ready.is_empty() {
                sections.push(Section {
                    label: "Recipes".to_string(),
                    kind: Kind::Recipes,
                    models: ready,
                });
                taken.extend(
                    sections
                        .last()
                        .into_iter()
                        .flat_map(|s| s.models.iter().map(Model::key)),
                );
            }
        }
        let models: Vec<Model> = store
            .models(&agent)
            .iter()
            .filter(|m| !taken.contains(&m.key()))
            .filter(|m| !covered(m))
            // Without a search the recipes are in their own group, not under a provider.
            .filter(|m| !(recipes_on && query.is_empty() && m.recipe().is_some()))
            .map(named)
            .collect();
        // The model's own names lead; its id (which repeats the provider as
        // a prefix), provider and node only describe where it is served.
        let ranked = crate::search::rank_tiered(
            &query,
            &models,
            |m| {
                let mut names = vec![m.label.clone(), m.model.clone()];
                if let Some(info) = m.recipe() {
                    names.push(info.row_title());
                    names.push(info.model_file);
                }
                names
            },
            |m| {
                let mut fields = vec![m.id.clone(), m.provider.clone()];
                if let Some(info) = m.recipe() {
                    fields.push(info.id);
                    fields.extend(Some(info.model_repo).filter(|r| !r.is_empty()));
                }
                fields.extend(m.node.clone());
                fields.extend(m.node_id.clone());
                fields
            },
        );
        if !query.is_empty() {
            // One list, best first: `rank_tiered` orders by match quality, ties
            // in catalog order.
            // A recipe is listed once, where its best match is. A match of the recipe as
            // written does not say which variant is meant, so the row stands for the chosen
            // one.
            let mut listed_recipes: HashSet<RecipeGroup> = HashSet::new();
            let models: Vec<Model> = ranked
                .iter()
                .filter_map(|&(ix, _)| {
                    let m = &models[ix];
                    let Some(group) = RecipeGroup::of(m) else {
                        return Some(m.clone());
                    };
                    if !listed_recipes.insert(group) {
                        return None;
                    }
                    match m.recipe() {
                        Some(info) if info.variant.is_none() => entry_of(&group).map(named),
                        _ => Some(m.clone()),
                    }
                })
                .collect();
            sections.push(Section {
                label: String::new(),
                kind: Kind::Flat,
                models,
            });
            return sections;
        }
        // Grouped by provider and node ID: two nodes whose names (or short
        // IDs) read the same stay apart. The name is only the heading.
        // `None`: the Recent group, which no model's key matches.
        let mut keys: Vec<Option<(String, Option<String>)>> = vec![None; sections.len()];
        for (ix, _) in ranked {
            let m = &models[ix];
            let key = Some((m.provider.clone(), m.node_id.clone()));
            match keys.iter().position(|k| *k == key) {
                Some(at) => {
                    sections[at].models.push(m.clone());
                }
                None => {
                    let label = match &m.node {
                        Some(node) => format!("{} · {node}", m.provider),
                        None => m.provider.clone(),
                    };
                    keys.push(key);
                    sections.push(Section {
                        label,
                        kind: Kind::Provider,
                        models: vec![m.clone()],
                    });
                }
            }
        }
        sections
    }

    /// The picker's rows: "Recent", then models grouped by provider (and
    /// node), with context size, modalities and mesh node. Shared by the
    /// modal, setup and the delegate dialog.
    pub(crate) fn rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let p = self.colours(cx);
        if self.trust_shown() {
            return self.trust_rows(&p, cx);
        }
        if self.details_shown() {
            return self.details_rows(&p, cx);
        }
        if self.preview_shown() {
            return self.preview_rows(&p, cx);
        }
        let groups = self.groups(cx);
        let Some(agent) = self.agent(cx) else {
            return Vec::new();
        };
        let direct = self
            .target
            .as_ref()
            .is_some_and(|t| Self::direct_payer(t, self.store.read(cx), cx));
        if direct {
            let remote: Vec<_> = groups
                .iter()
                .flat_map(|g| &g.shown)
                .filter(|m| m.node_id.is_some())
                .cloned()
                .collect();
            if !remote.is_empty() {
                let store = self.store.clone();
                let agent = agent.clone();
                cx.defer(move |cx| {
                    store.update(cx, |s, cx| s.load_remote_usage(&agent, &remote, cx))
                });
            }
        }
        // The list is built once per frame; the rows, the highlight and its
        // reveal all read this one copy.
        let pickable = Self::pickable_of(&groups);
        // A recipe just added gets the highlight as soon as the list has its row.
        let wanted = self.recipe_ui.wanted.borrow().clone();
        if let Some(key) = wanted
            && pickable.iter().any(|r| r.key == key)
        {
            *self.cursor.borrow_mut() = Some(key);
            *self.recipe_ui.wanted.borrow_mut() = None;
            self.reveal_cursor.set(true);
        }
        let at = self.cursor_at(&pickable, cx);
        // The highlighted model left the list: the highlight goes back to
        // where it starts, and is brought into view like on opening.
        let lost = !pickable.is_empty()
            && self
                .cursor
                .borrow()
                .as_ref()
                .is_some_and(|key| !pickable.iter().any(|r| r.key == *key));
        if lost {
            self.reveal_cursor.set(true);
        }
        let cursor = pickable.get(at).map(|row| row.key.clone());
        // Pin the highlight to the model it is drawn on: a later change of
        // the list (a refresh, a node joining or leaving) leaves it there.
        if cursor.is_some() && *self.cursor.borrow() != cursor {
            *self.cursor.borrow_mut() = cursor.clone();
        }
        let store = self.store.read(cx);
        let refreshing = store
            .runtime(&agent)
            .is_some_and(|rt| rt.pending.contains("models"));
        // Selection keys: the same model on two machines is two rows.
        let selected = self.selected_key(&agent, cx);
        let total = pickable.len();
        let recipe_entries =
            shown_recipe_entries(store.models(&agent), groups.iter().flat_map(|g| &g.shown));

        // Recent and the flat search list have no provider heading of their
        // own. Where a provider's heading is missing, its shared budget goes
        // on just its first row.
        let mut shared_usage_shown: std::collections::HashSet<_> = groups
            .iter()
            .filter(|g| g.kind == Kind::Provider)
            .map(|g| {
                let m = &g.shown[0];
                (m.provider.clone(), m.node_id.clone())
            })
            .collect();
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut headings = Vec::new();
        let mut models_listed = 0;
        let mut sheet_cap = None;
        for Group {
            label,
            kind,
            shown: models,
            hidden,
        } in groups
        {
            // Only a provider group has a heading usage; the flat search
            // list may be empty.
            let provider = (kind == Kind::Provider).then(|| models[0].provider.clone());
            let node_id = models.first().and_then(|m| m.node_id.clone());
            let account = provider
                .as_ref()
                .filter(|_| node_id.is_none())
                .and_then(|provider| {
                    self.store
                        .read(cx)
                        .runtime(&agent)?
                        .auth_state
                        .accounts
                        .account(provider)
                        .cloned()
                });
            let remote = provider
                .as_ref()
                .filter(|_| direct)
                .zip(node_id.as_deref())
                .and_then(|(provider, peer)| {
                    self.store
                        .read(cx)
                        .remote_provider_usage(&agent, peer, provider)
                });
            if kind != Kind::Flat {
                let heading = Heading {
                    row: rows.len(),
                    label: label.clone(),
                    provider,
                    count: models.len() + hidden,
                    account,
                    remote,
                };
                rows.push(Self::heading(&heading, &p).into_any_element());
                headings.push(heading);
            }
            let shared = kind != Kind::Provider;
            for m in models.iter() {
                let row_key = format!("{label}:{}", m.key());
                let store = self.store.read(cx);
                let usage = if m.node_id.is_none() {
                    if shared && shared_usage_shown.insert((m.provider.clone(), None)) {
                        store
                            .runtime(&agent)
                            .and_then(|rt| rt.auth_state.accounts.account(&m.provider))
                            .and_then(|account| Self::usage_indicator(&row_key, account, &p))
                    } else {
                        None
                    }
                } else if direct {
                    let remote = if shared
                        && shared_usage_shown.insert((m.provider.clone(), m.node_id.clone()))
                    {
                        store.remote_usage(&agent, m)
                    } else {
                        store.remote_model_usage(&agent, m)
                    };
                    remote.and_then(|usage| {
                        let id = kit::keyed("remote-usage", row_key.clone());
                        let selector = format!("remote-usage:{}", m.id);
                        Some(Self::remote_meter(usage, id, selector, 24., &p)?.into_any_element())
                    })
                } else {
                    None
                };
                rows.push(self.model_row(
                    m,
                    &label,
                    RowShape {
                        show_provider: kind == Kind::Flat,
                        selected: selected.as_deref(),
                        cursor: cursor.as_deref(),
                        usage,
                        entries: recipe_entries.get(&m.key()).map_or(&[], Vec::as_slice),
                    },
                    &p,
                    cx,
                ));
                models_listed += 1;
                if models_listed == SHEET_MODEL_ROWS {
                    sheet_cap = Some(rows.len() - 1);
                }
            }
            if hidden > 0 {
                rows.push(
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(p.dim)
                        .child(format!("{hidden} more — search to narrow down"))
                        .into_any_element(),
                );
            }
        }
        self.sheet_cap.set(sheet_cap);
        *self.headings.borrow_mut() = headings;
        if self.reveal_cursor.take() {
            // Where the highlight starts: in view when the picker opens.
            match pickable.get(at) {
                Some(row) if row.child > SHEET_MODEL_ROWS => self.scroll.scroll_to_item(row.child),
                _ => self.scroll.scroll_to_item(0),
            }
        }
        // Until `pinned_list` frames these rows.
        self.pinned.set(false);
        if total == 0 {
            rows.push(
                div()
                    .p_6()
                    .text_sm()
                    .text_color(p.dim)
                    .text_center()
                    .child(if refreshing {
                        "Loading models…"
                    } else {
                        "No models match your search."
                    })
                    .into_any_element(),
            );
        }
        rows
    }

    fn model_row(
        &self,
        m: &Model,
        label: &str,
        shape: RowShape,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Some(info) = m.recipe() {
            return self.recipe_row(m, &info, label, shape, p, cx);
        }
        let untuned = self.untuned(m, cx);
        let id = m.key();
        let RowShape {
            show_provider,
            selected,
            cursor,
            usage,
            entries: _,
        } = shape;
        let is_selected = selected == Some(id.as_str());
        let is_cursor = cursor == Some(id.as_str());
        let hover = p.card_hover;
        let provider = show_provider.then(|| m.provider.clone());
        let row_key = format!("{label}:{id}");
        let hover_key = id.clone();
        let known = !m.modalities.is_empty();
        let modalities: Vec<String> = if known {
            m.modalities.clone()
        } else {
            vec!["text".into()]
        };
        let context_tip = match m.context {
            Some(t) => format!("{t} token context window"),
            None => "Context size unknown".to_string(),
        };
        let detail_color = if is_selected { p.muted } else { p.dim };
        let p = *p;
        let name = m.label.clone();
        h_flex()
            .id(kit::keyed("model-row", row_key.clone()))
            // A film scene or a test finds the row by its model's name:
            // `role:listboxoption label:"<model label>"`. Inert in a release build.
            .test_support()
            .role(Role::ListBoxOption)
            .aria_label(name)
            .aria_selected(is_selected)
            .cursor_pointer()
            .gap_3()
            .px_2p5()
            .py_1p5()
            .rounded(px(8.))
            .cursor_pointer()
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
                                    .when(is_selected, |el| el.text_color(p.accent))
                                    .child(m.label.clone()),
                            )
                            .when(is_selected, |el| {
                                el.child(kit::icon(IconName::Check, 12., p.accent))
                            }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.dim)
                            .font_family(kit::mono_family(cx))
                            .truncate()
                            .child(m.id.clone()),
                    ),
            )
            .child(
                v_flex()
                    .items_end()
                    .gap_1()
                    .flex_none()
                    .text_xs()
                    .text_color(detail_color)
                    .child(
                        h_flex()
                            .gap_2p5()
                            .children(usage)
                            .when_some(provider, |el, provider| {
                                el.child(
                                    h_flex()
                                        .gap_1()
                                        .child(kit::provider_icon(&provider, 11., detail_color))
                                        .child(provider),
                                )
                            })
                            .when_some(m.node.clone(), |el, node| {
                                el.child(
                                    h_flex()
                                        .gap_1()
                                        .child(kit::icon(IconName::Network, 11., detail_color))
                                        .child(div().max_w(px(88.)).truncate().child(node.clone()))
                                        .id(kit::keyed("model-node", row_key.clone()))
                                        .tooltip(move |w, cx| {
                                            kit::wrap_tip(node.clone()).build(w, cx)
                                        }),
                                )
                            })
                            .when(untuned, |el| {
                                el.child(
                                    div()
                                        .id(kit::keyed("model-untuned", row_key.clone()))
                                        .child("Untuned")
                                        .tooltip(move |window, cx| {
                                            kit::wrap_tip(
                                                "No recipe covers this file: it runs with llama.cpp's defaults."
                                                    .to_string(),
                                            )
                                            .build(window, cx)
                                        }),
                                )
                            })
                            .child(
                                h_flex()
                                    .id(kit::keyed("model-ctx", row_key.clone()))
                                    .cursor_pointer()
                                    .gap_1()
                                    .tooltip(move |window, cx| {
                                        kit::wrap_tip(context_tip.clone()).build(window, cx)
                                    })
                                    .child(kit::icon(IconName::Gauge, 12., detail_color))
                                    .child(m.context_short()),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .children(modalities.into_iter().map(|modality| {
                                let tip = if known {
                                    format!("Supports {modality} input")
                                } else {
                                    "Model modalities unknown".to_string()
                                };
                                div()
                                    .id(kit::keyed(
                                        "model-modality",
                                        format!("{row_key}:{modality}"),
                                    ))
                                    .cursor_pointer()
                                    .tooltip(move |window, cx| {
                                        kit::wrap_tip(tip.clone()).build(window, cx)
                                    })
                                    .child(kit::icon(
                                        kit::modality_icon(&modality),
                                        13.,
                                        detail_color,
                                    ))
                            })),
                    ),
            )
            // The highlight follows the mouse. Not `on_hover`: that fires
            // too when rows scroll under a resting pointer.
            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                if this.cursor.get_mut().as_deref() != Some(hover_key.as_str()) {
                    *this.cursor.get_mut() = Some(hover_key.clone());
                    // The user moved the highlight: a recipe just added no longer takes it.
                    *this.recipe_ui.wanted.get_mut() = None;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _, _, cx| this.pick(id.clone(), cx)))
            .into_any_element()
    }

    /// A group's heading: icon, label and model count.
    fn heading(h: &Heading, p: &Palette) -> Div {
        let icon: AnyElement = match &h.provider {
            Some(provider) => kit::provider_icon(provider, 12., p.dim),
            None => kit::icon(IconName::Clock, 12., p.dim).into_any_element(),
        };
        h_flex()
            .gap_1p5()
            .px_2()
            .pt_3()
            .pb_1()
            .text_xs()
            .font_semibold()
            .text_color(p.dim)
            .child(icon)
            .child(h.label.clone())
            .child(div().text_color(p.border_strong).child(h.count.to_string()))
            .children(
                h.account
                    .as_ref()
                    .and_then(|account| Self::usage_indicator(h.provider.as_deref()?, account, p)),
            )
            .children(h.remote.clone().and_then(|usage| {
                let id = kit::keyed("remote-heading-usage", h.label.clone());
                let selector = format!("remote-heading-usage:{}", h.label);
                Some(
                    Self::remote_meter(usage, id, selector, 40., p)?
                        .ml_auto()
                        .font_normal(),
                )
            }))
    }

    /// A remote budget's busiest limit: a short bar and its percentage, or an
    /// alert icon once a limit blocks. Sources, limits and resets are in the
    /// tooltip.
    fn remote_meter(
        usage: crate::store::remote_usage::RemoteUsage,
        id: ElementId,
        selector: String,
        bar: f32,
        p: &Palette,
    ) -> Option<Stateful<Div>> {
        use crate::store::accounts::{UsageLevel, percent_label};
        let (_, limit) = usage.headline?;
        let level = UsageLevel::of(&limit);
        let color = kit::usage_color(level, p);
        let tip = usage.details.join("\n");
        let state = if limit.reached { "blocked" } else { "meter" };
        let selector = format!("{selector}:{state}");
        Some(
            h_flex()
                .id(id)
                .debug_selector(move || selector.clone())
                .gap_1p5()
                .whitespace_nowrap()
                .when(limit.reached, |el| {
                    el.child(kit::icon(IconName::CircleAlert, 13., color))
                })
                .when(!limit.reached, |el| {
                    el.child(
                        div()
                            .w(px(bar))
                            .child(kit::usage_bar(limit.used_percent, color, p)),
                    )
                    .child(
                        div()
                            .text_color(if level == UsageLevel::Normal {
                                p.dim
                            } else {
                                color
                            })
                            .child(percent_label(limit.used_percent)),
                    )
                })
                .tooltip(move |window, cx| kit::wrap_tip(tip.clone()).build(window, cx)),
        )
    }

    /// The provider's busiest limit at the heading's end, coloured as it
    /// nears or reaches its cap; the whole snapshot in its tooltip.
    fn usage_indicator(
        key: &str,
        account: &querymt::plugin::ProviderAccount,
        p: &Palette,
    ) -> Option<AnyElement> {
        use crate::store::accounts::{
            UsageLevel, headline_limit, now_secs, percent_label, summary_lines,
        };
        let limit = headline_limit(account)?;
        let level = UsageLevel::of(limit);
        let color = kit::usage_color(level, p);
        let tip = summary_lines(account, now_secs()).join("\n");
        let key = key.to_owned();
        Some(
            h_flex()
                .id(kit::keyed("model-usage", key.clone()))
                .debug_selector(move || format!("model-usage:{key}"))
                .ml_auto()
                .gap_1p5()
                .font_normal()
                .child(
                    div()
                        .w(px(40.))
                        .child(kit::usage_bar(limit.used_percent, color, p)),
                )
                .child(
                    div()
                        .text_color(if level == UsageLevel::Normal {
                            p.dim
                        } else {
                            color
                        })
                        .child(percent_label(limit.used_percent)),
                )
                .tooltip(move |window, cx| kit::wrap_tip(tip.clone()).build(window, cx))
                .into_any_element(),
        )
    }

    /// The heading of the group under the list's top edge once its own has
    /// scrolled off, and how far the next heading pushes it up. Read from
    /// the last layout of the rows (bounds are unscrolled).
    pub(super) fn sticky_heading(&self) -> Option<(Heading, f32)> {
        let scrolled = -f32::from(self.scroll.offset().y);
        if scrolled <= 0. {
            return None;
        }
        let origin = f32::from(self.scroll.bounds().top());
        let headings = self.headings.borrow();
        let top = |h: &Heading| {
            self.scroll
                .bounds_for_item(h.row)
                .map(|b| (f32::from(b.top()) - origin, f32::from(b.size.height)))
        };
        let at = headings
            .iter()
            .rposition(|h| top(h).is_some_and(|(t, _)| t < scrolled))?;
        let (_, height) = top(&headings[at])?;
        let push = headings
            .get(at + 1)
            .and_then(top)
            .map_or(0., |(next, _)| (next - scrolled - height).min(0.));
        Some((headings[at].clone(), push))
    }

    /// `list` (the rows' scrolling box, tracking [`Self::scroll_handle`],
    /// with `inset` horizontal padding) on a `surface` of that colour: the
    /// heading of the group in view stays pinned at the top, and the rows
    /// fade out at the scrolled edges instead of being cut off. The frame
    /// fills its parent's height.
    pub(crate) fn pinned_list(
        &self,
        list: impl IntoElement,
        surface: Hsla,
        inset: Pixels,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        self.pinned.set(true);
        let p = self.colours(cx);
        let handle = &self.scroll;
        let scrolled = -f32::from(handle.offset().y);
        let below = f32::from(handle.max_offset().y) - scrolled > 0.5;
        let sticky = self.sticky_heading();
        // The offset moves without a render (wheel, smooth scroll):
        // re-render once it changed so the heading and fades follow.
        let watch = {
            let (seen, handle, weak) = (
                self.seen_offset.clone(),
                self.scroll.clone(),
                cx.entity().downgrade(),
            );
            canvas(
                move |_, window, _| {
                    let y = f32::from(handle.offset().y);
                    if (seen.get() - y).abs() > 0.5 {
                        seen.set(y);
                        window.on_next_frame(move |_, cx| {
                            let _ = weak.update(cx, |_, cx| cx.notify());
                        });
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_0()
        };
        // Plain divs have no hitbox: the wheel over them reaches the list.
        let fade = |top: bool| {
            div()
                .absolute()
                .left_0()
                .right_0()
                .h(px(EDGE_FADE_H))
                .bg(linear_gradient(
                    if top { 180. } else { 0. },
                    linear_color_stop(surface, 0.),
                    linear_color_stop(surface.opacity(0.), 1.),
                ))
        };
        let top_fade = (scrolled > 0.).then(|| fade(true).top_0());
        let pinned = sticky.map(|(heading, push)| {
            div()
                .absolute()
                .top(px(push))
                .left_0()
                .right_0()
                .debug_selector(|| "model-sticky-heading".into())
                // The list's own horizontal padding.
                .px(inset)
                .bg(surface)
                .child(Self::heading(&heading, &p))
                // The fade hangs under the pinned heading.
                .child(fade(true).top_full().h(px(EDGE_FADE_H)))
        });
        v_flex()
            .id("model-list-frame")
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .child(list)
            .children(if pinned.is_some() { None } else { top_fade })
            .children(pinned)
            .children(below.then(|| fade(false).bottom_0()))
            .child(watch)
    }
}
