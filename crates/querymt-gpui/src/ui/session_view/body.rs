use super::*;
use crate::store::btw::Terminal;

fn btw_row(
    key: &SessionKey,
    id: &str,
    question: &str,
    text: &str,
    terminal: Option<&Terminal>,
    rc: &RenderCtx,
) -> AnyElement {
    let p = &rc.p;
    let copy_key = format!("btw:{id}");
    let answer_id = format!("btw-markdown:{id}");
    let copied = rc.copied.as_deref() == Some(copy_key.as_str());
    let weak = rc.weak.clone();
    let dismiss = rc.weak.clone();
    let key = key.clone();
    let dismiss_key = key.clone();
    let copy_text = text.to_owned();
    let status = match terminal {
        Some(Terminal::Failed(reason)) => Some(reason.as_str()),
        Some(Terminal::Cancelled) => Some("Question cancelled"),
        Some(Terminal::Interrupted) => Some("Answer interrupted"),
        Some(Terminal::Done) => None,
        None if text.trim().is_empty() => Some("Waiting for answer"),
        None => None,
    };
    v_flex()
        .id("btw-answer")
        .debug_selector(|| "btw-answer".into())
        .test_support()
        .mx_4()
        .my_2()
        .px_3()
        .py_2()
        .gap_1p5()
        .rounded_md()
        .bg(p.surface)
        .child(
            h_flex()
                .gap_1()
                .items_center()
                .child(div().flex_1().text_xs().text_color(p.muted).child("/btw"))
                .when(!text.trim().is_empty(), |row| {
                    row.child(
                        kit::icon_button(
                            "copy-btw-answer",
                            if copied {
                                IconName::Check
                            } else {
                                IconName::Copy
                            },
                            if copied { "Copied" } else { "Copy response" },
                        )
                        .xsmall()
                        .on_click(move |_, _, cx| {
                            let _ = weak.update(cx, |pane, cx| {
                                if pane.key(cx).as_ref() == Some(&key) {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        copy_text.clone(),
                                    ));
                                    pane.flash_copied(copy_key.clone(), cx);
                                }
                            });
                        }),
                    )
                })
                .child(
                    kit::icon_button("dismiss-btw-answer", IconName::X, "Dismiss")
                        .xsmall()
                        .on_click(move |_, _, cx| {
                            let _ = dismiss.update(cx, |pane, cx| {
                                pane.store
                                    .update(cx, |store, cx| store.dismiss_btw(&dismiss_key, cx));
                            });
                        }),
                ),
        )
        .child(
            div()
                .text_sm()
                .text_color(p.muted)
                .child(question.to_owned()),
        )
        .when(!text.is_empty(), |el| {
            el.child(
                items::prose(div(), rc.density)
                    .child(rc.md.markdown(answer_id, text.to_owned(), p).unsearched()),
            )
        })
        .when_some(status, |el, reason| {
            el.child(div().text_xs().text_color(p.muted).child(reason.to_owned()))
        })
        .into_any_element()
}

