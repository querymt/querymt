use super::*;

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
    let (value, exact) = match active {
        Some(a) => (
            a.count
                .map_or("Not reported".to_string(), usage::format_exact),
            true,
        ),
        None => (usage::format_tokens(chart.total), false),
    };
    let label = match active {
        Some(a) => a.key.short().to_string(),
        None if chart.complete => chart.label.to_string(),
        None => format!("Reported {}", chart.label.to_lowercase()),
    };
    let caption = match active {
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
                .rounded(px(6.))
                .cursor_pointer()
                .text_xs()
                .text_color(if on { p.text } else { p.muted })
                .when(on, |el| el.bg(hover))
                .hover(move |s| s.bg(hover))
                .child(div().size(px(7.)).rounded_full().bg(color))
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
                .size(px(SIZE))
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
                                .child(value),
                        )
                        .child(
                            div()
                                .text_size(kit::rpx(11.))
                                .text_color(p.muted)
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
        if view.running() {
            let queues = command.is_none_or(|c| CommandTraits::of(c).accepts_queue);
            if !open.can_control_run() || !queues {
                return Err(Blocked::TurnRunning);
            }
        }
        Ok(())
    }

    pub(crate) fn send_session_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.composer.prompt.read(cx).value().trim().to_string();
        if text.is_empty() && self.composer.attachments.is_empty() {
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
        let attachments = std::mem::take(&mut self.composer.attachments);
        self.composer.attach_error = None;
        let delivery = self.composer.delivery;
        self.store.update(cx, |s, cx| {
            s.send_prompt(&session, text, attachments, delivery, cx)
        });
        self.composer
            .prompt
            .update(cx, |s, cx| s.set_value(SharedString::default(), window, cx));
        self.transcript.list.set_follow_mode(FollowMode::Tail);
        self.transcript.list.scroll_to_end();
    }

    fn session_options_panel(
        &self,
        mode: Option<&SelectOption>,
        control: bool,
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
        let delivery = self.composer.delivery;
        v_flex()
            .id("session-options-panel")
            .absolute()
            .bottom(px(40.))
            .left_0()
            .w(px(340.))
            .p_3()
            .gap_2()
            .rounded(px(12.))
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
            .when(control, |el| {
                el.child(div().pt_1().child(kit::divider(p)))
                    .child(section("Message delivery"))
                    .child(
                        kit::segment_bar(p)
                            .child(
                                kit::segment("dl-steer", delivery == Delivery::Steer, p)
                                    .flex_1()
                                    .icon(IconName::Navigation)
                                    .label("Steer")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.composer.delivery = Delivery::Steer;
                                        this.restore_focus(window, cx);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                kit::segment("dl-queue", delivery == Delivery::Queue, p)
                                    .flex_1()
                                    .icon(IconName::Plus)
                                    .label("Queue")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.composer.delivery = Delivery::Queue;
                                        this.restore_focus(window, cx);
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(div().text_xs().text_color(p.muted).child(
                        if delivery == Delivery::Queue {
                            "Queued messages are delivered after the current turn finishes."
                        } else {
                            "Steering interrupts the current turn with your message."
                        },
                    ))
            })
            .children(self.delegate_option_row(p, cx).map(|row| {
                v_flex()
                    .gap_2()
                    .child(div().pt_1().child(kit::divider(p)))
                    .child(row)
            }))
            .when(
                mode.is_none() && !control && self.delegate_option_row(p, cx).is_none(),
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
        let has_text = !self.composer.prompt.read(cx).value().trim().is_empty();
        let has_draft = has_text || !self.composer.attachments.is_empty();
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
        let options =
            (!compact).then(|| self.options_control(mode.as_ref(), control, &pending, p, cx));

        // The session's MCP servers: a toolbar button, and a line only
        // while a change needs an answer.
        let mcp_button = mcp_composer::servers_button(self, "s-mcp", p, cx);
        let mcp_notice = mcp_composer::notice_row(self, p, cx).map(|s| s.pt_1p5());
        let attachments = preview::attachment_strip(self, p, cx).map(|s| s.pt_1p5());

        // Right side: stop / send, like the desktop composer.
        let actions = self.composer_actions(running, control, has_draft, blocked, cx);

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
            .when(!compact, |el| el.min_h(px(64.)))
            .when(compact, |el| el.flex_1().min_w_0())
            .capture_action(cx.listener(|this, a: &Enter, window, cx| {
                // A compact composer always sends on Enter and breaks the
                // line on Shift+Enter, whatever the main window's setting.
                let send = if this.density.is_compact() {
                    crate::store::prefs::SendShortcut::Enter
                } else {
                    this.store.read(cx).prefs().send_shortcut
                };
                if this.density.is_compact() && a.secondary {
                    // Cmd/Ctrl+Enter hands the session to the main window.
                    cx.stop_propagation();
                    cx.emit(SessionPaneEvent::OpenInMain);
                } else if send.submits(a.shift, a.secondary) {
                    cx.stop_propagation();
                    this.send_session_prompt(window, cx);
                }
            }))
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
            .child(
                Textarea::new(&self.composer.prompt)
                    .appearance(false)
                    .on_paste(start::paste_handler(cx)),
            );

        // The HUD's composer floats: a pill of faint white over the glass
        // (the pane's own surface where there is none), lit along its top
        // edge by a 1 px highlight instead of a border.
        // The compact pill is one row: as much room above it as below, so
        // its buttons, input and mode share the pill's centre line. The main
        // window's composer keeps less above its input than below its toolbar.
        v_flex()
            .relative()
            .w_full()
            .when(compact, |el| el.py(px(6.)))
            .when(!compact, |el| el.pt_1().pb_2())
            .px_2()
            .gap_1p5()
            .rounded(px(self.density.composer_radius()))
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
                        .left(px(14.))
                        .right(px(14.))
                        .h(px(1.))
                        // A bevel: a light edge on the pill, faint on dark glass
                        // and bright on light glass, where the pill is a grey.
                        .bg(white().opacity(if p.dark { 0.22 } else { 0.85 })),
                )
            })
            // No shadow on a material: it would lie on the glass as a dark smudge.
            .when(!(compact && self.glass), |el| el.shadow_md())
            .children(slash_hint)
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
                    .children(mcp_notice)
                    .children(attachments)
                } else {
                    el.child(input)
                        .children(attachments)
                        .children(mcp_notice)
                        .child(
                            h_flex()
                                .gap_2()
                                .pt_2()
                                .border_t_1()
                                .border_color(p.border.opacity(0.6))
                                .child(plus)
                                .children(model_button)
                                .children(options)
                                .children(mcp_button)
                                .child(div().flex_1())
                                .child(actions),
                        )
                }
            })
    }

    /// The Options button with its panel, for the comfortable composer.
    fn options_control(
        &self,
        mode: Option<&SelectOption>,
        control: bool,
        pending: &HashSet<String>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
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
                    badged_tone(options_button, &m.current_label(), tone, p).into_any_element()
                }
                None => options_button.into_any_element(),
            };
        div()
            .debug_selector(|| "composer-options".into())
            .relative()
            .child(options_button)
            .when(self.composer.options_open, |el| {
                el.child(
                    deferred(self.session_options_panel(mode, control, pending, p, cx))
                        .with_priority(1),
                )
            })
    }

    /// Stop / send (steer / queue while a run is active) at the composer's end.
    fn composer_actions(
        &self,
        running: bool,
        control: bool,
        has_draft: bool,
        blocked: bool,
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
                .primary()
                .icon(IconName::Square)
                .tooltip("Stop agent")
                .on_click(cx.listener(|this, _, _, cx| this.cancel(cx)))
                .into_any_element()
        } else if running && control {
            let queue = self.composer.delivery == Delivery::Queue;
            h_flex()
                .gap_1p5()
                .child(stop)
                .child(
                    kit::button("send-turn")
                        .primary()
                        .icon(if queue {
                            IconName::Plus
                        } else {
                            IconName::Navigation
                        })
                        .label(if queue { "Queue" } else { "Steer" })
                        .inactive(blocked)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.send_session_prompt(window, cx)),
                        ),
                )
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
            .debug_selector(|| "composer-send".into())
            .child(actions)
            .into_any_element()
    }
}
