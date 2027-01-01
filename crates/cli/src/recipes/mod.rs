//! `qmt --recipe` and `qmt recipes ...` (OpenSpec change `add-model-recipes`, design D11).
//!
//! Everything here is built so that a test can run it with a temporary folder, a fake transport,
//! a fake downloader and captured output:
//! - [`Env`] holds the folders, the machine facts and the HTTP transport;
//! - [`plan`] turns the command line into a [`plan::RunPlan`] value that `main.rs` executes;
//! - [`step`] is the shared "summary, one question, save, download" step;
//! - [`matching`] finds the recipe of an explicitly named model;
//! - [`commands`] and [`authoring`] are the `qmt recipes` subcommands.

use std::path::PathBuf;
use std::sync::Arc;

use querymt_recipes::catalog::CatalogManager;
use querymt_recipes::document::{Recipe, RecipeError, VLLM_PROVIDER};
use querymt_recipes::machine::MachineFacts;
use querymt_recipes::reference::{HttpTransport, Reference, Transport, resolve_remote};
use querymt_recipes::resolve::RecipeSet;
use querymt_recipes::store::{Source, Store};

pub mod authoring;
pub mod commands;
pub mod dispatch;
pub mod host;
pub mod list_view;
pub mod matching;
pub mod plan;
pub mod show;
pub mod step;

#[cfg(test)]
mod authoring_tests;
#[cfg(test)]
mod command_tests;
#[cfg(test)]
mod match_tests;
#[cfg(test)]
mod plan_tests;
#[cfg(test)]
mod step_tests;
#[cfg(test)]
pub(crate) mod testing;

/// Where a recipe came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    Saved,
    Catalog(String),
    /// A recipe URL, with the host it was read from.
    Url(String),
    Link,
    File(PathBuf),
}

impl Origin {
    /// The origin as shown to the user.
    pub fn label(&self) -> String {
        match self {
            Origin::Saved => "saved recipe".to_string(),
            Origin::Catalog(name) => format!("catalog `{name}`"),
            Origin::Url(host) => format!("URL ({host})"),
            Origin::Link => "link".to_string(),
            Origin::File(path) => format!("file {}", path.display()),
        }
    }
}

/// Everything the commands need from the outside world.
#[derive(Clone)]
pub struct Env {
    pub store: Store,
    pub catalogs: CatalogManager,
    /// The Hugging Face cache directory.
    pub cache_root: PathBuf,
    pub machine: MachineFacts,
    pub transport: Arc<dyn Transport>,
    /// The providers of `providers.toml` and the `factory` key they name, without loading any
    /// plugin.
    pub providers: Vec<plan::ProviderRef>,
}

impl Env {
    /// The real environment: `~/.qmt/recipes`, the Hugging Face cache, this machine.
    pub fn from_environment() -> anyhow::Result<Env> {
        let dir = Store::default_dir()
            .ok_or_else(|| anyhow::anyhow!("cannot find the QueryMT configuration directory"))?;
        let cache_root = querymt_provider_common::hf_cache_root();
        Ok(Env {
            store: Store::new(dir.clone()),
            catalogs: CatalogManager::new(dir),
            cache_root,
            machine: MachineFacts::detect(),
            transport: Arc::new(HttpTransport),
            providers: configured_providers(),
        })
    }

    /// Saved recipes plus the local copies of the catalogs, with a warning for everything that
    /// could not be read. No network access.
    pub fn recipe_set(&self) -> (RecipeSet, Vec<String>) {
        let saved = self.store.load();
        let catalogs = self.catalogs.load();
        let mut warnings: Vec<String> = saved
            .problems
            .iter()
            .map(|p| format!("{}: {}", p.file, p.error))
            .collect();
        warnings.extend(catalogs.problems);
        (RecipeSet::new(saved.recipes, catalogs.catalogs), warnings)
    }
}

