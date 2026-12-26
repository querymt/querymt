use super::*;

/// Desktop `.copy-chip-copied`: an accent check + "copied" laid over the chip,
/// at least as wide as it (so it hides the label), growing if the label is shorter.
pub(super) fn copied_badge(p: &Palette) -> Div {
    h_flex()
        .absolute()
        .top_0()
        .bottom_0()
        .left_0()
        .min_w_full()
        .px_1()
        .gap_1()
        .justify_center()
        .rounded(kit::rpx(4.))
        .bg(p.card)
        .text_color(p.text)
        .whitespace_nowrap()
        .child(kit::icon(IconName::Check, 11., p.accent))
        .child("copied")
}

/// Tooltip of a click-to-copy target: the value muted (monospace for IDs)
/// above the hint; just "Copied" while the copy feedback shows (`value: None`).
pub(super) fn copy_tooltip(
    value: Option<String>,
    hint: &'static str,
    dim: Hsla,
    mono: Option<SharedString>,
) -> Tooltip {
    Tooltip::element(move |_, _| match &value {
        Some(v) => v_flex()
            .max_w(kit::rpx(kit::TOOLTIP_MAX_W))
            .gap_0p5()
            .child(
                div()
                    .text_color(dim)
                    .when_some(mono.clone(), |el, family| el.font_family(family).text_xs())
                    .child(v.clone()),
            )
            .child(div().child(hint))
            .into_any_element(),
        None => div().child("Copied").into_any_element(),
    })
}

/// A prompt that failed, as a card under it (like the old desktop app's): a
/// calm warning tone, the title by kind, the provider's own words with the
/// model, a hint for what to do, the raw error behind "Details", then
/// Retry, Dismiss, and the two copies (message; message with details).
pub(super) fn render_failure(
    item: &Item,
    client_prompt_id: &str,
    failure: &crate::session::failure::PromptFailure,
    rc: &RenderCtx,
) -> AnyElement {
    let p = &rc.p;
    let key = item.key.clone();
    let open = rc.expanded.contains(&key);
    let tone = p.warn;
    let copy_btn = |which: &'static str, label: &'static str, text: String| {
        let copy_key = format!("{key}#{which}");
        let copied = rc.copied.as_deref() == Some(copy_key.as_str());
        let weak = rc.weak.clone();
        // Two copies side by side: each says which it is.
        kit::flat_btn(
            SharedString::from(format!("failure-copy-{which}-{key}")),
            true,
            true,
            p,
        )
        .text_xs()
        .text_color(p.muted)
        .child(kit::icon(
            if copied {
                IconName::Check
            } else {
                IconName::Copy
            },
            12.,
            p.muted,
        ))
        .child(if copied { "Copied" } else { label })
        .debug_selector(move || format!("failure-copy-{which}"))
        .on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            let key = copy_key.clone();
            let _ = weak.update(cx, |this, cx| this.flash_copied(key, cx));
        })
    };
    let retry = {
        let (weak, id) = (rc.weak.clone(), client_prompt_id.to_owned());
        let enabled = !rc.running;
        let btn = if failure.retryable {
            kit::action_btn("failure-retry", enabled, true, p)
        } else {
            kit::flat_btn("failure-retry", enabled, true, p)
        };
        btn.debug_selector(|| "failure-retry".into())
            .child(kit::icon(
                IconName::RotateCcw,
                13.,
                if failure.retryable { p.text } else { p.muted },
            ))
            .child("Retry")
            .when(enabled, |el| {
                el.on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| this.retry_failed(&id, cx));
                })
            })
    };
    let dismiss = {
        let (weak, id) = (rc.weak.clone(), client_prompt_id.to_owned());
        kit::flat_btn("failure-dismiss", true, true, p)
            .debug_selector(|| "failure-dismiss".into())
            .child("Dismiss")
            .on_click(move |_, _, cx| {
                let _ = weak.update(cx, |this, cx| this.dismiss_failure(&id, cx));
            })
    };
    let details_toggle = {
        let (weak, toggle) = (rc.weak.clone(), key.clone());
        h_flex()
            .id(SharedString::from(format!("failure-details-{key}")))
            .debug_selector(|| "failure-details-toggle".into())
            .gap_1()
            .cursor_pointer()
            .text_xs()
            .text_color(p.dim)
            .hover(|s| s.text_color(p.muted))
            .child(kit::icon(
                if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                },
                12.,
                p.dim,
            ))
            .child("Details")
            .on_click(move |_, _, cx| toggle_expanded(&weak, toggle.clone(), cx))
    };
    let model = match (&failure.model, &failure.provider) {
        (Some(model), Some(provider)) => Some(format!("{model} · {provider}")),
        (Some(model), None) => Some(model.clone()),
        (None, Some(provider)) => Some(provider.clone()),
        (None, None) => None,
    };
    h_flex()
        .debug_selector(|| "prompt-failure".into())
        .w_full()
        .items_start()
        .gap_3()
        .px_4()
        .py_3()
        .rounded(kit::rpx(12.))
        .bg(tone.opacity(0.07))
        .border_1()
        .border_color(tone.opacity(0.22))
        .child(
            div()
                .pt(kit::rpx(1.))
                .child(kit::icon(IconName::TriangleAlert, 16., tone)),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1p5()
                .child(
                    h_flex()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .font_semibold()
                                .child(failure.title()),
                        )
                        .children(model.map(|m| {
                            div()
                                .flex_none()
                                .text_xs()
                                .font_family(rc.mono.clone())
                                .text_color(p.dim)
                                .child(m)
                        })),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(p.text)
                        .whitespace_normal()
                        .child(failure.summary()),
                )
                .children(
                    failure
                        .kind
                        .hint()
                        .map(|hint| div().text_xs().text_color(p.muted).child(hint)),
                )
                .child(details_toggle)
                .when(open, |el| {
                    el.child(
                        code_block(failure.details.clone(), p, &rc.mono, rc.mono_scale)
                            .debug_selector(|| "failure-details".into()),
                    )
                })
                .child(
                    h_flex()
                        .pt_1()
                        .gap_2()
                        .child(retry)
                        .child(dismiss)
                        .child(div().flex_1())
                        .child(copy_btn("message", "Copy", failure.clipboard(false)))
                        .child(copy_btn(
                            "details",
                            "Copy with details",
                            failure.clipboard(true),
                        )),
                ),
        )
        .into_any_element()
}

