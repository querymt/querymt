//! The `session_title` global service: one title model for the sessions of all
//! profiles, configured by `[services.session_title]` of the application file.
//!
//! The first successful interactive turn of a new session gets one background
//! attempt. The public operation `regenerate` makes further ones on request.
//! Requests go to the configured provider of the process, never to the chat
//! model or a mesh peer. Events and usage go through the runtime that owns the
//! session, because it numbers the session's events.

mod request;
#[cfg(test)]
mod tests;
mod text;

use crate::global_services::{GlobalService, OperationError, ServiceContext, ServiceRegistration};
use anyhow::{Context, bail, ensure};
use async_trait::async_trait;
use futures_util::future::BoxFuture;
use querymt::LLMParams;
use querymt::chat::ReasoningEffort;
use querymt_agent_core::events::{AgentEventKind, EventEnvelope};
use querymt_agent_core::session::error::SessionError;
use querymt_agent_core::session::location::{SessionLocation, resolve_session_location};
use querymt_agent_core::session::projection::EventJournal;
use querymt_agent_core::session::store::{SessionStore, SessionTitle};
use querymt_agent_kernel::AgentRuntime;
use querymt_agent_kernel::extension::WeakAgentRuntime;
use querymt_agent_kernel::session::provider::SessionProvider;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast::{Receiver, error::RecvError};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

const SERVICE: &str = "session_title";
const REGENERATE: &str = "regenerate";
/// Journal events read at once.
const PAGE: usize = 256;

/// The registration of the service, for a host's `ServiceCatalog`.
pub fn registration() -> ServiceRegistration {
    ServiceRegistration::new(SERVICE, vec![REGENERATE.into()], async |cx| {
        let events = cx.infra.event_fanout.clone();
        let events = events.context("the application has no shared event stream")?;
        let titles = Arc::new(Titles::new(cx)?);
        titles.tasks.spawn(titles.clone().watch(events.subscribe()));
        Ok(Arc::new(TitleService(titles)) as Arc<dyn GlobalService>)
    })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    provider: String,
    model: String,
    reasoning_effort: Option<ReasoningEffort>,
}

impl Settings {
    fn parse(settings: toml::Table) -> anyhow::Result<Self> {
        if settings.contains_key("enabled") {
            bail!("unknown key `enabled`; use `enable = false` to turn the service off");
        }
        let settings: Self = settings.try_into()?;
        ensure!(
            !settings.provider.trim().is_empty(),
            "`provider` must not be blank"
        );
        ensure!(
            !settings.model.trim().is_empty(),
            "`model` must not be blank"
        );
        Ok(settings)
    }
}

/// Why no title was generated. Messages are shown to clients.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
enum TitleError {
    #[error("`sessionId` must name a session")]
    InvalidInput,
    #[error("Session not found")]
    NotFound,
    #[error("Connect to the session owner to change its title")]
    Remote,
    #[error("The session has no conversation text to generate a title from")]
    NoText,
    #[error("The profile of this session could not be loaded")]
    Owner,
    #[error("The title model could not be used; check [services.session_title] and its provider")]
    Provider,
    #[error(
        "The title model does not accept reasoning_effort; remove it from [services.session_title]"
    )]
    Effort,
    #[error("The title model did not answer within 15 seconds")]
    Timeout,
    #[error("The title model did not return a usable title")]
    InvalidTitle,
    #[error("The title was changed while a new one was generated; the change was kept")]
    Conflict,
    #[error("The session title could not be read or saved")]
    Storage,
    #[error("The agent is shutting down")]
    Stopping,
}

impl From<SessionError> for TitleError {
    fn from(error: SessionError) -> Self {
        log::debug!("session title storage error: {error}");
        Self::Storage
    }
}

impl From<TitleError> for OperationError {
    fn from(error: TitleError) -> Self {
        let message = error.to_string();
        match error {
            TitleError::InvalidInput
            | TitleError::NotFound
            | TitleError::Remote
            | TitleError::NoText => Self::Rejected(message),
            _ => Self::Failed(message),
        }
    }
}

struct TitleService(Arc<Titles>);

#[async_trait]
impl GlobalService for TitleService {
    async fn call(&self, operation: &str, input: Value) -> Result<Value, OperationError> {
        if operation != REGENERATE {
            return Err(OperationError::UnknownOperation);
        }
        let session_id = input["sessionId"]
            .as_str()
            .filter(|id| !id.trim().is_empty())
            .ok_or(TitleError::InvalidInput)?;
        let title = tokio::select! {
            title = self.0.regenerate(session_id) => title?,
            () = self.0.stop.cancelled() => return Err(TitleError::Stopping.into()),
        };
        Ok(title)
    }

