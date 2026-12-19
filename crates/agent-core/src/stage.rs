//! Typed stages: events raised at a fixed point of the agent runtime.
//!
//! A stage names the data of the point (`Self`) and what its handlers may
//! decide there (`Self::Outcome`). The runtime keeps the handlers and runs
//! them (design D2); these definitions live below the runtime so that crates
//! on both sides of it, such as the tool layer, can raise a stage without
//! depending on it.

use async_trait::async_trait;
use std::any::{Any, TypeId};
use std::error::Error;

/// A fixed point at which handlers are asked.
///
/// A stage is raised by value and read by reference, so it must be `Sync`.
pub trait Stage: Send + Sync + 'static {
    /// What the handlers of this stage have decided so far, and finally.
    type Outcome: StageOutcome;
    /// The name of the stage in logs and errors.
    const NAME: &'static str;
}

/// What the handlers of one stage build up between them.
///
/// `Default` is the answer of a stage nobody handles: go on, change nothing.
pub trait StageOutcome: Default + Send + 'static {
    /// True when the outcome so far stops the action the stage announces.
    fn blocks(&self) -> bool {
        false
    }
}

/// Why a stage could not be raised.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StageError {
    /// A handler failed and, by its phase, the failure ends the raise.
    #[error("stage `{stage}`: a handler failed: {source}")]
    Handler {
        /// The stage that was raised.
        stage: &'static str,
        /// What the handler reported.
        #[source]
        source: Box<dyn Error + Send + Sync>,
    },
    /// The raise itself went wrong, for example an erased value of the wrong type.
    #[error("stage `{stage}`: {message}")]
    Internal {
        /// The stage that was raised.
        stage: &'static str,
        /// What went wrong.
        message: String,
    },
}

impl StageError {
    /// A handler failure of `stage`.
    pub fn handler(stage: &'static str, source: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        Self::Handler {
            stage,
            source: source.into(),
        }
    }

    /// A failure of the raise itself.
    pub fn internal(stage: &'static str, message: impl Into<String>) -> Self {
        Self::Internal {
            stage,
            message: message.into(),
        }
    }
}

/// Raises stages without naming the runtime that holds the handlers.
///
/// The runtime implements it over a runtime and, when the stage belongs to a
/// live session, that session. A crate below the runtime receives it as
/// `&dyn StageRaiser` and calls [`raise`](#method.raise) on it.
#[async_trait]
pub trait StageRaiser: Send + Sync {
    /// Raises the stage with the type id `stage`, passed as `input`, and
    /// returns its outcome as a boxed `S::Outcome`, or `None` when nothing
    /// handles the stage. Callers use the typed [`raise`](#method.raise).
    async fn raise_erased(
        &self,
        stage: TypeId,
        name: &'static str,
        input: Box<dyn Any + Send>,
    ) -> Result<Option<Box<dyn Any + Send>>, StageError>;
}

impl dyn StageRaiser + '_ {
    /// Raises `stage` and returns what its handlers decided; with no handler
    /// that is `S::Outcome::default()`.
    ///
    /// # Errors
    ///
    /// Returns the error of a handler that fails the raise.
    pub async fn raise<S: Stage>(&self, stage: S) -> Result<S::Outcome, StageError> {
        let Some(out) = self
            .raise_erased(TypeId::of::<S>(), S::NAME, Box::new(stage))
            .await?
        else {
            return Ok(S::Outcome::default());
        };
        out.downcast::<S::Outcome>()
            .map(|outcome| *outcome)
            .map_err(|_| StageError::internal(S::NAME, "the raiser answered with another outcome"))
    }
}
