use agent_client_protocol::Error;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};
use tokio::sync::Mutex;
use typeshare::typeshare;

pub use querymt_agent_protocol_types::capabilities::{
    ELICITATION_RECOVERY_ATTACH_METHOD, ELICITATION_RECOVERY_AUTHORITY_NOTIFICATION,
    ELICITATION_RECOVERY_LIST_PENDING_METHOD, ELICITATION_RECOVERY_VERSION,
    ElicitationRecoveryCapability,
};
pub const ELICITATION_RECOVERY_VALIDATION_FAILED_NOTIFICATION: &str =
    "querymt/elicitation/validationFailed";
pub const ELICITATION_RECOVERY_COMPLETED_NOTIFICATION: &str = "querymt/elicitation/completed";
pub const ELICITATION_RECOVERY_DENIED_CODE: i32 = -32003;

type SessionAuthorityLocks = Arc<Mutex<HashMap<String, Weak<Mutex<()>>>>>;

#[derive(Clone, Default)]
pub struct ElicitationRecoveryRegistry {
    inner: Arc<Mutex<ElicitationRecoveryRegistryState>>,
    session_locks: SessionAuthorityLocks,
}

#[derive(Default)]
struct ElicitationRecoveryRegistryState {
    connections: HashMap<String, RecoveryConnection>,
    sessions: HashMap<String, SessionAuthority>,
}

struct RecoveryConnection {
    secure_transport: bool,
    supports_form_elicitation: bool,
}

struct SessionAuthority {
    verifier: [u8; 32],
    authorized_connections: HashSet<String>,
}

impl ElicitationRecoveryRegistry {
    async fn session_lock(&self, session_id: &str) -> Arc<Mutex<()>> {
        let mut locks = self.session_locks.lock().await;
        locks.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = locks.get(session_id).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(Mutex::new(()));
        locks.insert(session_id.to_string(), Arc::downgrade(&lock));
        lock
    }

    pub async fn register_connection(&self, connection_id: String, secure_transport: bool) {
        self.inner.lock().await.connections.insert(
            connection_id,
            RecoveryConnection {
                secure_transport,
                supports_form_elicitation: false,
            },
        );
    }

    pub async fn remove_connection(
        &self,
        connection_id: &str,
        agent: &querymt_agent_runtime::agent::AgentRuntime,
    ) {
        let session_ids = {
            let mut state = self.inner.lock().await;
            state.connections.remove(connection_id);
            for authority in state.sessions.values_mut() {
                authority.authorized_connections.remove(connection_id);
            }
            state.sessions.keys().cloned().collect::<Vec<_>>()
        };
        for session_id in session_ids {
            self.retire_session_if_idle(&session_id, agent).await;
        }
    }

    pub async fn record_client_capabilities(
        &self,
        connection_id: &str,
        supports_form_elicitation: bool,
    ) {
        if let Some(connection) = self.inner.lock().await.connections.get_mut(connection_id) {
            connection.supports_form_elicitation = supports_form_elicitation;
        }
    }

    /// Authorize the selected live owner without rotating a pending authority.
    /// Session observation alone is not sufficient to acquire this authorization.
    #[doc(hidden)]
    pub async fn authorize_live_owner(
        &self,
        owners: &crate::shared::SessionOwnerMap,
        connection_id: &str,
        session_id: &str,
        agent: &querymt_agent_runtime::agent::AgentRuntime,
    ) {
        let session_lock = self.session_lock(session_id).await;
        let _guard = session_lock.lock().await;
        if !owners.owns_interactions(session_id, connection_id).await {
            return;
        }
        let Ok(supports_forms) = self
            .verify_connection(connection_id, ELICITATION_RECOVERY_VERSION)
            .await
        else {
            return;
        };
        if !supports_forms
            && !querymt_agent_runtime::elicitation::session_pending_is_permission_only(
                agent, session_id,
            )
            .await
        {
            return;
        }
        // Capability inspection can await an actor. Revalidate ownership and the
        // connection before granting access to the existing verifier.
        if !owners.owns_interactions(session_id, connection_id).await {
            return;
        }
        let mut state = self.inner.lock().await;
        if !state
            .connections
            .get(connection_id)
            .is_some_and(|connection| {
                connection.secure_transport
                    && connection.supports_form_elicitation == supports_forms
            })
        {
            return;
        }
        if let Some(authority) = state.sessions.get_mut(session_id) {
            authority
                .authorized_connections
                .insert(connection_id.to_string());
        }
    }

