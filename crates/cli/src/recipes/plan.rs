//! Planning a run (design D11): what the command line asks for, as a value `main.rs` executes.

use anyhow::{Result, anyhow, bail};
use async_trait::async_trait;
use querymt_recipes::document::{Recipe, VLLM_PROVIDER, valid_id};
use querymt_recipes::files;
use querymt_recipes::machine::{Fit, fit};
use querymt_recipes::provider::{
    Support, fetch_revision, host_added_name, provider_options, runs, support,
};
use querymt_recipes::resolve::ProviderView;
use querymt_utils::provider_type::provider_base;
use serde_json::Value;

use super::matching::{matching_recipe, parse_hf_model};
use super::step::{Action, PinAction};
use super::{Env, Known, known_state, resolve_reference};

/// A configured provider and, when `providers.toml` names it, its factory (its type).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderRef {
    pub name: String,
    pub factory: Option<String>,
}

/// What loading a provider's plugin told us.
#[derive(Debug, Clone)]
pub struct LoadedProvider {
    /// The type its plugin reports (`<base>` or `<base>+<build>`).
    pub provider_type: String,
    /// Its option schema, when it could be read.
    pub schema: Option<Value>,
}

/// Loads a provider's plugin to ask for its type and options. The real one is the plugin
/// registry; tests pass a table.
#[async_trait]
pub trait ProviderLoader: Send + Sync {
    async fn load(&self, name: &str) -> Option<LoadedProvider>;
}

/// The command line, reduced to what planning needs.
#[derive(Debug, Clone, Default)]
pub struct PlanInput {
    /// `--recipe`.
    pub recipe: Option<String>,
    pub variant: Option<String>,
    pub no_recipe: bool,
    pub yes: bool,
    /// `--provider` as given.
    pub provider_flag: Option<String>,
    /// `--trust-provider`: the digest (`sha256:...`) of a pinned artifact the user trusts.
    pub trust_provider: Option<String>,
    /// `--model` as given.
    pub model_flag: Option<String>,
    /// The provider the run uses when no recipe is given (flag, `provider:model` or default).
    pub provider: Option<String>,
    /// The model the run uses when no recipe is given (flag, `provider:model` or `-o model=`).
    pub model: Option<String>,
    /// `--temperature`, `--top-p`, `--top-k`, `--max-tokens`, `--reasoning-effort` in this
    /// order, as option names and values.
    pub flags: Vec<(String, Value)>,
    /// `-o key=value`.
    pub options: Vec<(String, Value)>,
    /// Both stdin and stderr are terminals.
    pub interactive: bool,
    pub providers: Vec<ProviderRef>,
}

/// Which recipe a run uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecipeUse {
    pub id: String,
    pub variant: Option<String>,
    /// Applied to an explicit model, not asked for.
    pub matched: bool,
}

/// What `main.rs` does.
#[derive(Debug, Clone)]
pub struct RunPlan {
    /// The provider to build, when a recipe is asked for with `--recipe`.
    pub provider: Option<String>,
    /// The provider options, lowest precedence first: the recipe's options, then the explicit
    /// flags, then `-o`. Applied in this order, later ones win. Empty without a recipe.
    pub params: Vec<(String, Value)>,
    pub recipe: Option<RecipeUse>,
    /// Save and download before the run, when there is something to do.
    pub action: Option<Action>,
    /// Lines for stderr before the run (warnings, the matched-recipe line).
    pub messages: Vec<String>,
}

/// Which provider runs a recipe.
struct Chosen {
    name: String,
    loaded: Option<LoadedProvider>,
    /// The provider is the host-added one that loads the recipe's pinned artifact.
    host_added: bool,
}

impl RunPlan {
    /// No recipe is involved: `main.rs` runs as it did without recipes.
    pub fn none() -> RunPlan {
        RunPlan {
            provider: None,
            params: Vec::new(),
            recipe: None,
            action: None,
            messages: Vec::new(),
        }
    }

    /// Bind an explicit vLLM recipe after its pull step, without consulting the Hub.
    pub fn bind_cached_model(&mut self, root: &std::path::Path) -> Result<()> {
        let Some(action) = self
            .action
            .as_ref()
            .filter(|a| a.recipe.provider.base() == VLLM_PROVIDER)
        else {
            return Ok(());
        };
        let mut local = serde_json::Map::new();
        files::bind_vllm_cached_model(&action.recipe, root, &mut local).ok_or_else(|| {
            anyhow!(
                "recipe `{}` is not downloaded; run `qmt recipes pull {}` first",
                action.recipe.id,
                action.recipe.id
            )
        })?;
        self.params.extend(local);
        Ok(())
    }

    /// Whether the plan asks the user a question.
    #[cfg(test)]
    pub fn asks(&self) -> bool {
        self.action.as_ref().is_some_and(|a| a.ask)
    }
}

