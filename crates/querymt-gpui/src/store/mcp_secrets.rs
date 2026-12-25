//! Secrets of saved MCP servers, kept in the OS credential store (design D9 of
//! `attach-session-mcp-servers`).
//!
//! One entry per saved server: service `querymt-gpui`, account
//! `mcp-server/<id>`, holding one JSON object (`{ url, args, env, headers }`).
//! `state.json` never sees those values; it holds only names and the URL host.
//!
//! The calls here block on the platform store (a Keychain prompt, the Secret
//! Service over D-Bus), so the store runs them on the background executor and
//! reads the in-memory cache on the UI thread. A value read or written once is
//! cached for the rest of the run, so the Keychain is asked once per server.
//!
//! The browser build has no credential store: every call fails with a message,
//! and the MCP items are not offered there.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

/// Keyring service of this app (the name of its config directory). The agent's
/// own secrets use `querymt`.
#[cfg(not(target_family = "wasm"))]
pub(crate) const SERVICE: &str = "querymt-gpui";

/// Keyring account of a saved server.
pub(crate) fn account(id: &str) -> String {
    format!("mcp-server/{id}")
}

/// What a saved server keeps out of `state.json`. `Debug` shows names only.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct McpSecret {
    /// Full URL of an HTTP server; empty for a stdio server.
    #[serde(default)]
    pub url: String,
    /// Arguments of a stdio server, in order.
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

impl std::fmt::Debug for McpSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpSecret")
            .field("url", &"[redacted]")
            .field("args", &self.args.len())
            .field("env", &self.env.keys().collect::<Vec<_>>())
            .field("headers", &self.headers.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// Why a server's secrets could not be had.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SecretError {
    /// The store has no entry for the server. (Only the native backends
    /// report it; the browser has no store at all.)
    #[cfg_attr(
        target_family = "wasm",
        allow(dead_code, reason = "not used by the web build")
    )]
    Missing,
    /// The store could not be used, or the entry is not readable.
    Unavailable(String),
}

impl std::fmt::Display for SecretError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing => f.write_str("no stored secrets"),
            Self::Unavailable(reason) => f.write_str(reason),
        }
    }
}

/// The credential store behind a read cache. Cheap to clone: clones share the
/// cache, so a background task fills what the UI thread then reads.
#[derive(Clone, Default)]
pub(crate) struct McpSecrets {
    cache: Arc<Mutex<HashMap<String, McpSecret>>>,
}

impl McpSecrets {
    /// The cached secrets of `id`, without touching the credential store.
    pub(crate) fn cached(&self, id: &str) -> Option<McpSecret> {
        self.cache.lock().ok()?.get(id).cloned()
    }

    /// The secrets of `id`: the cache, else the credential store. Blocking.
    pub(crate) fn read(&self, id: &str) -> Result<McpSecret, SecretError> {
        if let Some(secret) = self.cached(id) {
            return Ok(secret);
        }
        let text = backend::get(&account(id))?;
        let secret: McpSecret = serde_json::from_str(&text)
            .map_err(|_| SecretError::Unavailable("The stored entry is not readable.".into()))?;
        // A write that finished while this read was waiting on the store is
        // newer: keep it rather than the value read here.
        match self.cache.lock() {
            Ok(mut cache) => Ok(cache.entry(id.to_owned()).or_insert(secret).clone()),
            Err(_) => Ok(secret),
        }
    }

    /// Store the secrets of `id`; nothing is cached when the store refuses.
    /// Blocking.
    pub(crate) fn write(&self, id: &str, secret: &McpSecret) -> Result<(), String> {
        let text = serde_json::to_string(secret).map_err(|e| e.to_string())?;
        backend::set(&account(id), &text)?;
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(id.to_owned(), secret.clone());
        }
        Ok(())
    }

    /// Delete the entry of `id`; an entry that is already gone is fine.
    /// Blocking.
    pub(crate) fn remove(&self, id: &str) -> Result<(), String> {
        backend::delete(&account(id))?;
        if let Ok(mut cache) = self.cache.lock() {
            cache.remove(id);
        }
        Ok(())
    }
}

#[cfg(not(target_family = "wasm"))]
mod backend {
    use super::SecretError;
    use keyring_core::{Entry, Error};
    use querymt_keyring_store::map_keyring_error;

