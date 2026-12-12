//! The usage data choice on the store: what the saved value means right now,
//! and how a change reaches the three things it governs (update routing,
//! local agent processes, the app's own exporter). The pure rules are in
//! `crate::usage_data`.

use gpui_kit::*;

use super::{AgentsStore, ConnState, Endpoint};

impl AgentsStore {
    /// Whether reporting to QueryMT is on: the saved choice, unless the
    /// environment forbids it. Not asked yet is off.
    pub fn telemetry_enabled(&self) -> bool {
        crate::usage_data::effective(self.prefs.telemetry, crate::usage_data::env_forbids())
    }

    /// The environment (`QMT_NO_TELEMETRY`) turns reporting off whatever was
    /// saved: the switch cannot change it.
    pub fn telemetry_locked(&self) -> bool {
        crate::usage_data::env_forbids()
    }

    /// Save the choice made on the setup page or in Settings.
    ///
    /// During first-run setup no session exists yet, so local agents that
    /// were started under the other value restart at once. Later they keep
    /// running until the user restarts them (`restart_local_agents`).
    pub fn set_telemetry(&mut self, on: bool, cx: &mut Context<Self>) {
        self.prefs.telemetry = Some(on);
        self.save();
        let in_setup = self.first_run;
        self.apply_telemetry(in_setup, cx);
        cx.notify();
    }

    /// Carry the effective choice to the exporter, and, when `restart`, to
    /// the local agents that run under the other value.
    pub(super) fn apply_telemetry(&mut self, restart: bool, cx: &mut Context<Self>) {
        #[cfg(not(target_family = "wasm"))]
        {
            crate::telemetry::set_user_choice(self.telemetry_enabled());
            if restart {
                let ids = self.telemetry_mismatched_agents();
                for id in ids {
                    self.connect(&id, cx);
                }
            }
        }
        #[cfg(target_family = "wasm")]
        let _ = (restart, cx);
    }

    /// Local process agents that are up and were started under another value
    /// than the current one.
    pub fn telemetry_mismatched_agents(&self) -> Vec<String> {
        let enabled = self.telemetry_enabled();
        self.configs
            .iter()
            .filter(|c| matches!(c.endpoint, Endpoint::Process { .. }))
            .filter(|c| {
                self.runtime.get(&c.id).is_some_and(|rt| {
                    matches!(
                        rt.connection.state,
                        ConnState::Connected | ConnState::Connecting
                    ) && rt.connection.started_telemetry != enabled
                })
            })
            .map(|c| c.id.clone())
            .collect()
    }

    /// Whether Settings should offer to restart local agents.
    pub fn telemetry_restart_pending(&self) -> bool {
        !self.telemetry_mismatched_agents().is_empty()
    }

    /// The fixture's agent as a connected local process that was started with
    /// `started` as its usage data setting, for UI tests.
    #[cfg(test)]
    pub(crate) fn use_local_agent_for_test(&mut self, started: bool) {
        self.configs[0].endpoint = Endpoint::Process {
            command: String::new(),
        };
        let id = self.configs[0].id.clone();
        let rt = self.runtime.entry(id).or_default();
        rt.connection.state = ConnState::Connected;
        rt.connection.started_telemetry = started;
    }

