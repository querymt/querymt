//! Delegate routing dialog (desktop `DelegateModelDialog`): the delegates of
//! the open session's profile with the model each uses the next time it
//! starts, then, for one delegate, the model picker's rows, its reasoning
//! effort and "Use profile default". Opened from Session options, and from the
//! New Session page's Options for the session it starts next; there the model
//! picker's own dialog chooses for one delegate.

use gpui_kit::assets::IconName;
use gpui_kit::component::{StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::agents::modal_scrim;
use super::kit::ButtonExt as _;
use super::{Page, QmtApp, kit};
use crate::session::open::SessionKey;
use crate::store::Model;
use crate::store::delegates::{
    Assignment, DelegateState, Orphan, REASONING, Route, RouteChange, Routes,
};
use crate::store::types::model::find_model;
use crate::theme::{Palette, palette};

/// Height of the delegate's model list.
const LIST_H: f32 = 340.;

#[derive(Default)]
pub(super) struct DelegateDialog {
    pub open: bool,
    /// Delegate whose route is being chosen; `None`: the list of delegates.
    pub picking: Option<String>,
}

impl QmtApp {
    pub(super) fn open_delegate_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pane
            .update(cx, |pane, _| pane.composer.options_open = false);
        self.start.options_open = false;
        self.delegates = DelegateDialog {
            open: true,
            picking: None,
        };
        self.model_picker
            .update(cx, |picker, cx| picker.clear_query(window, cx));
        self.refresh_delegate_routes(cx);
        cx.notify();
    }

    /// The session the delegate dialog works on: the one in the main window,
    /// or on the New Session page the next one.
    pub(super) fn delegates_key(&self, cx: &App) -> Option<SessionKey> {
        if self.page == Page::Start {
            let store = self.store.read(cx);
            return store.launch_delegates_key(&store.primary_agent()?);
        }
        self.main_key(cx)
    }

    /// The keyboard after a delegate of the next session was chosen for, or
    /// their list was closed: Escape closes the list, else the prompt has it.
    pub(super) fn refocus_delegates(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.delegates.open {
            self.app_focus.focus(window, cx);
        } else if self.page == Page::Start {
            self.restore_focus(window, cx);
        }
    }

    /// Under the profile in the New Session page's Options: what its
    /// delegates run on, and the way to their list. Nothing without delegates.
    pub(super) fn launch_delegates_line(&self, p: &Palette, cx: &mut Context<Self>) -> Option<Div> {
        let key = self.delegates_key(cx)?;
        let store = self.store.read(cx);
        let rows = &store.delegate_state(&key)?.routes.as_ref()?.assignments;
        let n = rows.len();
        let chosen: Vec<&Assignment> = rows.iter().filter(|a| a.chosen()).collect();
        let text = match (n, chosen.as_slice()) {
            (0, _) => return None,
            (1, []) => "1 delegate, profile default".to_string(),
            (_, []) => format!("{n} delegates, profile default"),
            (_, [a]) => match &a.route {
                None => format!(
                    "{}: effort {}",
                    a.name,
                    reasoning_text(a.reasoning.as_deref(), None)
                ),
                route => {
                    let models = store.models(key.agent.as_str());
                    format!("{}: {}", a.name, route_label(route.as_ref(), models))
                }
            },
            (_, some) => format!("{} of {n} delegates with an override", some.len()),
        };
        Some(
            h_flex()
                .gap_2()
                .child(
                    div()
                        .debug_selector(|| "delegates-line".into())
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .text_color(p.muted)
                        .child(text),
                )
                .child(
                    kit::flat_btn("open-delegates", true, true, p)
                        .debug_selector(|| "open-delegates".into())
                        .child(kit::icon(IconName::Waypoints, 14., p.text))
                        .child(format!("Configure · {n}"))
                        .on_click(
                            cx.listener(|this, _, window, cx| {
                                this.open_delegate_dialog(window, cx)
                            }),
                        ),
                ),
        )
    }

    /// Choose another model for what the last start was refused.
    pub(super) fn repick_refused(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let refused = self
            .start
            .refused
            .as_ref()
            .map(|r| &r.refusal.delegates[..]);
        let one = match refused {
            Some([one]) => Some(one.agent_id.clone()),
            _ => None,
        };
        self.open_delegate_dialog(window, cx);
        if let Some(one) = one {
            self.delegates.open = false;
            self.pick_delegate(Some(one), window, cx);
        }
    }

    /// Use the profile's default for what the last start was refused.
    pub(super) fn reset_refused(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let refused = self.start.refused.as_ref();
        let refused = refused.map_or(Vec::new(), |r| r.refusal.delegates.clone());
        for delegate in refused {
            let change = RouteChange {
                route: None,
                reasoning: Some(None),
            };
            self.route_delegate(&delegate.agent_id, change, cx);
        }
        self.restore_focus(window, cx);
    }

    fn refresh_delegate_routes(&mut self, cx: &mut Context<Self>) {
        let Some(skey) = self.delegates_key(cx) else {
            return;
        };
        self.store
            .update(cx, |s, cx| s.refresh_delegates(&skey, cx));
    }

    fn route_delegate(&mut self, delegate: &str, change: RouteChange, cx: &mut Context<Self>) {
        let Some(skey) = self.delegates_key(cx) else {
            return;
        };
        self.store.update(cx, |s, cx| {
            s.set_delegate_route(&skey, delegate, change, cx)
        });
    }

    pub(super) fn pick_delegate(
        &mut self,
        agent: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.delegates.picking = agent;
        let picking = self.delegates.picking.is_some();
        self.model_picker.update(cx, |picker, cx| {
            picker.clear_query(window, cx);
            if picking {
                picker.focus_query(window, cx);
            }
        });
        if picking && self.page == Page::Start {
            self.open_model_picker(window, cx);
            // It stays closed when the agent has gone meanwhile.
            if !self.model_picker.read(cx).is_open() {
                self.delegates.picking = None;
            }
        }
        cx.notify();
    }

    /// Escape: back to the list from a delegate, then close. A save in
    /// flight keeps the dialog where it is.
    pub(super) fn close_delegate_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // The model picker lies over the list and closes itself.
        let covered = self.page == Page::Start && self.delegates.picking.is_some();
        if !self.delegates.open || covered {
            return false;
        }
        let busy = self.delegates_key(cx).is_some_and(|skey| {
            self.store
                .read(cx)
                .delegate_state(&skey)
                .is_some_and(|s| s.pending.is_some())
        });
        if !busy && self.delegates.picking.take().is_none() {
            self.delegates.open = false;
            self.refocus_delegates(window, cx);
        }
        true
    }

    /// The model the picker shows as chosen while a delegate is open.
    pub(super) fn delegate_selected_key(&self, cx: &App) -> Option<Option<String>> {
        let agent = self.delegates.picking.as_ref()?;
        let skey = self.delegates_key(cx)?;
        let routes = self.store.read(cx).delegate_state(&skey)?.routes.as_ref()?;
        Some(
            routes
                .assignments
                .iter()
                .find(|a| &a.agent_id == agent)
                .and_then(|a| a.route.as_ref())
                .map(Route::key),
        )
    }

    /// A model row was picked while a delegate is open: route it there.
    pub(super) fn route_delegate_model(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let Some(agent) = self.delegates.picking.clone() else {
            return false;
        };
        let store = self.store.read(cx);
        let Some(owner) = self.delegates_key(cx).map(|k| k.agent.to_string()) else {
            return true;
        };
        let Some(model) = find_model(store.models(&owner), key) else {
            return true;
        };
        let change = RouteChange {
            route: Some(Route::of(model)),
            reasoning: None,
        };
        self.route_delegate(&agent, change, cx);
        true
    }

    /// Recent models of the open delegate, for the picker's Recent group.
    pub(super) fn delegate_recent_models(&self, cx: &App) -> Option<Vec<crate::store::Model>> {
        let agent = self.delegates.picking.as_ref()?;
        let store = self.store.read(cx);
        let skey = self.delegates_key(cx)?;
        let owner = skey.agent.to_string();
        let profile = store
            .delegate_state(&skey)?
            .routes
            .as_ref()?
            .profile_id
            .clone();
        Some(
            store
                .recent_delegate_models(&owner, &profile, agent)
                .into_iter()
                .cloned()
                .collect(),
        )
    }

    pub(super) fn render_delegate_dialog(
        &self,
        radii: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let next = self.page == Page::Start;
        // One delegate of the next session: the model picker's dialog.
        if !self.delegates.open || (next && self.delegates.picking.is_some()) {
            return None;
        }
        let p = *palette(cx);
        let store = self.store.read(cx);
        let skey = self.delegates_key(cx)?;
        let owner = skey.agent.to_string();
        let state = store.delegate_state(&skey).cloned().unwrap_or_default();
        let routes = state.routes.clone();
        let models = store.models(&owner).to_vec();
        let reasoning_label = self
            .main_view(cx)
            .and_then(|v| v.reasoning_option())
            .map(|r| r.current_label())
            .filter(|l| !l.is_empty() && !next)
            .or_else(|| next.then(|| launch_effort(store)));

        let picking = self.delegates.picking.clone().and_then(|agent| {
            let routes = routes.as_ref()?;
            routes
                .assignments
                .iter()
                .find(|a| a.agent_id == agent)
                .cloned()
                .map(Picking::Delegate)
                .or_else(|| {
                    routes
                        .orphans
                        .iter()
                        .find(|o| o.agent_id == agent)
                        .cloned()
                        .map(Picking::Orphan)
                })
        });
        let busy = state.pending.is_some();
        let (title, description) = match &picking {
            Some(Picking::Delegate(a)) => (
                format!("Route {}", a.name),
                "The route applies the next time this delegate starts. Work already running is unchanged."
                    .to_string(),
            ),
            Some(Picking::Orphan(o)) => (
                format!("Route {}", o.agent_id),
                "This delegate was removed from the profile. Clear its saved route to finish cleanup."
                    .to_string(),
            ),
            None => (
                "Delegate routing".to_string(),
                match &routes {
                    Some(r) if r.reasoning_supported => format!(
                        "Choose the model and reasoning each {} delegate uses the next time it starts.",
                        r.profile_id
                    ),
                    Some(r) => format!(
                        "Choose which model each {} delegate uses the next time it starts.",
                        r.profile_id
                    ),
                    None => "Choose delegate routes for the next time they start.".into(),
                },
            ),
        };

        let body = match &picking {
            Some(Picking::Delegate(a)) => {
                self.delegate_picker(&owner, a, &state, reasoning_label.as_deref(), &p, cx)
            }
            Some(Picking::Orphan(o)) => v_flex().child(
                h_flex()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .rounded(kit::rpx(10.))
                    .bg(p.warn.opacity(0.1))
                    .text_sm()
                    .child(kit::icon(IconName::TriangleAlert, 15., p.warn))
                    .child(
                        v_flex()
                            .child(
                                div()
                                    .font_semibold()
                                    .child("Saved route for a removed delegate"),
                            )
                            .child(div().text_xs().text_color(p.muted).child(route_summary(
                                o.route.as_ref(),
                                o.reasoning.as_deref(),
                                routes.as_ref().is_some_and(|r| r.reasoning_supported),
                                reasoning_label.as_deref(),
                                &models,
                            ))),
                    ),
            ),
            None => self.delegate_list(&owner, &state, reasoning_label.as_deref(), &p, cx),
        };

        let footer = match &picking {
            Some(Picking::Delegate(a)) => {
                let is_default = a.route.is_none();
                let default = default_model(a, &models)
                    .map(|m| m.label.clone())
                    .or_else(|| a.default_model.clone())
                    .unwrap_or_else(|| "Profile default".into());
                let agent = a.agent_id.clone();
                h_flex()
                    .gap_2()
                    .child(
                        kit::flat_btn("delegate-default", !busy, true, &p)
                            .child(kit::icon(IconName::RotateCcw, 14., p.text))
                            .child(format!("Use profile default · {default}"))
                            .when(is_default, |el| {
                                el.child(kit::icon(IconName::Check, 13., p.accent))
                            })
                            .when(!busy && !is_default, |el| {
                                el.on_click(cx.listener(move |this, _, _, cx| {
                                    let change = RouteChange {
                                        route: None,
                                        reasoning: None,
                                    };
                                    this.route_delegate(&agent, change, cx);
                                }))
                            }),
                    )
                    .child(div().flex_1())
                    .child(self.delegate_done(busy, true, &p, cx))
            }
            Some(Picking::Orphan(o)) => {
                let agent = o.agent_id.clone();
                let reasoning = routes.as_ref().is_some_and(|r| r.reasoning_supported);
                h_flex()
                    .gap_2()
                    .child(div().flex_1())
                    .child(
                        kit::danger_btn("delegate-clear", !busy, &p)
                            .when(busy, |el| {
                                el.child(kit::spinner("delegate-clear-spin", 13., p.danger))
                            })
                            .child("Clear saved route")
                            .when(!busy, |el| {
                                el.on_click(cx.listener(move |this, _, window, cx| {
                                    let change = RouteChange {
                                        route: None,
                                        reasoning: reasoning.then_some(None),
                                    };
                                    this.route_delegate(&agent, change, cx);
                                    this.pick_delegate(None, window, cx);
                                }))
                            }),
                    )
                    .child(self.delegate_done(busy, true, &p, cx))
            }
            None => h_flex()
                .justify_end()
                .child(self.delegate_done(busy, false, &p, cx)),
        };

        let card = v_flex()
            .id("delegate-card")
            .w(kit::rpx(if picking.is_some() { 620. } else { 560. }))
            .max_w(relative(0.94))
            .rounded(kit::rpx(16.))
            .bg(p.surface)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                h_flex()
                    .px_4()
                    .pt_4()
                    .pb_3()
                    .gap_3()
                    .items_start()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().font_semibold().child(title))
                            .child(div().text_xs().text_color(p.dim).child(description)),
                    )
                    .child(
                        kit::icon_button(
                            "delegate-close",
                            if picking.is_some() {
                                IconName::ArrowLeft
                            } else {
                                IconName::X
                            },
                            if picking.is_some() {
                                "Back to delegate routing"
                            } else {
                                "Close"
                            },
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                if this.delegates.picking.is_some() {
                                    this.pick_delegate(None, window, cx);
                                } else {
                                    this.delegates.open = false;
                                    this.refocus_delegates(window, cx);
                                    cx.notify();
                                }
                            },
                        )),
                    ),
            )
            .child(div().px_4().child(body))
            .child(div().px_4().py_3().child(footer));
        let scrim = modal_scrim("scrim-delegates", radii, &p);
        Some(self.centered(scrim, div().child(card), cx))
    }

    fn delegate_done(
        &self,
        busy: bool,
        back: bool,
        p: &Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        kit::flat_btn("delegate-done", !busy, true, p)
            .child("Done")
            .when(!busy, |el| {
                el.on_click(cx.listener(move |this, _, window, cx| {
                    if back {
                        this.pick_delegate(None, window, cx);
                    } else {
                        this.delegates.open = false;
                        this.refocus_delegates(window, cx);
                        cx.notify();
                    }
                }))
            })
    }

    /// Notices, the persistence line and one row per delegate.
    fn delegate_list(
        &self,
        owner: &str,
        state: &DelegateState,
        inherited: Option<&str>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let store = self.store.read(cx);
        // Nodes by name, else by short peer id.
        let models: Vec<Model> = store
            .models(owner)
            .iter()
            .map(|m| Model {
                node: store.model_node_name(owner, m),
                ..m.clone()
            })
            .collect();
        let rcx = RouteCtx {
            owner,
            state,
            inherited,
            models: &models,
            busy: state.pending.is_some() || state.loading,
            next: self.page == Page::Start,
        };
        let out = v_flex()
            .gap_3()
            .children(Self::delegate_conflict(state, p, cx))
            .children(Self::delegate_error(state, p, cx));
        let Some(routes) = state.routes.clone() else {
            return out.child(Self::delegate_unavailable(state, p));
        };
        let mut out = out.child(Self::delegate_persistence(&routes, &rcx, p, cx));
        if !routes.editable {
            out = out.child(notice(
                IconName::Waypoints,
                p.muted,
                "This is a delegated session. Configure routing on its parent session.",
                p,
            ));
        }
        if routes.assignments.is_empty() {
            out = out.child(empty_state(
                kit::icon(IconName::Waypoints, 18., p.muted).into_any_element(),
                "No configurable delegates",
                "This profile has no delegate roles for this session.",
                p,
            ));
        } else {
            out = out.child(self.delegate_rows(&rcx, &routes, p, cx));
        }
        if !routes.orphans.is_empty() {
            out = out.child(Self::delegate_orphans(&rcx, &routes, p, cx));
        }
        out
    }

    /// The notice for routes that changed elsewhere, with its dismiss button.
    fn delegate_conflict(
        state: &DelegateState,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !state.conflict {
            return None;
        }
        Some(
            notice(
                IconName::TriangleAlert,
                p.warn,
                "Routes changed elsewhere. The latest setup is shown; review it before choosing again.",
                p,
            )
            .child(
                kit::flat_btn("delegate-conflict-ok", true, true, p)
                    .child("Dismiss")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(skey) = this.delegates_key(cx) {
                            this.store
                                .update(cx, |s, cx| s.dismiss_delegate_conflict(&skey, cx))
                        }
                    })),
            )
        )
    }

    /// The error notice, with its retry button.
    fn delegate_error(state: &DelegateState, p: &Palette, cx: &mut Context<Self>) -> Option<Div> {
        let error = state.error.as_ref()?;
        Some(
            notice(IconName::CircleAlert, p.danger, error, p).child(
                kit::flat_btn("delegate-retry", true, true, p)
                    .child("Retry")
                    .on_click(cx.listener(|this, _, _, cx| this.refresh_delegate_routes(cx))),
            ),
        )
    }

    /// What stands in for the list while there are no routes to show.
    fn delegate_unavailable(state: &DelegateState, p: &Palette) -> Div {
        empty_state(
            if state.loading {
                kit::spinner("delegate-loading", 18., p.muted).into_any_element()
            } else {
                kit::icon(IconName::Waypoints, 18., p.muted).into_any_element()
            },
            if state.loading {
                "Reading delegate routes"
            } else {
                "Delegate routing is unavailable"
            },
            if state.loading {
                "Nothing in the session changes while this loads."
            } else {
                "This agent does not expose delegate routes for this session."
            },
            p,
        )
    }

    /// Saved with the session (and its revision), for this run only, or for
    /// the session started next; and the refresh button.
    fn delegate_persistence(
        routes: &Routes,
        rcx: &RouteCtx<'_>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let (state, busy) = (rcx.state, rcx.busy);
        h_flex()
            .gap_2()
            .child(
                h_flex()
                    .flex_1()
                    .gap_1p5()
                    .text_xs()
                    .text_color(p.muted)
                    .child(kit::icon(
                        if rcx.next {
                            IconName::Waypoints
                        } else if routes.durable {
                            IconName::HardDrive
                        } else {
                            IconName::CloudOff
                        },
                        13.,
                        p.muted,
                    ))
                    .child(if rcx.next {
                        "Only for the session you start now"
                    } else if routes.durable {
                        "Saved with this session"
                    } else {
                        "For this run only"
                    })
                    .children(
                        routes
                            .revision
                            .filter(|_| routes.durable)
                            .map(|r| div().text_color(p.dim).child(format!("revision {r}"))),
                    ),
            )
            .child(
                kit::flat_btn("delegate-refresh", !busy, true, p)
                    .child(if state.loading {
                        kit::spinner("delegate-refresh-spin", 13., p.muted).into_any_element()
                    } else {
                        kit::icon(IconName::RefreshCw, 14., p.text).into_any_element()
                    })
                    .child("Refresh")
                    .when(!busy, |el| {
                        el.on_click(cx.listener(|this, _, _, cx| this.refresh_delegate_routes(cx)))
                    }),
            )
    }

    /// The scrolling card with one row per delegate.
    fn delegate_rows(
        &self,
        rcx: &RouteCtx<'_>,
        routes: &Routes,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let rows: Vec<AnyElement> = routes
            .assignments
            .iter()
            .enumerate()
            .map(|(ix, a)| self.delegate_row(ix, a, rcx, routes, p, cx))
            .collect();
        div()
            .id("delegate-list")
            .max_h(kit::rpx(380.))
            .overflow_y_scroll()
            // The dialog's surface, not the page, is behind the card.
            .child(
                kit::card(p)
                    .children(rows)
                    .child(kit::corner_mask(12., p.surface)),
            )
    }

    /// One delegate: its name, its route and, where supported, its reasoning.
    fn delegate_row(
        &self,
        ix: usize,
        a: &Assignment,
        rcx: &RouteCtx<'_>,
        routes: &Routes,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let store = self.store.read(cx);
        let (owner, state, inherited, models) = (rcx.owner, rcx.state, rcx.inherited, rcx.models);
        let enabled = routes.editable && !rcx.busy;
        let (_, hover) = kit::subtle(p);
        let agent = a.agent_id.clone();
        let pending = state.pending.as_deref() == Some(a.agent_id.as_str());
        let model = a
            .route
            .as_ref()
            .and_then(|r| models.iter().find(|m| m.key() == r.key()));
        let unavailable = a.route.is_some() && model.is_none();
        // The peer's name from the catalog, else the mesh's.
        let peer = model.and_then(|m| m.node.clone()).or_else(|| {
            let node = a.route.as_ref()?.node_id.as_deref()?;
            Some(
                store
                    .runtime(owner)
                    .map_or_else(|| crate::util::short_peer(node), |rt| rt.peer_name(node)),
            )
        });
        kit::card_row(ix == 0, p)
            .id(kit::keyed("delegate-row", a.agent_id.clone()))
            .when(enabled, |el| {
                el.cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.pick_delegate(Some(agent.clone()), window, cx)
                    }))
            })
            .child(kit::identicon(&a.agent_id, 30.))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        h_flex()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .text_sm()
                                    .font_semibold()
                                    .truncate()
                                    .child(a.name.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_family(kit::mono_family(cx))
                                    .text_color(p.dim)
                                    .child(a.agent_id.clone()),
                            ),
                    )
                    .child(div().text_xs().text_color(p.muted).truncate().child(
                        if a.description.is_empty() {
                            "Profile delegate".to_string()
                        } else {
                            a.description.clone()
                        },
                    )),
            )
            .child(
                v_flex()
                    .flex_none()
                    .max_w(kit::rpx(220.))
                    .items_end()
                    .gap_0p5()
                    .text_xs()
                    .child(if pending {
                        h_flex()
                            .gap_1p5()
                            .text_color(p.muted)
                            .child(kit::spinner(
                                kit::keyed("delegate-row-spin", a.agent_id.clone()),
                                12.,
                                p.muted,
                            ))
                            .child("Updating…")
                    } else {
                        h_flex()
                            .gap_1p5()
                            .min_w_0()
                            // A model served by a mesh peer: an icon
                            // before its name, the peer on hover.
                            .children(peer.map(|node| {
                                div()
                                    .id(kit::keyed("delegate-node", a.agent_id.clone()))
                                    .flex_none()
                                    .child(kit::icon(IconName::Network, 12., p.muted))
                                    .tooltip(move |window, cx| {
                                        kit::wrap_tip(format!("Runs on {node}")).build(window, cx)
                                    })
                            }))
                            .child(
                                div()
                                    .text_sm()
                                    .font_medium()
                                    .truncate()
                                    .text_color(if unavailable { p.warn } else { p.text })
                                    .child(route_label(a.route.as_ref(), models)),
                            )
                            .when(a.route.is_some(), |el| el.child(kit::chip("Override", p)))
                    })
                    .when(routes.reasoning_supported && !pending, |el| {
                        el.child(
                            h_flex()
                                .gap_1()
                                .text_color(p.dim)
                                .child(kit::icon(IconName::Brain, 11., p.dim))
                                .child(reasoning_text(a.reasoning.as_deref(), inherited)),
                        )
                    }),
            )
            .into_any_element()
    }

    /// Saved routes for delegates the profile no longer has.
    fn delegate_orphans(
        rcx: &RouteCtx<'_>,
        routes: &Routes,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let (state, inherited, models) = (rcx.state, rcx.inherited, rcx.models);
        let enabled = routes.editable && !rcx.busy;
        v_flex()
                    .gap_1p5()
                    .child(div().text_sm().font_semibold().child("Removed delegates"))
                    .child(div().text_xs().text_color(p.muted).child(
                        "These saved routes no longer match the profile. Clear them when they are no longer needed.",
                    ))
                    .children(routes.orphans.iter().map(|o| {
                        let agent = o.agent_id.clone();
                        let pending = state.pending.as_deref() == Some(o.agent_id.as_str());
                        kit::flat_btn(kit::keyed("delegate-orphan", o.agent_id.clone()), enabled, true, p)
                            .justify_start()
                            .child(kit::icon(IconName::TriangleAlert, 13., p.warn))
                            .child(div().font_family(kit::mono_family(cx)).child(o.agent_id.clone()))
                            .child(div().flex_1().min_w_0().truncate().text_color(p.muted).child(
                                route_summary(
                                    o.route.as_ref(),
                                    o.reasoning.as_deref(),
                                    routes.reasoning_supported,
                                    inherited,
                                    models,
                                ),
                            ))
                            .child(if pending {
                                kit::spinner(kit::keyed("orphan-spin", o.agent_id.clone()), 13., p.muted)
                                    .into_any_element()
                            } else {
                                kit::icon(IconName::RotateCcw, 13., p.muted).into_any_element()
                            })
                            .when(enabled, |el| {
                                el.on_click(cx.listener(move |this, _, window, cx| {
                                    this.pick_delegate(Some(agent.clone()), window, cx)
                                }))
                            })
                    }))
    }

    /// One delegate: unavailable-route notice, the model rows and reasoning.
    fn delegate_picker(
        &self,
        owner: &str,
        a: &Assignment,
        state: &DelegateState,
        inherited: Option<&str>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let store = self.store.read(cx);
        let routes = state.routes.clone().unwrap_or_default();
        let unavailable = a
            .route
            .as_ref()
            .filter(|r| !store.models(owner).iter().any(|m| m.key() == r.key()))
            .cloned();
        // " on <peer>" of the unavailable route.
        let unavailable_on = unavailable
            .as_ref()
            .and_then(|r| r.node_id.as_deref())
            .map(|node| {
                let name = store
                    .runtime(owner)
                    .map_or_else(|| crate::util::short_peer(node), |rt| rt.peer_name(node));
                format!(" on {name}")
            })
            .unwrap_or_default();
        let busy = state.pending.is_some() || !routes.editable;
        let rows = self.model_picker.update(cx, |picker, cx| picker.rows(cx));
        let search = self
            .model_picker
            .update(cx, |picker, cx| picker.search(owner, p, cx));
        let models = self.store.read(cx).models(owner);
        let runs = match &a.route {
            Some(route) => find_model(models, &route.key()),
            None => default_model(a, models),
        }
        .cloned();
        let unused = super::model_picker::effort_unused(&self.store, owner, runs.as_ref(), cx);
        let reasoning = routes.reasoning_supported.then(|| {
            let current = a.reasoning.clone();
            let inherit_label = match inherited {
                Some(l) => format!("Inherit · {l}"),
                None => "Inherit".into(),
            };
            let choices = std::iter::once((None, inherit_label)).chain(
                REASONING
                    .iter()
                    .map(|(v, l)| (Some(v.to_string()), l.to_string())),
            );
            v_flex()
                .gap_1p5()
                .pt_2()
                .child(
                    h_flex()
                        .gap_1p5()
                        .text_xs()
                        .font_semibold()
                        .text_color(p.dim)
                        .child(kit::icon(IconName::Brain, 12., p.dim))
                        .child("Reasoning effort"),
                )
                .child(
                    kit::segment_bar(p)
                        .when(unused.is_some(), |el| el.opacity(0.4))
                        .children(choices.enumerate().map(|(ix, (value, label))| {
                            let agent = a.agent_id.clone();
                            let selected = value == current;
                            kit::segment(("delegate-reasoning", ix), selected, p)
                                .flex_1()
                                .label(label)
                                .inactive(busy || unused.is_some())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if selected {
                                        return;
                                    }
                                    let Some(skey) = this.delegates_key(cx) else {
                                        return;
                                    };
                                    let route = this
                                        .store
                                        .read(cx)
                                        .delegate_state(&skey)
                                        .and_then(|s| s.routes.as_ref())
                                        .and_then(|r| {
                                            r.assignments.iter().find(|x| x.agent_id == agent)
                                        })
                                        .and_then(|x| x.route.clone());
                                    let change = RouteChange {
                                        route,
                                        reasoning: Some(value.clone()),
                                    };
                                    this.route_delegate(&agent, change, cx);
                                }))
                        })),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(p.muted)
                        .child(unused.unwrap_or_else(|| {
                            "Inherit the parent session, or set this delegate's own effort.".into()
                        })),
                )
        });
        v_flex()
            .gap_2()
            .children(unavailable.map(|r| {
                notice(
                    IconName::CloudOff,
                    p.warn,
                    &format!(
                        "The current route {}{} is unavailable. It is kept until you replace or reset it.",
                        r.model_id, unavailable_on
                    ),
                    p,
                )
            }))
            .child(search)
            .child({
                let list = v_flex()
                    .id("delegate-model-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.model_picker.read(cx).scroll_handle())
                    .when(busy, |el| el.opacity(0.6))
                    .children(rows)
                    .map(|el| self.smooth_scroll.region("delegate-model-list", el));
                let surface = p.surface;
                v_flex().h(kit::rpx(LIST_H)).child(self.model_picker.update(cx, |picker, cx| {
                    picker.pinned_list(list, surface, px(0.), cx)
                }))
            })
            .children(reasoning)
    }
}