    fn runtime_started(&self, runtime: &WeakAgentRuntime) {
        let mut runtimes = self.0.runtimes.lock().unwrap();
        runtimes.retain(|runtime| runtime.strong_count() > 0);
        runtimes.push(runtime.clone());
    }

    fn stop(&self) -> BoxFuture<'static, anyhow::Result<()>> {
        self.0.stop.cancel();
        self.0.tasks.close();
        let tasks = self.0.tasks.clone();
        Box::pin(async move {
            tasks.wait().await;
            Ok(())
        })
    }
}

struct Titles {
    settings: Settings,
    /// Resolves the title model from the providers of the process.
    provider: SessionProvider,
    store: Arc<dyn SessionStore>,
    journal: Arc<dyn EventJournal>,
    runtimes: Mutex<Vec<WeakAgentRuntime>>,
    stop: CancellationToken,
    tasks: TaskTracker,
}

impl Titles {
    fn new(cx: ServiceContext) -> anyhow::Result<Self> {
        let settings = Settings::parse(cx.settings)?;
        let storage = cx.infra.storage;
        let storage = storage.context("the application has no session storage")?;
        let store = storage.session_store();
        ensure!(
            store.supports_session_naming(),
            "the session storage does not support titles"
        );
        let provider = SessionProvider::new(
            cx.infra.plugin_registry,
            store.clone(),
            LLMParams::default(),
        );
        Ok(Self {
            settings,
            provider,
            store,
            journal: storage.event_journal(),
            runtimes: Mutex::default(),
            stop: CancellationToken::new(),
            tasks: TaskTracker::new(),
        })
    }

    fn runtimes(&self) -> Vec<Arc<AgentRuntime>> {
        let runtimes = self.runtimes.lock().unwrap();
        runtimes
            .iter()
            .filter_map(WeakAgentRuntime::upgrade)
            .collect()
    }

    /// Listen for finished turns until the service stops. All runtimes of the
    /// process share `events`.
    async fn watch(self: Arc<Self>, mut events: Receiver<Arc<EventEnvelope>>) {
        let mut turns = HashMap::new();
        loop {
            let event = tokio::select! {
                event = events.recv() => event,
                () = self.stop.cancelled() => return,
            };
            let event = match event {
                Ok(event) => event,
                Err(RecvError::Lagged(missed)) => {
                    log::warn!("session titles: missed {missed} events");
                    turns.clear();
                    continue;
                }
                Err(RecvError::Closed) => return,
            };
            let Some(prompt) = finished_turn(&mut turns, event.session_id(), event.kind()) else {
                continue;
            };
            let (titles, session_id) = (self.clone(), event.session_id().to_owned());
            self.tasks.spawn(async move {
                let result = tokio::select! {
                    result = titles.generate_first(&session_id, &prompt) => result,
                    () = titles.stop.cancelled() => return,
                };
                if let Err(error) = result {
                    log::warn!("Session {session_id} got no automatic title: {error}");
                }
            });
        }
    }

    /// The one automatic attempt of a session, after `prompt` was answered.
    async fn generate_first(&self, session_id: &str, prompt: &str) -> Result<(), TitleError> {
        // Sessions of other nodes are not open in a runtime of this one.
        let Some(runtime) = open_in(&self.runtimes(), session_id).await else {
            return Ok(());
        };
        let title = self.store.get_session_title(session_id).await?;
        if !title.is_some_and(|title| title.automatic)
            || !self.is_first_turn(session_id, prompt).await?
        {
            return Ok(());
        }
        let history = self.store.get_history(session_id).await?;
        let undone = self.undone(session_id).await?;
        let text = text::of_turn(&text::visible(history, undone.as_deref()), prompt);
        // An undone turn leaves the attempt to the next one.
        if text.is_empty() {
            return Ok(());
        }
        let Some(revision) = self.store.claim_automatic_title(session_id).await? else {
            return Ok(());
        };
        let title = self.request(&runtime, session_id, &text).await?;
        self.save(&runtime, session_id, revision, title).await?;
        Ok(())
    }

    /// The message from which the last successful undo hides the history.
    async fn undone(&self, session_id: &str) -> Result<Option<String>, TitleError> {
        let frames = self.store.list_revert_states(session_id).await?;
        let undone = frames.into_iter().rev().find(|frame| !frame.restore_failed);
        Ok(undone.map(|frame| frame.message_id))
    }

