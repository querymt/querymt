use super::*;

/// What the agent is doing right now, for the activity bar.
pub(super) fn activity(
    view: &SessionView,
    inventory: Option<&crate::store::mcp_tools::ToolInventory>,
) -> (String, Option<String>) {
    // The runtime only knows the turn is busy; the compaction knows why.
    if view.active_compaction().is_some() {
        return (COMPACTING_LABEL.into(), None);
    }
    match view.items.last().map(|i| &i.kind) {
        Some(ItemKind::Work(entries)) => match entries.last() {
            Some(WorkEntry::Tool(call)) if call.running() => {
                let more = entries
                    .iter()
                    .filter(|e| matches!(e, WorkEntry::Tool(c) if c.running()))
                    .count();
                let preview = tools::tool_progress(call, inventory)
                    .map(compact)
                    .unwrap_or_else(|| compact(&tool_preview(call, &view.cwd)));
                let title = if more > 1 {
                    format!("{} (+{} active)", tool_label(call), more - 1)
                } else {
                    tool_label(call)
                };
                (title, (!preview.is_empty()).then_some(preview))
            }
            Some(WorkEntry::Thought(_)) => ("Thinking…".into(), None),
            _ => ("Working…".into(), None),
        },
        Some(ItemKind::Agent { .. }) => ("Responding…".into(), None),
        Some(ItemKind::User { local: true, .. }) => ("Sending prompt…".into(), None),
        Some(ItemKind::Command {
            name,
            state: CommandState::Running,
            ..
        }) => (format!("Running /{name}…"), None),
        _ => ("Working…".into(), None),
    }
}

/// What a conversation runs with, as the quick panel's header shows it
/// (design D20).
#[cfg_attr(
    target_family = "wasm",
    allow(dead_code, reason = "used by the desktop-only quick panel")
)]
pub(crate) struct RunLabels {
    /// The model's name.
    pub model: String,
    /// A model change is in flight.
    pub model_pending: bool,
    /// The agent lists models to choose from.
    pub can_pick_model: bool,
    /// The reasoning effort's name; `None` when the agent offers none.
    pub effort: Option<String>,
    /// The names of every effort the agent offers, so the effort's box can
    /// be as wide as the widest and changing it moves nothing.
    pub efforts: Vec<String>,
    /// An effort change is in flight.
    pub effort_pending: bool,
}

/// One line of the details panel: what it is, and its value on the right.
fn details_row(
    id: &'static str,
    label: &'static str,
    value: AnyElement,
    p: &Palette,
) -> Stateful<Div> {
    h_flex()
        .id(id)
        .gap_3()
        .py_0p5()
        .text_xs()
        .child(div().flex_none().text_color(p.muted).child(label))
        .child(h_flex().flex_1().min_w_0().justify_end().child(value))
}

impl SessionPane {
    /// Above the composer: the owner of a remote session did not answer on
    /// open, so the transcript is the last saved copy. The composer stays
    /// usable (the agent connects on demand); `Reconnect` attaches now.
    pub(super) fn reconnect_notice(
        &self,
        view: &SessionView,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let link = view.remote_link.as_ref()?;
        link.detached.as_ref()?;
        let node = link.node_name().to_owned();
        let text = detached_notice_text(link)?;
        let session = self.session.as_ref()?.read(cx);
        let (can_reconnect, busy) = (session.can_reconnect(), session.reconnecting());
        Some(
            h_flex()
                .id("session-detached")
                .debug_selector(|| "session-detached".into())
                .w_full()
                .gap_2()
                .px_4()
                .py_2()
                .rounded(kit::rpx(14.))
                .bg(p.surface)
                .border_1()
                .border_color(p.border)
                .text_sm()
                .text_color(p.muted)
                .items_center()
                .child(kit::icon(IconName::WifiOff, 14., p.muted))
                .child(div().flex_1().min_w_0().child(text))
                .when(can_reconnect, |row| {
                    row.child(
                        kit::button("session-reconnect")
                            .ghost()
                            .small()
                            .label("Reconnect")
                            .accessibility_label(format!("Reconnect to {node}"))
                            .loading(busy)
                            .on_click(cx.listener(|this, _, _, cx| this.reconnect(cx))),
                    )
                })
                .into_any_element(),
        )
    }

    /// `Reconnect`: attach the detached remote session now.
    pub(super) fn reconnect(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = &self.session {
            session.update(cx, |open, cx| open.reconnect(ReconnectOrigin::Manual, cx));
        }
    }