/// `expanded` key of a message's front-matter panel.
pub(super) fn front_matter_key(item_key: &str) -> String {
    format!("front-matter:{item_key}")
}

/// Expansion key of a prompt command's "Show prompt" toggle.
pub(super) fn expansion_key(item_key: &str) -> String {
    format!("expansion:{item_key}")
}

/// The prompt a slash command expanded to: what the model received. Plain
/// text in the mono face, under the bubble.
pub(super) fn render_expansion(item_key: &str, expansion: &str, rc: &RenderCtx) -> AnyElement {
    let p = &rc.p;
    div()
        .id(SharedString::from(format!("uexpansion-{item_key}")))
        .debug_selector(|| "user-command-expansion".into())
        .min_w_0()
        .px_3p5()
        .py_2()
        .rounded(kit::rpx(10.))
        .bg(p.card)
        .border_1()
        .border_color(p.border)
        .font_family(rc.mono.clone())
        .text_size(rc.mono_px(12.))
        .text_color(p.muted)
        .child(expansion.to_owned())
        .into_any_element()
}

/// Beside the toggle of an agent-message header, open or not.
const HEADER_LABEL: &str = "Front matter attached";

/// The button that shows and hides a message's front matter (developer mode).
fn front_matter_toggle(item_key: &str, open: bool) -> Button {
    let label = if open {
        "Hide metadata"
    } else {
        "Show metadata"
    };
    kit::icon_button(
        SharedString::from(format!("ufm-{item_key}")),
        IconName::Braces,
        label,
    )
    .xsmall()
    .selected(open)
}

/// [`front_matter_toggle`] of an agent-message header, which says in words
/// what it opens: `header_block`.
pub(super) fn header_toggle(item_key: &str, open: bool, p: &Palette) -> Button {
    front_matter_toggle(item_key, open)
        .accessibility_label(HEADER_LABEL)
        .aria_expanded(open)
        .child(
            div()
                .debug_selector(|| "reply-header-label".into())
                .text_color(p.dim)
                .child(HEADER_LABEL),
        )
}

/// An agent-message header under its toggle. Find does not count it, so it
/// is not highlighted there either.
pub(super) fn header_block(
    item_key: &str,
    front: &crate::util::FrontMatter,
    md: &md::Kept,
    p: &Palette,
) -> Div {
    div()
        .min_w_0()
        .text_sm()
        .child(front_matter_yaml(item_key, front, md, p).unsearched())
}

/// Front matter of a message as highlighted YAML, with its own copy
/// button (desktop `SessionMessageMetadata`).
pub(super) fn render_front_matter(
    item_key: &str,
    front: &crate::util::FrontMatter,
    rc: &RenderCtx,
) -> AnyElement {
    // Width comes from the column shared with the message bubble.
    v_flex()
        .w_full()
        .min_w_0()
        .gap_1()
        .child(
            div()
                .text_xs()
                .text_color(rc.p.dim)
                .child("Message metadata"),
        )
        .child(
            div()
                .min_w_0()
                .text_sm()
                .child(front_matter_yaml(item_key, front, &rc.md, &rc.p)),
        )
        .into_any_element()
}

fn front_matter_yaml(
    item_key: &str,
    front: &crate::util::FrontMatter,
    md: &md::Kept,
    p: &Palette,
) -> md::KeptMarkdown {
    // A fenced YAML block in the transcript's Markdown: the native code
    // block gives selection, highlighting and the header copy button, as
    // in replies. The fence outruns any backtick run in the YAML.
    let source = fenced("yaml", front.yaml.trim_end());
    md.markdown(format!("ufm-md-{item_key}"), source, p)
}

/// `code` as a Markdown fenced block whose fence outruns any backtick run
/// inside it, so the code cannot close it early.
pub(super) fn fenced(lang: &str, code: &str) -> String {
    let longest = code.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat((longest + 1).max(3));
    format!("{fence}{lang}\n{code}\n{fence}")
}

