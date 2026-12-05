//! Turning mesh on or off for the bundled agent (native only).
//!
//! `qmtcode` only reports `features.mesh` while it runs with `--mesh`, so the
//! switch is the command line: the argument is added or removed and the agent
//! is restarted. Only the copy bundled with the app is offered the switch,
//! because only that one is known to be built with mesh support, and only for
//! the plain `qmtcode --acp [--mesh]` form the app itself writes (design in
//! `crate::local_agent::mesh_state`).

use gpui_kit::*;

use super::updates::STOP_TIMEOUT;
use super::{AgentsStore, ConnState, Endpoint};

/// What the app knows about the mesh switch: whether a bundled `qmtcode`
/// exists at all, and the restart a switch is waiting on.
#[derive(Default)]
pub(crate) struct MeshSwitch {
    /// A `qmtcode` is bundled with the app, read once at start.
    pub(crate) bundled: bool,
    /// The agent being restarted by a switch, until it is connected again.
    restart: Option<MeshRestart>,
}

impl MeshSwitch {
    /// Read once at start: whether a `qmtcode` is bundled with the app.
    pub(crate) fn new(bundled: bool) -> Self {
        Self {
            bundled,
            restart: None,
        }
    }
}

/// A mesh switch in flight: which agent is restarting, and into what.
#[derive(Clone, Debug, PartialEq)]
pub struct MeshRestart {
    pub agent: String,
    /// Mesh is on after the restart.
    pub on: bool,
}

impl AgentsStore {
    /// Whether the Mesh page may switch mesh for `id`, and whether it is on
    /// in its command line. `None`: not the bundled agent, or a command line
    /// the app must not rewrite.
    pub fn mesh_switch_state(&self, id: &str) -> Option<bool> {
        if !self.mesh_switch.bundled {
            return None;
        }
        let Endpoint::Process { command } = &self.config(id)?.endpoint else {
            return None;
        };
        crate::local_agent::mesh_state(command)
    }

    /// The agent is a local process whose command line the app wrote, but the
    /// user changed it (or mesh is set another way): the page says so instead
    /// of offering the switch.
    pub fn mesh_switch_is_custom(&self, id: &str) -> bool {
        self.mesh_switch.bundled
            && matches!(
                self.config(id).map(|c| &c.endpoint),
                Some(Endpoint::Process { .. })
            )
            && self.mesh_switch_state(id).is_none()
    }

    /// A switch still going on: the restart, and the reason it failed, if the
    /// agent could not be started again. `None` once the agent is connected,
    /// or when it was disconnected by hand in between.
    pub fn mesh_restart(&self) -> Option<(MeshRestart, Option<String>)> {
        let restart = self.mesh_switch.restart.clone()?;
        match self.runtime.get(&restart.agent).map(|rt| &rt.state) {
            Some(ConnState::Connecting) => Some((restart, None)),
            Some(ConnState::Failed(reason)) => {
                let reason = reason.clone();
                Some((restart, Some(reason)))
            }
            _ => None,
        }
    }

    /// Sessions of `agent_id` open in the app: a restart costs them their
    /// live connection, so the user is asked first.
    pub fn open_session_count(&self, agent_id: &str, cx: &App) -> usize {
        self.open_sessions
            .hub
            .values()
            .filter_map(WeakEntity::upgrade)
            .filter(|session| session.read(cx).key.agent.as_str() == agent_id)
            .count()
    }

