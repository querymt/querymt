//! `index`: drive `rust-analyzer scip` and record which analyzer built the
//! index (design D2, D3).

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use scip::types::Index;

/// The crate that is indexed, relative to the repository root.
pub const CRATE_DIR: &str = "crates/querymt-gpui";

/// The second index of every comparison (design D3).
pub const WASM_TARGET: &str = "wasm32-unknown-unknown";

/// Where indexes are written, relative to the repository root. The root
/// `.gitignore` covers `/target`.
pub const INDEX_DIR: &str = "target/gpui-restructure";

pub fn git_toplevel() -> Result<PathBuf> {
    let out = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .context("running git")?;
    if !out.status.success() {
        bail!("not inside a git checkout; pass --root");
    }
    Ok(PathBuf::from(String::from_utf8(out.stdout)?.trim()))
}

fn git_rev(root: &Path) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .context("running git")?;
    if !out.status.success() {
        bail!("git rev-parse failed");
    }
    let mut rev = String::from_utf8(out.stdout)?.trim().to_string();
    let dirty = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["status", "--porcelain", "--untracked-files=no", "--", CRATE_DIR])
        .output()
        .context("running git status")?;
    if !dirty.stdout.is_empty() {
        rev.push_str("-dirty");
    }
    Ok(rev)
}

/// File name of the index for `rev` and `target` (`host` when `None`).
pub fn index_name(rev: &str, target: Option<&str>) -> String {
    format!("{rev}-{}.scip", target.unwrap_or("host"))
}

/// JSON for `rust-analyzer scip --config-path` that pins `cargo.target`.
pub fn target_config(target: &str) -> serde_json::Value {
    serde_json::json!({ "cargo": { "target": target } })
}

/// Where `run` writes the index of the current checkout for `target`.
pub fn path_for(root: &Path, target: Option<&str>) -> Result<PathBuf> {
    Ok(root.join(INDEX_DIR).join(index_name(&git_rev(root)?, target)))
}

/// The most recently written index for `target`, whatever revision it was
/// built at; what `report` reads when no file is named.
pub fn latest(root: &Path, target: Option<&str>) -> Result<PathBuf> {
    let dir = root.join(INDEX_DIR);
    let suffix = format!("-{}.scip", target.unwrap_or("host"));
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in std::fs::read_dir(&dir).with_context(|| format!("no indexes yet in {}; run `index`", dir.display()))? {
        let entry = entry?;
        if !entry.file_name().to_string_lossy().ends_with(&suffix) {
            continue;
        }
        let modified = entry.metadata()?.modified()?;
        if best.as_ref().is_none_or(|(t, _)| modified > *t) {
            best = Some((modified, entry.path()));
        }
    }
    best.map(|(_, p)| p).with_context(|| format!("no {suffix} index in {}; run `index`", dir.display()))
}

/// Build an index and return the path it was written to.
pub fn run(root: &Path, target: Option<&str>) -> Result<PathBuf> {
    let dir = root.join(INDEX_DIR);
    std::fs::create_dir_all(&dir)?;
    let out = path_for(root, target)?;
    let config = match target {
        Some(target) => {
            let config = dir.join(format!("config-{target}.json"));
            std::fs::write(&config, serde_json::to_vec_pretty(&target_config(target))?)?;
            Some(config)
        }
        None => None,
    };
    eprintln!("indexing {CRATE_DIR} ({}) ...", target.unwrap_or("host"));
    generate(root, CRATE_DIR, &out, config.as_deref())?;
    crate::uses::write_sidecar(&root.join(CRATE_DIR), &out)?;
    let loaded = load(&out)?;
    eprintln!("rust-analyzer {}", tool_version(&loaded)?);
    Ok(out)
}

/// Run `rust-analyzer scip <project>` in `cwd`, writing `out`.
pub fn generate(cwd: &Path, project: &str, out: &Path, config: Option<&Path>) -> Result<()> {
    let mut cmd = Command::new("rust-analyzer");
    cmd.arg("scip").arg(project).arg("--output").arg(out);
    if let Some(config) = config {
        cmd.arg("--config-path").arg(config);
    }
    cmd.current_dir(cwd);
    let status = cmd.status().context("running rust-analyzer (is the component installed?)")?;
    if !status.success() {
        bail!("rust-analyzer scip failed: {status}");
    }
    Ok(())
}

pub fn load(path: &Path) -> Result<Index> {
    use protobuf::Message;
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    Index::parse_from_bytes(&bytes).with_context(|| format!("parsing {}", path.display()))
}

/// The analyzer version recorded in the SCIP `tool_info`.
pub fn tool_version(index: &Index) -> Result<String> {
    let info = index
        .metadata
        .as_ref()
        .and_then(|m| m.tool_info.as_ref())
        .context("index has no tool_info")?;
    Ok(info.version.clone())
}
