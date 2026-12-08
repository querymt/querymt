//! `qmt recipes list | show | add | pull | remove`.

use std::future::Future;
use std::io::Write;
use std::time::{Duration, SystemTime};

use anyhow::{Result, anyhow, bail};
use querymt_recipes::files::{self, State};
use querymt_recipes::machine::{Fit, fit};
use serde_json::{Value, json};

use super::show::{details, details_json, human_bytes};
use super::step::{Action, StepIo, StepOutcome, run_step};
use super::{Env, Known, Origin, known_state, resolve_reference};

/// How long `list` waits for a stale catalog.
pub const LIST_REFRESH_WAIT: Duration = Duration::from_secs(5);

/// Refresh the stale catalogs, waiting at most `wait` for each. A failure is a note on `err`;
/// the local copy stays in use.
pub async fn refresh_stale(env: &Env, wait: Duration, err: &mut dyn Write) {
    let (endpoints, _) = env.catalogs.endpoints();
    let now = SystemTime::now();
    for endpoint in endpoints {
        if !env.catalogs.is_stale(&endpoint.name, now) {
            continue;
        }
        let fetch = env.catalogs.fetch_one(env.transport.as_ref(), &endpoint);
        let failure = match tokio::time::timeout(wait, fetch).await {
            Ok(Ok(_)) => continue,
            Ok(Err(cause)) => cause,
            Err(_) => format!("no answer within {} seconds", wait.as_secs()),
        };
        let _ = writeln!(
            err,
            "note: catalog `{}` could not be refreshed ({failure}); using the local copy",
            endpoint.name
        );
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ListArgs {
    pub all: bool,
    pub json: bool,
}

fn origin_name(origin: &Origin) -> String {
    match origin {
        Origin::Saved => "saved".to_string(),
        Origin::Catalog(name) => name.clone(),
        other => other.label(),
    }
}

fn origin_of(source: &querymt_recipes::store::Source) -> Origin {
    match source {
        querymt_recipes::store::Source::Saved => Origin::Saved,
        querymt_recipes::store::Source::Catalog(name) => Origin::Catalog(name.clone()),
    }
}

pub async fn list(
    env: &Env,
    args: ListArgs,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<()> {
    refresh_stale(env, LIST_REFRESH_WAIT, err).await;
    let (set, warnings) = env.recipe_set();
    for warning in warnings {
        let _ = writeln!(err, "warning: {warning}");
    }
    struct Row {
        id: String,
        title: String,
        file: String,
        size: Option<u64>,
        state: &'static str,
        fit: Fit,
        origin: String,
    }
    let mut rows = Vec::new();
    let mut hidden = 0usize;
    for found in set.entries() {
        let recipe = found.recipe;
        let fit = fit(recipe.requires.as_ref(), &env.machine);
        if matches!(fit, Fit::No(_)) && !args.all {
            hidden += 1;
            continue;
        }
        rows.push(Row {
            id: recipe.id.clone(),
            title: recipe.title.clone(),
            file: recipe.model.model.path.clone(),
            size: recipe.model.size_bytes,
            state: match files::state(recipe, &env.cache_root) {
                State::Ready => "ready",
                State::Missing => "not downloaded",
            },
            fit,
            origin: origin_name(&origin_of(found.source)),
        });
    }
    if args.json {
        let array: Vec<Value> = rows
            .iter()
            .map(|r| {
                json!({
                    "id": r.id, "title": r.title, "model": r.file, "size_bytes": r.size,
                    "state": r.state, "fit": r.fit.as_str(), "fit_reason": r.fit.reason(),
                    "origin": r.origin,
                })
            })
            .collect();
        writeln!(out, "{}", serde_json::to_string_pretty(&array)?)?;
        return Ok(());
    }
    let table: Vec<[String; 7]> = rows
        .iter()
        .map(|r| {
            [
                r.id.clone(),
                r.title.clone(),
                r.file.clone(),
                r.size.map(human_bytes).unwrap_or_else(|| "-".into()),
                r.state.to_string(),
                r.fit.as_str().to_string(),
                r.origin.clone(),
            ]
        })
        .collect();
    let mut widths = [0usize; 7];
    for row in &table {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.chars().count());
        }
    }
    for row in &table {
        let line: Vec<String> = row
            .iter()
            .enumerate()
            .map(|(i, cell)| format!("{cell:<width$}", width = widths[i]))
            .collect();
        writeln!(out, "{}", line.join("  ").trim_end())?;
    }
    if hidden > 0 {
        writeln!(
            out,
            "{hidden} more recipe{} hidden because {} not fit this machine; use --all to list {}.",
            if hidden == 1 { " is" } else { "s are" },
            if hidden == 1 { "it does" } else { "they do" },
            if hidden == 1 { "it" } else { "them" },
        )?;
    }
    Ok(())
}

pub async fn show(
    env: &Env,
    reference: &str,
    variant: Option<&str>,
    json: bool,
    out: &mut dyn Write,
) -> Result<()> {
    let (set, _) = env.recipe_set();
    let resolved = resolve_reference(env, &set, reference)
        .await
        .map_err(|e| anyhow!("{e}"))?;
    let variant = variant.map(str::to_string).or(resolved.variant.clone());
    if let Some(v) = &variant {
        resolved
            .recipe
            .effective_options(Some(v))
            .map_err(|e| anyhow!("{e}"))?;
    }
    if json {
        let value = details_json(
            &resolved.recipe,
            &resolved.origin,
            &env.cache_root,
            &env.machine,
        );
        writeln!(out, "{}", serde_json::to_string_pretty(&value)?)?;
    } else {
        write!(
            out,
            "{}",
            details(
                &resolved.recipe,
                &resolved.origin,
                &env.cache_root,
                &env.machine
            )
        )?;
    }
    Ok(())
}

/// The terminal and I/O a command that asks uses.
pub struct Ask<'a, 'b> {
    pub yes: bool,
    pub interactive: bool,
    pub io: StepIo<'a>,
    pub out: &'b mut dyn Write,
}

fn no_terminal(what: &str) -> anyhow::Error {
    anyhow!("{what} needs an answer and there is no terminal to ask on: pass `--yes`")
}

fn outcome_result(outcome: StepOutcome) -> Result<()> {
    match outcome {
        StepOutcome::Done => Ok(()),
        StepOutcome::Declined => bail!("cancelled"),
        StepOutcome::Interrupted => bail!("interrupted"),
    }
}

pub async fn add(
    env: &Env,
    reference: &str,
    replace: bool,
    ask: &mut Ask<'_, '_>,
    cancel: impl Future<Output = ()>,
) -> Result<()> {
    let (set, _) = env.recipe_set();
    let resolved = resolve_reference(env, &set, reference)
        .await
        .map_err(|e| anyhow!("{e}"))?;
    let id = resolved.recipe.id.clone();
    let known = known_state(env, &set, &resolved);
    if known == Known::Conflict && !replace {
        bail!(
            "a different recipe with the id `{id}` is already saved; use `--replace` to replace it"
        );
    }
    let save = known != Known::Saved;
    if save && !ask.yes && !ask.interactive {
        return Err(no_terminal("saving the recipe"));
    }
    let action = Action {
        recipe: resolved.recipe,
        origin: resolved.origin,
        save,
        replace,
        download: Vec::new(),
        ask: save && !ask.yes,
        show_summary: save,
    };
    outcome_result(run_step(&action, env, &mut ask.io, cancel).await?)?;
    writeln!(ask.out, "Recipe `{id}` is saved. Run it with: qmt -r {id}")?;
    Ok(())
}

pub async fn pull(
    env: &Env,
    reference: &str,
    ask: &mut Ask<'_, '_>,
    cancel: impl Future<Output = ()>,
) -> Result<()> {
    let (set, _) = env.recipe_set();
    let resolved = resolve_reference(env, &set, reference)
        .await
        .map_err(|e| anyhow!("{e}"))?;
    let id = resolved.recipe.id.clone();
    let known = known_state(env, &set, &resolved);
    if known == Known::Conflict {
        bail!(
            "a different recipe with the id `{id}` is already saved; use `qmt recipes add --replace` to replace it"
        );
    }
    let save = known == Known::New;
    let download = files::download_refs(&resolved.recipe, &env.cache_root);
    let needed = save || !download.is_empty();
    if needed && !ask.yes && !ask.interactive {
        return Err(no_terminal("downloading the recipe"));
    }
    let action = Action {
        recipe: resolved.recipe,
        origin: resolved.origin,
        save,
        replace: false,
        download,
        ask: needed && !ask.yes,
        show_summary: needed,
    };
    outcome_result(run_step(&action, env, &mut ask.io, cancel).await?)?;
    writeln!(ask.out, "Recipe `{id}` is ready. Run it with: qmt -r {id}")?;
    Ok(())
}

pub fn remove(env: &Env, id: &str, out: &mut dyn Write) -> Result<()> {
    match env.store.remove(id) {
        Ok(true) => {
            writeln!(out, "Removed recipe `{id}`. Its downloaded files are kept.")?;
            Ok(())
        }
        Ok(false) => {
            let (set, _) = env.recipe_set();
            match set.find(id) {
                Ok(found) => bail!(
                    "recipe `{id}` is not saved: it comes from {}; only saved recipes can be removed",
                    origin_of(found.source).label()
                ),
                Err(_) => bail!("recipe `{id}` is not saved"),
            }
        }
        Err(e) => bail!("{e}"),
    }
}