    pub async fn issue_for_session(
        &self,
        connection_id: &str,
        session_id: &str,
        agent: &querymt_agent_runtime::agent::AgentRuntime,
    ) -> Option<String> {
        // Registration and waiter binding form one lifecycle operation. Keep
        // other sessions and connection teardown independent of actor awaits.
        let session_lock = self.session_lock(session_id).await;
        let _guard = session_lock.lock().await;
        let (existing_verifier, supports_forms) = {
            let state = self.inner.lock().await;
            let connection = state.connections.get(connection_id)?;
            if !connection.secure_transport {
                return None;
            }
            (
                state
                    .sessions
                    .get(session_id)
                    .map(|authority| authority.verifier),
                connection.supports_form_elicitation,
            )
        };
        // A client without form-question support can still answer permission
        // requests, so it may recover a session whose pending items are all
        // permissions (and only such a session).
        if !supports_forms
            && !querymt_agent_runtime::elicitation::session_pending_is_permission_only(
                agent, session_id,
            )
            .await
        {
            return None;
        }

        let still_scoped = if let Some(verifier) = existing_verifier {
            let verifier_hex = hex::encode(verifier);
            querymt_agent_runtime::elicitation::pending_sessions_for_authority(agent, &verifier_hex)
                .await
                .iter()
                .any(|pending_session_id| pending_session_id == session_id)
        } else {
            false
        };

        let mut state = self.inner.lock().await;
        let connection = state.connections.get(connection_id)?;
        if !connection.secure_transport {
            return None;
        }
        if !still_scoped
            && let Some(verifier) = existing_verifier
            && state
                .sessions
                .get(session_id)
                .is_some_and(|authority| constant_time_eq(&authority.verifier, &verifier))
        {
            state.sessions.remove(session_id);
        }

        let (verifier, secret) = match state.sessions.get(session_id) {
            Some(authority) => {
                if !authority.authorized_connections.contains(connection_id) {
                    return None;
                }
                (authority.verifier, None)
            }
            None => {
                let secret = hex::encode(rand::random::<[u8; 32]>());
                let verifier = authority_verifier(&secret);
                state.sessions.insert(
                    session_id.to_string(),
                    SessionAuthority {
                        verifier,
                        authorized_connections: HashSet::from([connection_id.to_string()]),
                    },
                );
                (verifier, Some(secret))
            }
        };
        drop(state);

        querymt_agent_runtime::elicitation::assign_pending_elicitation_authority(
            agent,
            session_id,
            &hex::encode(verifier),
        )
        .await
        .then_some(secret)
        .flatten()
    }

    pub async fn claim_live_delivery(
        &self,
        connection_id: &str,
        session_id: &str,
        elicitation_id: &str,
        agent: &querymt_agent_runtime::agent::AgentRuntime,
    ) -> Option<querymt_agent_runtime::elicitation::ClaimedElicitationDelivery> {
        let session_lock = self.session_lock(session_id).await;
        let _guard = session_lock.lock().await;
        let authority = {
            let state = self.inner.lock().await;
            state.sessions.get(session_id).map(|authority| {
                (
                    hex::encode(authority.verifier),
                    authority.authorized_connections.contains(connection_id),
                )
            })
        };
        match authority {
            Some((_, false)) => None,
            Some((verifier, true)) => {
                querymt_agent_runtime::elicitation::assign_pending_elicitation_authority(
                    agent, session_id, &verifier,
                )
                .await;
                querymt_agent_runtime::elicitation::claim_pending_elicitation_deliveries(
                    agent,
                    session_id,
                    Some(elicitation_id),
                    &verifier,
                    connection_id,
                )
                .await
                .into_iter()
                .next()
            }
            None => {
                querymt_agent_runtime::elicitation::claim_live_elicitation_delivery(
                    agent,
                    session_id,
                    elicitation_id,
                    connection_id,
                )
                .await
            }
        }
    }

    pub async fn list_pending_sessions(
        &self,
        connection_id: &str,
        request: &ListPendingElicitationSessionsRequest,
        agent: &querymt_agent_runtime::agent::AgentRuntime,
    ) -> Result<ListPendingElicitationSessionsResponse, Error> {
        let supports_forms = self
            .verify_connection(connection_id, request.version)
            .await?;
        let verifier = authority_verifier(&request.resume_authority);
        let verifier_hex = hex::encode(verifier);
        let candidates = {
            let state = self.inner.lock().await;
            state
                .sessions
                .iter()
                .filter(|(_, authority)| constant_time_eq(&authority.verifier, &verifier))
                .map(|(session_id, _)| session_id.clone())
                .collect::<Vec<_>>()
        };
        let mut session_ids = Vec::new();
        let mut capability_mismatch = false;
        for session_id in candidates {
            let session_lock = self.session_lock(&session_id).await;
            let _guard = session_lock.lock().await;
            let pending = querymt_agent_runtime::elicitation::pending_sessions_for_authority(
                agent,
                &verifier_hex,
            )
            .await;
            let mut state = self.inner.lock().await;
            if !state
                .sessions
                .get(&session_id)
                .is_some_and(|authority| constant_time_eq(&authority.verifier, &verifier))
            {
                continue;
            }
            if !pending.contains(&session_id) {
                state.sessions.remove(&session_id);
                continue;
            }
            drop(state);
            if !supports_forms
                && !querymt_agent_runtime::elicitation::session_pending_is_permission_only(
                    agent,
                    &session_id,
                )
                .await
            {
                capability_mismatch = true;
                continue;
            }
            session_ids.push(session_id);
        }
        if session_ids.is_empty() {
            return Err(elicitation_recovery_denied(if capability_mismatch {
                ElicitationRecoveryDenialReason::CapabilityMismatch
            } else {
                ElicitationRecoveryDenialReason::AuthorityExpired
            }));
        }
        session_ids.sort();
        Ok(ListPendingElicitationSessionsResponse {
            version: ELICITATION_RECOVERY_VERSION,
            session_ids,
        })
    }

