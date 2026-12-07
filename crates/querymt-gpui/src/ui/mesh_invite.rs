//! The Invite dialog: pick how long the link lasts, create it, then show
//! the link with a QR code and a copy command (OpenSpec change
//! `redesign-gpui-mesh-page`). The invite is single-use and carries this
//! machine's host name, so the person invited can tell what they join.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::{StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::agents::modal_scrim;
use super::mesh::{INVITE_TTLS, findable, findable_button};
use super::{QmtApp, kit};
use crate::theme::palette;

impl QmtApp {
    /// Escape or Done: the dialog closes and the created link is forgotten.
    pub(super) fn close_invite_dialog(&mut self, cx: &mut Context<Self>) -> bool {
        if !std::mem::take(&mut self.invite_form) {
            return false;
        }
        if let Some(agent) = self.store.read(cx).primary_agent() {
            self.store.update(cx, |s, cx| s.dismiss_invite(&agent, cx));
        }
        true
    }

    pub(super) fn render_invite_dialog(
        &mut self,
        radii: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.invite_form {
            return None;
        }
        let p = *palette(cx);
        let store = self.store.read(cx);
        let agent = store.primary_agent()?;
        let creating = store.is_pending(&agent, "invite");
        let rt = store.runtime(&agent);
        let url = rt.and_then(|rt| rt.last_invite.clone());
        let error = rt.and_then(|rt| rt.action_error.clone());
        let ttl = self.invite_ttl;
        let ttl_label = INVITE_TTLS
            .iter()
            .find(|(v, _)| *v == ttl)
            .map_or("", |(_, label)| *label);

        let card = self.modal_card(&p).w(px(480.));
        let card = if let Some(url) = url {
            let copied = self.copied.as_deref() == Some("mesh-invite-link");
            let copy_url = url.clone();
            card.child(
                v_flex()
                    .child(div().text_lg().font_semibold().child("Invite ready"))
                    .child(div().text_sm().text_color(p.muted).child(format!(
                        "Send this link to the machine that should join. It works once and \
                         expires in {ttl_label}."
                    ))),
            )
            .child(
                v_flex().items_center().children(
                    kit::qr_code(&url, 188.)
                        .map(|qr| div().p_2().rounded(px(10.)).bg(gpui_kit::white()).child(qr)),
                ),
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
                                cx.write_to_clipboard(ClipboardItem::new_string(copy_url.clone()));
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
                                        this.invite_ttl = v;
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
                    .child(kit::icon(IconName::CircleAlert, 15., p.danger))
                    .child(div().flex_1().min_w_0().child(err))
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
                            .primary()
                            .label("Create invite")
                            .map(|b| kit::loading_button(b, "invite-spinner", creating, 12.))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.create_invite(&agent, cx)),
                            ),
                    )),
            )
        };
        Some(self.centered(modal_scrim("scrim-invite", radii, &p), card, cx))
    }
}