fn not_set_up(recipe_type: &str) -> anyhow::Error {
    if provider_base(recipe_type) == VLLM_PROVIDER {
        return anyhow!(
            "no provider of type `{recipe_type}` is set up: no configured provider reports it. Add the locally built plugin to ~/.qmt/providers.toml, for example:\n  [[providers]]\n  name = \"vllm_cpp\"\n  path = \"/path/to/libqmt_vllm_cpp.so\""
        );
    }
    anyhow!(
        "no provider of type `{recipe_type}` is set up: no configured provider reports it. Add one to ~/.qmt/providers.toml, for example:\n  [[providers]]\n  name = \"llama_cpp\"\n  path = \"oci://ghcr.io/querymt/llama-cpp:latest\""
    )
}

/// Choose the provider that runs `recipe` (design D11): the one `--provider` names, else the
/// only one that runs it; several fail, none falls back to the recipe's pinned artifact.
async fn choose_provider(
    input: &PlanInput,
    loader: &dyn ProviderLoader,
    recipe: &Recipe,
) -> Result<Chosen> {
    let recipe_type = recipe.provider.factory.as_str();
    if let Some(name) = &input.provider_flag {
        if !input.providers.iter().any(|p| &p.name == name) {
            bail!("provider `{name}` is not configured in providers.toml");
        }
        let loaded = loader
            .load(name)
            .await
            .ok_or_else(|| anyhow!("provider `{name}` could not be loaded"))?;
        if !runs(recipe_type, &loaded.provider_type) {
            bail!(
                "recipe `{}` is for `{recipe_type}`, but provider `{name}` reports `{}`",
                recipe.id,
                loaded.provider_type
            );
        }
        return Ok(Chosen {
            name: name.clone(),
            loaded: Some(loaded),
            host_added: false,
        });
    }
    let mut running: Vec<(String, Option<LoadedProvider>)> = Vec::new();
    for provider in &input.providers {
        // `providers.toml` names the type with `factory`; otherwise the plugin is asked.
        let (provider_type, loaded) = match &provider.factory {
            Some(factory) => (factory.clone(), None),
            None => match loader.load(&provider.name).await {
                Some(loaded) => (loaded.provider_type.clone(), Some(loaded)),
                None => continue,
            },
        };
        if runs(recipe_type, &provider_type) {
            running.push((provider.name.clone(), loaded));
        }
    }
    running.sort_by(|a, b| a.0.cmp(&b.0));
    match running.len() {
        0 => match &recipe.provider.pin {
            Some(pin) => Ok(Chosen {
                name: host_added_name(recipe_type, pin),
                loaded: None,
                host_added: true,
            }),
            None => Err(not_set_up(recipe_type)),
        },
        1 => {
            let (name, loaded) = running.remove(0);
            let loaded = match loaded {
                Some(loaded) => Some(loaded),
                None => loader.load(&name).await,
            };
            Ok(Chosen {
                name,
                loaded,
                host_added: false,
            })
        }
        _ => {
            let names: Vec<String> = running.iter().map(|(n, _)| format!("`{n}`")).collect();
            bail!(
                "several providers run recipe `{}` (type `{recipe_type}`): {}; choose one with `--provider <name>`",
                recipe.id,
                names.join(", ")
            )
        }
    }
}

fn merged(
    recipe_options: Vec<(String, Value)>,
    flags: &[(String, Value)],
    options: &[(String, Value)],
) -> Vec<(String, Value)> {
    let mut params = recipe_options;
    params.extend(flags.iter().cloned());
    params.extend(options.iter().cloned());
    params
}

/// Plan a run.
pub async fn plan_run(
    input: &PlanInput,
    env: &Env,
    loader: &dyn ProviderLoader,
) -> Result<RunPlan> {
    match &input.recipe {
        Some(reference) => plan_explicit(input, env, loader, reference).await,
        None => Ok(plan_matching(input, env, loader).await),
    }
}

