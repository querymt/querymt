use std::collections::HashSet;

use super::recipes::{RecipeGroup, is_variant, recipe_groups, row_entry, shown_recipe_entries};
use super::*;
use crate::store::types::model::find_model;

/// Height of a row's name and second line, at the design's text size.
const ROW_LINES_H: f32 = 36.;

/// A group heading among the list's rows.
#[derive(Clone)]
pub(super) struct Heading {
    /// Index among the list's children.
    pub(super) row: usize,
    pub(super) label: String,
    kind: Kind,
    count: usize,
    /// The account of the provider whose models the group lists.
    account: Option<querymt::plugin::ProviderAccount>,
}

/// How a model row differs from its neighbours.
pub(super) struct RowShape<'a> {
    /// Show the provider's icon, and the machine's name: no heading says them.
    pub(super) icon: bool,
    pub(super) node: bool,
    /// The key shown as chosen, and the key the highlight is on.
    pub(super) selected: Option<&'a str>,
    pub(super) cursor: Option<&'a str>,
    /// The usage meter at the row's end, when the row carries one.
    pub(super) usage: Option<AnyElement>,
    /// The entries of the recipe a recipe row stands for: as written, then its variants.
    pub(super) entries: &'a [(String, crate::store::recipes::RecipeInfo)],
}

impl RowShape<'_> {
    /// The machine that serves `m`, after its name.
    pub(super) fn node_chip(&self, m: &Model, p: &Palette) -> Option<Stateful<Div>> {
        let node = m.node.clone().filter(|_| self.node)?;
        let selector = format!("model-node:{}", m.key());
        Some(
            h_flex()
                .id(kit::keyed("model-node", m.key()))
                .debug_selector(move || selector)
                .flex_none()
                .gap_1()
                .text_xs()
                .text_color(p.dim)
                .child(kit::icon(IconName::Network, 11., p.dim))
                .child(div().max_w(kit::rpx(120.)).truncate().child(node.clone()))
                .tooltip(move |w, cx| kit::wrap_tip(node.clone()).build(w, cx)),
        )
    }
}

