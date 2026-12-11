//! A scripted stage handler for kernel tests (task 7.1b).
//!
//! It is generic over the stage and names no feature: it records the requests
//! it was given and answers with what the test scripted. A kernel test that
//! checks what the turn does with an outcome (block, ask, replaced input,
//! added context, stop or continue, replaced messages) installs it in place of
//! a real command hook. It is `cfg(test)` in the kernel.

use super::{AgentRuntimeBuilder, Handles, Phase, StageCx, StageTable};
use async_trait::async_trait;
use querymt_agent_core::stage::{Stage, StageError};
use std::sync::{Arc, Mutex};

type Answer<S> = dyn Fn(&S) -> Result<<S as Stage>::Outcome, StageError> + Send + Sync;

/// Records the requests of stage `S` and answers each with the scripted
/// outcome.
pub(crate) struct Scripted<S: Stage + Clone> {
    seen: Mutex<Vec<S>>,
    answer: Box<Answer<S>>,
}

impl<S: Stage + Clone> Scripted<S> {
    /// A handler that answers every request with `answer(request)`.
    pub(crate) fn answering(
        answer: impl Fn(&S) -> Result<S::Outcome, StageError> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            seen: Mutex::new(Vec::new()),
            answer: Box::new(answer),
        })
    }

    /// A handler that answers every request with the outcome `outcome()`
    /// builds.
    pub(crate) fn with(outcome: impl Fn() -> S::Outcome + Send + Sync + 'static) -> Arc<Self> {
        Self::answering(move |_| Ok(outcome()))
    }

    /// A handler that records and answers with the stage's default outcome
    /// (what a stage nobody handles answers).
    pub(crate) fn recording() -> Arc<Self> {
        Self::with(S::Outcome::default)
    }

    /// The requests this handler was given, in order.
    pub(crate) fn seen(&self) -> Vec<S> {
        self.seen.lock().unwrap().clone()
    }
}

#[async_trait]
impl<S: Stage + Clone> Handles<S> for Scripted<S> {
    fn phase(&self) -> Phase {
        Phase::Decide
    }

    async fn handle(
        &self,
        _cx: &StageCx<'_>,
        stage: &S,
        out: &mut S::Outcome,
    ) -> Result<(), StageError> {
        self.seen.lock().unwrap().push(stage.clone());
        *out = (self.answer)(stage)?;
        Ok(())
    }
}

/// Registers the two predicates of the stage table the way the hooks
/// extension does when hooks are enabled (a test about the predicates
/// registers its own).
pub(crate) fn state_owner_rules_and_workspace_changes(b: &mut AgentRuntimeBuilder) {
    b.has_owner_rules(|| true);
    b.may_modify_workspace_in_tool_segment(|| true);
}

/// The stage table that `register` builds on an empty builder.
pub(crate) fn table(register: impl FnOnce(&mut AgentRuntimeBuilder)) -> Arc<StageTable> {
    let mut builder = AgentRuntimeBuilder::new();
    register(&mut builder);
    builder
        .build()
        .expect("a builder with stage handlers only builds")
        .stage_table()
}

/// What a test fixture registers on the stage table of the config it builds:
/// the scripted handlers and the two predicates, or nothing.
pub(crate) struct Stages(Option<Register>);

type Register = Box<dyn FnOnce(&mut AgentRuntimeBuilder) + Send>;

impl Stages {
    /// No handler of its own: the config keeps the table it was built with.
    pub(crate) fn none() -> Self {
        Self(None)
    }

    /// The handlers and predicates `register` registers.
    pub(crate) fn new(register: impl FnOnce(&mut AgentRuntimeBuilder) + Send + 'static) -> Self {
        Self(Some(Box::new(register)))
    }

    /// Puts them on `config`.
    pub(crate) fn apply(self, config: &mut crate::agent::agent_config::AgentConfig) {
        if let Some(register) = self.0 {
            config.set_stages(register);
        }
    }
}

/// An extension that registers what `register` registers, for a test that
/// builds a runtime and installs its handlers through
/// `LocalAgentHandle::from_config_with`.
pub(crate) struct ScriptedExtension {
    register: Mutex<Option<Register>>,
}

impl ScriptedExtension {
    /// The factory `LocalAgentHandle::from_config_with` takes.
    pub(crate) fn factory(
        register: impl FnOnce(&mut AgentRuntimeBuilder) + Send + 'static,
    ) -> super::ExtensionFactory {
        Box::new(move |_env| {
            Arc::new(Self {
                register: Mutex::new(Some(Box::new(register))),
            }) as Arc<dyn super::Extension>
        })
    }
}

impl super::Extension for ScriptedExtension {
    fn id(&self) -> super::ExtensionId {
        super::ExtensionId::new("scripted-stages")
    }

    fn install(
        self: Arc<Self>,
        builder: &mut AgentRuntimeBuilder,
    ) -> Result<(), super::InstallError> {
        let register = self
            .register
            .lock()
            .unwrap()
            .take()
            .expect("a scripted extension installs once");
        register(builder);
        Ok(())
    }
}

impl crate::agent::agent_config::AgentConfig {
    /// Replaces the stage table of this (cloned) test config with the one
    /// `register` builds.
    pub(crate) fn set_stages(&mut self, register: impl FnOnce(&mut AgentRuntimeBuilder)) {
        self.stages.store(table(register));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extension::hook_stages::{StopRequest, StopResult};

    fn stop() -> StopRequest {
        StopRequest {
            session_id: "s".into(),
            turn_id: "t".into(),
            cwd: None,
            model: "m".into(),
            permission_mode: "default".into(),
            stop_reason: "end_turn".into(),
        }
    }

    #[tokio::test]
    async fn the_handler_records_the_request_and_answers_what_was_scripted() {
        let handler = Scripted::<StopRequest>::with(|| StopResult {
            should_continue: true,
            block_reason: Some("go on".into()),
            ..Default::default()
        });
        let table = table(|b| {
            b.handler::<StopRequest>(handler.clone());
        });
        let cx = StageCx::of_table(table.clone());
        let outcome = table.raise(&cx, &stop()).await.unwrap();
        assert!(outcome.should_continue);
        assert_eq!(outcome.block_reason.as_deref(), Some("go on"));
        assert_eq!(handler.seen().len(), 1);
        assert_eq!(handler.seen()[0].session_id, "s");
    }
}
