//! `report --plan-skeleton`: a draft move plan for one file, from the item
//! inventory of the host and wasm indexes and the field-touch clusters.
//!
//! The rules below are the layout of design D5 (names) with a field-anchor
//! fallback (clusters). A human reviews and adjusts the draft before `move`.

use std::collections::{BTreeMap, BTreeSet};

use scip::types::Index;

use crate::plan::{Module, Plan};
use crate::report::{FieldRef, function_touches};
use crate::scipdata::{descriptor, enclosing, is_definition, method_of};

/// One target module of the `store.rs` layout (design D5).
struct Rule {
    path: &'static str,
    /// Types, free functions, constants and `AgentsStore` methods by name. A
    /// trailing `*` matches a prefix.
    names: &'static [&'static str],
    /// `(Type, field)` pairs that pull an unnamed `AgentsStore` method here.
    anchors: &'static [(&'static str, &'static str)],
}

const STORE_RULES: &[Rule] = &[
    Rule { path: "store/types/agent", names: &["AgentConfig", "Endpoint", "normalize_address", "same_endpoint"], anchors: &[] },
    Rule { path: "store/types/model", names: &["Model", "find_model*", "model_key", "REMOTE_MODEL_KEY"], anchors: &[] },
    Rule { path: "store/types/session", names: &["SessionSummary", "Worktree", "RemoteOwner", "Attachment"], anchors: &[] },
    Rule { path: "store/types/mesh", names: &["Mesh*"], anchors: &[] },
    Rule {
        path: "store/types/provider",
        names: &["ProviderAuth", "Profile", "parse_auth_status", "parse_profiles", "parse_provider_errors", "DEFAULT_PROFILE", "MCP_AUTH_PREFIX"],
        anchors: &[],
    },
    Rule {
        path: "store/requests",
        names: &[
            "PendingRequest", "PermOption", "RequestAction", "RequestKind", "RequestStatus", "FieldDraft",
            "FieldKind", "FieldOption", "FormField", "form_fields", "field_options", "option_description",
            "parse_request", "elicitation_content", "permission_resolution", "ELICITATION_RECOVERY_*",
            "RESOLVED_*", "MAX_RESOLVED_REQUESTS", "recover_elicitations", "recovery_transport_ok",
            "supports_elicitation_recovery", "cancel_session_requests", "receive_request", "resolve_request",
            "retire_requests", "reconcile_elicitations", "trim_resolved", "answer_permission",
            "answer_elicitation", "on_elicitation_notification", "set_draft", "is_pending",
            "pending_request_count", "needs_attention",
        ],
        anchors: &[("AgentsStore", "requests")],
    },
    Rule { path: "store/runtime", names: &["AgentRuntime", "OAuthFlow", "ChildList", "ConnState"], anchors: &[] },
    Rule {
        path: "store/prefs",
        names: &[
            "Prefs", "QuickPrefs", "QuickPosition", "DiffLayout", "PickerLayout", "SendShortcut",
            "ImageSendMode", "AppearanceVersion", "lenient_*", "update_prefs", "set_dark", "set_theme_mode",
            "set_quick_*", "remember_quick_position", "add_workspace", "remove_workspace",
            "set_show_remote_sessions", "set_remote_session_peer", "set_schedule_timezone",
            "set_launch_mode", "set_launch_reasoning", "LAUNCH_MODES", "LAUNCH_REASONING",
        ],
        anchors: &[("AgentsStore", "prefs")],
    },
    Rule {
        path: "store/persist",
        names: &[
            "Persisted", "state_path", "load_persisted", "save_persisted", "persisted_*", "seed_configs",
            "local_qmtcode_seed", "LOCAL_QMTCODE_ID", "startup_state", "reset_app_data", "reset_with_seeds",
            "persisted", "seed_tests",
        ],
        anchors: &[],
    },
    Rule {
        path: "store/connection",
        names: &[
            "connect", "stop_process", "connect_after_exit", "still_exiting", "disconnect", "refresh",
            "refresh_all", "refresh_extras", "live", "fail", "schedule_reconnect", "on_incoming",
            "load_details", "load_extras", "ext", "reconnect_delay",
        ],
        anchors: &[("AgentRuntime", "state"), ("AgentRuntime", "generation"), ("AgentRuntime", "reconnect_attempt")],
    },
    Rule {
        path: "store/models",
        names: &[
            "ModelsRead", "ModelsAnswer", "fetch_models", "parse_models", "hydrate_model_info", "HYDRATE_BYTES",
            "refresh_models", "reload_models", "load_models", "models", "after_models_read", "mode_pick",
            "launch_model", "note_pick", "recent_models", "choose_launch_model", "session_model",
            "session_model_key", "apply_session_model", "follow_mode", "model_to_launch", "RECENT_MODELS",
            "model_node_name",
        ],
        anchors: &[("AgentRuntime", "models")],
    },
    Rule {
        path: "store/catalog",
        names: &[
            "set_pinned", "remember_recent_session", "delete_session", "load_children", "set_lifecycle",
            "merge_sessions", "fetch_session_page", "fetch_session_pages", "schedule_sessions_refresh",
            "root_scope", "CATALOG_PAGES", "CHILD_PAGES", "session_summary",
        ],
        anchors: &[("AgentRuntime", "sessions"), ("AgentRuntime", "children")],
    },
    Rule {
        path: "store/references",
        names: &[
            "DelegateReferences", "session_reference", "reference_on", "discover_delegate_references",
            "wants_delegate_references", "known_reference_pin", "invalidate_reference_glance",
            "load_reference_glance", "reference_glance_stamp",
        ],
        anchors: &[],
    },
    Rule {
        path: "store/hub",
        names: &[
            "OpenSessions", "live_session", "any_session_loading", "link_for", "rebind_sessions",
            "with_session", "adopt", "open", "on_session_event", "quota_host", "send_prompt",
            "set_session_option", "undo_workspace_to", "redo_workspace",
        ],
        anchors: &[("AgentsStore", "open_sessions")],
    },
    Rule { path: "store/launch", names: &["launch", "LaunchState", "launch_profile", "set_launch_profile"], anchors: &[] },
    Rule {
        path: "store/invites",
        names: &["create_invite", "create_invite_here", "dismiss_invite", "revoke_invite", "show_invite_link", "clear_invite_error"],
        anchors: &[],
    },
    Rule {
        path: "store/auth",
        names: &["set_api_key", "clear_api_key", "set_auth_method", "start_oauth", "complete_oauth", "cancel_oauth", "logout_provider", "after_auth_change"],
        anchors: &[],
    },
    Rule {
        path: "store/wire",
        names: &[
            "config_options", "update_options", "apply_option_value", "find_option", "percent_encode",
            "load_error_report", "json_size", "prompt_content", "strs", "str_at", "apply",
        ],
        anchors: &[],
    },
    Rule { path: "store/tests", names: &["tests"], anchors: &[] },
];

