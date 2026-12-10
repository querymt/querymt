use crate::agent::LocalAgentHandle;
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

/// What a handler is given besides the stage: the runtime and, when the stage
/// belongs to a live session, its [`LocalSession`], so the handler reaches
/// its per-session state.
#[derive(Clone, Copy)]
pub struct StageCx<'a> {
    runtime: &'a LocalAgentHandle,
    session: Option<&'a LocalSession>,
}

impl<'a> StageCx<'a> {
    /// A context for a stage that belongs to no session.
    #[must_use]
    pub fn new(runtime: &'a LocalAgentHandle) -> Self {
        Self {
            runtime,
            session: None,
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

    /// The runtime that raises the stage.
    #[must_use]
    pub fn runtime(&self) -> &'a LocalAgentHandle {
        self.runtime
    }

    /// The live session the stage belongs to, if any.
    #[must_use]
    pub fn session(&self) -> Option<&'a LocalSession> {
        self.session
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

/// Every handler of a runtime, keyed by the stage type.
#[derive(Default)]
pub(super) struct StageTable {
    lists: TypeMap,
    erased: HashMap<TypeId, ErasedRaise>,
}

impl StageTable {
    pub(super) fn add<S: Stage>(&mut self, handler: Arc<dyn Handles<S>>) {
        self.lists
            .get_or_insert_with(|| StageList::<S> {
                handlers: Vec::new(),
            })
            .handlers
            .push(handler);
        self.erased.insert(TypeId::of::<S>(), raise_boxed::<S>);
    }

    #[cfg(test)]
    pub(super) fn handles<S: Stage>(&self) -> bool {
        self.lists.contains::<StageList<S>>()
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
        let table = self.runtime.extension_stages();
        match table.erased.get(&stage) {
            Some(raise) => raise(table, self, input).await,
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
        let warnings = crate::test_utils::warn_capture::WarnEvents::default();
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