enum Picking {
    Delegate(Assignment),
    Orphan(Orphan),
}

/// What the delegate regions of the dialog read, besides the routes themselves.
struct RouteCtx<'a> {
    owner: &'a str,
    state: &'a DelegateState,
    inherited: Option<&'a str>,
    models: &'a [Model],
    /// A change or a read is in flight, so rows are not clickable.
    busy: bool,
    /// The routes are for the session started next.
    next: bool,
}

/// The effort the next session starts with, which its delegates inherit.
pub(super) fn launch_effort(store: &crate::store::AgentsStore) -> String {
    let now = store.prefs().reasoning();
    let levels = &crate::store::prefs::LAUNCH_REASONING;
    let label = levels.iter().find(|(v, ..)| *v == now);
    label.map_or(now, |(_, label, _)| label).to_string()
}

/// The model the delegate runs with when it has no route: its profile's default, which is one
/// of the owner's own node.
pub(super) fn default_model<'a>(a: &Assignment, models: &'a [Model]) -> Option<&'a Model> {
    let id = a.default_model.as_deref()?;
    models.iter().find(|m| m.id == id && m.node_id.is_none())
}

fn route_label(route: Option<&Route>, models: &[crate::store::Model]) -> String {
    match route {
        None => "Profile default".into(),
        Some(r) => models
            .iter()
            .find(|m| m.key() == r.key())
            .map_or_else(|| r.model_id.clone(), |m| m.label.clone()),
    }
}

