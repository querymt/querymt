//! Planning a run (design D11): what the command line asks for, as a value `main.rs` executes.

use anyhow::{Result, anyhow, bail};
use querymt_recipes::document::valid_id;
use querymt_recipes::files;
use querymt_recipes::machine::{Fit, fit};
use serde_json::Value;

use super::matching::{matching_recipe, parse_hf_model};
use super::step::Action;
use super::{Env, Known, known_state, resolve_reference};

/// A configured provider and, when `providers.toml` names it, its factory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderRef {
    pub name: String,
    pub factory: Option<String>,
}

impl ProviderRef {
    fn runs_llama(&self) -> bool {
        self.factory.as_deref() == Some(LLAMA) || (self.factory.is_none() && self.name == LLAMA)
    }
}

const LLAMA: &str = "llama_cpp";

/// The configured provider that runs `llama_cpp`: the one named like the factory when there is
/// one, else the first by name.
pub fn llama_provider(providers: &[ProviderRef]) -> Option<String> {
    let mut names: Vec<&str> = providers
        .iter()
        .filter(|p| p.runs_llama())
        .map(|p| p.name.as_str())
        .collect();
    names.sort_unstable();
    if names.contains(&LLAMA) {
        return Some(LLAMA.to_string());
    }
    names.first().map(|n| (*n).to_string())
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

    /// Whether the plan asks the user a question.
    #[cfg(test)]
    pub fn asks(&self) -> bool {
        self.action.as_ref().is_some_and(|a| a.ask)
    }
}

const LLAMA_NOT_SET_UP: &str = "the llama.cpp provider is not set up: no configured provider runs `llama_cpp`. Add one to ~/.qmt/providers.toml, for example:\n  [[providers]]\n  name = \"llama_cpp\"\n  path = \"oci://ghcr.io/querymt/llama-cpp:latest\"";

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
pub async fn plan_run(input: &PlanInput, env: &Env) -> Result<RunPlan> {
    match &input.recipe {
        Some(reference) => plan_explicit(input, env, reference).await,
        None => Ok(plan_matching(input, env)),
    }
}

async fn plan_explicit(input: &PlanInput, env: &Env, reference: &str) -> Result<RunPlan> {
    if input.provider_flag.is_some() {
        bail!(
            "`--recipe` cannot be used together with `--provider`: the recipe chooses the provider"
        );
    }
    if input.model_flag.is_some() {
        bail!("`--recipe` cannot be used together with `--model`: the recipe names the model");
    }
    if input.options.iter().any(|(k, _)| k == "model") {
        bail!("`--recipe` cannot be used together with `-o model=...`: the recipe names the model");
    }
    if input.no_recipe {
        bail!("`--recipe` cannot be used together with `--no-recipe`");
    }
    let provider = llama_provider(&input.providers).ok_or_else(|| anyhow!(LLAMA_NOT_SET_UP))?;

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
    let options = recipe
        .effective_options(variant.as_deref())
        .map_err(|e| anyhow!("{e}"))?;
    let recipe_options: Vec<(String, Value)> = options.into_iter().collect();

    let known = known_state(env, &set, &resolved);
    if known == Known::Conflict {
        bail!(
            "a different recipe with the id `{}` is already saved; run `qmt recipes add --replace` to replace it, or remove it with `qmt recipes remove {}`",
            recipe.id,
            recipe.id
        );
    }
    let save = matches!(known, Known::New);
    let download = files::download_refs(recipe, &env.cache_root);
    let needed = save || !download.is_empty();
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
    let action = Action {
        recipe: recipe.clone(),
        origin: resolved.origin.clone(),
        save,
        replace: false,
        download,
        ask: needed && !input.yes,
        show_summary: needed,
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
        provider: Some(provider),
        params: merged(recipe_options, &input.flags, &input.options),
        recipe: Some(RecipeUse {
            id: recipe.id.clone(),
            variant,
            matched: false,
        }),
        action: needed.then_some(action),
        messages,
    })
}

fn plan_matching(input: &PlanInput, env: &Env) -> RunPlan {
    if input.no_recipe {
        return RunPlan::none();
    }
    let (Some(provider), Some(model)) = (&input.provider, &input.model) else {
        return RunPlan::none();
    };
    if !input
        .providers
        .iter()
        .any(|p| &p.name == provider && p.runs_llama())
    {
        return RunPlan::none();
    }
    let Some(file) = parse_hf_model(model) else {
        return RunPlan::none();
    };
    let (set, _) = env.recipe_set();
    let Some(found) = matching_recipe(&set, &file, &env.machine, &env.cache_root) else {
        return RunPlan::none();
    };
    let Ok(mut options) = found.recipe.effective_options(None) else {
        return RunPlan::none();
    };
    // The explicit model stays what the user named.
    options.remove("model");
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
