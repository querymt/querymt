use crate::agent::AgentRuntime;
use crate::agent::local_session::LocalSession;
use async_trait::async_trait;
use futures_util::future::BoxFuture;
use querymt_agent_core::stage::{Stage, StageError, StageOutcome, StageRaiser};
use querymt_agent_core::type_map::TypeMap;
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::Arc;

/// When a handler of a stage runs.
///
/// All `Decide` handlers run first, in contribution order, and an error of
/// one fails the raise. If the outcome then blocks, no `Enrich` handler runs.
/// An `Enrich` handler only adds to the outcome, and its error is logged and
/// skipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Phase {
    /// Decides what happens; runs first and can fail the raise.
    Decide,
    /// Adds to the outcome; runs after the decisions, never after a block.
    Enrich,
}

/// What a handler is given besides the stage: the table of handlers that
/// raised it and, when the stage belongs to a live session, its
/// [`LocalSession`], so the handler reaches its per-session state. A handler
/// gets the session and not the runtime (design D2): what it reads is the
/// stage's fields, its own state and the session.
#[derive(Clone)]
pub struct StageCx<'a> {
    table: Arc<StageTable>,
    session: Option<&'a LocalSession>,
    kernel: Option<&'a crate::agent::agent_config::KernelContext>,
    tools: Option<&'a super::SessionToolsCx<'a>>,
}

/// What a handler failed with, as the hook engine reported it before the
/// hook points were stages: the call sites that turned that error into a
/// message keep the same text.
pub fn handler_cause(error: StageError) -> anyhow::Error {
    /// The handler's own error, shown and chained as it was.
    struct Cause(Box<dyn std::error::Error + Send + Sync>);

    impl std::fmt::Debug for Cause {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            std::fmt::Debug::fmt(&self.0, f)
        }
    }

    impl std::fmt::Display for Cause {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            std::fmt::Display::fmt(&self.0, f)
        }
    }

    impl std::error::Error for Cause {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            self.0.source()
        }
    }

    match error {
        StageError::Handler { source, .. } => anyhow::Error::new(Cause(source)),
        other => anyhow::Error::msg(other.to_string()),
    }
}

/// The table of handlers that the code of a turn raises through. Every
/// [`KernelContext`](crate::agent::agent_config::KernelContext) has one, so the
/// turn loop, which holds the config and no runtime handle, reaches the same
/// handlers as `AgentRuntime::raise`. A clone of a config starts with the
/// table of the original; installing extensions on a runtime replaces the
/// table of that runtime's config (the same table the runtime raises
/// through). It is the field that becomes part of `KernelContext` (task 7.7).
#[cfg_attr(
    not(any(test, feature = "test-support")),
    expect(unreachable_pub, reason = "pub for test-support users")
)]
pub struct StageSlot(arc_swap::ArcSwap<StageTable>);

impl StageSlot {
    pub(crate) fn new(table: Arc<StageTable>) -> Self {
        Self(arc_swap::ArcSwap::new(table))
    }

    pub(crate) fn store(&self, table: Arc<StageTable>) {
        self.0.store(table);
    }

    test_support_pub! {
    /// The table the slot holds now.
    fn load(&self) -> Arc<StageTable> {
        self.0.load_full()
    }
    }
}

impl crate::agent::agent_config::KernelContext {
    /// Raises stage `S` through the handlers of this config: what the code
    /// of a turn calls where it used to call the hook engine.
    ///
    /// # Errors
    ///
    /// The error of a `Decide` handler.
    pub async fn raise<S: Stage>(&self, stage: S) -> Result<S::Outcome, StageError> {
        let cx = StageCx::of_config(self);
        cx.table.clone().raise(&cx, &stage).await
    }

    /// [`raise`](Self::raise) for a stage of a turn: the handlers also get
    /// the turn's view of its session (`tools`).
    pub(crate) async fn raise_with<S: Stage>(
        &self,
        tools: &super::SessionToolsCx<'_>,
        stage: S,
    ) -> Result<S::Outcome, StageError> {
        let mut cx = StageCx::of_config(self);
        cx.tools = Some(tools);
        cx.table.clone().raise(&cx, &stage).await
    }