impl SessionPane {
    /// The per-frame render context the transcript rows are built from.
    fn render_ctx(
        &self,
        open: &crate::session::open::OpenSession,
        p: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Rc<RenderCtx> {
        let store = self.store.read(cx);
        let view = &open.view;
        let (running, loading) = (view.running(), view.loading);
        let skey = SessionKey::new(&view.agent_id, &view.session_id);
        let turn_end = view.turn_ends();
        let (turn_user, undoable, reverted_from) = view.undo_rows();
        // Desktop: forks only from settled, live turns while nothing else runs.
        let fork_ready = store.session_supports_fork(&skey, cx)
            && !store.fork_pending(&skey)
            && !running
            && !loading
            && !view.undo_pending;
        let fork_points: HashSet<usize> = if fork_ready {
            turn_end
                .keys()
                .copied()
                .filter(|ix| reverted_from.is_none_or(|r| *ix < r))
                .filter(|ix| view.fork_point(*ix).is_some())
                .collect()
        } else {
            HashSet::new()
        };
        let diff_open = self
            .turn_diff_range(cx)
            .and_then(|r| turn_end.keys().copied().filter(|ix| r.contains(ix)).max());
        let diff_card_h = diff_card_heights(
            &self.items.diff_cards,
            &self.items.expanded,
            self.density,
            window,
            cx,
        );
        Rc::new(RenderCtx {
            p,
            syntax: crate::theme::syntax(&p),
            weak: cx.entity().downgrade(),
            density: self.density,
            smooth_scroll: self.smooth_scroll.clone(),
            expanded: self.items.expanded.clone(),
            running,
            last_turn_start: view.last_turn_start(),
            last_ix: view.items.len().saturating_sub(1),
            turn_end,
            copied: self.items.copied.clone(),
            block_scrolls: self.transcript.block_scrolls.clone(),
            diff_cards: super::render_ctx::DiffCards {
                views: self.items.diff_cards.clone(),
                heights: diff_card_h,
            },
            cwd: view.cwd.clone(),
            turn_user,
            undo_ready: open.supports_undo() && !running && !loading && !view.undo_pending,
            undoable,
            redo_target: view.redo_target().map(str::to_owned),
            fork_points,
            diff_open,
            reverted_from,
            agent_id: view.agent_id.clone(),
            delegations: view.delegations.clone(),
            stream_fade: store.prefs().stream_fade.unwrap_or(true),
            md: self.transcript.md.clone(),
            tool_inventory: store.tools(&skey).inventory().cloned(),
            references: Some(md::ReferenceLinks {
                store: self.store.downgrade(),
                pane: cx.entity().downgrade(),
                session: skey,
            }),
            quotable: view.access.is_none(),
            tool_fetch: ToolFetch {
                content: open.supports_tool_content(),
                image: open.supports_tool_image(),
            },
            developer: store.prefs().developer_mode,
            rem: window.rem_size(),
            sans: kit::sans_family(cx),
            mono: kit::mono_family(cx),
            mono_scale: kit::mono_scale(cx),
            radius: kit::radius(cx),
        })
    }

    /// The page of a session that failed to load before showing anything: the
    /// message, Retry, and the details to show or copy.
    fn load_error_view(
        &self,
        err: String,
        error_details: Option<String>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let details_open = self.items.expanded.contains(ERROR_DETAILS_KEY);
        let copied = self.items.copied.as_deref() == Some(COPIED_ERROR_DETAILS);
        let details_panel = error_details.clone().filter(|_| details_open).map(|text| {
            div()
                .id("load-error-details")
                .w_full()
                .max_w(kit::rpx(self.density.column_max()))
                .max_h(kit::rpx(320.))
                .overflow_y_scroll()
                .px_4()
                .py_3()
                .rounded(kit::rpx(10.))
                .bg(p.card)
                .border_1()
                .border_color(p.border)
                .font_family(kit::mono_family(cx))
                .text_size(kit::mono_px(cx, 12.))
                .text_color(p.muted)
                .whitespace_normal()
                .children(
                    text.lines()
                        .map(|l| div().min_h(kit::rpx(14.)).child(l.to_string()))
                        .collect::<Vec<_>>(),
                )
                .map(|el| self.smooth_scroll.region("load-error-details", el))
        });
        let actions = h_flex()
            .gap_2()
            .child(
                kit::button("retry-load")
                    .label("Retry")
                    .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
            )
            .when_some(error_details, |el, text| {
                el.child(
                    kit::button("toggle-load-error-details")
                        .label(if details_open {
                            "Hide details"
                        } else {
                            "Show details"
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            if !this.items.expanded.remove(ERROR_DETAILS_KEY) {
                                this.items.expanded.insert(ERROR_DETAILS_KEY.into());
                            }
                            cx.notify();
                        })),
                )
                .child(
                    kit::button("copy-load-error-details")
                        .icon(if copied {
                            IconName::Check
                        } else {
                            IconName::Copy
                        })
                        .label(if copied { "Copied" } else { "Copy details" })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                            this.flash_copied(COPIED_ERROR_DETAILS.into(), cx);
                        })),
                )
            });
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_3()
            .px_8()
            .text_sm()
            .text_color(p.danger)
            .child(kit::icon(IconName::CircleAlert, 18., p.danger))
            .child(div().text_center().child(err))
            .child(actions)
            .children(details_panel)
            .into_any_element()
    }

    pub(crate) fn page_transcript(
        &mut self,
        motion: crate::ui::keys::ListMotion,
        root_focus: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let prompt = self.composer.prompt.read(cx);
        if !root_focus
            && (!prompt.focus_handle(cx).is_focused(window)
                || prompt.display_map().wrap_row_count() > 1)
            || self.composer.options_open
            || self.chrome.menu_open
            || self.chrome.details_open
            || self.chrome.waiting_open
            || self.chrome.quotes_open
            || self.slash_list(window, cx).is_some()
        {
            return;
        }
        cx.stop_propagation();
        if matches!(motion, crate::ui::keys::ListMotion::End) {
            self.scroll_to_latest(cx);
        } else {
            self.transcript.cancel_restore();
            crate::ui::keys::page_list(
                &self.transcript.list,
                px(self.transcript.composer_h.get()),
                motion,
            );
            cx.notify();
        }
    }

    /// The virtualized rows, with overlays that do not resize the viewport.
    fn transcript_list(
        &self,
        rc: &Rc<RenderCtx>,
        history_error: Option<String>,
        find_bar: Option<AnyElement>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let items = self.transcript.items.clone();
        let composer_h = self.transcript.composer_h.get();
        let rc2 = rc.clone();
        let render_items = items;
        let (requests, cards) = (self.transcript.requests.clone(), self.cards.clone());
        let btw = self.key(cx).and_then(|key| {
            self.store.read(cx).btw_visible(&key).map(|answer| {
                (
                    key,
                    answer.id.clone(),
                    answer.question.clone(),
                    answer.text.clone(),
                    answer.terminal.clone(),
                )
            })
        });
        // Telemetry: time each row built and the transcript's frame.
        let timed = crate::telemetry::enabled();
        let row_probe = self.transcript.probe.clone();
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .child(
                v_flex().size_full().child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .child(
                            self.smooth_scroll.region(
                                "transcript",
                                list(self.transcript.list.clone(), move |ix, window, cx| {
                                    let row = render_items.borrow().get(ix).cloned();
                                    match row {
                                        Some(row) => {
                                            let started = timed.then(crate::util::now_ms);
                                            rc2.md.begin_row(&row.key);
                                            let el = render_row(&row, &rc2);
                                            rc2.md.end_row();
                                            if let Some(started) = started {
                                                row_probe.borrow_mut().row_built(&row, started);
                                            }
                                            el
                                        }
                                        None => {
                                            let at = ix - render_items.borrow().len();
                                            if at == requests.len()
                                                && let Some((key, id, question, text, terminal)) =
                                                    &btw
                                            {
                                                return btw_row(
                                                    key,
                                                    id,
                                                    question,
                                                    text,
                                                    terminal.as_ref(),
                                                    &rc2,
                                                );
                                            }
                                            request_row(requests.get(at), &cards, &rc2, window, cx)
                                        }
                                    }
                                })
                                .size_full()
                                // Top: start below the fade, so nothing is dimmed at rest.
                                // Bottom: the composer floats over the list's end, so the
                                // last message can scroll above it.
                                .pt(kit::rpx(TRANSCRIPT_TOP_FADE_H))
                                .pb(px(composer_h)),
                            ),
                        )
                        // Telemetry: sample the list after its layout (siblings
                        // prepaint in order). Absent unless export is on.
                        .when(crate::telemetry::enabled(), |el| {
                            let list = self.transcript.list.clone();
                            let probe = self.transcript.probe.clone();
                            let smooth = self.smooth_scroll.clone();
                            el.child(
                                canvas(
                                    move |_, _, _| {
                                        sample_transcript(&list, &probe, &smooth, composer_h)
                                    },
                                    |_, _, _, _| {},
                                )
                                .absolute()
                                .size_0(),
                            )
                        })
                        // Same layered falloff as the composer halo: each copy
                        // fades from the background to transparent, and stacking
                        // them builds the dense edge. Plain divs have no hitbox,
                        // so the wheel still reaches the list.
                        // On a material there is no background colour to
                        // fade to, so there is no fade.
                        .children((0..if self.glass { 0 } else { COMPOSER_HALO_LAYERS }).map(
                            |_| {
                                div()
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .right_0()
                                    .h(kit::rpx(TRANSCRIPT_TOP_FADE_H))
                                    .bg(linear_gradient(
                                        180.,
                                        linear_color_stop(p.bg, 0.),
                                        linear_color_stop(p.bg.opacity(0.), 1.),
                                    ))
                            },
                        ))
                        // Over the fade, so nothing covers it.
                        .when_some(history_error, |el, err| {
                            el.child(
                                h_flex()
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .right_0()
                                    .block_mouse_except_scroll()
                                    .justify_center()
                                    .gap_2()
                                    .py_1p5()
                                    .bg(p.bg)
                                    .text_xs()
                                    .text_color(p.danger)
                                    .child(
                                        div()
                                            .truncate()
                                            .child(format!("Could not load earlier turns: {err}")),
                                    )
                                    .child(
                                        kit::button("history-retry")
                                            .xsmall()
                                            .ghost()
                                            .label("Retry")
                                            .on_click(
                                                cx.listener(|this, _, _, cx| this.retry_older(cx)),
                                            ),
                                    ),
                            )
                        })
                        .when_some(find_bar, |el, bar| el.child(bar)),
                ),
            )
            .into_any_element()
    }

    /// The activity bar of the dock: what the agent is doing, or that input is
    /// needed; its tooltip holds the full command and how to cancel.
    fn activity_bar(
        running: bool,
        waiting: bool,
        (act_title, act_preview, act_full): (&str, &Option<String>, &Option<String>),
        p: Palette,
        glass: bool,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        (running || waiting).then(|| {
            let tip_cmd = if waiting {
                None
            } else {
                act_full.clone().or_else(|| act_preview.clone())
            };
            let can_cancel = running && !waiting;
            let (dim, mono) = (p.dim, kit::mono_family(cx));
            halo_pill(h_flex().id("activity-bar"), &p, glass, cx)
                .debug_selector(|| "activity-bar".into())
                .min_w_0()
                .max_w_full()
                .gap_2()
                .px(kit::rpx(11.))
                .child(if waiting {
                    kit::icon(IconName::MessageCircleQuestionMark, 14., p.accent).into_any_element()
                } else {
                    kit::spinner("activity-spin", 14., p.muted).into_any_element()
                })
                .child(
                    h_flex()
                        .min_w_0()
                        .text_size(kit::rpx(12.5))
                        .font_semibold()
                        .text_color(p.text)
                        .child(div().flex_none().child(if waiting {
                            "Input needed".to_string()
                        } else {
                            act_title.to_string()
                        }))
                        .when_some(act_preview.clone().filter(|_| !waiting), |el, pv| {
                            el.child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(FontWeight::NORMAL)
                                    .text_color(p.dim)
                                    .child(format!(" · {pv}")),
                            )
                        }),
                )
                .when(waiting, |el| {
                    el.child(
                        div()
                            .flex_none()
                            .text_size(kit::rpx(11.2))
                            .text_color(p.dim)
                            .child("Respond in the chat to continue."),
                    )
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| this.scroll_to_request(cx)))
                })
                .when(can_cancel || tip_cmd.is_some(), |el| {
                    el.tooltip(move |window, cx| {
                        let cmd = tip_cmd.clone();
                        let mono = mono.clone();
                        Tooltip::element(move |_, _| {
                            v_flex()
                                .max_w(kit::rpx(512.))
                                .gap_1()
                                .when_some(cmd.clone(), |el, c| {
                                    el.child(div().font_family(mono.clone()).text_xs().child(c))
                                })
                                .when(can_cancel, |el| {
                                    el.child(div().text_color(dim).child("Double Esc to cancel"))
                                })
                        })
                        .build(window, cx)
                    })
                })
        })
    }

    /// The bubble that counts the messages waiting to be sent; clicking it opens
    /// the waiting panel.
    fn waiting_bubble(
        count: usize,
        waiting_open: bool,
        p: Palette,
        glass: bool,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        (count > 0).then(|| {
            let (text, hover) = (p.text, p.card_hover);
            let hint = format!(
                "{count} waiting {}",
                if count == 1 { "message" } else { "messages" }
            );
            halo_pill(h_flex().id("waiting-bubble"), &p, glass, cx)
                .gap(kit::rpx(6.4))
                .px(kit::rpx(9.6))
                .cursor_pointer()
                .when(waiting_open, |el| {
                    el.text_color(text)
                        .bg(if glass { hover } else { p.bg.blend(hover) })
                })
                .hover(move |s| s.text_color(text).bg(hover))
                .tooltip(move |window, cx| kit::wrap_tip(hint.clone()).build(window, cx))
                .child(kit::icon(
                    IconName::Clock,
                    14.,
                    if waiting_open { p.text } else { p.muted },
                ))
                .child(
                    div()
                        .text_size(kit::rpx(12.5))
                        .font_semibold()
                        .text_color(p.text)
                        .child(count.to_string()),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.chrome.waiting_open = !this.chrome.waiting_open;
                    if this.chrome.waiting_open {
                        this.chrome.quotes_open = false;
                    }
                    cx.notify();
                }))
        })
    }

    /// The panel under the waiting bubble: each message waiting to be sent, and
    /// the way to remove a queued one, and (`can_withdraw`) to withdraw
    /// steering the run accepted and has not applied yet. An agent-message
    /// header is left out of the text and of Copy; in developer mode a toggle
    /// over the text shows it.
    fn waiting_panel(
        &self,
        pending_inputs: &[crate::session::PendingInput],
        waiting_open: bool,
        (can_discard, can_withdraw): (bool, bool),
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        (waiting_open && !pending_inputs.is_empty()).then(|| {
            let developer = self.store.read(cx).prefs().developer_mode;
            let rows = pending_inputs.iter().map(|input| {
                let queue =
                    Delivery::from_input_state_name(&input.delivery) == Some(Delivery::Queue);
                let mut state = input.state.clone();
                if let Some(first) = state.get_mut(0..1) {
                    first.make_ascii_uppercase();
                }
                let removable = if queue {
                    input.state == "queued" && can_discard
                } else {
                    input.state == "accepted" && can_withdraw
                };
                let remove_tip = if queue {
                    "Remove queued message"
                } else {
                    "Remove steering message"
                };
                let id = input.input_id.clone();
                let busy = input.discard_pending;
                let (header, text) = input
                    .text
                    .split_at(crate::util::reply_body(&input.text, false));
                let header = developer
                    .then(|| crate::util::split_front_matter(header))
                    .flatten()
                    .map(|(front, _)| {
                        let item_key = format!("waiting-{id}");
                        let key = front_matter_key(&item_key);
                        let open = self.items.expanded.contains(&key);
                        let toggle = header_toggle(&item_key, open, &p).on_click(cx.listener(
                            move |this, _, _, cx| {
                                if !this.items.expanded.remove(&key) {
                                    this.items.expanded.insert(key.clone());
                                }
                                cx.notify();
                            },
                        ));
                        v_flex()
                            .gap_1()
                            .child(h_flex().child(toggle))
                            .when(open, |el| {
                                let md = &self.transcript.md;
                                el.child(header_block(&item_key, &front, md, &p))
                            })
                    });
                // Copy a waiting message's text (queued, or steering the run
                // accepted): only when its text is known, never the
                // attachments placeholder.
                let copy = (matches!(input.state.as_str(), "queued" | "accepted")
                    && !input.text.is_empty())
                .then(|| {
                    let selector = format!("waiting-copy-{id}");
                    let (button, hand) = (
                        format!("waiting-copy-button-{id}"),
                        format!("waiting-copy-hand-{id}"),
                    );
                    div()
                        .flex_none()
                        .size(kit::rpx(24.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .debug_selector(move || selector)
                        .child(
                            // The copy button (its icon and padding, copied or
                            // not) shows the pointer like Remove: its ghost
                            // button sets the arrow, and a later request on
                            // the same area wins, so a pointer layer over
                            // exactly the button (no listeners: clicks and the
                            // tooltip still reach it).
                            div()
                                .relative()
                                .debug_selector(move || button)
                                .child(kit::copy_button(
                                    kit::keyed("waiting-copy", id.clone()),
                                    text.to_owned(),
                                    "Copy message",
                                ))
                                .child(
                                    div()
                                        .absolute()
                                        .inset_0()
                                        .cursor_pointer()
                                        .debug_selector(move || hand),
                                ),
                        )
                });
                h_flex()
                    .flex_none()
                    .min_h(kit::rpx(32.))
                    .items_start()
                    .gap_2()
                    .pl_2()
                    .pr(kit::rpx(6.))
                    .py_1()
                    .rounded(kit::rpx(8.))
                    .bg(p.card)
                    .child(
                        h_flex()
                            .flex_none()
                            .gap_1()
                            .h(kit::rpx(20.))
                            .text_size(kit::rpx(10.2))
                            .font_semibold()
                            .text_color(p.warn)
                            .child(kit::icon(
                                if queue {
                                    IconName::Plus
                                } else {
                                    IconName::Navigation
                                },
                                12.,
                                p.warn,
                            ))
                            .child(state),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(kit::rpx(11.8))
                            .line_height(kit::rpx(20.))
                            .text_color(p.text)
                            .children(header)
                            .child(if text.is_empty() {
                                format!("{} attachment(s)", input.attachments)
                            } else {
                                text.to_owned()
                            }),
                    )
                    .children(copy)
                    .when(removable, |el| {
                        let selector = format!("waiting-rm-{id}");
                        el.child(
                            div()
                                .id(kit::keyed("waiting-rm", id.clone()))
                                .debug_selector(move || selector)
                                .flex_none()
                                .size(kit::rpx(24.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(kit::rpx(8.))
                                .when(busy, |el| el.opacity(0.45))
                                .when(!busy, |el| {
                                    el.cursor_pointer().hover(move |s| s.bg(p.card_hover))
                                })
                                .tooltip(move |window, cx| {
                                    kit::wrap_tip(remove_tip).build(window, cx)
                                })
                                .child(kit::icon(IconName::X, 13., p.dim))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.discard_queued(&id, cx);
                                })),
                        )
                    })
            });
            v_flex()
                .id("waiting-panel")
                .occlude()
                .w_full()
                .p(kit::rpx(5.))
                .rounded(kit::rpx(12.))
                .border_1()
                .border_color(p.border)
                .bg(kit::overlay_fill(&p))
                .when(p.overlay_shadow(), |el| el.shadow_lg())
                .child(
                    v_flex()
                        .id("waiting-list")
                        .max_h(kit::rpx(256.))
                        .overflow_y_scroll()
                        .gap(kit::rpx(3.))
                        .children(rows)
                        .map(|el| self.smooth_scroll.region("waiting-list", el)),
                )
        })
    }

    /// What floats over the transcript's end: the MCP and reconnect notices, the
    /// dock and the composer, on a fade.
    fn floating_bottom(
        &mut self,
        view: &SessionView,
        (dock, control): (Div, bool),
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let mcp_notice = self.mcp_notice(&p, cx);
        let reconnect_notice = self.reconnect_notice(view, &p, cx);
        // A read-only session (worktree handed off or archived) shows why
        // instead of a composer (desktop `describeSessionAccess`).
        let read_only = view.access.as_ref().map(|a| a.describe());
        let composer = match read_only {
            Some(text) => h_flex()
                .w_full()
                .gap_2()
                .px_4()
                .py_3()
                .rounded(kit::rpx(14.))
                .bg(kit::overlay_fill(&p))
                .border_1()
                .border_color(p.border)
                .text_sm()
                .text_color(p.muted)
                .child(kit::icon(IconName::Lock, 14., p.muted))
                .child(div().flex_1().min_w_0().child(text)),
            None => self.session_composer(view, control, &p, window, cx),
        };
        // A soft halo in the page background color around the composer: text
        // scrolling under it dissolves instead of meeting a hard edge.
        let halo = vec![
            BoxShadow {
                color: if self.glass { p.bg.opacity(0.) } else { p.bg },
                offset: point(px(0.), px(0.)),
                blur_radius: kit::ui_px(cx, COMPOSER_HALO_BLUR),
                spread_radius: kit::ui_px(cx, COMPOSER_HALO_SPREAD),
                inset: false
            };
            COMPOSER_HALO_LAYERS
        ];
        let composer = if read_only.is_some() {
            div().id("session-read-only").child(composer).shadow(halo)
        } else {
            start::drop_zone("session-drop", composer, &p, cx).shadow(halo)
        };
        // Measure the floating area; re-render once when its height changes.
        let measure = {
            let (cell, weak) = (self.transcript.composer_h.clone(), cx.entity().downgrade());
            canvas(
                move |bounds, window, _| {
                    let h = f32::from(bounds.size.height);
                    if (cell.get() - h).abs() > 0.5 {
                        cell.set(h);
                        window.on_next_frame(move |_, cx| {
                            let _ = weak.update(cx, |_, cx| cx.notify());
                        });
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
        };
        // A click on these is not one on what they cover, like a request's
        // buttons; the wheel over them still scrolls the transcript.
        let cover = |el: AnyElement| div().block_mouse_except_scroll().child(el);
        // Floats over the transcript's end. The fade runs from transparent at
        // the top to the page background behind the composer; plain divs
        // have no hitbox, so the wheel over the fade still reaches the list.
        div()
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .flex()
            .justify_center()
            .px(kit::rpx(self.density.row_pad()))
            .pb_4()
            .pt(kit::rpx(COMPOSER_FADE_H))
            // Fades in over the top strip, then stays a partial veil so text
            // that scrolled past is still faintly visible beside and below.
            .bg(linear_gradient(
                180.,
                linear_color_stop(p.bg.opacity(0.), 0.),
                linear_color_stop(
                    p.bg.opacity(if self.glass { 0. } else { COMPOSER_VEIL }),
                    0.35,
                ),
            ))
            .child(measure)
            .child(
                v_flex()
                    .w_full()
                    .max_w(kit::rpx(self.density.column_max()))
                    .gap_2()
                    .children(mcp_notice.map(cover))
                    .child(dock)
                    .children(reconnect_notice.map(cover))
                    .child(cover(
                        self.smooth_scroll
                            .region("composer", composer)
                            .into_any_element(),
                    )),
            )
    }

    fn restore_viewport(
        &mut self,
        rc: &Rc<RenderCtx>,
        (key, generation, target): (
            &SessionKey,
            u64,
            WeakEntity<crate::session::open::OpenSession>,
        ),
        measure: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = rc.p;
        let wait = self
            .transcript
            .warm_element(key, generation, window, rc)
            .unwrap_or_else(|| {
                let wait = v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .text_sm()
                    .text_color(p.dim)
                    .id("transcript-wait")
                    .child("Loading transcript…");
                #[cfg(test)]
                let wait = gpui_kit::test::TestSupportExt::test_support(wait);
                wait.into_any_element()
            });
        // Measure the authoritative list at the anchor before translating the
        // saved wheel delta. Keep it unpainted, including its action handlers.
        let measured = measure.then(|| {
            let pane = cx.entity().downgrade();
            div()
                .absolute()
                .inset_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .invisible()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .child(self.transcript_list(rc, None, None, &p, cx)),
                )
                .child(
                    canvas(
                        |_, _, _| {},
                        move |_, _, _, cx| {
                            cx.defer(move |cx| {
                                let _ = pane.update(cx, |this, cx| {
                                    if this
                                        .session
                                        .as_ref()
                                        .is_some_and(|session| session.downgrade() == target)
                                        && this.transcript.replay_restore_wheel(cx)
                                    {
                                        cx.notify();
                                    }
                                });
                            });
                        },
                    )
                    .absolute()
                    .size_0(),
                )
        });
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .children(measured)
            .child(wait)
            .on_scroll(cx.listener(|this, event: &ScrollEvent, window, cx| {
                if !event.modifiers.platform
                    && !event.modifiers.control
                    && this
                        .transcript
                        .queue_restore_wheel(-event.delta.pixel_delta(window.line_height()).y)
                {
                    cx.stop_propagation();
                }
            }))
            .into_any_element()
    }

    pub(super) fn render_session(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = self.palette(cx);
        let find_bar = self.find_bar(&p, cx);
        self.sync_diff_cards(cx);
        let Some(session) = self.session.clone() else {
            return div().into_any_element();
        };
        let open = session.read(cx);
        let view = &open.view;

        let (agent_id, session_id) = (view.agent_id.clone(), view.session_id.clone());
        let control = open.can_control_run();
        let can_discard = control && open.can_discard_queued();
        let can_withdraw = control && open.can_withdraw_steering();
        let running = view.running();
        let loading = view.loading;
        let error = view.error.clone();
        let error_details = view.error_details.clone();
        if !view.loading {
            crate::telemetry::session_rendered(&view.session_id, view.items.len());
        }
        let history_more = view.history_more;
        let history_loading = view.history_loading;
        let history_error = view.history_error.clone();
        let requests: Vec<String> = self.cards.read(cx).keys(
            &inbox::RequestFilter::Session(SessionKey::new(&agent_id, &session_id)),
            cx,
        );
        let empty = view.items.is_empty() && requests.is_empty();
        let rc = self.render_ctx(open, p, window, cx);
        let (act_title, act_preview) = activity(view, rc.tool_inventory.as_deref());
        // Untruncated shell command of the running tool, for the bar's tooltip.
        let act_full = match view.items.last().map(|i| &i.kind) {
            Some(ItemKind::Work(entries)) => match entries.last() {
                Some(WorkEntry::Tool(call)) if call.running() => {
                    call.command().map(|c| workspace_relative(&c, &view.cwd))
                }
                _ => None,
            },
            _ => None,
        };

        let can_page = open.has_older_history();
        let generation = open.link().generation;
        let connected = open.link().connected;
        let key = open.key.clone();
        let view_snapshot = view.shallow();
        self.transcript.sync(
            &open.key,
            &view.items,
            loading || history_loading || can_page,
            &rc,
        );
        if self.transcript.restoring_place() && can_page && !loading && !history_loading {
            let pane = cx.entity().downgrade();
            let target = session.downgrade();
            // Make the next request outside render, only for the pane still seeking this row.
            cx.defer(move |cx| {
                let _ = pane.update(cx, |pane, cx| {
                    if pane.transcript.restoring_place()
                        && let Some(session) = &pane.session
                        && session.downgrade() == target
                    {
                        session.update(cx, |open, cx| open.load_older_for_restore(cx));
                    }
                });
            });
        }
        if !self.transcript.scroll_hooked {
            self.transcript.scroll_hooked = true;
            let weak = cx.entity().downgrade();
            self.transcript.list.set_scroll_handler(move |ev, _, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.transcript.cancel_restore();
                    // Near the top: fetch the preceding turns (no-op when none are left).
                    if ev.visible_range.start <= 2 {
                        this.load_older(cx);
                    }
                    cx.notify()
                });
            });
        }

        // A transcript that doesn't fill the viewport can't be scrolled, so the
        // scroll handler never fires: keep pulling older pages while the first
        // item is on screen (after layout; deferred out of render).
        if history_more
            && !self.transcript.restoring_place()
            && !history_loading
            && history_error.is_none()
            && self.transcript.list.item_is_above_viewport(0) == Some(false)
        {
            cx.on_next_frame(window, |this, _, cx| this.load_older(cx));
        }

        self.transcript.sync_requests(&requests, cx);
        let btw_key = self.key(cx);
        let btw = btw_key
            .as_ref()
            .and_then(|key| self.store.read(cx).btw_visible(key));
        self.transcript.sync_btw(btw);
        let has_btw = btw.is_some();

        // Title, status, and actions live in the title bar (`session_chrome`);
        // only the context strip stays on the page.

        // ---- transcript
        let at_bottom = !self.transcript.restoring_place() && self.transcript.at_bottom();
        if !connected || error.is_some() || history_error.is_some() {
            self.transcript.invalidate_preview(&key);
        }
        let queued_scroll = self.transcript.has_restore_wheel();
        let waiting_for_place = self.transcript.waiting_for_place(loading);
        let transcript: AnyElement = if (waiting_for_place || queued_scroll) && error.is_none() {
            self.restore_viewport(
                &rc,
                (&key, generation, session.downgrade()),
                queued_scroll && !waiting_for_place,
                window,
                cx,
            )
        } else if let Some(err) = error.clone().filter(|_| empty && !has_btw) {
            self.load_error_view(err, error_details, &p, cx)
        } else if empty && !has_btw {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_1()
                .px_8()
                .text_color(p.dim)
                .child(div().text_sm().font_semibold().text_color(p.muted).child("No conversation yet"))
                .child(div().text_xs().text_center().child("Send a prompt below to start streaming messages, reasoning, and activities into this view."))
                .into_any_element()
        } else {
            self.transcript.note_live_viewport(window);
            self.transcript_list(&rc, history_error, find_bar, &p, cx)
        };

        // The plan lives in the title bar (`session_chrome`).

        // ---- activity dock (desktop `session-activity-bar-dock`): the
        // waiting-messages bubble, then the activity bar. Both use the halo
        // look: a page-coloured fill with a feathered page-coloured glow, or,
        // over a material, the composer's faint pill (`dock_fill`).
        let waiting = !requests.is_empty();
        let glass = self.glass;
        let activity_bar = Self::activity_bar(
            running,
            waiting,
            (&act_title, &act_preview, &act_full),
            p,
            glass,
            cx,
        );

        let pending_inputs = view_snapshot.pending_inputs.clone();
        if pending_inputs.is_empty() {
            self.chrome.waiting_open = false;
        }
        let waiting_open = self.chrome.waiting_open;
        let count = pending_inputs.len();
        let waiting_bubble = Self::waiting_bubble(count, waiting_open, p, glass, cx);
        let waiting_panel = self.waiting_panel(
            &pending_inputs,
            waiting_open,
            (can_discard, can_withdraw),
            p,
            cx,
        );
        // The session's pending quotes: a pill beside the waiting bubble and
        // their list, one dock list open at a time.
        let quote_key = SessionKey::new(&agent_id, &session_id);
        let quotes = self.store.read(cx).quotes(&quote_key).to_vec();
        if quotes.is_empty() {
            self.chrome.quotes_open = false;
        }
        let quotes_bubble =
            Self::quotes_bubble(quotes.len(), self.chrome.quotes_open, p, glass, cx);
        let quotes_panel = self.quotes_panel(&quote_key, &quotes, p, window, cx);
        // Desktop `SessionScrollToBottomPill`: pinned to the dock's right end,
        // on the same row (and baseline) as the activity bar and bubbles.
        let scroll_pill = (!at_bottom).then(|| {
            let (hover, text) = (p.card, p.text);
            halo_pill(div().id("scroll-latest"), &p, glass, cx)
                .ml_auto()
                .w(kit::rpx(32.))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(move |s| s.bg(hover).text_color(text))
                .child(gpui_kit::component::Icon::new(IconName::ChevronDown).size(kit::rpx(16.)))
                .tooltip(|window, cx| {
                    kit::wrap_tip("Scroll to latest message and follow new content")
                        .build(window, cx)
                })
                .on_click(cx.listener(|this, _, _, cx| this.scroll_to_latest(cx)))
        });
        // The dock floats in a slot of constant height above the composer:
        // the measured floating area pads the transcript's end, so a dock that
        // took space when the activity bar or pill appeared moved the content
        // (40px at the pill, 29px at the bar). The slot keeps the last message
        // clear of the dock row; the waiting panel grows upward over the
        // transcript like a popover.
        let dock = div()
            .relative()
            .flex_none()
            .h(kit::rpx(DOCK_ROW_H))
            .debug_selector(|| "dock-row".into())
            .child(
                v_flex()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .gap_2()
                    .children(waiting_panel)
                    .children(quotes_panel)
                    .child(
                        h_flex()
                            .px_1()
                            .gap(kit::rpx(6.4))
                            .min_w_0()
                            .children(waiting_bubble)
                            .children(quotes_bubble)
                            .children(activity_bar)
                            .children(scroll_pill),
                    ),
            );

        let bottom = self.floating_bottom(&view_snapshot, (dock, control), p, window, cx);

        let chat = v_flex()
            .size_full()
            .when(self.density.is_compact(), |el| {
                el.font_family(kit::SYSTEM_UI)
            })
            .when_some(error.filter(|_| !empty), |el, err| {
                el.child(
                    h_flex()
                        .flex_none()
                        .mx(kit::rpx(self.density.row_pad()))
                        .gap_2()
                        .px_3()
                        .py_1p5()
                        .rounded(kit::rpx(8.))
                        .bg(p.danger.opacity(0.1))
                        .text_xs()
                        .text_color(p.danger)
                        .child(kit::icon(IconName::CircleAlert, 13., p.danger))
                        .child(div().flex_1().child(err)),
                )
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(transcript)
                    .child(bottom),
            )
            .into_any_element();
        self.with_turn_diff(chat, window, cx)
    }
}

