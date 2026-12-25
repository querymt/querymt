//! Turning mesh on or off for the bundled agent (native only).
//!
//! `qmtcode` only reports `features.mesh` while it runs with `--mesh`, so the
//! switch is the command line: the argument is added or removed and the agent
//! is restarted. Only the copy bundled with the app is offered the switch,
//! because only that one is known to be built with mesh support, and only for
//! the plain `qmtcode --acp [--mesh]` form the app itself writes (design in
//! `crate::local_agent::mesh_state`).

use gpui_kit::*;

use std::time::Duration;

use super::updates::{STOP_TIMEOUT, wait_exits};
use super::{AgentsStore, ConnState, Endpoint};
use crate::panics::background;

/// What the app knows about the mesh switch: whether a bundled `qmtcode`
/// exists at all, and the restart a switch is waiting on.
pub(crate) struct MeshSwitch {
    /// A `qmtcode` is bundled with the app, read once at start.
    pub(crate) bundled: bool,
    /// The agent being restarted by a switch, until it is connected again.
    restart: Option<MeshRestart>,
    /// How long the old process gets to exit before the switch gives up.
    pub(super) stop_timeout: Duration,
}

impl Default for MeshSwitch {
    fn default() -> Self {
        Self::new(false)
    }
}

impl MeshSwitch {
    /// Read once at start: whether a `qmtcode` is bundled with the app.
    pub(crate) fn new(bundled: bool) -> Self {
        Self {
            bundled,
            restart: None,
            stop_timeout: STOP_TIMEOUT,
        }
    }
}

/// A mesh switch in flight: which agent is restarting, and into what.
#[derive(Clone, Debug, PartialEq)]
pub struct MeshRestart {
    pub agent: String,
    /// Mesh is on after the restart.
    pub on: bool,
    /// The old process has not been seen to exit yet.
    stopping: bool,
    /// The agent's connection generation once it was stopped: a later
    /// disconnect, connect or reset of the agent makes this switch stale.
    generation: u64,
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
    pub fn mesh_restart(&self) -> Option<(&MeshRestart, Option<&str>)> {
        let restart = self.mesh_switch.restart.as_ref()?;
        if restart.stopping {
            return Some((restart, None));
        }
        match self
            .runtime
            .get(&restart.agent)
            .map(|rt| &rt.connection.state)
        {
            Some(ConnState::Connecting) => Some((restart, None)),
            Some(ConnState::Failed(reason)) => Some((restart, Some(reason))),
            _ => None,
        }
    }

    /// Sessions of `agent_id` open in the app: a restart costs them their
    /// live connection, so the user is asked first.
    pub fn open_session_count(&self, agent_id: &str, cx: &App) -> usize {
        self.open_sessions
            .all()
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
        // One switch at a time; one that failed may be replaced.
        if self
            .mesh_restart()
            .is_some_and(|(_, failure)| failure.is_none())
        {
            return;
        }
        let id = id.to_string();
        // The agent's files are being replaced: it does not restart now.
        if self.installing() {
            self.runtime.entry(id).or_default().action_error =
                Some("An update is being installed; mesh can be switched when it is done.".into());
            cx.notify();
            return;
        }
        self.runtime.entry(id.clone()).or_default().action_error = None;
        self.stop_process(&id, cx);
        let generation = self
            .runtime
            .get(&id)
            .map_or(0, |rt| rt.connection.generation);
        // The record comes after the stop: disconnecting forgets a switch,
        // and this one is only starting.
        self.mesh_switch.restart = Some(MeshRestart {
            agent: id.clone(),
            on,
            stopping: true,
            generation,
        });
        let waits = self
            .exiting
            .iter()
            .filter(|(agent, _)| *agent == id)
            .cloned()
            .collect();
        let wait = background(
            cx.background_executor(),
            wait_exits(waits, self.mesh_switch.stop_timeout),
        );
        cx.spawn(async move |this, cx| {
            let stopped = wait
                .await
                .is_ok_and(|still_running| still_running.is_empty());
            let _ = this.update(cx, |s, cx| {
                s.continue_mesh_switch(&id, on, generation, stopped, cx)
            });
        })
        .detach();
        cx.notify();
    }