    /// Stop the local agents, wait for them, and start them again, so they
    /// run under the current choice.
    #[cfg(not(target_family = "wasm"))]
    pub fn restart_local_agents(&mut self, cx: &mut Context<Self>) {
        let stop = self.stop_local_agents(super::updates::STOP_TIMEOUT, cx);
        cx.spawn(async move |this, cx| {
            let _ = stop.await;
            let _ = this.update(cx, |s, cx| s.reconnect_stopped(cx));
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AppContext as _, Entity};

    use crate::store::{AgentsStore, ConnState, Endpoint, automations};

    /// A store whose only agent is a connected local process, started with
    /// `started` as its usage data setting.
    fn store_with_local_agent(
        cx: &mut gpui_kit::TestAppContext,
        started: bool,
        first_run: bool,
    ) -> Entity<AgentsStore> {
        cx.new(move |_| {
            let mut store = automations::schedule_ui_fixture();
            store.configs[0].endpoint = Endpoint::Process {
                command: String::new(),
            };
            store.first_run = first_run;
            let rt = store.runtime.entry("test-agent".into()).or_default();
            rt.connection.state = ConnState::Connected;
            rt.connection.started_telemetry = started;
            store
        })
    }

    fn mismatched(cx: &mut gpui_kit::TestAppContext, store: &Entity<AgentsStore>) -> Vec<String> {
        cx.update(|cx| store.read(cx).telemetry_mismatched_agents())
    }

    #[gpui_kit::test]
    fn an_agent_under_the_other_setting_waits_for_a_restart(cx: &mut gpui_kit::TestAppContext) {
        if crate::usage_data::env_forbids() {
            return;
        }
        let store = store_with_local_agent(cx, false, false);
        cx.update(|cx| store.update(cx, |s, cx| s.set_telemetry(false, cx)));
        assert!(mismatched(cx, &store).is_empty());
        // Turned on after the agent started: it keeps running as it was, and
        // Settings offers the restart.
        cx.update(|cx| store.update(cx, |s, cx| s.set_telemetry(true, cx)));
        assert_eq!(mismatched(cx, &store), ["test-agent"]);
        cx.update(|cx| {
            let s = store.read(cx);
            assert!(s.telemetry_restart_pending());
            assert!(!s.runtime["test-agent"].connection.started_telemetry);
            assert_eq!(
                s.runtime["test-agent"].connection.state,
                ConnState::Connected
            );
        });
    }

    #[gpui_kit::test]
    fn a_choice_during_first_run_restarts_local_agents(cx: &mut gpui_kit::TestAppContext) {
        if crate::usage_data::env_forbids() {
            return;
        }
        let store = store_with_local_agent(cx, false, true);
        cx.update(|cx| store.update(cx, |s, cx| s.set_telemetry(true, cx)));
        cx.update(|cx| {
            let s = store.read(cx);
            // Connecting again, under the new setting: no session exists yet.
            assert!(s.runtime["test-agent"].connection.started_telemetry);
            assert_eq!(s.prefs.telemetry, Some(true));
        });
        assert!(mismatched(cx, &store).is_empty());
    }

    #[gpui_kit::test]
    fn websocket_agents_are_never_listed(cx: &mut gpui_kit::TestAppContext) {
        let store = store_with_local_agent(cx, false, false);
        cx.update(|cx| {
            store.update(cx, |s, _| {
                s.configs[0].endpoint = Endpoint::WebSocket {
                    address: "127.0.0.1:1".into(),
                    secure: false,
                };
                s.prefs.telemetry = Some(true);
            })
        });
        assert!(mismatched(cx, &store).is_empty());
    }

    #[gpui_kit::test]
    fn not_asked_yet_is_off(cx: &mut gpui_kit::TestAppContext) {
        let store = store_with_local_agent(cx, false, true);
        cx.update(|cx| {
            let s = store.read(cx);
            assert_eq!(s.prefs.telemetry, None);
            assert!(!s.telemetry_enabled());
            assert!(s.telemetry_undecided() || s.telemetry_locked());
        });
    }

    /// The agent is a real child process: it writes what it sees of
    /// `QMT_NO_TELEMETRY` to a file.
    #[cfg(unix)]
    fn env_seen_by_agent(cx: &mut gpui_kit::TestAppContext, telemetry: bool) -> String {
        use std::os::unix::fs::PermissionsExt as _;
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("seen");
        let agent = dir.path().join("agent.sh");
        std::fs::write(
            &agent,
            format!(
                "#!/bin/sh\nprintf '%s' \"${{QMT_NO_TELEMETRY-unset}}\" > {}\nexec sleep 60\n",
                out.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
        let command = agent.to_str().unwrap().to_owned();
        let store = cx.new(move |_| {
            let mut store = automations::schedule_ui_fixture();
            store.configs[0].endpoint = Endpoint::Process { command };
            store.prefs.telemetry = Some(telemetry);
            store
        });
        cx.update(|cx| store.update(cx, |s, cx| s.connect("test-agent", cx)));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !out.exists() || std::fs::read_to_string(&out).unwrap_or_default().is_empty() {
            assert!(std::time::Instant::now() < deadline, "the agent never ran");
            cx.run_until_parked();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let seen = std::fs::read_to_string(&out).unwrap();
        cx.update(|cx| store.update(cx, |s, cx| s.disconnect("test-agent", cx)));
        seen
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn a_local_agent_is_started_with_the_no_telemetry_variable_when_off(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        assert_eq!(env_seen_by_agent(cx, false), "1");
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn a_local_agent_is_not_told_anything_when_on(cx: &mut gpui_kit::TestAppContext) {
        if crate::usage_data::env_forbids() {
            return; // an inherited variable would be seen
        }
        assert_eq!(env_seen_by_agent(cx, true), "unset");
    }
}
