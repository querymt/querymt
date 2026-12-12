use super::*;

fn question(multiple: bool) -> Value {
    let choices = json!([
        { "const": "A", "title": "A", "_meta": { "querymt": { "description": "first" } } },
        { "const": "B", "title": "B", "_meta": { "querymt": { "description": "B" } } },
    ]);
    let selection = if multiple {
        json!({ "type": "array", "title": "Checks", "description": "Which?", "items": { "anyOf": choices } })
    } else {
        json!({ "type": "string", "title": "Pick", "description": "Which?", "oneOf": choices })
    };
    json!({
        "sessionId": "s1", "mode": "form", "message": "Which?",
        "requestedSchema": { "type": "object", "properties": { "selection": selection }, "required": ["selection"] },
        "_meta": { "querymt": { "elicitation_id": "q1", "source": "builtin:question" } }
    })
}

#[test]
fn question_parses_options_descriptions_and_custom() {
    for multiple in [false, true] {
        let r = parse_request("a", json!(7), "elicitation/create", &question(multiple)).unwrap();
        assert_eq!(r.key, "a:q1");
        assert!(r.answerable() && r.stable);
        let f = &r.fields()[0];
        assert_eq!(
            f.kind,
            if multiple {
                FieldKind::Array
            } else {
                FieldKind::String
            }
        );
        assert!(f.required && f.allow_custom);
        assert_eq!(f.options.len(), 2);
        assert_eq!(f.options[0].description.as_deref(), Some("first"));
        // A description equal to the label adds nothing.
        assert_eq!(f.options[1].description, None);
        assert_eq!(
            r.drafts[0].value,
            if multiple { json!([]) } else { json!("") }
        );
        let labels: Vec<_> = r.actions().into_iter().map(|a| a.label).collect();
        assert_eq!(labels, ["Submit", "Decline", "Cancel"]);
    }
}

#[test]
fn multi_select_answers_are_arrays_and_custom_is_wrapped() {
    let r = parse_request("a", json!(1), "elicitation/create", &question(true)).unwrap();
    let fields = r.fields();
    let empty = [FieldDraft {
        value: json!([]),
        custom: None,
    }];
    assert_eq!(
        elicitation_content(fields, &empty).unwrap_err(),
        "Please complete Checks."
    );
    let picked = [FieldDraft {
        value: json!(["A", "B"]),
        custom: None,
    }];
    assert_eq!(
        elicitation_content(fields, &picked).unwrap(),
        json!({ "selection": ["A", "B"] })
    );
    let custom = [FieldDraft {
        value: json!([]),
        custom: Some(" mine ".into()),
    }];
    assert_eq!(
        elicitation_content(fields, &custom).unwrap(),
        json!({ "selection": ["mine"] })
    );
    let blank = [FieldDraft {
        value: json!([]),
        custom: Some("  ".into()),
    }];
    assert_eq!(
        elicitation_content(fields, &blank).unwrap_err(),
        "Please enter a custom response."
    );

    let single = parse_request("a", json!(1), "elicitation/create", &question(false)).unwrap();
    let custom = [FieldDraft {
        value: json!(""),
        custom: Some("other".into()),
    }];
    assert_eq!(
        elicitation_content(single.fields(), &custom).unwrap(),
        json!({ "selection": "other" })
    );
}

#[test]
fn form_fields_keep_types_and_reject_unknown_ones() {
    let params = json!({
        "mode": "form", "message": "m",
        "requestedSchema": { "title": "Setup", "properties": {
            "name": { "type": "string" }, "n": { "type": "integer" },
            "ok": { "type": "boolean", "default": true }
        }, "required": ["name"] }
    });
    let r = parse_request("a", json!(1), "elicitation/create", &params).unwrap();
    assert_eq!(r.title, "Setup");
    assert!(!r.stable && r.key == "a:rpc:1");
    let kinds: Vec<_> = r.fields().iter().map(|f| f.kind).collect();
    assert_eq!(
        kinds,
        [FieldKind::String, FieldKind::Integer, FieldKind::Boolean]
    );
    let drafts = [
        FieldDraft {
            value: json!("x"),
            custom: None,
        },
        FieldDraft {
            value: json!("4.5"),
            custom: None,
        },
        FieldDraft {
            value: json!(true),
            custom: None,
        },
    ];
    assert_eq!(
        elicitation_content(r.fields(), &drafts).unwrap_err(),
        "n must be a whole number."
    );

    let odd = json!({ "mode": "form", "message": "m",
        "requestedSchema": { "properties": { "x": { "type": "object" } } } });
    let r = parse_request("a", json!(2), "elicitation/create", &odd).unwrap();
    assert!(matches!(
        r.kind,
        RequestKind::Elicitation {
            unsupported: true,
            ..
        }
    ));
    let labels: Vec<_> = r.actions().into_iter().map(|a| a.label).collect();
    assert_eq!(labels, ["Decline", "Cancel"]);
}

#[test]
fn permission_keys_use_interaction_id_and_primary_allow() {
    let params = json!({
        "sessionId": "s", "toolCall": { "toolCallId": "t1", "title": "Run ls", "kind": "execute" },
        "options": [
            { "optionId": "r", "name": "Reject", "kind": "reject_once" },
            { "optionId": "o", "name": "Allow", "kind": "allow_once" }
        ],
        "_meta": { "querymt": { "interaction_id": "i9" } }
    });
    let r = parse_request("a", json!(3), "session/request_permission", &params).unwrap();
    assert_eq!(r.key, "a:i9");
    assert!(r.detail.contains("(execute)"));
    let primary: Vec<_> = r.actions().into_iter().map(|a| a.primary).collect();
    assert_eq!(primary, [false, true]);
}

