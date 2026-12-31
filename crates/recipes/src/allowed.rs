//! The provider options a recipe may set.
//!
//! This is a hand-written table, not the provider's schema: the schema is only known after the
//! plugin is loaded and lists options recipes must not set (system prompt, paths, devices ...).
//! A test in `qmt-llama-cpp` keeps the table in step with `LlamaCppConfig`.

use serde_json::{Map, Value};

use crate::document::RecipeError;

/// Value type of an allowed option.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Any JSON number.
    Float,
    /// Non-negative integer.
    UInt,
    /// Integer.
    Int,
    Bool,
    Str,
    /// One of the listed strings.
    Enum(&'static [&'static str]),
    /// Array of strings.
    StrList,
    /// A table with the keys of [`SPECULATIVE_KEYS`].
    Speculative,
}

impl Kind {
    fn expected(self) -> String {
        match self {
            Kind::Float => "a number".to_string(),
            Kind::UInt => "a non-negative integer".to_string(),
            Kind::Int => "an integer".to_string(),
            Kind::Bool => "true or false".to_string(),
            Kind::Str => "a string".to_string(),
            Kind::Enum(values) => format!("one of {}", values.join(", ")),
            Kind::StrList => "an array of strings".to_string(),
            Kind::Speculative => "a table".to_string(),
        }
    }

    fn accepts(self, value: &Value) -> bool {
        match self {
            Kind::Float => value.is_number(),
            Kind::UInt => value.is_u64(),
            Kind::Int => value.is_i64() || value.is_u64(),
            Kind::Bool => value.is_boolean(),
            Kind::Str => value.is_string(),
            Kind::Enum(values) => value.as_str().is_some_and(|s| values.contains(&s)),
            Kind::StrList => value
                .as_array()
                .is_some_and(|items| items.iter().all(Value::is_string)),
            Kind::Speculative => value.is_object(),
        }
    }
}

/// Sampling and reasoning options.
pub const SAMPLING_KEYS: &[(&str, Kind)] = &[
    ("temperature", Kind::Float),
    ("top_p", Kind::Float),
    ("min_p", Kind::Float),
    ("top_k", Kind::UInt),
    ("repeat_penalty", Kind::Float),
    ("presence_penalty", Kind::Float),
    ("frequency_penalty", Kind::Float),
    ("penalty_last_n", Kind::Int),
    ("max_tokens", Kind::UInt),
    ("enable_thinking", Kind::Bool),
    ("preserve_reasoning", Kind::Bool),
    ("thinking_budget", Kind::UInt),
];

/// Context and cache options.
pub const CONTEXT_KEYS: &[(&str, Kind)] = &[
    ("n_ctx", Kind::UInt),
    ("n_batch", Kind::UInt),
    ("n_ubatch", Kind::UInt),
    (
        "flash_attention",
        Kind::Enum(&["auto", "enabled", "disabled"]),
    ),
    ("kv_cache_type_k", Kind::Str),
    ("kv_cache_type_v", Kind::Str),
    ("swa_full", Kind::Bool),
];

/// Load and speculative options.
pub const LOAD_KEYS: &[(&str, Kind)] = &[
    ("n_gpu_layers", Kind::UInt),
    ("fit", Kind::Bool),
    ("fit_min_ctx", Kind::UInt),
    ("fit_margin_mib", Kind::UInt),
    (
        "load_mode",
        Kind::Enum(&["auto", "none", "mmap", "mlock", "mmap+mlock", "dio"]),
    ),
    ("lazy_mode", Kind::Enum(&["on", "auto", "off"])),
    ("override_tensor", Kind::StrList),
    ("moe_cache_mib", Kind::UInt),
    ("moe_cache_cpu_share", Kind::Float),
    ("moe_cache_fit", Kind::Bool),
    ("mmproj_use_gpu", Kind::Bool),
    // Never load a projector, also not one found in the model's repository: llama.cpp's
    // `--no-mmproj`. For a model whose projector this provider build cannot load.
    ("text_only", Kind::Bool),
    ("speculative", Kind::Speculative),
];

