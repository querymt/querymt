use gpui_kit::base::ElementExt as _;

use super::*;

/// The other delivery while the agent works: what Alt sends.
fn alternate(delivery: Delivery) -> Delivery {
    if delivery == Delivery::Queue {
        Delivery::Steer
    } else {
        Delivery::Queue
    }
}

pub(super) fn segmented(
    id: &'static str,
    option: &SelectOption,
    pending: bool,
    p: &Palette,
    cx: &mut Context<SessionPane>,
) -> Div {
    let config_id = option.id.clone();
    kit::segment_bar(p).children(
        option
            .choices
            .iter()
            .enumerate()
            .map(|(ix, (value, label))| {
                let (config_id, value) = (config_id.clone(), value.clone());
                kit::segment((id, ix), option.current == value, p)
                    .flex_1()
                    .label(label.clone())
                    .inactive(pending)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.set_option(&config_id, &value, cx);
                        this.restore_focus(window, cx);
                    }))
            }),
    )
}

/// One usage column: segmented donut with the total (or the selected
/// category's exact count) in the centre, a caption, and a clickable color key.
pub(super) fn usage_ring(
    chart: &usage::Chart,
    selected: Option<TokenKey>,
    pinned: Option<TokenKey>,
    p: &Palette,
    cx: &mut Context<SessionPane>,
) -> Div {
    const SIZE: f32 = 76.;
    let name = chart.label;
    let active = selected.and_then(|k| chart.segment(k));
    let segments: Vec<(f32, Hsla)> = chart
        .segments
        .iter()
        .map(|s| {
            let color: Hsla = rgb(s.key.color(p.dark)).into();
            let dimmed = active.is_some_and(|a| a.key != s.key);
            (s.share, if dimmed { color.opacity(0.25) } else { color })
        })
        .collect();
    // An exact count from here on is wider than the ring's hole: the caption
    // shows it, and the ring the short form.
    const LONG: u64 = 10_000_000;
    let long = active.and_then(|a| a.count).filter(|n| *n >= LONG);
    let (value, exact) = match active {
        Some(a) => (
            a.count.map_or("Not reported".to_string(), |n| {
                if long.is_some() {
                    usage::format_tokens(n)
                } else {
                    usage::format_exact(n)
                }
            }),
            true,
        ),
        None => (usage::format_tokens(chart.total), false),
    };
    let label = active.map_or(chart.label, |a| a.key.short());
    let caption = match active {
        _ if let Some(count) = long => usage::format_exact(count),
        Some(a) if a.count.is_none() => "Count unavailable".to_string(),
        Some(a) if chart.complete && chart.total > 0 => {
            format!("{:.1}% of {}", a.share * 100., chart.label.to_lowercase())
        }
        Some(_) => "Reported count".to_string(),
        None => chart.takeaway.clone(),
    };
    let key = h_flex()
        .flex_wrap()
        .justify_center()
        .gap_0p5()
        .children(chart.segments.iter().map(|s| {
            let k = s.key;
            let on = pinned == Some(k);
            let hover = p.card_hover;
            let hint = k.hint();
            let color: Hsla = rgb(k.color(p.dark)).into();
            h_flex()
                .id(SharedString::from(format!("usage-key-{}", k.short())))
                .gap_1()
                .px_1()
                .py_0p5()
                .rounded(kit::rpx(6.))
                .cursor_pointer()
                .text_xs()
                .text_color(if on { p.text } else { p.muted })
                .when(on, |el| el.bg(hover))
                .hover(move |s| s.bg(hover))
                .child(div().size(kit::rpx(7.)).rounded_full().bg(color))
                .child(k.short())
                .tooltip(move |window, cx| kit::wrap_tip(hint).build(window, cx))
                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    this.chrome.usage_hovered = hovered
                        .then_some(k)
                        .or(this.chrome.usage_hovered.filter(|h| *h != k));
                    cx.notify();
                }))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.chrome.usage_pinned == Some(k) {
                        this.chrome.usage_pinned = None;
                        this.chrome.usage_hovered = None;
                    } else {
                        this.chrome.usage_pinned = Some(k);
                    }
                    cx.notify();
                }))
        }));
    v_flex()
        .min_w_0()
        .items_center()
        .gap_1()
        .px_1()
        .child(
            div()
                .relative()
                .size(kit::rpx(SIZE))
                .debug_selector(move || format!("usage-ring-{name}"))
                .child(kit::donut(
                    segments,
                    SIZE,
                    8.,
                    p.card_hover,
                    !chart.complete,
                ))
                .child(
                    v_flex()
                        .absolute()
                        .inset_0()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .font_medium()
                                .text_color(p.text)
                                .when(exact, |el| el.text_size(kit::rpx(11.)))
                                .when(!exact, |el| el.text_size(kit::rpx(16.)))
                                .debug_selector(move || format!("usage-count-{name}"))
                                .child(value),
                        )
                        .child(
                            div()
                                .text_size(kit::rpx(11.))
                                .text_color(p.muted)
                                .debug_selector(move || format!("usage-label-{name}"))
                                .child(label),
                        ),
                ),
        )
        .child(
            div()
                .h(kit::rpx(16.))
                .text_size(kit::rpx(11.))
                .font_family(kit::mono_family(cx))
                .text_color(p.dim)
                .truncate()
                .child(caption),
        )
        .child(key)
}

