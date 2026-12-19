//! The parameters and the reply of a method whose handler reads its own
//! parameters (deviations.md DEV-11).

use crate::acp::protocol::{ExtRequest, ExtResponse};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::value::RawValue;
use std::sync::Arc;

/// The parameters of a call, as text, and the session they name.
pub struct RawParams {
    raw: Box<RawValue>,
    session: Option<String>,
}

impl RawParams {
    /// The session the parameters name, empty when they name none.
    #[must_use]
    pub fn session_id(&self) -> &str {
        self.session.as_deref().unwrap_or("")
    }

    /// The call as the request the `handle_ext_*` functions parse.
    #[must_use]
    pub fn into_request(self, method: &'static str) -> ExtRequest {
        ExtRequest::new(method, Arc::from(self.raw))
    }
}

impl<'de> Deserialize<'de> for RawParams {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Box::<RawValue>::deserialize(deserializer)?;
        // What `acp/shared.rs` `querymt_session_id_from_request` read.
        let session = serde_json::from_str::<serde_json::Value>(raw.get())
            .ok()
            .and_then(|params| {
                params
                    .get("session_id")
                    .or_else(|| params.get("sessionId"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            });
        Ok(Self { raw, session })
    }
}

/// The text a handler answered.
pub struct RawReply(Arc<RawValue>);

impl Serialize for RawReply {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl From<ExtResponse> for RawReply {
    fn from(response: ExtResponse) -> Self {
        Self(response.0)
    }
}