fn reasoning_text(reasoning: Option<&str>, inherited: Option<&str>) -> String {
    match reasoning {
        None => inherited.map_or_else(|| "Inherit".into(), |l| format!("Inherit · {l}")),
        Some(r) => REASONING
            .iter()
            .find(|(v, _)| *v == r)
            .map_or_else(|| r.to_string(), |(_, l)| l.to_string()),
    }
}

fn route_summary(
    route: Option<&Route>,
    reasoning: Option<&str>,
    reasoning_supported: bool,
    inherited: Option<&str>,
    models: &[crate::store::Model],
) -> String {
    let label = route_label(route, models);
    if reasoning_supported {
        format!("{label} · {}", reasoning_text(reasoning, inherited))
    } else {
        label
    }
}

fn notice(icon: IconName, tone: Hsla, text: &str, p: &Palette) -> Div {
    h_flex()
        .gap_2()
        .px_3()
        .py_2()
        .rounded(kit::rpx(10.))
        .bg(tone.opacity(0.1))
        .text_sm()
        .child(kit::icon(icon, 15., tone))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_color(p.text)
                .child(SharedString::from(text.to_owned())),
        )
}

fn empty_state(icon: AnyElement, title: &'static str, body: &'static str, p: &Palette) -> Div {
    v_flex()
        .items_center()
        .gap_1p5()
        .py_8()
        .child(icon)
        .child(div().text_sm().font_semibold().child(title))
        .child(div().text_xs().text_color(p.muted).child(body))
}