    /// The old process has exited (`stopped`) or did not in time: rewrite the
    /// command line, and start the agent again only in the first case. A
    /// switch that something else ended or replaced meanwhile (a disconnect,
    /// a reset, a newer switch) does neither.
    fn continue_mesh_switch(
        &mut self,
        id: &str,
        on: bool,
        generation: u64,
        stopped: bool,
        cx: &mut Context<Self>,
    ) {
        let current = self.mesh_switch.restart.as_ref().is_some_and(|restart| {
            restart.agent == id && restart.generation == generation && restart.stopping
        }) && self
            .runtime
            .get(id)
            .is_some_and(|rt| rt.connection.generation == generation);
        if !current {
            // Something else connected or disconnected the agent meanwhile.
            // This switch is over with it: its record must not stay behind
            // as a restart that nothing will finish (a newer switch has its
            // own generation and is left alone).
            let ours = self.mesh_switch.restart.as_ref().is_some_and(|restart| {
                restart.agent == id && restart.generation == generation && restart.stopping
            });
            if ours {
                self.mesh_switch.restart = None;
                cx.notify();
            }
            return;
        }
        if let Some(restart) = &mut self.mesh_switch.restart {
            restart.stopping = false;
        }
        // The command line may have been edited while stopping.
        if self.mesh_switch_state(id) == Some(!on) {
            if let Some(config) = self.configs.iter_mut().find(|c| c.id == id)
                && let Endpoint::Process { command } = &mut config.endpoint
            {
                *command = crate::local_agent::with_mesh(command, on);
            }
            self.save();
        }
        if stopped {
            self.connect(id, cx);
            return;
        }
        // The old process still owns the agent's mesh identity: nothing is
        // started beside it. "Try again" starts the agent once it has gone.
        if let Some(rt) = self.runtime.get_mut(id) {
            let reason = "The previous process did not exit in time.".to_string();
            rt.log_error(reason.clone());
            rt.connection.state = ConnState::Failed(reason);
        }
        cx.notify();
    }

    /// A switch whose restart has already happened, for tests that show what
    /// the Mesh page does with it.
    #[cfg(test)]
    pub(crate) fn set_mesh_restart_for_test(&mut self, agent: &str, on: bool) {
        self.mesh_switch.restart = Some(MeshRestart {
            agent: agent.to_owned(),
            on,
            stopping: false,
            generation: 0,
        });
    }