    pub async fn authorize_attach(
        &self,
        connection_id: &str,
        request: &AttachPendingElicitationSessionRequest,
        agent: &querymt_agent_runtime::agent::AgentRuntime,
    ) -> Result<AttachPendingElicitationSessionResponse, Error> {
        let session_lock = self.session_lock(&request.session_id).await;
        let _guard = session_lock.lock().await;
        let supports_forms = self
            .verify_connection(connection_id, request.version)
            .await?;
        let verifier = authority_verifier(&request.resume_authority);
        let verifier_hex = hex::encode(verifier);
        let session_is_authorized = {
            let state = self.inner.lock().await;
            state
                .sessions
                .get(&request.session_id)
                .is_some_and(|authority| constant_time_eq(&authority.verifier, &verifier))
        };
        if !session_is_authorized {
            return Err(elicitation_recovery_denied(
                ElicitationRecoveryDenialReason::Unauthorized,
            ));
        }
        if !supports_forms
            && !querymt_agent_runtime::elicitation::session_pending_is_permission_only(
                agent,
                &request.session_id,
            )
            .await
        {
            return Err(elicitation_recovery_denied(
                ElicitationRecoveryDenialReason::CapabilityMismatch,
            ));
        }
        if let Some(authority) = self
            .inner
            .lock()
            .await
            .sessions
            .get_mut(&request.session_id)
        {
            authority
                .authorized_connections
                .insert(connection_id.to_string());
        }

        let mut elicitation_ids =
            querymt_agent_runtime::elicitation::claim_pending_elicitation_deliveries(
                agent,
                &request.session_id,
                None,
                &verifier_hex,
                connection_id,
            )
            .await
            .into_iter()
            .map(|claim| claim.elicitation_id)
            .collect::<Vec<_>>();
        elicitation_ids.sort();
        if elicitation_ids.is_empty() {
            self.inner.lock().await.sessions.remove(&request.session_id);
            return Err(elicitation_recovery_denied(
                ElicitationRecoveryDenialReason::AuthorityExpired,
            ));
        }
        Ok(AttachPendingElicitationSessionResponse {
            version: ELICITATION_RECOVERY_VERSION,
            session_id: request.session_id.clone(),
            elicitation_ids,
        })
    }

    #[doc(hidden)]
    pub async fn retire_session_if_idle(
        &self,
        session_id: &str,
        agent: &querymt_agent_runtime::agent::AgentRuntime,
    ) {
        let session_lock = self.session_lock(session_id).await;
        let _guard = session_lock.lock().await;
        let verifier = {
            let state = self.inner.lock().await;
            state
                .sessions
                .get(session_id)
                .map(|authority| authority.verifier)
        };
        let Some(verifier) = verifier else {
            return;
        };
        if querymt_agent_runtime::elicitation::has_pending_elicitation_for_agent_session(
            agent, session_id,
        )
        .await
        {
            return;
        }

        let mut state = self.inner.lock().await;
        if state
            .sessions
            .get(session_id)
            .is_some_and(|authority| constant_time_eq(&authority.verifier, &verifier))
        {
            state.sessions.remove(session_id);
        }
    }

    /// Verify version and transport; returns whether the connection supports
    /// form questions (permission-only sessions do not need it).
    async fn verify_connection(&self, connection_id: &str, version: u32) -> Result<bool, Error> {
        if version != ELICITATION_RECOVERY_VERSION {
            return Err(elicitation_recovery_denied(
                ElicitationRecoveryDenialReason::CapabilityMismatch,
            ));
        }
        let state = self.inner.lock().await;
        let Some(connection) = state.connections.get(connection_id) else {
            return Err(elicitation_recovery_denied(
                ElicitationRecoveryDenialReason::Unauthorized,
            ));
        };
        if !connection.secure_transport {
            return Err(elicitation_recovery_denied(
                ElicitationRecoveryDenialReason::InsecureTransport,
            ));
        }
        Ok(connection.supports_form_elicitation)
    }
}

fn authority_verifier(secret: &str) -> [u8; 32] {
    Sha256::digest(secret.as_bytes()).into()
}