#[cfg(test)]
mod tests {
    use super::super::{Page, QmtApp};

    #[gpui_kit::test]
    fn dialog_lists_delegates_and_opens_one(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        use gpui_kit::test::TestWindowExt as _;

        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let store = cx.update(|cx| {
            cx.new(|cx| {
                let mut store = crate::store::automations::schedule_ui_fixture();
                store.install_main_for_test(crate::session::SessionView::new(
                    "test-agent",
                    "s",
                    "/w",
                    "Session",
                ), cx);
                store.set_delegate_routes_for_test(
                    &crate::session::open::SessionKey::new("test-agent", "s"),
                    &serde_json::from_str(
                        r#"{"session_id":"s","profile_id":"dev","revision":2,"durable":true,
                            "editable":true,"reasoning_effort_supported":true,
                            "assignments":[{"agent_id":"coder","name":"Coder","description":"",
                              "model":{"model_id":"gone/m"},"configured_default_model_id":null,
                              "reasoning_effort":"high"}],
                            "orphaned_overrides":[{"agent_id":"old","model":null,"reasoning_effort":null}]}"#,
                    )
                    .unwrap(),
                );
                store
            })
        });
        let (handle, app) = crate::ui::test_window::open(cx, None, |window, cx| {
            cx.new(|cx| QmtApp::new(store, window, cx))
        });
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.go(Page::Session, cx);
                app.delegates.open = true;
            });
            window.render_frame(cx);
            app.update(cx, |app, cx| {
                app.pick_delegate(Some("coder".into()), window, cx)
            });
            window.render_frame(cx);
            app.update(cx, |app, cx| {
                // The open delegate's route is the picker's selection.
                assert_eq!(
                    app.delegate_selected_key(cx),
                    Some(Some("gone/m".to_string()))
                );
                // Escape goes back to the list, then closes.
                assert!(app.close_delegate_dialog(window, cx));
                assert!(app.delegates.open && app.delegates.picking.is_none());
                app.pick_delegate(Some("old".into()), window, cx);
            });
            window.render_frame(cx);
            app.update(cx, |app, cx| {
                assert!(
                    app.close_delegate_dialog(window, cx) && app.close_delegate_dialog(window, cx)
                );
                assert!(!app.delegates.open);
            });
        })
        .unwrap();
    }

    /// A delegate runs where its owning session runs, so only a local owner
    /// pays for remote models; the start page's placement plays no part.
    #[gpui_kit::test]
    fn delegate_route_payer_follows_the_owning_session(cx: &mut gpui_kit::TestAppContext) {
        use super::super::model_picker::Target;
        use gpui_kit::AppContext as _;

        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let store = cx.update(|cx| {
            cx.new(|cx| {
                let mut store = crate::store::automations::schedule_ui_fixture();
                store.install_main_for_test(
                    crate::session::SessionView::new("test-agent", "s", "/w", "Session"),
                    cx,
                );
                store
            })
        });
        let (handle, app) = crate::ui::test_window::open(cx, None, |window, cx| {
            cx.new(|cx| QmtApp::new(store, window, cx))
        });
        let local_target = |remote: Option<crate::store::RemoteOwner>,
                            cx: &mut gpui_kit::TestAppContext| {
            cx.update_window(handle, |_, _, cx| {
                app.update(cx, |app, cx| {
                    app.store.update(cx, |s, _| {
                        s.runtime_mut_for_test("test-agent").catalog.sessions =
                            vec![crate::store::SessionSummary {
                                agent_id: "test-agent".into(),
                                id: "s".into(),
                                remote,
                                ..Default::default()
                            }];
                    });
                    app.go(Page::Session, cx);
                    app.delegates.picking = Some("coder".into());
                    match app.picker_target(cx) {
                        Some(Target::Launch { agent, local, .. }) => {
                            assert_eq!(agent, "test-agent");
                            local
                        }
                        _ => panic!("a delegate route is chosen like a launch"),
                    }
                })
            })
            .unwrap()
        };
        assert!(local_target(None, cx));
        let owner = crate::store::RemoteOwner {
            node_id: "peer-a-id".into(),
            label: Some("peer-a".into()),
            connected: true,
        };
        assert!(!local_target(Some(owner), cx));
    }

    #[gpui_kit::test]
    fn enter_in_delegate_dialog_routes_the_delegate(cx: &mut gpui_kit::TestAppContext) {
        enter_in_the_dialog(cx);
    }

    /// The modes' picks and the agent-wide recent list.
    type ModelPrefs = (
        std::collections::HashMap<String, std::collections::HashMap<String, String>>,
        std::collections::HashMap<String, Vec<String>>,
    );

    /// model-picker / Delegate pick is not a mode's model.
    #[gpui_kit::test]
    fn delegate_pick_is_not_a_modes_model(cx: &mut gpui_kit::TestAppContext) {
        let (before, after) = enter_in_the_dialog(cx);
        assert_eq!(
            before, after,
            "the modes' picks and the recent list are unchanged"
        );
    }

    /// Highlight the delegate's route, step down and press Enter; returns the
    /// model preferences before and after.
    fn enter_in_the_dialog(cx: &mut gpui_kit::TestAppContext) -> (ModelPrefs, ModelPrefs) {
        use gpui_kit::AppContext as _;
        use gpui_kit::test::TestWindowExt as _;

        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut store = crate::store::launch::models_fixture(0);
        let (_rpc, requests) = store.rpc_for_test("test-agent");
        store.set_delegate_routes_for_test(
            &crate::session::open::SessionKey::new("test-agent", "s"),
            &serde_json::from_str(
                r#"{"session_id":"s","profile_id":"dev","revision":2,"durable":true,
                    "editable":true,"reasoning_effort_supported":true,
                    "assignments":[{"agent_id":"coder","name":"Coder","description":"",
                      "model":{"model_id":"openai/o3"},"configured_default_model_id":null,
                      "reasoning_effort":null}],
                    "orphaned_overrides":[]}"#,
            )
            .unwrap(),
        );
        let store = cx.update(|cx| {
            cx.new(|cx| {
                let mut store = store;
                store.install_main_for_test(
                    crate::session::SessionView::new("test-agent", "s", "/w", "Session"),
                    cx,
                );
                store
            })
        });
        let (handle, app) = crate::ui::test_window::open(cx, None, |window, cx| {
            cx.new(|cx| QmtApp::new(store, window, cx))
        });
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.go(Page::Session, cx);
                app.delegates.open = true;
            });
            window.render_frame(cx);
            app.update(cx, |app, cx| {
                app.pick_delegate(Some("coder".into()), window, cx)
            });
            window.render_frame(cx);
        })
        .unwrap();
        // The highlight starts on the delegate's current route (`o3`), the
        // first row of the recent group; one step down is the first model of
        // the first provider group, `o3` being listed once.
        let snapshot = |cx: &mut gpui_kit::TestAppContext| {
            app.read_with(cx, |app, cx| {
                let prefs = &app.store.read(cx).prefs();
                (prefs.mode_picks.clone(), prefs.recent_models.clone())
            })
        };
        let before = snapshot(cx);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        vcx.simulate_keystrokes("down enter");
        let request: serde_json::Value =
            serde_json::from_str(&requests.try_recv().unwrap()).unwrap();
        assert_eq!(request["method"], "_querymt/session/setDelegateModel");
        assert_eq!(
            request["params"]["agentId"]
                .as_str()
                .or(request["params"]["agent_id"].as_str()),
            Some("coder")
        );
        assert!(request.to_string().contains("anthropic/claude-sonnet-4-5"));
        // The session's own model request was not sent.
        assert!(requests.try_recv().is_err());
        (before, snapshot(cx))
    }
}