pub(super) fn toggle_expanded(weak: &WeakEntity<SessionPane>, key: String, cx: &mut App) {
    let _ = weak.update(cx, |this, cx| {
        // Inspecting a block is a reading action, not new content to follow.
        this.transcript.list.pause_following_tail();
        if !this.items.expanded.remove(&key) {
            this.items.expanded.insert(key);
        }
        cx.notify();
    });
}

/// Hover group of the turn a compact pane shows its response actions for.
pub(super) fn turn_group(ix: usize) -> SharedString {
    SharedString::from(format!("turn-{ix}"))
}

/// Copy / time / change-stats row under the last block of a turn (desktop "response actions").
pub(super) fn turn_actions(ix: usize, item: &Item, end: TurnEnd, rc: &RenderCtx) -> AnyElement {
    let p = &rc.p;
    let copied = rc.copied.as_deref() == Some(item.key.as_str());
    let (adds, dels, files) = end.changes;
    let key = item.key.clone();
    let weak = rc.weak.clone();
    let user = rc.turn_user.get(&ix).filter(|_| rc.undo.ready);
    let undo_to = user.filter(|u| rc.undo.targets.contains(*u)).cloned();
    let redo = user.is_some_and(|u| rc.undo.redo.as_ref() == Some(u));
    let fork = rc.fork_points.contains(&ix);
    let diff_open = rc.diff_open == Some(ix);
    let live = rc.live_turn(ix);
    // Compact: the buttons wait for the pointer over the turn (the change
    // pill stays, it is information).
    let hover_only = rc.density.hover_actions() && !copied;
    let buttons = h_flex()
        .gap_1()
        .when(!live, |el| {
            el.child(
                kit::icon_button(
                    SharedString::from(format!("copy-{}", item.key)),
                    if copied {
                        IconName::Check
                    } else {
                        IconName::Copy
                    },
                    if copied { "Copied" } else { "Copy response" },
                )
                .xsmall()
                .on_click(move |_, _, cx| {
                    let key = key.clone();
                    let _ = weak.update(cx, |this, cx| this.copy_turn(ix, key, cx));
                }),
            )
        })
        .when_some(undo_to, |el, message_id| {
            let weak = rc.weak.clone();
            el.child(
                kit::icon_button(
                    SharedString::from(format!("undo-{}", item.key)),
                    IconName::Undo2,
                    "Undo workspace to this prompt",
                )
                .xsmall()
                .on_click(move |_, _, cx| {
                    let message_id = message_id.clone();
                    let _ = weak.update(cx, |this, cx| this.request_undo(message_id, cx));
                }),
            )
        })
        .when(redo, |el| {
            let weak = rc.weak.clone();
            el.child(
                kit::icon_button(
                    SharedString::from(format!("redo-{}", item.key)),
                    IconName::Redo2,
                    "Redo workspace changes for this turn",
                )
                .xsmall()
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| this.redo(cx));
                }),
            )
        })
        .when(fork, |el| {
            let weak = rc.weak.clone();
            el.child(
                kit::icon_button(
                    SharedString::from(format!("fork-{}", item.key)),
                    IconName::GitFork,
                    "Fork into a new session from this response",
                )
                .xsmall()
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| this.request_fork_at(ix, cx));
                }),
            )
        })
        .when(hover_only, |el| {
            el.invisible().group_hover(turn_group(ix), |s| s.visible())
        });
    h_flex()
        .gap_1()
        .pl_1()
        .pt_0p5()
        .text_color(p.muted)
        .child(buttons)
        .children(
            end.finished
                .filter(|_| !live)
                .map(|finished| times::answer_times(item, finished, rc)),
        )
        .child(div().flex_1())
        .when(adds > 0 || dels > 0, |el| {
            // Desktop `.session-turn-diff-pill`: 0.28rem/0.5rem padding,
            // 0.68rem mono at line-height 1, 0.35rem gap, 13px icon. It
            // opens (and closes) the turn diff panel.
            let (weak, hover) = (rc.weak.clone(), p.card_hover);
            let plural = |n: usize, one: &str, many: &str| {
                format!("{n} {}", if n == 1 { one } else { many })
            };
            let tip = format!(
                "Turn changes: {} added, {} deleted{}",
                plural(adds, "line", "lines"),
                plural(dels, "line", "lines"),
                if files > 0 {
                    format!(", {} changed", plural(files, "file", "files"))
                } else {
                    String::new()
                }
            );
            let pill = h_flex()
                .id(SharedString::from(format!("diff-pill-{}", item.key)))
                .debug_selector(|| format!("diff-pill-{ix}"))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .when(diff_open, |el| el.bg(hover))
                .tooltip(move |window, cx| kit::wrap_tip(tip.clone()).build(window, cx))
                .on_mouse_down(MouseButton::Left, kit::claim_press)
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| this.toggle_turn_diff(ix, cx));
                })
                .flex_none()
                .gap(kit::rpx(5.6))
                .px(kit::rpx(8.))
                .py(kit::rpx(4.5))
                .rounded_full()
                .bg(p.chip)
                .font_family(rc.mono.clone())
                .text_size(rc.mono_px(10.9))
                .line_height(rc.mono_px(10.9))
                .font_semibold()
                .text_color(p.dim)
                .child(kit::icon(IconName::Diff, 13., p.dim))
                .when(files > 0, |el| {
                    el.child(div().text_color(p.muted).child(files.to_string()))
                })
                .child(div().text_color(p.success).child(format!("+{adds}")))
                .when(dels > 0, |el| {
                    el.child(div().text_color(p.danger).child(format!("-{dels}")))
                })
                // Desktop: the arrow turns around, in the accent, while open.
                .child(if diff_open {
                    kit::icon(IconName::ArrowDownLeft, 12., p.accent)
                } else {
                    kit::icon(IconName::ArrowUpRight, 12., p.dim)
                });
            // A film clip clicks the pill through this wrapper (a plain id
            // is not found by `find`); layout is unchanged outside tests.
            #[cfg(test)]
            let pill = {
                use gpui_kit::test::TestSupportExt as _;
                div().id("turn-diff-pill").test_support().child(pill)
            };
            el.child(pill)
        })
        .into_any_element()
}

