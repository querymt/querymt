//! `gpui-restructure`: dev-only tooling for the `restructure-gpui-large-modules`
//! OpenSpec change (design D2). Not shipped and not a workspace member.

mod check;
mod extract;
mod fixup;
mod index;
mod mover;
mod plan;
mod regroup;
mod report;
mod scipdata;
mod skeleton;
mod srcmetrics;
mod uses;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "gpui-restructure", about = "Restructure tooling for crates/querymt-gpui")]
struct Cli {
    /// Repository root (default: the git top-level of the current directory).
    #[arg(long, global = true)]
    root: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run `rust-analyzer scip` over the crate and store the index under
    /// `target/gpui-restructure/`.
    Index {
        /// Target triple to index (sets `cargo.target`); host when omitted.
        #[arg(long)]
        target: Option<String>,
    },
    /// Save the `use` item line ranges of the current sources next to an index
    /// that was built from them (`index` does this itself).
    Uses {
        /// The index file the sources were indexed into.
        index: PathBuf,
    },
    /// Apply a move plan: cut the items into their modules, fix visibility
    /// errors with rust-analyzer's assist (host and wasm), drop unused imports
    /// and format. Uses the newest host and wasm indexes of the sources.
    Move {
        #[arg(long)]
        plan: PathBuf,
        /// Only check and fix the host target.
        #[arg(long)]
        host_only: bool,
    },
    /// SCIP equivalence check of a move (design D3). Exits non-zero on any
    /// difference. Run once per target (host, wasm).
    Check {
        #[arg(long)]
        before: PathBuf,
        #[arg(long)]
        after: PathBuf,
        #[arg(long)]
        plan: PathBuf,
    },
    /// Move fields of a struct into sub-structs (design D8): prefix every
    /// field access that the newest host and wasm indexes resolve to a moved
    /// field with its group, then rewrite the struct definitions.
    Regroup {
        /// TOML file: the owner struct, its file and the groups.
        #[arg(long)]
        groups: PathBuf,
    },
    /// Replace the accesses of fields outside `--skip` (default `src/store`) by
    /// getter calls (design D9): `--map prefs=prefs --map launch=launch_state`,
    /// then swap the getter for its `_mut` variant where the compiler needs it.
    Accessors {
        /// Descriptor of the owner struct, e.g. `store/AgentsStore#`.
        #[arg(long)]
        owner: String,
        /// `field=getter` (the getter without parentheses), repeatable.
        #[arg(long = "map")]
        map: Vec<String>,
        #[arg(long, default_value = "src/store")]
        skip: String,
    },
    /// Turn the inline `mod tests { .. }` of each file into a child file
    /// (`src/store/requests.rs` -> `src/store/requests/tests.rs`).
    ExtractTests {
        /// Files, relative to the repository root.
        files: Vec<PathBuf>,
        /// The inline module to extract (repeat for several); `tests` by default.
        #[arg(long = "module", default_value = "tests")]
        modules: Vec<String>,
    },
    /// List the items of an inline module with their byte ranges (attributes and
    /// doc comments included), one `name<TAB>start<TAB>end` line each.
    ListItems {
        /// File, relative to the repository root.
        file: PathBuf,
        /// The inline module.
        module: String,
    },
    /// Print clusters, external field reads, long functions and file sizes.
    Report {
        /// Host index (default: the newest host index).
        #[arg(long)]
        host: Option<PathBuf>,
        /// Also read this index (default: the newest wasm index, when there is one).
        #[arg(long)]
        wasm: Option<PathBuf>,
        /// Functions longer than this many lines are listed.
        #[arg(long, default_value_t = 250)]
        long: usize,
        /// Only list field touches of functions in files under this path.
        #[arg(long, default_value = "src/store")]
        touches: String,
        /// Write a draft move plan for `src/store.rs` to this file instead of the
        /// report (design D3/D5), from the host and wasm indexes.
        #[arg(long)]
        plan_skeleton: Option<PathBuf>,
        /// Number of files in the size table.
        #[arg(long, default_value_t = 12)]
        top_files: usize,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let root = match cli.root {
        Some(root) => root,
        None => index::git_toplevel()?,
    };
    match cli.command {
        Command::Index { target } => {
            let out = index::run(&root, target.as_deref())?;
            println!("{}", out.display());
        }
        Command::Move { plan, host_only } => {
            let plan = plan::Plan::load(&plan)?;
            let host = index::load(&index::latest(&root, None)?)?;
            let wasm = if host_only { None } else { Some(index::load(&index::latest(&root, Some(index::WASM_TARGET))?)?) };
            let mut indexes = vec![&host];
            indexes.extend(wasm.iter());
            let version = index::tool_version(&host)?;
            if version != plan.rust_analyzer {
                anyhow::bail!("the index is from rust-analyzer {version} but the plan records {}", plan.rust_analyzer);
            }
            let env = fixup::Env {
                cwd: root.clone(),
                crate_dir: root.join(index::CRATE_DIR),
                cargo_args: vec!["-p".into(), "querymt-gpui".into()],
            };
            let mut targets: Vec<Option<&str>> = vec![None];
            if !host_only {
                targets.push(Some(index::WASM_TARGET));
            }
            for file in mover::run_move(&env, &plan, &indexes, &targets)? {
                println!("{}", file.display());
            }
        }
        Command::Check { before, after, plan } => {
            let plan = plan::Plan::load(&plan)?;
            let (bi, ai) = (index::load(&before)?, index::load(&after)?);
            let (bu, au) = (uses::read_sidecar(&before)?, uses::read_sidecar(&after)?);
            let problems = check::check(
                &check::Side { index: &bi, uses: &bu },
                &check::Side { index: &ai, uses: &au },
                &plan,
            )?;
            if problems.is_empty() {
                println!("equivalent: {} -> {}", before.display(), after.display());
            } else {
                for p in &problems {
                    eprintln!("{p}");
                }
                anyhow::bail!("{} differences", problems.len());
            }
        }
        Command::Regroup { groups } => {
            let groups = regroup::Groups::load(&groups)?;
            let crate_dir = root.join(index::CRATE_DIR);
            let host = index::load(&index::latest(&root, None)?)?;
            let wasm = index::load(&index::latest(&root, Some(index::WASM_TARGET))?)?;
            let (edits, left) = regroup::reference_edits(&crate_dir, &groups, &[&host, &wasm])?;
            let mut count = 0;
            for (file, inserts) in &edits {
                let path = crate_dir.join(file);
                let text = std::fs::read_to_string(&path)?;
                std::fs::write(&path, regroup::apply_replacements(&text, inserts))?;
                count += inserts.len();
            }
            let path = crate_dir.join(&groups.file);
            let text = std::fs::read_to_string(&path)?;
            std::fs::write(&path, regroup::rewrite_struct(&text, &groups)?)?;
            println!("{count} accesses prefixed in {} files", edits.len());
            println!("{} occurrences left for the compiler:", left.len());
            for l in &left {
                println!("  {l}");
            }
        }
        Command::Accessors { owner, map, skip } => {
            let crate_dir = root.join(index::CRATE_DIR);
            let pairs: Vec<(String, String)> = map
                .iter()
                .map(|m| {
                    let (f, g) = m.split_once('=').ok_or_else(|| anyhow::anyhow!("--map wants field=getter"))?;
                    Ok((f.to_string(), format!("{g}()")))
                })
                .collect::<Result<_>>()?;
            let host = index::load(&index::latest(&root, None)?)?;
            let wasm = index::load(&index::latest(&root, Some(index::WASM_TARGET))?)?;
            let (edits, left) = regroup::accessor_edits(&crate_dir, &owner, &pairs, &skip, &[&host, &wasm])?;
            let mut count = 0;
            for (file, replacements) in &edits {
                let path = crate_dir.join(file);
                let text = std::fs::read_to_string(&path)?;
                std::fs::write(&path, regroup::apply_replacements(&text, replacements))?;
                count += replacements.len();
            }
            println!("{count} accesses replaced in {} files", edits.len());
            for l in &left {
                println!("  left: {l}");
            }
            let getters: Vec<&str> = pairs.iter().map(|(_, g)| g.trim_end_matches("()")).collect();
            let swaps = regroup::fix_mutable(&root, &getters, 10)?;
            println!("{swaps} getters swapped for their _mut variant");
        }
        Command::ExtractTests { files, modules } => {
            for file in files {
                let path = root.join(&file);
                for name in &modules {
                    let source = std::fs::read_to_string(&path)?;
                    let (child, text, rewritten) = extract::extract(&path, &source, name)?;
                    std::fs::create_dir_all(child.parent().unwrap())?;
                    std::fs::write(&child, text)?;
                    std::fs::write(&path, rewritten)?;
                    println!("{}", child.strip_prefix(&root)?.display());
                }
            }
        }
        Command::ListItems { file, module } => {
            let source = std::fs::read_to_string(root.join(&file))?;
            for (name, start, end) in extract::list_items(&source, &module)? {
                println!("{name}\t{start}\t{end}");
            }
        }
        Command::Uses { index } => {
            let path = uses::write_sidecar(&root.join(index::CRATE_DIR), &index)?;
            println!("{}", path.display());
        }
        Command::Report { host, wasm, long, touches, plan_skeleton, top_files } => {
            let host = match host {
                Some(p) => p,
                None => index::latest(&root, None)?,
            };
            let idx = index::load(&host)?;
            let wasm = match wasm {
                Some(p) => Some(p),
                None => index::latest(&root, Some(index::WASM_TARGET)).ok(),
            };
            let wasm_idx = wasm.map(|p| index::load(&p)).transpose()?;
            let extra: Vec<&scip::types::Index> = wasm_idx.iter().collect();
            if let Some(out) = plan_skeleton {
                let mut all = vec![&idx];
                all.extend(extra.iter().copied());
                let plan = skeleton::store_skeleton(&all, &index::tool_version(&idx)?);
                std::fs::write(&out, plan.to_toml()?)?;
                println!("{}", out.display());
                return Ok(());
            }
            let src = root.join(index::CRATE_DIR).join("src");
            let files = srcmetrics::count_tree(&src)?;
            print!("{}", report::render(&idx, &extra, &files, long, &touches, top_files));
        }
    }
    Ok(())
}
