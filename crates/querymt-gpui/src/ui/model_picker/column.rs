//! The column of sources at the left of the main window's picker. The list at its right
//! shows one of them ("Recent" when it opens). While searching the column filters the
//! matches: it counts them per source, and the source chosen before is shown again when the
//! search is cleared.

use super::*;
use crate::store::accounts::{
    UsageLevel, headline_limit, limit_label, now_secs, percent_label, resets_label, summary_lines,
};
use crate::store::recipes::RowState;

/// Width of the column, at the design's text size.
const COLUMN_W: f32 = 208.;

/// One line of the column.
#[derive(Clone)]
pub(super) struct SourceLine {
    /// `None`: "Recent", or every match while searching.
    pub(super) source: Option<Source>,
    pub(super) name: String,
    /// Models listed there, or its matches while searching.
    pub(super) count: usize,
}

impl ModelPicker {
    /// The picker is the main window's dialog, which has room for the column. Setup, the
    /// delegate dialog and the quick panel show every source in one list.
    pub(super) fn has_column(&self) -> bool {
        #[cfg(test)]
        if self.one_list_for_test {
            return false;
        }
        self.open && self.is_dialog.get()
    }

    /// The source the list shows: while searching the one the matches are narrowed to, as
    /// long as it has any. `None`: "Recent", or every match.
    pub(super) fn shown_source(&self, lines: &[SourceLine], cx: &App) -> Option<Source> {
        let wanted = self.wanted_source(cx)?;
        lines
            .iter()
            .any(|line| line.source.as_ref() == Some(wanted) && self.can_show(line, cx))
            .then(|| wanted.clone())
    }

    /// The source chosen in the column, whether or not it can be shown.
    pub(super) fn wanted_source(&self, cx: &App) -> Option<&Source> {
        if self.searching(cx) {
            self.narrowed.as_ref()
        } else {
            self.source.as_ref()
        }
    }

    /// While searching, a source without a match is not shown.
    fn can_show(&self, line: &SourceLine, cx: &App) -> bool {
        line.count > 0 || !self.searching(cx)
    }

    /// The lines of the column. They stay in place while searching; only the counts change.
    pub(super) fn source_lines(&self, cx: &App) -> Vec<SourceLine> {
        let Some(agent) = self.agent(cx) else {
            return Vec::new();
        };
        let searching = self.searching(cx);
        let store = self.store.read(cx);
        let by_source = |query: &str| {
            let models = self.matches(&agent, query, cx);
            store.models_by_source(&agent, models.into_iter().map(|(m, _)| m).collect())
        };
        let mut lines: Vec<SourceLine> = by_source("")
            .into_iter()
            .map(|s| SourceLine {
                source: Some(s.source),
                name: s.name,
                count: s.models.len(),
            })
            .collect();
        // A provider that could not be listed keeps its line.
        if let Some(rt) = store.runtime(&agent) {
            for provider in rt.models_state.model_errors.keys() {
                let source = Some(Source::Provider(provider.clone()));
                if !lines.iter().any(|line| line.source == source) {
                    let providers =
                        |line: &&SourceLine| matches!(line.source, Some(Source::Provider(_)));
                    let at = lines.iter().filter(providers).count();
                    let name = provider.clone();
                    lines.insert(
                        at,
                        SourceLine {
                            source,
                            name,
                            count: 0,
                        },
                    );
                }
            }
        }
        let (name, count) = if searching {
            let found = match self.preview_shown() {
                true => Vec::new(),
                false => by_source(self.query.read(cx).value().trim()),
            };
            for line in &mut lines {
                line.count = found
                    .iter()
                    .find(|s| Some(&s.source) == line.source.as_ref())
                    .map_or(0, |s| s.models.len() + s.apart.len());
            }
            let all = lines.iter().map(|line| line.count).sum();
            ("All matches", all)
        } else {
            (RECENT, self.recent_rows(&agent, cx).len())
        };
        lines.insert(
            0,
            SourceLine {
                source: None,
                name: name.to_string(),
                count,
            },
        );
        lines
    }