/// The providers of the default `providers.toml` (none when it cannot be read).
fn configured_providers() -> Vec<plan::ProviderRef> {
    querymt::plugin::host::PluginConfig::from_default_path()
        .map(|config| {
            config
                .providers
                .into_iter()
                .map(|p| plan::ProviderRef {
                    name: p.name,
                    factory: p.factory,
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A recipe named by a reference.
#[derive(Debug, Clone)]
pub struct Resolved {
    pub recipe: Recipe,
    pub origin: Origin,
    /// The variant written as `<id>@<variant>`.
    pub variant: Option<String>,
}

/// Whether `text` is meant as a file path rather than a recipe id.
fn looks_like_path(text: &str) -> bool {
    !Reference::looks_remote(text)
        && (text.ends_with(".toml")
            || text.contains('/')
            || text.contains('\\')
            || text.starts_with('.')
            || text.starts_with('~'))
}

/// Resolve a reference (id, `<id>@<variant>`, URL, link or a local file) without saving or
/// downloading anything.
pub async fn resolve_reference(
    env: &Env,
    set: &RecipeSet,
    text: &str,
) -> Result<Resolved, RecipeError> {
    let text = text.trim();
    if looks_like_path(text) {
        let path = PathBuf::from(text);
        let body = std::fs::read_to_string(&path)
            .map_err(|e| RecipeError::general(format!("cannot read {text}: {e}")))?;
        let recipe = Recipe::parse(&body)?;
        return Ok(Resolved {
            recipe,
            origin: Origin::File(path),
            variant: None,
        });
    }
    let (reference_text, variant) = match text.split_once('@') {
        Some((id, variant)) if !Reference::looks_remote(text) => (id, Some(variant.to_string())),
        _ => (text, None),
    };
    let reference = Reference::parse(reference_text)?;
    match resolve_remote(env.transport.as_ref(), &reference).await? {
        Some(fetched) => {
            let origin = if matches!(reference, Reference::Link(_)) {
                Origin::Link
            } else {
                Origin::Url(fetched.origin)
            };
            Ok(Resolved {
                recipe: fetched.recipe,
                origin,
                variant: None,
            })
        }
        None => {
            let Reference::Id(id) = &reference else {
                unreachable!("only ids are not remote")
            };
            let found = set
                .find(id)
                .map_err(|missing| invalid_saved_vllm_recipe(&env.store, id).unwrap_or(missing))?;
            Ok(Resolved {
                recipe: found.recipe.clone(),
                origin: match found.source {
                    Source::Saved => Origin::Saved,
                    Source::Catalog(name) => Origin::Catalog(name.clone()),
                },
                variant,
            })
        }
    }
}

// Invalid documents are omitted from the recipe set. Surface the validation error
// when the requested id still identifies a saved vLLM recipe.
fn invalid_saved_vllm_recipe(store: &Store, id: &str) -> Option<RecipeError> {
    let body = std::fs::read_to_string(store.path_of(id)).ok()?;
    let table = toml::from_str::<toml::Table>(&body).ok()?;
    let factory = table.get("provider")?.get("factory")?.as_str()?;
    if table.get("id")?.as_str()? != id
        || querymt_utils::provider_type::provider_base(factory) != VLLM_PROVIDER
    {
        return None;
    }
    Recipe::parse(&body).err()
}

/// How a resolved recipe relates to what is saved: already saved (same document), in a catalog
/// (same document), new, or in conflict with a different saved recipe of the same id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Known {
    Saved,
    InCatalog,
    New,
    Conflict,
}

pub fn known_state(env: &Env, set: &RecipeSet, resolved: &Resolved) -> Known {
    let recipe = &resolved.recipe;
    if let Some(saved) = set.saved().iter().find(|r| r.id == recipe.id) {
        return if saved.digest == recipe.digest {
            Known::Saved
        } else {
            Known::Conflict
        };
    }
    if env.store.path_of(&recipe.id).exists() {
        // Present but unreadable: do not overwrite it silently.
        return Known::Conflict;
    }
    if set
        .catalogs()
        .iter()
        .any(|c| c.recipes.iter().any(|r| r.digest == recipe.digest))
    {
        return Known::InCatalog;
    }
    Known::New
}
