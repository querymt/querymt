//! The regions of the Sessions page (`QmtApp::render_sessions`): what the
//! store gives it, the header and the search, the tabs and notes, and the body.

use super::*;

/// What the Sessions page shows, read from the store once per frame.
pub(super) struct SessionsData {
    pub(super) p: Palette,
    /// Something is typed in the search field.
    pub(super) searching: bool,
    pub(super) no_agents: bool,
    pub(super) no_roots: bool,
    pub(super) refreshing: bool,
    pub(super) loading: bool,
    pub(super) catalog_loading: bool,
    pub(super) errors: Vec<String>,
    pub(super) counts: [(SessionTab, &'static str, usize); 4],
    pub(super) filters: SessionFilters,
    pub(super) show_location: bool,
    pub(super) refinements: Vec<&'static str>,
    pub(super) unknown_lifecycle: usize,
    pub(super) groups: Vec<Group>,
    pub(super) has_groups: bool,
}

/// A button that asks the store to refresh every agent's sessions.
fn retry_button(id: &'static str, label: &'static str, cx: &mut Context<QmtApp>) -> AnyElement {
    kit::button(id)
        .small()
        .label(label)
        .on_click(cx.listener(|this, _, _, cx| this.store.update(cx, |s, cx| s.refresh_all(cx))))
        .into_any_element()
}

/// Inputs every row depends on: a change rebuilds the whole list.
pub(super) fn sessions_global_key(rc: &RowCtx, filters: &SessionFilters) -> u64 {
    hash_of(|h| {
        (rc.show_agent, rc.all_tab, rc.searching).hash(h);
        // A filter change starts the list over at the top.
        (
            filters.runtime as u8,
            filters.location as u8,
            filters.resolution as u8,
            filters.archive as u8,
        )
            .hash(h);
        let mut agents: Vec<_> = rc.agents.iter().collect();
        agents.sort_by(|a, b| a.0.cmp(b.0));
        for (id, a) in agents {
            (
                id,
                &a.name,
                a.connected,
                a.can_pin,
                a.can_lifecycle,
                a.can_delete,
            )
                .hash(h);
        }
    })
}

impl QmtApp {
    /// Read the page's inputs: the agents, the sessions the filters let through,
    /// and those grouped (pinned, recent, then by workspace).
    pub(super) fn sessions_data(
        &self,
        p: Palette,
        query: &str,
        cx: &mut Context<Self>,
    ) -> (SessionsData, RowCtx) {
        let store = self.store.read(cx);
        let connected = store.connected_ids();
        let refreshing = store
            .configs()
            .iter()
            .any(|c| store.runtime(&c.id).is_some_and(|r| r.connection.busy));
        let loading = connected.iter().any(|id| {
            store
                .runtime(id)
                .is_some_and(|r| !r.catalog.sessions_loaded)
        });
        // First page shown, older pages still arriving: counts and search
        // are incomplete until they finish.
        let catalog_loading = connected
            .iter()
            .any(|id| store.runtime(id).is_some_and(|r| r.catalog.catalog_loading));
        let errors: Vec<String> = connected
            .iter()
            .filter_map(|id| {
                let err = store.runtime(id)?.catalog.sessions_error.clone()?;
                let name = store.config(id).map(|c| c.name.clone()).unwrap_or_default();
                Some(format!("{name}: {err}"))
            })
            .collect();
        let agents: HashMap<String, AgentInfo> = store
            .configs()
            .iter()
            .map(|c| {
                let rt = store.runtime(&c.id);
                let info = AgentInfo {
                    name: c.name.clone(),
                    connected: rt.is_some_and(|r| r.is_connected()),
                    can_pin: rt.is_some_and(|r| r.can_pin()),
                    can_lifecycle: rt.is_some_and(|r| r.can_set_lifecycle()),
                    can_delete: rt
                        .is_some_and(|r| r.is_connected() && r.catalog.can_delete_sessions),
                };
                (c.id.clone(), info)
            })
            .collect();
        // By reference: the page reads the whole catalog every frame, and
        // only the grouped rows are cloned, once.
        let roots: Vec<&SessionSummary> = store
            .all_sessions()
            .into_iter()
            .filter(|s| s.root)
            .collect();
        let agent_name = |id: &str| agents.get(id).map(|a| a.name.as_str()).unwrap_or_default();

        let count = |tab| roots.iter().filter(|s| in_tab(s, tab)).count();
        let counts = [
            (SessionTab::Open, "Open", count(SessionTab::Open)),
            (
                SessionTab::Resolved,
                "Resolved",
                count(SessionTab::Resolved),
            ),
            (
                SessionTab::Archived,
                "Archived",
                count(SessionTab::Archived),
            ),
            (SessionTab::All, "All", roots.len()),
        ];
        // Location only applies while remote sessions are listed.
        let show_location = store.prefs().show_remote_sessions;
        let mut filters = self.sessions.filters;
        if !show_location {
            filters.location = LocationFilter::Any;
        }
        // The runtime can wait on work that does not require the user.
        let needs_input: crate::util::FastSet<(&str, &str)> = store
            .requests()
            .iter()
            .filter(|r| r.is_pending() && !r.offline)
            .filter_map(|r| Some((r.agent_id.as_str(), r.session_id.as_deref()?)))
            .collect();
        let refinements = filters.refinements(show_location);
        let unknown_lifecycle = roots.iter().filter(|s| !s.lifecycle_known).count();
        let mut visible: Vec<&SessionSummary> = roots
            .iter()
            .copied()
            .filter(|s| {
                matches_lifecycle(s, filters.resolution, filters.archive)
                    && matches_refinements(
                        s,
                        &filters,
                        needs_input.contains(&(s.agent_id.as_str(), s.id.as_str())),
                    )
                    && matches_query(s, agent_name(&s.agent_id), query)
            })
            .collect();
        visible.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));

        // Pinned, then recently opened, then workspaces by latest activity.
        // Pinned and recent rows also stay in their workspace group.
        let mut groups: Vec<Group> = Vec::new();
        let pinned: Vec<SessionSummary> = visible
            .iter()
            .filter(|s| s.pinned)
            .map(|s| (*s).clone())
            .collect();
        if !pinned.is_empty() {
            groups.push(Group {
                key: PINNED_KEY.into(),
                name: "Pinned sessions".into(),
                kind: GroupKind::Pinned,
                sessions: pinned,
            });
        }
        // Visible by `(agent, session)`, so the recent list (up to 50) does
        // not scan the catalog once per entry.
        let by_key: crate::util::FastMap<(&str, &str), &SessionSummary> = visible
            .iter()
            .map(|s| ((s.agent_id.as_str(), s.id.as_str()), *s))
            .collect();
        let recent: Vec<SessionSummary> = store
            .prefs()
            .recent_sessions
            .iter()
            .filter_map(|(agent, id)| by_key.get(&(agent.as_str(), id.as_str())))
            .filter(|s| !s.pinned)
            .map(|s| (*s).clone())
            .collect();
        if !recent.is_empty() {
            groups.push(Group {
                key: RECENT_KEY.into(),
                name: "Recent sessions".into(),
                kind: GroupKind::Recent,
                sessions: recent,
            });
        }
        // Workspace groups by key, so each row does not scan the groups.
        let mut workspace_ix: crate::util::FastMap<String, usize> = Default::default();
        for s in visible {
            let s = s.clone();
            let cwd = s.group_cwd().to_string();
            match workspace_ix.get(&cwd) {
                Some(&ix) => groups[ix].sessions.push(s),
                None => {
                    workspace_ix.insert(cwd.clone(), groups.len());
                    groups.push(Group {
                        name: if cwd.is_empty() {
                            "No workspace".into()
                        } else {
                            workspace_name(&cwd)
                        },
                        key: cwd,
                        kind: GroupKind::Workspace,
                        sessions: vec![s],
                    });
                }
            }
        }
        let rc = RowCtx {
            p,
            show_agent: connected.len() > 1,
            all_tab: !filters.filters_lifecycle(),
            searching: !query.is_empty(),
            agents,
            mono: kit::mono_family(cx),
        };
        let data = SessionsData {
            p,
            searching: rc.searching,
            no_agents: connected.is_empty(),
            no_roots: roots.is_empty(),
            refreshing,
            loading,
            catalog_loading,
            errors,
            counts,
            filters,
            show_location,
            refinements,
            unknown_lifecycle,
            has_groups: !groups.is_empty(),
            groups,
        };
        (data, rc)
    }

