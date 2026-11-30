//! Native `keyring-core` credential store selection.
//!
//! [`init_native_store`] installs the platform credential store (Keychain on
//! macOS, Credential Manager on Windows, Secret Service / systemd credentials /
//! kernel keyutils on Linux) as the default for `keyring_core::Entry`.

use std::io;

#[cfg(target_os = "linux")]
mod linux;

/// Platform-aware store initialization.
///
/// Creates the appropriate native credential store and sets it as the
/// default for `keyring_core::Entry::new()`.
///
/// # Errors
///
/// Returns an error when the platform store cannot be created.
pub fn init_native_store() -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        let store = apple_native_keyring_store::keychain::Store::new()
            .map_err(|error| store_error("macOS Keychain", error))?;
        keyring_core::set_default_store(store);
    }

    #[cfg(target_os = "windows")]
    {
        let store = windows_native_keyring_store::Store::new()
            .map_err(|error| store_error("Windows Credential", error))?;
        keyring_core::set_default_store(store);
    }

    #[cfg(target_os = "linux")]
    linux::init()?;

    Ok(())
}

/// The error of a platform store that could not be created, with its cause.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn store_error(store: &str, error: keyring_core::Error) -> io::Error {
    let error = map_keyring_error(error);
    io::Error::new(
        error.kind(),
        format!("failed to create the {store} store: {error}"),
    )
}

/// Convert a keyring error into an `io::Error`, preserving the distinction
/// between "the OS refused access" (`PermissionDenied`) and other failures.
pub fn map_keyring_error(error: keyring_core::Error) -> io::Error {
    match error {
        keyring_core::Error::NoStorageAccess(_) => {
            io::Error::new(io::ErrorKind::PermissionDenied, error.to_string())
        }
        other => io::Error::other(other.to_string()),
    }
}
