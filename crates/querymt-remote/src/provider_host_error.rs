use querymt::error::{LLMError, LLMErrorPayload, ProviderErrorKind, ProviderFailure};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Structured host-side failure report sent back to the requesting peer.
///
/// [`Self::ProviderChat`] carries the original [`LLMErrorPayload`] by value so
/// the payload does not need an unnecessary JSON-to-string-to-JSON round trip.
/// Wire-codec failures remain transport errors and are classified separately;
/// they must not be mistaken for errors returned by the provider itself.
#[derive(Debug, Clone, Error, Serialize, Deserialize, PartialEq, Eq)]
pub enum RemoteProviderHostError {
    #[error("provider chat failed ({operation})")]
    ProviderChat {
        operation: String,
        /// Boxed so the error enum stays small on the hot path.
        payload: Box<LLMErrorPayload>,
    },

    #[error("provider host internal error: {0}")]
    Internal(String),
}

impl RemoteProviderHostError {
    /// Build a provider failure that preserves the original structured payload.
    pub fn provider_chat(operation: impl Into<String>, error: &LLMError) -> Self {
        Self::ProviderChat {
            operation: operation.into(),
            payload: Box::new(error.to_payload()),
        }
    }

    /// Build a provider failure for a condition with no originating [`LLMError`].
    pub fn provider_chat_message(operation: impl Into<String>, message: impl Into<String>) -> Self {
        Self::ProviderChat {
            operation: operation.into(),
            payload: Box::new(LLMError::InvalidRequest(message.into()).to_payload()),
        }
    }

    /// A recipe of the serving node that cannot be used: `code` is the failure's name
    /// (`recipe_unknown`, `recipe_variant_unknown`, `recipe_not_downloaded`,
    /// `recipe_not_supported`, `provider_not_trusted`, ...), `detail` what the failure says of
    /// it (the variants, the option, the missing bytes).
    ///
    /// It travels as an ordinary provider failure, whose `code` names it and whose
    /// `error_type` carries `detail` as JSON, so that a node that does not know recipes reads
    /// it as any other refusal of the request.
    pub fn recipe(
        code: impl Into<String>,
        message: impl Into<String>,
        detail: &serde_json::Value,
    ) -> Self {
        let failure = ProviderFailure::new(ProviderErrorKind::InvalidRequest, message)
            .with_code(Some(code.into()))
            .with_error_type(Some(detail.to_string()));
        Self::provider_chat("resolve_model", &LLMError::from(failure))
    }

    /// Recover the structured payload without any parsing step, so the original
    /// provider error can never be discarded or replaced by a serde complaint.
    pub fn to_payload(&self) -> LLMErrorPayload {
        match self {
            Self::ProviderChat { payload, .. } => payload.as_ref().clone(),
            Self::Internal(message) => LLMError::ProviderError(message.clone()).to_payload(),
        }
    }
}

/// A recipe failure of the serving node, read back from an error of a chat request.
#[derive(Debug, Clone, PartialEq)]
pub struct PeerRecipeFailure {
    pub code: String,
    pub message: String,
    /// What the failure says of the recipe; a JSON object.
    pub detail: serde_json::Value,
}

/// The recipe failure `error` carries, when it is one [`RemoteProviderHostError::recipe`]
/// made. A failure with another code, or without detail, is not one.
pub fn peer_recipe_failure(error: &LLMError) -> Option<PeerRecipeFailure> {
    const CODES: [&str; 6] = [
        "recipe_unknown",
        "recipe_variant_unknown",
        "recipe_not_downloaded",
        "recipe_not_supported",
        "recipe_provider_mismatch",
        "provider_not_trusted",
    ];
    let LLMError::ProviderResponseError(failure) = error else {
        return None;
    };
    let code = failure
        .code()
        .filter(|code| CODES.contains(code) || *code == "provider_unavailable")?;
    let detail = failure
        .error_type()
        .and_then(|detail| serde_json::from_str::<serde_json::Value>(detail).ok())
        .filter(serde_json::Value::is_object)?;
    Some(PeerRecipeFailure {
        code: code.to_owned(),
        message: failure.message().to_owned(),
        detail,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recipe_failure_keeps_its_code_message_and_detail_across_the_wire() {
        let detail = serde_json::json!({"recipe": "r", "variants": ["fast"]});
        let sent =
            RemoteProviderHostError::recipe("recipe_variant_unknown", "no variant `x`", &detail);
        let encoded = rmp_serde::to_vec_named(&sent).unwrap();
        let received: RemoteProviderHostError = rmp_serde::from_slice(&encoded).unwrap();
        let error = LLMError::from_payload(received.to_payload());
        let failure = peer_recipe_failure(&error).expect("a recipe failure");
        assert_eq!(failure.code, "recipe_variant_unknown");
        assert_eq!(failure.message, "no variant `x`");
        assert_eq!(failure.detail, detail);
    }

    #[test]
    fn other_provider_failures_are_not_recipe_failures() {
        let other = LLMError::from(
            ProviderFailure::new(ProviderErrorKind::InvalidRequest, "nope")
                .with_code(Some("mesh_access_denied".into())),
        );
        assert_eq!(peer_recipe_failure(&other), None);
    }

    #[test]
    fn provider_chat_preserves_original_payload_verbatim() {
        let original = LLMError::from(
            ProviderFailure::new(ProviderErrorKind::ServerOverloaded, "upstream exploded")
                .with_code(Some("server_is_overloaded".into()))
                .with_request_id(Some("req-42".into())),
        );
        let host_error = RemoteProviderHostError::provider_chat("chat_stream", &original);

        let recovered = LLMError::from_payload(host_error.to_payload());
        match recovered {
            LLMError::ProviderResponseError(failure) => {
                assert_eq!(failure.message(), "upstream exploded");
                assert_eq!(failure.kind(), ProviderErrorKind::ServerOverloaded);
                assert_eq!(failure.code(), Some("server_is_overloaded"));
                assert_eq!(failure.request_id(), Some("req-42"));
            }
            other => panic!("expected ProviderResponseError, got {other}"),
        }
    }

    #[test]
    fn provider_chat_message_is_not_reported_as_a_serde_failure() {
        let host_error = RemoteProviderHostError::provider_chat_message(
            "contract_check",
            "item-aware history requires contract version 1",
        );

        let recovered = LLMError::from_payload(host_error.to_payload());
        match recovered {
            LLMError::InvalidRequest(message) => {
                assert!(message.contains("item-aware history requires contract version 1"));
            }
            other => panic!("expected InvalidRequest, got {other}"),
        }
    }

    #[test]
    fn payload_survives_the_mesh_wire_round_trip() {
        let original = LLMError::ProviderError("boom".to_string());
        let host_error = RemoteProviderHostError::provider_chat("chat", &original);

        // Mirror kameo's handler-error codec exactly.
        let encoded = rmp_serde::to_vec_named(&host_error).expect("host error serializes");
        let decoded: RemoteProviderHostError =
            rmp_serde::decode::from_slice(&encoded).expect("host error deserializes");

        let recovered = LLMError::from_payload(decoded.to_payload());
        assert!(matches!(recovered, LLMError::ProviderError(message) if message == "boom"));
    }
}
