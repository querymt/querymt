//! The agent's session list while a clip runs: sessions another client starts
//! (`appears`), that finish (`done`) and are archived (`archived`), some of
//! them on a mesh peer (`node`). The fixture agent answers `session/list` from
//! here, and sends the run-state notifications a real agent sends, so the app
//! lists, updates and drops the rows through its own refresh path.

use serde_json::{Value, json};

use super::agent::Out;
use super::scene::SessionCfg;

/// A time is reached once the clock is within a rounding error of it.
const EPS: f64 = 1e-9;

impl SessionCfg {
    /// The clip scripts when this session is listed, or where it runs.
    fn scripted(&self) -> bool {
        self.appears.is_some()
            || self.done.is_some()
            || self.archived.is_some()
            || self.node.is_some()
    }

    /// The agent lists the session at `now`.
    pub(super) fn listed_at(&self, now: f64) -> bool {
        self.appears.is_none_or(|at| now + EPS >= at)
    }

    fn archived_at(&self, now: f64) -> bool {
        self.archived.is_some_and(|at| now + EPS >= at)
    }

    /// `runtimeStatus.phase` at `now`: a session with `done` is at work until
    /// then (`model`, the agent's phase while it waits for the model, unless
    /// the scene names another).
    pub(super) fn phase_at(&self, now: f64) -> &str {
        match self.done {
            Some(at) if now + EPS >= at => "idle",
            Some(_) if self.phase == "idle" => "model",
            _ => &self.phase,
        }
    }

    /// The session's `session/list` entry at `now`. `stamp` is the time of its
    /// last activity for a session the scene gave none (one that is at work
    /// while the clip runs).
    fn list_entry(&self, now: f64, stamp: &str) -> Value {
        let updated = if self.updated.is_empty() && self.appears.is_some() {
            stamp
        } else {
            &self.updated
        };
        let mut entry = json!({
            "sessionId": self.id,
            "cwd": self.cwd,
            "title": self.title,
            "updatedAt": updated,
            "_meta": {
                "querymt": {
                    "lifecycle": { "resolved": false, "archived": self.archived_at(now) },
                },
                "runtimeStatus": { "phase": self.phase_at(now) },
                "querymt/plans": self.plans_json(),
            },
        });
        if let Some(node) = &self.node {
            let meta = &mut entry["_meta"];
            meta["location"] = json!("remote");
            meta["nodeId"] = json!(node.id);
            meta["connectionState"] = json!("connected");
            if let Some(label) = &node.label {
                meta["nodeLabel"] = json!(label);
            }
        }
        entry
    }
}

/// Whether the scene scripts its session list. Without that the list is the
/// one the store was seeded with, and `session/list` stays unanswered.
pub(super) fn scripted(sessions: &[SessionCfg]) -> bool {
    sessions.iter().any(SessionCfg::scripted)
}

/// The mesh peers whose sessions the scene lists, each once.
pub(super) fn nodes(sessions: &[SessionCfg]) -> Vec<String> {
    let mut nodes: Vec<String> = Vec::new();
    for node in sessions.iter().filter_map(|s| s.node.as_ref()) {
        if !nodes.contains(&node.id) {
            nodes.push(node.id.clone());
        }
    }
    nodes
}

/// The answer to `session/list` at `now`: every session listed by then,
/// archived ones too (the agent's default filter is `any`).
pub(super) fn list(sessions: &[SessionCfg], now: f64, stamp: &str) -> Value {
    json!({
        "sessions": sessions
            .iter()
            .filter(|s| s.listed_at(now))
            .map(|s| s.list_entry(now, stamp))
            .collect::<Vec<_>>(),
    })
}

/// Whether `request` is the catalog's `session/list`: root sessions, any
/// lifecycle. The pinned list and a parent's children are other questions.
pub(super) fn asks_for_catalog(request: &Value) -> bool {
    let meta = &request["params"]["_meta"];
    request["method"] == "session/list"
        && meta["session_scope"].as_str().is_none_or(|s| s == "root")
        && meta
            .pointer("/querymt/sessionFilters/pinned")
            .is_none_or(|p| p != &json!(true))
}

/// The answer to `request` at `now` when it asks for the catalog of a scene
/// that scripts its sessions; `None` leaves it to the rest of the fixture.
pub(super) fn answer(sessions: &[SessionCfg], request: &Value, now: f64) -> Option<Value> {
    (scripted(sessions) && asks_for_catalog(request))
        .then(|| list(sessions, now, &crate::util::rfc3339_now()))
}