fn name_matches(pattern: &str, name: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => pattern == name,
    }
}

/// What kind of item a descriptor in `parent` (like `store/`) is, and the
/// name rules match on. `None` for fields, variants, locals and the module.
#[derive(Debug, PartialEq, Eq)]
enum ItemKind {
    /// A type, free function, constant, macro or inline module: matched by name.
    Named(String),
    /// A method in `impl[Owner]`.
    Method { owner: String, name: String },
}

fn classify(desc: &str, parent: &str) -> Option<ItemKind> {
    let rest = desc.strip_prefix(parent)?;
    if rest.is_empty() {
        return None;
    }
    if rest.starts_with("impl#[") {
        let (owner, name) = method_of(desc).map(|(o, n)| (o.to_string(), n.to_string()))
            .or_else(|| {
                // associated constants: `impl#[T]NAME.`
                let inner = rest.strip_prefix("impl#[")?;
                let (owner, name) = inner.split_once(']')?;
                Some((owner.to_string(), name.trim_end_matches('.').to_string()))
            })?;
        let name = name.rsplit(']').next().unwrap_or(&name).to_string();
        return Some(ItemKind::Method { owner, name });
    }
    if let Some(module) = rest.strip_suffix('/') {
        return (!module.contains('/')).then(|| ItemKind::Named(module.to_string()));
    }
    if rest.contains('/') {
        return None; // inside a nested module
    }
    if let Some(ty) = rest.strip_suffix('#') {
        return (!ty.contains('#')).then(|| ItemKind::Named(ty.to_string()));
    }
    if rest.contains('#') {
        return None; // field or variant of a type
    }
    let name = rest
        .strip_suffix("().")
        .or_else(|| rest.strip_suffix('.'))
        .or_else(|| rest.strip_suffix('!'))?;
    Some(ItemKind::Named(name.to_string()))
}

/// Top-level items defined in `file` by any of `indexes`, in source order of
/// the first index that has them; items only a later index has (code under a
/// different `cfg`) are appended.
fn inventory(indexes: &[&Index], file: &str, parent: &str) -> Vec<(String, ItemKind)> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for index in indexes {
        let mut found: Vec<(i32, String, ItemKind)> = Vec::new();
        for doc in index.documents.iter().filter(|d| d.relative_path == file) {
            for occ in &doc.occurrences {
                if !is_definition(occ) {
                    continue;
                }
                let Some(desc) = descriptor(&occ.symbol) else { continue };
                let Some(kind) = classify(desc, parent) else { continue };
                let line = enclosing(occ).map_or(0, |s| s.start.0);
                found.push((line, desc.to_string(), kind));
            }
        }
        found.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        for (_, desc, kind) in found {
            if seen.insert(desc.clone()) {
                out.push((desc, kind));
            }
        }
    }
    out
}

fn rule_for_name(rules: &[Rule], name: &str) -> Option<usize> {
    rules.iter().position(|r| r.names.iter().any(|p| name_matches(p, name)))
}

