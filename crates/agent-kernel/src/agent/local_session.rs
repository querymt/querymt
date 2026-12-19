//! `LocalSession`: the handle of a session whose actor runs in this process.
//!
//! It wraps `ActorRef<SessionActor>` and adds two things the extension
//! contract needs (design D7, D8 G8):
//!
//! - calls that take a mailbox timeout and a reply timeout and fail with a
//!   typed [`LocalCallError`] that says how sure the caller can be that the
//!   message was delivered;
//! - typed per-session state for extensions, [`LocalSession::ext`] and
//!   [`LocalSession::ext_or_insert_with`], dropped with the session.

use crate::agent::agent_config::KernelContext;
use crate::agent::session_actor::SessionActor;
use kameo::actor::ActorRef;
use kameo::error::SendError;
use kameo::message::Message;
use kameo::reply::Reply;
use parking_lot::Mutex;
use querymt_agent_core::type_map::TypeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

/// How long a call may wait to be accepted and to be answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallTimeouts {
    /// The longest wait for room in the actor's mailbox.
    pub mailbox: Duration,
    /// The longest wait for the reply after the message was accepted.
    pub reply: Duration,
}

impl CallTimeouts {
    /// Separate limits for the mailbox and the reply.
    #[must_use]
    pub const fn new(mailbox: Duration, reply: Duration) -> Self {
        Self { mailbox, reply }
    }

    /// The same limit for both.
    #[must_use]
    pub const fn uniform(limit: Duration) -> Self {
        Self::new(limit, limit)
    }
}

/// Why the outcome of a delivered call is not known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum UnknownOutcome {
    /// The actor stopped while the call was in flight.
    ActorStopped,
    /// The message was accepted and no reply came in time.
    ReplyTimeout,
}

/// What can go wrong in a call to a local session, ordered by what the caller
/// may conclude: nothing ran (`NotRunning`, `NotDelivered`), the message may
/// have run (`OutcomeUnknown`), or the handler answered with an error.
#[derive(Debug, PartialEq, Eq)]
#[must_use]
#[non_exhaustive]
pub enum LocalCallError<E> {
    /// The actor is not running (stopped, stopping or restarting). The
    /// message was not delivered.
    NotRunning,
    /// The mailbox had no room within the mailbox timeout. The message was
    /// not delivered.
    NotDelivered,
    /// The message may have been handled.
    OutcomeUnknown(UnknownOutcome),
    /// The handler ran and returned this error.
    Handler(E),
}

impl<E: fmt::Display> fmt::Display for LocalCallError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRunning => f.write_str("actor not running"),
            Self::NotDelivered => f.write_str("actor mailbox full"),
            Self::OutcomeUnknown(UnknownOutcome::ActorStopped) => f.write_str("actor stopped"),
            Self::OutcomeUnknown(UnknownOutcome::ReplyTimeout) => {
                f.write_str("actor reply timed out")
            }
            Self::Handler(error) => error.fmt(f),
        }
    }
}

impl<E> LocalCallError<E> {
    /// The same failure with the handler's error mapped by `f`; the other
    /// variants are kept as they are.
    pub fn map_handler<F>(self, f: impl FnOnce(E) -> F) -> LocalCallError<F> {
        match self {
            Self::NotRunning => LocalCallError::NotRunning,
            Self::NotDelivered => LocalCallError::NotDelivered,
            Self::OutcomeUnknown(unknown) => LocalCallError::OutcomeUnknown(unknown),
            Self::Handler(error) => LocalCallError::Handler(f(error)),
        }
    }
}

impl<E: fmt::Debug + fmt::Display> std::error::Error for LocalCallError<E> {}

type ReplyOk<A, M> = <<A as Message<M>>::Reply as Reply>::Ok;
type ReplyErr<A, M> = <<A as Message<M>>::Reply as Reply>::Error;

/// Asks `actor` with a mailbox timeout and a reply timeout and maps the
/// outcome to a [`LocalCallError`].
///
/// # Errors
///
/// `NotRunning` and `NotDelivered` mean the message was not delivered,
/// `OutcomeUnknown` that it may have been, `Handler` that the handler failed.
pub async fn ask_with_timeouts<A, M>(
    actor: &ActorRef<A>,
    message: M,
    timeouts: CallTimeouts,
) -> Result<ReplyOk<A, M>, LocalCallError<ReplyErr<A, M>>>
where
    A: kameo::Actor + Message<M>,
    M: Send + 'static,
{
    match actor
        .ask(message)
        .mailbox_timeout(timeouts.mailbox)
        .reply_timeout(timeouts.reply)
        .send()
        .await
    {
        Ok(reply) => Ok(reply),
        Err(SendError::HandlerError(error)) => Err(LocalCallError::Handler(error)),
        Err(SendError::ActorNotRunning(_) | SendError::ActorRestarting(_)) => {
            Err(LocalCallError::NotRunning)
        }
        Err(SendError::ActorStopped) => {
            Err(LocalCallError::OutcomeUnknown(UnknownOutcome::ActorStopped))
        }
        Err(SendError::MailboxFull(_) | SendError::Timeout(Some(_))) => {
            Err(LocalCallError::NotDelivered)
        }
        Err(SendError::Timeout(None)) => {
            Err(LocalCallError::OutcomeUnknown(UnknownOutcome::ReplyTimeout))
        }
    }
}