// Accepting a delegate's result: titled by what it does, with what it
// would merge, and buttons that say so (same option ids).
#[test]
fn an_acceptance_asks_to_accept_its_result() {
    let params = json!({
        "sessionId": "s", "toolCall": { "toolCallId": "t1",
            "title": "Run accept_delegation_result", "kind": "edit",
            "rawInput": { "delegation_id": "d1", "result_commit": "4f1c9e2" } },
        "options": [
            { "optionId": "allow_once", "name": "Allow once", "kind": "allow_once" },
            { "optionId": "allow_session", "name": "Allow for this session",
              "kind": "allow_always" },
            { "optionId": "reject", "name": "Reject", "kind": "reject_once" }
        ],
        "_meta": { "querymt": { "interaction_id": "i9", "acceptReview": {
            "resultCommit": "4f1c9e27d0",
            "changedPaths": [{ "path": "src/cache.rs", "kind": "added" }] } } }
    });
    let r = parse_request("a", json!(3), "session/request_permission", &params).unwrap();
    assert_eq!(r.title, "Accept result");
    let RequestKind::Permission {
        accept: Some(ask), ..
    } = &r.kind
    else {
        panic!("an acceptance");
    };
    assert_eq!(ask.changed.len(), 1);
    let actions: Vec<_> = r
        .actions()
        .into_iter()
        .map(|a| (a.id, a.label, a.primary))
        .collect();
    assert_eq!(
        actions,
        [
            ("allow_once".into(), "Accept".into(), true),
            (
                "allow_session".into(),
                "Accept all in this session".into(),
                false
            ),
            ("reject".into(), "Reject".into(), false),
        ]
    );
}

#[test]
fn recovery_only_over_secure_or_loopback() {
    let ws = |address: &str, secure| Endpoint::WebSocket {
        address: address.into(),
        secure,
    };
    assert!(recovery_transport_ok(&ws("127.0.0.1:3030", false)));
    assert!(recovery_transport_ok(&ws("[::1]:3030", false)));
    assert!(recovery_transport_ok(&ws("example.com:443", true)));
    assert!(!recovery_transport_ok(&ws("10.0.0.2:3030", false)));
}

/// A pending question of `agent` for session `s1`, delivered as request `rpc`.
fn card(agent: &str, id: &str, rpc: u64) -> PendingRequest {
    let mut params = question(false);
    params["_meta"]["querymt"]["elicitation_id"] = json!(id);
    parse_request(agent, json!(rpc), "elicitation/create", &params).unwrap()
}

fn card_of<'a>(requests: &'a Requests, key: &str) -> &'a PendingRequest {
    requests.iter().find(|r| r.key == key).unwrap()
}

#[test]
fn resolved_requests_are_trimmed_to_the_cap() {
    let mut requests = Requests::default();
    let total = MAX_RESOLVED_REQUESTS + 5;
    for n in 0..total {
        let mut r = card("a", &format!("q{n}"), n as u64);
        r.received_ms = n as f64;
        requests.receive(r);
    }
    requests.receive(card("a", "waiting", 999));
    for n in 0..total {
        let done = requests.resolve(&format!("a:q{n}"), "Declined".into(), false);
        assert_eq!(done.unwrap().rpc_id, Some(json!(n as u64)));
    }
    // The newest answered cards stay; the pending one is never trimmed.
    assert_eq!(requests.len(), MAX_RESOLVED_REQUESTS + 1);
    assert!(
        requests
            .iter()
            .all(|r| !matches!(r.key.as_str(), "a:q0" | "a:q4"))
    );
    assert!(
        requests
            .iter()
            .any(|r| r.key == format!("a:q{}", total - 1))
    );
    assert_eq!(requests.pending_count(), 1);
    assert!(card_of(&requests, "a:waiting").is_pending());
}

#[test]
fn retire_marks_an_agents_requests_offline() {
    let mut requests = Requests::default();
    requests.receive(card("a", "stable", 1));
    let mut loose = card("a", "loose", 2);
    loose.stable = false;
    requests.receive(loose);
    requests.receive(card("b", "other", 3));

    requests.retire("a");

    let stable = card_of(&requests, "a:stable");
    assert!(stable.is_pending() && stable.offline && !stable.answerable());
    // Without a stable identity nothing can come back to the card.
    assert_eq!(
        card_of(&requests, "a:loose").status,
        RequestStatus::Resolved(RESOLVED_GONE.into())
    );
    // Another agent's card is untouched.
    let other = card_of(&requests, "b:other");
    assert!(other.is_pending() && !other.offline && other.answerable());
}

#[test]
fn reconcile_drops_elicitations_the_agent_no_longer_has() {
    let mut requests = Requests::default();
    requests.receive(card("a", "q1", 1));
    requests.receive(card("a", "q2", 2));
    let boundary: std::collections::HashSet<String> =
        requests.iter().map(|r| r.key.clone()).collect();
    // Delivered after recovery began: not judged by the agent's older list.
    requests.receive(card("a", "q3", 3));

    requests.reconcile("a", "s1", &["q1".to_string()], &boundary);

    assert!(card_of(&requests, "a:q1").is_pending());
    assert_eq!(
        card_of(&requests, "a:q2").status,
        RequestStatus::Resolved(RESOLVED_GONE.into())
    );
    assert!(card_of(&requests, "a:q3").is_pending());
}