    /// Show a source, or narrow the matches to it; once more shows all matches again.
    pub(super) fn show_source(&mut self, source: Option<Source>, cx: &mut Context<Self>) {
        if self.searching(cx) {
            self.narrowed = source.filter(|s| self.narrowed.as_ref() != Some(s));
        } else {
            self.source = source;
        }
        self.recipe_ui.details = None;
        self.recipe_ui.trust = None;
        self.recipe_ui.options = None;
        self.restart_highlight();
        cx.notify();
    }

    /// Tab and Shift+Tab: the next or previous source that has something to show.
    pub(super) fn step_source(&mut self, back: bool, cx: &mut Context<Self>) {
        let mut lines = self.source_lines(cx);
        let shown = self.shown_source(&lines, cx);
        lines.retain(|line| line.source.is_none() || self.can_show(line, cx));
        let len = lines.len();
        let Some(at) = lines.iter().position(|line| line.source == shown) else {
            return;
        };
        let to = if back { at + len - 1 } else { at + 1 } % len;
        let source = lines.swap_remove(to).source;
        // Not `show_source`: it takes a second choice of the same source as "all".
        if self.searching(cx) {
            self.narrowed = None;
        }
        self.show_source(source, cx);
        self.reveal_source.set(true);
    }

    pub(super) fn column(
        &self,
        lines: Vec<SourceLine>,
        shown: Option<Source>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let part = |source: &Source| match source {
            Source::Provider(_) => "Providers",
            Source::Here | Source::Node(_) => "Machines",
            Source::Download => "Get more",
        };
        let mut children: Vec<AnyElement> = Vec::new();
        let mut last = None;
        for line in lines {
            let title = line.source.as_ref().map(part);
            if title.is_some() && title != last {
                children.extend(title.map(|title| {
                    div()
                        .px_2()
                        .pt_2p5()
                        .pb_0p5()
                        .text_size(kit::rpx(11.5))
                        .font_semibold()
                        .text_color(p.dim)
                        .child(title)
                        .into_any_element()
                }));
            }
            last = title;
            if line.source == shown && self.reveal_source.take() {
                self.column_scroll.scroll_to_item(children.len());
            }
            let on = line.source == shown;
            children.push(self.source_line(line, on, p, cx));
        }
        v_flex()
            .id("model-sources")
            .role(Role::TabList)
            .aria_label("Sources")
            .w(kit::rpx(COLUMN_W))
            .max_w(relative(0.36))
            .flex_none()
            .h_full()
            .p_2()
            .gap(kit::rpx(1.))
            .border_r_1()
            .border_color(p.border)
            .overflow_y_scroll()
            .track_scroll(&self.column_scroll)
            .children(children)
            .into_any_element()
    }

