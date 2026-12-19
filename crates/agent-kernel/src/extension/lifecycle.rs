use super::contract::{After, Extension, WeakAgentRuntime};
use super::error::{ExtensionError, InstallError};
use super::ids::{ExtensionId, PortId};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

/// How long a single extension may take to stop, unless the builder says
/// otherwise.
pub(super) const DEFAULT_STOP_DEADLINE: Duration = Duration::from_secs(5);

/// How long the whole shutdown waits, unless the builder says otherwise.
pub(super) const DEFAULT_SHUTDOWN_CAP: Duration = Duration::from_secs(15);

/// Where the extensions are in their life.
enum State {
    /// Installed, not started.
    New,
    /// Started; the indices in the order they were started.
    Running(Vec<usize>),
    /// Stopped, or startup was aborted. Nothing is stopped again.
    Stopped,
}

/// Starts the extensions of a runtime in an order computed from what they
/// declare, and stops them in the reverse.
pub(super) struct Lifecycle {
    extensions: Vec<Arc<dyn Extension>>,
    order: Vec<usize>,
    stop_deadline: Duration,
    shutdown_cap: Duration,
    state: tokio::sync::Mutex<State>,
}

impl Lifecycle {
    pub(super) fn new(
        extensions: Vec<Arc<dyn Extension>>,
        providers: &HashMap<PortId, Vec<ExtensionId>>,
        stop_deadline: Duration,
        shutdown_cap: Duration,
    ) -> Result<Self, InstallError> {
        let order = start_order(&extensions, providers)?;
        Ok(Self {
            extensions,
            order,
            stop_deadline,
            shutdown_cap,
            state: tokio::sync::Mutex::new(State::New),
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn start_order(&self) -> Vec<ExtensionId> {
        self.order
            .iter()
            .map(|&index| self.extensions[index].id())
            .collect()
    }

    pub(super) async fn start(&self, runtime: &WeakAgentRuntime) -> Result<(), ExtensionError> {
        let mut state = self.state.lock().await;
        if !matches!(*state, State::New) {
            return Ok(());
        }
        // Progress is kept in the state, not in a local: if this future is
        // dropped while an extension starts, `stop` still stops the ones
        // that started, and a second `start` starts none of them again.
        *state = State::Running(Vec::with_capacity(self.order.len()));
        for &index in &self.order {
            let extension = &self.extensions[index];
            match extension.start(runtime).await {
                Ok(()) => {
                    if let State::Running(started) = &mut *state {
                        started.push(index);
                    }
                }
                Err(source) => {
                    // What was started is stopped, in reverse, before the
                    // failure is reported.
                    let started = match std::mem::replace(&mut *state, State::Stopped) {
                        State::Running(started) => started,
                        State::New | State::Stopped => Vec::new(),
                    };
                    self.stop_started(started).await;
                    return Err(ExtensionError::Start {
                        extension: extension.id(),
                        source: Box::new(source),
                    });
                }
            }
        }
        Ok(())
    }

    pub(super) async fn stop(&self) {
        let mut state = self.state.lock().await;
        let started = match std::mem::replace(&mut *state, State::Stopped) {
            State::Running(started) => started,
            State::New | State::Stopped => return,
        };
        self.stop_started(started).await;
    }

    /// Stops the extensions at `started` (in start order) in reverse.
    ///
    /// The sequence runs in a task of its own. A caller that stops waiting
    /// (a dropped shutdown future) then does not leave the rest unasked:
    /// the state already says `Stopped`, and the task asks every one.
    async fn stop_started(&self, mut started: Vec<usize>) {
        started.reverse();
        let extensions = started
            .iter()
            .map(|&index| self.extensions[index].clone())
            .collect();
        let sequence = tokio::spawn(stop_in_order(
            extensions,
            self.stop_deadline,
            self.shutdown_cap,
        ));
        if let Err(error) = sequence.await {
            tracing::warn!("stopping the extensions failed: {error}");
        }
    }
}

/// Asks each of `extensions` to stop, one after the other.
///
/// An extension that fails is logged and the others are still stopped. One
/// still stopping at its deadline is logged and left to finish in a detached
/// task: the `stop` future is not dropped, because a `stop` cut off at an
/// await point could leave a lease or a published name behind. At the cap
/// every extension not yet asked is asked at once and detached.
async fn stop_in_order(
    extensions: Vec<Arc<dyn Extension>>,
    stop_deadline: Duration,
    shutdown_cap: Duration,
) {
    let cap_at = Instant::now() + shutdown_cap;
    for extension in extensions {
        let id = extension.id();
        let mut task = tokio::spawn(async move { extension.stop().await });
        let now = Instant::now();
        if now >= cap_at {
            tracing::warn!(
                "shutdown reached its limit of {shutdown_cap:?}: extension `{id}` is asked to stop and left to finish in the background"
            );
            continue;
        }
        let budget = stop_deadline.min(cap_at - now);
        match tokio::time::timeout(budget, &mut task).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(error))) => {
                tracing::warn!("extension `{id}` failed to stop: {error}");
            }
            Ok(Err(error)) => {
                tracing::warn!("extension `{id}` panicked while stopping: {error}");
            }
            Err(_) => {
                // Dropping the join handle detaches the task; it runs on.
                tracing::warn!(
                    "extension `{id}` was still stopping after {budget:?}; it finishes in the background"
                );
            }
        }
    }
}