/// Image thumbnail or file card for an attachment of a user message (desktop
/// `SessionAttachmentPreview`).
pub(super) fn render_user_attachment(
    key: &str,
    ix: usize,
    a: &UserAttachment,
    rc: &RenderCtx,
) -> AnyElement {
    let p = &rc.p;
    let tip = match a.size {
        Some(size) => format!("{} · {}", a.name, human_size(size)),
        None => a.name.clone(),
    };
    let id = SharedString::from(format!("uatt-{key}-{ix}"));
    let image = preview::user_attachment_image(a);
    let frame = div()
        .id(id)
        .flex_none()
        .rounded(kit::rpx(10.))
        .border_1()
        .border_color(p.border)
        .bg(p.card)
        .overflow_hidden()
        .tooltip(move |window, cx| kit::wrap_tip(tip.clone()).build(window, cx));
    match image {
        // Click opens the lightbox over every image of the session.
        Some(image) => {
            let (weak, key, hover) = (rc.weak.clone(), key.to_string(), p.accent);
            frame
                .size(kit::rpx(48.))
                .cursor_pointer()
                .hover(move |s| s.border_color(hover))
                .on_click(move |_, _window, cx| {
                    let _ = weak.update(cx, |this, cx| this.open_chat_image(&key, ix, cx));
                })
                .child(
                    img(image)
                        .size_full()
                        .rounded(kit::rpx(9.))
                        .object_fit(ObjectFit::Cover),
                )
                .into_any_element()
        }
        None => frame
            .h_flex()
            .gap_2()
            .px_2p5()
            .py_1p5()
            .max_w(kit::rpx(240.))
            .text_xs()
            .child(kit::icon(
                if a.is_image() {
                    IconName::Image
                } else {
                    IconName::FileText
                },
                14.,
                p.muted,
            ))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_medium()
                    .child(a.name.clone()),
            )
            .when_some(a.size, |el, size| {
                el.child(div().flex_none().text_color(p.dim).child(human_size(size)))
            })
            .into_any_element(),
    }
}

