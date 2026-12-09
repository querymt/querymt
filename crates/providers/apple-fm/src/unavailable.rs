//! Stand-in for the Swift shim on platforms without it (not macOS/aarch64, or built
//! with `QMT_APPLE_FM_SKIP_SWIFT`). Always answers "unavailable".

use std::ffi::c_void;
use std::sync::Arc;

use crate::bridge::{EventCallback, RawHandle, Shim};

pub const UNAVAILABLE_MESSAGE: &str =
    "Apple Foundation Models need macOS 26 or later on Apple silicon.";

pub struct UnavailableShim;

/// Always succeeds; availability reports the missing platform.
pub fn load() -> Result<Arc<dyn Shim>, String> {
    Ok(Arc::new(UnavailableShim))
}

impl Shim for UnavailableShim {
    fn availability(&self, _request: &str) -> String {
        serde_json::json!({
            "state": "unavailable",
            "reason": "platform",
            "message": UNAVAILABLE_MESSAGE,
            "spotlight": false,
        })
        .to_string()
    }

    fn start(&self, _request: &[u8], ctx: *mut c_void, callback: EventCallback) -> RawHandle {
        let event = serde_json::json!({
            "type": "error",
            "kind": "unavailable",
            "message": UNAVAILABLE_MESSAGE,
        })
        .to_string();
        // SAFETY: `ctx` is the live context made by `bridge::start`; the JSON is valid
        // for the call.
        unsafe { callback(ctx, event.as_ptr(), event.len()) };
        0
    }

    fn cancel(&self, _handle: RawHandle) {}

    fn release(&self, _handle: RawHandle) {}
}