/// State that lives as long as the session's handle does.
struct SessionState {
    session_id: String,
    /// The session's kernel context: the reads that do not use the mailbox
    /// (history, event stream, limits, files) read it (deviations.md DEV-170).
    context: Arc<KernelContext>,
    ext: Mutex<TypeMap>,
    /// The fanout the session's events are published on, when the registrant
    /// knows it (a peer's live subscription reads it without the mailbox).
    events: Option<Arc<querymt_agent_services::event_fanout::EventFanout>>,
}

/// A session served by an actor in this process.
///
/// Clones share the actor and the per-session extension state. Build one per
/// session and clone it; the state is dropped with the last clone.
#[derive(Clone)]
pub struct LocalSession {
    actor: ActorRef<SessionActor>,
    state: Arc<SessionState>,
}

/// A [`LocalSession`] that holds its actor weakly. See
/// [`LocalSession::downgrade`].
#[derive(Clone)]
pub struct WeakLocalSession {
    actor: kameo::actor::WeakActorRef<SessionActor>,
    state: Arc<SessionState>,
}

impl WeakLocalSession {
    /// The session id.
    #[must_use]
    pub fn session_id(&self) -> &str {
        &self.state.session_id
    }

    /// Whether `session` is served by the actor this handle holds.
    #[must_use]
    pub fn same_actor(&self, session: &LocalSession) -> bool {
        self.actor.id() == session.actor.id()
    }

    /// The session, if its actor still exists (it may have stopped: a call
    /// then answers `NotRunning`).
    #[must_use]
    pub fn upgrade(&self) -> Option<LocalSession> {
        let actor = self.actor.upgrade()?;
        Some(LocalSession {
            actor,
            state: self.state.clone(),
        })
    }
}

impl fmt::Debug for LocalSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalSession")
            .field("session_id", &self.state.session_id)
            .field("actor_id", &self.actor.id())
            .finish_non_exhaustive()
    }
}

impl LocalSession {
    /// The handle of the session `session_id`, served by `actor`, whose
    /// kernel context is `context`.
    #[must_use]
    pub fn new(
        session_id: impl Into<String>,
        actor: ActorRef<SessionActor>,
        context: Arc<KernelContext>,
    ) -> Self {
        Self::build(session_id.into(), actor, context, None)
    }

    test_support_pub! {
    /// The handle of the session `session_id`, served by `actor`, whose events
    /// are published on `events`.
    #[must_use]
    fn with_events(
        session_id: impl Into<String>,
        actor: ActorRef<SessionActor>,
        context: Arc<KernelContext>,
        events: Arc<querymt_agent_services::event_fanout::EventFanout>,
    ) -> Self {
        Self::build(session_id.into(), actor, context, Some(events))
    }
    }

    fn build(
        session_id: String,
        actor: ActorRef<SessionActor>,
        context: Arc<KernelContext>,
        events: Option<Arc<querymt_agent_services::event_fanout::EventFanout>>,
    ) -> Self {
        Self {
            actor,
            state: Arc::new(SessionState {
                session_id,
                context,
                ext: Mutex::new(TypeMap::new()),
                events,
            }),
        }
    }

    /// The session's kernel context.
    pub(crate) fn context(&self) -> &Arc<KernelContext> {
        &self.state.context
    }

    /// The fanout the session's events are published on, if it is known.
    #[must_use]
    pub fn events(&self) -> Option<&Arc<querymt_agent_services::event_fanout::EventFanout>> {
        self.state.events.as_ref()
    }

    /// The session id.
    #[must_use]
    pub fn session_id(&self) -> &str {
        &self.state.session_id
    }

    /// The session's actor.
    #[must_use]
    pub fn actor(&self) -> &ActorRef<SessionActor> {
        &self.actor
    }

    /// Whether the session's actor is running.
    #[must_use]
    pub fn is_alive(&self) -> bool {
        self.actor.is_alive()
    }