/// A message the user sent: its attachments, the front-matter panel, the bubble
/// (or a command's name and arguments) and the hover actions.
fn render_user_message(
    item: &Item,
    (text, attachments, local, command): (
        &String,
        &Vec<UserAttachment>,
        &bool,
        &Option<crate::session::UserCommand>,
    ),
    rc: &RenderCtx,
) -> AnyElement {
    let p = &rc.p;
    let copied = rc.copied.as_deref() == Some(item.key.as_str());
    let group = SharedString::from(format!("ug-{}", item.key));
    let (key, weak, text2) = (item.key.clone(), rc.weak.clone(), text.clone());
    // Front matter (often from automated messages) stays out of the
    // bubble; a toggle beside Copy shows it as YAML.
    // The toggle is a developer tool (desktop `SessionTurn`).
    let front =
        crate::util::split_front_matter(text).and_then(|(front, _)| rc.developer.then_some(front));
    let hover_fg = p.text;
    let fm_open = front.is_some() && rc.expanded.contains(&front_matter_key(&item.key));
    // The same text find searches (`find::views_of`): for a command,
    // the arguments; `/name` is drawn apart.
    let text = match command {
        Some(command) => command.arguments.clone(),
        None => find::user_body(text).to_string(),
    };
    let expansion_key = expansion_key(&item.key);
    let expansion_open = command.is_some() && rc.expanded.contains(&expansion_key);
    let has_body = command.is_some() || !text.is_empty();
    v_flex()
        .group(group.clone())
        .w_full()
        .items_end()
        .pt_2()
        .gap_1p5()
        .when(!attachments.is_empty(), |el| {
            el.child(
                h_flex()
                    .max_w(relative(0.86))
                    .flex_wrap()
                    .justify_end()
                    .gap_1p5()
                    .when(*local, |el| el.opacity(0.7))
                    .children(
                        attachments
                            .iter()
                            .enumerate()
                            .map(|(ix, a)| render_user_attachment(&item.key, ix, a, rc)),
                    ),
            )
        })
        // Metadata reads before the message it describes. One column
        // holds both and stretches them to the wider one, so the
        // panel and the bubble share their width.
        .when(has_body || attachments.is_empty() || fm_open, |el| {
            el.child(
                v_flex()
                    .max_w(relative(0.86))
                    .min_w_0()
                    .items_stretch()
                    .gap_1p5()
                    .when_some(front.clone().filter(|_| fm_open), |el, front| {
                        el.child(render_front_matter(&item.key, &front, rc))
                    })
                    .when(has_body || attachments.is_empty(), |el| {
                        el.child(
                            // Right-aligned and tinted with the
                            // accent; the HUD's is a full pill.
                            prose(
                                div()
                                    .min_w_0()
                                    .px_3p5()
                                    .py(kit::rpx(if rc.density.is_compact() { 6. } else { 8. }))
                                    .rounded(kit::rpx(rc.density.bubble_radius()))
                                    .bg(p.accent_dim),
                                rc.density,
                            )
                            .when(*local, |el| el.opacity(0.7))
                            .when(!has_body, |el| {
                                el.text_color(p.dim).child("No message body")
                            })
                            // A prompt command: `/name` in the
                            // mono face, then what followed it.
                            .when_some(command.as_ref(), |el, command| {
                                el.child(
                                    h_flex()
                                        .min_w_0()
                                        .items_start()
                                        .gap_x_1p5()
                                        .child(
                                            div()
                                                .debug_selector(|| "user-command-name".into())
                                                .flex_none()
                                                .font_family(rc.mono.clone())
                                                .child(format!("/{}", command.name)),
                                        )
                                        .when(!text.is_empty(), |el| {
                                            el.child(
                                                div().min_w_0().flex_1().child(
                                                    rc.md
                                                        .markdown(
                                                            find::user_view_id(&item.key),
                                                            text.clone(),
                                                            p,
                                                        )
                                                        .session_references(rc.references.clone())
                                                        .quotable(
                                                            rc.quotable.then(|| rc.weak.clone()),
                                                        ),
                                                ),
                                            )
                                        }),
                                )
                            })
                            // Markdown like the desktop app's user messages.
                            .when(
                                command.is_none() && !text.is_empty(),
                                |el| {
                                    el.min_w_0().child(
                                        rc.md
                                            .markdown(
                                                find::user_view_id(&item.key),
                                                text.clone(),
                                                p,
                                            )
                                            .session_references(rc.references.clone())
                                            .quotable(rc.quotable.then(|| rc.weak.clone())),
                                    )
                                },
                            ),
                        )
                    })
                    // What the model received, on demand.
                    .when_some(
                        command.as_ref().filter(|_| expansion_open),
                        |el, command| el.child(render_expansion(&item.key, &command.expansion, rc)),
                    ),
            )
        })
        // Copy shows with the pointer on the message; its time always does.
        .child(
            h_flex()
                .h(kit::rpx(26.))
                .pr_1()
                .gap_1()
                .child(
                    h_flex()
                        .gap_0p5()
                        .invisible()
                        .group_hover(group, |s| s.visible())
                        .when(copied || fm_open || expansion_open, |el| el.visible())
                        .when(command.is_some(), |el| {
                            let (weak, key) = (rc.weak.clone(), expansion_key.clone());
                            el.child(
                                h_flex()
                                    .id(SharedString::from(format!("uexp-{}", item.key)))
                                    .debug_selector(|| "user-command-toggle".into())
                                    .gap_0p5()
                                    .px_1()
                                    .rounded(kit::rpx(4.))
                                    .cursor_pointer()
                                    .text_xs()
                                    .text_color(p.dim)
                                    .hover(move |s| s.text_color(hover_fg))
                                    .child(if expansion_open {
                                        "Hide prompt"
                                    } else {
                                        "Show prompt"
                                    })
                                    .on_click(move |_, _, cx| {
                                        toggle_expanded(&weak, key.clone(), cx)
                                    }),
                            )
                        })
                        .when(front.is_some(), |el| {
                            let (weak, key) = (rc.weak.clone(), front_matter_key(&item.key));
                            el.child(
                                front_matter_toggle(&item.key, fm_open).on_click(
                                    move |_, _, cx| toggle_expanded(&weak, key.clone(), cx),
                                ),
                            )
                        })
                        .child(
                            kit::icon_button(
                                SharedString::from(format!("ucopy-{}", item.key)),
                                if copied {
                                    IconName::Check
                                } else {
                                    IconName::Copy
                                },
                                if copied { "Copied" } else { "Copy prompt" },
                            )
                            .xsmall()
                            .debug_selector(|| "user-copy".into())
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(text2.clone()));
                                let key = key.clone();
                                let _ = weak.update(cx, |this, cx| this.flash_copied(key, cx));
                            }),
                        ),
                )
                .children(times::user_times(item, rc)),
        )
        .into_any_element()
}

