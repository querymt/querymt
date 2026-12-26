use super::*;

impl QmtApp {
    pub(super) fn save_quota(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = self.mesh.sharing.edit.as_ref() else {
            return;
        };
        let Some(agent) = self.store.read(cx).primary_agent() else {
            return;
        };
        let (peer, scope) = (edit.peer.clone(), edit.scope.clone());
        let key = (peer.clone(), Op::Quota(scope.clone()));
        let tokens =
            match access::parse_amount(&self.mesh.sharing.amount.read(cx).value(), edit.unit) {
                Ok(tokens) => tokens,
                Err(err) => {
                    self.mesh.sharing.errors.insert(key, err);
                    cx.notify();
                    return;
                }
            };
        // Changed elsewhere since the owner looked: show what it is now and
        // let them decide again, rather than changing (or restarting) a
        // limit they have not seen.
        let saved = self
            .store
            .read(cx)
            .peer_sharing(&agent, &peer)
            .and_then(|s| s.access.as_ref())
            .and_then(|a| a.outgoing.quota(&scope))
            .map(|q| q.limit.clone())
            .filter(|l| *l != QuotaLimit::Unlimited);
        let seen = edit
            .existing
            .clone()
            .filter(|l| *l != QuotaLimit::Unlimited);
        if saved != seen {
            let now = saved
                .as_ref()
                .map_or_else(|| "no limit".to_string(), QuotaLimit::label);
            self.mesh.sharing.errors.insert(
                key,
                format!(
                    "Not saved: this limit changed elsewhere and is now {now}. \
                     Check it and save again."
                ),
            );
            if let Some(edit) = self.mesh.sharing.edit.as_mut() {
                edit.existing = saved;
            }
            cx.notify();
            return;
        }
        let limit = QuotaLimit::Finite {
            limit_tokens: tokens,
            window: edit.window,
        };
        let operation = access::quota_operation(edit.existing.as_ref(), &limit);
        self.sharing_write(
            &agent,
            &peer,
            Op::Quota(scope.clone()),
            &Write::Quota {
                scope,
                operation,
                limit,
            },
            cx,
        );
    }

