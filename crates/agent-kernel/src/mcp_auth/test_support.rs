//! Test fixtures of the MCP credential store (destination: task 9.5, the
//! testkit; deviations.md DEV-131 point 3).

use super::*;
use parking_lot::Mutex;
use rmcp::transport::StoredCredentials;
use std::collections::HashMap;

/// In-memory [`SecretBackend`] for tests (never touches the keyring).
#[derive(Default)]
pub struct MemoryBackend(pub Mutex<HashMap<String, String>>);

#[async_trait::async_trait]
impl SecretBackend for MemoryBackend {
    async fn get(&self, key: &str) -> std::io::Result<Option<String>> {
        Ok(self.0.lock().get(key).cloned())
    }
    async fn set(&self, key: &str, value: String) -> std::io::Result<()> {
        self.0.lock().insert(key.to_owned(), value);
        Ok(())
    }
    async fn delete(&self, key: &str) -> std::io::Result<()> {
        self.0.lock().remove(key);
        Ok(())
    }
}

pub fn creds(access: &str) -> StoredCredentials {
    let token: rmcp::transport::auth::OAuthTokenResponse = serde_json::from_value(
        serde_json::json!({"access_token": access, "token_type": "bearer",
                           "refresh_token": "refresh-secret"}),
    )
    .unwrap();
    StoredCredentials::new("client-1".into(), Some(token), vec![], Some(0))
}