pub(super) fn render_item(ix: usize, item: &Item, rc: &RenderCtx) -> AnyElement {
    let p = &rc.p;
    // Response actions appear once the turn has settled, like the desktop app.
    let actions = turn_actions_of(ix, rc);
    let body = match &item.kind {
        ItemKind::User {
            text,
            attachments,
            local,
            command,
        } => render_user_message(item, (text, attachments, local, command), rc),
        ItemKind::Agent { .. } => agent_message(ix, item, actions, rc).into_any_element(),
        ItemKind::Work(entries) => v_flex()
            .w_full()
            .when(rc.density.hover_actions(), |el| el.group(turn_group(ix)))
            .child(render_work(ix, item, entries, rc))
            .when_some(actions, |el, end| el.child(turn_actions(ix, item, end, rc)))
            .into_any_element(),
        // A limit or refusal that needs words, not a red line: a soft card.
        ItemKind::Notice { text, detail, .. } if !detail.is_empty() => h_flex()
            .w_full()
            .items_start()
            .gap_3()
            .px_4()
            .py_3()
            .rounded(kit::rpx(12.))
            .bg(p.warn.opacity(0.08))
            .border_1()
            .border_color(p.warn.opacity(0.25))
            .child(
                div()
                    .pt(kit::rpx(1.))
                    .child(kit::icon(IconName::Gauge, 16., p.warn)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(div().text_sm().font_semibold().child(text.clone()))
                    .children(detail.iter().map(|line| {
                        div()
                            .text_xs()
                            .text_color(p.muted)
                            .whitespace_normal()
                            .child(line.clone())
                    })),
            )
            .into_any_element(),
        ItemKind::Notice { text, error, .. } => h_flex()
            .w_full()
            .justify_center()
            .gap_1p5()
            .py_1()
            .text_xs()
            .text_color(if *error { p.danger } else { p.dim })
            .when(*error, |el| {
                el.child(kit::icon(IconName::CircleAlert, 12., p.danger))
            })
            .child(text.clone())
            .into_any_element(),
        ItemKind::Compaction(c) => render_compaction(item, c, rc),
        ItemKind::Failure {
            client_prompt_id,
            failure,
        } => render_failure(item, client_prompt_id, failure, rc),
        ItemKind::Command {
            name,
            arguments,
            output,
            state,
            reply,
        } => render_command(item, name, arguments, output, *state, reply.as_deref(), rc),
    };
    row_frame(ix, body, (true, true), rc)
}

/// Type of the conversation: the HUD reads in the system UI font at 14.5 px
/// (design D15); the main window keeps the theme's font at its small size.
pub(super) fn prose<E: Styled>(el: E, density: Density) -> E {
    if density.is_compact() {
        el.text_size(kit::rpx(COMPACT_PROSE_PX))
            .font_family(kit::SYSTEM_UI)
    } else {
        el.text_sm()
    }
}

/// An assistant reply: text straight on the surface behind the transcript, in
/// both densities, with no card, border or fill of its own. The turn's actions
/// (copy, undo, fork) follow it. An agent-message header is left out; in
/// developer mode a toggle over the text shows it.
pub(super) fn agent_message(
    ix: usize,
    item: &Item,
    actions: Option<TurnEnd>,
    rc: &RenderCtx,
) -> Div {
    let front = match &item.kind {
        // A header held back while it streams is not one yet.
        ItemKind::Agent { text, body } if rc.developer && *body < text.len() => {
            crate::util::split_front_matter(&text[..*body]).map(|(front, _)| front)
        }
        _ => None,
    };
    let text = item.reply().unwrap_or_default();
    let hover_time = match actions {
        Some(TurnEnd {
            finished: Some(_), ..
        }) => None,
        _ => times::hover_time(ix, item, rc),
    };
    prose(v_flex().w_full().px_1(), rc.density)
        .when(rc.density.hover_actions() || hover_time.is_some(), |el| {
            el.group(turn_group(ix)).relative()
        })
        .when_some(front, |el, front| {
            let (weak, key) = (rc.weak.clone(), front_matter_key(&item.key));
            let open = rc.expanded.contains(&key);
            el.gap_1p5()
                .child(
                    h_flex().child(
                        header_toggle(&item.key, open, &rc.p)
                            .on_click(move |_, _, cx| toggle_expanded(&weak, key.clone(), cx)),
                    ),
                )
                .when(open, |el| {
                    el.child(header_block(&item.key, &front, &rc.md, &rc.p))
                })
        })
        .child(
            rc.md
                .markdown(find::reply_view_id(&item.key), text.to_owned(), &rc.p)
                .session_references(if rc.running && ix == rc.last_ix {
                    None
                } else {
                    rc.references.clone()
                })
                .quotable(rc.quotable.then(|| rc.weak.clone()))
                .motion(md::stream_motion(rc.stream_fade)),
        )
        .children(hover_time)
        .when_some(actions, |el, end| el.child(turn_actions(ix, item, end, rc)))
}

/// The document column around a row. `(top, bottom)`: the row starts or
/// ends its item, so it takes the gap between items on that side (rows of a
/// split work group sit flush against each other).
pub(super) fn row_frame(
    ix: usize,
    body: AnyElement,
    (top, bottom): (bool, bool),
    rc: &RenderCtx,
) -> AnyElement {
    // Turns rolled back by an undo stay visible, dimmed, until the next prompt.
    let reverted = rc.reverted_from.is_some_and(|r| ix >= r);
    // Center the column like a document; the list itself spans the page.
    div()
        .w_full()
        .flex()
        .justify_center()
        .px(kit::rpx(rc.density.row_pad()))
        .when(top, |el| el.pt_1())
        .when(bottom, |el| el.pb_1())
        .when(reverted, |el| el.opacity(0.5))
        .child(
            div()
                .w_full()
                .max_w(kit::rpx(rc.density.column_max()))
                .child(body),
        )
        .into_any_element()
}

/// Response actions of a turn's closing item. The running turn gets only
/// its change pill, once it changed something (desktop: the pill is there
/// while the turn works; copy, undo and fork wait until it settles).
pub(super) fn turn_actions_of(ix: usize, rc: &RenderCtx) -> Option<TurnEnd> {
    rc.turn_end.get(&ix).copied().filter(|end| {
        let (adds, dels, _) = end.changes;
        !rc.live_turn(ix) || adds > 0 || dels > 0
    })
}

/// A slash command the agent runs itself: a record of an action, not a
/// message. A command icon, `/name` and its arguments in the code face, the
/// state at the end; no fill, a 1 px outline. The reply text follows in the
/// tool-output block.
pub(super) fn render_command(
    item: &Item,
    name: &str,
    arguments: &str,
    output: &str,
    state: CommandState,
    reply: Option<&WorktreeReply>,
    rc: &RenderCtx,
) -> AnyElement {
    let p = &rc.p;
    let key = item.key.clone();
    let typed = if arguments.is_empty() {
        format!("/{name}")
    } else {
        format!("/{name} {arguments}")
    };
    let group = SharedString::from(format!("cmdg-{key}"));
    let copied = rc.copied.as_deref() == Some(item.key.as_str());
    let tip = typed.clone();
    let header = h_flex()
        .id(SharedString::from(format!("cmd-{key}")))
        .debug_selector(|| "command-row".into())
        .w_full()
        .gap_2()
        .px_1p5()
        .min_h(kit::rpx(26.))
        .items_center()
        .rounded(rc.radius)
        .border_1()
        .border_color(p.border)
        .text_xs()
        .tooltip(move |window, cx| kit::wrap_tip(tip.clone()).build(window, cx))
        .child(
            div()
                .debug_selector(|| "command-icon".into())
                .flex_none()
                .child(kit::icon(IconName::SquareSlash, 14., p.muted)),
        )
        .child(
            h_flex()
                .min_w_0()
                .flex_1()
                .gap_x_1p5()
                .overflow_hidden()
                .font_family(rc.mono.clone())
                .text_size(kit::mono_px_at(rc.mono_scale, 12.))
                .child(
                    div()
                        .debug_selector(|| "command-name".into())
                        .flex_none()
                        .text_color(p.text)
                        .child(format!("/{name}")),
                )
                .when(!arguments.is_empty(), |el| {
                    el.child(
                        div()
                            .debug_selector(|| "command-arguments".into())
                            .min_w_0()
                            .truncate()
                            .text_color(p.muted)
                            .child(arguments.replace('\n', " ")),
                    )
                }),
        )
        .child(match state {
            CommandState::Running => div()
                .debug_selector(|| "command-running".into())
                .flex_none()
                .child(kit::spinner(
                    SharedString::from(format!("cmdspin-{key}")),
                    13.,
                    p.accent,
                ))
                .into_any_element(),
            CommandState::Done => div().into_any_element(),
            CommandState::Failed => div()
                .debug_selector(|| "command-failed".into())
                .flex_none()
                .child(kit::icon(IconName::CircleAlert, 13., p.danger))
                .into_any_element(),
        });
    let has_output = !output.trim().is_empty();
    let cap = rc.density.output_lines();
    let shown = output.to_owned();
    let (text, more) = clipped_with_more(&item.key, output, cap, rc);
    let (weak, copy_key) = (rc.weak.clone(), item.key.clone());
    v_flex()
        .group(group.clone())
        .w_full()
        .gap_1()
        .child(header)
        .when(has_output, |el| {
            el.child(match reply {
                // A reply with a card (design D8): the card, not its text.
                Some(reply) => selectable::block(
                    SharedString::from(format!("sel-{}", item.key)),
                    tool_cards::reply_card(&item.key, reply, output, rc),
                )
                .into_any_element(),
                None => v_flex()
                    .w_full()
                    .child(
                        code_block(text, p, &rc.mono, rc.mono_scale)
                            .debug_selector(|| "command-output".into())
                            .text_color(if state == CommandState::Failed {
                                p.danger
                            } else {
                                p.muted
                            }),
                    )
                    .children(
                        more.map(|more| div().debug_selector(|| "command-more".into()).child(more)),
                    )
                    .into_any_element(),
            })
            .child(
                h_flex()
                    .h(kit::rpx(26.))
                    .pr_1()
                    .invisible()
                    .group_hover(group, |s| s.visible())
                    .when(copied, |el| el.visible())
                    .child(
                        kit::icon_button(
                            SharedString::from(format!("cmdcopy-{key}")),
                            if copied {
                                IconName::Check
                            } else {
                                IconName::Copy
                            },
                            if copied { "Copied" } else { "Copy output" },
                        )
                        .xsmall()
                        .debug_selector(|| "command-copy".into())
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(shown.clone()));
                            let key = copy_key.clone();
                            let _ = weak.update(cx, |this, cx| this.flash_copied(key, cx));
                        }),
                    ),
            )
        })
        .into_any_element()
}

