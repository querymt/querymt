use std::{env, path::PathBuf, process::Command};

pub fn emit_cli_version(version: &str) {
    println!("cargo:rerun-if-env-changed=QMT_GIT_SHA");
    let revision = env::var("QMT_GIT_SHA")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .or_else(git_revision);
    let revision = revision.as_deref().unwrap_or("unknown");
    println!("cargo:rustc-env=QMT_CLI_VERSION={version} ({revision})");
}

fn git_revision() -> Option<String> {
    // Use Git's paths so changes to HEAD are tracked in linked worktrees too.
    for name in ["HEAD", "refs/heads", "packed-refs"] {
        if let Some(path) = git_output(&["rev-parse", "--git-path", name]).map(PathBuf::from)
            && path.exists()
        {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
    git_output(&["rev-parse", "--short=7", "HEAD"])
}

fn git_output(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8(output.stdout).ok()?;
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}
