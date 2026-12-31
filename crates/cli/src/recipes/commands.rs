//! `qmt recipes list | show | add | pull | remove`.

use std::future::Future;
use std::io::Write;
use std::time::{Duration, SystemTime};

use anyhow::{Result, anyhow, bail};
use querymt_recipes::document::{Recipe, VLLM_PROVIDER};
use querymt_recipes::files::{self, State};
use querymt_recipes::machine::{Fit, fit};
use querymt_recipes::provider::Pins;
use serde_json::{Value, json};

use super::list_view::{self, FitText, Layout, ListRow};
use super::plan::ProviderLoader;
use super::show::{RunsOn, details, details_json, human_bytes, provider_json, provider_section};
use super::step::{Action, PinAction, StepIo, StepOutcome, run_step};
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
    /// Columns of the terminal the table is printed on; `None` shortens nothing.
    pub width: Option<usize>,
    /// Dim the table's header.
    pub color: bool,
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
        provider_type: String,
        file: String,
        snapshot_revision: Option<String>,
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
            provider_type: recipe.provider.factory.clone(),
            file: recipe.model.model.display_name().to_owned(),
            snapshot_revision: recipe.model.model.file().is_none().then(|| {
                recipe
                    .model
                    .revision
                    .clone()
                    .unwrap_or_else(|| "main".into())
            }),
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
                let mut value = json!({
                    "id": r.id, "title": r.title, "provider_type": r.provider_type, "model": r.file,
                    "size_bytes": r.size,
                    "state": r.state, "fit": r.fit.as_str(), "fit_reason": r.fit.reason(),
                    "origin": r.origin,
                });
                if let Some(revision) = &r.snapshot_revision {
                    value["revision"] = json!(revision);
                }
                value
            })
            .collect();
        writeln!(out, "{}", serde_json::to_string_pretty(&array)?)?;
        return Ok(());
    }
    let table: Vec<ListRow> = rows
        .iter()
        .map(|r| ListRow {
            id: r.id.clone(),
            title: r.title.clone(),
            provider_type: r.provider_type.clone(),
            size: r.size.map(human_bytes),
            state: r.state,
            fit: match r.fit {
                Fit::Yes => FitText::Fits,
                Fit::No(_) => FitText::DoesNotFit,
                Fit::Unknown => FitText::Unknown,
            },
            origin: r.origin.clone(),
        })
        .collect();
    write!(
        out,
        "{}",
        list_view::render(
            &table,
            Layout {
                width: args.width,
                color: args.color,
            }
        )
    )?;
    // A blank line sets the notes apart from the table.
    if !table.is_empty() {
        writeln!(out)?;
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
    for row in rows.iter().filter(|row| {
        querymt_utils::provider_type::provider_base(&row.provider_type) == VLLM_PROVIDER
    }) {
        if let Some(revision) = &row.snapshot_revision {
            writeln!(out, "{}: hf:{} at {revision}", row.id, row.file)?;
        } else {
            writeln!(out, "{}: {}", row.id, row.file)?;
        }
    }
    if !table.is_empty() {
        writeln!(
            out,
            "Run one with `qmt -r <id>`; see its details with `qmt recipes show <id>`."
        )?;
    }
    Ok(())
}

/// The configured providers that run `recipe`, and whether each build supports it. A provider
/// whose plugin cannot be asked is left out.
async fn runs_on(env: &Env, loader: Option<&dyn ProviderLoader>, recipe: &Recipe) -> Vec<RunsOn> {
    let mut rows = Vec::new();
    for provider in &env.providers {
        let loaded = match loader {
            Some(loader) => loader.load(&provider.name).await,
            None => None,
        };
        let (provider_type, schema) = match (&provider.factory, loaded) {
            (_, Some(loaded)) => (loaded.provider_type, loaded.schema),
            (Some(factory), None) => (factory.clone(), None),
            (None, None) => continue,
        };
        if !querymt_recipes::provider::runs(&recipe.provider.factory, &provider_type) {
            continue;
        }
        rows.push(RunsOn {
            provider: provider.name.clone(),
            support: querymt_recipes::provider::support(
                recipe,
                None,
                schema.as_ref(),
                &provider.name,
            ),
        });
    }
    rows.sort_by(|a, b| a.provider.cmp(&b.provider));
    rows
}