    test_support_pub! {
    /// Whether this config's table has a handler of stage `S`.
    fn handles<S: Stage>(&self) -> bool {
        self.stages.load().handles::<S>()
    }
    }

    /// Whether an extension of this config states that it has owner rules
    /// that a turn not acting for the owner would bypass.
    #[must_use]
    pub fn has_owner_rules(&self) -> bool {
        self.stages.load().has_owner_rules()
    }

    test_support_pub! {
    /// Whether an extension of this config states that a handler may modify
    /// the workspace while a tool segment is prepared.
    #[must_use]
    fn may_modify_workspace_in_tool_segment(&self) -> bool {
        self.stages.load().may_modify_workspace_in_tool_segment()
    }
    }

    /// Whether every extension that stated a cold-resume fact allows a
    /// stored session to be resumed for a turn that does not act for the
    /// owner. `true` with none registered (task 7.6, design D6).
    pub(crate) fn restricted_cold_resume_allowed(&self) -> bool {
        self.stages.load().restricted_cold_resume_allowed()
    }
}

impl Clone for StageSlot {
    fn clone(&self) -> Self {
        Self::new(self.load())
    }
}

impl<'a> StageCx<'a> {
    /// A context for a stage that belongs to no session, raised through the
    /// handlers of `runtime`.
    /// Extension API of design D2, no caller outside the kernel yet.
    #[must_use]
    pub fn new(runtime: &AgentRuntime) -> Self {
        Self {
            table: runtime.extension_stages(),
            session: None,
            kernel: None,
            tools: None,
        }
    }

    /// A context over the handlers of `config`, for the code of a turn.
    pub(crate) fn of_config(config: &'a crate::agent::agent_config::KernelContext) -> Self {
        Self {
            table: config.stages.load(),
            session: None,
            kernel: Some(config),
            tools: None,
        }
    }

    /// A context over `table`, for a test of a handler.
    #[cfg(test)]
    pub(super) fn of_table(table: Arc<StageTable>) -> Self {
        Self {
            table,
            session: None,
            kernel: None,
            tools: None,
        }
    }

    /// The same context for a stage of `session`.
    #[must_use]
    pub fn with_session(self, session: &'a LocalSession) -> Self {
        Self {
            session: Some(session),
            ..self
        }
    }

    /// The live session the stage belongs to, if any.
    /// Extension API of design D2, no caller outside the kernel yet.
    #[must_use]
    pub fn session(&self) -> Option<&'a LocalSession> {
        self.session
    }

    /// The config that raised the stage, when a config did.
    pub fn kernel(&self) -> Option<&'a crate::agent::agent_config::KernelContext> {
        self.kernel
    }

    /// The turn's view of its session, for a stage a turn raised.
    pub fn tools(&self) -> Option<&'a super::SessionToolsCx<'a>> {
        self.tools
    }
}

/// A handler of stage `S`.
#[async_trait]
pub trait Handles<S: Stage>: Send + Sync {
    /// When the handler runs. `Decide` by default.
    fn phase(&self) -> Phase {
        Phase::Decide
    }

    /// Handles the stage, adding to `out` what it decides or contributes.
    ///
    /// # Errors
    ///
    /// For a `Decide` handler the error fails the raise. For an `Enrich`
    /// handler it is logged at warning level and skipped.
    async fn handle(
        &self,
        cx: &StageCx<'_>,
        stage: &S,
        out: &mut S::Outcome,
    ) -> Result<(), StageError>;
}

/// The handlers of one stage, in contribution order.
struct StageList<S: Stage> {
    handlers: Vec<Arc<dyn Handles<S>>>,
}

type ErasedRaise = for<'a> fn(
    &'a StageTable,
    &'a StageCx<'a>,
    Box<dyn Any + Send>,
) -> BoxFuture<'a, Result<Option<Box<dyn Any + Send>>, StageError>>;

/// A fact an extension states at install, answered when the kernel asks.
pub(crate) type Predicate = Arc<dyn Fn() -> bool + Send + Sync>;

/// Every handler of a runtime, keyed by the stage type, and the facts the
/// extensions state at install (tasks 7.1a and 7.6, design D6 "Facts an
/// extension states at install", "Restricted cold resume").
#[derive(Default)]
#[cfg_attr(
    not(any(test, feature = "test-support")),
    expect(unreachable_pub, reason = "pub for test-support users")
)]
pub struct StageTable {
    lists: TypeMap,
    erased: HashMap<TypeId, ErasedRaise>,
    owner_rules: Vec<Predicate>,
    workspace_modifiers: Vec<Predicate>,
    cold_resume: Vec<Predicate>,
}

