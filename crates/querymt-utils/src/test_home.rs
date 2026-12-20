//! Test support: keeps a test process away from the user's QueryMT state.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static HOME: OnceLock<PathBuf> = OnceLock::new();

/// Gives this process a scratch home, once, and returns it. Every later
/// lookup of the user's state resolves into it: `HOME`, the XDG base
/// directories, `QMT_HOME` and `QMT_CONFIG_DIR` name directories under it, the
/// D-Bus addresses name sockets that do not exist, `QMT_SESSIONS_DB`,
/// `QMT_PROVIDER_CONFIG` and `QMT_PROVIDER_CACHE_DIR` are removed, and every
/// [`SecretStore`] of the process uses an in-memory credential store. `QMT_*`
/// paths under the temp directory (a test's own) are kept. So `~/.qmt`
/// (sessions, models.dev cache, profiles, commands, skills, mesh identity),
/// `~/.config`, `~/.cache`, `~/.agents`, `~/.claude` and the keyring are never
/// the user's.
///
/// The home is `<temp dir>/querymt-test-home-<user>`, which test processes
/// share, and is exported as `QMT_TEST_HOME`. When `QMT_TEST_HOME` is already
/// set, the environment was prepared by nextest's wrapper
/// (`scripts/with-test-home.sh`, a home per test) or by a parent test that
/// chose its child's environment, and is left as it is.
///
/// Test crates run it before `main`, so every test of the binary has it
/// under nextest and `cargo test` alike:
///
/// ```ignore
/// #[cfg(test)]
/// #[ctor::ctor(unsafe)]
/// fn isolate_test_home() {
///     querymt_utils::test_home::isolate();
/// }
/// ```
///
/// The kernel's test fixtures call it too, for crates without one. Elsewhere,
/// call it before the test starts threads of its own.
///
/// [`SecretStore`]: crate::secret_store::SecretStore
pub fn isolate() -> &'static Path {
    HOME.get_or_init(|| {
        // Set by the nextest wrapper, or inherited from a test process that
        // isolated itself and chose its child's environment: already isolated.
        if let Some(home) = std::env::var_os("QMT_TEST_HOME").filter(|value| !value.is_empty()) {
            crate::secret_store::use_in_memory_store();
            return PathBuf::from(home);
        }
        let temp = std::env::temp_dir();
        let user = std::env::var("USER").unwrap_or_else(|_| "user".into());
        let home = temp.join(format!("querymt-test-home-{user}"));
        let runtime = home.join(".run");
        std::fs::create_dir_all(&runtime).expect("create the scratch test home");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700));
        }
        // A path a test chose (under the temp directory) stays; any other one
        // may be the user's.
        let test_owned = |name: &str| {
            std::env::var_os(name)
                .is_some_and(|value| !value.is_empty() && Path::new(&value).starts_with(&temp))
        };
        let previous_home = std::env::var_os("HOME");
        let mut set: Vec<(&str, OsString)> = Vec::new();
        // Cargo and rustup keep using the installed toolchain and dependency cache.
        for (name, dir) in [("CARGO_HOME", ".cargo"), ("RUSTUP_HOME", ".rustup")] {
            if std::env::var_os(name).is_none()
                && let Some(previous) = &previous_home
            {
                set.push((name, Path::new(previous).join(dir).into()));
            }
        }
        set.extend([
            ("QMT_TEST_HOME", home.clone().into()),
            ("HOME", home.clone().into()),
            ("XDG_CONFIG_HOME", home.join(".config").into()),
            ("XDG_DATA_HOME", home.join(".local/share").into()),
            ("XDG_STATE_HOME", home.join(".local/state").into()),
            ("XDG_CACHE_HOME", home.join(".cache").into()),
            ("XDG_RUNTIME_DIR", runtime.clone().into()),
            (
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}", runtime.join("bus").display()).into(),
            ),
            (
                "DBUS_SYSTEM_BUS_ADDRESS",
                format!("unix:path={}", runtime.join("system_bus_socket").display()).into(),
            ),
        ]);
        for name in ["QMT_HOME", "QMT_CONFIG_DIR"] {
            if !test_owned(name) {
                set.push((name, home.join(".qmt").into()));
            }
        }
        let remove: Vec<&str> = [
            "QMT_SESSIONS_DB",
            "QMT_PROVIDER_CONFIG",
            "QMT_PROVIDER_CACHE_DIR",
        ]
        .into_iter()
        .filter(|name| !test_owned(name))
        .collect();
        // SAFETY: test processes only, once per process; callers run it before
        // their test starts threads, and std's environment lock orders it with
        // the `std::env` reads of other test threads.
        unsafe {
            for (name, value) in set {
                std::env::set_var(name, value);
            }
            for name in remove {
                std::env::remove_var(name);
            }
        }
        crate::secret_store::use_in_memory_store();
        home
    })
}