/// Context-compaction divider (desktop `SessionCompactionDivider`): a rule
/// with status, token counts and an expandable summary.
pub(super) fn render_compaction(item: &Item, c: &Compaction, rc: &RenderCtx) -> AnyElement {
    let p = &rc.p;
    let running = c.status == CompactionStatus::InProgress;
    let (tone, mark): (Hsla, AnyElement) = match c.status {
        CompactionStatus::InProgress => (
            p.muted,
            kit::spinner(SharedString::from(format!("cspin-{}", c.id)), 13., p.accent)
                .into_any_element(),
        ),
        CompactionStatus::Failed => (
            p.danger,
            kit::icon(IconName::TriangleAlert, 13., p.danger).into_any_element(),
        ),
        CompactionStatus::Cancelled => (
            p.dim,
            kit::icon(IconName::FoldVertical, 13., p.dim).into_any_element(),
        ),
        CompactionStatus::Completed => (
            p.muted,
            kit::icon(IconName::FoldVertical, 13., p.muted).into_any_element(),
        ),
    };
    let has_summary = !c.summary.trim().is_empty();
    // The instructions of a manual `/compact`, shown in full in the details.
    let instructions = c
        .requested
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let has_details = has_summary || instructions.is_some();
    let open = has_details && rc.expanded.contains(&item.key);
    let rule = || div().flex_1().h(px(1.)).bg(p.border);
    let (hover_fg, weak, key) = (p.text, rc.weak.clone(), item.key.clone());
    let header = h_flex()
        .w_full()
        .gap_2()
        .child(rule())
        .child(
            h_flex()
                .flex_none()
                .max_w(relative(0.8))
                .gap_1p5()
                .text_xs()
                .child(mark)
                .child(
                    div()
                        .font_semibold()
                        .text_color(if running { p.text } else { tone })
                        .child(c.title()),
                )
                .children(c.detail().map(|d| {
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(if c.status == CompactionStatus::Failed {
                            p.danger
                        } else {
                            p.dim
                        })
                        .child(d)
                }))
                // A manual compaction names its command; the instructions
                // follow on one truncated line.
                .when(c.requested.is_some(), |el| {
                    el.child(
                        div()
                            .id(SharedString::from(format!("creq-{}", item.key)))
                            .debug_selector(|| "compaction-command".into())
                            .flex_none()
                            .font_family(rc.mono.clone())
                            .text_color(p.muted)
                            .child("/compact"),
                    )
                    .when_some(instructions, |el, text| {
                        el.child(
                            div()
                                .debug_selector(|| "compaction-request".into())
                                .min_w_0()
                                .truncate()
                                .text_color(p.dim)
                                .child(text.replace('\n', " ")),
                        )
                    })
                })
                .when(has_details, |el| {
                    el.child(
                        h_flex()
                            .id(SharedString::from(format!("ctoggle-{}", item.key)))
                            .gap_0p5()
                            .px_1()
                            .rounded(kit::rpx(4.))
                            .cursor_pointer()
                            .text_color(p.dim)
                            .hover(move |s| s.text_color(hover_fg))
                            .child(match (open, has_summary) {
                                (true, true) => "Hide summary",
                                (false, true) => "Show summary",
                                (true, false) => "Hide details",
                                (false, false) => "Show details",
                            })
                            .child(kit::icon(
                                if open {
                                    IconName::ChevronUp
                                } else {
                                    IconName::ChevronDown
                                },
                                12.,
                                p.dim,
                            ))
                            .on_click(move |_, _, cx| toggle_expanded(&weak, key.clone(), cx)),
                    )
                }),
        )
        .child(rule());
    // Streaming summaries stay plain text until settled, like live replies.
    let summary = open.then(|| {
        let body = if running {
            div()
                .text_sm()
                .text_color(p.muted)
                .child(c.summary.clone())
                .into_any_element()
        } else {
            div()
                .text_sm()
                .child(
                    rc.md
                        .markdown(format!("cmd-{}", item.key), c.summary.clone(), p),
                )
                .into_any_element()
        };
        div()
            .mt_2()
            .px_4()
            .py_3()
            .rounded(kit::rpx(10.))
            .bg(p.card)
            .when_some(instructions, |el, text| {
                el.child(
                    v_flex()
                        .id(SharedString::from(format!("cinstr-{}", item.key)))
                        .debug_selector(|| "compaction-instructions".into())
                        .gap_0p5()
                        .when(has_summary, |el| {
                            el.pb_2().mb_2().border_b_1().border_color(p.border)
                        })
                        .child(
                            div()
                                .text_xs()
                                .font_semibold()
                                .text_color(p.dim)
                                .child("Instructions"),
                        )
                        .child(div().text_sm().text_color(p.muted).child(text.to_owned())),
                )
            })
            .when(has_summary, |el| el.child(body))
    });
    v_flex()
        .w_full()
        .py_1()
        .child(header)
        .children(summary)
        .into_any_element()
}

#[cfg(test)]
mod reply_tests;
#[cfg(test)]
mod tests;