    /// The list entries of the groups, in order.
    pub(super) fn sessions_entries(&self, groups: Vec<Group>, rc: &RowCtx, cx: &App) -> Vec<Entry> {
        let store = self.store.read(cx);
        let mut entries = Vec::new();
        for (i, g) in groups.into_iter().enumerate() {
            self.push_group_entries(&mut entries, g, i == 0, rc, store);
        }
        entries
    }

    pub(super) fn sessions_header(d: &SessionsData, cx: &mut Context<Self>) -> Div {
        let (p, refreshing) = (d.p, d.refreshing);
        kit::page_header(
            "Sessions",
            None,
            None,
            vec![
                kit::loading_icon_button(
                    "sessions-refresh",
                    IconName::RefreshCw,
                    "Refresh sessions",
                    refreshing,
                    24.,
                )
                .on_click(
                    cx.listener(|this, _, _, cx| this.store.update(cx, |s, cx| s.refresh_all(cx))),
                )
                .into_any_element(),
            ],
            &p,
        )
    }

    pub(super) fn sessions_search(&self, p: &Palette) -> Div {
        h_flex()
            .h(kit::rpx(40.))
            .px_3()
            .gap_2()
            .rounded(kit::rpx(10.))
            .bg(p.card)
            .child(kit::icon(IconName::Search, 15., p.dim))
            .child(
                kit::input(&self.sessions.query)
                    .appearance(false)
                    .cleanable(true)
                    .flex_1(),
            )
    }