    fn source_line(
        &self,
        line: SourceLine,
        on: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let SourceLine {
            source,
            name,
            count,
        } = line;
        let enabled = source.is_none() || count > 0 || !self.searching(cx);
        let icon = match &source {
            Some(source) => Self::source_icon(source, 14., p.dim),
            None if self.searching(cx) => {
                kit::icon(IconName::Search, 14., p.dim).into_any_element()
            }
            None => kit::icon(IconName::Clock, 14., p.dim).into_any_element(),
        };
        let mut tip = vec![name.clone()];
        let meter = match &source {
            Some(Source::Provider(provider)) => self.account(provider, cx).and_then(|account| {
                let limit = headline_limit(account)?;
                tip.extend(summary_lines(account, now_secs()));
                let color = kit::usage_color(UsageLevel::of(limit), p);
                Some(if limit.reached {
                    kit::icon(IconName::CircleAlert, 13., color).into_any_element()
                } else {
                    kit::usage_bar(limit.used_percent, color, p)
                        .w(kit::rpx(22.))
                        .flex_none()
                        .into_any_element()
                })
            }),
            Some(Source::Download) => self.running_download(cx).map(|(done, total)| {
                recipes::progress_bar(done, total, p)
                    .w(kit::rpx(22.))
                    .flex_none()
                    .into_any_element()
            }),
            _ => None,
        };
        let hover = p.card;
        h_flex()
            .id(kit::keyed("model-source", format!("{source:?}")))
            .role(Role::Tab)
            .aria_label(name.clone())
            .aria_selected(on)
            .flex_none()
            .gap_2()
            .px_2()
            .py(kit::rpx(5.))
            .rounded(kit::rpx(8.))
            .text_size(kit::rpx(13.5))
            .text_color(if on { p.text } else { p.muted })
            .when(on, |el| el.bg(p.card_hover))
            .when(!enabled, |el| el.opacity(0.45))
            .child(icon)
            .child(div().flex_1().min_w_0().truncate().child(name))
            .children(meter)
            .child(div().text_xs().text_color(p.dim).child(count.to_string()))
            .tooltip(move |window, cx| kit::wrap_tip(tip.join("\n")).build(window, cx))
            .when(enabled, |el| {
                el.cursor_pointer()
                    .when(!on, |el| el.hover(move |s| s.bg(hover)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.show_source(source.clone(), cx);
                    }))
            })
            .test_support()
            .into_any_element()
    }

    /// The account of one of the agent's own providers.
    fn account<'a>(
        &self,
        provider: &str,
        cx: &'a App,
    ) -> Option<&'a querymt::plugin::ProviderAccount> {
        let agent = self.agent(cx)?;
        let rt = self.store.read(cx).runtime(&agent)?;
        rt.auth_state.accounts.account(provider)
    }

    /// Bytes done and in all of the recipe that downloads.
    fn running_download(&self, cx: &App) -> Option<(u64, Option<u64>)> {
        let agent = self.agent(cx)?;
        let store = self.store.read(cx);
        let (id, _) = store.recipe_downloading(&agent)?;
        let info = store
            .models(&agent)
            .iter()
            .filter(|m| m.node_id.is_none())
            .filter_map(Model::recipe)
            .find(|info| info.id == id)?;
        match store.recipe_row_state(&agent, &info) {
            RowState::Downloading { done, total } => Some((done, total)),
            _ => None,
        }
    }

    /// What all models of the shown source have in common, over the list: the usage of the
    /// provider's account, or how many recipes fit.
    pub(super) fn source_note(
        &self,
        lines: &[SourceLine],
        shown: Option<&Source>,
        p: &Palette,
        cx: &App,
    ) -> Option<Div> {
        if self.searching(cx) || self.details_shown() || self.trust_shown() {
            return None;
        }
        let note = h_flex()
            .px_4()
            .pt_2p5()
            .pb_1()
            .gap_2()
            .text_xs()
            .text_color(p.dim);
        match shown? {
            Source::Provider(provider) => {
                let limit = headline_limit(self.account(provider, cx)?)?;
                let level = UsageLevel::of(limit);
                let color = kit::usage_color(level, p);
                let resets = resets_label(limit.resets_at, now_secs())
                    .map(|label| format!(", {}", label.to_lowercase()))
                    .unwrap_or_default();
                let name = limit_label(limit);
                Some(if limit.reached {
                    note.text_color(color)
                        .child(kit::icon(IconName::CircleAlert, 13., color))
                        .child(format!("{name} limit reached{resets}"))
                } else {
                    note.child(
                        kit::usage_bar(limit.used_percent, color, p)
                            .w(kit::rpx(120.))
                            .flex_none(),
                    )
                    .child(format!(
                        "{} of the {} limit{resets}",
                        percent_label(limit.used_percent),
                        name.to_lowercase()
                    ))
                })
            }
            Source::Download => {
                let count = lines
                    .iter()
                    .find(|line| line.source == Some(Source::Download))?
                    .count;
                Some(note.child(match count {
                    0 => "No recipe fits this machine.".to_string(),
                    1 => "1 recipe to download to this machine".to_string(),
                    n => format!("{n} recipes to download to this machine"),
                }))
            }
            _ => None,
        }
    }
}
