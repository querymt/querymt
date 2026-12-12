//! An input request as plain text: what its card's Copy puts on the
//! clipboard (spec `desktop-input-request-help`, design D1 of
//! `add-elicitation-help-session`).

use super::{FieldKind, FormField, PendingRequest, RequestKind};

/// The request as text: the title, the detail, then each field with what it
/// takes, its description and its options. `None` for a permission request.
pub fn request_text(req: &PendingRequest) -> Option<String> {
    let RequestKind::Elicitation { fields, url, .. } = &req.kind else {
        return None;
    };
    let mut out = format!("# {}\n", req.title.trim());
    let detail = req.detail.trim();
    if !detail.is_empty() {
        out.push('\n');
        out.push_str(detail);
        out.push('\n');
    }
    if let Some(url) = url {
        out.push('\n');
        out.push_str(url);
        out.push('\n');
    }
    for field in fields {
        out.push('\n');
        out.push_str(&field_text(field));
    }
    Some(out)
}

/// One field: `## label (what it takes)[ (required)]`, its description, an
/// item per option, and whether a typed answer is accepted as well.
fn field_text(field: &FormField) -> String {
    let mut out = format!("## {} ({})", field.label.trim(), takes(field));
    if field.required {
        out.push_str(" (required)");
    }
    out.push('\n');
    if let Some(description) = field.description.as_deref().map(str::trim)
        && !description.is_empty()
        && description != field.label.trim()
    {
        out.push_str(description);
        out.push('\n');
    }
    for option in &field.options {
        out.push_str("- ");
        out.push_str(option.label.trim());
        if let Some(description) = option.description.as_deref().map(str::trim)
            && !description.is_empty()
            && description != option.label.trim()
        {
            out.push_str(": ");
            out.push_str(description);
        }
        out.push('\n');
    }
    if field.allow_custom && !field.options.is_empty() {
        out.push_str("Typed answers are accepted.\n");
    }
    out
}

/// What a field takes, in words.
fn takes(field: &FormField) -> &'static str {
    match (field.kind, field.options.is_empty()) {
        (FieldKind::Array, false) => "several choices",
        (_, false) => "one choice",
        (FieldKind::Boolean, true) => "yes or no",
        (FieldKind::Number | FieldKind::Integer, true) => "a number",
        _ => "typed text",
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::request_text;
    use crate::store::parse_request;

    fn elicitation(properties: Value, required: &[&str]) -> Value {
        json!({
            "sessionId": "s1", "mode": "form", "message": "Which store should the cache use?",
            "requestedSchema": {
                "type": "object", "title": "Pick a database",
                "properties": properties, "required": required,
            },
        })
    }

    // desktop-input-request-help / Copy a question with options
    #[test]
    fn copy_a_question_with_options() {
        let params = elicitation(
            json!({ "store": { "type": "string", "title": "Store", "oneOf": [
                { "const": "sqlite", "title": "SQLite", "_meta": { "querymt": { "description": "embedded" } } },
                { "const": "redis", "title": "Redis" },
            ] } }),
            &["store"],
        );
        let req = parse_request("a", json!(1), "elicitation/create", &params).unwrap();
        let text = request_text(&req).unwrap();
        let mut at = 0;
        for part in [
            "Pick a database",
            "Which store should the cache use?",
            "Store",
            "SQLite",
            "embedded",
            "Redis",
        ] {
            let found = text[at..]
                .find(part)
                .unwrap_or_else(|| panic!("{part:?} after byte {at} of {text:?}"));
            at += found + part.len();
        }
        assert!(text.contains("## Store (one choice) (required)"), "{text}");
        assert!(text.contains("- SQLite: embedded\n- Redis\n"), "{text}");
    }

    // desktop-input-request-help / Copy a field that takes typed text
    #[test]
    fn copy_a_field_that_takes_typed_text() {
        let params = elicitation(
            json!({ "branch": { "type": "string", "title": "Branch name" } }),
            &[],
        );
        let req = parse_request("a", json!(1), "elicitation/create", &params).unwrap();
        let text = request_text(&req).unwrap();
        assert!(text.contains("## Branch name (typed text)\n"), "{text}");
    }

    #[test]
    fn several_choices_and_typed_answers_are_said() {
        let params = json!({
            "sessionId": "s1", "mode": "form", "message": "Which?",
            "requestedSchema": { "type": "object", "properties": { "selection": {
                "type": "array", "title": "Checks", "description": "Which checks to run",
                "items": { "anyOf": [ { "const": "A", "title": "A" }, { "const": "B", "title": "B" } ] },
            } } },
            "_meta": { "querymt": { "elicitation_id": "q1", "source": "builtin:question",
                                    "allow_custom": true } },
        });
        let req = parse_request("a", json!(1), "elicitation/create", &params).unwrap();
        let text = request_text(&req).unwrap();
        assert!(text.contains("## Checks (several choices)"), "{text}");
        assert!(text.contains("Which checks to run\n- A\n- B\n"), "{text}");
    }

    // desktop-input-request-help / Permission cards have no copy action
    #[test]
    fn permission_requests_have_no_request_text() {
        let params = json!({
            "sessionId": "s1",
            "toolCall": { "toolCallId": "t1", "title": "Run ls" },
            "options": [ { "optionId": "allow", "name": "Allow", "kind": "allow_once" } ],
        });
        let req = parse_request("a", json!(1), "session/request_permission", &params).unwrap();
        assert!(request_text(&req).is_none());
    }
}