/// Build a skeleton plan for the `store.rs` layout.
pub fn store_skeleton(indexes: &[&Index], version: &str) -> Plan {
    skeleton(indexes, version, "src/store.rs", "store/", STORE_RULES)
}

fn skeleton(indexes: &[&Index], version: &str, file: &str, parent: &str, rules: &[Rule]) -> Plan {
    let items = inventory(indexes, file, parent);

    // Field touches of the methods that no name rule claims.
    let mut touches: BTreeMap<String, BTreeSet<FieldRef>> = BTreeMap::new();
    for index in indexes {
        for (def, touched) in function_touches(index, file) {
            touches.entry(def.desc).or_default().extend(touched);
        }
    }

    // Types are placed by name first, so their impl blocks can follow them.
    let mut type_module: BTreeMap<String, usize> = BTreeMap::new();
    for (_, kind) in &items {
        if let ItemKind::Named(name) = kind {
            if let Some(i) = rule_for_name(rules, name) {
                type_module.insert(name.clone(), i);
            }
        }
    }

    let mut buckets: Vec<Vec<String>> = vec![Vec::new(); rules.len()];
    let mut unassigned = Vec::new();
    for (desc, kind) in &items {
        let target = match kind {
            ItemKind::Named(name) => type_module.get(name).copied(),
            ItemKind::Method { owner, .. } if owner != "AgentsStore" => type_module.get(owner).copied(),
            ItemKind::Method { name, .. } => rule_for_name(rules, name).or_else(|| {
                let touched = touches.get(desc)?;
                rules
                    .iter()
                    .enumerate()
                    .map(|(i, r)| {
                        let hits = r
                            .anchors
                            .iter()
                            .filter(|(t, f)| touched.contains(&((*t).to_string(), (*f).to_string())))
                            .count();
                        (hits, i)
                    })
                    .filter(|(hits, _)| *hits > 0)
                    .max_by_key(|(hits, i)| (*hits, std::cmp::Reverse(*i)))
                    .map(|(_, i)| i)
            }),
        };
        match target {
            Some(i) => buckets[i].push(desc.clone()),
            None => unassigned.push(desc.clone()),
        }
    }

    let module = rules
        .iter()
        .zip(buckets)
        .map(|(r, items)| Module { path: r.path.to_string(), items })
        .collect();
    Plan {
        rust_analyzer: version.to_string(),
        source: Some(parent.trim_end_matches('/').to_string()),
        module,
        unassigned,
        allow_changed: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scipdata::fixture::{def, doc, index};

    fn fixture(extra: Vec<scip::types::Occurrence>) -> Index {
        let mut occs = vec![
            def("store/PendingRequest#", 1, 5),
            def("store/PendingRequest#id.", 2, 1),
            def("store/impl#[PendingRequest]is_pending().", 8, 3),
            def("store/impl#[AgentsStore]receive_request().", 20, 10),
            def("store/impl#[AgentsStore]connect().", 40, 10),
            def("store/impl#[AgentsStore]mystery().", 60, 10),
            def("store/parse_models().", 80, 10),
            def("store/tests/", 100, 50),
            def("store/tests/a_test().", 101, 5),
        ];
        occs.extend(extra);
        index("1.0.0", vec![doc("src/store.rs", occs)])
    }

    #[test]
    fn items_land_in_their_d5_module() {
        let host = fixture(vec![]);
        let plan = store_skeleton(&[&host], "1.0.0");
        let get = |p: &str| plan.module.iter().find(|m| m.path == p).unwrap().items.clone();
        assert_eq!(
            get("store/requests"),
            vec![
                "store/PendingRequest#",
                "store/impl#[PendingRequest]is_pending().",
                "store/impl#[AgentsStore]receive_request()."
            ]
        );
        assert_eq!(get("store/connection"), vec!["store/impl#[AgentsStore]connect()."]);
        assert_eq!(get("store/models"), vec!["store/parse_models()."]);
        assert_eq!(get("store/tests"), vec!["store/tests/"]);
        assert_eq!(plan.unassigned, vec!["store/impl#[AgentsStore]mystery()."]);
    }

    #[test]
    fn wasm_only_items_are_included() {
        let host = fixture(vec![]);
        let wasm = fixture(vec![def("store/impl#[AgentsStore]fail().", 200, 5)]);
        let plan = store_skeleton(&[&host, &wasm], "1.0.0");
        let connection = plan.module.iter().find(|m| m.path == "store/connection").unwrap();
        assert!(connection.items.contains(&"store/impl#[AgentsStore]fail().".to_string()));
    }

    #[test]
    fn emitted_toml_parses_back() {
        let plan = store_skeleton(&[&fixture(vec![])], "1.0.0");
        let back: Plan = toml::from_str(&plan.to_toml().unwrap()).unwrap();
        assert_eq!(back, plan);
    }
}
