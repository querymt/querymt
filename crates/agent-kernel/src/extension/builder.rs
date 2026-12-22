use super::contract::Extension;
use super::error::InstallError;
use super::ids::{ExtensionId, PortId};
use super::installed::InstalledExtensions;
use super::lifecycle::{DEFAULT_SHUTDOWN_CAP, DEFAULT_STOP_DEADLINE, Lifecycle};
use super::ports::{Ports, PortsMut};
use super::router::Router;
use super::stage::{Handles, StageTable};
use querymt_agent_core::stage::Stage;
use querymt_agent_core::type_map::TypeMap;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

/// Collects what extensions contribute to a runtime and checks that the
/// composition holds together.
///
/// The composition root creates one, installs the extensions of a build in
/// order with [`extension`](Self::extension), and calls
/// [`build`](Self::build). The order of the calls is the contribution order:
/// it decides the order of the providers of a list port and of the handlers
/// within one phase of a stage, and nothing else (the start order is
/// computed from what the extensions declare).
pub struct AgentRuntimeBuilder {
    ports: Ports,
    single_owners: HashMap<PortId, ExtensionId>,
    providers: HashMap<PortId, Vec<ExtensionId>>,
    pub(super) router: Router,
    stages: StageTable,
    tool_state: TypeMap,
    extensions: Vec<Arc<dyn Extension>>,
    required: Vec<(ExtensionId, PortId)>,
    installing: Option<ExtensionId>,
    deferred: Option<InstallError>,
    /// The first extension whose `install` failed. Part of its contributions
    /// may already be registered, so the builder cannot build any more.
    failed: Option<ExtensionId>,
    stop_deadline: Duration,
    shutdown_cap: Duration,
}

impl Default for AgentRuntimeBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// The name under which a contribution made outside any extension is
/// reported.
const COMPOSITION_ROOT: ExtensionId = ExtensionId::new("composition root");

impl AgentRuntimeBuilder {
    test_support_pub! {
    /// A builder with no extension.
    #[must_use]
    fn new() -> Self {
        Self {
            ports: Ports::default(),
            single_owners: HashMap::new(),
            providers: HashMap::new(),
            router: Router::default(),
            stages: StageTable::default(),
            tool_state: TypeMap::new(),
            extensions: Vec::new(),
            required: Vec::new(),
            installing: None,
            deferred: None,
            failed: None,
            stop_deadline: DEFAULT_STOP_DEADLINE,
            shutdown_cap: DEFAULT_SHUTDOWN_CAP,
        }
    }
    }

    /// The extension that is installing, for errors.
    pub(super) fn installing(&self) -> ExtensionId {
        self.installing.clone().unwrap_or(COMPOSITION_ROOT)
    }

    /// Remembers the first registration error that a chained call cannot
    /// return; `extension` and `build` report it.
    pub(super) fn defer(&mut self, error: InstallError) {
        self.deferred.get_or_insert(error);
    }

    /// Installs `extension`: calls its `install`, which registers its
    /// contributions on this builder.
    ///
    /// # Errors
    ///
    /// Returns the error of its `install`, a clash of a method, a
    /// notification or a single port with an extension installed before, or
    /// `DuplicateExtension` when its id is taken.
    pub fn extension(&mut self, extension: Arc<dyn Extension>) -> Result<&mut Self, InstallError> {
        let id = extension.id();
        if self.extensions.iter().any(|installed| installed.id() == id) {
            return Err(InstallError::DuplicateExtension { extension: id });
        }
        self.installing = Some(id.clone());
        let installed = extension.clone().install(self);
        self.installing = None;
        let deferred = self.deferred.take();
        if let Some(error) = installed.err().or(deferred) {
            // Whatever the extension registered before it failed stays in
            // the builder; `build` refuses rather than serve half of it.
            self.failed.get_or_insert(id);
            return Err(error);
        }
        self.extensions.push(extension);
        Ok(self)
    }