impl SessionPane {
    /// Tokens used and the context size of the session shown, as the usage
    /// ring draws them: what the agent reports, else the last request's
    /// tokens against the model list's size. `None` when the size is unknown.
    pub(crate) fn context_usage(&self, cx: &App) -> Option<(u64, u64)> {
        let session = self.view(cx)?;
        let model_context = self
            .store
            .read(cx)
            .session_model(session)
            .and_then(|m| m.context)
            .filter(|size| *size > 0);
        session
            .usage
            .or_else(|| session.last_used.zip(model_context))
            .filter(|(_, size)| *size > 0)
    }

    /// Tab / Shift+Tab in the session composer: next / previous agent mode.
    pub(crate) fn cycle_session_mode(&mut self, back: bool, cx: &mut Context<Self>) {
        let Some(option) = self.view(cx).and_then(|v| {
            let key = |o: &SelectOption| {
                if o.id.is_empty() {
                    "mode".to_string()
                } else {
                    o.id.clone()
                }
            };
            v.mode_option()
                .filter(|o| !o.choices.is_empty() && !v.pending_options.contains(&key(o)))
        }) else {
            return;
        };
        let n = option.choices.len();
        let at = option
            .choices
            .iter()
            .position(|(v, _)| *v == option.current)
            .unwrap_or(0);
        let next = if back { (at + n - 1) % n } else { (at + 1) % n };
        let value = option.choices[next].0.clone();
        self.set_option(&option.id, &value, cx);
    }

    /// Whether the shown session can take `command` (or, with `None`, an
    /// ordinary prompt) now, and if not, why (slash-command-actions D3): its
    /// agent is connected, it has loaded without error, and a running turn
    /// can be steered or queued (a command must also accept queueing).
    /// Typed prompts and palette commands share this check; the first
    /// failing check wins.
    pub(crate) fn readiness(
        &self,
        command: Option<&SlashCommandView>,
        cx: &App,
    ) -> Result<(), Blocked> {
        let Some(session) = self.session.as_ref() else {
            return Err(Blocked::NotConnected);
        };
        let open = session.read(cx);
        let view = &open.view;
        // Without a connection the prompt would be dropped: keep it in the
        // composer until the agent is back.
        let connected = self
            .store
            .read(cx)
            .runtime(&view.agent_id)
            .is_some_and(|rt| rt.is_connected());
        if !connected {
            return Err(Blocked::NotConnected);
        }
        // A read-only session (archived, handed off) takes no prompts.
        if view.access.is_some() {
            return Err(Blocked::ReadOnly);
        }
        if view.loading {
            return Err(Blocked::Loading);
        }
        if view.error.is_some() {
            return Err(Blocked::LoadFailed);
        }
        if command.is_some_and(|c| c.name.trim_start_matches('/') == "btw") {
            let store = self.store.read(cx);
            let runtime = store.runtime(&view.agent_id);
            if view.remote_link.is_some() {
                return Err(Blocked::BtwElsewhere);
            }
            if !runtime.is_some_and(|rt| {
                rt.supports_method(crate::store::btw::ASK)
                    && rt.supports_method(crate::store::btw::CANCEL)
            }) {
                return Err(Blocked::BtwUnsupported);
            }
            if store.btw_active(&open.key) {
                return Err(Blocked::BtwBusy);
            }
            return Ok(());
        }
        if view.running() {
            let queues = command.is_none_or(|c| CommandTraits::of(c).accepts_queue);
            if !open.can_control_run() || !queues {
                return Err(Blocked::TurnRunning);
            }
        }
        Ok(())
    }