async fn plan_explicit(
    input: &PlanInput,
    env: &Env,
    loader: &dyn ProviderLoader,
    reference: &str,
) -> Result<RunPlan> {
    if input.model_flag.is_some() {
        bail!("`--recipe` cannot be used together with `--model`: the recipe names the model");
    }
    if input.options.iter().any(|(k, _)| k == "model") {
        bail!("`--recipe` cannot be used together with `-o model=...`: the recipe names the model");
    }
    if input.no_recipe {
        bail!("`--recipe` cannot be used together with `--no-recipe`");
    }
    let (set, _warnings) = env.recipe_set();
    let resolved = resolve_reference(env, &set, reference)
        .await
        .map_err(|e| anyhow!("{e}"))?;
    let variant = match (&input.variant, &resolved.variant) {
        (Some(a), Some(b)) if a != b => {
            bail!("two different variants were named: `{b}` in the id and `{a}` in `--variant`")
        }
        (Some(v), _) | (None, Some(v)) => Some(v.clone()),
        (None, None) => None,
    };
    if let Some(v) = &variant
        && !valid_id(v)
    {
        bail!("`{v}` is not a valid variant id");
    }
    let recipe = &resolved.recipe;
    // An unknown variant fails before a provider is looked for.
    recipe
        .effective_options(variant.as_deref())
        .map_err(|e| anyhow!("{e}"))?;

    let chosen = choose_provider(input, loader, recipe).await?;
    let schema = chosen.loaded.as_ref().and_then(|l| l.schema.as_ref());
    // The options this provider gets: without `revision` on a build that has no such option,
    // which then fetches the files at the repository's default revision.
    let recipe_options: Vec<(String, Value)> =
        provider_options(recipe, variant.as_deref(), schema, &chosen.name)
            .map_err(|e| anyhow!("{e}"))?
            .into_iter()
            .collect();
    // A build that lacks an option of the recipe fails before anything is saved or downloaded.
    if let Some(loaded) = &chosen.loaded
        && let Support::Unsupported { option, reason } = support(
            recipe,
            variant.as_deref(),
            loaded.schema.as_ref(),
            &chosen.name,
        )
    {
        bail!(
            "provider `{}` does not support recipe `{}`: {reason} (option `{option}`)",
            chosen.name,
            recipe.id
        );
    }

    let known = known_state(env, &set, &resolved);
    if known == Known::Conflict {
        bail!(
            "a different recipe with the id `{}` is already saved; run `qmt recipes add --replace` to replace it, or remove it with `qmt recipes remove {}`",
            recipe.id,
            recipe.id
        );
    }
    let save = matches!(known, Known::New);
    // The files at the revision the provider fetches them at.
    let revision = fetch_revision(recipe, schema, &chosen.name);
    let local = recipe.provider.base() == VLLM_PROVIDER;
    let (download, discover) = if local {
        (
            Vec::new(),
            files::state_at(recipe, &env.cache_root, revision) == files::State::Missing,
        )
    } else {
        (
            files::download_refs_at(recipe, &env.cache_root, revision),
            false,
        )
    };
    let needed = save || discover || !download.is_empty();
    if needed && !input.yes && !input.interactive {
        bail!(
            "recipe `{}` has to be {} first and there is no terminal to ask on: pass `--yes`, or run `qmt recipes pull {}` first",
            recipe.id,
            if save {
                "saved and downloaded"
            } else {
                "downloaded"
            },
            reference
        );
    }
    // The pinned artifact is trusted, fetched and loaded by the step, before anything else.
    let pin = match (&recipe.provider.pin, chosen.host_added) {
        (Some(pin), true) => Some(PinAction {
            factory: recipe.provider.factory.clone(),
            pin: pin.clone(),
            trust_digest: input.trust_provider.clone(),
            terminal: input.interactive,
        }),
        _ => None,
    };
    let action = Action {
        recipe: recipe.clone(),
        origin: resolved.origin.clone(),
        save,
        replace: false,
        download,
        discover,
        ask: needed && !input.yes,
        show_summary: needed,
        provider: Some(chosen.name.clone()),
        pin,
    };

    let mut messages = Vec::new();
    if let Fit::No(reason) = fit(recipe.requires.as_ref(), &env.machine) {
        messages.push(format!("warning: {reason}; running it anyway"));
    }
    if !needed && !recipe.caveats.is_empty() {
        messages.push(format!(
            "note: this recipe has {} caveat(s); read them with `qmt recipes show {}`",
            recipe.caveats.len(),
            recipe.id
        ));
    }
    Ok(RunPlan {
        provider: Some(chosen.name),
        params: merged(recipe_options, &input.flags, &input.options),
        recipe: Some(RecipeUse {
            id: recipe.id.clone(),
            variant,
            matched: false,
        }),
        action: (local || needed || action.pin.is_some()).then_some(action),
        messages,
    })
}

async fn plan_matching(input: &PlanInput, env: &Env, loader: &dyn ProviderLoader) -> RunPlan {
    if input.no_recipe {
        return RunPlan::none();
    }
    let (Some(provider), Some(model)) = (&input.provider, &input.model) else {
        return RunPlan::none();
    };
    let Some(file) = parse_hf_model(model) else {
        return RunPlan::none();
    };
    // Recipes apply to a provider whose type has the base `llama_cpp`, whatever its name.
    let Some(loaded) = loader.load(provider).await else {
        return RunPlan::none();
    };
    if provider_base(&loaded.provider_type) != "llama_cpp" {
        return RunPlan::none();
    }
    let view = ProviderView {
        provider_type: &loaded.provider_type,
        schema: loaded.schema.as_ref(),
    };
    let (set, _) = env.recipe_set();
    let Some(found) = matching_recipe(&set, &file, &view, &env.machine, &env.cache_root) else {
        return RunPlan::none();
    };
    let Ok(mut options) = provider_options(
        found.recipe,
        None,
        loaded.schema.as_ref(),
        provider.as_str(),
    ) else {
        return RunPlan::none();
    };
    // The explicit model stays what the user named, at the revision the user named (none).
    options.remove("model");
    options.remove("revision");
    RunPlan {
        provider: None,
        params: merged(options.into_iter().collect(), &input.flags, &input.options),
        recipe: Some(RecipeUse {
            id: found.recipe.id.clone(),
            variant: None,
            matched: true,
        }),
        action: None,
        messages: vec![format!(
            "Using recipe `{}` for this model; pass --no-recipe to run it without",
            found.recipe.id
        )],
    }
}
