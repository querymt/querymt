//! The Invite dialog: pick how long the link lasts, create it, then show
//! the link with a QR code and a copy command (OpenSpec change
//! `redesign-gpui-mesh-page`). The invite is single-use and carries this
//! machine's host name, so the person invited can tell what they join.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::{Disableable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::agents::modal_scrim;
use super::mesh::{INVITE_TTLS, findable, findable_button};
use super::{QmtApp, kit};
use crate::theme::palette;

/// How long the shown link lasts. A pending invite shown again tells its own
/// time left, not the expiry the form has selected now.
fn invite_expiry(
    rt: Option<&crate::store::AgentRuntime>,
    url: Option<&str>,
    ttl_label: &str,
) -> String {
    rt.zip(url)
        .and_then(|(rt, url)| {
            let (id, _) = rt
                .mesh_state
                .invite_links
                .iter()
                .find(|(_, link)| *link == url)?;
            rt.mesh_state.mesh_invites.iter().find(|i| &i.id == id)
        })
        .map_or_else(
            || format!("expires in {ttl_label}"),
            |i| super::mesh::expires_label(i.expires_at),
        )
}

impl QmtApp {
    /// Escape or Done: the dialog closes and the created link is forgotten.
    pub(super) fn close_invite_dialog(&mut self, cx: &mut Context<Self>) -> bool {
        if !std::mem::take(&mut self.mesh.invite_form) {
            return false;
        }
        let agent = self.mesh.invite_agent.take();
        if let Some(agent) = agent.or_else(|| self.store.read(cx).primary_agent()) {
            self.store.update(cx, |s, cx| {
                s.dismiss_invite(&agent, cx);
                s.clear_invite_error(&agent, cx);
            });
        }
        true
    }