    /// Turn mesh on or off for `id`: stop the agent, wait for the process to
    /// exit (the new one takes over its mesh identity), rewrite the command
    /// line and start it again.
    pub fn set_mesh_enabled(&mut self, id: &str, on: bool, cx: &mut Context<Self>) {
        if self.mesh_switch_state(id) != Some(!on) {
            return;
        }
        let id = id.to_string();
        if let Some(rt) = self.runtime.get_mut(&id) {
            rt.action_error = None;
        }
        // The record comes after the stop: disconnecting forgets a switch,
        // and this one is only starting.
        let exit = self.stop_process(&id, cx);
        self.mesh_switch.restart = Some(MeshRestart {
            agent: id.clone(),
            on,
        });
        let wait = cx.background_executor().spawn(async move {
            if let Some(exit) = exit {
                exit.wait(STOP_TIMEOUT);
            }
        });
        cx.spawn(async move |this, cx| {
            wait.await;
            let _ = this.update(cx, |s, cx| {
                // The command line may have been edited while stopping.
                if s.mesh_switch_state(&id) == Some(!on) {
                    if let Some(config) = s.configs.iter_mut().find(|c| c.id == id)
                        && let Endpoint::Process { command } = &mut config.endpoint
                    {
                        *command = crate::local_agent::with_mesh(command, on);
                    }
                    s.save();
                }
                s.connect(&id, cx);
            });
        })
        .detach();
        cx.notify();
    }

    /// A switch whose restart has already happened, for tests that show what
    /// the Mesh page does with it.
    #[cfg(test)]
    pub(crate) fn set_mesh_restart_for_test(&mut self, agent: &str, on: bool) {
        self.mesh_switch.restart = Some(MeshRestart {
            agent: agent.to_owned(),
            on,
        });
    }

    /// The agent is up again, or was disconnected by hand: the switch is
    /// over, and the page goes back to what the agent reports.
    pub(super) fn mesh_restart_done(&mut self, id: &str) {
        if self
            .mesh_switch
            .restart
            .as_ref()
            .is_some_and(|r| r.agent == id)
        {
            self.mesh_switch.restart = None;
        }
    }

    /// Dismiss a failed switch (the page keeps showing the agent's own
    /// failure in Agents).
    pub fn dismiss_mesh_restart(&mut self, cx: &mut Context<Self>) {
        self.mesh_switch.restart = None;
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AppContext as _, Entity, TestAppContext};

    use crate::store::{AgentsStore, ConnState, Endpoint, automations, mesh_toggle::MeshSwitch};

    /// The fixture agent as a local process with `command`, connected, with a
    /// bundled qmtcode next to the app.
    fn store(cx: &mut TestAppContext, command: &str) -> Entity<AgentsStore> {
        let command = command.to_owned();
        cx.new(move |_| {
            let mut store = automations::schedule_ui_fixture();
            store.mesh_switch = MeshSwitch::new(true);
            store.configs[0].endpoint = Endpoint::Process { command };
            store.runtime.entry("test-agent".into()).or_default().state = ConnState::Connected;
            store
        })
    }

    fn command_of(cx: &mut TestAppContext, store: &Entity<AgentsStore>) -> String {
        cx.update(|cx| match &store.read(cx).configs[0].endpoint {
            Endpoint::Process { command } => command.clone(),
            other => panic!("a process agent, not {other:?}"),
        })
    }

    #[gpui_kit::test]
    fn the_switch_is_offered_for_the_bundled_acp_command(cx: &mut TestAppContext) {
        let store = store(cx, "qmtcode --acp");
        cx.update(|cx| {
            let s = store.read(cx);
            assert_eq!(s.mesh_switch_state("test-agent"), Some(false));
            assert!(!s.mesh_switch_is_custom("test-agent"));
            assert_eq!(s.mesh_switch_state("nobody"), None);
        });
    }

    #[gpui_kit::test]
    fn a_command_line_of_the_users_own_is_not_rewritten(cx: &mut TestAppContext) {
        let store = store(cx, "qmtcode --acp --mesh=/ip4/0.0.0.0/tcp/9001");
        cx.update(|cx| {
            let s = store.read(cx);
            assert_eq!(s.mesh_switch_state("test-agent"), None);
            assert!(s.mesh_switch_is_custom("test-agent"));
        });
        cx.update(|cx| store.update(cx, |s, cx| s.set_mesh_enabled("test-agent", false, cx)));
        assert_eq!(
            command_of(cx, &store),
            "qmtcode --acp --mesh=/ip4/0.0.0.0/tcp/9001"
        );
    }