impl StageTable {
    pub(super) fn add_cold_resume(&mut self, predicate: Predicate) {
        self.cold_resume.push(predicate);
    }

    /// Whether every registered cold-resume predicate allows resuming a
    /// stored session for a restricted turn. `true` with none registered.
    pub(crate) fn restricted_cold_resume_allowed(&self) -> bool {
        self.cold_resume.iter().all(|predicate| predicate())
    }

    pub(super) fn add_owner_rules(&mut self, predicate: Predicate) {
        self.owner_rules.push(predicate);
    }

    pub(super) fn add_workspace_modifier(&mut self, predicate: Predicate) {
        self.workspace_modifiers.push(predicate);
    }

    /// Whether any extension has rules for the owner's turns that a turn not
    /// acting for the owner would bypass. `false` with none registered.
    pub(crate) fn has_owner_rules(&self) -> bool {
        self.owner_rules.iter().any(|predicate| predicate())
    }

    /// Whether a handler may modify the workspace while a tool segment is
    /// prepared. `false` with none registered.
    pub(crate) fn may_modify_workspace_in_tool_segment(&self) -> bool {
        self.workspace_modifiers.iter().any(|predicate| predicate())
    }

    pub(super) fn add<S: Stage>(&mut self, handler: Arc<dyn Handles<S>>) {
        self.lists
            .get_or_insert_with(|| StageList::<S> {
                handlers: Vec::new(),
            })
            .handlers
            .push(handler);
        self.erased.insert(TypeId::of::<S>(), raise_boxed::<S>);
    }

    test_support_pub! {
    /// Whether the table has a handler of stage `S`.
    fn handles<S: Stage>(&self) -> bool {
        self.lists.contains::<StageList<S>>()
    }
    }

    pub(super) async fn raise<S: Stage>(
        &self,
        cx: &StageCx<'_>,
        stage: &S,
    ) -> Result<S::Outcome, StageError> {
        let mut out = S::Outcome::default();
        let Some(list) = self.lists.get::<StageList<S>>() else {
            return Ok(out);
        };
        for handler in list
            .handlers
            .iter()
            .filter(|handler| handler.phase() == Phase::Decide)
        {
            handler.handle(cx, stage, &mut out).await?;
        }
        if out.blocks() {
            return Ok(out);
        }
        for handler in list
            .handlers
            .iter()
            .filter(|handler| handler.phase() == Phase::Enrich)
        {
            if let Err(error) = handler.handle(cx, stage, &mut out).await {
                tracing::warn!(
                    "stage `{}`: an enrich handler failed and is skipped: {error}",
                    S::NAME
                );
            }
        }
        Ok(out)
    }
}

fn raise_boxed<'a, S: Stage>(
    table: &'a StageTable,
    cx: &'a StageCx<'a>,
    input: Box<dyn Any + Send>,
) -> BoxFuture<'a, Result<Option<Box<dyn Any + Send>>, StageError>> {
    Box::pin(async move {
        let stage = input
            .downcast::<S>()
            .map_err(|_| StageError::internal(S::NAME, "the stage was passed as another type"))?;
        let outcome = table.raise::<S>(cx, &stage).await?;
        Ok(Some(Box::new(outcome) as Box<dyn Any + Send>))
    })
}

