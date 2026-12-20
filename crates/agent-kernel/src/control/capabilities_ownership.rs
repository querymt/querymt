//! Which items of the `querymt/capabilities` report belong to an extension
//! that has left the kernel (tasks 3.14 and 3.15, design D4).
//!
//! `crates/agent-kernel/tests/fixtures/capabilities`
//! holds the report of the whole runtime as it was before the split. The
//! kernel's golden test composes only the kernel's own extensions, so it
//! compares what the kernel registers: [`without_extracted`] takes the items
//! of every extracted package out of the baseline. The package's own items
//! are checked against the same baseline files by a test over the full
//! composition (`crates/agent/tests/it/capabilities_golden.rs`) with
//! [`Extracted::owned`], which reads exactly the slice the table names. There
//! is one table, so an extraction adds one row here and nothing else.
//!
//! Test-only: compiled for the kernel's tests and the `test-support` feature.
#![allow(
    missing_docs,
    unreachable_pub,
    reason = "test-only table; its items are public for other packages' tests and need no docs"
)]

use serde_json::{Map, Value};

/// What one extracted package adds to the report.
pub struct Extracted {
    /// The package, for messages.
    pub package: &'static str,
    /// Methods whose name starts with one of these belong to the package.
    pub method_prefixes: &'static [&'static str],
    /// Notifications whose name starts with one of these belong to the package.
    pub notification_prefixes: &'static [&'static str],
    /// Keys of `features` the package sets.
    pub flags: &'static [&'static str],
    /// Top-level keys of the report (outside `methods`, `notifications` and
    /// `features`) the package sets: the ACP extension's `elicitation_recovery`.
    pub parts: &'static [&'static str],
    /// Keys of `transport` the package sets (the root's `websocket`).
    pub transport: &'static [&'static str],
    /// The package lists its items only in some states of the runtime (the
    /// worktree methods need a workspace service), so the golden test of the
    /// plain composition does not compare them against every baseline state;
    /// the package has a test of its own for each state.
    pub conditional: bool,
}

/// One row per package that has left the kernel; task 3.11 added the scheduler.
/// Step (d) of every extraction (group 8, tasks 6.x and 9.x) adds its row.
pub const EXTRACTED: &[Extracted] = &[
    Extracted {
        package: "querymt-agent-scheduler",
        method_prefixes: &["querymt/schedules/"],
        notification_prefixes: &["querymt/schedules/"],
        flags: &["schedules", "remote_schedules"],
        parts: &[],
        transport: &[],
        conditional: false,
    },
    Extracted {
        package: "querymt-agent-delegation",
        method_prefixes: &["querymt/agents/"],
        notification_prefixes: &["querymt/agents/", "querymt/session/delegationUpdate"],
        flags: &[],
        parts: &[],
        transport: &[],
        conditional: false,
    },
    Extracted {
        package: "querymt-agent-providers",
        method_prefixes: &[
            "querymt/auth/",
            "querymt/models",
            "querymt/refreshModels",
            "querymt/modelInfo",
            "querymt/recipes/",
        ],
        notification_prefixes: &["querymt/models/changed", "querymt/recipes/"],
        flags: &["auth", "auth_account", "models"],
        parts: &[],
        transport: &[],
        conditional: false,
    },
    Extracted {
        package: "querymt-agent-worktree",
        method_prefixes: &["querymt/worktree/"],
        notification_prefixes: &[],
        flags: &[],
        parts: &[],
        transport: &[],
        conditional: true,
    },
    // The ACP extension (task 9.2, deviations.md DEV-185): the two recovery
    // methods, the three recovery notifications and the report's top-level
    // `elicitation_recovery`.
    Extracted {
        package: "querymt-agent-acp",
        method_prefixes: &["querymt/elicitation/"],
        notification_prefixes: &["querymt/elicitation/"],
        flags: &[],
        parts: &["elicitation_recovery"],
        transport: &[],
        conditional: false,
    },
    // The root's profiles extension (task 9.6, deviations.md DEV-199 Q5):
    // listed only with profiles or a mesh, so conditional. `querymt/updatePlugins`
    // is not in the row: no baseline lists it.
    Extracted {
        package: "querymt-agent (profiles)",
        method_prefixes: &[
            "querymt/profiles",
            "querymt/profile/",
            "querymt/session/setDelegateModel",
            "querymt/session/delegateModels",
        ],
        notification_prefixes: &["querymt/session/delegateModelsChanged"],
        flags: &["profiles"],
        parts: &[],
        transport: &[],
        conditional: true,
    },
    // The root's WebSocket transport flag (task 9.7, deviations.md DEV-212, the
    // user's "9.7 api flag" point 4): the kernel reports `websocket: false`; the
    // root's report contribution sets it from its `api` feature. The row owns
    // no method, so the loop of the golden test over the unconditional rows
    // (which asserts every such row owns a method) does not apply to it:
    // `conditional`, with the test `websocket_transport_is_reported_only_with_the_api_feature`
    // of the root as its own test.
    Extracted {
        package: "querymt-agent (api)",
        method_prefixes: &[],
        notification_prefixes: &[],
        flags: &[],
        parts: &[],
        transport: &["websocket"],
        conditional: true,
    },
];