/// The order in which the extensions start: every extension follows what it
/// declared, and the list order breaks ties.
fn start_order(
    extensions: &[Arc<dyn Extension>],
    providers: &HashMap<PortId, Vec<ExtensionId>>,
) -> Result<Vec<usize>, InstallError> {
    let ids: Vec<ExtensionId> = extensions.iter().map(|extension| extension.id()).collect();
    let position = |id: &ExtensionId| ids.iter().position(|candidate| candidate == id);

    let mut dependencies: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); extensions.len()];
    for (index, extension) in extensions.iter().enumerate() {
        for after in extension.after() {
            match after {
                After::Extension(id) => {
                    // An extension that is not composed adds no constraint.
                    if let Some(other) = position(&id).filter(|&other| other != index) {
                        dependencies[index].insert(other);
                    }
                }
                After::Port(port) => {
                    // A port nobody provides adds no constraint.
                    for provider in providers.get(&port).into_iter().flatten() {
                        if let Some(other) = position(provider).filter(|&other| other != index) {
                            dependencies[index].insert(other);
                        }
                    }
                }
            }
        }
    }

    let mut placed = vec![false; extensions.len()];
    let mut order = Vec::with_capacity(extensions.len());
    while order.len() < extensions.len() {
        let next = (0..extensions.len()).find(|&index| {
            !placed[index] && dependencies[index].iter().all(|&other| placed[other])
        });
        let Some(next) = next else {
            let cycle = (0..extensions.len())
                .filter(|&index| !placed[index] && reaches(&dependencies, &placed, index, index))
                .map(|index| ids[index].clone())
                .collect();
            return Err(InstallError::DependencyCycle { extensions: cycle });
        };
        placed[next] = true;
        order.push(next);
    }
    Ok(order)
}