    pub(super) fn render_invite_dialog(
        &mut self,
        radii: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.mesh.invite_form {
            return None;
        }
        let p = *palette(cx);
        let store = self.store.read(cx);
        let agent = self
            .mesh
            .invite_agent
            .as_deref()
            .or_else(|| store.primary_agent_id())?;
        let creating = store.is_pending(agent, "invite");
        let rt = store.runtime(agent);
        let url = rt.and_then(|rt| rt.mesh_state.last_invite.as_deref());
        let error = rt.and_then(|rt| rt.mesh_state.invite_error.as_deref());
        let ttl = self.mesh.invite_ttl;
        let ttl_label = INVITE_TTLS
            .iter()
            .find(|(v, _)| *v == ttl)
            .map_or("", |(_, label)| *label);
        let expiry = invite_expiry(rt, url, ttl_label);

        let card = self.modal_card(&p).w(px(480.));
        let card = if let Some(url) = url {
            let copied = self.copied.as_deref() == Some("mesh-invite-link");
            // Owned once, for the text and the Copy action.
            let url = SharedString::from(url.to_owned());
            let copy_url = url.clone();
            card.child(
                v_flex()
                    .child(div().text_lg().font_semibold().child("Invite ready"))
                    .child(div().text_sm().text_color(p.muted).child(format!(
                        "Send this link to the machine that should join. It works once and \
                         {expiry}."
                    ))),
            )
            .child(
                v_flex()
                    .items_center()
                    .children(kit::qr_code(&url, 188.).map(|qr| {
                        div()
                            .debug_selector(|| "invite-qr".into())
                            .p_2()
                            .rounded(px(10.))
                            .bg(gpui_kit::white())
                            .child(qr)
                    })),
            )
            .child(
                div()
                    .text_xs()
                    .font_family(kit::mono_family(cx))
                    .text_color(p.muted)
                    .truncate()
                    .child(url),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(findable(
                        kit::flat_btn("invite-copy", true, false, &p)
                            .debug_selector(move || {
                                if copied {
                                    "invite-copied"
                                } else {
                                    "invite-copy"
                                }
                                .into()
                            })
                            .child(kit::icon(
                                if copied {
                                    IconName::Check
                                } else {
                                    IconName::Copy
                                },
                                14.,
                                if copied { p.success } else { p.text },
                            ))
                            .child(if copied { "Copied" } else { "Copy link" })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    copy_url.to_string(),
                                ));
                                this.flash_copied("mesh-invite-link".into(), cx);
                            })),
                    ))
                    .child(kit::button("invite-done").primary().label("Done").on_click(
                        cx.listener(|this, _, _, cx| {
                            this.close_invite_dialog(cx);
                            cx.notify();
                        }),
                    )),
            )
        } else {
            card.child(
                v_flex()
                    .child(div().text_lg().font_semibold().child("Invite a machine"))
                    .child(div().text_sm().text_color(p.muted).child(
                        "Creates a link for one machine. It opens the link to join this mesh.",
                    )),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(div().text_sm().font_medium().child("Expires after"))
                    .child(
                        kit::segment_bar(&p).children(INVITE_TTLS.iter().enumerate().map(
                            |(ix, (v, label))| {
                                let v: &'static str = v;
                                kit::segment(("ttl", ix), ttl == v, &p)
                                    .flex_1()
                                    .label(*label)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.mesh.invite_ttl = v;
                                        cx.notify();
                                    }))
                            },
                        )),
                    ),
            )
            .children(error.map(|err| {
                h_flex()
                    .gap_2()
                    .items_start()
                    .text_sm()
                    .text_color(p.danger)
                    .debug_selector(|| "invite-error".into())
                    .child(kit::icon(IconName::CircleAlert, 15., p.danger))
                    .child(div().flex_1().min_w_0().child(err.to_owned()))
            }))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        kit::button("invite-cancel")
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.close_invite_dialog(cx);
                                cx.notify();
                            })),
                    )
                    .child(findable_button(
                        "invite-create-target",
                        kit::button("invite-create")
                            .debug_selector(|| "invite-create".into())
                            .primary()
                            .label("Create invite")
                            .map(|b| kit::loading_button(b, "invite-spinner", creating, 12.))
                            .disabled(creating)
                            .on_click(cx.listener({
                                let agent = agent.to_owned();
                                move |this, _, _, cx| this.create_invite(&agent, cx)
                            })),
                    )),
            )
        };
        Some(self.centered(modal_scrim("scrim-invite", radii, &p), card, cx))
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};
    use serde_json::{Value, json};

    use super::super::{Page, QmtApp};
    use crate::store::MeshStatus;

    struct Rig {
        handle: AnyWindowHandle,
        app: Entity<QmtApp>,
        rpc: std::rc::Rc<crate::rpc::RpcClient>,
        requests: async_channel::Receiver<String>,
    }

    /// The Invite dialog open on a mesh-on agent whose host name is
    /// `studio.local`.
    fn rig(cx: &mut TestAppContext) -> Rig {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut store = crate::store::automations::schedule_ui_fixture();
        let (rpc, requests) = store.rpc_for_test("test-agent");
        let rt = store.runtime_mut_for_test("test-agent");
        rt.connection.state = crate::store::ConnState::Connected;
        rt.connection.capabilities = Some(json!({ "features": { "mesh": true } }));
        rt.mesh_state.mesh = Some(MeshStatus {
            enabled: true,
            hostname: Some("studio.local".into()),
            ..Default::default()
        });
        let (handle, app) = cx.update(|cx| {
            let store = cx.new(|_| store);
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| QmtApp::new(store, window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.go(Page::Mesh, cx);
                app.open_invite_dialog("test-agent", cx);
            });
            window.render_frame(cx);
        })
        .unwrap();
        Rig {
            handle,
            app,
            rpc,
            requests,
        }
    }

    fn click(cx: &mut TestAppContext, r: &Rig, id: &'static str) {
        let mut vcx = gpui_kit::VisualTestContext::from_window(r.handle, cx);
        let at = vcx
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("{id} is drawn"))
            .center();
        vcx.simulate_click(at, gpui_kit::Modifiers::none());
        vcx.run_until_parked();
        vcx.update(|window, cx| window.render_frame(cx));
    }

    fn drawn(cx: &mut TestAppContext, r: &Rig, id: &'static str) -> bool {
        gpui_kit::VisualTestContext::from_window(r.handle, cx)
            .debug_bounds(id)
            .is_some()
    }

    /// The next create request (page reads that went out before are skipped).
    fn request(r: &Rig) -> Value {
        loop {
            let v: Value =
                serde_json::from_str(&r.requests.try_recv().expect("a request")).unwrap();
            if v["method"] == "_querymt/mesh/createInvite" {
                return v;
            }
        }
    }

    fn reply(cx: &mut TestAppContext, r: &Rig, id: &Value, message: Value) {
        let mut m = json!({ "id": id });
        let key = if message.get("code").is_some() {
            "error"
        } else {
            "result"
        };
        m[key] = message;
        r.rpc.handle(&m.to_string());
        cx.run_until_parked();
        cx.update_window(r.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
    }

    #[gpui_kit::test]
    fn mesh_invite_creating_shows_link_qr_and_copy(cx: &mut TestAppContext) {
        let r = rig(cx);
        assert!(drawn(cx, &r, "invite-create"));
        assert!(!drawn(cx, &r, "invite-qr"));
        click(cx, &r, "invite-create");
        let create = request(&r);
        assert_eq!(create["method"], "_querymt/mesh/createInvite");
        assert_eq!(
            create["params"],
            json!({ "ttl": "24h", "max_uses": 1, "mesh_name": "studio.local" })
        );
        // Busy: pressing again sends nothing, and the choices stay.
        click(cx, &r, "invite-create");
        assert!(
            std::iter::from_fn(|| r.requests.try_recv().ok()).all(|m| !m.contains("createInvite")),
            "no second request"
        );
        reply(
            cx,
            &r,
            &create["id"],
            json!({ "url": "qmt://mesh/join/ABCDEFGH", "invite_id": "i1" }),
        );
        assert!(drawn(cx, &r, "invite-qr"), "the QR code is visible");
        assert!(drawn(cx, &r, "invite-copy"), "Copy link");
    }

    #[gpui_kit::test]
    fn mesh_invite_copying_the_link_says_copied(cx: &mut TestAppContext) {
        let r = rig(cx);
        click(cx, &r, "invite-create");
        let create = request(&r);
        reply(
            cx,
            &r,
            &create["id"],
            json!({ "url": "qmt://mesh/join/ABCDEFGH", "invite_id": "i1" }),
        );
        click(cx, &r, "invite-copy");
        assert!(drawn(cx, &r, "invite-copied"), "the control reads Copied");
        let copied = cx.update(|cx| cx.read_from_clipboard().and_then(|c| c.text()));
        assert_eq!(copied.as_deref(), Some("qmt://mesh/join/ABCDEFGH"));
    }

    #[gpui_kit::test]
    fn mesh_invite_failure_shows_in_place_and_keeps_the_choices(cx: &mut TestAppContext) {
        let r = rig(cx);
        cx.update(|cx| r.app.update(cx, |app, _| app.mesh.invite_ttl = "168h"));
        click(cx, &r, "invite-create");
        let create = request(&r);
        assert_eq!(create["params"]["ttl"], "168h");
        reply(
            cx,
            &r,
            &create["id"],
            json!({ "code": -32000, "message": "mesh is full" }),
        );
        assert!(drawn(cx, &r, "invite-error"), "the reason is in the dialog");
        assert!(drawn(cx, &r, "invite-create"), "Create invite is back");
        assert_eq!(cx.update(|cx| r.app.read(cx).mesh.invite_ttl), "168h");
        // The page banner stays out of it.
        let banner = cx.update(|cx| {
            r.app
                .read(cx)
                .store
                .read(cx)
                .runtime("test-agent")
                .unwrap()
                .action_error
                .clone()
        });
        assert_eq!(banner, None);
    }

    #[gpui_kit::test]
    fn mesh_invite_a_pending_row_shows_its_link_again(cx: &mut TestAppContext) {
        let r = rig(cx);
        click(cx, &r, "invite-create");
        let create = request(&r);
        reply(
            cx,
            &r,
            &create["id"],
            json!({ "url": "qmt://mesh/join/ABCDEFGH", "invite_id": "i1" }),
        );
        // Closed, then re-opened from the row of that invite.
        cx.update(|cx| r.app.update(cx, |app, cx| app.close_invite_dialog(cx)));
        let shown = cx.update(|cx| {
            r.app.update(cx, |app, cx| {
                app.show_invite_link("test-agent", "i1", cx);
                app.mesh.invite_form
            })
        });
        assert!(shown);
        cx.update_window(r.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert!(drawn(cx, &r, "invite-qr"));
        // An older invite has no link: nothing opens.
        cx.update(|cx| r.app.update(cx, |app, cx| app.close_invite_dialog(cx)));
        let opened = cx.update(|cx| {
            r.app.update(cx, |app, cx| {
                app.show_invite_link("test-agent", "older", cx);
                app.mesh.invite_form
            })
        });
        assert!(!opened);
    }

    #[gpui_kit::test]
    fn mesh_invite_shown_again_tells_its_own_expiry(cx: &mut TestAppContext) {
        let r = rig(cx);
        cx.update(|cx| {
            r.app.update(cx, |app, cx| {
                app.store.update(cx, |s, _| {
                    let rt = s.runtime_mut_for_test("test-agent");
                    rt.mesh_state
                        .invite_links
                        .insert("i1".into(), "qmt://mesh/join/A".into());
                    rt.mesh_state
                        .mesh_invites
                        .push(crate::store::types::mesh::MeshInvite {
                            id: "i1".into(),
                            mesh_name: Some("studio.local".into()),
                            expires_at: crate::util::now_ms() / 1000. + 5. * 3600. + 60.,
                            max_uses: 1,
                            uses_remaining: 1,
                            status: "pending".into(),
                            created_at: 0.,
                        });
                })
            })
        });
        cx.update(|cx| {
            let store = r.app.read(cx).store.read(cx);
            let rt = store.runtime("test-agent");
            // The form now says 7 days; the invite shown again has 5 hours.
            assert_eq!(
                super::invite_expiry(rt, Some("qmt://mesh/join/A"), "7 days"),
                "expires in 5h"
            );
            // A link just created (not listed yet) uses the chosen expiry.
            assert_eq!(
                super::invite_expiry(rt, Some("qmt://mesh/join/B"), "24 hours"),
                "expires in 24 hours"
            );
        });
    }
}
