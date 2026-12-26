use super::*;

impl QmtApp {
    /// The opened peer: this machine's side (editable), then the peer's.
    pub(super) fn sharing_panel(
        &mut self,
        agent: &str,
        peer: &PeerView,
        hostname: &str,
        p: &Palette,
        window: &mut Window,
        cx: &Context<Self>,
    ) -> Div {
        let (divider, surface) = kit::subtle(p);
        let panel = v_flex()
            .gap_4()
            .px(kit::rpx(14.4))
            .pt_3()
            .pb_4()
            .border_t_1()
            .border_color(divider)
            .bg(surface.opacity(0.35));
        let Some(access) = peer.access() else {
            let a = agent.to_string();
            let id = peer.id.to_owned();
            return panel.child(match &peer.error() {
                Some(err) => h_flex()
                    .gap_2()
                    .text_sm()
                    .child(kit::icon(IconName::TriangleAlert, 14., p.warn))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(format!("Could not read sharing: {err}")),
                    )
                    .child(
                        kit::flat_btn(
                            kit::keyed("sharing-retry", peer.id.to_owned()),
                            true,
                            true,
                            p,
                        )
                        .child("Try again")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.store
                                .update(cx, |s, cx| s.load_peer_sharing(&a, &id, cx))
                        })),
                    ),
                None => h_flex()
                    .gap_2()
                    .text_sm()
                    .text_color(p.muted)
                    .child(kit::spinner(
                        kit::keyed("sharing-spin", peer.id.to_owned()),
                        13.,
                        p.muted,
                    ))
                    .child("Checking what you share…"),
            });
        };
        // A refresh failed: what shows is the last read, maybe out of date.
        let stale = peer.error().map(|err| {
            let (a, id) = (agent.to_string(), peer.id.to_owned());
            h_flex()
                .debug_selector(|| "sharing-refresh-error".into())
                .gap_2()
                .text_xs()
                .text_color(p.warn)
                .child(kit::icon(IconName::TriangleAlert, 13., p.warn))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal()
                        .child(format!("Could not refresh, this may be out of date: {err}")),
                )
                .child(
                    kit::flat_btn(
                        kit::keyed("sharing-refresh", peer.id.to_owned()),
                        true,
                        true,
                        p,
                    )
                    .child("Try again")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.store
                            .update(cx, |s, cx| s.load_peer_sharing(&a, &id, cx))
                    })),
                )
        });
        // One section per direction, one under the other, so a banner or a
        // usage counter can only be read as part of its own direction.
        let (divider, _) = kit::subtle(p);
        let section = || v_flex().gap_3().py_3();
        panel
            .gap_0()
            .pt_0()
            .children(stale.map(|s| s.pt_3()))
            .child(
                section().child(self.outgoing_editor(agent, peer, access, hostname, p, window, cx)),
            )
            .child(
                section()
                    .border_t_1()
                    .border_color(divider)
                    .child(incoming_view(peer, access, p)),
            )
    }

    /// The notice that a saved setting changed while it was being edited, with
    /// the two ways out.
    fn conflict_notice(d: &GrantDraft, peer_id: &str, p: &Palette, cx: &Context<Self>) -> Div {
        let (keep, theirs) = (peer_id.to_owned(), peer_id.to_owned());
        v_flex()
            .gap_2()
            .px_3()
            .py_2p5()
            .rounded(kit::rpx(10.))
            .bg(p.warn.opacity(0.08))
            .border_1()
            .border_color(p.warn.opacity(0.25))
            .child(
                h_flex()
                    .gap_1p5()
                    .text_sm()
                    .font_semibold()
                    .child(kit::icon(IconName::TriangleAlert, 14., p.warn))
                    .child("Changed elsewhere while you were editing"),
            )
            .children(
                d.changed_elsewhere
                    .iter()
                    .map(|c| subtle_text(p).child(c.clone())),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        kit::flat_btn(kit::keyed("use-theirs", peer_id.to_owned()), true, true, p)
                            .child("Use the saved version")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.mesh.sharing.drafts.remove(&theirs);
                                cx.notify();
                            })),
                    )
                    .child(
                        kit::flat_btn(kit::keyed("keep-mine", peer_id.to_owned()), true, true, p)
                            .child("Keep my changes")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let Some(agent) = this.store.read(cx).primary_agent() else {
                                    return;
                                };
                                let saved = this
                                    .store
                                    .read(cx)
                                    .peer_sharing(&agent, &keep)
                                    .and_then(|s| s.access.as_ref())
                                    .map(|a| a.outgoing.clone());
                                if let (Some(saved), Some(d)) =
                                    (saved, this.mesh.sharing.drafts.get_mut(&keep))
                                {
                                    d.keep_mine(&saved);
                                }
                                cx.notify();
                            })),
                    ),
            )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "debt: group the parameters into a view struct (ARGUMENT_DEBT in source_budget_tests.rs)"
    )]
    pub(super) fn outgoing_editor(
        &mut self,
        agent: &str,
        peer: &PeerView,
        access: &PeerAccess,
        hostname: &str,
        p: &Palette,
        window: &mut Window,
        cx: &Context<Self>,
    ) -> Div {
        let saved = &access.outgoing;
        let draft = self.mesh.sharing.drafts.get(peer.id).cloned();
        let grant = draft.as_ref().map_or(&saved.grant, |d| &d.grant).clone();
        let mode = mode_of(&grant);
        let grant_key = (peer.id.to_owned(), Op::Grant);
        let stop_key = (peer.id.to_owned(), Op::Stop);
        let stopping = self.mesh.sharing.busy.contains(&stop_key);
        // Stop sharing writes the grant too: no edits while either runs.
        let saving = self.mesh.sharing.busy.contains(&grant_key) || stopping;
        let name = peer.name.clone();

        // ---- header: which direction this is (its details on hover), and
        // the quick way out, quiet: No access below does the same on Save.
        let source = format!(
            "What {name} may use on {hostname}. {}",
            match saved.source.as_ref().and_then(|s| s.defaults_label()) {
                // Nothing saved for the peer: the host defaults apply.
                Some(defaults) if defaults.is_empty() => format!(
                    "Nothing is saved for {name}, so this machine's default \
                     applies; a change here saves a setting for it."
                ),
                Some(defaults) => format!(
                    "Nothing is saved for {name}: this machine's default for \
                     {defaults} applies. A change here saves a setting for it."
                ),
                None if peer.online => {
                    "Saved here by peer ID; changes apply to new requests.".into()
                }
                None => "Offline now; the saved setting applies when it reconnects.".into(),
            }
        );
        // A default applies: said in the open, it is not what was saved.
        let by_default = saved
            .source
            .as_ref()
            .and_then(|s| s.defaults_label())
            .is_some();
        let header = h_flex()
            .gap_3()
            .child(
                h_flex()
                    .id(kit::keyed("outgoing-title", peer.id.to_owned()))
                    .flex_1()
                    .min_w_0()
                    .gap_1p5()
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .child(format!("What {name} can use here")),
                    )
                    .when(by_default, |el| {
                        el.child(div().text_xs().text_color(p.dim).child("· default"))
                    })
                    .child(kit::icon(IconName::Info, 13., p.dim))
                    .tooltip(move |window, cx| kit::wrap_tip(source.clone()).build(window, cx)),
            )
            .when(saved.grant != PeerGrant::None, |el| {
                let (a, id) = (agent.to_string(), peer.id.to_owned());
                let tone = p.danger.opacity(0.8);
                el.child(
                    kit::quiet_danger_btn(
                        kit::keyed("stop-sharing", peer.id.to_owned()),
                        !stopping,
                        p,
                    )
                    .text_xs()
                    .when(stopping, |el| {
                        el.child(kit::spinner(
                            kit::keyed("stop-spin", peer.id.to_owned()),
                            12.,
                            tone,
                        ))
                    })
                    .when(!stopping, |el| {
                        el.child(kit::icon(IconName::Ban, 12., tone))
                    })
                    .child("Stop sharing")
                    .tooltip(|window, cx| {
                        kit::wrap_tip(
                            "Set No access now. Limits stay saved; work already running stops \
                                 at its next step.",
                        )
                        .build(window, cx)
                    })
                    .when(!stopping, |el| {
                        el.on_click(
                            cx.listener(move |this, _, _, cx| this.stop_sharing(&a, &id, cx)),
                        )
                    }),
                )
            });

        // ---- mode
        // What each mode means is its tooltip.
        let segment = |m: &'static str, label: &'static str, tip: String, this: &Self| {
            let id = peer.id.to_owned();
            let _ = this;
            kit::segment(
                kit::keyed("share-mode", format!("{}-{m}", peer.id)),
                mode == m,
                p,
            )
            .label(label)
            .inactive(saving)
            .tooltip(tip)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.edit_draft(&id, cx, |d| d.set_mode(m));
            }))
        };
        let modes = titled_row(
            "Access",
            Some((access_said(mode, &name, hostname, true), &name)),
            kit::segment_bar(p)
                .child(segment(
                    "none",
                    "No access",
                    format!("{name} can see this machine in the mesh, nothing more."),
                    self,
                ))
                .child(segment(
                    "custom",
                    "Custom",
                    "Only the tools and models you choose.".to_string(),
                    self,
                ))
                .child(segment(
                    "full",
                    "Full access",
                    format!("Everything on {hostname}, the unsandboxed shell included."),
                    self,
                )),
            p,
        );

        let body = match &grant {
            PeerGrant::None => None,
            PeerGrant::Full => Some(full_warning(&name, hostname, p)),
            PeerGrant::Custom {
                sessions,
                filesystem,
                shell,
                ..
            } => Some(self.custom_editor(
                agent,
                peer,
                access,
                &grant,
                (*sessions, *filesystem, *shell),
                saving,
                p,
                window,
                cx,
            )),
        };

        // ---- changed elsewhere while editing
        let conflict = draft
            .as_ref()
            .filter(|d| !d.changed_elsewhere.is_empty())
            .map(|d| Self::conflict_notice(d, peer.id, p, cx));

        let error = |key: &(String, Op)| {
            self.mesh.sharing.errors.get(key).map(|e| {
                h_flex()
                    .gap_1p5()
                    .items_start()
                    .text_xs()
                    .text_color(p.danger)
                    .child(kit::icon(IconName::CircleAlert, 13., p.danger))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .child(e.clone()),
                    )
            })
        };
        let stop_error = error(&stop_key);

        // ---- saved limits that do not apply right now
        let idle_limits = self.idle_limits(agent, peer, access, &grant, p, window, cx);

        v_flex()
            .gap_3()
            .child(header)
            .children(stop_error)
            .child(modes)
            .children(body)
            .children(conflict)
            .children(idle_limits)
    }

    /// The dialog's save bar, pinned under its body so unsaved changes are
    /// always in sight: the last save's error, what is unsaved (or why it
    /// cannot be saved), Discard and Save. `None` with nothing to say.
    pub(super) fn save_bar(
        &self,
        agent: &str,
        peer: &PeerView,
        access: &PeerAccess,
        p: &Palette,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let saved = &access.outgoing;
        let draft = self.mesh.sharing.drafts.get(peer.id).cloned();
        let grant_key = (peer.id.to_owned(), Op::Grant);
        let stop_key = (peer.id.to_owned(), Op::Stop);
        // Stop sharing writes the grant too: no edits while either runs.
        let saving = self.mesh.sharing.busy.contains(&grant_key)
            || self.mesh.sharing.busy.contains(&stop_key);
        let grant_error = self.mesh.sharing.errors.get(&grant_key).map(|e| {
            h_flex()
                .gap_1p5()
                .items_start()
                .text_xs()
                .text_color(p.danger)
                .child(kit::icon(IconName::CircleAlert, 13., p.danger))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal()
                        .child(e.clone()),
                )
        });
        // What is unsaved, Discard and Save.
        let footer = draft.as_ref().filter(|d| d.dirty()).map(|d| {
            let problem = d.problem().filter(|_| d.changed_elsewhere.is_empty());
            let can_save = d.can_save() && !saving;
            let full = d.grant == PeerGrant::Full;
            let (discard, save) = (peer.id.to_owned(), peer.id.to_owned());
            let a = agent.to_string();
            h_flex()
                .gap_2()
                .child(
                    subtle_text(p)
                        .flex_1()
                        .min_w_0()
                        .child(problem.unwrap_or_else(|| {
                            format!("Saved now: {}", access::grant_summary(&saved.grant))
                        })),
                )
                .child(
                    kit::flat_btn(kit::keyed("discard", peer.id.to_owned()), !saving, true, p)
                        .child("Discard")
                        .when(!saving, |el| {
                            el.on_click(cx.listener(move |this, _, _, cx| {
                                this.mesh.sharing.drafts.remove(&discard);
                                this.mesh
                                    .sharing
                                    .errors
                                    .remove(&(discard.clone(), Op::Grant));
                                cx.notify();
                            }))
                        }),
                )
                .child(
                    if full {
                        kit::danger_btn(kit::keyed("save-grant", peer.id.to_owned()), can_save, p)
                    } else {
                        kit::accent_btn(
                            kit::keyed("save-grant", peer.id.to_owned()),
                            can_save,
                            true,
                            p,
                        )
                    }
                    .test_support()
                    .when(saving, |el| {
                        el.child(kit::spinner(
                            kit::keyed("save-spin", peer.id.to_owned()),
                            13.,
                            p.muted,
                        ))
                    })
                    .child(match (saving, full) {
                        (true, _) => "Saving…",
                        (false, true) => "Grant full access",
                        (false, false) => "Save changes",
                    })
                    .when(can_save, |el| {
                        el.on_click(
                            cx.listener(move |this, _, _, cx| this.save_grant(&a, &save, cx)),
                        )
                    }),
                )
        });

        if footer.is_none() && grant_error.is_none() {
            return None;
        }
        let (divider, surface) = kit::subtle(p);
        Some(
            v_flex()
                .debug_selector(|| "machine-save-bar".into())
                .flex_none()
                .gap_2()
                .px_4()
                .py_2p5()
                .border_t_1()
                .border_color(divider)
                .bg(surface.opacity(0.5))
                .children(grant_error)
                .children(footer),
        )
    }

    /// "Tools": Sessions, Files and Shell as one choice of level in a menu,
    /// since each needs the one before it. The shell level, the risky one,
    /// is said under it.
    pub(super) fn capability_row(
        &self,
        peer: &PeerView,
        (sessions, filesystem, shell): (bool, bool, bool),
        saving: bool,
        p: &Palette,
        cx: &Context<Self>,
    ) -> Div {
        use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
        let level: u8 = match (sessions, filesystem, shell) {
            (true, true, true) => 3,
            (true, true, false) => 2,
            (true, false, _) => 1,
            _ => 0,
        };
        const LEVELS: [&str; 4] = [
            "Models only",
            "Sessions",
            "Sessions and files",
            "Sessions, files and shell",
        ];
        let trigger = kit::flat_menu_btn(
            kit::keyed("share-tools", peer.id.to_owned()),
            None,
            LEVELS[level as usize],
            p,
            cx,
        )
        .debug_selector(|| "share-tools".into());
        let control = if saving {
            trigger.inactive(true).into_any_element()
        } else {
            let app = cx.entity().downgrade();
            let peer_id = peer.id.to_owned();
            trigger
                .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                    for (lvl, label) in LEVELS.iter().enumerate() {
                        let (app, peer_id) = (app.clone(), peer_id.clone());
                        menu = menu.item(
                            PopupMenuItem::new(*label)
                                .checked(lvl as u8 == level)
                                .on_click(move |_, _, cx| {
                                    let _ = app.update(cx, |this, cx| {
                                        this.edit_draft(&peer_id, cx, |d| {
                                            d.set_tool_level(lvl as u8)
                                        });
                                    });
                                }),
                        );
                    }
                    menu
                })
                .into_any_element()
        };
        titled_row(
            "Tools",
            Some((tools_said(level, &peer.name, true), &peer.name)),
            control,
            p,
        )
    }

    /// "Add provider": a menu of the catalog providers not shared yet.
    pub(super) fn add_provider_menu(
        &self,
        peer: &PeerView,
        available: &[&ShareableProvider],
        order: &[String],
        saving: bool,
        p: &Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
        let enabled = !saving && !available.is_empty();
        let trigger = kit::flat_menu_btn(
            kit::keyed("add-provider", peer.id.to_owned()),
            Some(IconName::Plus),
            "Add provider",
            p,
            cx,
        );
        if !enabled {
            return trigger
                .inactive(true)
                .when(available.is_empty() && !saving, |b| {
                    b.tooltip("Every provider on this machine is shared already.")
                })
                .into_any_element();
        }
        let app = cx.entity().downgrade();
        let peer_id = peer.id.to_owned();
        let order = order.to_vec();
        let items: Vec<(String, usize)> = available
            .iter()
            .map(|c| (c.provider_id.clone(), c.models.len()))
            .collect();
        trigger
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                for (pid, count) in &items {
                    let (app, peer_id, order, id) =
                        (app.clone(), peer_id.clone(), order.clone(), pid.clone());
                    menu = menu.item(
                        PopupMenuItem::new(format!(
                            "{pid}  ·  {count} model{}",
                            if *count == 1 { "" } else { "s" }
                        ))
                        .on_click(move |_, _, cx| {
                            let _ = app.update(cx, |this, cx| {
                                this.edit_draft(&peer_id, cx, |d| {
                                    d.set_provider(&id, true, &order)
                                });
                            });
                        }),
                    );
                }
                menu
            })
            .into_any_element()
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "debt: group the parameters into a view struct (ARGUMENT_DEBT in source_budget_tests.rs)"
    )]
    pub(super) fn custom_editor(
        &mut self,
        agent: &str,
        peer: &PeerView,
        access: &PeerAccess,
        grant: &PeerGrant,
        capabilities: (bool, bool, bool),
        saving: bool,
        p: &Palette,
        window: &mut Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let catalog: Vec<ShareableProvider> = access.shareable_catalog.clone().unwrap_or_default();
        let order: Vec<String> = catalog.iter().map(|c| c.provider_id.clone()).collect();
        let caps = self.capability_row(peer, capabilities, saving, p, cx);

        let shared_ids: Vec<String> = match grant {
            PeerGrant::Custom { providers, .. } => {
                providers.iter().map(|pg| pg.provider_id.clone()).collect()
            }
            _ => Vec::new(),
        };
        // Providers the grant names that this machine no longer offers.
        let missing: Vec<String> = shared_ids
            .iter()
            .filter(|id| !order.contains(id))
            .cloned()
            .collect();
        let available: Vec<&ShareableProvider> = catalog
            .iter()
            .filter(|c| !shared_ids.contains(&c.provider_id))
            .collect();
        let shared: Vec<&ShareableProvider> = catalog
            .iter()
            .filter(|c| shared_ids.contains(&c.provider_id))
            .collect();
        let header = setting_row(
            "Models",
            if catalog.is_empty() {
                div().into_any_element()
            } else {
                self.add_provider_menu(peer, &available, &order, saving, p, cx)
            },
            p,
        );
        let list: AnyElement = if catalog.is_empty() {
            subtle_text(p)
                .px_3()
                .py_2()
                .rounded(kit::rpx(8.))
                .bg(p.chip)
                .child("This machine has no models to share yet. Set up a provider in Settings → Providers.")
                .into_any_element()
        } else if shared.is_empty() && missing.is_empty() {
            subtle_text(p)
                .px_3()
                .py_2()
                .rounded(kit::rpx(8.))
                .bg(p.chip)
                .child(format!(
                    "No providers shared yet: {} cannot use any model here. Add one above.",
                    peer.name
                ))
                .into_any_element()
        } else {
            let mut rows: Vec<AnyElement> = Vec::new();
            for provider in &shared {
                rows.push(
                    self.provider_row(
                        agent, peer, access, grant, provider, &order, saving, p, window, cx,
                    )
                    .into_any_element(),
                );
            }
            for id in missing {
                let (pid, order) = (peer.id.to_owned(), order.clone());
                rows.push(
                    h_flex()
                        .gap_2()
                        .px_3()
                        .py_2()
                        .rounded(kit::rpx(10.))
                        .border_1()
                        .border_color(p.border)
                        .bg(p.card)
                        .text_xs()
                        .text_color(p.warn)
                        .child(kit::icon(IconName::TriangleAlert, 12., p.warn))
                        .child(div().flex_1().child(format!(
                            "{id} is shared but not available on this machine right now."
                        )))
                        .child(
                            kit::quiet_danger_btn(
                                kit::keyed("drop-provider", format!("{pid}-{id}")),
                                !saving,
                                p,
                            )
                            .debug_selector({
                                let id = id.clone();
                                move || format!("drop-provider-{id}")
                            })
                            .child("Stop sharing it")
                            // Not while a save runs: it would not include this.
                            .when(!saving, |el| {
                                el.on_click(cx.listener(move |this, _, _, cx| {
                                    this.edit_draft(&pid, cx, |d| {
                                        d.set_provider(&id, false, &order)
                                    });
                                }))
                            }),
                        )
                        .into_any_element(),
                );
            }
            // One block per provider: easier to tell apart than rows of a
            // single card once several carry model limits.
            v_flex().gap_2().children(rows).into_any_element()
        };
        v_flex()
            .gap_3()
            .child(caps)
            .child(v_flex().gap_2().child(header).child(list))
            .into_any_element()
    }

    /// The controls of an open provider row: which models, adding a model
    /// limit, and stopping the share.
    #[expect(
        clippy::too_many_arguments,
        reason = "debt: group the parameters into a view struct (ARGUMENT_DEBT in source_budget_tests.rs)"
    )]
    fn provider_header(
        peer: &PeerView,
        access: &PeerAccess,
        provider: &ShareableProvider,
        picked: &[String],
        (models_label, all): (&str, bool),
        (row_key, saving, order): (&str, bool, &[String]),
        p: &Palette,
        cx: &Context<Self>,
    ) -> Div {
        use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
        let (divider, _) = kit::subtle(p);
        let pid = provider.provider_id.clone();
        let row_key = row_key.to_string();
        let models_label = models_label.to_string();
        // Header: who, which models, adding a model limit, and stopping
        // the share, kept apart from the limit lines' own actions.
        let (m_peer, m_pid) = (peer.id.to_owned(), pid.clone());
        let models_btn = kit::flat_btn(
            kit::keyed("provider-models", row_key.clone()),
            !saving,
            true,
            p,
        )
        .child(
            div()
                .text_color(if all { p.text } else { p.accent })
                .child(models_label.clone()),
        )
        .child(kit::icon(IconName::ChevronDown, 12., p.dim))
        .when(!saving, |el| {
            el.on_click(cx.listener(move |this, _, window, cx| {
                this.open_models_modal(&m_peer, &m_pid, window, cx);
            }))
        });
        // Models of this provider that have a limit of their own.
        let limited = |model: &str| {
            access
                .outgoing
                .quota(&QuotaScope::model(&pid, model))
                .is_some_and(|q| q.limit != QuotaLimit::Unlimited)
        };
        // Add a limit for any other model the peer may use.
        let limitable: Vec<String> = provider
            .models
            .iter()
            .filter(|m| {
                m.finite_quota_supported && picked.contains(&m.model_id) && !limited(&m.model_id)
            })
            .map(|m| m.model_id.clone())
            .collect();
        let add_limit = (!limitable.is_empty() && !saving).then(|| {
            let app = cx.entity().downgrade();
            let (peer_id, pid) = (peer.id.to_owned(), pid.clone());
            kit::flat_menu_btn(
                kit::keyed("limit-model", row_key.clone()),
                Some(IconName::Plus),
                "Limit a model",
                p,
                cx,
            )
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                for model in &limitable {
                    let (app, peer_id, scope) =
                        (app.clone(), peer_id.clone(), QuotaScope::model(&pid, model));
                    menu = menu.item(PopupMenuItem::new(model.clone()).on_click(
                        move |_, window, cx| {
                            let _ = app.update(cx, |this, cx| {
                                this.open_quota_editor(&peer_id, scope.clone(), None, window, cx)
                            });
                        },
                    ));
                }
                menu
            })
        });
        let (r_peer, r_pid, r_order) = (peer.id.to_owned(), pid.clone(), order.to_vec());
        let stop_tip = format!("Stop sharing {pid} with {}", peer.name);
        let stop =
            kit::quiet_danger_btn(kit::keyed("provider-remove", row_key.clone()), !saving, p)
                .text_xs()
                .child(kit::icon(IconName::Trash, 12., p.danger.opacity(0.8)))
                .child("Stop sharing")
                .tooltip(move |window, cx| kit::wrap_tip(stop_tip.clone()).build(window, cx))
                .when(!saving, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| {
                        this.edit_draft(&r_peer, cx, |d| d.set_provider(&r_pid, false, &r_order));
                    }))
                });
        h_flex()
            .gap_2()
            .px_3()
            .py_1p5()
            .border_t_1()
            .border_color(divider)
            .child(models_btn)
            .children(add_limit)
            .child(div().flex_1())
            .child(stop)
    }

    /// The line for a model the peer was given that this machine no longer
    /// lists; clicking it drops the model from the grant.
    fn gone_model_line(
        (peer_id, pid, row_key): (&str, &str, &str),
        g: String,
        saving: bool,
        mono_family: &SharedString,
        p: &Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let (t_peer, t_pid, t_model) = (peer_id.to_owned(), pid.to_owned(), g.clone());
        h_flex()
            .id(kit::keyed("model-gone", format!("{row_key}/{g}")))
            .min_h(kit::rpx(28.))
            .gap_2()
            .text_xs()
            .child(kit::icon(IconName::TriangleAlert, 12., p.warn))
            .child(div().font_family(mono_family.clone()).child(g))
            .child(div().text_color(p.warn).child(if saving {
                "not available here now"
            } else {
                "not available here now · click to drop"
            }))
            // Not while a save runs: it would not include this.
            .when(!saving, |el| {
                el.cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.edit_draft(&t_peer, cx, |d| d.toggle_model(&t_pid, &t_model));
                    }))
            })
            .into_any_element()
    }

    /// One shared provider: its name, which models, its limit, and the
    /// limits of single models underneath.
    #[expect(
        clippy::too_many_arguments,
        reason = "debt: group the parameters into a view struct (ARGUMENT_DEBT in source_budget_tests.rs)"
    )]
    pub(super) fn provider_row(
        &mut self,
        agent: &str,
        peer: &PeerView,
        access: &PeerAccess,
        grant: &PeerGrant,
        provider: &ShareableProvider,
        order: &[String],
        saving: bool,
        p: &Palette,
        window: &mut Window,
        cx: &Context<Self>,
    ) -> Div {
        let (divider, _) = kit::subtle(p);
        let mono_family = kit::mono_family(cx);
        let pid = provider.provider_id.clone();
        let selection = shared(grant, &pid).cloned().unwrap_or(ModelSelection::All);
        let count = provider.models.len();
        let all = matches!(selection, ModelSelection::All);
        let picked: Vec<String> = match &selection {
            ModelSelection::All => provider.models.iter().map(|m| m.model_id.clone()).collect(),
            ModelSelection::Selected { model_ids } => model_ids.clone(),
        };
        let models_label = match &selection {
            ModelSelection::All => "All models".to_string(),
            ModelSelection::Selected { model_ids } => {
                format!("{} of {count} models", model_ids.len())
            }
        };
        let row_key = format!("{}/{pid}", peer.id);

        // Models of this provider that have a limit of their own.
        let limited = |model: &str| {
            access
                .outgoing
                .quota(&QuotaScope::model(&pid, model))
                .is_some_and(|q| q.limit != QuotaLimit::Unlimited)
        };
        let header = Self::provider_header(
            peer,
            access,
            provider,
            &picked,
            (&models_label, all),
            (&row_key, saving, order),
            p,
            cx,
        );
        // Closed, the provider is one line: what is shared and how much of
        // its limit is used. It stays open while it needs attention: just
        // added, a limit of it being edited, or a chosen model gone.
        let editing_here = self
            .mesh
            .sharing
            .edit
            .as_ref()
            .is_some_and(|e| e.peer == peer.id && e.scope.provider_id == pid);
        let added = shared(&access.outgoing.grant, &pid).is_none();
        let gone_any = match &selection {
            ModelSelection::Selected { model_ids } => model_ids
                .iter()
                .any(|s| !provider.models.iter().any(|m| &m.model_id == s)),
            ModelSelection::All => false,
        };
        let forced = editing_here || added || gone_any;
        let open = forced || self.mesh.sharing.open_providers.contains(&row_key);
        let own_limits = provider
            .models
            .iter()
            .filter(|m| limited(&m.model_id))
            .count();
        let usage_line = usage_meter(access.outgoing.quota(&QuotaScope::provider(&pid)), p);
        let (t_key, t_open) = (row_key.clone(), open);
        let summary = h_flex()
            .id(kit::keyed("provider-line", row_key.clone()))
            .debug_selector({
                let pid = pid.clone();
                move || format!("provider-line-{pid}")
            })
            .gap_2()
            .px_3()
            .py_2()
            // Its hover fill follows the card's rounded corners (a clip is
            // square).
            .rounded_t(kit::rpx(9.))
            .when(!open, |el| el.rounded_b(kit::rpx(9.)))
            .when(!forced, |el| {
                el.cursor_pointer()
                    .hover(|s| s.bg(p.card_hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if t_open {
                            this.mesh.sharing.open_providers.remove(&t_key);
                        } else {
                            this.mesh.sharing.open_providers.insert(t_key.clone());
                        }
                        cx.notify();
                    }))
            })
            .child(kit::provider_icon(&pid, 16., p.text))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_semibold()
                    .text_color(p.text)
                    .child(pid.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(if all { p.muted } else { p.accent })
                    .child(models_label.clone()),
            )
            .child(div().flex_1())
            .when(own_limits > 0, |el| {
                el.child(div().text_xs().text_color(p.dim).child(format!(
                    "+{own_limits} model limit{}",
                    if own_limits == 1 { "" } else { "s" }
                )))
            })
            .child(usage_line)
            .child(kit::icon(
                if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                },
                13.,
                if forced { p.border } else { p.dim },
            ));
        // Body: one line per limit, all the same shape (scope, usage,
        // actions). The provider's own limit comes first.
        let scope_label = |text: String, mono: bool, color: Hsla| {
            div()
                .w(kit::rpx(SCOPE_W))
                .flex_none()
                .min_w_0()
                .truncate()
                .text_xs()
                .text_color(color)
                .map(|el| {
                    if mono {
                        el.font_family(mono_family.clone())
                    } else {
                        el.font_medium()
                    }
                })
                .child(text)
        };
        let mut lines: Vec<AnyElement> = vec![
            self.quota_line(
                agent,
                peer,
                &access.outgoing,
                &QuotaScope::provider(&pid),
                true,
                scope_label(
                    if all {
                        "All models"
                    } else {
                        "All shared models"
                    }
                    .to_string(),
                    false,
                    p.text,
                ),
                p,
                window,
                cx,
            ),
        ];

        // Single-model limits: only the models the peer may use that have
        // one (or whose limit is being set now). The others' limits are
        // under Saved limits.
        let editing_model = self.mesh.sharing.edit.as_ref().and_then(|e| {
            (e.peer == peer.id && e.scope.provider_id == pid)
                .then(|| e.scope.model_id.clone())
                .flatten()
        });
        let catalog = access.shareable_catalog.as_deref().unwrap_or_default();
        for m in &provider.models {
            let scope = QuotaScope::model(&pid, &m.model_id);
            if !in_provider_row(catalog, grant, &scope)
                || (!limited(&m.model_id) && editing_model.as_deref() != Some(m.model_id.as_str()))
            {
                continue;
            }
            lines.push(self.quota_line(
                agent,
                peer,
                &access.outgoing,
                &scope,
                m.finite_quota_supported,
                scope_label(m.model_id.clone(), true, p.text),
                p,
                window,
                cx,
            ));
        }

        // Chosen models this machine no longer lists.
        let gone: Vec<String> = match &selection {
            ModelSelection::Selected { model_ids } => model_ids
                .iter()
                .filter(|s| !provider.models.iter().any(|m| &m.model_id == *s))
                .cloned()
                .collect(),
            ModelSelection::All => Vec::new(),
        };
        for g in gone {
            lines.push(Self::gone_model_line(
                (peer.id, &pid, &row_key),
                g,
                saving,
                &mono_family,
                p,
                cx,
            ));
        }

        let body = v_flex().children(lines.into_iter().enumerate().map(|(ix, line)| {
            div()
                .px_3()
                .py_2()
                .when(ix > 0, |el| el.border_t_1().border_color(divider))
                .child(line)
        }));
        v_flex()
            .rounded(kit::rpx(10.))
            .overflow_hidden()
            .border_1()
            .border_color(p.border)
            .bg(p.card)
            .child(summary)
            .when(open, |el| {
                el.child(header)
                    .child(body.border_t_1().border_color(divider))
            })
    }
}