/// Whether `to` can be reached from `from` along dependencies of extensions
/// that are not placed yet.
fn reaches(dependencies: &[BTreeSet<usize>], placed: &[bool], from: usize, to: usize) -> bool {
    let mut seen = vec![false; dependencies.len()];
    let mut stack: Vec<usize> = dependencies[from].iter().copied().collect();
    while let Some(index) = stack.pop() {
        if placed[index] || std::mem::replace(&mut seen[index], true) {
            continue;
        }
        if index == to {
            return true;
        }
        stack.extend(dependencies[index].iter().copied());
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::protocol::Error;
    use crate::extension::{AgentRuntimeBuilder, HostedSession, InstalledExtensions, SessionHost};
    use async_trait::async_trait;
    use querymt_agent_services::test_helpers::warn_capture::WarnEvents;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    type Log = Arc<Mutex<Vec<String>>>;

    #[derive(Clone, Copy)]
    enum Stop {
        Quickly,
        Fails,
        Takes(Duration),
    }

    /// An extension that writes what it does to a shared log.
    struct Probe {
        id: &'static str,
        after: Vec<After>,
        log: Log,
        start_fails: bool,
        stop: Stop,
    }

    impl Probe {
        fn new(id: &'static str, log: &Log) -> Self {
            Self {
                id,
                after: Vec::new(),
                log: log.clone(),
                start_fails: false,
                stop: Stop::Quickly,
            }
        }

        fn after(mut self, id: &'static str) -> Self {
            self.after.push(After::Extension(ExtensionId::new(id)));
            self
        }

        fn stopping(mut self, stop: Stop) -> Self {
            self.stop = stop;
            self
        }

        fn note(&self, what: &str) {
            self.log.lock().unwrap().push(format!("{what} {}", self.id));
        }
    }

    #[async_trait]
    impl Extension for Probe {
        fn id(&self) -> ExtensionId {
            ExtensionId::new(self.id)
        }

        fn after(&self) -> Vec<After> {
            self.after.clone()
        }

        fn install(
            self: Arc<Self>,
            _builder: &mut AgentRuntimeBuilder,
        ) -> Result<(), InstallError> {
            Ok(())
        }

        async fn start(&self, _runtime: &WeakAgentRuntime) -> Result<(), ExtensionError> {
            self.note("start");
            if self.start_fails {
                return Err(ExtensionError::new("cannot start"));
            }
            Ok(())
        }

        async fn stop(&self) -> Result<(), ExtensionError> {
            self.note("stop");
            match self.stop {
                Stop::Quickly => {}
                Stop::Fails => return Err(ExtensionError::new("cannot stop")),
                Stop::Takes(time) => tokio::time::sleep(time).await,
            }
            self.note("stopped");
            Ok(())
        }
    }

    fn log() -> Log {
        Log::default()
    }

    fn compose(probes: Vec<Probe>) -> Result<InstalledExtensions, InstallError> {
        compose_with(probes, |_| {})
    }

    fn compose_with(
        probes: Vec<Probe>,
        configure: impl FnOnce(&mut AgentRuntimeBuilder),
    ) -> Result<InstalledExtensions, InstallError> {
        let mut builder = AgentRuntimeBuilder::new();
        configure(&mut builder);
        for probe in probes {
            builder.extension(Arc::new(probe))?;
        }
        builder.build()
    }

    fn taken(log: &Log) -> Vec<String> {
        std::mem::take(&mut *log.lock().unwrap())
    }

    fn started(installed: &InstalledExtensions) -> Vec<String> {
        installed
            .start_order()
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    #[tokio::test]
    async fn shutdown_order() {
        let log = log();
        let installed = compose(vec![
            Probe::new("A", &log),
            Probe::new("B", &log).after("A"),
            Probe::new("C", &log).after("B"),
        ])
        .unwrap();

        installed.start(&WeakAgentRuntime::new()).await.unwrap();
        installed.stop().await;

        assert_eq!(
            taken(&log),
            [
                "start A",
                "start B",
                "start C",
                "stop C",
                "stopped C",
                "stop B",
                "stopped B",
                "stop A",
                "stopped A"
            ]
        );
    }

    #[tokio::test]
    async fn feature_listed_before_the_one_it_depends_on() {
        let log = log();
        let installed = compose(vec![
            Probe::new("B", &log).after("A"),
            Probe::new("A", &log),
        ])
        .unwrap();
        assert_eq!(started(&installed), ["A", "B"]);

        installed.start(&WeakAgentRuntime::new()).await.unwrap();
        installed.stop().await;

        let events = taken(&log);
        let at = |event: &str| events.iter().position(|e| e == event).expect(event);
        assert!(at("start A") < at("start B"));
        assert!(at("stop B") < at("stop A"));
    }

    #[test]
    fn features_that_depend_on_each_other() {
        let log = log();
        let error = compose(vec![
            Probe::new("A", &log).after("B"),
            Probe::new("B", &log).after("A"),
            // Depends on the cycle but is not part of it.
            Probe::new("C", &log).after("A"),
        ])
        .err()
        .expect("the composition is refused");

        assert!(matches!(error, InstallError::DependencyCycle { .. }));
        let message = error.to_string();
        assert!(
            message.contains("`A`") && message.contains("`B`"),
            "{message}"
        );
        assert!(!message.contains("`C`"), "{message}");
    }

    #[test]
    fn list_order_breaks_ties_and_unknown_dependencies_add_nothing() {
        let log = log();
        let installed = compose(vec![
            Probe::new("one", &log),
            Probe::new("two", &log).after("not composed"),
            Probe::new("three", &log),
        ])
        .unwrap();
        assert_eq!(started(&installed), ["one", "two", "three"]);
    }

    #[tokio::test]
    async fn one_feature_fails_to_stop() {
        let warnings = WarnEvents::default();
        let _guard = warnings.install();
        let log = log();
        let installed = compose(vec![
            Probe::new("A", &log),
            Probe::new("B", &log).after("A").stopping(Stop::Fails),
        ])
        .unwrap();

        installed.start(&WeakAgentRuntime::new()).await.unwrap();
        installed.stop().await;

        assert!(
            taken(&log).contains(&"stopped A".to_string()),
            "A is still stopped"
        );
        assert!(
            warnings.events().iter().any(|fields| fields
                .get("message")
                .is_some_and(|m| m.contains("`B`") && m.contains("cannot stop"))),
            "the error of B is logged at warning level: {:?}",
            warnings.events()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn one_feature_does_not_stop_in_time() {
        let warnings = WarnEvents::default();
        let _guard = warnings.install();
        let log = log();
        let installed = compose(vec![
            Probe::new("A", &log),
            Probe::new("B", &log)
                .after("A")
                .stopping(Stop::Takes(Duration::from_secs(60))),
        ])
        .unwrap();
        installed.start(&WeakAgentRuntime::new()).await.unwrap();
        let began = Instant::now();

        installed.stop().await;

        // A was stopped at B's deadline, and B was not waited for any longer.
        assert_eq!(began.elapsed(), DEFAULT_STOP_DEADLINE);
        let events = taken(&log);
        assert!(events.contains(&"stopped A".to_string()));
        assert!(
            !events.contains(&"stopped B".to_string()),
            "B is still going"
        );
        assert!(
            warnings.events().iter().any(|fields| fields
                .get("message")
                .is_some_and(|m| m.contains("`B`") && m.contains("still stopping"))),
            "the overrun is logged at warning level: {:?}",
            warnings.events()
        );

        // The `stop` of B was not dropped: it runs to its end.
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert!(taken(&log).contains(&"stopped B".to_string()));
    }

    #[tokio::test(start_paused = true)]
    async fn several_features_do_not_stop_in_time() {
        let log = log();
        let slow = Stop::Takes(Duration::from_secs(600));
        let installed = compose_with(
            vec![
                Probe::new("A", &log).stopping(slow),
                Probe::new("B", &log).after("A").stopping(slow),
                Probe::new("C", &log).after("B").stopping(slow),
                Probe::new("D", &log).after("C").stopping(slow),
            ],
            |builder| {
                builder
                    .stop_deadline(Duration::from_secs(10))
                    .shutdown_cap(Duration::from_secs(25));
            },
        )
        .unwrap();
        installed.start(&WeakAgentRuntime::new()).await.unwrap();
        taken(&log);
        let began = Instant::now();

        installed.stop().await;

        // D and C used their 10 s, B only what was left of the cap, and A
        // was asked at once.
        assert_eq!(began.elapsed(), Duration::from_secs(25));
        // The stop of A was started and detached; let the task begin.
        tokio::task::yield_now().await;
        let events = taken(&log);
        for name in ["D", "C", "B", "A"] {
            assert!(
                events.contains(&format!("stop {name}")),
                "{name} was asked: {events:?}"
            );
        }
        assert_eq!(events.iter().filter(|e| e.starts_with("stop ")).count(), 4);
    }

    #[tokio::test]
    async fn shutdown_requested_twice() {
        let log = log();
        let installed = compose(vec![
            Probe::new("A", &log),
            Probe::new("B", &log).after("A"),
        ])
        .unwrap();
        installed.start(&WeakAgentRuntime::new()).await.unwrap();

        installed.stop().await;
        let first = taken(&log);
        installed.stop().await;

        assert_eq!(first.iter().filter(|e| e.starts_with("stop ")).count(), 2);
        assert!(taken(&log).is_empty(), "no feature is stopped again");
    }

    #[tokio::test]
    async fn startup_aborted_by_the_second_feature() {
        let log = log();
        let mut failing = Probe::new("B", &log).after("A");
        failing.start_fails = true;
        let installed = compose(vec![
            Probe::new("A", &log),
            failing,
            Probe::new("C", &log).after("B"),
        ])
        .unwrap();

        let error = installed
            .start(&WeakAgentRuntime::new())
            .await
            .expect_err("startup is aborted");

        assert!(error.to_string().contains("`B`"), "{error}");
        assert_eq!(taken(&log), ["start A", "start B", "stop A", "stopped A"]);
        // The aborted runtime stops nothing more.
        installed.stop().await;
        assert!(taken(&log).is_empty());
    }

    /// Provides a session host that refuses once its extension stopped.
    struct Hosting {
        stopped: Arc<AtomicBool>,
    }

    struct Host {
        stopped: Arc<AtomicBool>,
    }

    #[async_trait]
    impl SessionHost for Host {
        async fn resolve(&self, _session_id: &str) -> Result<Option<HostedSession>, Error> {
            Ok(None)
        }

        async fn resolve_loaded(&self, _session_id: &str) -> Option<HostedSession> {
            None
        }

        async fn adopt(&self, _session_id: &str) -> Result<(), Error> {
            if self.stopped.load(Ordering::SeqCst) {
                return Err(Error::internal_error().data("the session host is stopped"));
            }
            Ok(())
        }
    }

    #[async_trait]
    impl Extension for Hosting {
        fn id(&self) -> ExtensionId {
            ExtensionId::new("hosting")
        }

        fn install(self: Arc<Self>, builder: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
            builder.ports().session_host(Arc::new(Host {
                stopped: self.stopped.clone(),
            }));
            Ok(())
        }

        async fn stop(&self) -> Result<(), ExtensionError> {
            self.stopped.store(true, Ordering::SeqCst);
            // Slow, so the port is called while the stop is in flight.
            tokio::time::sleep(Duration::from_secs(3)).await;
            Ok(())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn port_called_after_stop_answers_without_waiting() {
        let stopped = Arc::new(AtomicBool::new(false));
        let mut builder = AgentRuntimeBuilder::new();
        builder
            .extension(Arc::new(Hosting {
                stopped: stopped.clone(),
            }))
            .unwrap();
        let installed = Arc::new(builder.build().unwrap());
        installed.start(&WeakAgentRuntime::new()).await.unwrap();
        let hosts = installed.ports().session_hosts();
        assert_eq!(hosts.len(), 1);
        assert!(hosts[0].adopt("s").await.is_ok(), "answers while running");

        let stopping = {
            let installed = installed.clone();
            tokio::spawn(async move { installed.stop().await })
        };
        // Let the stop begin: it sets its flag and then sleeps.
        tokio::task::yield_now().await;
        assert!(stopped.load(Ordering::SeqCst), "the stop is in flight");

        // The provider is stopping (and then stopped); the port answers at
        // once. Under paused time, no wait means the clock did not move.
        let asked = Instant::now();
        assert!(
            hosts[0].resolve_loaded("s").await.is_none(),
            "a lookup finds nothing"
        );
        assert!(hosts[0].adopt("s").await.is_err(), "a call is refused");
        assert_eq!(asked.elapsed(), Duration::ZERO);

        stopping.await.unwrap();
        assert_eq!(asked.elapsed(), Duration::from_secs(3));
        assert!(hosts[0].adopt("s").await.is_err());
        assert_eq!(asked.elapsed(), Duration::from_secs(3));
    }
}