fn constant_time_eq(left: &[u8; 32], right: &[u8; 32]) -> bool {
    left.iter()
        .zip(right)
        .fold(0u8, |difference, (left, right)| difference | (left ^ right))
        == 0
}

/// Sent only on the protected connection that originally received the question.
///
/// Deliberately omits `Debug`: the authority is an in-memory bearer secret and must not be logged.
#[typeshare]
#[derive(Clone, Serialize, Deserialize)]
pub struct ElicitationRecoveryAuthorityNotification {
    pub version: u32,
    pub session_id: String,
    pub resume_authority: String,
}

/// Requests the pending session IDs authorized by a process-lifetime bearer secret.
///
/// Deliberately omits `Debug` to keep the authority out of ordinary logs.
#[typeshare]
#[derive(Clone, Serialize, Deserialize)]
pub struct ListPendingElicitationSessionsRequest {
    pub version: u32,
    pub resume_authority: String,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListPendingElicitationSessionsResponse {
    pub version: u32,
    pub session_ids: Vec<String>,
}

/// Attaches the current connection to one authorized pending session.
///
/// A successful response is followed by fresh standard ACP `elicitation/create` requests.
/// Deliberately omits `Debug` to keep the authority out of ordinary logs.
#[typeshare]
#[derive(Clone, Serialize, Deserialize)]
pub struct AttachPendingElicitationSessionRequest {
    pub version: u32,
    pub session_id: String,
    pub resume_authority: String,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachPendingElicitationSessionResponse {
    pub version: u32,
    pub session_id: String,
    /// Stable opaque identities used by the desktop to reconcile its inbox snapshot.
    pub elicitation_ids: Vec<String>,
}

#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElicitationRecoveryDenialReason {
    Unauthorized,
    AuthorityExpired,
    InsecureTransport,
    CapabilityMismatch,
}

#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElicitationRecoveryErrorData {
    pub category: String,
    pub reason: ElicitationRecoveryDenialReason,
}