/// What the agent tells its clients as the sessions change, in time order:
/// `runtimeChanged` when a session starts running and when it goes idle. An
/// archive sends nothing; the app learns of it from its next list.
pub(super) fn timeline(sessions: &[SessionCfg]) -> Vec<(f64, Out)> {
    let changed = |s: &SessionCfg, at: f64| {
        (
            at,
            Out::Notify {
                method: "_querymt/session/runtimeChanged".into(),
                params: json!({ "session_id": s.id, "runtime": { "phase": s.phase_at(at) } }),
            },
        )
    };
    let mut events: Vec<(f64, Out)> = sessions
        .iter()
        .flat_map(|s| {
            let appears = s.appears.map(|at| changed(s, at));
            let done = s.done.map(|at| changed(s, at));
            appears.into_iter().chain(done)
        })
        .collect();
    events.sort_by(|a, b| a.0.total_cmp(&b.0));
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::SessionSummary;

    fn sessions(text: &str) -> Vec<SessionCfg> {
        #[derive(serde::Deserialize)]
        struct World {
            sessions: Vec<SessionCfg>,
        }
        toml::from_str::<World>(text).expect("sessions").sessions
    }

    const SWARM: &str = r#"
sessions = [
  { id = "s-1", title = "Refactor the parser", cwd = "/workspace/demo", updated = "2026-11-20T10:00:00Z" },
  { id = "w-1", title = "Triage #1 #2", cwd = "/srv/wt/triage-01", node = { id = "peer-a", label = "thor" }, appears = 2.0, done = 5.0, archived = 6.0 },
  { id = "w-2", title = "Triage #3 #4", cwd = "/srv/wt/triage-02", node = { id = "peer-a", label = "thor" }, appears = 3.0, done = 7.0 },
]
"#;

    fn listed(sessions: &[SessionCfg], now: f64) -> Vec<SessionSummary> {
        list(sessions, now, "2026-12-17T09:00:00Z")["sessions"]
            .as_array()
            .expect("sessions")
            .iter()
            .map(|entry| SessionSummary::from_list_entry("a", entry))
            .collect()
    }

    #[test]
    fn a_session_is_listed_from_the_time_it_appears() {
        let world = sessions(SWARM);
        assert!(scripted(&world));
        let ids = |now| -> Vec<String> { listed(&world, now).into_iter().map(|s| s.id).collect() };
        assert_eq!(ids(0.0), ["s-1"]);
        assert_eq!(ids(2.0), ["s-1", "w-1"]);
        assert_eq!(ids(3.5), ["s-1", "w-1", "w-2"]);
    }

    /// The entries go through the app's own parser: a drift in the wire shape
    /// fails here, not as an empty sidebar in a film.
    #[test]
    fn the_app_reads_a_listed_session_as_a_peers_running_then_idle_then_archived() {
        let world = sessions(SWARM);
        let at = |now: f64| listed(&world, now).remove(1);

        let running = at(2.0);
        assert_eq!(running.title, "Triage #1 #2");
        assert_eq!(running.cwd, "/srv/wt/triage-01");
        assert!(running.running() && running.open && running.root);
        assert!(running.lifecycle_known);
        let owner = running.remote.expect("a remote session");
        assert_eq!(
            (owner.node_id.as_str(), owner.name().as_str()),
            ("peer-a", "thor")
        );
        assert!(owner.connected);
        // At work while the clip runs: its last activity is the list's time.
        assert_eq!(running.updated_at, "2026-12-17T09:00:00Z");

        let idle = at(5.0);
        assert!(!idle.running() && idle.open);
        let archived = at(6.0);
        assert!(archived.archived && !archived.open);

        // A session the scene gave a date keeps it, and is local.
        let seeded = listed(&world, 6.0).remove(0);
        assert_eq!(seeded.updated_at, "2026-11-20T10:00:00Z");
        assert!(seeded.remote.is_none() && seeded.open && !seeded.running());
    }

    #[test]
    fn the_timeline_reports_each_start_and_finish_in_time_order() {
        let world = sessions(SWARM);
        let events: Vec<(f64, String, String)> = timeline(&world)
            .into_iter()
            .map(|(at, out)| {
                let Out::Notify { method, params } = out else {
                    panic!("a notification");
                };
                assert_eq!(method, "_querymt/session/runtimeChanged");
                (
                    at,
                    params["session_id"].as_str().unwrap().to_owned(),
                    params["runtime"]["phase"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        let expected = [
            (2.0, "w-1", "model"),
            (3.0, "w-2", "model"),
            (5.0, "w-1", "idle"),
            (7.0, "w-2", "idle"),
        ];
        assert_eq!(events.len(), expected.len());
        for ((at, id, phase), (want_at, want_id, want_phase)) in events.iter().zip(expected) {
            assert_eq!(
                (*at, id.as_str(), phase.as_str()),
                (want_at, want_id, want_phase)
            );
        }
    }

    #[test]
    fn peers_are_named_once_and_an_unscripted_world_is_left_alone() {
        assert_eq!(nodes(&sessions(SWARM)), ["peer-a"]);
        let plain = sessions(r#"sessions = [{ id = "s-1", title = "One", phase = "tools" }]"#);
        assert!(!scripted(&plain));
        assert!(nodes(&plain).is_empty());
        // A phase without `done` is the scene's to keep.
        assert_eq!(plain[0].phase_at(99.0), "tools");
    }

    #[test]
    fn only_the_catalog_request_is_answered() {
        let request =
            |meta: Value| json!({ "method": "session/list", "params": { "_meta": meta } });
        assert!(asks_for_catalog(
            &json!({ "method": "session/list", "params": {} })
        ));
        assert!(asks_for_catalog(&request(
            json!({ "session_scope": "root", "remoteNodeIds": ["peer-a"] })
        )));
        assert!(!asks_for_catalog(&request(
            json!({ "session_scope": "children" })
        )));
        assert!(!asks_for_catalog(&request(json!({
            "session_scope": "root",
            "querymt": { "sessionFilters": { "pinned": true } },
        }))));
        assert!(!asks_for_catalog(
            &json!({ "method": "session/load", "params": {} })
        ));
    }
}
