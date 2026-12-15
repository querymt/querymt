//! An input request as plain text: what its card's Copy puts on the
//! clipboard (spec `desktop-input-request-help`, design D1 of
//! `add-elicitation-help-session`).

use super::{FieldKind, FormField, PendingRequest, RequestKind};

/// The request as text: the title, the detail, then each field with what it
/// takes, its description and its options. `None` for a permission request.
/// A detail or field description that repeats text already shown (the title,
/// the question) is left out, as the card does, so nothing reads twice.
pub fn request_text(req: &PendingRequest) -> Option<String> {
    let RequestKind::Elicitation { fields, url, .. } = &req.kind else {
        return None;
    };
    let title = req.title.trim();
    let detail = req.detail.trim();
    let mut out = format!("# {}\n", title);
    if !detail.is_empty() && detail != title {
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
        out.push_str(&field_text(field, detail));
    }
    Some(out)
}

/// One field: `## label (what it takes)[ (required)]`, its description, an
/// item per option, and whether a typed answer is accepted as well. A
/// description equal to the label or to the request's question is skipped.
fn field_text(field: &FormField, detail: &str) -> String {
    let mut out = format!("## {} ({})", field.label.trim(), takes(field));
    if field.required {
        out.push_str(" (required)");
    }
    out.push('\n');
    if let Some(description) = field.description.as_deref().map(str::trim)
        && !description.is_empty()
        && description != field.label.trim()
        && description != detail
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

    // A built-in question carries the question as both the message and the
    // field's description; the copy names it once.
    #[test]
    fn a_question_is_not_copied_twice() {
        let question = "Which store should the cache use?";
        let params = json!({
            "sessionId": "s1", "mode": "form", "message": question,
            "requestedSchema": {
                "type": "object",
                "properties": { "store": { "type": "string", "title": "Store",
                    "description": question,
                    "oneOf": [ { "const": "sqlite", "title": "SQLite" },
                               { "const": "redis", "title": "Redis" } ] } },
                "required": ["store"],
            },
            "_meta": { "querymt": { "source": "builtin:question" } },
        });
        let req = parse_request("a", json!(1), "elicitation/create", &params).unwrap();
        let text = request_text(&req).unwrap();
        assert_eq!(text.matches(question).count(), 1, "{text}");
        assert!(
            text.contains("## Store (one choice) (required)\n- SQLite\n- Redis\n"),
            "{text}"
        );
    }

    // A schema title equal to the message names it once too.
    #[test]
    fn a_detail_that_repeats_the_title_is_copied_once() {
        let params = json!({
            "sessionId": "s1", "mode": "form", "message": "Pick a database",
            "requestedSchema": { "type": "object", "title": "Pick a database",
                "properties": { "store": { "type": "string", "title": "Store" } } },
        });
        let req = parse_request("a", json!(1), "elicitation/create", &params).unwrap();
        let text = request_text(&req).unwrap();
        assert_eq!(text.matches("Pick a database").count(), 1, "{text}");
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
