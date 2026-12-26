use super::*;

impl QmtApp {
    pub(super) fn open_models_modal(
        &mut self,
        peer: &str,
        provider: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mesh.sharing.models_modal = Some((peer.to_string(), provider.to_string()));
        self.mesh.sharing.models_query.update(cx, |s, cx| {
            s.set_value(SharedString::default(), window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    /// One checkbox row per shown model; while "All models" is on they only mirror it.
    fn share_model_rows(
        shown: &[&str],
        picked: &[String],
        all: bool,
        (peer_id, pid): (&SharedString, &SharedString),
        p: &Palette,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let hover = p.card;
        let mono = kit::mono_family(cx);
        shown
            .iter()
            .enumerate()
            .map(|(ix, &m)| {
                let on = all || picked.iter().any(|x| x == m);
                let model = SharedString::from(m.to_owned());
                let (t_peer, t_pid, t_model) = (peer_id.clone(), pid.clone(), model.clone());
                h_flex()
                    .id(kit::keyed("share-model", format!("{peer_id}/{pid}/{m}")))
                    .test_support()
                    .debug_selector(move || format!("share-model-{ix}"))
                    .gap_2p5()
                    .px_3()
                    .py_1p5()
                    .rounded(kit::rpx(8.))
                    .when(!all, |el| {
                        el.cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.edit_draft(&t_peer, cx, |d| d.toggle_model(&t_pid, &t_model));
                            }))
                    })
                    .child(kit::icon(
                        if on {
                            IconName::SquareCheckBig
                        } else {
                            IconName::Square
                        },
                        15.,
                        if all {
                            p.dim
                        } else if on {
                            p.accent
                        } else {
                            p.muted
                        },
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(mono.clone())
                            .text_sm()
                            .text_color(if all {
                                p.muted
                            } else if on {
                                p.text
                            } else {
                                p.muted
                            })
                            .child(model),
                    )
                    .into_any_element()
            })
            .collect()
    }

    /// The model picker of one shared provider: search, "All models", and
    /// one checkbox row per model. Changes go into the peer's draft.
    pub(in crate::ui) fn render_share_models_modal(
        &mut self,
        radii: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let p = *palette(cx);
        let store = self.store.read(cx);
        let (peer, provider_id) = self.mesh.sharing.models_modal.as_ref()?;
        // Without its agent or the peer's access there is nothing to pick
        // from: the dialog is closed, not just hidden.
        let Some((agent, access)) = store
            .primary_agent_id()
            .and_then(|agent| Some((agent, store.peer_sharing(agent, peer)?.access.as_ref()?)))
        else {
            self.mesh.sharing.models_modal = None;
            return None;
        };
        // Owned once: the listeners below hold them (their clones are cheap).
        let (peer_id, pid) = (
            SharedString::from(peer.clone()),
            SharedString::from(provider_id.clone()),
        );
        let peer_name = store
            .runtime(agent)
            .map_or_else(|| short_peer(&peer_id), |rt| rt.peer_name(&peer_id));
        let models: &[access::ShareableModel] = access
            .shareable_catalog
            .as_ref()
            .and_then(|c| c.iter().find(|c| c.provider_id == *pid))
            .map_or(&[], |c| c.models.as_slice());
        let grant = self
            .mesh
            .sharing
            .drafts
            .get(peer_id.as_ref())
            .map_or(&access.outgoing.grant, |d| &d.grant);
        let selection = shared(grant, &pid);
        let all = matches!(selection, Some(ModelSelection::All));
        let picked: &[String] = match selection {
            Some(ModelSelection::Selected { model_ids }) => model_ids,
            _ => &[],
        };
        let count = models.len();
        let query = self
            .mesh
            .sharing
            .models_query
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let shown: Vec<&str> = models
            .iter()
            .map(|m| m.model_id.as_str())
            .filter(|m| query.is_empty() || m.to_lowercase().contains(&query))
            .collect();

        let close = |this: &mut Self, cx: &mut Context<Self>| {
            this.mesh.sharing.models_modal = None;
            cx.notify();
        };
        let (a_peer, a_pid) = (peer_id.clone(), pid.clone());
        let all_row = h_flex()
            .id("share-models-all")
            .gap_3()
            .px_3()
            .py_2()
            .rounded(kit::rpx(8.))
            .bg(p.card)
            .cursor_pointer()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().font_medium().child("All models"))
                    .child(subtle_text(&p).child(format!(
                        "Every one of the {count}, and any {pid} adds later."
                    ))),
            )
            .child(
                kit::switch("share-models-all-switch")
                    .checked(all)
                    .small()
                    .on_click(cx.listener({
                        let (peer_id, pid) = (peer_id.clone(), pid.clone());
                        move |this, v: &bool, _, cx| {
                            let v = *v;
                            this.edit_draft(&peer_id, cx, |d| d.set_all_models(&pid, v, &[]));
                        }
                    })),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.edit_draft(&a_peer, cx, |d| d.set_all_models(&a_pid, !all, &[]));
            }));
        let rows = Self::share_model_rows(&shown, picked, all, (&peer_id, &pid), &p, cx);
        let footer_text = if all {
            format!("All {count} models")
        } else {
            format!("{} of {count} models", picked.len())
        };
        let search = h_flex()
            .debug_selector(|| "share-models-search".into())
            .pl_2p5()
            .pr_1()
            .h(kit::rpx(34.))
            .rounded(kit::rpx(10.))
            .bg(p.card)
            .border_1()
            .border_color(p.border)
            .child(kit::icon(IconName::Search, 15., p.dim))
            .child(
                kit::input(&self.mesh.sharing.models_query)
                    .appearance(false)
                    .flex_1(),
            );
        let card = v_flex()
            .id("share-models-card")
            .debug_selector(|| "share-models-card".into())
            .w(kit::rpx(520.))
            .max_w_full()
            .max_h(kit::rpx(600.))
            .min_h_0()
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
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().font_semibold().child(format!("{pid} models for {peer_name}")))
                            .child(div().text_xs().text_color(p.dim).child(
                                "Which models the peer may use. Limits are set on the provider row.",
                            )),
                    )
                    .child(
                        div()
                            .flex_none()
                            .debug_selector(|| "share-models-close".into())
                            .child(
                                kit::icon_button("share-models-close", IconName::X, "Close")
                                    .on_click(cx.listener(move |this, _, _, cx| close(this, cx))),
                            ),
                    ),
            )
            .child(v_flex().px_4().gap_2().child(all_row).child(search))
            .child(
                v_flex()
                    .id("share-models-list")
                    .debug_selector(|| "share-models-list".into())
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(
                        // A short list keeps this height where there is room.
                        v_flex()
                            .flex_none()
                            .min_h(kit::rpx(220.))
                            .px_2()
                            .py_2()
                            .children(rows)
                            .when(shown.is_empty(), |el| {
                                el.child(
                                    div()
                                        .p_6()
                                        .text_sm()
                                        .text_color(p.dim)
                                        .text_center()
                                        .child(if count == 0 {
                                            "This provider lists no models right now."
                                        } else {
                                            "No models match your search."
                                        }),
                                )
                            }),
                    )
                    .map(|el| self.smooth_scroll.region("share-models-list", el)),
            )
            .child(
                h_flex()
                    .px_4()
                    .py_3()
                    .gap_3()
                    .border_t_1()
                    .border_color(p.border)
                    .child(subtle_text(&p).flex_1().child(footer_text))
                    .child(
                        kit::flat_btn("share-models-done", true, true, &p)
                            .debug_selector(|| "share-models-done".into())
                            .child("Done")
                            .on_click(cx.listener(move |this, _, _, cx| close(this, cx))),
                    ),
            );
        Some(
            div()
                .id("scrim-share-models")
                .absolute()
                .inset_0()
                .rounded_tl(radii.top_left)
                .rounded_tr(radii.top_right)
                .rounded_bl(radii.bottom_left)
                .rounded_br(radii.bottom_right)
                .bg(black().opacity(if p.dark { 0.55 } else { 0.28 }))
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .on_click(cx.listener(move |this, _, _, cx| close(this, cx)))
                .child(
                    // Inside a window smaller than it, where the list gives way.
                    v_flex()
                        .max_w(relative(0.96))
                        .max_h(relative(0.96))
                        .child(card),
                )
                .into_any_element(),
        )
    }
}