    /// Whether no turn with text was completed before the one of `prompt`. The
    /// service may have been off or have missed it, and an old conversation
    /// must not be titled later without a request.
    async fn is_first_turn(&self, session_id: &str, prompt: &str) -> Result<bool, TitleError> {
        let mut turns = HashMap::new();
        let mut after = None;
        loop {
            let page = self
                .journal
                .load_session_page(session_id, after, Some(PAGE));
            let page = page.await?;
            let Some(last) = page.last() else {
                return Ok(false);
            };
            after = Some(last.stream_seq);
            for event in &page {
                let Some(earlier) = finished_turn(&mut turns, session_id, &event.kind) else {
                    continue;
                };
                if earlier == prompt {
                    return Ok(true);
                }
                let earlier = [earlier];
                let prompts = self.store.get_user_prompts(session_id, Some(&earlier));
                if prompts.await?.iter().any(|p| text::has_text(&p.blocks)) {
                    return Ok(false);
                }
            }
        }
    }

    async fn regenerate(&self, session_id: &str) -> Result<Value, TitleError> {
        match resolve_session_location(self.store.as_ref(), session_id).await? {
            SessionLocation::Local => {}
            SessionLocation::NotFound => return Err(TitleError::NotFound),
            SessionLocation::Remote { .. } | SessionLocation::Conflict { .. } => {
                return Err(TitleError::Remote);
            }
        }
        let before = self
            .store
            .get_session_title(session_id)
            .await?
            .ok_or(TitleError::NotFound)?;
        let runtime = self.owner(session_id).await?;
        let history = self.store.get_history(session_id).await?;
        let undone = self.undone(session_id).await?;
        let text = text::recent(history, undone.as_deref());
        if text.is_empty() {
            return Err(TitleError::NoText);
        }
        let generated = self.request(&runtime, session_id, &text).await?;
        let title = self
            .save(&runtime, session_id, before.revision, generated.clone())
            .await?;
        Ok(json!({
            "title": title.title,
            "updatedAt": title.updated_at,
            "generatedTitle": generated,
            "manualTitleKept": title.named,
        }))
    }

    /// Save a title generated against `revision` and publish it when it shows.
    async fn save(
        &self,
        runtime: &AgentRuntime,
        session_id: &str,
        revision: i64,
        title: String,
    ) -> Result<SessionTitle, TitleError> {
        let title = self
            .store
            .set_generated_title(session_id, revision, title)
            .await?
            .ok_or(TitleError::Conflict)?;
        if !title.named {
            runtime.emit_event(
                session_id,
                AgentEventKind::SessionMetadataUpdated {
                    title: Some(title.title.clone()),
                    updated_at: Some(title.updated_at.clone()),
                },
            );
        }
        Ok(title)
    }

    /// The runtime that emits the session's events: the one it is open in, else
    /// the one of its profile, as for a manual title change.
    async fn owner(&self, session_id: &str) -> Result<Arc<AgentRuntime>, TitleError> {
        let runtimes = self.runtimes();
        if let Some(runtime) = open_in(&runtimes, session_id).await {
            return Ok(runtime);
        }
        if let Some(profiles) = runtimes.iter().find_map(|runtime| runtime.profiles())
            && let Some(binding) = profiles.session_binding(session_id).await
        {
            let runtime = profiles.runtime_for_profile(&binding.profile_id).await;
            return runtime
                .map(|runtime| runtime.handle())
                .map_err(|_| TitleError::Owner);
        }
        runtimes.into_iter().next().ok_or(TitleError::Owner)
    }
}

/// The runtime that has the session open.
async fn open_in(runtimes: &[Arc<AgentRuntime>], session_id: &str) -> Option<Arc<AgentRuntime>> {
    for runtime in runtimes {
        let registry = runtime.registry.lock().await;
        if registry.local_actor_ref(session_id).is_some() {
            return Some(runtime.clone());
        }
    }
    None
}

/// Follow the interactive turns in `turns`. Returns the prompt of the turn that
/// `event` completes.
fn finished_turn(
    turns: &mut HashMap<String, Option<String>>,
    session_id: &str,
    event: &AgentEventKind,
) -> Option<String> {
    match event {
        AgentEventKind::RunStarted { origin, .. } if origin == "interactive" => {
            turns.insert(session_id.to_owned(), None);
        }
        AgentEventKind::PromptReceived { message_id, .. } => {
            // The first one opened the turn; steering sends more.
            if let Some(prompt @ None) = turns.get_mut(session_id) {
                prompt.clone_from(message_id);
            }
        }
        AgentEventKind::RunCompleted { outcome, .. } => {
            return turns
                .remove(session_id)
                .flatten()
                .filter(|_| outcome == "completed");
        }
        _ => {}
    }
    None
}