    /// The agent is up again, or was disconnected by hand: the switch is
    /// over, and the page goes back to what the agent reports. Whether there
    /// was a switch of this agent to end.
    pub(super) fn mesh_restart_done(&mut self, id: &str) -> bool {
        let ours = self
            .mesh_switch
            .restart
            .as_ref()
            .is_some_and(|r| r.agent == id);
        if ours {
            self.mesh_switch.restart = None;
        }
        ours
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
        // A restart ends in the same failure on every machine, whatever
        // `qmtcode` it has installed.
        crate::local_agent::hide_qmtcode_for_test();
        cx.new(move |_| {
            let mut store = automations::schedule_ui_fixture();
            store.mesh_switch = MeshSwitch::new(true);
            store.configs[0].endpoint = Endpoint::Process { command };
            store
                .runtime
                .entry("test-agent".into())
                .or_default()
                .connection
                .state = ConnState::Connected;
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
        // The switch is in flight: the page says the agent is restarting,
        // also while the old process is still going away.
        cx.update(|cx| {
            let (restart, failure) = store.read(cx).mesh_restart().expect("stopping");
            assert_eq!(restart.agent, "test-agent");
            assert!(failure.is_none());
        });
        cx.run_until_parked();
        assert_eq!(command_of(cx, &store), "qmtcode --acp --mesh");
        cx.update(|cx| {
            let s = store.read(cx);
            assert_eq!(s.mesh_switch_state("test-agent"), Some(true));
            // `qmtcode` is hidden from the resolver, so the restart ends in
            // a failure the page can show.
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
    fn a_second_switch_waits_for_the_first(cx: &mut TestAppContext) {
        let store = store(cx, "qmtcode --acp");
        let generation = |cx: &mut TestAppContext| {
            cx.update(|cx| store.read(cx).runtime["test-agent"].connection.generation)
        };
        cx.update(|cx| store.update(cx, |s, cx| s.set_mesh_enabled("test-agent", true, cx)));
        let first = generation(cx);
        cx.update(|cx| store.update(cx, |s, cx| s.set_mesh_enabled("test-agent", true, cx)));
        assert_eq!(generation(cx), first, "the agent was stopped again");
    }

    #[gpui_kit::test]
    fn a_switch_that_was_ended_meanwhile_changes_nothing(cx: &mut TestAppContext) {
        let store = store(cx, "qmtcode --acp");
        cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.set_mesh_enabled("test-agent", true, cx);
                // Disconnected by hand while the old process goes away.
                s.disconnect("test-agent", cx);
            })
        });
        cx.run_until_parked();
        assert_eq!(command_of(cx, &store), "qmtcode --acp");
        cx.update(|cx| {
            let s = store.read(cx);
            assert_eq!(s.runtime["test-agent"].connection.state, ConnState::Idle);
            assert!(s.mesh_restart().is_none());
        });
    }

    #[gpui_kit::test]
    fn a_process_that_does_not_exit_blocks_the_new_one(cx: &mut TestAppContext) {
        let store = store(cx, "qmtcode --acp");
        // A signal nothing sets yet: an agent that ignores its teardown.
        let exit = crate::transport::Exit::default();
        cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.mesh_switch.stop_timeout = std::time::Duration::from_millis(20);
                s.runtime.get_mut("test-agent").unwrap().connection.exit = Some(exit.clone());
                s.set_mesh_enabled("test-agent", true, cx);
            })
        });
        cx.run_until_parked();
        // The command line is rewritten, but nothing was started beside the
        // old process: the switch failed and the handle is still kept.
        assert_eq!(command_of(cx, &store), "qmtcode --acp --mesh");
        cx.update(|cx| {
            let s = store.read(cx);
            let (_, failure) = s.mesh_restart().expect("a failed switch");
            assert!(failure.unwrap().contains("did not exit"));
            assert_eq!(s.exiting.len(), 1);
        });
        // "Try again" and an install both see the process.
        cx.update(|cx| store.update(cx, |s, cx| s.connect("test-agent", cx)));
        cx.update(|cx| {
            let s = store.read(cx);
            assert!(matches!(
                s.runtime["test-agent"].connection.state,
                ConnState::Failed(_)
            ));
            assert!(s.runtime["test-agent"].action_error.is_some());
        });
        let still_running = std::rc::Rc::new(std::cell::RefCell::new(None));
        cx.update(|cx| {
            store.update(cx, |s, cx| {
                let stop = s.stop_local_agents(std::time::Duration::from_millis(20), cx);
                let slot = still_running.clone();
                cx.spawn(async move |_, _| *slot.borrow_mut() = Some(stop.await))
                    .detach();
            })
        });
        cx.run_until_parked();
        assert_eq!(
            still_running.borrow().clone().expect("the stop finished"),
            Ok(vec!["test-agent".to_owned()])
        );
        // Once it has exited, the agent starts again (and, with no qmtcode
        // here, fails for that reason instead).
        exit.mark();
        cx.update(|cx| store.update(cx, |s, cx| s.connect("test-agent", cx)));
        cx.update(|cx| {
            let s = store.read(cx);
            assert!(s.exiting.is_empty());
            assert_eq!(
                s.runtime["test-agent"].connection.state,
                ConnState::Connecting
            );
        });
    }

    #[gpui_kit::test]
    fn a_connect_during_the_stop_retires_the_switch(cx: &mut TestAppContext) {
        let store = store(cx, "qmtcode --acp");
        cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.set_mesh_enabled("test-agent", true, cx);
                // Started by hand while the old process goes away.
                s.connect("test-agent", cx);
            })
        });
        cx.run_until_parked();
        // The cancelled switch rewrote nothing and left no restart behind.
        assert_eq!(command_of(cx, &store), "qmtcode --acp");
        cx.update(|cx| {
            let s = store.read(cx);
            assert!(s.mesh_restart().is_none(), "a spinner nothing ends");
            // Still free to switch again.
            assert_eq!(s.mesh_switch_state("test-agent"), Some(false));
        });
    }

    #[gpui_kit::test]
    fn an_install_keeps_local_agents_from_starting(cx: &mut TestAppContext) {
        let store = store(cx, "qmtcode --acp");
        cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.updates.state = crate::update::check::UpdateState::Installing;
                let generation = s.runtime["test-agent"].connection.generation;
                s.connect("test-agent", cx);
                s.set_mesh_enabled("test-agent", true, cx);
                let rt = &s.runtime["test-agent"];
                assert_eq!(
                    rt.connection.generation, generation,
                    "nothing was stopped or started"
                );
                assert_eq!(rt.connection.state, ConnState::Connected);
                assert!(rt.action_error.as_deref().unwrap().contains("update"));
                assert!(s.mesh_restart().is_none());
            })
        });
    }

    #[gpui_kit::test]
    fn a_websocket_agent_starts_while_a_process_is_exiting(cx: &mut TestAppContext) {
        let store = store(cx, "qmtcode --acp");
        cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.exiting
                    .push(("test-agent".into(), crate::transport::Exit::default()));
                s.configs[0].endpoint = Endpoint::WebSocket {
                    address: "127.0.0.1:1".into(),
                    secure: false,
                };
                s.connect("test-agent", cx);
                let rt = &s.runtime["test-agent"];
                assert_eq!(rt.connection.state, ConnState::Connecting);
                assert!(rt.action_error.is_none());
            })
        });
    }

    #[gpui_kit::test]
    fn a_reset_starts_the_agent_after_the_old_process_exits(cx: &mut TestAppContext) {
        let store = store(cx, "qmtcode --acp");
        let exit = crate::transport::Exit::default();
        cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.runtime.get_mut("test-agent").unwrap().connection.exit = Some(exit.clone());
                s.stop_process("test-agent", cx);
                let seed = crate::store::AgentConfig {
                    id: "test-agent".into(),
                    name: "qmtcode".into(),
                    endpoint: Endpoint::Process {
                        command: "qmtcode --acp".into(),
                    },
                    auto_start: true,
                    host_managed: false,
                };
                s.reset_with_seeds(vec![seed], cx);
                // Not dropped: the agent waits for the old process.
                assert_eq!(
                    s.runtime["test-agent"].connection.state,
                    ConnState::Connecting
                );
                assert_eq!(s.exiting.len(), 1);
            })
        });
        exit.mark();
        cx.run_until_parked();
        cx.update(|cx| {
            let s = store.read(cx);
            assert!(
                s.exiting.is_empty(),
                "connect ran once the process was gone"
            );
            assert!(s.runtime.contains_key("test-agent"));
        });
    }

    #[gpui_kit::test]
    fn an_install_stop_marks_the_agent_for_a_session_reload(cx: &mut TestAppContext) {
        let store = store(cx, "qmtcode --acp");
        cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.updates.state = crate::update::check::UpdateState::Idle;
                let stop = s.stop_local_agents(std::time::Duration::from_millis(20), cx);
                cx.spawn(async move |_, _| drop(stop.await)).detach();
                // The stop forgets any mesh record and the attempt count; the
                // mark survives until the agent has initialized again.
                s.reconnect_stopped(cx);
                assert!(s.take_install_reload("test-agent"));
                assert!(!s.take_install_reload("test-agent"));
            })
        });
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
                store.read(cx).runtime["test-agent"].connection.state,
                ConnState::Connected
            );
        });
    }
}