pub fn elicitation_recovery_denied(reason: ElicitationRecoveryDenialReason) -> Error {
    Error::new(
        ELICITATION_RECOVERY_DENIED_CODE,
        "Elicitation recovery denied",
    )
    .data(serde_json::json!(ElicitationRecoveryErrorData {
        category: "elicitation_recovery".to_string(),
        reason,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contract_fixture_has_stable_versioned_method_names() {
        let fixture = serde_json::to_value(ElicitationRecoveryCapability::default())
            .expect("serialize recovery capability");

        assert_eq!(
            fixture,
            serde_json::json!({
                "version": 1,
                "authority_notification": "querymt/elicitation/recoveryAuthority",
                "list_pending_method": "querymt/elicitation/listPendingSessions",
                "attach_method": "querymt/elicitation/attachSession"
            })
        );
    }

    #[test]
    fn authority_list_and_attach_fixtures_match_the_v1_contract() {
        let authority = serde_json::to_value(ElicitationRecoveryAuthorityNotification {
            version: ELICITATION_RECOVERY_VERSION,
            session_id: "session-1".to_string(),
            resume_authority: "secret".to_string(),
        })
        .expect("serialize authority notification");
        let list_request = serde_json::to_value(ListPendingElicitationSessionsRequest {
            version: ELICITATION_RECOVERY_VERSION,
            resume_authority: "secret".to_string(),
        })
        .expect("serialize pending-session request");
        let attach_response = serde_json::to_value(AttachPendingElicitationSessionResponse {
            version: ELICITATION_RECOVERY_VERSION,
            session_id: "session-1".to_string(),
            elicitation_ids: vec!["elicitation-1".to_string()],
        })
        .expect("serialize attach response");

        assert_eq!(
            authority,
            serde_json::json!({
                "version": 1,
                "session_id": "session-1",
                "resume_authority": "secret"
            })
        );
        assert_eq!(
            list_request,
            serde_json::json!({
                "version": 1,
                "resume_authority": "secret"
            })
        );
        assert_eq!(
            attach_response,
            serde_json::json!({
                "version": 1,
                "session_id": "session-1",
                "elicitation_ids": ["elicitation-1"]
            })
        );
    }

    async fn pending_fixture(
        session_id: &str,
        elicitation_id: &str,
    ) -> querymt_agent_runtime::test_utils::TestAgent {
        let fixture = querymt_agent_runtime::test_utils::TestAgent::new().await;
        let (sender, _receiver) = tokio::sync::oneshot::channel();
        querymt_agent_runtime::elicitation::insert_pending_elicitation(
            &fixture.handle.pending_elicitations(),
            elicitation_id.to_string(),
            session_id.to_string(),
            sender,
        )
        .await;
        fixture
    }

    async fn authorized_fixture(
        session_id: &str,
        elicitation_id: &str,
    ) -> (
        ElicitationRecoveryRegistry,
        querymt_agent_runtime::test_utils::TestAgent,
        String,
    ) {
        let registry = ElicitationRecoveryRegistry::default();
        let fixture = pending_fixture(session_id, elicitation_id).await;
        registry
            .register_connection("original".to_string(), true)
            .await;
        registry.record_client_capabilities("original", true).await;
        let secret = registry
            .issue_for_session("original", session_id, fixture.handle.as_ref())
            .await
            .expect("original secure connection receives authority");
        (registry, fixture, secret)
    }

    #[tokio::test]
    async fn live_owner_authorization_requires_ownership_secure_transport_and_form_support() {
        let (registry, fixture, _secret) = authorized_fixture("session-a", "question").await;
        for (connection, secure, forms, selected) in [
            ("observer", true, true, false),
            ("insecure", false, true, true),
            ("no-forms", true, false, true),
            ("controller", true, true, true),
        ] {
            registry
                .register_connection(connection.into(), secure)
                .await;
            registry.record_client_capabilities(connection, forms).await;
            let owners = crate::shared::SessionOwnerMap::default();
            owners.lock().await.insert(
                "session-a".into(),
                HashSet::from([if selected { connection } else { "original" }.to_string()]),
            );
            registry
                .authorize_live_owner(&owners, connection, "session-a", &fixture.handle)
                .await;
            let claim = registry
                .claim_live_delivery(connection, "session-a", "question", &fixture.handle)
                .await;
            assert_eq!(claim.is_some(), selected && secure && forms, "{connection}");
        }
    }

    #[tokio::test]
    async fn authority_discovers_and_attaches_only_its_pending_session() {
        let (registry, fixture, secret) = authorized_fixture("session-a", "elicitation-a").await;
        registry
            .register_connection("replacement".to_string(), true)
            .await;
        registry
            .record_client_capabilities("replacement", true)
            .await;

        let list = registry
            .list_pending_sessions(
                "replacement",
                &ListPendingElicitationSessionsRequest {
                    version: ELICITATION_RECOVERY_VERSION,
                    resume_authority: secret.clone(),
                },
                fixture.handle.as_ref(),
            )
            .await
            .expect("valid authority lists pending session");
        assert_eq!(list.session_ids, vec!["session-a"]);

        let attach = registry
            .authorize_attach(
                "replacement",
                &AttachPendingElicitationSessionRequest {
                    version: ELICITATION_RECOVERY_VERSION,
                    session_id: "session-a".to_string(),
                    resume_authority: secret,
                },
                fixture.handle.as_ref(),
            )
            .await
            .expect("valid authority attaches pending session");
        assert_eq!(attach.elicitation_ids, vec!["elicitation-a"]);
    }

    #[tokio::test]
    async fn guessed_or_stolen_session_id_is_denied() {
        let (registry, fixture, secret_a) = authorized_fixture("session-a", "elicitation-a").await;
        let (sender, _receiver) = tokio::sync::oneshot::channel();
        querymt_agent_runtime::elicitation::insert_pending_elicitation(
            &fixture.handle.pending_elicitations(),
            "elicitation-b".to_string(),
            "session-b".to_string(),
            sender,
        )
        .await;
        registry
            .register_connection("attacker".to_string(), true)
            .await;
        registry.record_client_capabilities("attacker", true).await;
        assert!(
            registry
                .claim_live_delivery(
                    "attacker",
                    "session-a",
                    "elicitation-a",
                    fixture.handle.as_ref(),
                )
                .await
                .is_none()
        );

        for (session_id, authority) in [
            ("session-a", "guessed-secret"),
            ("session-b", secret_a.as_str()),
        ] {
            let error = registry
                .authorize_attach(
                    "attacker",
                    &AttachPendingElicitationSessionRequest {
                        version: ELICITATION_RECOVERY_VERSION,
                        session_id: session_id.to_string(),
                        resume_authority: authority.to_string(),
                    },
                    fixture.handle.as_ref(),
                )
                .await
                .expect_err("invalid authority must be denied");
            assert_eq!(
                error.code,
                agent_client_protocol::ErrorCode::new(ELICITATION_RECOVERY_DENIED_CODE)
            );
        }
    }

    #[tokio::test]
    async fn stale_authority_is_denied_after_pending_entry_finishes() {
        let (registry, fixture, secret) = authorized_fixture("session-a", "elicitation-a").await;
        registry
            .register_connection("replacement".to_string(), true)
            .await;
        registry
            .record_client_capabilities("replacement", true)
            .await;
        fixture.handle.pending_elicitations().lock().await.clear();

        let error = registry
            .list_pending_sessions(
                "replacement",
                &ListPendingElicitationSessionsRequest {
                    version: ELICITATION_RECOVERY_VERSION,
                    resume_authority: secret,
                },
                fixture.handle.as_ref(),
            )
            .await
            .expect_err("finished authority must expire");
        assert_eq!(
            error.code,
            agent_client_protocol::ErrorCode::new(ELICITATION_RECOVERY_DENIED_CODE)
        );
    }

    #[tokio::test]
    async fn disconnect_removes_live_authorization_but_preserves_recovery() {
        let (registry, fixture, secret) = authorized_fixture("session-a", "elicitation-a").await;
        registry
            .remove_connection("original", fixture.handle.as_ref())
            .await;

        assert!(
            registry
                .claim_live_delivery(
                    "original",
                    "session-a",
                    "elicitation-a",
                    fixture.handle.as_ref(),
                )
                .await
                .is_none()
        );
        registry
            .register_connection("replacement".to_string(), true)
            .await;
        registry
            .record_client_capabilities("replacement", true)
            .await;
        let pending = registry
            .list_pending_sessions(
                "replacement",
                &ListPendingElicitationSessionsRequest {
                    version: ELICITATION_RECOVERY_VERSION,
                    resume_authority: secret,
                },
                fixture.handle.as_ref(),
            )
            .await
            .expect("the retained capability recovers the pending question");
        assert_eq!(pending.session_ids, vec!["session-a"]);
    }

    #[tokio::test]
    async fn final_question_retires_authority_before_a_later_question() {
        let (registry, fixture, old_secret) =
            authorized_fixture("session-a", "elicitation-a").await;
        fixture.handle.pending_elicitations().lock().await.clear();
        registry
            .retire_session_if_idle("session-a", fixture.handle.as_ref())
            .await;

        let (sender, _receiver) = tokio::sync::oneshot::channel();
        querymt_agent_runtime::elicitation::insert_pending_elicitation(
            &fixture.handle.pending_elicitations(),
            "elicitation-b".to_string(),
            "session-a".to_string(),
            sender,
        )
        .await;
        let new_secret = registry
            .issue_for_session("original", "session-a", fixture.handle.as_ref())
            .await
            .expect("a later question receives fresh authority");
        assert_ne!(new_secret, old_secret);

        let error = registry
            .list_pending_sessions(
                "original",
                &ListPendingElicitationSessionsRequest {
                    version: ELICITATION_RECOVERY_VERSION,
                    resume_authority: old_secret,
                },
                fixture.handle.as_ref(),
            )
            .await
            .expect_err("retired authority cannot recover a later question");
        assert_eq!(
            error.code,
            agent_client_protocol::ErrorCode::new(ELICITATION_RECOVERY_DENIED_CODE)
        );
    }

    #[tokio::test]
    async fn idle_scan_does_not_remove_replaced_authority() {
        let (registry, fixture, _old_secret) =
            authorized_fixture("session-a", "elicitation-a").await;
        let pending_map = fixture.handle.pending_elicitations();
        let mut pending = pending_map.lock().await;
        pending.clear();

        let state = registry.inner.lock().await;
        let task_registry = registry.clone();
        let agent = fixture.handle.clone();
        let retire = tokio::spawn(async move {
            task_registry
                .retire_session_if_idle("session-a", agent.as_ref())
                .await;
        });
        tokio::task::yield_now().await;
        drop(state);

        let replacement_verifier = authority_verifier("replacement-secret");
        let mut state =
            tokio::time::timeout(std::time::Duration::from_secs(1), registry.inner.lock())
                .await
                .expect("idle scan must release the registry lock");
        state.sessions.insert(
            "session-a".to_string(),
            SessionAuthority {
                verifier: replacement_verifier,
                authorized_connections: HashSet::from(["original".to_string()]),
            },
        );
        drop(state);
        drop(pending);

        tokio::time::timeout(std::time::Duration::from_secs(1), retire)
            .await
            .expect("idle scan should finish")
            .expect("idle scan task should join");
        assert_eq!(
            registry
                .inner
                .lock()
                .await
                .sessions
                .get("session-a")
                .map(|authority| authority.verifier),
            Some(replacement_verifier)
        );
    }

    #[tokio::test]
    async fn concurrent_authority_issue_keeps_the_question_deliverable() {
        use std::future::Future;
        use std::task::{Context, Poll, Waker};

        let fixture = pending_fixture("session-a", "elicitation-a").await;
        let registry = ElicitationRecoveryRegistry::default();
        for connection in ["first", "second"] {
            registry
                .register_connection(connection.to_string(), true)
                .await;
            registry.record_client_capabilities(connection, true).await;
        }

        // Pause assignment after the first issuer publishes its authority. The
        // second issuer must not expire it while scanning the unassigned waiter.
        let agent_registry = fixture.handle.registry_lock().await;
        let mut first = Box::pin(registry.issue_for_session("first", "session-a", &fixture.handle));
        let mut second =
            Box::pin(registry.issue_for_session("second", "session-a", &fixture.handle));
        let mut context = Context::from_waker(Waker::noop());
        assert!(matches!(first.as_mut().poll(&mut context), Poll::Pending));
        assert!(matches!(second.as_mut().poll(&mut context), Poll::Pending));
        drop(agent_registry);

        let first_secret = first.await.expect("first connection receives authority");
        assert!(
            second.await.is_none(),
            "an observer must not replace an in-flight authority"
        );
        let claim = registry
            .claim_live_delivery("first", "session-a", "elicitation-a", &fixture.handle)
            .await
            .expect("the original question remains deliverable");
        let pending = querymt_agent_runtime::elicitation::snapshot_pending_elicitations(
            &fixture.handle.pending_elicitations(),
        )
        .await;
        assert_eq!(
            pending[0].owner_authority,
            Some(hex::encode(authority_verifier(&first_secret)))
        );
        assert_eq!(pending[0].delivery_connection.as_deref(), Some("first"));
        assert_eq!(claim.elicitation_id, "elicitation-a");
    }

    #[tokio::test]
    async fn recovery_scan_cannot_expire_authority_during_waiter_binding() {
        use std::future::Future;
        use std::task::{Context, Poll, Waker};

        let (registry, fixture, secret) = authorized_fixture("session-a", "old").await;
        let map = fixture.handle.pending_elicitations();
        let (sender, _receiver) = tokio::sync::oneshot::channel();
        querymt_agent_runtime::elicitation::insert_pending_elicitation(
            &map,
            "new".into(),
            "session-a".into(),
            sender,
        )
        .await;
        let agent_registry = fixture.handle.registry_lock().await;
        let mut issue =
            Box::pin(registry.issue_for_session("original", "session-a", &fixture.handle));
        let request = ListPendingElicitationSessionsRequest {
            version: ELICITATION_RECOVERY_VERSION,
            resume_authority: secret,
        };
        let mut context = Context::from_waker(Waker::noop());
        assert!(matches!(issue.as_mut().poll(&mut context), Poll::Pending));
        map.lock().await.remove("old");
        let mut scan =
            Box::pin(registry.list_pending_sessions("original", &request, &fixture.handle));
        assert!(matches!(scan.as_mut().poll(&mut context), Poll::Pending));
        drop(agent_registry);
        assert!(issue.await.is_none(), "existing authority should be reused");
        assert_eq!(
            scan.await.expect("recovery waits for binding").session_ids,
            vec!["session-a"]
        );
        assert!(
            registry
                .claim_live_delivery("original", "session-a", "new", &fixture.handle)
                .await
                .is_some()
        );
    }

    #[tokio::test]
    async fn authority_issue_revalidates_connection_after_pending_scan() {
        let (registry, fixture, _secret) = authorized_fixture("session-a", "elicitation-a").await;
        let pending_map = fixture.handle.pending_elicitations();
        let pending = pending_map.lock().await;

        let state = registry.inner.lock().await;
        let task_registry = registry.clone();
        let agent = fixture.handle.clone();
        let issue = tokio::spawn(async move {
            task_registry
                .issue_for_session("original", "session-a", agent.as_ref())
                .await
        });
        tokio::task::yield_now().await;
        drop(state);

        let mut state =
            tokio::time::timeout(std::time::Duration::from_secs(1), registry.inner.lock())
                .await
                .expect("pending scan must release the registry lock");
        state.connections.remove("original");
        drop(state);
        drop(pending);

        let issued = tokio::time::timeout(std::time::Duration::from_secs(1), issue)
            .await
            .expect("authority issue should finish")
            .expect("authority issue task should join");
        assert!(issued.is_none());
    }

    #[tokio::test]
    async fn capability_mismatch_and_insecure_transport_are_denied() {
        let (registry, fixture, secret) = authorized_fixture("session-a", "elicitation-a").await;
        registry
            .register_connection("legacy".to_string(), true)
            .await;
        registry
            .register_connection("remote-http".to_string(), false)
            .await;
        registry
            .record_client_capabilities("remote-http", true)
            .await;

        for (connection_id, version) in [
            ("legacy", ELICITATION_RECOVERY_VERSION),
            ("original", ELICITATION_RECOVERY_VERSION + 1),
            ("remote-http", ELICITATION_RECOVERY_VERSION),
        ] {
            let error = registry
                .list_pending_sessions(
                    connection_id,
                    &ListPendingElicitationSessionsRequest {
                        version,
                        resume_authority: secret.clone(),
                    },
                    fixture.handle.as_ref(),
                )
                .await
                .expect_err("unsupported recovery attempt must be denied");
            assert_eq!(
                error.code,
                agent_client_protocol::ErrorCode::new(ELICITATION_RECOVERY_DENIED_CODE)
            );
        }
    }

    async fn permission_only_fixture(
        session_id: &str,
    ) -> querymt_agent_runtime::test_utils::TestAgent {
        use querymt_agent_runtime::acp::protocol::{
            PermissionOption, PermissionOptionId, PermissionOptionKind, RequestPermissionRequest,
            ToolCallId, ToolCallUpdate, ToolCallUpdateFields,
        };
        let fixture = querymt_agent_runtime::test_utils::TestAgent::new().await;
        let (sender, _receiver) = tokio::sync::oneshot::channel();
        let request = RequestPermissionRequest::new(
            session_id.to_string(),
            ToolCallUpdate::new(
                ToolCallId::from("call-1".to_string()),
                ToolCallUpdateFields::new().title("Run shell"),
            ),
            vec![PermissionOption::new(
                PermissionOptionId::from("allow_once"),
                "Allow once",
                PermissionOptionKind::AllowOnce,
            )],
        );
        querymt_agent_runtime::elicitation::register_pending_permission(
            &fixture.handle.pending_elicitations(),
            "perm-1".to_string(),
            session_id.to_string(),
            request,
            None,
            Some("call-1".to_string()),
            sender,
        )
        .await;
        // Keep the waiter alive for the whole test.
        std::mem::forget(_receiver);
        fixture
    }

    #[tokio::test]
    async fn permission_only_session_gets_authority_without_form_support() {
        let registry = ElicitationRecoveryRegistry::default();
        let fixture = permission_only_fixture("session-p").await;
        registry
            .register_connection("no-forms".to_string(), true)
            .await;

        let secret = registry
            .issue_for_session("no-forms", "session-p", fixture.handle.as_ref())
            .await
            .expect("a permission-only session is recoverable without form support");

        registry
            .register_connection("replacement".to_string(), true)
            .await;
        let owners = crate::shared::SessionOwnerMap::default();
        owners
            .lock()
            .await
            .insert("session-p".into(), HashSet::from(["replacement".into()]));
        registry
            .authorize_live_owner(&owners, "replacement", "session-p", &fixture.handle)
            .await;
        assert!(
            registry
                .claim_live_delivery("replacement", "session-p", "perm-1", &fixture.handle)
                .await
                .is_some()
        );
        let attached = registry
            .authorize_attach(
                "replacement",
                &AttachPendingElicitationSessionRequest {
                    version: ELICITATION_RECOVERY_VERSION,
                    session_id: "session-p".to_string(),
                    resume_authority: secret,
                },
                fixture.handle.as_ref(),
            )
            .await
            .expect("permission-only attach works without form support");
        assert_eq!(attached.elicitation_ids, vec!["perm-1".to_string()]);
    }

    #[tokio::test]
    async fn permission_only_session_still_requires_secure_transport() {
        let registry = ElicitationRecoveryRegistry::default();
        let fixture = permission_only_fixture("session-p").await;
        registry
            .register_connection("insecure".to_string(), false)
            .await;

        assert!(
            registry
                .issue_for_session("insecure", "session-p", fixture.handle.as_ref())
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn mixed_session_still_requires_form_support() {
        let (registry, fixture, _secret) = authorized_fixture("session-m", "question-1").await;
        // Add a permission alongside the pending question.
        let permission_fixture_map = fixture.handle.pending_elicitations();
        let (sender, receiver) = tokio::sync::oneshot::channel();
        std::mem::forget(receiver);
        querymt_agent_runtime::elicitation::register_pending_permission(
            &permission_fixture_map,
            "perm-m".to_string(),
            "session-m".to_string(),
            querymt_agent_runtime::acp::protocol::RequestPermissionRequest::new(
                "session-m".to_string(),
                querymt_agent_runtime::acp::protocol::ToolCallUpdate::new(
                    querymt_agent_runtime::acp::protocol::ToolCallId::from("call-m".to_string()),
                    querymt_agent_runtime::acp::protocol::ToolCallUpdateFields::new(),
                ),
                vec![],
            ),
            None,
            Some("call-m".to_string()),
            sender,
        )
        .await;
        registry
            .register_connection("no-forms".to_string(), true)
            .await;

        assert!(
            registry
                .issue_for_session("no-forms", "session-m", fixture.handle.as_ref())
                .await
                .is_none(),
            "a question is pending, so form support is still required"
        );
    }

    #[test]
    fn unauthorized_denial_fixture_reveals_no_session_or_authority() {
        let error = elicitation_recovery_denied(ElicitationRecoveryDenialReason::Unauthorized);
        let fixture = serde_json::to_value(error).expect("serialize recovery denial");

        assert_eq!(fixture["code"], ELICITATION_RECOVERY_DENIED_CODE);
        assert_eq!(fixture["message"], "Elicitation recovery denied");
        assert_eq!(
            fixture["data"],
            serde_json::json!({
                "category": "elicitation_recovery",
                "reason": "unauthorized"
            })
        );
        let encoded = fixture.to_string();
        assert!(!encoded.contains("session_id"));
        assert!(!encoded.contains("resume_authority"));
    }
}