    /// The lifecycle tabs, with their counts.
    pub(super) fn sessions_tabs(d: &SessionsData, cx: &mut Context<Self>) -> Div {
        let (p, counts, tab) = (d.p, d.counts, d.filters.tab());
        let catalog_loading = d.catalog_loading;
        let catalog_note = catalog_loading.then(|| {
            h_flex()
                .ml_auto()
                .pb_2()
                .gap_1p5()
                .text_xs()
                .text_color(p.dim)
                .child(kit::spinner("sessions-catalog-spinner", 12., p.dim))
                .child("Loading older sessions…")
        });
        h_flex()
            .gap_5()
            .border_b_1()
            .border_color(p.border)
            .children(counts.into_iter().map(|(t, label, n)| {
                let active = Some(t) == tab;
                h_flex()
                    .id(label)
                    .gap_1p5()
                    .pb_2()
                    .mb(kit::rpx(-1.))
                    .cursor_pointer()
                    .text_sm()
                    .border_b(kit::rpx(2.))
                    .border_color(if active { p.text } else { transparent_black() })
                    .text_color(if active { p.text } else { p.muted })
                    .when(active, |el| el.font_medium())
                    .child(label)
                    .child(div().text_xs().text_color(p.dim).child(n.to_string()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.sessions.filters.set_tab(t);
                        cx.notify();
                    }))
            }))
            .children(catalog_note)
    }

    /// The refinements beyond the tab, with a way back to just the tab.
    pub(super) fn sessions_refinements(d: &SessionsData, cx: &mut Context<Self>) -> Option<Div> {
        let (p, refinements) = (d.p, &d.refinements);
        (!refinements.is_empty()).then(|| {
            h_flex()
                .gap_2()
                .text_xs()
                .text_color(p.muted)
                .child(kit::icon(IconName::SlidersHorizontal, 13., p.dim))
                .child(refinements.join(" · "))
                .child(
                    kit::flat_btn("sessions-clear-refinements", true, true, &p)
                        .h(kit::rpx(24.))
                        .px(kit::rpx(8.))
                        .text_xs()
                        .child("Clear")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sessions.filters.reset_refinements();
                            cx.notify();
                        })),
                )
        })
    }

    /// Agents without lifecycle support only appear in All; say so.
    pub(super) fn sessions_coverage(d: &SessionsData, cx: &mut Context<Self>) -> Option<Div> {
        let (p, filters, unknown_lifecycle) = (d.p, d.filters, d.unknown_lifecycle);
        (filters.filters_lifecycle() && unknown_lifecycle > 0).then(|| {
            h_flex()
                .gap_2()
                .text_xs()
                .text_color(p.dim)
                .child(kit::icon(IconName::Info, 13., p.dim))
                .child(format!(
                    "{unknown_lifecycle} {} without lifecycle state {} only in All.",
                    if unknown_lifecycle == 1 {
                        "session"
                    } else {
                        "sessions"
                    },
                    if unknown_lifecycle == 1 {
                        "appears"
                    } else {
                        "appear"
                    },
                ))
                .child(
                    kit::button("sessions-view-all")
                        .ghost()
                        .xsmall()
                        .label("View all")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sessions.filters.set_tab(SessionTab::All);
                            cx.notify();
                        })),
                )
        })
    }

    /// Refresh failed but older results are still listed.
    pub(super) fn sessions_inline_error(d: &SessionsData, cx: &mut Context<Self>) -> Option<Div> {
        let (p, errors, no_roots) = (d.p, &d.errors, d.no_roots);
        (!errors.is_empty() && !no_roots).then(|| {
            h_flex()
                .gap_2()
                .px_3()
                .py_2()
                .rounded(kit::rpx(10.))
                .bg(p.danger.opacity(0.1))
                .text_sm()
                .child(kit::icon(IconName::TriangleAlert, 15., p.danger))
                .child(div().flex_1().min_w_0().child(format!(
                    "Sessions could not be refreshed. {}",
                    errors.join(" · ")
                )))
                .child(retry_button("sessions-retry-inline", "Retry", cx))
        })
    }

    /// The list, or the panel that says why there is none. The flag tells the
    /// list from a panel, since the list scrolls itself.
    pub(super) fn sessions_body(
        &mut self,
        d: &SessionsData,
        entries: Vec<Entry>,
        rc: RowCtx,
        global: u64,
        cx: &mut Context<Self>,
    ) -> (AnyElement, bool) {
        let (p, no_agents, no_roots, loading) = (d.p, d.no_agents, d.no_roots, d.loading);
        let (errors, refinements, searching, has_groups) =
            (&d.errors, &d.refinements, d.searching, d.has_groups);
        let tab = d.filters.tab();
        let mut list_body = false;
        let body = if no_agents && no_roots {
            state_panel(
                IconName::PlugZap,
                "No agents connected",
                "Connect an agent before browsing or creating sessions.",
                Some(
                    kit::button("sessions-open-agents")
                        .primary()
                        .small()
                        .label("Open agents")
                        .on_click(cx.listener(|this, _, _, cx| this.go(Page::Agents, cx)))
                        .into_any_element(),
                ),
                &p,
            )
        } else if !errors.is_empty() && no_roots {
            state_panel(
                IconName::TriangleAlert,
                "Sessions could not be loaded",
                errors.join(" · "),
                Some(retry_button("sessions-retry", "Try again", cx)),
                &p,
            )
        } else if loading && no_roots {
            skeleton_rows()
        } else if no_roots {
            state_panel(
                IconName::MessageSquarePlus,
                "No sessions yet",
                "Start a task and its conversation will appear here.",
                Some(
                    kit::button("sessions-new")
                        .primary()
                        .small()
                        .label("New session")
                        .on_click(cx.listener(|this, _, window, cx| this.new_session(window, cx)))
                        .into_any_element(),
                ),
                &p,
            )
        } else if !has_groups && (searching || !refinements.is_empty()) {
            state_panel(
                IconName::SearchX,
                "No matching sessions",
                "Try another search or clear the filters.",
                Some(
                    kit::button("sessions-clear-search")
                        .small()
                        .label("Clear filters")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.sessions.query.update(cx, |s, cx| {
                                s.set_value(SharedString::default(), window, cx)
                            });
                            this.sessions.filters.reset_refinements();
                            cx.notify();
                        }))
                        .into_any_element(),
                ),
                &p,
            )
        } else if !has_groups {
            let (icon, title, text) = match tab {
                Some(SessionTab::Resolved) => (
                    IconName::CircleCheck,
                    "No resolved sessions",
                    "Sessions you mark as resolved appear here.",
                ),
                Some(SessionTab::Archived) => (
                    IconName::Archive,
                    "No archived sessions",
                    "Sessions you archive appear here.",
                ),
                _ => (
                    IconName::MessageSquarePlus,
                    "No open sessions",
                    "Browse All to find resolved and archived sessions.",
                ),
            };
            let (label, target) = if tab == Some(SessionTab::Resolved) {
                ("View open sessions", SessionTab::Open)
            } else {
                ("View all sessions", SessionTab::All)
            };
            state_panel(
                icon,
                title,
                text,
                Some(
                    kit::button("sessions-switch-tab")
                        .small()
                        .label(label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.sessions.filters.set_tab(target);
                            cx.notify();
                        }))
                        .into_any_element(),
                ),
                &p,
            )
        } else {
            let rem = gpui_kit::component::Theme::global(cx).font_size;
            let metrics = text_metrics(rem, &kit::sans_family(cx), &rc.mono);
            self.sessions.list.sync(entries, rc, global, metrics);
            list_body = true;
            let render =
                cx.processor(|this: &mut Self, ix: usize, _, cx| this.render_session_entry(ix, cx));
            list(self.sessions.list.state.clone(), move |ix, window, cx| {
                render(ix, window, cx)
            })
            .size_full()
            .pb_6()
            .into_any_element()
        };
        (body, list_body)
    }
}
