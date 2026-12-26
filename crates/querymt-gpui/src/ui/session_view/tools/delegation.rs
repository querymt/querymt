use super::*;

pub(in super::super) fn is_delegate_call(call: &ToolCall) -> bool {
    is_delegate(&concrete_tool_name(call)) || is_delegate(&normalized_tool_name(call))
}

/// A delegation's arguments: the objective and the expected output up front,
/// the rest behind a disclosure.
#[derive(Debug, PartialEq)]
pub(in super::super) struct DelegateBrief {
    pub(crate) target: Option<String>,
    pub(crate) objective: String,
    /// What the delegate is to hand back, when the brief says.
    pub(crate) expected_output: Option<String>,
    /// Remaining arguments as (label, text), in the order the agent sent them.
    pub(crate) details: Vec<(String, String)>,
}

impl DelegateBrief {
    pub(crate) fn parse(call: &ToolCall) -> Option<Self> {
        if !is_delegate_call(call) {
            return None;
        }
        let args = call.input.as_ref()?.as_object()?;
        let text = |v: &serde_json::Value| match v {
            serde_json::Value::String(s) => s.trim().to_string(),
            other => serde_json::to_string_pretty(other).unwrap_or_default(),
        };
        let target = ["target_agent_id", "peer"]
            .iter()
            .filter_map(|k| args.get(*k).map(text))
            .find(|t| !t.is_empty());
        let objective = args.get("objective").map(text).unwrap_or_default();
        let expected_output = args
            .get("expected_output")
            .map(text)
            .filter(|t| !t.is_empty() && t != "null");
        let details = args
            .iter()
            .filter(|(k, _)| {
                !matches!(
                    k.as_str(),
                    "target_agent_id" | "peer" | "objective" | "expected_output"
                )
            })
            .map(|(k, v)| (humanize_tool_name(k), text(v)))
            .filter(|(_, t)| !t.is_empty() && t != "null")
            .collect();
        Some(Self {
            target,
            objective,
            expected_output,
            details,
        })
    }
}

/// The delegation an `accept_delegation_result` call names, when the session
/// knows it (its child session reported it).
pub(in super::super) fn accepted_delegation<'a>(
    call: &ToolCall,
    rc: &'a RenderCtx,
) -> Option<&'a DelegationRef> {
    if strip_run(&call.title) != accept::TOOL {
        return None;
    }
    rc.delegations
        .get(&AcceptArgs::of(call.input.as_ref()?)?.delegation_id)
}

/// Delegation card: the objective and the expected output, with context,
/// constraints and the rest of the brief behind a disclosure. The result is
/// a generic "queued" notice and is not shown.
pub(in super::super) fn render_delegate_content(
    call: &ToolCall,
    brief: &DelegateBrief,
    rc: &RenderCtx,
) -> Div {
    let p = &rc.p;
    let key = tool_details_key(&call.id);
    let open = rc.expanded.contains(&key);
    let weak = rc.weak.clone();
    v_flex()
        .min_w_0()
        .gap_3()
        .p_3()
        .child(if brief.objective.is_empty() {
            div()
                .text_sm()
                .text_color(p.dim)
                .child("No objective.")
                .into_any_element()
        } else {
            div()
                .min_w_0()
                .text_sm()
                .child(rc.md.markdown(
                    format!("delegate-objective-{}", call.id),
                    brief.objective.clone(),
                    p,
                ))
                .into_any_element()
        })
        .when_some(brief.expected_output.clone(), |el, expected| {
            el.child(
                v_flex()
                    .debug_selector(|| "delegate-expected".into())
                    .gap_1()
                    .child(div().text_xs().text_color(p.dim).child("Expected output"))
                    .child(div().min_w_0().text_sm().child(rc.md.markdown(
                        format!("delegate-expected-{}", call.id),
                        expected,
                        p,
                    ))),
            )
        })
        .when(!brief.details.is_empty(), |el| {
            el.child(
                h_flex().debug_selector(|| "delegate-toggle".into()).child(
                    kit::button(kit::keyed("delegate-toggle", call.id.clone()))
                        .ghost()
                        .xsmall()
                        .label(if open { "Hide details" } else { "Show details" })
                        .icon(if open {
                            IconName::ChevronUp
                        } else {
                            IconName::ChevronDown
                        })
                        .on_click(move |_, _, cx| toggle_expanded(&weak, key.clone(), cx)),
                ),
            )
            .when(open, |el| {
                el.children(brief.details.iter().enumerate().map(|(ix, (label, text))| {
                    v_flex()
                        .gap_1()
                        .child(div().text_xs().text_color(p.dim).child(label.clone()))
                        .child(div().min_w_0().text_sm().child(rc.md.markdown(
                            format!("delegate-detail-{}-{ix}", call.id),
                            text.clone(),
                            p,
                        )))
                }))
            })
        })
}

