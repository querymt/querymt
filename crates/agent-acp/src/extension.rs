//! The ACP extension (design D4): the extension methods that only a client
//! connection can serve, the two elicitation-recovery methods.
//!
//! The dispatcher of `acp/shared.rs` calls the router for them and puts its
//! connection state into the per-call `TypeMap`: the connection id
//! ([`ConnectionId`]) and the connection's recovery registry. A call without
//! them (the Rust API, a stdio connection) gets the recovery-denied error a
//! connection without recovery support gets.
//!
//! The parameters are parsed by the handlers and not by the router: the
//! denial of a connection without recovery support comes before the
//! invalid-params answer, as it did in the dispatcher.

mod btw;

use crate::elicitation_recovery::{
    AttachPendingElicitationSessionRequest, ELICITATION_RECOVERY_ATTACH_METHOD,
    ELICITATION_RECOVERY_LIST_PENDING_METHOD, ElicitationRecoveryDenialReason,
    ElicitationRecoveryRegistry, ListPendingElicitationSessionsRequest,
    elicitation_recovery_denied,
};
use querymt_agent_core::type_map::TypeMap;
use querymt_agent_kernel::acp::protocol::Error;
use querymt_agent_kernel::extension::{
    AgentRuntimeBuilder, CallCx, Extension, ExtensionFactory, ExtensionId, InstallError, Method,
};
use std::sync::Arc;

/// The id of the client connection a call arrives on, in the per-call
/// `TypeMap`.
pub(crate) struct ConnectionId(pub(crate) String);

/// The ACP extension.
pub(crate) struct Acp;

impl Acp {
    pub(crate) const ID: ExtensionId = ExtensionId::new("acp");
}

/// The ACP extension for a composition root's list (design D14): installed
/// directly after the in-place `plugins` extension, ahead of the root's other
/// extensions. A runtime built without it answers method-not-found for the two
/// recovery methods and reports no `elicitation_recovery`.
pub fn factory() -> ExtensionFactory {
    Box::new(|_| Arc::new(Acp) as Arc<dyn Extension>)
}

macro_rules! recovery_notification {
    ($ty:ident, $name:expr) => {
        pub(crate) struct $ty;

        impl querymt_agent_kernel::extension::Notification for $ty {
            const NAME: &'static str = $name;
            type Payload = serde_json::Value;
        }
    };
}

recovery_notification!(
    RecoveryAuthority,
    crate::elicitation_recovery::ELICITATION_RECOVERY_AUTHORITY_NOTIFICATION
);
recovery_notification!(
    RecoveryValidationFailed,
    crate::elicitation_recovery::ELICITATION_RECOVERY_VALIDATION_FAILED_NOTIFICATION
);
recovery_notification!(
    RecoveryCompleted,
    crate::elicitation_recovery::ELICITATION_RECOVERY_COMPLETED_NOTIFICATION
);

pub(crate) struct ListPendingElicitations;

impl Method for ListPendingElicitations {
    const NAME: &'static str = ELICITATION_RECOVERY_LIST_PENDING_METHOD;
    type Params = serde_json::Value;
    type Reply = serde_json::Value;
}

pub(crate) struct AttachPendingElicitation;

impl Method for AttachPendingElicitation {
    const NAME: &'static str = ELICITATION_RECOVERY_ATTACH_METHOD;
    type Params = serde_json::Value;
    type Reply = serde_json::Value;
}

/// The connection state of the call, or the denial of a caller without it.
fn connection(extras: &TypeMap) -> Result<(&str, &ElicitationRecoveryRegistry), Error> {
    match (
        extras.get::<ConnectionId>(),
        extras.get::<ElicitationRecoveryRegistry>(),
    ) {
        (Some(id), Some(registry)) => Ok((id.0.as_str(), registry)),
        _ => Err(elicitation_recovery_denied(
            ElicitationRecoveryDenialReason::InsecureTransport,
        )),
    }
}

fn invalid(error: &serde_json::Error) -> Error {
    Error::invalid_params().data(serde_json::json!({"error": error.to_string()}))
}

async fn serve_list_pending(
    _: &Acp,
    cx: CallCx<'_>,
    params: serde_json::Value,
) -> Result<serde_json::Value, Error> {
    let (connection_id, registry) = connection(cx.extras())?;
    let request: ListPendingElicitationSessionsRequest =
        serde_json::from_value(params).map_err(|error| invalid(&error))?;
    registry
        .list_pending_sessions(connection_id, &request, cx.runtime())
        .await
        .and_then(|response| serde_json::to_value(response).map_err(Error::into_internal_error))
}

async fn serve_attach_pending(
    _: &Acp,
    cx: CallCx<'_>,
    params: serde_json::Value,
) -> Result<serde_json::Value, Error> {
    let (connection_id, registry) = connection(cx.extras())?;
    let request: AttachPendingElicitationSessionRequest =
        serde_json::from_value(params).map_err(|error| invalid(&error))?;
    let response = registry
        .authorize_attach(connection_id, &request, cx.runtime())
        .await?;
    serde_json::to_value(response).map_err(Error::into_internal_error)
}

impl Extension for Acp {
    fn id(&self) -> ExtensionId {
        Self::ID
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        // Listed by `get_capabilities` with the other methods; a call without
        // a client connection is denied by the handlers.
        b.method::<ListPendingElicitations, _, _>(&self, serve_list_pending)
            .when(|_| true);
        b.method::<AttachPendingElicitation, _, _>(&self, serve_attach_pending)
            .when(|_| true);
        let _ = b.notification::<RecoveryAuthority>();
        let _ = b.notification::<RecoveryValidationFailed>();
        let _ = b.notification::<RecoveryCompleted>();
        btw::install(b, &self);
        b.report(|parts, _| {
            parts.elicitation_recovery =
                Some(crate::elicitation_recovery::ElicitationRecoveryCapability::default());
        });
        Ok(())
    }
}
