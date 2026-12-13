use super::*;

pub(in super::super) fn is_skill(call: &ToolCall) -> bool {
    concrete_tool_name(call) == "skill" || normalized_tool_name(call) == "skill"
}

/// The skill tool returns an XML-like envelope, not escaped XML: markdown
/// inside `<content>` can contain arbitrary tags. Read metadata in order and
/// split the closing content tag from the end so examples stay untouched.
/// History may clip a result inside the body, leaving its metadata intact.
pub(in super::super) struct SkillContent<'a> {
    pub(crate) name: &'a str,
    pub(crate) description: &'a str,
    pub(crate) base_path: &'a str,
    pub(crate) content: &'a str,
    pub(crate) sample_files: Option<&'a str>,
    pub(crate) incomplete: bool,
}

impl<'a> SkillContent<'a> {
    pub(crate) fn parse(output: &'a str) -> Option<Self> {
        let output = output.trim();
        let closed = output.strip_suffix("</skill_content>");
        let inner = closed.unwrap_or(output);
        let (name, rest) = inner
            .strip_prefix("<skill_content name=\"")?
            .split_once("\">")?;
        if name.trim().is_empty() {
            return None;
        }
        let (description, rest) = rest
            .trim_start()
            .strip_prefix("<description>")?
            .split_once("</description>")?;
        let (base_path, rest) = rest
            .trim_start()
            .strip_prefix("<base_path>")?
            .split_once("</base_path>")?;
        let body = rest.trim_start().strip_prefix("<content>")?;
        let (content, sample_files) = if closed.is_some() {
            let (content, rest) = body.rsplit_once("</content>")?;
            let files = if rest.trim().is_empty() {
                None
            } else {
                Some(
                    rest.trim()
                        .strip_prefix("<sample_files>")?
                        .strip_suffix("</sample_files>")?
                        .trim_matches(['\r', '\n']),
                )
            };
            (content, files)
        } else {
            // Do not treat a closing tag in a markdown example as the wrapper's
            // end. Without the complete envelope, keep the available body intact.
            (body, None)
        };
        Some(Self {
            name: name.trim(),
            description: description.trim(),
            base_path: base_path
                .trim()
                .strip_prefix("file://")
                .unwrap_or(base_path.trim()),
            content: content.trim_matches(['\r', '\n']),
            sample_files: sample_files.filter(|s| !s.is_empty()),
            incomplete: closed.is_none(),
        })
    }
}

/// Skill metadata stays visible when the tool card is open; the long markdown
/// instructions use a second disclosure, like the compaction summary.
pub(in super::super) fn render_skill_content(
    call: &ToolCall,
    skill: &SkillContent<'_>,
    rc: &RenderCtx,
) -> Div {
    let p = &rc.p;
    let key = tool_details_key(&call.id);
    let open = rc.expanded.contains(&key);
    let weak = rc.weak.clone();
    let copy_label = if skill.incomplete {
        "Copy available skill instructions"
    } else {
        "Copy skill instructions"
    };
    v_flex()
        .min_w_0()
        .gap_3()
        .p_3()
        .when(!skill.description.is_empty(), |el| {
            el.child(
                div()
                    .text_sm()
                    .text_color(p.muted)
                    .child(selectable::text(skill.description.to_string())),
            )
        })
        .when(!skill.base_path.is_empty(), |el| {
            el.child(
                v_flex()
                    .gap_1()
                    .text_xs()
                    .child(div().text_color(p.dim).child("Location"))
                    .child(
                        div()
                            .font_family(rc.mono.clone())
                            .text_color(p.muted)
                            .child(selectable::text(skill.base_path.to_string())),
                    ),
            )
        })
        .when_some(skill.sample_files, |el, files| {
            el.child(
                v_flex()
                    .gap_1()
                    .text_xs()
                    .child(div().text_color(p.dim).child("Sample files"))
                    .child(
                        div()
                            .font_family(rc.mono.clone())
                            .text_color(p.muted)
                            .child(selectable::text(files.to_string())),
                    ),
            )
        })
        .when(skill.incomplete, |el| {
            el.child(div().text_xs().text_color(p.dim).child(
                "This skill result is incomplete. Only the available instructions are shown.",
            ))
        })
        .map(|el| {
            if skill.content.trim().is_empty() {
                return el.child(div().text_xs().text_color(p.dim).child("No instructions."));
            }
            el.child(
                h_flex()
                    .justify_between()
                    .gap_2()
                    .child(
                        kit::button(kit::keyed("skill-toggle", call.id.clone()))
                            .ghost()
                            .xsmall()
                            .label(if open {
                                "Hide instructions"
                            } else {
                                "Show instructions"
                            })
                            .icon(if open {
                                IconName::ChevronUp
                            } else {
                                IconName::ChevronDown
                            })
                            .on_click(move |_, _, cx| toggle_expanded(&weak, key.clone(), cx)),
                    )
                    .child(
                        Clipboard::new(kit::keyed("skill-copy", call.id.clone()))
                            .value(skill.content.to_string())
                            .accessibility_label(copy_label)
                            .tooltip(copy_label)
                            .xsmall(),
                    ),
            )
            .when(open, |el| {
                el.child(
                    div()
                        .min_w_0()
                        .p_4()
                        .rounded_lg()
                        .bg(p.card)
                        .text_sm()
                        .child(rc.md.markdown(
                            format!("skill-md-{}", call.id),
                            skill.content.to_string(),
                            p,
                        )),
                )
            })
        })
}