    pub(crate) fn send_session_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.send_session_prompt_as(None, window, cx);
    }

    /// The send keys the composer answers to: the user's choice, or in a
    /// compact composer always Enter (Shift+Enter breaks the line, Cmd/Ctrl+
    /// Enter hands the session to the main window).
    pub(crate) fn send_shortcut(&self, cx: &App) -> crate::store::prefs::SendShortcut {
        if self.density.is_compact() {
            crate::store::prefs::SendShortcut::Enter
        } else {
            self.store.read(cx).prefs().send_shortcut
        }
    }

    /// Send the draft, with `delivery` instead of the selected one while the
    /// agent works (Alt with the send keys, or Alt with a click on the main
    /// part, sends the other delivery once; the selection stays).
    pub(crate) fn send_session_prompt_as(
        &mut self,
        delivery: Option<Delivery>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_draft(window, cx);
        let text = self.composer.prompt.read(cx).value().trim().to_string();
        if crate::store::btw::question(&text).is_some() {
            let Some(key) = self.key(cx) else { return };
            if self
                .readiness(Some(&crate::ui::slash::btw_command()), cx)
                .is_ok()
            {
                self.store.update(cx, |store, cx| store.send_btw(&key, cx));
            }
            return;
        }
        let has_quotes = self.has_quotes(cx);
        if text.is_empty() && self.composer.attachments.is_empty() && !has_quotes {
            return;
        }
        let command = recognise(&text, self.slash_commands(cx)).cloned();
        if let Err(blocked) = self.readiness(command.as_ref(), cx) {
            // A blocked command keeps its text and says why under the
            // composer; an ordinary prompt stays silent, as before.
            self.composer.blocked = command.map(|_| blocked);
            cx.notify();
            return;
        }
        self.composer.blocked = None;
        let Some(session) = self.session.clone() else {
            return;
        };
        // The session's pending quotes go after the typed text; a command
        // is sent alone and leaves them for the next prompt.
        let text = if command.is_none() && has_quotes {
            let key = session.read(cx).key.clone();
            let quotes = self.store.update(cx, |s, cx| s.take_quotes(&key, cx));
            crate::session::quotes::compose_prompt(&text, &quotes)
        } else {
            text
        };
        let attachments = std::mem::take(&mut self.composer.attachments);
        let delivery = delivery.unwrap_or(self.delivery(cx));
        self.store.update(cx, |s, cx| {
            s.send_prompt(&session, text, attachments, delivery, cx)
        });
        self.clear_draft(window, cx);
        self.scroll_to_latest(cx);
    }

    /// The shown session has pending quotes (they make a draft too).
    pub(crate) fn has_quotes(&self, cx: &App) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| !self.store.read(cx).quotes(&session.read(cx).key).is_empty())
    }

    /// How a draft goes to a working agent: the last choice, in any window.
    pub(crate) fn delivery(&self, cx: &App) -> Delivery {
        if self.store.read(cx).prefs().sending.queue_messages {
            Delivery::Queue
        } else {
            Delivery::Steer
        }
    }

    /// Choose how a draft goes to a working agent (the split send button's
    /// menu), for every session and window. Nothing is sent.
    pub(crate) fn set_delivery(
        &mut self,
        delivery: Delivery,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.store.update(cx, |s, cx| {
            s.update_prefs(
                |p| p.sending.queue_messages = delivery == Delivery::Queue,
                cx,
            )
        });
        self.restore_focus(window, cx);
        cx.notify();
    }

    fn session_options_panel(
        &self,
        mode: Option<&SelectOption>,
        pending: &HashSet<String>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let section = |title: &'static str| {
            div()
                .text_xs()
                .font_semibold()
                .text_color(p.dim)
                .child(title)
        };
        v_flex()
            .id("session-options-panel")
            .w(kit::rpx(340.))
            .p_3()
            .gap_2()
            .rounded(kit::rpx(12.))
            .bg(p.surface)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .occlude()
            .on_mouse_down_out(cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                this.dismissed.record("session-options", ev);
                this.composer.options_open = false;
                this.restore_focus(window, cx);
                cx.notify();
            }))
            .child(div().text_sm().font_semibold().child("Session options"))
            .when_some(mode, |el, m| {
                let key = if m.id.is_empty() {
                    "mode".to_string()
                } else {
                    m.id.clone()
                };
                el.child(section("Mode")).child(segmented(
                    "s-mode",
                    m,
                    pending.contains(&key),
                    p,
                    cx,
                ))
            })
            // Message delivery is chosen on the send button itself.
            .children(self.delegate_option_row(p, cx).map(|row| {
                v_flex()
                    .gap_2()
                    .child(div().pt_1().child(kit::divider(p)))
                    .child(row)
            }))
            .when(
                mode.is_none() && self.delegate_option_row(p, cx).is_none(),
                |el| {
                    el.child(
                        div()
                            .text_xs()
                            .text_color(p.muted)
                            .child("This agent exposes no session options."),
                    )
                },
            )
    }

    pub(super) fn session_composer(
        &mut self,
        view: &SessionView,
        control: bool,
        p: &Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let slash_list = self
            .slash_list(window, cx)
            .map(|list| self.render_slash_list(&list, p, cx));
        let slash_hint = self
            .slash_hint(cx)
            .map(|(name, hint)| self.render_slash_hint(name, hint, p, cx));
        let running = view.running();
        let loading = view.loading;
        let text = self.composer.prompt.read(cx).value();
        let has_text = !text.trim().is_empty();
        let side = crate::store::btw::question(&text);
        let has_draft = has_text || !self.composer.attachments.is_empty() || self.has_quotes(cx);
        let connected = self
            .store
            .read(cx)
            .runtime(&view.agent_id)
            .is_some_and(|rt| rt.is_connected());
        let blocked = loading || view.error.is_some() || !connected;
        let pending = view.pending_options.clone();
        let mode = view.mode_option();

        let plus = start::add_menu(
            "s-attach",
            toolbar_button("s-attach", p).debug_selector(|| "composer-attach".into()),
            p,
            cx,
        );

        // A compact composer is one line at rest: no options panel.
        let compact = self.density.is_compact();
        let model_button = (!compact).then(|| self.model_picker_button(p, cx));
        // Only an agent that offers modes has one to show: its name in the
        // composer, and its colour on the pill's outline (design D20).
        let compact_mode = mode
            .as_ref()
            .filter(|m| compact && !m.choices.is_empty() && !m.current_label().is_empty());
        let mode_name = compact_mode.map(|m| self.mode_name(m, p, cx));
        let mode_outline = compact_mode.map(|m| {
            mode_tone(m.choices.iter().map(|(v, _)| v.as_str()), &m.current, p)
                .opacity(MODE_OUTLINE_STRENGTH)
        });
        let options = (!compact).then(|| self.options_control(mode.as_ref(), &pending, p, cx));

        // The session's MCP servers.
        let waiting_words = self.composer.waiting_words && !compact;
        let mcp_button = mcp_composer::servers_button(self, "s-mcp", waiting_words, p, cx);
        let attachments = preview::attachment_strip(self, p, cx).map(|s| s.pt_1p5());

        // Right side: stop / send, like the desktop composer.
        // Alt held shows the other delivery on the split; read only while
        // the split shows (reading the modifiers redraws the pane when they
        // change), and only in the active window (a release while another
        // window has the keyboard is not seen: no override sticks).
        let alt =
            running && control && has_draft && window.is_window_active() && window.modifiers().alt;
        let actions = if side.is_some() {
            self.btw_actions(running, cx)
        } else {
            self.composer_actions((running, control, has_draft), (blocked, alt), p, cx)
        };
        let btw_error = side.and_then(|_| self.key(cx)).and_then(|key| {
            self.readiness(Some(&crate::ui::slash::btw_command()), cx)
                .err()
                .map(|blocked| blocked.reason().to_owned())
                .or_else(|| self.store.read(cx).btw_error(&key).map(str::to_owned))
        });

        // While the command list shows, its keys come first (`slash_keys`).
        let input = self
            .slash_keys(div().relative(), cx)
            // The id lets a test or a film scene click it by name; a plain
            // id is not found by `find` unless the element is observed too
            // (inert without the kit's `test-support` feature).
            .id("composer-input")
            .test_support()
            .debug_selector(|| "composer-input".into())
            .children(slash_list.map(|list| deferred(list).with_priority(1)))
            .px_1()
            .when(!compact, |el| el.min_h(kit::rpx(64.)))
            .when(compact, |el| el.flex_1().min_w_0())
            .capture_action(cx.listener(|this, a: &Enter, window, cx| {
                // A compact composer always sends on Enter and breaks the
                // line on Shift+Enter, whatever the main window's setting.
                let send = this.send_shortcut(cx);
                if this.density.is_compact() && a.secondary {
                    // Cmd/Ctrl+Enter hands the session to the main window.
                    cx.stop_propagation();
                    cx.emit(SessionPaneEvent::OpenInMain);
                } else if send.submits(a.shift, a.secondary) {
                    cx.stop_propagation();
                    this.send_session_prompt(window, cx);
                }
            }))
            // Alt with exactly the send keys: while the agent works, send
            // this message the other way once (Steer <-> Queue), as the
            // main part shows while Alt is held; when idle an ordinary send.
            // The selected delivery stays. The command list keeps its keys.
            .capture_action(
                cx.listener(|this, a: &crate::ui::keys::AlternateSend, window, cx| {
                    if this.slash_list(window, cx).is_some() {
                        return;
                    }
                    if this.send_shortcut(cx).is_exactly(a.shift, a.secondary) {
                        cx.stop_propagation();
                        let running = this.view(cx).is_some_and(|v| v.running());
                        let delivery = running.then(|| alternate(this.delivery(cx)));
                        this.send_session_prompt_as(delivery, window, cx);
                    }
                }),
            )
            // Tab cycles modes instead of indenting (captured before the textarea).
            .capture_action(cx.listener(|this, _: &IndentInline, _, cx| {
                cx.stop_propagation();
                this.cycle_session_mode(false, cx);
            }))
            .capture_action(cx.listener(|this, _: &OutdentInline, _, cx| {
                cx.stop_propagation();
                this.cycle_session_mode(true, cx);
            }))
            // The compact composer is the quick panel's, in its palette:
            // placeholder, selection and caret too.
            .when(compact, |el| {
                el.child(kit::input_colours(&self.composer.prompt, p))
            })
            .child(kit::textarea(
                Textarea::new(&self.composer.prompt)
                    .appearance(false)
                    .on_paste(start::paste_handler(cx)),
                cx,
            ));

        // The HUD's composer floats: a pill of faint white over the glass
        // (the pane's own surface where there is none), lit along its top
        // edge by a 1 px highlight instead of a border.
        // The compact pill is one row: as much room above it as below, so
        // its buttons, input and mode share the pill's centre line. The main
        // window's composer keeps less above its input than below its toolbar.
        v_flex()
            .relative()
            .w_full()
            .when(compact, |el| el.py(kit::rpx(6.)))
            .when(!compact, |el| el.pt_1().pb_2())
            .px_2()
            .gap_1p5()
            .rounded(kit::rpx(self.density.composer_radius()))
            .bg(if compact && self.glass {
                p.chip
            } else {
                p.surface
            })
            .when(!compact, |el| el.border_1().border_color(p.border))
            // An agent with modes: a 1 px outline all round in the mode's
            // tone, and no highlight. The border is there whatever the mode,
            // so changing it moves nothing.
            .when_some(mode_outline, |el, tone| {
                el.debug_selector(|| "composer-outline".into())
                    .border_1()
                    .border_color(tone)
            })
            .when(compact && mode_outline.is_none(), |el| {
                el.child(
                    div()
                        .debug_selector(|| "composer-highlight".into())
                        .absolute()
                        .top_0()
                        .left(kit::rpx(14.))
                        .right(kit::rpx(14.))
                        .h(px(1.))
                        // A bevel: a light edge on the pill, faint on dark glass
                        // and bright on light glass, where the pill is a grey.
                        .bg(white().opacity(if p.dark { 0.22 } else { 0.85 })),
                )
            })
            // No shadow on a material: it would lie on the glass as a dark smudge.
            .when(!(compact && self.glass), |el| el.shadow_md())
            .children(slash_hint)
            .when_some(btw_error, |el, reason| {
                el.child(div().px_1().text_xs().text_color(p.muted).child(reason))
            })
            .when_some(self.composer.attach_error.clone(), |el, err| {
                el.child(
                    h_flex()
                        .gap_1p5()
                        .px_1()
                        .pt_1()
                        .text_xs()
                        .text_color(p.danger)
                        .child(kit::icon(IconName::CircleAlert, 13., p.danger))
                        .child(div().flex_1().child(err))
                        .child(
                            kit::icon_button("s-dismiss-attach", IconName::X, "Dismiss")
                                .xsmall()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.composer.attach_error = None;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .map(|el| {
                if compact {
                    el.child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(plus)
                            .child(input)
                            .children(mode_name)
                            .children(mcp_button)
                            .child(actions),
                    )
                    .children(attachments)
                } else {
                    let row_left = Rc::new(Cell::new(px(0.)));
                    let left = row_left.clone();
                    el.child(input).children(attachments).child(
                        h_flex()
                            // First, so that the room after it is measured
                            // against this row.
                            .on_prepaint(move |bounds, _, _| left.set(bounds.left()))
                            // Little room: the send button goes below.
                            .flex_wrap()
                            .gap_2()
                            .pt_2()
                            .border_t_1()
                            .border_color(p.border.opacity(0.6))
                            .child(plus)
                            .children(model_button)
                            .children(options)
                            .children(mcp_button)
                            .child(
                                h_flex()
                                    .flex_1()
                                    .child(self.toolbar_room(row_left, cx))
                                    .child(div().flex_none().child(actions)),
                            ),
                    )
                }
            })
    }

    /// The free room of the toolbar, which decides whether the MCP servers
    /// button says "Waiting for you" or only shows its dot. None is left once
    /// the send button is on a line of its own, which starts at `row_left`.
    fn toolbar_room(&self, row_left: Rc<Cell<Pixels>>, cx: &mut Context<Self>) -> impl IntoElement {
        let held = self
            .key(cx)
            .is_some_and(|key| self.store.read(cx).mcp_held(&key).is_some());
        let shown = self.composer.waiting_words && held;
        let this = cx.entity().downgrade();
        div().flex_1().on_prepaint(move |bounds, window, cx| {
            let wrapped = bounds.left() <= row_left.get();
            let room = if wrapped { px(0.) } else { bounds.size.width };
            let fits = if shown {
                room > px(0.)
            } else {
                room >= mcp_composer::WAITING_WORDS.to_pixels(window.rem_size())
            };
            let _ = this.update(cx, |this, cx| {
                if this.composer.waiting_words != fits {
                    this.composer.waiting_words = fits;
                    cx.notify();
                }
            });
        })
    }

    /// The Options button with its panel, for the comfortable composer.
    fn options_control(
        &self,
        mode: Option<&SelectOption>,
        pending: &HashSet<String>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let options_button = toolbar_button("s-options", p)
            .child(kit::icon(IconName::Settings2, 14., p.muted))
            .child("Options")
            .child(kit::icon(IconName::ChevronDown, 13., p.dim))
            .on_click(cx.listener(|this, ev: &ClickEvent, window, cx| {
                if this.dismissed.closed_by("session-options", ev) {
                    return;
                }
                this.composer.options_open = !this.composer.options_open;
                if !this.composer.options_open {
                    this.restore_focus(window, cx);
                }
                cx.notify();
            }));
        let options_button: AnyElement =
            match mode.as_ref().filter(|m| !m.current_label().is_empty()) {
                Some(m) => {
                    let tone = mode_tone(m.choices.iter().map(|(v, _)| v.as_str()), &m.current, p);
                    badged_tone(options_button, &m.current_label(), tone, p, cx).into_any_element()
                }
                None => options_button.into_any_element(),
            };
        div()
            // Findable by a film scene or a test (inert in a release build): a click on
            // the wrapper lands on the button.
            .id("composer-options-wrap")
            .test_support()
            .debug_selector(|| "composer-options".into())
            .relative()
            .child(options_button)
            .when(self.composer.options_open, |el| {
                let panel = self.session_options_panel(mode, pending, p, cx);
                // Above the button, moved left where the window ends.
                el.child(
                    div()
                        .absolute()
                        .bottom(kit::rpx(40.))
                        .left_0()
                        .child(kit::hung(panel, Anchor::BottomLeft)),
                )
            })
            .into_any_element()
    }

    /// The send button while the agent works and there is a draft: one
    /// primary control in two parts, the selected delivery (Steer by
    /// default, or Queue) and a chevron that opens the delivery menu. The
    /// menu marks the selection and only changes it; nothing is sent.
    /// While Alt (Option) is held (`alt`), the main part shows and does the
    /// other delivery, at the same width; on release it is back.
    fn split_send(&self, (blocked, alt): (bool, bool), p: &Palette, cx: &mut Context<Self>) -> Div {
        use crate::store::prefs::key_hint;
        use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
        let selected = self.delivery(cx);
        let queue = selected == Delivery::Queue;
        let shown = if alt { alternate(selected) } else { selected };
        let mac = cx.platform_info().is_mac();
        let shortcut = self.send_shortcut(cx);
        let (send_keys, alt_keys) = (
            key_hint(&shortcut.keys(mac)),
            key_hint(&shortcut.alternate_keys(mac)),
        );
        let (label, icon, what) = if shown == Delivery::Queue {
            ("Queue", IconName::Plus, "send after the current turn")
        } else {
            ("Steer", IconName::Navigation, "send into the running turn")
        };
        let keys = if alt { &alt_keys } else { &send_keys };
        let main = kit::button("send-turn")
            .primary()
            .icon(icon)
            .label(label)
            // One width for both labels: holding Alt moves nothing.
            .w(kit::rpx(88.))
            .rounded_r_none()
            .tooltip(format!("{label}: {what} ({keys})"))
            .accessibility_label(format!("{label}: {what}"))
            .debug_selector(|| "send-turn".into())
            .inactive(blocked)
            .on_click(cx.listener(|this, ev: &ClickEvent, window, cx| {
                // Alt with the click: the other delivery, once.
                let delivery = ev.modifiers().alt.then(|| alternate(this.delivery(cx)));
                this.send_session_prompt_as(delivery, window, cx);
            }));
        let pane = cx.entity().downgrade();
        let menu = kit::button("send-delivery")
            .primary()
            .icon(IconName::ChevronDown)
            .w(kit::rpx(24.))
            .rounded_l_none()
            .tooltip("Choose how to send while the agent works")
            .accessibility_label("Choose how to send while the agent works")
            .debug_selector(|| "send-delivery".into())
            .inactive(blocked)
            .dropdown_menu_with_anchor(Anchor::BottomRight, move |menu, _, _| {
                let choice = |name: &'static str, delivery: Delivery, detail: &'static str| {
                    let pane = pane.clone();
                    PopupMenuItem::new(format!("{name} — {detail}"))
                        .checked((delivery == Delivery::Queue) == queue)
                        .on_click(move |_, window, cx| {
                            let _ =
                                pane.update(cx, |this, cx| this.set_delivery(delivery, window, cx));
                        })
                };
                menu.item(choice("Steer", Delivery::Steer, "into the running turn"))
                    .item(choice("Queue", Delivery::Queue, "after the current turn"))
                    .separator()
                    .label(format!(
                        "{send_keys} sends the choice · {alt_keys} the other, once"
                    ))
            });
        h_flex()
            .debug_selector(|| "composer-split".into())
            .flex_none()
            // Names what the main part does now, for tests and films.
            .child(
                div()
                    .debug_selector(move || format!("send-turn-{}", label.to_lowercase()))
                    .child(main),
            )
            // A hairline between the halves, in the button's ink.
            .child(
                div()
                    .w(px(1.))
                    .h(kit::rpx(32.))
                    .bg(p.on_accent.opacity(0.3)),
            )
            .child(menu)
    }

    /// Stop / send (steer / queue while a run is active) at the composer's end.
    /// `alt`: Alt (Option) is held in the active window, so the split shows
    /// the other delivery.
    fn btw_actions(&self, running: bool, cx: &mut Context<Self>) -> AnyElement {
        let stop = div()
            .id("btw-main-stop")
            .debug_selector(|| "btw-main-stop".into())
            .test_support()
            .child(
                kit::button("stop-turn")
                    .ghost()
                    .icon(IconName::Square)
                    .tooltip("Stop agent")
                    .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
            );
        let send = div()
            .id("composer-send")
            .debug_selector(|| "composer-send".into())
            .test_support()
            .child(
                kit::button("send-turn")
                    .primary()
                    .icon(IconName::SendHorizontal)
                    .tooltip("Send /btw question")
                    .on_click(
                        cx.listener(|this, _, window, cx| this.send_session_prompt(window, cx)),
                    ),
            );
        h_flex()
            .gap_1p5()
            .when(running, |el| el.child(stop))
            .child(send)
            .into_any_element()
    }

    fn composer_actions(
        &self,
        (running, control, has_draft): (bool, bool, bool),
        (blocked, alt): (bool, bool),
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let stop = kit::button("stop-turn")
            .ghost()
            .icon(IconName::Square)
            .tooltip("Stop agent")
            .on_click(cx.listener(|this, _, _, cx| this.cancel(cx)));
        // Whichever it is, it is one box at the composer's end.
        let actions = if running && (!control || !has_draft) {
            kit::button("stop-primary")
                .debug_selector(|| "stop-primary".into())
                .primary()
                .icon(IconName::Square)
                .tooltip("Stop agent")
                .on_click(cx.listener(|this, _, _, cx| this.cancel(cx)))
                .into_any_element()
        } else if running && control {
            h_flex()
                .gap_1p5()
                .child(stop)
                .child(self.split_send((blocked, alt), p, cx))
                .into_any_element()
        } else {
            kit::button("send-turn")
                .primary()
                .icon(IconName::SendHorizontal)
                .tooltip("Send reply")
                .inactive(blocked || !has_draft)
                .on_click(cx.listener(|this, _, window, cx| this.send_session_prompt(window, cx)))
                .into_any_element()
        };
        div()
            .id("composer-send")
            .debug_selector(|| "composer-send".into())
            .test_support()
            .child(actions)
            .into_any_element()
    }
}