    /// Sends `message` to the session's actor and waits for the reply, with
    /// the given timeouts.
    ///
    /// # Errors
    ///
    /// See [`LocalCallError`] for what each failure says about delivery.
    pub async fn call<M>(
        &self,
        message: M,
        timeouts: CallTimeouts,
    ) -> Result<ReplyOk<SessionActor, M>, LocalCallError<ReplyErr<SessionActor, M>>>
    where
        SessionActor: Message<M>,
        M: Send + 'static,
    {
        ask_with_timeouts(&self.actor, message, timeouts).await
    }

    /// Stops the session on behalf of `authority`.
    ///
    /// A caller that is not local must be allowed to cancel the running turn
    /// and every queued prompt; the check, the grant's re-read and the stop
    /// happen in one handler, so no turn starts in between. `timeouts` bound
    /// the wait for the mailbox and for the answer; the actor may stop later.
    ///
    /// # Errors
    ///
    /// [`LocalCallError::Handler`] with `MeshAccessDenied` when the caller may
    /// not stop the session; the other cases as [`Self::call`].
    pub async fn shutdown(
        &self,
        authority: crate::agent::session_actor::TurnAuthority,
        timeouts: CallTimeouts,
    ) -> Result<(), LocalCallError<crate::error::AgentError>> {
        self.call(crate::agent::session_actor::ShutdownAs(authority), timeouts)
            .await
    }

