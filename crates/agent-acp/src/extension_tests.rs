//! Tests of the ACP extension (`acp/extension.rs`). The recovery test moved
//! here from `agent/handle/ext_methods.rs` in task 9.2 (deviations.md DEV-185).

use querymt_agent_runtime::acp::protocol::Error;
use querymt_agent_runtime::test_utils::{TestAgent, call};

/// Covers agent-extensions / Recovery method called outside a client
/// connection: through the Rust API, without connection state, the two
/// methods answer the denial of a connection without recovery support and
/// not method-not-found.
#[tokio::test]
async fn recovery_method_called_outside_a_client_connection() {
    use crate::elicitation_recovery::{
        ELICITATION_RECOVERY_ATTACH_METHOD, ELICITATION_RECOVERY_DENIED_CODE,
        ELICITATION_RECOVERY_LIST_PENDING_METHOD, ElicitationRecoveryDenialReason,
        elicitation_recovery_denied,
    };
    let agent = TestAgent::new()
        .await
        .with_extensions(vec![crate::extension::factory()]);
    let denied = elicitation_recovery_denied(ElicitationRecoveryDenialReason::InsecureTransport);
    for method in [
        ELICITATION_RECOVERY_LIST_PENDING_METHOD,
        ELICITATION_RECOVERY_ATTACH_METHOD,
    ] {
        let error = call(&agent, method).await.expect_err(method);
        assert_eq!(
            i32::from(error.code),
            ELICITATION_RECOVERY_DENIED_CODE,
            "{method}"
        );
        assert_ne!(error.code, Error::method_not_found().code, "{method}");
        assert_eq!(error.data, denied.data, "{method}");
    }
}