    #[gpui_kit::test]
    fn without_a_bundled_copy_there_is_no_switch(cx: &mut TestAppContext) {
        let store = cx.new(|_| {
            let mut store = automations::schedule_ui_fixture();
            store.configs[0].endpoint = Endpoint::Process {
                command: "qmtcode --acp".into(),
            };
            store
        });
        cx.update(|cx| {
            let s = store.read(cx);
            assert_eq!(s.mesh_switch_state("test-agent"), None);
            assert!(!s.mesh_switch_is_custom("test-agent"));
        });
    }

    #[gpui_kit::test]
    fn a_websocket_agent_has_no_command_line_to_switch(cx: &mut TestAppContext) {
        let store = store(cx, "qmtcode --acp");
        cx.update(|cx| {
            store.update(cx, |s, _| {
                s.configs[0].endpoint = Endpoint::WebSocket {
                    address: "127.0.0.1:42069".into(),
                    secure: false,
                };
            });
            let s = store.read(cx);
            assert_eq!(s.mesh_switch_state("test-agent"), None);
            assert!(!s.mesh_switch_is_custom("test-agent"));
        });
    }

    #[gpui_kit::test]
    fn turning_mesh_on_rewrites_the_command_and_restarts(cx: &mut TestAppContext) {
        let store = store(cx, "qmtcode --acp");
        cx.update(|cx| store.update(cx, |s, cx| s.set_mesh_enabled("test-agent", true, cx)));
        // The switch is in flight: the page says the agent is restarting.
        cx.update(|cx| {
            let restart = store.read(cx).mesh_restart();
            assert!(restart.is_none(), "the agent has not been stopped yet");
        });
        cx.run_until_parked();
        assert_eq!(command_of(cx, &store), "qmtcode --acp --mesh");
        cx.update(|cx| {
            let s = store.read(cx);
            assert_eq!(s.mesh_switch_state("test-agent"), Some(true));
            // `qmtcode` is not on this machine's PATH during tests, so the
            // restart ends in a failure the page can show.
            let (restart, failure) = s.mesh_restart().expect("a switch in flight");
            assert_eq!(restart.agent, "test-agent");
            assert!(restart.on);
            assert!(failure.is_some(), "the fixture command cannot start");
        });
    }

    #[gpui_kit::test]
    fn turning_mesh_off_removes_the_argument(cx: &mut TestAppContext) {
        let store = store(cx, "qmtcode --acp --mesh");
        cx.update(|cx| store.update(cx, |s, cx| s.set_mesh_enabled("test-agent", false, cx)));
        cx.run_until_parked();
        assert_eq!(command_of(cx, &store), "qmtcode --acp");
        cx.update(|cx| {
            store.update(cx, |s, cx| {
                assert!(s.mesh_restart().is_some());
                s.dismiss_mesh_restart(cx);
                assert!(s.mesh_restart().is_none());
            })
        });
    }

    #[gpui_kit::test]
    fn disconnecting_the_agent_by_hand_ends_the_switch(cx: &mut TestAppContext) {
        let store = store(cx, "qmtcode --acp");
        cx.update(|cx| store.update(cx, |s, cx| s.set_mesh_enabled("test-agent", true, cx)));
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(store.read(cx).mesh_restart().is_some());
            store.update(cx, |s, cx| s.disconnect("test-agent", cx));
        });
        cx.update(|cx| assert!(store.read(cx).mesh_restart().is_none()));
    }

    #[gpui_kit::test]
    fn switching_to_what_it_already_is_does_nothing(cx: &mut TestAppContext) {
        let store = store(cx, "qmtcode --acp --mesh");
        cx.update(|cx| store.update(cx, |s, cx| s.set_mesh_enabled("test-agent", true, cx)));
        cx.run_until_parked();
        assert_eq!(command_of(cx, &store), "qmtcode --acp --mesh");
        cx.update(|cx| {
            assert!(store.read(cx).mesh_restart().is_none());
            assert_eq!(
                store.read(cx).runtime["test-agent"].state,
                ConnState::Connected
            );
        });
    }
}