    pub(super) fn open_quota_editor(
        &mut self,
        peer: &str,
        scope: QuotaScope,
        existing: Option<QuotaLimit>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (text, win, unit) = match &existing {
            Some(QuotaLimit::Finite {
                limit_tokens,
                window,
            }) => {
                let unit = TokenUnit::for_tokens(*limit_tokens);
                (access::amount_text(*limit_tokens, unit), *window, unit)
            }
            _ => (String::new(), QuotaWindow::Daily, TokenUnit::M),
        };
        self.mesh
            .sharing
            .errors
            .remove(&(peer.to_string(), Op::Quota(scope.clone())));
        self.mesh.sharing.edit = Some(QuotaEdit {
            peer: peer.to_string(),
            scope,
            window: win,
            unit,
            existing,
        });
        self.mesh.sharing.amount.update(cx, |s, cx| {
            s.set_value(SharedString::from(text), window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    /// One limit: its amount, usage and actions, or its editor.
    #[expect(
        clippy::too_many_arguments,
        reason = "debt: group the parameters into a view struct (ARGUMENT_DEBT in source_budget_tests.rs)"
    )]
    pub(super) fn quota_line(
        &mut self,
        agent: &str,
        peer: &PeerView,
        outgoing: &Outgoing,
        scope: &QuotaScope,
        finite_supported: bool,
        label: impl IntoElement,
        p: &Palette,
        window: &mut Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let quota = outgoing.quota(scope);
        let set_key = (peer.id.to_owned(), Op::Quota(scope.clone()));
        let reset_key = (peer.id.to_owned(), Op::Reset(scope.clone()));
        let busy = self.mesh.sharing.busy.contains(&set_key)
            || self.mesh.sharing.busy.contains(&reset_key);
        let error = self
            .mesh
            .sharing
            .errors
            .get(&set_key)
            .or_else(|| self.mesh.sharing.errors.get(&reset_key))
            .cloned();
        let editing = self
            .mesh
            .sharing
            .edit
            .as_ref()
            .is_some_and(|e| e.peer == peer.id && e.scope == *scope);
        let finite = quota.is_some_and(|q| matches!(q.limit, QuotaLimit::Finite { .. }));
        // Busy is not a failure: a calm note, not red.
        let waiting = self.mesh.sharing.busy_refusals.contains_key(&set_key)
            || self.mesh.sharing.busy_refusals.contains_key(&reset_key);
        let tone = if waiting { p.warn } else { p.danger };
        let error_el = error.map(|e| {
            h_flex()
                .gap_1p5()
                .items_start()
                .text_xs()
                .text_color(tone)
                .child(kit::icon(
                    if waiting {
                        IconName::Hourglass
                    } else {
                        IconName::CircleAlert
                    },
                    12.,
                    tone,
                ))
                .child(div().flex_1().min_w_0().whitespace_normal().child(e))
        });
        if editing {
            // Keep the scope label so the editor stays in the value column.
            return h_flex()
                .items_start()
                .gap_2()
                .child(label)
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(self.quota_editor(agent, peer, scope, busy, p, window, cx))
                        .children(error_el),
                )
                .into_any_element();
        }
        // One id stem for the line's elements (cheap to clone).
        let key = SharedString::from(format!("{}-{}", peer.id, scope.key()));
        let line = h_flex()
            .gap_2()
            .min_h(kit::rpx(28.))
            .child(label)
            .child(match quota {
                Some(q) if finite => {
                    let fraction = access::usage_fraction(q).unwrap_or(0.);
                    let bar_color = if q.exhausted() { p.warn } else { p.accent };
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_semibold()
                                        .child(q.limit.label())
                                        .id(kit::keyed("limit-exact", key.clone()))
                                        .tooltip({
                                            let exact = match q.limit {
                                                QuotaLimit::Finite { limit_tokens, .. } => {
                                                    access::exact_tokens(limit_tokens)
                                                }
                                                QuotaLimit::Unlimited => String::new(),
                                            };
                                            move |window, cx| {
                                                kit::wrap_tip(exact.clone()).build(window, cx)
                                            }
                                        }),
                                )
                                .when(q.exhausted(), |el| {
                                    el.child(kit::tone_chip("used up", p.warn))
                                })
                                .when(!q.active, |el| el.child(kit::chip("not applied", p))),
                        )
                        .child(
                            div()
                                .h(kit::rpx(4.))
                                .w_full()
                                .rounded_full()
                                .bg(p.chip)
                                .child(div().h_full().rounded_full().bg(bar_color).w(relative(
                                    fraction.max(if fraction > 0. { 0.02 } else { 0. }),
                                ))),
                        )
                        .child(usage_text(&key, q, p))
                }
                Some(q) => h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .text_xs()
                    .text_color(p.muted)
                    .child(div().flex_none().child("No limit"))
                    .when(q.usage.used() > 0, |el| {
                        el.child("·").child(usage_text(&key, q, p))
                    }),
                None => h_flex()
                    .flex_1()
                    .text_xs()
                    .text_color(p.muted)
                    .child("No limit"),
            })
            .when(busy, |el| {
                el.child(kit::spinner(
                    kit::keyed("quota-spin", key.clone()),
                    13.,
                    p.muted,
                ))
            })
            .when(!busy && finite_supported, |el| {
                let (peer_id, s, existing) = (
                    peer.id.to_owned(),
                    scope.clone(),
                    quota.map(|q| q.limit.clone()),
                );
                el.child(
                    kit::flat_btn(kit::keyed("quota-edit", key.clone()), true, true, p)
                        .child(if finite { "Change" } else { "Set limit" })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_quota_editor(
                                &peer_id,
                                s.clone(),
                                existing.clone(),
                                window,
                                cx,
                            )
                        })),
                )
            })
            // Less frequent actions of a limit in one menu; both apply now.
            .when(!busy && finite, |el| {
                use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
                let app = cx.entity().downgrade();
                let (a, peer_id, s) = (agent.to_string(), peer.id.to_owned(), scope.clone());
                el.child(
                    kit::row_icon_button(
                        kit::keyed("quota-menu", key.clone()),
                        IconName::Ellipsis,
                        "Limit actions",
                        p,
                        cx,
                    )
                    .dropdown_menu_with_anchor(
                        Anchor::TopRight,
                        move |menu, _, _| {
                            let (app1, a1, p1, s1) =
                                (app.clone(), a.clone(), peer_id.clone(), s.clone());
                            let (app2, a2, p2, s2) =
                                (app.clone(), a.clone(), peer_id.clone(), s.clone());
                            menu.item(
                                PopupMenuItem::new("Reset usage now")
                                    .icon(Icon::new(IconName::RotateCcw))
                                    .on_click(move |_, _, cx| {
                                        let _ = app1.update(cx, |this, cx| {
                                            this.sharing_write(
                                                &a1,
                                                &p1,
                                                Op::Reset(s1.clone()),
                                                &Write::Reset(s1.clone()),
                                                cx,
                                            )
                                        });
                                    }),
                            )
                            .separator()
                            .item(
                                PopupMenuItem::new("Remove limit")
                                    .icon(Icon::new(IconName::X))
                                    .on_click(move |_, _, cx| {
                                        let _ = app2.update(cx, |this, cx| {
                                            this.sharing_write(
                                                &a2,
                                                &p2,
                                                Op::Quota(s2.clone()),
                                                &Write::Quota {
                                                    scope: s2.clone(),
                                                    operation: access::QuotaOperation::Reconfigure,
                                                    limit: QuotaLimit::Unlimited,
                                                },
                                                cx,
                                            )
                                        });
                                    }),
                            )
                        },
                    ),
                )
            });
        v_flex()
            .gap_1()
            .child(line)
            .children(error_el)
            .into_any_element()
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "debt: group the parameters into a view struct (ARGUMENT_DEBT in source_budget_tests.rs)"
    )]
    pub(super) fn quota_editor(
        &self,
        _agent: &str,
        peer: &PeerView,
        scope: &QuotaScope,
        busy: bool,
        p: &Palette,
        window: &mut Window,
        cx: &Context<Self>,
    ) -> Div {
        let Some(edit) = self.mesh.sharing.edit.as_ref() else {
            return div();
        };
        self.mesh.sharing.edit_drawn.set(true);
        let key = format!("{}-{}", peer.id, scope.key());
        let text = self.mesh.sharing.amount.read(cx).value().to_string();
        let parsed = access::parse_amount(&text, edit.unit);
        let new_limit = parsed.as_ref().ok().map(|&tokens| QuotaLimit::Finite {
            limit_tokens: tokens,
            window: edit.window,
        });
        let restarts = match (&edit.existing, &new_limit) {
            (Some(QuotaLimit::Finite { .. }), Some(limit)) => {
                access::quota_operation(edit.existing.as_ref(), limit)
                    == access::QuotaOperation::Reconfigure
            }
            _ => false,
        };
        let focused = self
            .mesh
            .sharing
            .amount
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let windows = kit::segment_bar(p).children(QuotaWindow::ALL.into_iter().map(|w| {
            kit::segment(
                kit::keyed("quota-window", format!("{key}-{}", w.label())),
                edit.window == w,
                p,
            )
            .label(w.label())
            .inactive(busy)
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(e) = this.mesh.sharing.edit.as_mut() {
                    e.window = w;
                }
                cx.notify();
            }))
        }));
        let hint = match &parsed {
            Ok(tokens) => format!(
                "{} · {}",
                access::exact_tokens(*tokens),
                edit.window.describe()
            ),
            Err(_) if text.trim().is_empty() => edit.window.describe().to_string(),
            Err(err) => err.clone(),
        };
        let units = kit::segment_bar(p).children(TokenUnit::ALL.into_iter().map(|u| {
            kit::segment(
                kit::keyed("quota-unit", format!("{key}-{}", u.label())),
                edit.unit == u,
                p,
            )
            .label(u.label())
            .inactive(busy)
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(e) = this.mesh.sharing.edit.as_mut() {
                    e.unit = u;
                }
                cx.notify();
            }))
        }));
        v_flex()
            .gap_2()
            .px_3()
            .py_2p5()
            .rounded(kit::rpx(8.))
            .bg(p.chip)
            .child(
                div()
                    .text_xs()
                    .font_semibold()
                    .child(format!("Limit for {}", scope.label())),
            )
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        kit::field_shell(focused, p).w(kit::rpx(120.)).h(kit::rpx(32.)).child(
                            kit::input(&self.mesh.sharing.amount)
                                .appearance(false)
                                .aria_label("Limit amount")
                                .disabled(busy)
                                .flex_1(),
                        ),
                    )
                    .child(units)
                    .child(windows)
                    .child(div().flex_1())
                    .child(
                        kit::flat_btn(kit::keyed("quota-cancel", key.clone()), !busy, true, p)
                            .child("Cancel")
                            .when(!busy, |el| {
                                el.on_click(cx.listener(|this, _, _, cx| {
                                    this.mesh.sharing.edit = None;
                                    cx.notify();
                                }))
                            }),
                    )
                    .child(
                        kit::soft_accent_btn(kit::keyed("quota-save", key), !busy && parsed.is_ok(), p)
                            .child(if busy { "Saving…" } else { "Save limit" })
                            .when(!busy && parsed.is_ok(), |el| {
                                el.on_click(cx.listener(|this, _, _, cx| this.save_quota(cx)))
                            }),
                    ),
            )
            .child(
                subtle_text(p)
                    .text_color(if parsed.is_err() && !text.trim().is_empty() {
                        p.warn
                    } else {
                        p.muted
                    })
                    .child(hint),
            )
            .when(restarts, |el| {
                el.child(subtle_text(p).child(
                    "Changing how it resets starts a new period now; usage so far stays in the old one.",
                ))
            })
    }

    /// Saved limits a Custom grant does not apply (the provider or model is
    /// not shared). Hidden under No access and Full access, where limits do
    /// not apply at all and the list would only be noise; they come back
    /// with Custom.
    #[expect(
        clippy::too_many_arguments,
        reason = "debt: group the parameters into a view struct (ARGUMENT_DEBT in source_budget_tests.rs)"
    )]
    pub(super) fn idle_limits(
        &mut self,
        agent: &str,
        peer: &PeerView,
        access: &PeerAccess,
        grant: &PeerGrant,
        p: &Palette,
        window: &mut Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        if !matches!(grant, PeerGrant::Custom { .. }) {
            return None;
        }
        let catalog = access.shareable_catalog.as_deref().unwrap_or_default();
        let idle: Vec<PeerQuota> = access
            .outgoing
            .quotas
            .iter()
            .filter(|q| {
                q.limit != QuotaLimit::Unlimited && !in_provider_row(catalog, grant, &q.scope)
            })
            .cloned()
            .collect();
        if idle.is_empty() {
            return None;
        }
        let why = "Limits of providers or models that are not shared, or not available here now.";
        let mut rows = Vec::new();
        for q in idle {
            let label = div()
                .w(kit::rpx(SCOPE_W))
                .flex_none()
                .truncate()
                .text_xs()
                .text_color(p.muted)
                .child(q.scope.label());
            rows.push(self.quota_line(
                agent,
                peer,
                &access.outgoing,
                &q.scope,
                true,
                label,
                p,
                window,
                cx,
            ));
        }
        Some(
            v_flex()
                .gap_2()
                .child(
                    v_flex()
                        .child(div().text_sm().font_medium().child("Saved limits"))
                        .child(subtle_text(p).child(why)),
                )
                .children(rows)
                .into_any_element(),
        )
    }
}