/// Keys of the `speculative` table. `model` is deliberately absent: the draft model is
/// `model.draft` of the recipe.
pub const SPECULATIVE_KEYS: &[(&str, Kind)] = &[
    ("type", Kind::Str),
    ("n_max", Kind::UInt),
    ("n_min", Kind::UInt),
    ("p_min", Kind::Float),
    ("probabilistic", Kind::Bool),
];

/// Keys no recipe may set, whatever its provider type: the prompt, the model files and their
/// revision (a recipe names those in `[model]`), paths and credentials, device selection, thread
/// counts, the seed, logging and the chat template. `speculative.model` is refused the same way.
///
/// `reasoning_effort` is the session's: the client sets it for any model and it replaces a
/// recipe's value when the recipe is selected, so a recipe or variant that set it would do nothing.
pub const REFUSED_KEYS: &[&str] = &[
    "reasoning_effort",
    "model",
    "revision",
    "system",
    "chat_template",
    "mmproj_path",
    "shards",
    "lora",
    "devices",
    "main_gpu",
    "tensor_split",
    "split_mode",
    "n_threads",
    "n_threads_batch",
    "mmproj_threads",
    "seed",
    "log",
    "api_key",
    "base_url",
];

/// Every allowed top-level option key.
pub fn all_keys() -> impl Iterator<Item = &'static (&'static str, Kind)> {
    SAMPLING_KEYS.iter().chain(CONTEXT_KEYS).chain(LOAD_KEYS)
}

/// The type of allowed option `key`.
pub fn kind_of(key: &str) -> Option<Kind> {
    all_keys()
        .find(|(name, _)| *name == key)
        .map(|(_, kind)| *kind)
}

/// Check an options table. `path` names the table in errors (`config`, `variant[0].config`).
///
/// A recipe for a build (`build`) may also set keys outside the table, as options of that build;
/// whether a provider has them is decided per provider (`provider::support`). The refused keys
/// stay refused.
pub fn check_options(
    path: &str,
    options: &Map<String, Value>,
    build: bool,
) -> Result<(), RecipeError> {
    for (key, value) in options {
        let full = format!("{path}.{key}");
        if REFUSED_KEYS.contains(&key.as_str()) {
            return Err(RecipeError::new(full, "recipes cannot set this option"));
        }
        let Some(kind) = kind_of(key) else {
            if build {
                continue;
            }
            return Err(RecipeError::new(
                full,
                "recipes cannot set this option; only a recipe for a build (`<base>+<build>`) can set options outside the allowed list",
            ));
        };
        if !kind.accepts(value) {
            return Err(RecipeError::new(
                full,
                format!("must be {}", kind.expected()),
            ));
        }
        if kind == Kind::Speculative {
            check_speculative(&full, value, build)?;
        }
    }
    Ok(())
}

pub(crate) fn check_vllm_options(
    path: &str,
    options: &Map<String, Value>,
) -> Result<(), RecipeError> {
    for (key, value) in options {
        let full = format!("{path}.{key}");
        let within = |low, high| value.as_f64().is_some_and(|n| (low..=high).contains(&n));
        let integer = |low, high| value.as_u64().is_some_and(|n| (low..=high).contains(&n));
        let (valid, expected) = match key.as_str() {
            "temperature" => (within(0., 2.), "a number from 0 to 2"),
            "top_p" => (
                value.as_f64().is_some_and(|n| n > 0. && n <= 1.),
                "a number above 0 and at most 1",
            ),
            "min_p" => (within(0., 1.), "a number from 0 to 1"),
            "repeat_penalty" => (
                value
                    .as_f64()
                    .is_some_and(|n| (n as f32).is_finite() && (n as f32) > 0.),
                "a finite positive number",
            ),
            "presence_penalty" | "frequency_penalty" => (within(-2., 2.), "a number from -2 to 2"),
            "top_k" => (
                integer(0, i32::MAX as u64),
                "an integer from 0 to 2147483647",
            ),
            "max_model_len" => (
                integer(1, i32::MAX as u64),
                "an integer from 1 to 2147483647",
            ),
            "num_blocks" => (
                integer(2, i32::MAX as u64),
                "an integer from 2 to 2147483647",
            ),
            "max_tokens" => (
                integer(1, u32::MAX as u64),
                "a positive 32-bit unsigned integer",
            ),
            "prefix_caching" | "enable_thinking" => (value.is_boolean(), "true or false"),
            "tool_parser" | "reasoning_parser" => (
                value.as_str().is_some_and(|s| !s.is_empty()),
                "a non-empty string",
            ),
            "n_ctx" => return Err(RecipeError::new(full, "use `max_model_len` for vllm_cpp")),
            _ => {
                return Err(RecipeError::new(
                    full,
                    "vllm_cpp recipes cannot set this option",
                ));
            }
        };
        if !valid {
            return Err(RecipeError::new(full, format!("must be {expected}")));
        }
    }
    Ok(())
}

