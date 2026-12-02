use std::process::Command;

#[path = "build_support/version.rs"]
mod version;

fn main() {
    println!("cargo:rerun-if-env-changed=QMT_VERSION");

    let release_version = std::env::var("QMT_VERSION").ok();
    let release_version = release_version
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let build_version = release_version.map_or_else(git_describe_or_pkg_version, str::to_owned);
    let normalized = build_version.strip_prefix('v').unwrap_or(&build_version);
    println!("cargo:rustc-env=QMT_BUILD_VERSION={normalized}");

    let cli_version = release_version.unwrap_or(env!("CARGO_PKG_VERSION"));
    version::emit_cli_version(cli_version.strip_prefix('v').unwrap_or(cli_version));
}

fn git_describe_or_pkg_version() -> String {
    Command::new("git")
        .args(["describe", "--tags", "--always", "--dirty"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_string())
        })
}