/// What a delegate pill tells about its delegation: a link once the child
/// session exists, otherwise the stage the agent reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum PillState {
    /// The child session is known: the pill opens it.
    Linked,
    /// The delegation waits for one of its session's delegation slots.
    Queued,
    /// The delegation holds a slot and its child session is not created yet.
    Starting,
    /// Nothing to open and no stage (an agent that does not report one, or a
    /// delegation that ended without a child).
    Inert,
}

impl PillState {
    pub(crate) fn of(call: &ToolCall) -> Self {
        if call.child_session.is_some() {
            return Self::Linked;
        }
        match call.delegation_stage.as_deref() {
            Some("queued") => Self::Queued,
            Some("executing") => Self::Starting,
            _ => Self::Inert,
        }
    }

    /// The icon and text of a pill for `target`.
    pub(crate) fn mark(self, target: &str) -> (IconName, String) {
        match self {
            Self::Queued => (IconName::Clock, format!("{target} · queued")),
            Self::Starting => (IconName::Hourglass, format!("{target} · starting")),
            Self::Linked | Self::Inert => (IconName::ArrowUpRight, target.to_owned()),
        }
    }

    /// The tooltip of a pill: only a queued one explains itself.
    pub(crate) fn tip(self) -> Option<&'static str> {
        (self == Self::Queued).then_some(QUEUED_PILL_TIP)
    }
}

/// Tooltip of a queued pill.
pub(in super::super) const QUEUED_PILL_TIP: &str = "Waiting for a free delegation slot. This session runs at most \
     [agent.delegation] max_parallel delegations at a time.";

/// Desktop `session-tool-session-pill`: icon + delegate name. Once the agent
/// reports the child session the pill opens it; before that it says whether
/// the delegation is queued or starting, and a click on it does nothing (it
/// does not toggle the card either).
pub(in super::super) fn delegate_pill(
    call: &ToolCall,
    target: String,
    rc: &RenderCtx,
) -> AnyElement {
    let p = &rc.p;
    let state = PillState::of(call);
    let (icon, label) = state.mark(&target);
    let selector = format!("delegate-pill-{}", call.id);
    let pill = h_flex()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector)
        .flex_none()
        .gap_1()
        .px_2()
        .py(kit::rpx(1.))
        .rounded_full()
        .bg(p.chip)
        .font_family(rc.mono.clone())
        .text_size(rc.mono_px(12.))
        .text_color(p.muted)
        .child(kit::icon(icon, 12., p.muted))
        .child(label);
    let Some(child) = call.child_session.clone() else {
        // No link: no hover state or pointer. Swallow the press and the click
        // so the header's toggle does not run from the pill; the rest of the
        // row still toggles.
        return pill
            .when_some(state.tip(), |el, tip| {
                el.tooltip(move |window, cx| kit::wrap_tip(tip).build(window, cx))
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation())
            .into_any_element();
    };
    link_pill(pill, target, child, rc)
}

/// A delegate pill that opens `child`, the delegate's session: the delegate
/// row's linked pill, on another row (an acceptance of its result).
pub(in super::super) fn child_pill(
    selector: String,
    target: String,
    child: String,
    rc: &RenderCtx,
) -> AnyElement {
    let p = &rc.p;
    let pill = h_flex()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector)
        .flex_none()
        .gap_1()
        .px_2()
        .py(kit::rpx(1.))
        .rounded_full()
        .bg(p.chip)
        .font_family(rc.mono.clone())
        .text_size(rc.mono_px(12.))
        .text_color(p.muted)
        .child(kit::icon(IconName::ArrowUpRight, 12., p.muted))
        .child(target.clone());
    link_pill(pill, target, child, rc)
}

/// `pill`, opening the session `child` of the delegate `target` on click.
pub(in super::super) fn link_pill(
    pill: Stateful<Div>,
    target: String,
    child: String,
    rc: &RenderCtx,
) -> AnyElement {
    let p = &rc.p;
    let (hover_bg, hover_fg) = (p.card_hover, p.text);
    let tip = format!("Open {target}");
    let (weak, agent) = (rc.weak.clone(), rc.agent_id.clone());
    pill.cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        .tooltip(move |window, cx| kit::wrap_tip(tip.clone()).build(window, cx))
        // The rest of the row toggles the card; the pill only navigates.
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            let _ = weak.update(cx, |this, cx| this.open_child(&agent, &child, cx));
        })
        .into_any_element()
}