    /// Above the composer: MCP servers this session left out, with sign-in
    /// (desktop `session-mcp-auth-notice`). Hidden for read-only sessions.
    pub(super) fn mcp_notice(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (agent, cwd, oauth, skipped, skey) = {
            let store = self.store.read(cx);
            let view = self.view(cx).filter(|v| v.access.is_none())?;
            let (agent, cwd) = (view.agent_id.clone(), view.cwd.clone());
            let skey = SessionKey::new(&view.agent_id, &view.session_id);
            // A server of the composer's MCP row says its own state there,
            // unless signing in can help: the chips have no sign-in, so that
            // notice stays.
            let chips = store.mcp_chips(&skey);
            let chipped: Vec<&str> = chips.iter().map(|c| c.name.as_str()).collect();
            // Servers this app attached (a connector, D13): after signing in,
            // sending the list again brings them in; no new session needed.
            let ours: Vec<&str> = chips
                .iter()
                .filter(|c| c.id.is_some())
                .map(|c| c.name.as_str())
                .collect();
            let skipped: Vec<_> = store
                .skipped_mcp(&skey)
                .into_iter()
                .filter(|s| s.offers_sign_in() || !chipped.contains(&s.server.as_str()))
                .map(|s| {
                    let signed_in = store.mcp_signed_in(&agent, &s.provider);
                    let busy = store.is_pending(&agent, &format!("oauth:{}", s.provider));
                    let attached = ours.contains(&s.server.as_str());
                    (s, signed_in, busy, attached)
                })
                .collect();
            let oauth = store
                .runtime(&agent)
                .and_then(|rt| rt.auth_state.oauth.clone());
            (agent, cwd, oauth, skipped, skey)
        };
        if skipped.is_empty() {
            return None;
        }
        let rows: Vec<AnyElement> = skipped
            .iter()
            .map(|(server, signed_in, busy, attached)| {
                let (signed_in, busy, attached) = (*signed_in, *busy, *attached);
                let key: SharedString = server.server.clone().into();
                let signing = oauth.as_ref().filter(|f| f.provider == server.provider);
                let text = if signed_in && attached {
                    format!("Signed in to \"{}\".", server.server)
                } else if signed_in {
                    format!(
                        "Signed in to \"{}\". Start a new session to use its tools.",
                        server.server
                    )
                } else {
                    server.describe()
                };
                let tone = if server.error.is_some() {
                    p.warn
                } else {
                    p.accent
                };
                let actions = h_flex()
                    .flex_none()
                    .gap_1p5()
                    .when(signed_in && attached, |el| {
                        let skey = skey.clone();
                        let selector = format!("mcp-notice-use-{}", server.server);
                        el.child(
                            accent_btn(kit::keyed("mcp-notice-use", key.clone()), true, true, p)
                                .debug_selector(move || selector)
                                .child("Use in this session")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let store = this.store.clone();
                                    let selection = store.read(cx).mcp_selection(&skey);
                                    mcp_servers::request_selection(
                                        store,
                                        skey.clone(),
                                        selection,
                                        true,
                                        window,
                                        cx,
                                    );
                                })),
                        )
                    })
                    .when(signed_in && !attached, |el| {
                        let (agent, cwd) = (agent.clone(), cwd.clone());
                        el.child(
                            accent_btn(kit::keyed("mcp-notice-new", key.clone()), true, true, p)
                                .child("New session")
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.emit(SessionPaneEvent::NewSessionIn {
                                        cwd: cwd.clone(),
                                        agent: agent.clone(),
                                    })
                                })),
                        )
                    })
                    .when(!signed_in && server.offers_sign_in(), |el| {
                        let enabled = signing.is_none() && oauth.is_none() && !busy;
                        let (agent, provider) = (agent.clone(), server.provider.clone());
                        let selector = format!("mcp-notice-signin-{}", server.server);
                        el.child(
                            flat_btn(
                                kit::keyed("mcp-notice-signin", key.clone()),
                                enabled,
                                true,
                                p,
                            )
                            .debug_selector(move || selector)
                            .child(kit::icon(IconName::LogIn, 14., p.text))
                            .child(if server.error.is_some() {
                                "Retry sign-in"
                            } else {
                                "Sign in"
                            })
                            .when(enabled, |el| {
                                el.on_click(cx.listener(move |this, _, _, cx| {
                                    this.store
                                        .update(cx, |s, cx| s.start_oauth(&agent, &provider, cx))
                                }))
                            }),
                        )
                        .when(server.error.is_some(), |el| {
                            el.child(
                                flat_btn(
                                    kit::keyed("mcp-notice-settings", key.clone()),
                                    true,
                                    true,
                                    p,
                                )
                                .child("Settings")
                                .on_click(cx.listener(
                                    |_, _, _, cx| cx.emit(SessionPaneEvent::ConnectorSettings),
                                )),
                            )
                        })
                    })
                    .child({
                        let name = server.server.clone();
                        let skey = skey.clone();
                        kit::icon_button(
                            kit::keyed("mcp-notice-dismiss", key.clone()),
                            IconName::X,
                            "Dismiss",
                        )
                        .xsmall()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.store
                                .update(cx, |s, cx| s.dismiss_skipped_mcp(&skey, &name, cx))
                        }))
                    });
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2p5()
                            .child(kit::icon(
                                if signed_in {
                                    IconName::CircleCheck
                                } else {
                                    IconName::Plug
                                },
                                15.,
                                if signed_in { p.success } else { tone },
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_sm()
                                    .text_color(p.text)
                                    .child(text),
                            )
                            .child(actions),
                    )
                    .children(signing.map(|flow| {
                        oauth_flow_box(
                            &self.store,
                            &self.composer.oauth_code,
                            &agent,
                            flow,
                            key.clone(),
                            p,
                        )
                    }))
                    .into_any_element()
            })
            .collect();
        Some(
            v_flex()
                .id("mcp-notice")
                .debug_selector(|| "mcp-notice".into())
                .w_full()
                .gap_2()
                .px_3()
                .py_2p5()
                .rounded(kit::rpx(12.))
                .bg(kit::overlay_fill(p))
                .border_1()
                .border_color(p.border)
                .children(rows)
                .into_any_element(),
        )
    }

    /// "Configure · N" of Session options, when the session has delegates.
    pub(super) fn delegate_option_row(&self, p: &Palette, cx: &mut Context<Self>) -> Option<Div> {
        let store = self.store.read(cx);
        let skey = self.key(cx)?;
        if !store.supports_delegate_routing(skey.agent.as_str()) {
            return None;
        }
        let state = store.delegate_state(&skey).cloned().unwrap_or_default();
        if !state.has_routes() {
            return None;
        }
        let count = state.routes.as_ref().map_or(0, |r| r.assignments.len());
        Some(
            h_flex()
                .gap_2()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_sm().font_medium().child("Delegate routing"))
                        .child(
                            div()
                                .text_xs()
                                .text_color(p.muted)
                                .child("Model per delegate."),
                        ),
                )
                .child(
                    kit::flat_btn("open-delegates", !state.loading, true, p)
                        .test_support()
                        .child(if state.loading {
                            kit::spinner("delegates-row-spin", 13., p.muted).into_any_element()
                        } else {
                            kit::icon(IconName::Waypoints, 14., p.text).into_any_element()
                        })
                        .child(if state.error.is_some() {
                            "Retry".to_string()
                        } else if count > 0 {
                            format!("Configure · {count}")
                        } else {
                            "Configure".to_string()
                        })
                        .when(!state.loading, |el| {
                            el.on_click(
                                cx.listener(|_, _, _, cx| cx.emit(SessionPaneEvent::Delegates)),
                            )
                        }),
                ),
        )
    }

    /// The composer's model pill: the chosen model (with the mesh icon when
    /// another machine serves it), the reasoning badge, and the picker on click.
    pub(super) fn model_picker_button(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let store = self.store.read(cx);
        let view = self.view(cx);
        let has_models = view.is_some_and(|v| !store.models(&v.agent_id).is_empty());
        let model = view.and_then(|v| store.session_model(v)).cloned();
        let label = model
            .as_ref()
            .map(|m| m.label.clone())
            .or_else(|| view.and_then(|v| v.model_label()))
            .unwrap_or_else(|| {
                if has_models {
                    "Choose model"
                } else {
                    "Model unknown"
                }
                .into()
            });
        let reasoning = view
            .and_then(|v| v.reasoning_option())
            .map(|r| (r.current_label(), r.current))
            .filter(|(label, _)| !label.is_empty());
        // Busy while a model change, or a mode change (whose model follows),
        // is unconfirmed.
        let pending = view
            .is_some_and(|v| v.pending_options.contains("model") || store.mode_change_pending(v));
        let agent = view.map(|v| v.agent_id.to_string());
        let direct_payer = view
            .and_then(|v| store.session_summary(&v.agent_id, &v.session_id))
            .is_some_and(|s| s.remote.is_none());
        let usage =
            start::model_usage_dot(store, agent.as_deref(), model.as_ref(), direct_payer, p);
        let tip = model
            .clone()
            .map(|m| start::model_tooltip(self.store.clone(), agent.clone(), m, direct_payer));
        if let Some(v) = view
            && let Some(m) = model.as_ref().filter(|m| m.node_id.is_some())
            && direct_payer
        {
            let (store, agent, model) = (self.store.clone(), v.agent_id.clone(), m.clone());
            cx.defer(move |cx| store.update(cx, |s, cx| s.load_remote_usage(&agent, &[model], cx)));
        }
        let unused = agent.as_deref().and_then(|agent| {
            crate::ui::model_picker::effort_unused(&self.store, agent, model.as_ref(), cx)
        });
        let button =
            start::model_toolbar_button("s-model", label, model.as_ref(), pending, usage, p)
                .test_support()
                .when_some(tip, |el, tip| el.tooltip(tip))
                .when(has_models && !pending, |el| {
                    el.on_click(cx.listener(|_, _, _, cx| cx.emit(SessionPaneEvent::ModelPicker)))
                });
        match reasoning {
            Some((text, level)) => {
                let color = match unused {
                    Some(_) => p.dim,
                    None => start::reasoning_color(&level, p),
                };
                badged_tone(button, &text, color, p, cx).into_any_element()
            }
            None => button.into_any_element(),
        }
    }

    /// What the session shown runs with, as text for the quick panel's header
    /// (design D20): the model's name and, when the agent offers a reasoning
    /// option, the effort's name. `None` without a session.
    #[cfg_attr(
        target_family = "wasm",
        allow(dead_code, reason = "used by the desktop-only quick panel")
    )]
    pub(crate) fn run_labels(&self, cx: &App) -> Option<RunLabels> {
        let store = self.store.read(cx);
        let view = self.view(cx)?;
        let model = store
            .session_model(view)
            .map(|m| m.label.clone())
            .or_else(|| view.model_label())
            .unwrap_or_else(|| "Model".into());
        let reasoning = view.reasoning_option().filter(|o| !o.choices.is_empty());
        let effort = reasoning
            .as_ref()
            .map(|o| (o.current_label(), view.pending_options.contains(&o.id)))
            .filter(|(label, _)| !label.is_empty());
        let efforts = reasoning
            .map(|o| o.choices.into_iter().map(|(_, label)| label).collect())
            .unwrap_or_default();
        Some(RunLabels {
            model,
            model_pending: view.pending_options.contains("model")
                || store.mode_change_pending(view),
            can_pick_model: !store.models(&view.agent_id).is_empty(),
            effort: effort.as_ref().map(|(label, _)| label.clone()),
            efforts,
            effort_pending: effort.is_some_and(|(_, pending)| pending),
        })
    }

    /// The agent mode of the compact composer, as its name in text: a box as
    /// wide as the widest of the agent's mode names (the other names are laid
    /// out at no height beside the shown one), so changing the mode moves
    /// nothing. Click moves to the next mode, Shift+click to the previous one,
    /// like Tab and Shift+Tab. Dimmed and inert while a change is pending.
    pub(super) fn mode_name(
        &self,
        option: &SelectOption,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = if option.id.is_empty() {
            "mode"
        } else {
            option.id.as_str()
        };
        let pending = self
            .view(cx)
            .is_some_and(|v| v.pending_options.contains(key));
        let label = option.current_label();
        let tip = format!("Agent mode: {label}");
        let selector = format!("composer-mode:{label}");
        let (chip, text) = (p.chip, p.text);
        let others = option
            .choices
            .iter()
            .filter(|(v, _)| *v != option.current)
            .map(|(_, name)| div().h_0().overflow_hidden().child(name.clone()))
            .collect::<Vec<_>>();
        h_flex()
            .id("s-mode")
            .debug_selector(|| "composer-mode".into())
            .flex_none()
            .h(kit::rpx(24.))
            .px_2()
            .items_center()
            .rounded(kit::rpx(Density::HUD_CONTROL_RADIUS))
            .text_xs()
            .text_color(p.muted)
            .cursor_pointer()
            .when(pending, |el| el.opacity(0.6))
            .hover(move |s| s.bg(chip).text_color(text))
            .child(
                v_flex()
                    .child(
                        div()
                            .whitespace_nowrap()
                            .debug_selector(move || selector)
                            .child(label),
                    )
                    .children(others.into_iter().map(|d| d.whitespace_nowrap())),
            )
            .tooltip(move |window, cx| kit::tip_with_stroke(tip.clone(), "tab").build(window, cx))
            .when(!pending, |el| {
                el.on_click(cx.listener(|this, _, window, cx| {
                    this.cycle_session_mode(window.modifiers().shift, cx)
                }))
            })
            .into_any_element()
    }

    /// The centred title group: back, status dot, workspace, title, session ID.
    fn title_group(
        &self,
        view: &SessionView,
        title: String,
        (status_label, status_color): (&'static str, Hsla),
        running: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let back = kit::title_icon_button(
            "session-back",
            IconName::ArrowLeft,
            if !self.back.is_empty() {
                "Back to parent session"
            } else {
                "Back to sessions"
            },
            p,
        )
        .on_click(cx.listener(|this, _, _, cx| this.go_back(cx)));
        // Copy feedback follows the desktop's copy chips: for 1.2s the chip shows
        // an accent check + "copied" over itself and the tooltip says "Copied".
        let copied = |key: &str| self.items.copied.as_deref() == Some(key);
        // Workspace prefix: dim text, click copies the full path (shown on hover).
        let workspace = {
            let (path, hover_bg, hover_fg) = (view.cwd.clone(), p.card, p.text);
            let done = copied(COPIED_TITLE_PATH);
            let tip = (!done).then(|| path.clone());
            let dim = p.dim;
            div()
                .id("title-workspace")
                // Occludes the title bar's drag area (see `kit::title_chip`).
                .occlude()
                .relative()
                // Shrinks with the title (down to a few letters) on narrow windows.
                .flex_shrink(1.)
                .min_w(kit::rpx(28.))
                .max_w(kit::rpx(180.))
                .px_1()
                .rounded(kit::rpx(4.))
                .cursor_pointer()
                .text_sm()
                .text_color(p.dim)
                .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
                .child(div().truncate().child(workspace_name(&view.cwd)))
                .when(done, |el| el.child(copied_badge(p)))
                .tooltip(move |window, cx| {
                    copy_tooltip(tip.clone(), "Click to copy path", dim, None).build(window, cx)
                })
                .on_mouse_down(MouseButton::Left, kit::claim_press)
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(path.clone()));
                    this.flash_copied(COPIED_TITLE_PATH.into(), cx);
                }))
        };
        // The machine of a session on another one. Dim like the workspace; a
        // long name gives up its room before the title does, but its start
        // stays readable.
        let machine = self.remote_machine(view, cx).map(|(name, _)| {
            let tip = format!("Runs on {name}");
            let short = name.chars().count() <= 8;
            div()
                .id("title-machine")
                .debug_selector(|| "title-machine".into())
                .map(|el| match short {
                    true => el.flex_none(),
                    false => el
                        .flex_shrink(1000.)
                        .min_w(kit::rpx(72.))
                        .max_w(kit::rpx(180.)),
                })
                .text_sm()
                .text_color(p.dim)
                .truncate()
                .child(format!("· {name}"))
                .tooltip(move |window, cx| kit::wrap_tip(tip.clone()).build(window, cx))
        });
        let placed = machine.is_some() || !view.cwd.is_empty();
        // Session ID: a small dim icon after the title; hover shows the ID, click
        // copies it and swaps the icon for an accent check.
        let id_button = {
            let sid = view.session_id.clone();
            let done = copied(COPIED_TITLE_ID);
            let tip = (!done).then(|| sid.clone());
            let dim = p.dim;
            kit::title_chip("title-session-id", p)
                .child(if done {
                    kit::icon(IconName::Check, kit::TITLE_ICON, p.accent)
                } else {
                    kit::icon(
                        IconName::FingerprintPattern,
                        kit::TITLE_ICON,
                        p.dim.opacity(0.8),
                    )
                })
                .tooltip(move |window, cx| {
                    let mono = Some(kit::mono_family(cx));
                    copy_tooltip(tip.clone(), "Click to copy session ID", dim, mono)
                        .build(window, cx)
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(sid.clone()));
                    this.flash_copied(COPIED_TITLE_ID.into(), cx);
                }))
        };
        h_flex()
            .gap_1p5()
            .min_w_0()
            .child(back)
            .child(
                div()
                    .id("status-dot")
                    .flex_none()
                    .tooltip(move |window, cx| kit::wrap_tip(status_label).build(window, cx))
                    .child(if running {
                        kit::spinner("hdr-running", 12., status_color).into_any_element()
                    } else {
                        kit::dot(status_color).into_any_element()
                    }),
            )
            .when(!view.cwd.is_empty(), |el| el.child(workspace))
            .children(machine)
            .when(placed, |el| {
                el.child(
                    div()
                        .flex_none()
                        .text_sm()
                        .text_color(p.dim.opacity(0.6))
                        .child("/"),
                )
            })
            .child(
                div()
                    .flex_shrink(1.)
                    .min_w(kit::rpx(24.))
                    .text_sm()
                    .font_semibold()
                    .truncate()
                    .child(title),
            )
            .children(session_titles::pending_mark(
                self.store.read(cx),
                &view.agent_id,
                &view.session_id,
                "header-title-pending",
                p.dim,
            ))
            .child(id_button)
            .into_any_element()
    }

    /// The other machine the session runs on, as its name and peer ID; `None`
    /// for a session on the agent's own machine.
    fn remote_machine(&self, view: &SessionView, cx: &App) -> Option<(String, String)> {
        let store = self.store.read(cx);
        let owner = store
            .session_summary(&view.agent_id, &view.session_id)
            .and_then(|s| s.remote.clone())
            // Not in the list: the load said who owns it.
            .or_else(|| {
                view.remote_link
                    .clone()
                    .map(|link| crate::store::RemoteOwner {
                        node_id: link.node_id,
                        label: link.node_label,
                        connected: link.detached.is_none(),
                    })
            })?;
        Some((store.machine_name(&view.agent_id, &owner), owner.node_id))
    }

    /// The machine rows of the details panel: the name, and for another
    /// machine its peer ID (click to copy).
    fn machine_details(
        &self,
        view: &SessionView,
        listed: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let (name, peer) = match self.remote_machine(view, cx) {
            Some((name, peer)) => (name, Some(peer)),
            None if !listed && (view.loading || view.error.is_some()) => ("Unknown".into(), None),
            None => {
                let store = self.store.read(cx);
                let host = store
                    .runtime(&view.agent_id)
                    .and_then(|rt| rt.mesh_state.mesh.as_ref()?.hostname.clone())
                    .filter(|host| !matches!(host.trim(), "" | "unknown"));
                let fallback = if crate::ui::workspace_select::local_fs(store, Some(&view.agent_id))
                {
                    "This machine"
                } else {
                    "The agent's machine"
                };
                (host.unwrap_or_else(|| fallback.into()), None)
            }
        };
        let tip = name.clone();
        let name = div()
            .id("details-machine")
            .debug_selector(|| "details-machine".into())
            .min_w_0()
            .truncate()
            .text_color(p.text)
            .child(name)
            .tooltip(move |window, cx| kit::wrap_tip(tip.clone()).build(window, cx))
            .into_any_element();
        let peer = peer.map(|peer| {
            let (id, copied) = ("details-peer", COPIED_DETAILS_PEER);
            self.details_copy(id, copied, "peer ID", peer, p, cx)
        });
        v_flex()
            .gap_0p5()
            .child(details_row("machine", "Machine", name, p))
            .children(peer.map(|peer| details_row("machine-peer", "Peer ID", peer, p)))
    }

    /// A value of the details panel that a click copies; `copied` is its key
    /// for the copied check.
    fn details_copy(
        &self,
        id: &'static str,
        copied: &'static str,
        what: &'static str,
        value: String,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let done = self.items.copied.as_deref() == Some(copied);
        let (hover, tip) = (p.card_hover, value.clone());
        h_flex()
            .id(id)
            .debug_selector(move || id.into())
            .min_w_0()
            .gap_1()
            .px_1()
            .rounded(kit::rpx(4.))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .child(
                div()
                    .font_family(kit::mono_family(cx))
                    .min_w_0()
                    .truncate()
                    .text_color(p.text)
                    .child(value.clone()),
            )
            .child(kit::icon(
                if done {
                    IconName::Check
                } else {
                    IconName::Copy
                },
                12.,
                if done { p.success } else { p.dim },
            ))
            .tooltip(move |window, cx| {
                let tip = if done {
                    "Copied".to_string()
                } else {
                    format!("Copy {what}\n{tip}")
                };
                kit::wrap_tip(tip).build(window, cx)
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
                this.flash_copied(copied.into(), cx);
            }))
            .into_any_element()
    }

    /// The worktree rows of the details panel: branch, checkout (click to copy),
    /// baseline, state and hand-off.
    fn worktree_details(
        &self,
        worktree: Option<crate::store::types::session::Worktree>,
        mono_font: &SharedString,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let mono = |el: Div| el.font_family(mono_font.clone());
        worktree.map(|w| {
            let text = |s: String, color: Hsla| {
                mono(div())
                    .min_w_0()
                    .truncate()
                    .text_color(color)
                    .child(s)
                    .into_any_element()
            };
            let usable = w.lifecycle.as_deref().is_none_or(|l| l == "ready");
            let checkout = w
                .checkout_path
                .clone()
                .filter(|c| !c.is_empty())
                .map(|path| {
                    let (id, copied) = ("details-checkout", COPIED_DETAILS_CHECKOUT);
                    self.details_copy(id, copied, "checkout path", path, p, cx)
                });
            v_flex()
                .gap_0p5()
                .child(details_row(
                    "wt-branch",
                    "Worktree branch",
                    text(w.branch.clone().unwrap_or_else(|| "Unknown".into()), p.text),
                    p,
                ))
                .children(checkout.map(|c| details_row("wt-checkout", "Checkout", c, p)))
                .children(w.baseline_mode.clone().map(|b| {
                    details_row(
                        "wt-baseline",
                        "Baseline",
                        text(b.replace('_', " "), p.text),
                        p,
                    )
                }))
                .children(w.lifecycle.clone().map(|l| {
                    details_row(
                        "wt-state",
                        "Worktree state",
                        text(l, if usable { p.text } else { p.warn }),
                        p,
                    )
                }))
                .when(w.handed_off_to.is_some(), |el| {
                    el.child(details_row(
                        "wt-handed-off",
                        "Handed off",
                        text("Yes".into(), p.text),
                        p,
                    ))
                })
        })
    }

    /// The usage panel under the details button, ported from the desktop
    /// app's `SessionUsageBar`: context meter, token rings, cost, active time.
    fn details_panel(
        &self,
        view: &SessionView,
        summary: Option<&crate::ui::SessionSummary>,
        usage: Option<(u64, u64)>,
        (status_label, status_color): (&'static str, Hsla),
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        (self.chrome.details_open && self.density.has_panels()).then(|| {
            let mono_font = kit::mono_family(cx);
            let mono = {
                let font = mono_font.clone();
                move |el: Div| el.font_family(font.clone())
            };
            let section_rule = || kit::divider(p).bg(p.border.opacity(0.6));

            let machine = self.machine_details(view, summary.is_some(), p, cx);

            // ---- worktree (desktop details list: branch, checkout, baseline, state)
            // A delegate is not listed: its load says where it runs.
            let worktree = summary
                .and_then(|s| s.worktree.clone())
                .or_else(|| self.session.as_ref()?.read(cx).worktree.clone());
            let worktree = self.worktree_details(worktree, &mono_font, p, cx);

            // ---- context
            let compact_at = view.compact_at();
            let compacting = self.view(cx).is_some_and(|s| s.active_compaction().is_some());
            let context = usage.map(|(used, size)| {
                let exact = format!("{} / {} context tokens", usage::format_exact(used), if size > 0 { usage::format_exact(size) } else { "unknown".into() });
                let extra = kit::compact_at_sentence(used, size, compact_at, compacting);
                let tip = if extra.is_empty() { exact.clone() } else { format!("{exact}\n{extra}") };
                let row = h_flex().id("usage-context").gap_2().text_xs().text_color(p.muted).child(mono(div()).child("Context"));
                let row = if size > 0 {
                    let frac = (used as f32 / size as f32).clamp(0., 1.);
                    row.child(kit::context_bar(used, size, compact_at, p))
                    .child(mono(div()).font_semibold().text_color(p.text).child(format!("{:.0}%", frac * 100.)))
                    .child(mono(div()).child(format!("{} free", usage::format_tokens(size.saturating_sub(used)))))
                } else {
                    row.child(div().flex_1()).child(mono(div()).font_semibold().text_color(p.text).child(format!("{} tokens", usage::format_tokens(used))))
                };
                row.tooltip(move |window, cx| kit::wrap_tip(tip.clone()).build(window, cx))
            });

            // ---- token rings
            let breakdown = view.breakdown;
            let want_totals = self.chrome.usage_totals;
            let (has_latest, has_totals) = (breakdown.is_some_and(|b| b.latest.is_some()), breakdown.is_some_and(|b| b.totals.is_some()));
            let totals = (want_totals && has_totals) || !has_latest;
            let counts = breakdown.and_then(|b| if totals { b.totals } else { b.latest });
            let partial = totals && breakdown.is_some_and(|b| b.partial);
            let selected = self.chrome.usage_hovered.or(self.chrome.usage_pinned);
            let pinned = self.chrome.usage_pinned;
            let help = || {
                div()
                    .id("usage-help")
                    .flex_none()
                    .cursor_pointer()
                    .child(kit::icon(IconName::Info, 13., p.muted))
                    .tooltip(|window, cx| {
                        kit::wrap_tip(
                            "Request token usage is separate from current context occupancy. Cache reads reuse a prefix; cache writes create a cache entry. Reported zeros do not establish provider support. Select a category to inspect its exact count.",
                        )
                        .build(window, cx)
                    })
            };
            let breakdown_view = counts.map(|counts| {
                let scope_button = |id: &'static str, label: &'static str, on: bool, enabled: bool, to_totals: bool| {
                    let hover = p.card_hover;
                    div()
                        .id(id)
                        .px_2()
                        .py_1()
                        .rounded(kit::rpx(6.))
                        .text_xs()
                        .when(on, |el| el.bg(p.card_hover).text_color(p.text).shadow_sm())
                        .when(!on, |el| el.text_color(p.muted))
                        .when(enabled && !on, |el| el.cursor_pointer().hover(move |s| s.bg(hover.opacity(0.5))))
                        .when(!enabled, |el| el.opacity(0.5))
                        .child(label)
                        .when(enabled, |el| {
                            el.on_click(cx.listener(move |this, _, _, cx| {
                                this.chrome.usage_totals = to_totals;
                                this.chrome.usage_pinned = None;
                                this.chrome.usage_hovered = None;
                                cx.notify();
                            }))
                        })
                };
                let heading = h_flex()
                    .justify_between()
                    .child(
                        h_flex()
                            .p_0p5()
                            .gap_0p5()
                            .rounded(kit::rpx(8.))
                            .bg(p.bg)
                            .border_1()
                            .border_color(p.border.opacity(0.6))
                            .child(scope_button("usage-latest", "Latest request", !totals, has_latest, false))
                            .child(scope_button("usage-totals", "Session totals", totals, has_totals, true)),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .when(partial, |el| {
                                el.child(
                                    div()
                                        .id("usage-partial")
                                        .cursor_pointer()
                                        .text_xs()
                                        .text_color(p.warn)
                                        .child("Partial")
                                        .tooltip(|window, cx| kit::wrap_tip("Some requests did not report complete usage").build(window, cx)),
                                )
                            })
                            .child(help()),
                    );
                let [input, output] = usage::charts(&counts, partial);
                let columns = h_flex()
                    .items_start()
                    .child(usage_ring(&input, selected, pinned, p, cx).flex_1())
                    .child(div().w(px(1.)).self_stretch().bg(p.border.opacity(0.6)))
                    .child(usage_ring(&output, selected, pinned, p, cx).flex_1());
                v_flex().gap_2().child(heading).child(columns)
            });

            // ---- cost + activity
            let cost = usage::cost_lines(view.accounting.as_ref(), None);
            let line = |id: SharedString, label: SharedString, value: AnyElement, title: SharedString| {
                h_flex()
                    .id(id)
                    .justify_between()
                    .gap_3()
                    .py_1()
                    .text_xs()
                    .child(div().text_color(p.muted).child(label))
                    .child(value)
                    .tooltip(move |window, cx| kit::wrap_tip(title.clone()).build(window, cx))
            };
            let cost_rows: Vec<_> = cost
                .into_iter()
                .enumerate()
                .map(|(ix, c)| {
                    let color = match c.tone {
                        usage::Tone::Warn => p.warn,
                        usage::Tone::Muted => p.muted,
                        usage::Tone::Normal => p.text,
                    };
                    let value = mono(h_flex())
                        .font_semibold()
                        .text_color(color)
                        .children(c.prefix.map(|pre| div().text_color(p.dim).mr_0p5().child(pre)))
                        .child(c.value)
                        .into_any_element();
                    line(SharedString::from(format!("usage-cost-{ix}")), c.label.into(), value, c.title.into())
                })
                .collect();
            let live = view.active_started_at;
            let active_value = mono(h_flex())
                .gap_1p5()
                .font_semibold()
                .text_color(p.text)
                .when(live.is_some(), |el| el.child(kit::dot(p.running).size(kit::rpx(6.))))
                .child(kit::live_duration("usage-active", view.active_work_ms, live))
                .when(counts.is_none(), |el| el.child(help()))
                .into_any_element();

            v_flex()
                .id("session-details-panel")
                .w(kit::rpx(400.))
                .p_3()
                .gap_2p5()
                .rounded(kit::rpx(12.))
                .bg(p.surface)
                .border_1()
                .border_color(p.border)
                .shadow_lg()
                .occlude()
                .on_mouse_down_out(cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                    this.dismissed.record("session-details", ev);
                    this.chrome.details_open = false;
                    this.chrome.usage_hovered = None;
                    cx.notify();
                }))
                .child(
                    h_flex()
                        .justify_between()
                        .child(div().text_size(kit::rpx(11.)).font_semibold().text_color(p.dim).child("SESSION"))
                        .child(h_flex().gap_1p5().text_xs().font_medium().text_color(p.text).child(kit::dot(status_color)).child(status_label)),
                )
                .child(machine.children(worktree))
                .when(context.is_some() || breakdown_view.is_some(), |el| el.child(section_rule()))
                .children(context)
                .children(breakdown_view)
                .when(!cost_rows.is_empty(), |el| el.child(section_rule()).children(cost_rows))
                .child(section_rule())
                .child(line("usage-active-row".into(), "Active".into(), active_value, "Time spent actively processing prompts".into()))
        })
    }

    /// The actions menu under the title bar's ellipsis: pin, resolve, archive,
    /// worktree actions, copy items and, in developer mode, debug events.
    fn menu_panel(
        &self,
        view: &SessionView,
        summary: Option<&crate::ui::SessionSummary>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let (agent_id, session_id) = (view.agent_id.clone(), view.session_id.clone());
        self.chrome.menu_open.then(|| {
            let (can_create_worktree, can_handoff_worktree, developer) = {
                let store = self.store.read(cx);
                let skey = SessionKey::new(&agent_id, &session_id);
                let busy = store.worktree_pending(&skey);
                (
                    !busy && store.can_create_worktree(&skey, cx),
                    !busy && store.can_handoff_worktree(&skey, cx),
                    store.prefs().developer_mode,
                )
            };
            let (debug_agent, debug_session) = (agent_id.clone(), session_id.clone());
            let (pinned, resolved, archived) = summary
                .map(|s| (s.pinned, s.resolved, s.archived))
                .unwrap_or_default();
            let item = |id: &'static str, icon: IconName, label: String| {
                kit::menu_item(id, icon, label, p)
            };
            let (a1, s1) = (agent_id.clone(), session_id.clone());
            let (a2, s2) = (agent_id.clone(), session_id.clone());
            let (a3, s3) = (agent_id.clone(), session_id.clone());
            let (cwd, sid) = (view.cwd.clone(), session_id.clone());
            let checkout = summary
                .and_then(|s| s.worktree.as_ref())
                .and_then(|w| w.checkout_path.clone())
                .filter(|c| !c.is_empty());
            v_flex()
                .id("session-menu-panel")
                .w(kit::rpx(220.))
                .p_1()
                .rounded(kit::rpx(12.))
                .bg(p.surface)
                .border_1()
                .border_color(p.border)
                .shadow_lg()
                .occlude()
                .on_mouse_down_out(cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                    this.dismissed.record("session-menu", ev);
                    this.chrome.menu_open = false;
                    cx.notify();
                }))
                .children({
                    let key = SessionKey::new(&view.agent_id, &view.session_id);
                    let local = !view.loading && view.error.is_none() && view.remote_link.is_none();
                    session_titles::TitleMenuRow::new(&self.store, key, local, cx)
                        .map(|row| row.panel(|pane| pane.chrome.menu_open = false, cx))
                })
                .child(
                    item(
                        "m-pin",
                        IconName::Pin,
                        if pinned { "Unpin" } else { "Pin" }.into(),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.chrome.menu_open = false;
                        this.store
                            .update(cx, |s, cx| s.set_pinned(&a1, &s1, !pinned, cx));
                    })),
                )
                .child(
                    item(
                        "m-resolve",
                        IconName::CircleCheck,
                        if resolved { "Reopen" } else { "Mark resolved" }.into(),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.chrome.menu_open = false;
                        this.store.update(cx, |s, cx| {
                            s.set_lifecycle(&a2, &s2, Some(!resolved), None, cx)
                        });
                    })),
                )
                .child(
                    item(
                        "m-archive",
                        IconName::Archive,
                        if archived { "Unarchive" } else { "Archive" }.into(),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.chrome.menu_open = false;
                        this.store.update(cx, |s, cx| {
                            s.set_lifecycle(&a3, &s3, None, Some(!archived), cx)
                        });
                    })),
                )
                .when(can_create_worktree || can_handoff_worktree, |el| {
                    el.child(div().my_1().child(kit::divider(p)))
                })
                .when(can_create_worktree, |el| {
                    el.child(
                        item(
                            "m-worktree-new",
                            IconName::GitBranchPlus,
                            "New worktree session".into(),
                        )
                        .on_click(cx.listener(|_this, _, _window, cx| {
                            cx.emit(SessionPaneEvent::Worktree(WorktreeAction::Create))
                        })),
                    )
                })
                .when(can_handoff_worktree, |el| {
                    el.child(
                        item(
                            "m-worktree-handoff",
                            IconName::GitBranch,
                            "Hand off worktree".into(),
                        )
                        .on_click(cx.listener(|_this, _, _window, cx| {
                            cx.emit(SessionPaneEvent::Worktree(WorktreeAction::Handoff))
                        })),
                    )
                })
                .child(div().my_1().child(kit::divider(p)))
                // Like the desktop menu: copy items stay open and read "Copied" for a moment.
                .when(!cwd.is_empty(), |el| {
                    let done = self.items.copied.as_deref() == Some(COPIED_MENU_PATH);
                    el.child(
                        item(
                            "m-copy-path",
                            if done {
                                IconName::Check
                            } else {
                                IconName::FolderOpen
                            },
                            if done { "Copied" } else { "Copy project path" }.into(),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(cwd.clone()));
                            this.flash_copied(COPIED_MENU_PATH.into(), cx);
                        })),
                    )
                })
                .when_some(checkout, |el, checkout| {
                    let done = self.items.copied.as_deref() == Some(COPIED_MENU_CHECKOUT);
                    el.child(
                        item(
                            "m-copy-checkout",
                            if done {
                                IconName::Check
                            } else {
                                IconName::GitBranch
                            },
                            if done { "Copied" } else { "Copy checkout path" }.into(),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(checkout.clone()));
                            this.flash_copied(COPIED_MENU_CHECKOUT.into(), cx);
                        })),
                    )
                })
                .child({
                    let done = self.items.copied.as_deref() == Some(COPIED_MENU_ID);
                    item(
                        "m-copy-id",
                        if done {
                            IconName::Check
                        } else {
                            IconName::FingerprintPattern
                        },
                        if done { "Copied" } else { "Copy session ID" }.into(),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(sid.clone()));
                        this.flash_copied(COPIED_MENU_ID.into(), cx);
                    }))
                })
                // Developer mode: the session's protocol traffic, full size.
                .when(developer, |el| {
                    el.child(div().my_1().child(kit::divider(p))).child(
                        item("m-debug-events", IconName::Bug, "Debug events…".into())
                            .debug_selector(|| "m-debug-events".into())
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(SessionPaneEvent::DebugEvents {
                                    agent: debug_agent.clone(),
                                    session: debug_session.clone(),
                                })
                            })),
                    )
                })
        })
    }

    /// The plan control: icon and `done/total`, its items in a popover.
    fn plan_control(
        &self,
        plan: &[crate::session::PlanEntry],
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        crate::session::PlanDigest::from_entries(plan).map(|digest| {
            let (done, total) = (digest.done, digest.total);
            let open = self.chrome.plan_open;
            let current = digest.current().map(|e| e.content.clone());
            let hover = p.card;
            let trigger = h_flex()
                .id("plan-toggle")
                // Occludes the title bar's drag area (see `kit::title_chip`).
                .occlude()
                .flex_none()
                .h(kit::rpx(kit::TITLE_BTN))
                .px_1p5()
                .gap_1()
                .rounded(kit::rpx(6.))
                .cursor_pointer()
                .text_xs()
                .text_color(p.muted)
                .hover(move |s| s.bg(hover))
                .on_mouse_down(MouseButton::Left, kit::claim_press)
                .when(open, |el| el.bg(p.card))
                .child(kit::icon(
                    IconName::ListChecks,
                    16.,
                    if done == total { p.success } else { p.accent },
                ))
                .child(
                    div()
                        .font_family(kit::mono_family(cx))
                        .child(format!("{done}/{total}")),
                )
                .when(!open, |el| {
                    el.tooltip(move |window, cx| {
                        let text = match &current {
                            Some(c) => format!("Plan · {done}/{total}\n{c}"),
                            None => format!("Plan · {done}/{total}"),
                        };
                        kit::wrap_tip(text).build(window, cx)
                    })
                })
                .on_click(cx.listener(|this, ev: &ClickEvent, _, cx| {
                    if this.dismissed.closed_by("plan", ev) {
                        return;
                    }
                    this.chrome.plan_open = !this.chrome.plan_open;
                    this.chrome.details_open = false;
                    this.chrome.menu_open = false;
                    cx.notify();
                }));
            let panel = open.then(|| {
                v_flex()
                    .id("plan-panel")
                    .w(kit::rpx(380.))
                    .max_h(kit::rpx(420.))
                    .overflow_y_scroll()
                    .p_3()
                    .gap_1p5()
                    .rounded(kit::rpx(12.))
                    .bg(p.surface)
                    .border_1()
                    .border_color(p.border)
                    .shadow_lg()
                    .occlude()
                    .on_mouse_down_out(cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                        this.dismissed.record("plan", ev);
                        this.chrome.plan_open = false;
                        cx.notify();
                    }))
                    .child(
                        h_flex()
                            .justify_between()
                            .pb_1()
                            .child(
                                div()
                                    .text_size(kit::rpx(11.))
                                    .font_semibold()
                                    .text_color(p.dim)
                                    .child("PLAN"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_family(kit::mono_family(cx))
                                    .text_color(p.muted)
                                    .child(format!("{done}/{total}")),
                            ),
                    )
                    .children(plan.iter().map(|e| {
                        let (icon, color) = kit::plan_entry_mark(&e.status, p);
                        h_flex()
                            .items_start()
                            .gap_2()
                            .text_xs()
                            .child(div().pt(kit::rpx(2.)).child(kit::icon(icon, 12., color)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .when(e.status == "completed", |el| {
                                        el.text_color(p.dim).line_through()
                                    })
                                    .when(e.status == "in_progress", |el| {
                                        el.text_color(p.text).font_medium()
                                    })
                                    .when(
                                        e.status != "completed" && e.status != "in_progress",
                                        |el| el.text_color(p.muted),
                                    )
                                    .child(e.content.clone()),
                            )
                    }))
                    .map(|el| self.smooth_scroll.region("plan-panel", el))
            });
            div()
                .relative()
                .flex_none()
                .child(trigger)
                .children(panel.map(under_button))
                .into_any_element()
        })
    }

    /// What the open session contributes to the title bar: `(title, actions)`.
    /// Title is the centred group (back, status, title); the actions (details,
    /// menu, refresh) sit where the global connection status used to be.
    pub(crate) fn session_chrome(
        &self,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<(AnyElement, Vec<AnyElement>)> {
        let (view, summary, plan) = {
            let store = self.store.read(cx);
            let session = self.view(cx)?;
            let view = session.shallow();
            let summary = store
                .session_summary(&view.agent_id, &view.session_id)
                .cloned();
            (view, summary, session.plan.clone())
        };
        let summary = summary.as_ref();
        let running = view.running();
        // A delegated session opened before the list knew it has no title
        // yet; take the list's once it refreshes.
        let title = if !view.title.trim().is_empty() {
            view.title.clone()
        } else if self.view(cx)?.effective_title() == Some(None) {
            "Untitled session".to_string()
        } else {
            summary.map_or_else(|| "Untitled session".to_string(), |s| s.display_title())
        };
        let (status_label, status_color) = if view.loading {
            ("Loading", p.status_muted)
        } else if view.error.is_some() {
            ("Failed", p.danger)
        } else if running {
            ("Working", p.running)
        } else {
            ("Ready", p.success)
        };
        let usage = self.context_usage(cx);
        let compacting = self
            .view(cx)
            .is_some_and(|s| s.active_compaction().is_some());
        let compact_at = view.compact_at();
        let title = self.title_group(&view, title, (status_label, status_color), running, p, cx);

        let details_trigger = {
            kit::title_chip("session-details", p)
                .when(self.chrome.details_open, |el| el.bg(p.card))
                .when(!self.chrome.details_open, |el| {
                    el.tooltip(move |window, cx| {
                        let text = match usage {
                            Some((used, size)) => {
                                format!(
                                    "Session details\n{}",
                                    kit::context_tip(used, size, compact_at, compacting)
                                )
                            }
                            None => "Session details".to_string(),
                        };
                        kit::wrap_tip(text).build(window, cx)
                    })
                })
                .child(
                    usage
                        .and_then(|(used, size)| kit::context_ring(used, size, compact_at, p))
                        .map_or_else(
                            || {
                                kit::icon(IconName::Info, kit::TITLE_ICON, p.muted)
                                    .into_any_element()
                            },
                            IntoElement::into_any_element,
                        ),
                )
                .on_click(cx.listener(|this, ev: &ClickEvent, _, cx| {
                    if this.dismissed.closed_by("session-details", ev) {
                        return;
                    }
                    this.chrome.details_open = !this.chrome.details_open;
                    this.chrome.menu_open = false;
                    this.chrome.plan_open = false;
                    cx.notify();
                }))
        };
        let details_panel =
            self.details_panel(&view, summary, usage, (status_label, status_color), p, cx);

        let menu_trigger = kit::title_icon_button(
            "session-menu",
            IconName::EllipsisVertical,
            "Session actions",
            p,
        )
        .debug_selector(|| "header-session-menu".into())
        .when(self.chrome.menu_open, |el| el.bg(p.card))
        .on_click(cx.listener(|this, ev: &ClickEvent, _, cx| {
            if this.dismissed.closed_by("session-menu", ev) {
                return;
            }
            this.chrome.menu_open = !this.chrome.menu_open;
            this.chrome.details_open = false;
            this.chrome.plan_open = false;
            cx.notify();
        }));
        let menu_panel = self.menu_panel(&view, summary, p, cx);

        let plan_el = self.plan_control(&plan, p, cx);

        // The context ring and the details panel are the main window's.
        let details = self.density.has_panels().then(|| {
            div()
                .relative()
                .flex_none()
                .child(details_trigger)
                .children(details_panel.map(under_button))
                .into_any_element()
        });
        let right = plan_el
            .into_iter()
            .chain(details)
            .chain([
                div()
                    .relative()
                    .flex_none()
                    .child(menu_trigger)
                    .children(menu_panel.map(under_button))
                    .into_any_element(),
                kit::title_icon_button(
                    "session-refresh",
                    IconName::RefreshCw,
                    "Refresh session",
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.reload(cx);
                    this.transcript.list.set_follow_mode(FollowMode::Tail);
                }))
                .into_any_element(),
            ])
            .collect();
        Some((title, right))
    }
}

/// What the notice above the composer says about a detached remote session
/// (`None` while it is attached). Names the node, never "Error".
pub(super) fn detached_notice_text(link: &crate::session::RemoteLink) -> Option<String> {
    let detached = link.detached.as_ref()?;
    let node = link.node_name();
    Some(if detached.still_unreachable {
        format!("{node} is still unreachable.")
    } else {
        format!("{node} is unreachable \u{2014} showing the last saved copy.")
    })
}

/// `panel` below the title-bar button it is a child of, their right edges in
/// line.
fn under_button(panel: impl IntoElement) -> Div {
    div()
        .absolute()
        .top(kit::rpx(32.))
        .right_0()
        .child(kit::hung(panel, Anchor::TopRight))
}

#[cfg(test)]
mod tests;