fn owns(prefixes: &[&str], name: &Value) -> bool {
    name.as_str()
        .is_some_and(|name| prefixes.iter().any(|prefix| name.starts_with(prefix)))
}

impl Extracted {
    /// The package's slice of a report: its methods and notifications (sorted,
    /// the report lists in registration order) and the values of its flags.
    pub fn owned(&self, report: &Value) -> Value {
        let slice = |list: &str, prefixes: &[&str]| {
            let mut names: Vec<Value> = report[list]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter(|n| owns(prefixes, n))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            names.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
            Value::Array(names)
        };
        let flags: Map<String, Value> = self
            .flags
            .iter()
            .map(|flag| ((*flag).to_owned(), report["features"][*flag].clone()))
            .collect();
        let parts: Map<String, Value> = self
            .parts
            .iter()
            .map(|part| ((*part).to_owned(), report[*part].clone()))
            .collect();
        serde_json::json!({
            "methods": slice("methods", self.method_prefixes),
            "notifications": slice("notifications", self.notification_prefixes),
            "features": flags,
            "parts": parts,
        })
    }
}

/// The baseline as the kernel alone reports it: the items of every extracted
/// package are removed and its flags are `false`.
pub fn without_extracted(baseline: &mut Value) {
    for extracted in EXTRACTED {
        for (list, prefixes) in [
            ("methods", extracted.method_prefixes),
            ("notifications", extracted.notification_prefixes),
        ] {
            if let Some(items) = baseline.get_mut(list).and_then(Value::as_array_mut) {
                items.retain(|item| !owns(prefixes, item));
            }
        }
        if let Some(features) = baseline.get_mut("features").and_then(Value::as_object_mut) {
            for flag in extracted.flags {
                features.insert((*flag).to_owned(), false.into());
            }
        }
        if let Some(transport) = baseline.get_mut("transport").and_then(Value::as_object_mut) {
            for key in extracted.transport {
                transport.insert((*key).to_owned(), false.into());
            }
        }
        if let Some(report) = baseline.as_object_mut() {
            for part in extracted.parts {
                report.remove(*part);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owned_and_kernel_parts_partition_a_report() {
        let report = serde_json::json!({
            "methods": [
                "querymt/schedules/list",
                "querymt/models",
                "querymt/session/steer",
                "querymt/schedules/create"
            ],
            "notifications": [
                "querymt/schedules/changed",
                "querymt/models/changed",
                "querymt/session/updated"
            ],
            "features": {"schedules": true, "remote_schedules": false, "mesh": true},
        });
        let owned = EXTRACTED[0].owned(&report);
        assert_eq!(
            owned["methods"],
            serde_json::json!(["querymt/schedules/create", "querymt/schedules/list"])
        );
        assert_eq!(
            owned["notifications"],
            serde_json::json!(["querymt/schedules/changed"])
        );
        assert_eq!(owned["features"]["schedules"], true);
        let mut kernel = report.clone();
        without_extracted(&mut kernel);
        assert_eq!(
            kernel["methods"],
            serde_json::json!(["querymt/session/steer"])
        );
        assert_eq!(
            kernel["notifications"],
            serde_json::json!(["querymt/session/updated"])
        );
        let kernel_names: Vec<&Value> = kernel["methods"]
            .as_array()
            .into_iter()
            .chain(kernel["notifications"].as_array())
            .flatten()
            .collect();
        for name in ["querymt/models", "querymt/models/changed"] {
            assert!(
                !kernel_names.iter().any(|kept| kept.as_str() == Some(name)),
                "{name} is the providers row's, not the kernel's"
            );
        }
        assert_eq!(kernel["features"]["schedules"], false);
        assert_eq!(kernel["features"]["mesh"], true);
    }
}