impl ModelPicker {
    /// The rows of the list before they are grouped, with their match score. Without a
    /// search: the order in which a source lists them; with one: the matches, best first.
    /// A recipe and its variants are one row, and a file a listed recipe covers has none.
    pub(super) fn matches(&self, agent: &str, query: &str, cx: &App) -> Vec<(Model, u32)> {
        let store = self.store.read(cx);
        let groups = recipe_groups(store.models(agent));
        let preferred = self.preferred_entries(agent, cx);
        let mut models: Vec<Model> = store
            .models(agent)
            .iter()
            .filter(|m| !self.covered(agent, m, cx))
            .cloned()
            .collect();
        if query.is_empty() {
            store.sort_for_sources(agent, &mut models);
        }
        for m in &mut models {
            m.node = store.model_node_name(agent, m);
        }
        // The model's own names lead; its id (which repeats the provider as
        // a prefix), provider and node only describe where it is served.
        let ranked = crate::search::rank_tiered(
            query,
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
        // A recipe is listed once, where its best match is. A match of the recipe as
        // written does not say which variant is meant, so the row stands for the chosen
        // one.
        let mut listed: HashSet<RecipeGroup> = HashSet::new();
        ranked
            .iter()
            .filter_map(|&(ix, score)| {
                let m = &models[ix];
                let Some(group) = RecipeGroup::of(m) else {
                    return Some((m.clone(), score));
                };
                if !listed.insert(group) {
                    return None;
                }
                let entries = groups.get(&group)?;
                let marked = |m: &&Model| self.recipe_ui.marked.contains(&m.key());
                if !query.is_empty() && is_variant(m) && !entries.iter().any(marked) {
                    return Some((m.clone(), score));
                }
                let row = row_entry(entries, &preferred)?;
                let node = m.node.clone();
                Some((
                    Model {
                        node,
                        ..row.clone()
                    },
                    score,
                ))
            })
            .collect()
    }

    /// A cached file whose default recipe is listed: the recipe's row stands for it.
    fn covered(&self, agent: &str, m: &Model, cx: &App) -> bool {
        let store = self.store.read(cx);
        store.supports_recipes(agent)
            && m.default_recipe()
                .is_some_and(|id| store.models(agent).iter().any(|m| m.id == id))
    }

    /// The current model, then the delegate's own recent models or the agent's recent
    /// picks. A covered file stays as the current model (a profile's own model runs as the
    /// file), but not as a recent pick.
    pub(super) fn recent_rows(&self, agent: &str, cx: &App) -> Vec<Model> {
        let store = self.store.read(cx);
        let groups = recipe_groups(store.models(agent));
        let preferred = self.preferred_entries(agent, cx);
        // A recipe's row stands for the same entry here as in its source, not for the
        // variant picked back then.
        let row = |m: &Model| {
            RecipeGroup::of(m)
                .and_then(|group| row_entry(groups.get(&group)?, &preferred))
                .unwrap_or(m)
                .clone()
        };
        let current = self
            .selected_key(agent, cx)
            .and_then(|key| find_model(store.models(agent), &key));
        let mut models: Vec<Model> = current.map(row).into_iter().collect();
        let picks: Vec<Model> = match &self.recent {
            Some(recent) => recent.clone(),
            None => store.recent_models(agent).into_iter().cloned().collect(),
        };
        for m in picks {
            if self.covered(agent, &m, cx) {
                continue;
            }
            let row = row(&m);
            if !models.iter().any(|x| x.key() == row.key()) {
                models.push(row);
            }
        }
        models.truncate(RECENT_MODELS);
        for m in &mut models {
            m.node = store.model_node_name(agent, m);
        }
        models
    }

    /// The groups as the list shows them: "Recent" and every source, or the matches of a
    /// search. Beside the column only what is chosen there.
    pub(super) fn groups(&self, cx: &App) -> Vec<Group> {
        // A preview, the details or the question about a pinned build replace the list.
        if self.preview_shown() || self.trust_shown() {
            return Vec::new();
        }
        let Some(agent) = self.agent(cx) else {
            return Vec::new();
        };
        let store = self.store.read(cx);
        let group = |label: &str, kind, headed, shown| Group {
            label: label.to_string(),
            kind,
            headed,
            shown,
            hidden: 0,
        };
        // A previewed recipe that is already saved is shown as its row.
        if let Some(id) = self.saved_preview_id() {
            let saved = store.models(&agent).iter().filter(|m| {
                m.recipe()
                    .is_some_and(|r| r.id == id && r.variant.is_none())
            });
            return vec![group("", Kind::Saved, false, saved.cloned().collect())];
        }
        let column = self.has_column();
        let searching = self.searching(cx);
        let query = self.query.read(cx).value();
        let mut matches = self.matches(&agent, query.trim(), cx);
        // As the column does (`shown_source`): a source without models is not shown, except a
        // provider that could not be listed.
        let shown_source = self.wanted_source(cx).filter(|wanted| {
            let has = |(m, _): &(Model, u32)| store.model_source(&agent, m).0 == **wanted;
            let failed = || match wanted {
                Source::Provider(provider) => store
                    .runtime(&agent)
                    .is_some_and(|rt| rt.models_state.model_errors.contains_key(provider)),
                _ => false,
            };
            column && (matches.iter().any(has) || (!searching && failed()))
        });
        let mut groups = Vec::new();
        if searching && shown_source.is_none() {
            let of = |download: bool| -> Vec<&(Model, u32)> {
                let wanted = |m: &Model| match store.model_source(&agent, m) {
                    (_, true) => false,
                    (source, false) => (source == Source::Download) == download,
                };
                matches.iter().filter(|(m, _)| wanted(m)).collect()
            };
            let mut found = [
                ("Ready to use", Kind::Ready, of(false)),
                ("To download", Kind::ToDownload, of(true)),
            ];
            // The part with the best match leads; what can be used now when both have it.
            let best = |part: &[&(Model, u32)]| part.first().map(|(_, score)| *score);
            if best(&found[1].2) > best(&found[0].2) {
                found.reverse();
            }
            for (label, kind, part) in found {
                if !part.is_empty() {
                    let shown = part.into_iter().map(|(m, _)| m.clone()).collect();
                    groups.push(group(label, kind, true, shown));
                }
            }
        } else if !searching && shown_source.is_none() {
            let recent = self.recent_rows(&agent, cx);
            matches.retain(|(m, _)| !recent.iter().any(|r| r.key() == m.key()));
            if column {
                let filler = self.ready_models(&agent, &matches, recent.len(), cx);
                if !recent.is_empty() {
                    groups.push(group(RECENT, Kind::Recent, false, recent));
                }
                if !filler.is_empty() {
                    groups.push(group("Also ready to use", Kind::AlsoReady, true, filler));
                }
                return groups;
            }
            if !recent.is_empty() {
                groups.push(group(RECENT, Kind::Recent, true, recent));
            }
        }
        let shown_source = shown_source.cloned();
        let limit = match (searching, column) {
            (true, _) => usize::MAX,
            (false, true) => SOURCE_ROW_LIMIT,
            (false, false) => GROUP_ROW_LIMIT,
        };
        let selected = self.selected_key(&agent, cx);
        let models = matches.into_iter().map(|(m, _)| m).collect();
        for source in store.models_by_source(&agent, models) {
            if shown_source.as_ref().is_some_and(|s| *s != source.source) {
                continue;
            }
            let mut cut = |label: String, kind, headed, mut shown: Vec<Model>| {
                // The current model is never among those left out.
                if let Some(at) = shown
                    .iter()
                    .position(|m| selected.as_deref() == Some(m.key().as_str()))
                    && at >= limit
                {
                    shown.swap(at, limit - 1);
                }
                let hidden = shown.len().saturating_sub(limit);
                shown.truncate(limit);
                groups.push(Group {
                    label,
                    kind,
                    headed,
                    shown,
                    hidden,
                });
            };
            if (!searching || shown_source.is_some()) && !source.models.is_empty() {
                cut(
                    source.name.clone(),
                    Kind::Source(source.source.clone()),
                    !column,
                    source.models,
                );
            }
            if !source.apart.is_empty() {
                let count = source.apart.len();
                let recipes = if count == 1 { "recipe" } else { "recipes" };
                let label = match &source.source {
                    Source::Node(_) => {
                        format!("{count} {recipes} not on the disk of {}", source.name)
                    }
                    _ if count == 1 => "1 recipe does not fit this machine".to_string(),
                    _ => format!("{count} {recipes} do not fit this machine"),
                };
                let open = self.apart_open(&source.source, cx);
                let shown = if open { source.apart } else { Vec::new() };
                cut(label, Kind::Apart(source.source), false, shown);
            }
        }
        groups
    }

    /// What fills the list under a few recent models: models that can be used now, the first
    /// of each source, then the second of each, and so on. Not a recipe its provider does not
    /// support: choosing it does nothing.
    fn ready_models(
        &self,
        agent: &str,
        others: &[(Model, u32)],
        recent: usize,
        cx: &App,
    ) -> Vec<Model> {
        if recent >= FEW_RECENT {
            return Vec::new();
        }
        let usable = |m: &Model| m.recipe().is_none_or(|r| !r.unsupported());
        let others = others.iter().map(|(m, _)| m.clone()).filter(usable);
        let mut sources = self
            .store
            .read(cx)
            .models_by_source(agent, others.collect());
        sources.retain(|s| s.source != Source::Download);
        let longest = sources.iter().map(|s| s.models.len()).max().unwrap_or(0);
        (0..longest)
            .flat_map(|n| sources.iter().filter_map(move |s| s.models.get(n)))
            .take(FILLED_ROWS - recent)
            .cloned()
            .collect()
    }

    /// The picker's rows: the groups' headings and models, with context size,
    /// modalities and mesh node. Shared by the modal, setup and the delegate
    /// dialog.
    pub(crate) fn rows(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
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
        self.show_wanted(cx);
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
        // An open menu goes with its row, or the keys would act on a menu nobody sees.
        self.recipe_ui
            .options
            .take_if(|menu| !pickable.iter().any(|row| row.key == menu.key));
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

        // Only a provider's own group has a heading for its account. Elsewhere
        // the budget its models share goes on just the first row.
        let headed: Vec<String> = groups
            .iter()
            .filter_map(|g| match &g.kind {
                Kind::Source(Source::Provider(provider)) => Some(provider.clone()),
                _ => None,
            })
            .collect();
        let mut shared_usage_shown: HashSet<_> = headed
            .into_iter()
            .map(|provider| (provider, None))
            .collect();
        // The column has the usage of the agent's own accounts, always in view.
        let column = self.has_column();
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut headings = Vec::new();
        let mut models_listed = 0;
        let mut sheet_cap = None;
        for Group {
            label,
            kind,
            headed,
            shown: models,
            hidden,
        } in groups
        {
            match &kind {
                Kind::Apart(source) => {
                    let open = !models.is_empty();
                    rows.push(self.apart_row(source, &label, open, cursor.as_deref(), &p, cx));
                }
                _ if headed => {
                    let account = match &kind {
                        Kind::Source(Source::Provider(provider)) => self
                            .store
                            .read(cx)
                            .runtime(&agent)
                            .and_then(|rt| rt.auth_state.accounts.account(provider))
                            .cloned(),
                        _ => None,
                    };
                    let heading = Heading {
                        row: rows.len(),
                        label: label.clone(),
                        kind: kind.clone(),
                        count: models.len() + hidden,
                        account,
                    };
                    rows.push(Self::heading(&heading, &p).into_any_element());
                    headings.push(heading);
                }
                _ => {}
            }
            let shared = !matches!(kind, Kind::Source(Source::Provider(_)));
            for m in models.iter() {
                let row_key = m.key();
                let store = self.store.read(cx);
                let usage = if m.node_id.is_none() {
                    if shared && !column && shared_usage_shown.insert((m.provider.clone(), None)) {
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
                    RowShape {
                        icon: !matches!(
                            kind,
                            Kind::Source(Source::Provider(_) | Source::Here | Source::Download)
                                | Kind::Apart(Source::Download)
                        ),
                        node: !matches!(kind, Kind::Source(_) | Kind::Apart(_)),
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
            let query = self.query.read(cx).value().trim().to_string();
            rows.push(
                div()
                    .p_6()
                    .text_sm()
                    .text_color(p.dim)
                    .text_center()
                    .child(if !query.is_empty() {
                        format!("No model matches “{query}”.")
                    } else if refreshing {
                        "Loading models…".to_string()
                    } else {
                        "No models here.".to_string()
                    })
                    .into_any_element(),
            );
        }
        rows
    }

    /// A recipe just added gets its source shown as soon as the list has it; the rows then
    /// put the highlight on it.
    fn show_wanted(&mut self, cx: &App) {
        // So does the highlighted one when its download ended: the highlight must not land on
        // the next recipe, where Enter downloads.
        let downloaded = || {
            let key = self.cursor.borrow().clone()?;
            let (model, _) = self.recipe_of_key(&key, cx)?;
            let (source, _) = self.store.read(cx).model_source(&self.agent(cx)?, &model);
            (self.wanted_source(cx) == Some(&Source::Download) && source == Source::Here)
                .then_some(key)
        };
        let wanted = self.recipe_ui.wanted.borrow().clone().or_else(downloaded);
        let Some(((model, _), agent)) = wanted
            .and_then(|key| self.recipe_of_key(&key, cx))
            .zip(self.agent(cx))
        else {
            return;
        };
        let (source, apart) = self.store.read(cx).model_source(&agent, &model);
        if self.searching(cx) {
            // A search narrowed to "Download" is narrowed to the recipe's new place.
            if self.narrowed == Some(Source::Download) {
                self.narrowed = Some(source);
                self.reveal_source.set(true);
            }
            return;
        }
        if apart && !self.apart_toggled.contains(&source) {
            self.apart_toggled.push(source.clone());
        }
        self.source = Some(source);
        self.reveal_source.set(true);
    }

    /// The frame of a model's row, with the provider's icon when `shape` asks for it.
    pub(super) fn row(
        &self,
        m: &Model,
        name: String,
        shape: &RowShape,
        is_selected: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let key = m.key();
        h_flex()
            .id(kit::keyed("model-row", key.clone()))
            .role(Role::ListBoxOption)
            .aria_label(name)
            .aria_selected(is_selected)
            .cursor_pointer()
            .gap_2p5()
            .px_2p5()
            .py_1p5()
            .rounded(kit::rpx(8.))
            .items_start()
            .when(is_selected, |el| el.bg(p.card))
            .when(shape.cursor == Some(key.as_str()), |el| el.bg(p.card_hover))
            .when(shape.icon, |el| {
                let icon = kit::provider_icon(&m.provider, 15., p.dim);
                el.child(h_flex().flex_none().h(kit::rpx(ROW_LINES_H)).child(icon))
            })
            .on_mouse_move(cx.listener(move |this, _, _, cx| this.point_at(&key, cx)))
    }

    /// The first line of a row: the model's name, marked when it is the chosen one.
    pub(super) fn row_title(name: String, is_selected: bool, quiet: bool, p: &Palette) -> Div {
        h_flex()
            .gap_1p5()
            .child(
                div()
                    .min_w_0()
                    .text_sm()
                    .font_semibold()
                    .truncate()
                    .when(quiet, |el| el.text_color(p.dim))
                    .when(is_selected, |el| el.text_color(p.accent))
                    .child(name),
            )
            .when(is_selected, |el| {
                el.child(kit::icon(IconName::Check, 13., p.accent))
            })
    }

    /// The end of a row, level with its first two lines.
    pub(super) fn row_end(is_selected: bool, p: &Palette) -> Div {
        h_flex()
            .flex_none()
            .h(kit::rpx(ROW_LINES_H))
            .gap_2p5()
            .text_xs()
            .text_color(if is_selected { p.muted } else { p.dim })
    }

    fn model_row(
        &self,
        m: &Model,
        mut shape: RowShape,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Some(info) = m.recipe() {
            return self.recipe_row(m, &info, shape, p, cx);
        }
        let untuned = self.untuned(m, cx);
        let id = m.key();
        let is_selected = shape.selected == Some(id.as_str());
        let color = if is_selected { p.muted } else { p.dim };
        let title =
            Self::row_title(m.label.clone(), is_selected, false, p).children(shape.node_chip(m, p));
        // Nothing is said of what is not known (a local file has neither).
        let modalities = m.modalities.iter().map(|modality| {
            let tip = format!("Supports {modality} input");
            let key = format!("{id}:{modality}");
            div()
                .id(kit::keyed("model-modality", key))
                .tooltip(move |window, cx| kit::wrap_tip(tip.clone()).build(window, cx))
                .child(kit::icon(kit::modality_icon(modality), 13., color))
        });
        let context = m.context_short().map(|short| {
            let tip = format!("{} token context window", m.context.unwrap_or_default());
            div()
                .id(kit::keyed("model-ctx", id.clone()))
                .min_w(kit::rpx(30.))
                .text_right()
                .tooltip(move |window, cx| kit::wrap_tip(tip.clone()).build(window, cx))
                .child(short)
        });
        let end = Self::row_end(is_selected, p)
            .children(shape.usage.take())
            .when(untuned, |el| {
                let tip = "No recipe covers this file: it runs with llama.cpp's defaults.";
                el.child(
                    div()
                        .id(kit::keyed("model-untuned", id.clone()))
                        .child("No recipe")
                        .tooltip(move |window, cx| kit::wrap_tip(tip).build(window, cx)),
                )
            })
            .child(h_flex().gap_1().children(modalities))
            .children(context);
        self.row(m, m.label.clone(), &shape, is_selected, p, cx)
            .child(
                v_flex().flex_1().min_w_0().gap_0p5().child(title).child(
                    div()
                        .text_xs()
                        .text_color(p.dim)
                        .font_family(kit::mono_family(cx))
                        .truncate()
                        .child(m.id.clone()),
                ),
            )
            .child(end)
            .on_click(cx.listener(move |this, _, _, cx| this.pick(id.clone(), cx)))
            // A film scene or a test finds the row by its model's name:
            // `role:listboxoption label:"<model label>"`. Inert in a release build.
            .test_support()
            .into_any_element()
    }

    /// The row that shows and hides the recipes `source` lists apart.
    fn apart_row(
        &self,
        source: &Source,
        label: &str,
        open: bool,
        cursor: Option<&str>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = format!("apart:{source:?}");
        let chevron = if open {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        };
        let source = source.clone();
        h_flex()
            .id(kit::keyed("model-apart", key.clone()))
            .test_support()
            .role(Role::ListBoxOption)
            .aria_label(label.to_string())
            .cursor_pointer()
            .gap_1p5()
            .px_2p5()
            .py_1p5()
            .rounded(kit::rpx(8.))
            .text_xs()
            .text_color(p.muted)
            .when(cursor == Some(key.as_str()), |el| el.bg(p.card_hover))
            .child(kit::icon(chevron, 14., p.dim))
            .child(label.to_string())
            .on_mouse_move(cx.listener(move |this, _, _, cx| this.point_at(&key, cx)))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_apart(source.clone(), cx)))
            .into_any_element()
    }

    /// The mouse moved over the row with this key: the highlight follows it. Not
    /// `on_hover`: that fires too when rows scroll under a resting pointer.
    pub(super) fn point_at(&mut self, key: &str, cx: &mut Context<Self>) {
        if self.cursor.get_mut().as_deref() != Some(key) {
            *self.cursor.get_mut() = Some(key.to_string());
            // The user moved the highlight: a recipe just added no longer takes it.
            *self.recipe_ui.wanted.get_mut() = None;
            cx.notify();
        }
    }

    /// The icon of a source.
    pub(super) fn source_icon(source: &Source, size: f32, color: Hsla) -> AnyElement {
        let name = match source {
            Source::Provider(provider) => return kit::provider_icon(provider, size, color),
            Source::Here => IconName::HardDrive,
            Source::Node(_) => IconName::Network,
            Source::Download => IconName::Download,
        };
        kit::icon(name, size, color).into_any_element()
    }

    /// A group's heading: icon, label and model count.
    fn heading(h: &Heading, p: &Palette) -> Div {
        let icon = match &h.kind {
            Kind::Source(source) => Self::source_icon(source, 12., p.dim),
            Kind::ToDownload => Self::source_icon(&Source::Download, 12., p.dim),
            Kind::Ready | Kind::AlsoReady => {
                kit::icon(IconName::Check, 12., p.dim).into_any_element()
            }
            _ => kit::icon(IconName::Clock, 12., p.dim).into_any_element(),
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
                    .and_then(|account| Self::usage_indicator(&h.label, account, p)),
            )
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
                        .w(kit::rpx(40.))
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
                .h(kit::rpx(EDGE_FADE_H))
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
                .child(fade(true).top_full().h(kit::rpx(EDGE_FADE_H)))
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