/// A [`StageCx`] raises stages for its runtime and session.
#[async_trait]
impl StageRaiser for StageCx<'_> {
    async fn raise_erased(
        &self,
        stage: TypeId,
        _name: &'static str,
        input: Box<dyn Any + Send>,
    ) -> Result<Option<Box<dyn Any + Send>>, StageError> {
        match self.table.erased.get(&stage) {
            Some(raise) => raise(&self.table, self, input).await,
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extension::AgentRuntimeBuilder;
    use crate::test_utils::TestAgent;
    use std::sync::Mutex;

    /// A stage with a reason that a handler can block with.
    struct Gate {
        subject: &'static str,
    }

    #[derive(Default, Debug, PartialEq)]
    struct GateOutcome {
        /// What the handlers saw of the outcome so far, in the order they ran.
        trace: Vec<String>,
        blocked_by: Option<String>,
        notes: Vec<String>,
    }

    impl StageOutcome for GateOutcome {
        fn blocks(&self) -> bool {
            self.blocked_by.is_some()
        }
    }

    impl Stage for Gate {
        type Outcome = GateOutcome;
        const NAME: &'static str = "gate";
    }

    /// Records what it saw and does what it was told.
    struct Probe {
        name: &'static str,
        phase: Phase,
        block: bool,
        fail: bool,
        ran: Arc<Mutex<Vec<&'static str>>>,
    }

    impl Probe {
        fn new(name: &'static str, phase: Phase, ran: &Arc<Mutex<Vec<&'static str>>>) -> Self {
            Self {
                name,
                phase,
                block: false,
                fail: false,
                ran: ran.clone(),
            }
        }
    }

    #[async_trait]
    impl Handles<Gate> for Probe {
        fn phase(&self) -> Phase {
            self.phase
        }

        async fn handle(
            &self,
            _cx: &StageCx<'_>,
            stage: &Gate,
            out: &mut GateOutcome,
        ) -> Result<(), StageError> {
            self.ran.lock().unwrap().push(self.name);
            out.trace.push(format!(
                "{} saw {} note(s) and {}",
                self.name,
                out.notes.len(),
                if out.blocks() { "a block" } else { "no block" },
            ));
            if self.fail {
                return Err(StageError::handler(
                    Gate::NAME,
                    format!("{} failed", self.name),
                ));
            }
            if self.block {
                out.blocked_by = Some(format!("{} blocked {}", self.name, stage.subject));
            }
            out.notes.push(self.name.to_string());
            Ok(())
        }
    }

    async fn table_with(probes: Vec<Probe>) -> StageTable {
        let mut table = StageTable::default();
        for probe in probes {
            table.add::<Gate>(Arc::new(probe));
        }
        table
    }

    #[test]
    fn the_two_facts_are_false_without_a_predicate_and_true_when_any_answers_true() {
        let mut table = StageTable::default();
        assert!(!table.has_owner_rules());
        assert!(!table.may_modify_workspace_in_tool_segment());
        table.add_owner_rules(Arc::new(|| false));
        table.add_workspace_modifier(Arc::new(|| false));
        assert!(!table.has_owner_rules());
        assert!(!table.may_modify_workspace_in_tool_segment());
        table.add_owner_rules(Arc::new(|| true));
        assert!(table.has_owner_rules());
        assert!(
            !table.may_modify_workspace_in_tool_segment(),
            "the two facts are separate"
        );
        table.add_workspace_modifier(Arc::new(|| true));
        assert!(table.may_modify_workspace_in_tool_segment());
    }

    #[test]
    fn restricted_cold_resume_is_allowed_without_a_predicate_and_refused_when_any_says_no() {
        let mut table = StageTable::default();
        assert!(table.restricted_cold_resume_allowed());
        table.add_cold_resume(Arc::new(|| true));
        assert!(table.restricted_cold_resume_allowed());
        table.add_cold_resume(Arc::new(|| false));
        assert!(!table.restricted_cold_resume_allowed());
        assert!(
            !table.has_owner_rules(),
            "a cold-resume fact is not the owner-rules fact"
        );
    }

    #[tokio::test]
    async fn stage_without_a_handler_gives_the_default_outcome() {
        let fixture = TestAgent::new().await;
        let cx = StageCx::new(&fixture.handle);

        // Straight through the table.
        let table = StageTable::default();
        let out = table.raise(&cx, &Gate { subject: "x" }).await.unwrap();
        assert_eq!(out, GateOutcome::default());
        assert!(!out.blocks());

        // And through the object-safe raiser, which needs no registration.
        let raiser: &dyn StageRaiser = &cx;
        let out = raiser.raise(Gate { subject: "x" }).await.unwrap();
        assert_eq!(out, GateOutcome::default());

        // A builder that registers nothing keeps the answer.
        let installed = AgentRuntimeBuilder::new().build().unwrap();
        assert!(!installed.handles_stage::<Gate>());
    }

    #[tokio::test]
    async fn decide_handlers_run_before_enrich_handlers_and_see_the_outcome_so_far() {
        let fixture = TestAgent::new().await;
        let cx = StageCx::new(&fixture.handle);
        let ran = Arc::new(Mutex::new(Vec::new()));
        // Contribution order puts an enrich handler first.
        let table = table_with(vec![
            Probe::new("enrich-1", Phase::Enrich, &ran),
            Probe::new("decide-1", Phase::Decide, &ran),
            Probe::new("decide-2", Phase::Decide, &ran),
            Probe::new("enrich-2", Phase::Enrich, &ran),
        ])
        .await;

        let out = table.raise(&cx, &Gate { subject: "x" }).await.unwrap();

        assert_eq!(
            *ran.lock().unwrap(),
            ["decide-1", "decide-2", "enrich-1", "enrich-2"]
        );
        assert_eq!(
            out.trace,
            [
                "decide-1 saw 0 note(s) and no block",
                "decide-2 saw 1 note(s) and no block",
                "enrich-1 saw 2 note(s) and no block",
                "enrich-2 saw 3 note(s) and no block",
            ]
        );
    }

    #[tokio::test]
    async fn decide_handler_error_fails_the_raise() {
        let fixture = TestAgent::new().await;
        let cx = StageCx::new(&fixture.handle);
        let ran = Arc::new(Mutex::new(Vec::new()));
        let mut failing = Probe::new("decide-1", Phase::Decide, &ran);
        failing.fail = true;
        let table = table_with(vec![
            failing,
            Probe::new("decide-2", Phase::Decide, &ran),
            Probe::new("enrich-1", Phase::Enrich, &ran),
        ])
        .await;

        let error = table
            .raise(&cx, &Gate { subject: "x" })
            .await
            .expect_err("the raise fails");

        assert!(error.to_string().contains("decide-1 failed"), "{error}");
        assert_eq!(*ran.lock().unwrap(), ["decide-1"], "nothing runs after it");
    }

    #[tokio::test]
    async fn enrich_handlers_do_not_run_after_a_block() {
        let fixture = TestAgent::new().await;
        let cx = StageCx::new(&fixture.handle);
        let ran = Arc::new(Mutex::new(Vec::new()));
        let mut blocking = Probe::new("decide-2", Phase::Decide, &ran);
        blocking.block = true;
        let table = table_with(vec![
            Probe::new("decide-1", Phase::Decide, &ran),
            blocking,
            Probe::new("decide-3", Phase::Decide, &ran),
            Probe::new("enrich-1", Phase::Enrich, &ran),
        ])
        .await;

        let out = table.raise(&cx, &Gate { subject: "prompt" }).await.unwrap();

        assert!(out.blocks());
        assert_eq!(out.blocked_by.as_deref(), Some("decide-2 blocked prompt"));
        // Every decide handler ran (and saw the block), no enrich handler did.
        assert_eq!(*ran.lock().unwrap(), ["decide-1", "decide-2", "decide-3"]);
    }

    #[tokio::test]
    async fn enrich_handler_error_is_logged_and_skipped() {
        let warnings = querymt_agent_services::test_helpers::warn_capture::WarnEvents::default();
        let _guard = warnings.install();
        let fixture = TestAgent::new().await;
        let cx = StageCx::new(&fixture.handle);
        let ran = Arc::new(Mutex::new(Vec::new()));
        let mut failing = Probe::new("enrich-1", Phase::Enrich, &ran);
        failing.fail = true;
        let table = table_with(vec![
            Probe::new("decide-1", Phase::Decide, &ran),
            failing,
            Probe::new("enrich-2", Phase::Enrich, &ran),
        ])
        .await;

        let out = table.raise(&cx, &Gate { subject: "x" }).await.unwrap();

        assert_eq!(*ran.lock().unwrap(), ["decide-1", "enrich-1", "enrich-2"]);
        // The failed handler added nothing; the next one still did.
        assert_eq!(out.notes, ["decide-1", "enrich-2"]);
        assert!(
            warnings.events().iter().any(|fields| fields
                .get("message")
                .is_some_and(|message| message.contains("enrich-1 failed"))),
            "the failure is logged at warning level: {:?}",
            warnings.events()
        );
    }
}
