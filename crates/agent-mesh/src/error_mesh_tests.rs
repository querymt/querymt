//! The ACP answer for a mesh quota denial (task 6.6).

use agent_client_protocol::{Error as AcpError, ErrorCode};
use querymt_agent_runtime::AgentError;

#[test]
fn quota_denial_identifies_the_relevant_reset_time() {
    use querymt_remote::peer_access::quota::{LimitingQuota, QuotaError, QuotaScope};
    let scope = QuotaScope {
        provider_id: "fixture".into(),
        model_id: Some("model".into()),
    };
    let exhausted = QuotaError::Exhausted(vec![LimitingQuota {
        scope: scope.clone(),
        available_tokens: 9007199254740993,
        next_reset_at: Some(1_709_164_800),
    }]);
    let payload = exhausted.into_provider_error().to_payload();
    let wire = serde_json::to_vec(&payload).unwrap();
    let payload =
        querymt::error::LLMError::from_payload(serde_json::from_slice(&wire).unwrap()).to_payload();
    let acp = AcpError::from(AgentError::ProviderFailure {
        message: "provider dispatch refused".into(),
        provider: Some("fixture".into()),
        model: Some("model".into()),
        retryable: false,
        error: Box::new(payload),
    });
    assert_eq!(acp.code, ErrorCode::new(-32000));
    let data = acp.data.unwrap();
    assert_eq!(data["code"], "mesh_quota_exhausted");
    assert_eq!(
        data["limits"],
        serde_json::json!([{
            "scope": scope, "available_tokens": "9007199254740993", "next_reset_at": "2024-02-29T00:00:00Z",
        }])
    );
}