/// The transcript row of a pending request: its card, in the text's column.
fn request_row(
    request: Option<&(String, FocusHandle)>,
    cards: &Entity<inbox::RequestCards>,
    rc: &RenderCtx,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let card = request.and_then(|(key, focus)| {
        let card = cards.update(cx, |cards, cx| {
            cards.request_card(key, false, false, rc.p, window, cx)
        })?;
        // The focus tells the list that the keyboard is in the row, in a field
        // of the card. A press on the rest of the card must not move it to the
        // row, which goes when the request is answered.
        let row = div().track_focus(focus);
        let row = row.on_any_mouse_down(|_, window, _| window.prevent_default());
        Some(row.py_1().child(card))
    });
    row_frame(
        rc.last_ix,
        card.unwrap_or_else(div).into_any_element(),
        (true, true),
        rc,
    )
}

/// The pill of the dock row: a page-coloured fill with a feathered glow, or, over
/// a material, the composer's faint pill (`dock_fill`).
pub(super) fn halo_pill(el: Stateful<Div>, p: &Palette, glass: bool, cx: &App) -> Stateful<Div> {
    let el = el
        // It floats over the transcript, see `floating_bottom`.
        .block_mouse_except_scroll()
        .flex_none()
        .h(kit::rpx(DOCK_ROW_H))
        .rounded(kit::rpx(8.))
        .text_color(p.muted);
    let (fill, border) = dock_fill(p, glass);
    if let Some(border) = border {
        // No page colour to glow with: a faint pill like the composer.
        return el.bg(fill).border_1().border_color(border);
    }
    el.bg(fill).shadow(vec![
        BoxShadow {
            color: p.bg,
            offset: point(px(0.), px(0.)),
            blur_radius: kit::ui_px(cx, 0.),
            spread_radius: kit::ui_px(cx, 4.),
            inset: false,
        },
        BoxShadow {
            color: p.bg.opacity(0.85),
            offset: point(px(0.), px(0.)),
            blur_radius: kit::ui_px(cx, 12.),
            spread_radius: kit::ui_px(cx, 4.),
            inset: false,
        },
        BoxShadow {
            color: p.bg.opacity(0.5),
            offset: point(px(0.), px(0.)),
            blur_radius: kit::ui_px(cx, 28.),
            spread_radius: kit::ui_px(cx, 9.),
            inset: false,
        },
    ])
}