    /// Test seam: the session is running a turn that `authority` started.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn seed_run(
        &self,
        run_id: querymt_agent_core::model::TurnId,
        authority: crate::agent::session_actor::TurnAuthority,
    ) {
        self.actor
            .ask(crate::agent::session_actor::SeedRun { run_id, authority })
            .await
            .expect("seed the run");
    }

    /// A handle that does not keep the session's actor alive. A route that
    /// outlives a request holds this, so that it does not change when the
    /// actor stops (deviations.md DEV-27).
    #[must_use]
    pub fn downgrade(&self) -> WeakLocalSession {
        WeakLocalSession {
            actor: self.actor.downgrade(),
            state: self.state.clone(),
        }
    }

    /// The session's state of type `T`, if an extension has stored one.
    #[must_use]
    pub fn ext<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.state.ext.lock().get::<Arc<T>>().cloned()
    }

    /// The session's state of type `T`, created with `init` on first use.
    ///
    /// `init` runs at most once per session and type, under the lock of the
    /// state, so it must not call back into the session's state.
    pub fn ext_or_insert_with<T: Send + Sync + 'static>(&self, init: impl FnOnce() -> T) -> Arc<T> {
        self.state
            .ext
            .lock()
            .get_or_insert_with(|| Arc::new(init()))
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::TestAgent;
    use kameo::Actor;
    use kameo::actor::Spawn;
    use kameo::message::Context;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// An actor whose handler can be held back, to provoke every outcome.
    #[derive(Actor)]
    struct Gate {
        release: Arc<tokio::sync::Notify>,
    }

    struct Hold;
    struct Fail;
    struct Quick;

    impl Message<Hold> for Gate {
        type Reply = Result<(), String>;
        async fn handle(&mut self, _: Hold, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
            self.release.notified().await;
            Ok(())
        }
    }

    impl Message<Fail> for Gate {
        type Reply = Result<(), String>;
        async fn handle(&mut self, _: Fail, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
            Err("handler refused".to_string())
        }
    }

    impl Message<Quick> for Gate {
        type Reply = Result<u8, String>;
        async fn handle(&mut self, _: Quick, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
            Ok(7)
        }
    }

    const SHORT: CallTimeouts = CallTimeouts::uniform(Duration::from_millis(50));

    #[tokio::test]
    async fn local_session_call_errors_map_to_delivery_certainty() {
        let release = Arc::new(tokio::sync::Notify::new());
        // A mailbox of one: the running message plus one queued.
        let actor = Gate::spawn_with_mailbox(
            Gate {
                release: release.clone(),
            },
            kameo::mailbox::bounded(1),
        );

        // Handler error: the handler ran and said no.
        assert_eq!(
            ask_with_timeouts(&actor, Fail, SHORT).await,
            Err(LocalCallError::Handler("handler refused".to_string()))
        );
        assert_eq!(ask_with_timeouts(&actor, Quick, SHORT).await, Ok(7));

        // Outcome unknown: accepted, but the reply does not come in time.
        let first = {
            let actor = actor.clone();
            tokio::spawn(async move { ask_with_timeouts(&actor, Hold, SHORT).await })
        };
        assert_eq!(
            first.await.expect("task"),
            Err(LocalCallError::OutcomeUnknown(UnknownOutcome::ReplyTimeout))
        );

        // Not delivered: the handler is still held, one message fills the
        // mailbox and the next finds no room within the timeout. `try_send`
        // returns once the filler is in the mailbox, so no sleep is needed.
        actor
            .tell(Quick)
            .try_send()
            .expect("the filler takes the one free slot");
        assert_eq!(
            ask_with_timeouts(&actor, Quick, SHORT).await,
            Err(LocalCallError::NotDelivered)
        );

        // Not running: nothing is delivered to a stopped actor.
        release.notify_waiters();
        release.notify_one();
        assert_eq!(
            ask_with_timeouts(&actor, Quick, CallTimeouts::uniform(Duration::from_secs(5))).await,
            Ok(7),
            "the held handler and the filler finished"
        );
        actor.stop_gracefully().await.expect("stop");
        actor.wait_for_shutdown().await;
        assert_eq!(
            ask_with_timeouts(&actor, Quick, SHORT).await,
            Err(LocalCallError::NotRunning)
        );
    }

    struct CountDrops(Arc<AtomicUsize>);

    impl Drop for CountDrops {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct Other;

    #[tokio::test]
    async fn session_state_is_created_once_and_dropped_with_the_session() {
        use crate::acp::protocol::NewSessionRequest;
        let fixture = TestAgent::new().await;
        let response = fixture
            .handle
            .new_session(NewSessionRequest::new(std::path::PathBuf::from("/tmp")))
            .await
            .expect("a session is created");
        let session_id = response.session_id.to_string();
        let actor = fixture
            .handle
            .registry
            .lock()
            .await
            .get(&session_id)
            .expect("session is registered")
            .local()
            .expect("a local session")
            .actor()
            .clone();
        let session = LocalSession::new(session_id.clone(), actor, fixture.handle.config.clone());
        assert_eq!(session.session_id(), session_id);
        assert!(session.ext::<CountDrops>().is_none());

        let drops = Arc::new(AtomicUsize::new(0));
        let inits = AtomicUsize::new(0);
        let first = session.ext_or_insert_with(|| {
            inits.fetch_add(1, Ordering::SeqCst);
            CountDrops(drops.clone())
        });
        // A clone of the session sees the same value, and `init` runs once.
        let clone = session.clone();
        let second = clone.ext_or_insert_with(|| {
            inits.fetch_add(1, Ordering::SeqCst);
            CountDrops(drops.clone())
        });
        assert!(Arc::ptr_eq(&first, &second));
        assert!(Arc::ptr_eq(
            &first,
            &session.ext::<CountDrops>().expect("stored")
        ));
        assert_eq!(inits.load(Ordering::SeqCst), 1);
        // Another type has its own slot.
        assert!(session.ext::<Other>().is_none());

        // The state goes with the last handle of the session; a holder of
        // the value keeps the value itself alive.
        drop(session);
        drop(clone);
        assert_eq!(drops.load(Ordering::SeqCst), 0, "`first` still holds it");
        drop(first);
        drop(second);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    /// The plain reads do not use the mailbox (deviations.md DEV-170): a
    /// session whose actor stopped answers them as a stopped actor did, with
    /// the same variant and text.
    #[tokio::test]
    async fn plain_reads_of_a_stopped_actor_answer_actor_not_running() {
        use crate::agent::file_proxy::FileProxyError;
        use crate::error::AgentError;
        use crate::extension::SessionEndpoint;
        let fixture = TestAgent::new().await;
        let response = fixture
            .handle
            .new_session(crate::acp::protocol::NewSessionRequest::new(
                std::path::PathBuf::from("/tmp"),
            ))
            .await
            .expect("a session is created");
        let session_id = response.session_id.to_string();
        let actor = fixture
            .handle
            .registry
            .lock()
            .await
            .get(&session_id)
            .expect("session is registered")
            .local()
            .expect("a local session")
            .actor()
            .clone();
        let session = LocalSession::new(session_id, actor.clone(), fixture.handle.config.clone());
        assert!(session.history().await.is_ok());
        actor.stop_gracefully().await.expect("stop the actor");
        actor.wait_for_shutdown().await;

        assert!(matches!(
            session.history().await,
            Err(LocalCallError::NotRunning)
        ));
        let stopped =
            |error: &AgentError| error.to_string() == "remote actor error: actor not running";
        assert!(matches!(
            session.get_user_prompts(None).await,
            Err(ref error) if stopped(error)
        ));
        assert!(matches!(
            session.get_session_limits().await,
            Err(ref error) if stopped(error)
        ));
        let history = session.get_history().await.expect_err("a stopped actor");
        assert!(
            history.to_string().contains("actor not running"),
            "{history}"
        );
        assert!(matches!(
            session.get_file_index().await,
            Err(FileProxyError::ActorSend(text)) if text == "actor not running"
        ));
    }
}