fn check_speculative(path: &str, value: &Value, build: bool) -> Result<(), RecipeError> {
    let Some(table) = value.as_object() else {
        return Ok(());
    };
    for (key, value) in table {
        let full = format!("{path}.{key}");
        let known = SPECULATIVE_KEYS.iter().find(|(name, _)| name == key);
        if known.is_none() && build && key != "model" {
            continue;
        }
        let Some((_, kind)) = known else {
            return Err(RecipeError::new(
                full,
                "recipes cannot set this option (the draft model is `model.draft`)",
            ));
        };
        if !kind.accepts(value) {
            return Err(RecipeError::new(
                full,
                format!("must be {}", kind.expected()),
            ));
        }
    }
    if !table.contains_key("type") {
        return Err(RecipeError::new(
            format!("{path}.type"),
            "is required in speculative",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::Recipe;

    fn recipe_with_config(config: &str) -> Result<Recipe, RecipeError> {
        Recipe::parse(&format!(
            "format = 1\nid = \"r\"\ntitle = \"R\"\n[provider]\nfactory = \"llama_cpp\"\n[model]\nref = \"hf:o/r:m.gguf\"\n{config}"
        ))
    }

    #[test]
    fn sampling_options_accepted() {
        let recipe = recipe_with_config(
            "[config]\ntemperature = 1.0\ntop_p = 0.95\ntop_k = 20\npresence_penalty = 1.5\n",
        )
        .unwrap();
        assert_eq!(recipe.config.len(), 4);
        assert_eq!(recipe.config["top_k"], 20);
        assert_eq!(recipe.config["presence_penalty"], 1.5);
    }

    #[test]
    fn reasoning_options_accepted() {
        let recipe =
            recipe_with_config("[config]\nenable_thinking = false\nthinking_budget = 32768\n")
                .unwrap();
        assert_eq!(recipe.config.len(), 2);
        assert_eq!(recipe.config["enable_thinking"], false);
        assert_eq!(recipe.config["thinking_budget"], 32768);
    }

    #[test]
    fn reasoning_effort_is_the_sessions_not_a_recipes() {
        let err = recipe_with_config("[config]\nreasoning_effort = \"high\"\n").unwrap_err();
        assert_eq!(err.key, "config.reasoning_effort");
        // Refused for a build's recipe too: the session's effort would replace it.
        let options = serde_json::from_str(r#"{"reasoning_effort":"low"}"#).unwrap();
        let err = check_options("variant[0].config", &options, true).unwrap_err();
        assert_eq!(err.key, "variant[0].config.reasoning_effort");
    }

    #[test]
    fn empty_config_accepted() {
        let recipe = recipe_with_config("").unwrap();
        assert!(recipe.config.is_empty());
    }

    #[test]
    fn context_and_cache_options_accepted() {
        let recipe = recipe_with_config(
            "[config]\nn_ctx = 131072\nflash_attention = \"enabled\"\nkv_cache_type_k = \"q8_0\"\n",
        )
        .unwrap();
        assert_eq!(recipe.config.len(), 3);
        assert_eq!(recipe.config["n_ctx"], 131072);
        assert_eq!(recipe.config["flash_attention"], "enabled");
    }

    #[test]
    fn load_options_accepted() {
        let recipe = recipe_with_config(
            "[config]\nload_mode = \"mmap\"\nlazy_mode = \"on\"\noverride_tensor = [\"per_layer_token_embd=CPU\"]\n",
        )
        .unwrap();
        assert_eq!(recipe.config.len(), 3);
        assert_eq!(recipe.config["load_mode"], "mmap");
    }

    /// model-recipes / MoE cache fit accepted in a recipe
    #[test]
    fn moe_cache_fit_accepted_in_a_recipe() {
        let recipe = recipe_with_config("[config]\nmoe_cache_fit = true\n").unwrap();
        assert_eq!(recipe.config["moe_cache_fit"], true);
        assert_eq!(
            recipe.effective_options(None).unwrap()["moe_cache_fit"],
            true
        );
    }

    /// model-recipes / MoE cache fit of the wrong type refused
    #[test]
    fn moe_cache_fit_of_the_wrong_type_refused() {
        let error = recipe_with_config("[config]\nmoe_cache_fit = \"auto\"\n").unwrap_err();
        assert_eq!(error.key, "config.moe_cache_fit");
        assert!(error.to_string().contains("true or false"), "{error}");
    }

    /// model-recipes / MoE cache fit in a variant
    #[test]
    fn moe_cache_fit_in_a_variant() {
        let recipe = recipe_with_config(
            "[config]\nmoe_cache_fit = true\n[[variant]]\nid = \"plain\"\nname = \"Plain\"\n[variant.config]\nmoe_cache_fit = false\n",
        )
        .unwrap();
        assert_eq!(
            recipe.effective_options(Some("plain")).unwrap()["moe_cache_fit"],
            false
        );
        assert_eq!(
            recipe.effective_options(None).unwrap()["moe_cache_fit"],
            true
        );
    }

    /// model-recipes / Provider build without the option
    #[test]
    fn provider_build_without_the_option() {
        use crate::provider::{Support, support};
        let recipe = recipe_with_config("[config]\nmoe_cache_fit = true\n").unwrap();
        // The option schema of a provider build that predates `moe_cache_fit`.
        let old = serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "model": {"type": "string"},
                "moe_cache_mib": {"type": ["integer", "null"], "minimum": 0}
            }
        });
        match support(&recipe, None, Some(&old), "p") {
            Support::Unsupported { option, reason } => {
                assert_eq!(option, "moe_cache_fit");
                assert!(reason.contains("moe_cache_fit"), "{reason}");
            }
            other => panic!("{other:?}"),
        }
        let mut new = old.clone();
        new["properties"]["moe_cache_fit"] = serde_json::json!({"type": ["boolean", "null"]});
        assert_eq!(support(&recipe, None, Some(&new), "p"), Support::Supported);
    }

    #[test]
    fn draft_model_without_speculative_refused() {
        let error = Recipe::parse(
            "format = 1\nid = \"r\"\ntitle = \"R\"\n[provider]\nfactory = \"llama_cpp\"\n[model]\nref = \"hf:o/r:m.gguf\"\ndraft = \"hf:o/r:d.gguf\"\n",
        )
        .unwrap_err();
        let text = error.to_string();
        assert!(text.contains("model.draft"), "{text}");
        assert!(text.contains("config.speculative"), "{text}");
    }

    /// A DFlash type takes its draft from `model.draft` like `mtp` does.
    #[test]
    fn draft_model_with_dflash2_type_accepted() {
        for kind in ["dflash", "dflash2"] {
            let recipe = Recipe::parse(&format!(
                "format = 1\nid = \"r\"\ntitle = \"R\"\n[provider]\nfactory = \"llama_cpp\"\n[model]\nref = \"hf:o/r:m.gguf\"\ndraft = \"hf:o/r:d.gguf\"\n[config]\nspeculative = {{ type = \"{kind}\" }}\n"
            ))
            .unwrap_or_else(|e| panic!("{kind}: {e}"));
            assert!(recipe.config.contains_key("speculative"), "{kind}");
        }
    }

    /// `speculative.probabilistic` is a boolean of the speculative table.
    #[test]
    fn probabilistic_speculative_option_accepted() {
        let recipe = Recipe::parse(
            "format = 1\nid = \"r\"\ntitle = \"R\"\n[provider]\nfactory = \"llama_cpp\"\n[model]\nref = \"hf:o/r:m.gguf\"\ndraft = \"hf:o/r:d.gguf\"\n[config]\nspeculative = { type = \"dflash2\", n_max = 7, probabilistic = true }\n[[variant]]\nid = \"match\"\nname = \"Match\"\n[variant.config]\nspeculative = { type = \"dflash2\", probabilistic = false }\n",
        )
        .unwrap();
        assert_eq!(recipe.config["speculative"]["probabilistic"], true);
        let options = recipe.effective_options(None).unwrap();
        assert_eq!(options["speculative"]["probabilistic"], true);
        assert_eq!(options["speculative"]["model"], "hf:o/r:d.gguf");

        let error = recipe_with_config(
            "[config]\nspeculative = { type = \"dflash2\", probabilistic = \"yes\" }\n",
        )
        .unwrap_err();
        assert_eq!(error.key, "config.speculative.probabilistic");
        assert!(error.to_string().contains("true or false"), "{error}");
    }

    #[test]
    fn system_prompt_refused() {
        let error = recipe_with_config("[config]\nsystem = \"You are...\"\n").unwrap_err();
        assert_eq!(error.key, "config.system");
        assert!(error.to_string().contains("cannot set"));
    }

    #[test]
    fn file_path_option_refused() {
        let error = recipe_with_config("[config]\nmmproj_path = \"/tmp/x.gguf\"\n").unwrap_err();
        assert_eq!(error.key, "config.mmproj_path");
        // The revision of the files is `[model] revision`.
        let error = recipe_with_config("[config]\nrevision = \"main\"\n").unwrap_err();
        assert_eq!(error.key, "config.revision");
    }

    #[test]
    fn draft_model_path_inside_speculative_refused() {
        let error = recipe_with_config(
            "[config]\nspeculative = { type = \"mtp\", model = \"/tmp/draft.gguf\" }\n",
        )
        .unwrap_err();
        assert_eq!(error.key, "config.speculative.model");
    }

    fn build_recipe_with_config(config: &str) -> Result<Recipe, RecipeError> {
        Recipe::parse(&format!(
            "format = 1\nid = \"r\"\ntitle = \"R\"\n[provider]\nfactory = \"llama_cpp+club3090\"\n[model]\nref = \"hf:o/r:m.gguf\"\n{config}"
        ))
    }

    #[test]
    fn unknown_option_in_a_base_recipe_refused() {
        let error = recipe_with_config("[config]\ndspark_window = 4\n").unwrap_err();
        assert_eq!(error.key, "config.dspark_window");
    }

    #[test]
    fn build_option_accepted_in_a_build_recipe() {
        let recipe = build_recipe_with_config(
            "[config]\ndspark_window = 4\nspeculative = { type = \"draft-dspark\", window = 2 }\n[[variant]]\nid = \"v\"\nname = \"V\"\n[variant.config]\ndspark_window = 8\n",
        )
        .unwrap();
        assert_eq!(recipe.config["dspark_window"], 4);
        assert_eq!(recipe.variants[0].config["dspark_window"], 8);
        assert_eq!(recipe.provider.build(), Some("club3090"));
        // Allowed keys keep their types in a build recipe.
        let error = build_recipe_with_config("[config]\nn_ctx = \"big\"\n").unwrap_err();
        assert_eq!(error.key, "config.n_ctx");
    }

    #[test]
    fn refused_option_in_a_build_recipe() {
        for key in [
            "system = \"You are\"",
            "n_threads = 4",
            "devices = [\"CUDA0\"]",
        ] {
            let error = build_recipe_with_config(&format!("[config]\n{key}\n")).unwrap_err();
            let name = key.split(' ').next().unwrap();
            assert_eq!(error.key, format!("config.{name}"));
            assert!(error.to_string().contains("cannot set"));
        }
        let error = build_recipe_with_config(
            "[config]\nspeculative = { type = \"mtp\", model = \"/tmp/d.gguf\" }\n",
        )
        .unwrap_err();
        assert_eq!(error.key, "config.speculative.model");
    }

    #[test]
    fn wrong_value_type_refused() {
        let error = recipe_with_config("[config]\nn_ctx = \"big\"\n").unwrap_err();
        assert_eq!(error.key, "config.n_ctx");
    }
}