    /// The ports of the extension that is installing.
    pub fn ports(&mut self) -> PortsMut<'_> {
        PortsMut {
            ports: &mut self.ports,
            single_owners: &mut self.single_owners,
            providers: &mut self.providers,
            current: self.installing.clone().unwrap_or(COMPOSITION_ROOT),
        }
    }

    /// Declares that the installing extension cannot work without `port`.
    /// Building fails with `InstallError::MissingPort` when no extension
    /// provides it.
    /// Extension API of design D2, no caller outside the kernel yet.
    pub fn require(&mut self, port: PortId) {
        let extension = self.installing();
        self.required.push((extension, port));
    }

    /// Registers `handler` for stage `S`. Handlers run in contribution order
    /// within their phase.
    pub fn handler<S: Stage>(&mut self, handler: Arc<dyn Handles<S>>) -> &mut Self {
        self.stages.add::<S>(handler);
        self
    }

    /// Registers what the installing extension's tools read. The kernel puts
    /// every registered value into each tool context it builds, and a tool
    /// reads it as `cx.extensions().get::<Arc<T>>()` (design D5). One value
    /// per type: a second registration of the same type replaces the first.
    pub fn tool_state<T: Send + Sync + 'static>(&mut self, value: Arc<T>) -> &mut Self {
        self.tool_state.insert(value);
        self
    }

    /// States that the installing extension has rules for the owner's turns
    /// that a turn not acting for the owner would bypass (a mandatory
    /// admission rule, for example). The kernel refuses such a turn while
    /// `predicate` answers `true`. An extension that registers a `Decide`
    /// handler for a stage that is not raised on a restricted turn registers
    /// this (design D6).
    pub fn has_owner_rules(
        &mut self,
        predicate: impl Fn() -> bool + Send + Sync + 'static,
    ) -> &mut Self {
        self.stages.add_owner_rules(Arc::new(predicate));
        self
    }

    /// States that a handler of the installing extension may modify the
    /// workspace while a tool segment is prepared, so the kernel waits for
    /// the pre-turn snapshot before preparing a segment while `predicate`
    /// answers `true`.
    pub fn may_modify_workspace_in_tool_segment(
        &mut self,
        predicate: impl Fn() -> bool + Send + Sync + 'static,
    ) -> &mut Self {
        self.stages.add_workspace_modifier(Arc::new(predicate));
        self
    }

    /// States whether the installing extension lets a stored session be
    /// resumed from cold for a turn that does not act for the owner (a
    /// confined peer). The kernel allows it when its own conditions hold, no
    /// extension states owner rules and every registered predicate answers
    /// `true`. An extension whose state a cold resume would not rebuild (a
    /// managed workspace, for example) registers `|| false`. It does not
    /// register the owner-rules predicate for this (design D6).
    pub fn restricted_cold_resume(
        &mut self,
        predicate: impl Fn() -> bool + Send + Sync + 'static,
    ) -> &mut Self {
        self.stages.add_cold_resume(Arc::new(predicate));
        self
    }

    /// The longest a single extension may take to stop (5 s by default). An
    /// extension that overruns is logged and goes on stopping in a detached
    /// task.
    pub fn stop_deadline(&mut self, deadline: Duration) -> &mut Self {
        self.stop_deadline = deadline;
        self
    }

    /// The longest the whole shutdown waits (15 s by default). At the cap
    /// every extension that has not been asked to stop is asked at once and
    /// shutdown returns.
    pub fn shutdown_cap(&mut self, cap: Duration) -> &mut Self {
        self.shutdown_cap = cap;
        self
    }

    test_support_pub! {
    /// Checks the composition and returns what the runtime installs.
    ///
    /// # Errors
    ///
    /// `MissingPort` for a required port nobody provides,
    /// `DependencyCycle` when extensions declare that they start after each
    /// other, and `Failed` when an earlier [`extension`](Self::extension)
    /// call failed.
    fn build(self) -> Result<InstalledExtensions, InstallError> {
        if let Some(error) = self.deferred {
            return Err(error);
        }
        if let Some(extension) = self.failed {
            return Err(InstallError::Failed {
                extension,
                source: "its install failed earlier and left part of its contributions".into(),
            });
        }
        for (extension, port) in &self.required {
            if !self.ports.provides(*port) {
                return Err(InstallError::MissingPort {
                    port: *port,
                    extension: extension.clone(),
                });
            }
        }
        let lifecycle = Lifecycle::new(
            self.extensions,
            &self.providers,
            self.stop_deadline,
            self.shutdown_cap,
        )?;
        Ok(InstalledExtensions::new(
            self.ports,
            Arc::new(self.stages),
            self.router,
            lifecycle,
            self.tool_state,
        ))
    }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::protocol::Error;
    use crate::extension::{ExtensionError, InstallError as Err_};
    use crate::extension::{
        ForkPlan, ForkSource, LoadedSession, ModelSource, NewSession, Placement, SessionPlacement,
        SourceRefresh,
    };
    use async_trait::async_trait;
    use querymt_agent_protocol_types::models::ModelEntry;

    /// A placement that keeps every session where it was asked for.
    struct Anywhere;

    #[async_trait]
    impl SessionPlacement for Anywhere {
        async fn place_new(&self, _: NewSession<'_>) -> Result<Option<Placement>, Error> {
            Ok(None)
        }
        async fn place_loaded(
            &self,
            _: LoadedSession<'_>,
            _: Option<&Placement>,
        ) -> Result<Option<Placement>, Error> {
            Ok(None)
        }
        async fn bind_new(&self, _: &Placement, _: &str) -> Result<(), Error> {
            Ok(())
        }
        async fn in_managed_checkout(
            &self,
            _: &str,
            _: Option<&std::path::Path>,
        ) -> Result<bool, Error> {
            Ok(false)
        }
        async fn resolve_bound(
            &self,
            _: &str,
            _: Option<&std::path::Path>,
        ) -> Result<Option<Placement>, Error> {
            Ok(None)
        }
        async fn plan_fork(&self, _: ForkSource<'_>) -> Result<Option<ForkPlan>, Error> {
            Ok(None)
        }
        async fn commit_fork(&self, _: ForkPlan, _: &str) -> Result<Placement, Error> {
            Ok(Placement::local())
        }
        async fn release(&self, _: &Placement, _: &str, _: &Error) -> Result<(), Error> {
            Ok(())
        }
    }

    struct Source(&'static str);

    #[async_trait]
    impl ModelSource for Source {
        fn epoch(&self) -> u64 {
            0
        }
        fn withdrawals(&self) -> u64 {
            0
        }
        fn force_refresh(&self) {}
        async fn refresh(&self, _: crate::extension::RefreshBudget) -> Option<SourceRefresh> {
            Some(SourceRefresh::of(
                0,
                vec![ModelEntry::catalog(self.0, "model")],
            ))
        }
    }

    /// A handler that answers nothing: only its registration is tested.
    struct Unused;

    #[async_trait]
    impl crate::extension::BuiltinCommandHandler for Unused {
        async fn handle(
            &self,
            _: &crate::agent::AgentRuntime,
            _: querymt_agent_core::slash::builtin::BuiltinInvocation,
            _: &crate::acp::protocol::PromptRequest,
        ) -> Result<crate::acp::protocol::PromptResponse, Error> {
            Err(Error::internal_error())
        }
    }

    /// What a test extension does on install.
    enum Install {
        Builtin(querymt_agent_core::slash::builtin::Builtin),
        Placement,
        Source(&'static str),
        Require(PortId),
    }

    struct Named(&'static str, Install);

    #[async_trait]
    impl Extension for Named {
        fn id(&self) -> ExtensionId {
            ExtensionId::new(self.0)
        }

        fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), Err_> {
            match &self.1 {
                Install::Builtin(builtin) => {
                    b.ports().builtin_command(*builtin, Arc::new(Unused))?
                }
                Install::Placement => b.ports().session_placement(Arc::new(Anywhere))?,
                Install::Source(name) => b.ports().model_source(Arc::new(Source(name))),
                Install::Require(port) => b.require(*port),
            }
            Ok(())
        }

        async fn stop(&self) -> Result<(), ExtensionError> {
            Ok(())
        }
    }

    #[test]
    fn two_features_decide_where_sessions_live() {
        let mut builder = AgentRuntimeBuilder::new();
        builder
            .extension(Arc::new(Named("worktree", Install::Placement)))
            .expect("the first provider is accepted");

        let error = builder
            .extension(Arc::new(Named("sandbox", Install::Placement)))
            .err()
            .expect("the second provider is refused");

        assert!(matches!(error, InstallError::DuplicatePort { .. }));
        let message = error.to_string();
        assert!(message.contains("session placement"), "{message}");
        assert!(
            message.contains("`worktree`") && message.contains("`sandbox`"),
            "{message}"
        );
        // A builder that refused an extension does not build afterwards.
        let error = builder.build().err().expect("the build is refused too");
        assert!(error.to_string().contains("`sandbox`"), "{error}");
    }

    #[test]
    fn two_features_handle_the_same_builtin_command() {
        use querymt_agent_core::slash::builtin::Builtin;
        let mut builder = AgentRuntimeBuilder::new();
        builder
            .extension(Arc::new(Named(
                "worktree",
                Install::Builtin(Builtin::Worktree),
            )))
            .expect("the first handler is accepted");

        let error = builder
            .extension(Arc::new(Named(
                "sandbox",
                Install::Builtin(Builtin::Worktree),
            )))
            .err()
            .expect("the second handler is refused");

        assert!(matches!(
            error,
            InstallError::DuplicateBuiltinCommand { .. }
        ));
        let message = error.to_string();
        assert!(message.contains("/worktree"), "{message}");
        assert!(
            message.contains("`worktree`") && message.contains("`sandbox`"),
            "{message}"
        );
    }

    #[test]
    fn compact_stays_kernel_code() {
        use querymt_agent_core::slash::builtin::Builtin;
        let mut builder = AgentRuntimeBuilder::new();
        let error = builder
            .extension(Arc::new(Named(
                "worktree",
                Install::Builtin(Builtin::Compact),
            )))
            .err()
            .expect("a handler of /compact is refused");
        assert!(matches!(error, InstallError::KernelBuiltinCommand { .. }));
        assert!(error.to_string().contains("/compact"), "{error}");
    }

    #[test]
    fn feature_composed_without_the_one_it_needs() {
        let mut builder = AgentRuntimeBuilder::new();
        builder
            .extension(Arc::new(Named(
                "delegation",
                Install::Require(PortId::SessionPlacement),
            )))
            .expect("installing records the requirement");

        let error = builder.build().err().expect("the build is refused");

        assert!(matches!(error, InstallError::MissingPort { .. }));
        let message = error.to_string();
        assert!(message.contains("session placement"), "{message}");
        assert!(message.contains("`delegation`"), "{message}");

        // With a provider in the composition the same requirement is met,
        // whichever extension is installed first.
        let mut builder = AgentRuntimeBuilder::new();
        builder
            .extension(Arc::new(Named(
                "delegation",
                Install::Require(PortId::SessionPlacement),
            )))
            .unwrap()
            .extension(Arc::new(Named("worktree", Install::Placement)))
            .unwrap();
        assert!(builder.build().is_ok());
    }

    #[tokio::test]
    async fn list_port_keeps_contribution_order() {
        let mut builder = AgentRuntimeBuilder::new();
        for name in ["first", "second", "third"] {
            builder
                .extension(Arc::new(Named(name, Install::Source(name))))
                .unwrap();
        }
        let installed = builder.build().unwrap();

        let mut providers = Vec::new();
        for source in installed.ports().model_sources() {
            let budget = crate::extension::RefreshBudget {
                node_timeout: std::time::Duration::from_secs(1),
                total_timeout: std::time::Duration::from_secs(1),
                concurrency: 1,
            };
            providers.push(
                source
                    .refresh(budget)
                    .await
                    .unwrap()
                    .models
                    .remove(0)
                    .provider,
            );
        }

        assert_eq!(providers, ["first", "second", "third"]);
        assert!(installed.ports().provides(PortId::ModelSource));
    }

    #[test]
    fn port_nobody_provides_is_none() {
        let installed = AgentRuntimeBuilder::new().build().unwrap();
        let ports = installed.ports();

        assert!(ports.session_placement().is_none());
        assert!(ports.model_selection().is_none());
        assert!(ports.session_tools().is_empty());
        assert!(ports.model_sources().is_empty());
        assert!(ports.member_installers().is_empty());
        assert!(ports.session_hosts().is_empty());
        assert!(!ports.provides(PortId::SessionPlacement));
    }
}
