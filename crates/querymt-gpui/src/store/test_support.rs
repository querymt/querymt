//! Helpers shared by the tests of several store modules.

use super::*;

/// The next request the store sent, as JSON.
pub(super) fn next_request(requests: &async_channel::Receiver<String>) -> Value {
    serde_json::from_str(&requests.try_recv().expect("a request")).unwrap()
}