pub async fn show(
    env: &Env,
    reference: &str,
    variant: Option<&str>,
    json: bool,
    loader: Option<&dyn ProviderLoader>,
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
    let runs = runs_on(env, loader, &resolved.recipe).await;
    let trusted = resolved.recipe.provider.pin.as_ref().and_then(|pin| {
        Pins::load(env.store.dir())
            .ok()
            .and_then(|pins| pins.find(&pin.artifact).cloned())
            .filter(|entry| entry.factory == resolved.recipe.provider.factory)
    });
    if json {
        let mut value = details_json(
            &resolved.recipe,
            &resolved.origin,
            &env.cache_root,
            &env.machine,
        );
        value["provider"] = provider_json(&resolved.recipe, &runs, trusted.as_ref());
        writeln!(out, "{}", serde_json::to_string_pretty(&value)?)?;
    } else {
        let text = details(
            &resolved.recipe,
            &resolved.origin,
            &env.cache_root,
            &env.machine,
        );
        // The provider facts follow the origin lines, before the files.
        let section = provider_section(&resolved.recipe, &runs, trusted.as_ref());
        match text.find("\nFiles:\n") {
            Some(at) => write!(out, "{}{}{}", &text[..at + 1], section, &text[at + 1..])?,
            None => write!(out, "{text}{section}")?,
        }
    }
    Ok(())
}

/// The terminal and I/O a command that asks uses.
pub struct Ask<'a, 'b> {
    pub yes: bool,
    /// `--trust-provider`.
    pub trust_provider: Option<String>,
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
        discover: false,
        ask: save && !ask.yes,
        show_summary: save,
        provider: None,
        pin: None,
    };
    outcome_result(run_step(&action, env, &mut ask.io, cancel).await?)?;
    writeln!(ask.out, "Recipe `{id}` is saved. Run it with: qmt -r {id}")?;
    Ok(())
}

/// Whether a configured provider runs a recipe of type `recipe_type` (design D11): the
/// `factory` key of `providers.toml` first; only when none matches, the providers without that
/// key are loaded to ask for the type their plugin reports.
async fn configured_runs(
    env: &Env,
    loader: Option<&dyn ProviderLoader>,
    recipe_type: &str,
) -> bool {
    let by_key = env.providers.iter().any(|p| {
        p.factory
            .as_deref()
            .is_some_and(|f| querymt_recipes::provider::runs(recipe_type, f))
    });
    if by_key {
        return true;
    }
    let Some(loader) = loader else {
        return false;
    };
    for provider in env.providers.iter().filter(|p| p.factory.is_none()) {
        if let Some(loaded) = loader.load(&provider.name).await
            && querymt_recipes::provider::runs(recipe_type, &loaded.provider_type)
        {
            return true;
        }
    }
    false
}

pub async fn pull(
    env: &Env,
    reference: &str,
    loader: Option<&dyn ProviderLoader>,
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
    let (download, discover) = if resolved.recipe.provider.base() == VLLM_PROVIDER {
        (
            Vec::new(),
            files::state(&resolved.recipe, &env.cache_root) == State::Missing,
        )
    } else {
        (
            files::download_refs(&resolved.recipe, &env.cache_root),
            false,
        )
    };
    let needed = save || discover || !download.is_empty();
    if needed && !ask.yes && !ask.interactive {
        return Err(no_terminal("downloading the recipe"));
    }
    // A pinned recipe that no configured provider runs also brings its provider build.
    let recipe_type = resolved.recipe.provider.factory.clone();
    let pin = match &resolved.recipe.provider.pin {
        Some(pin) if !configured_runs(env, loader, &recipe_type).await => Some(PinAction {
            factory: recipe_type,
            pin: pin.clone(),
            trust_digest: ask.trust_provider.clone(),
            terminal: ask.interactive,
        }),
        _ => None,
    };
    let action = Action {
        recipe: resolved.recipe,
        origin: resolved.origin,
        save,
        replace: false,
        download,
        discover,
        ask: needed && !ask.yes,
        show_summary: needed,
        provider: None,
        pin,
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