    /// Install the platform store once, unless one is already the default (a
    /// test installs the mock; the app installs the native store here).
    fn ready() -> Result<(), String> {
        if keyring_core::get_default_store().is_some() {
            return Ok(());
        }
        // A test that forgot to install a mock must not reach the user's
        // real credential store.
        if cfg!(test) {
            return Err("no credential store in tests".into());
        }
        querymt_keyring_store::init_native_store().map_err(|e| e.to_string())
    }

    fn entry(account: &str) -> Result<Entry, String> {
        ready()?;
        Entry::new(super::SERVICE, account).map_err(|e| map_keyring_error(e).to_string())
    }

    pub(super) fn get(account: &str) -> Result<String, SecretError> {
        let entry = entry(account).map_err(SecretError::Unavailable)?;
        match entry.get_password() {
            Ok(text) => Ok(text),
            Err(Error::NoEntry) => Err(SecretError::Missing),
            Err(other) => Err(SecretError::Unavailable(
                map_keyring_error(other).to_string(),
            )),
        }
    }

    pub(super) fn set(account: &str, text: &str) -> Result<(), String> {
        entry(account)?
            .set_password(text)
            .map_err(|e| map_keyring_error(e).to_string())
    }

    pub(super) fn delete(account: &str) -> Result<(), String> {
        match entry(account)?.delete_credential() {
            Ok(()) | Err(Error::NoEntry) => Ok(()),
            Err(other) => Err(map_keyring_error(other).to_string()),
        }
    }
}

#[cfg(target_family = "wasm")]
mod backend {
    use super::SecretError;

    const UNAVAILABLE: &str = "The credential store is not available in the browser.";

    pub(super) fn get(_: &str) -> Result<String, SecretError> {
        Err(SecretError::Unavailable(UNAVAILABLE.into()))
    }

    pub(super) fn set(_: &str, _: &str) -> Result<(), String> {
        Err(UNAVAILABLE.into())
    }

    pub(super) fn delete(_: &str) -> Result<(), String> {
        Err(UNAVAILABLE.into())
    }
}

/// Test support: the mock credential store as the process default. Tests run
/// one process each under nextest, so the default is theirs alone.
#[cfg(all(test, not(target_family = "wasm")))]
pub(crate) mod testing {
    use std::collections::HashMap;
    use std::sync::Arc;

    use keyring_core::api::CredentialStoreApi;
    use keyring_core::{Entry, Error};

    /// Install an empty mock store.
    pub(crate) fn install_mock() {
        keyring_core::set_default_store(keyring_core::mock::Store::new().expect("mock store"));
    }

    /// A store that refuses every entry, like a locked keychain.
    #[derive(Debug)]
    struct Locked;

    impl CredentialStoreApi for Locked {
        fn vendor(&self) -> String {
            "Locked test store".into()
        }
        fn id(&self) -> String {
            "locked".into()
        }
        fn build(
            &self,
            _service: &str,
            _user: &str,
            _mods: Option<&HashMap<&str, &str>>,
        ) -> keyring_core::Result<Entry> {
            Err(Error::NoStorageAccess("the store is locked".into()))
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    /// A store that panics on every entry.
    #[derive(Debug)]
    struct Panicking;

    impl CredentialStoreApi for Panicking {
        fn vendor(&self) -> String {
            "Panicking test store".into()
        }
        fn id(&self) -> String {
            "panicking".into()
        }
        fn build(
            &self,
            _service: &str,
            _user: &str,
            _mods: Option<&HashMap<&str, &str>>,
        ) -> keyring_core::Result<Entry> {
            panic!("the store panics")
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    /// Replace the default with a store that panics on every call.
    pub(crate) fn install_panicking() {
        keyring_core::set_default_store(Arc::new(Panicking));
    }

    /// Replace the default with a store that fails every call.
    pub(crate) fn install_locked() {
        keyring_core::set_default_store(Arc::new(Locked));
    }

    /// The stored text of `account`, as another process would read it.
    pub(crate) fn stored(account: &str) -> Option<String> {
        Entry::new(super::SERVICE, account)
            .ok()?
            .get_password()
            .ok()
    }
}
