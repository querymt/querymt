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
    ("mmproj_use_gpu", Kind::Bool),
    ("speculative", Kind::Speculative),
];

/// Keys of the `speculative` table. `model` is deliberately absent: the draft model is
/// `model.draft` of the recipe.
pub const SPECULATIVE_KEYS: &[(&str, Kind)] = &[
    ("type", Kind::Str),
    ("n_max", Kind::UInt),
    ("n_min", Kind::UInt),
    ("p_min", Kind::Float),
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
pub fn check_options(path: &str, options: &Map<String, Value>) -> Result<(), RecipeError> {
    for (key, value) in options {
        let full = format!("{path}.{key}");
        let Some(kind) = kind_of(key) else {
            return Err(RecipeError::new(full, "recipes cannot set this option"));
        };
        if !kind.accepts(value) {
            return Err(RecipeError::new(
                full,
                format!("must be {}", kind.expected()),
            ));
        }
        if kind == Kind::Speculative {
            check_speculative(&full, value)?;
        }
    }
    Ok(())
}

fn check_speculative(path: &str, value: &Value) -> Result<(), RecipeError> {
    let Some(table) = value.as_object() else {
        return Ok(());
    };
    for (key, value) in table {
        let full = format!("{path}.{key}");
        let Some((_, kind)) = SPECULATIVE_KEYS.iter().find(|(name, _)| name == key) else {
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
            "format = 1\nid = \"r\"\ntitle = \"R\"\n[model]\nprovider = \"llama_cpp\"\nref = \"hf:o/r:m.gguf\"\n{config}"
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

    #[test]
    fn draft_model_without_speculative_refused() {
        let error = Recipe::parse(
            "format = 1\nid = \"r\"\ntitle = \"R\"\n[model]\nprovider = \"llama_cpp\"\nref = \"hf:o/r:m.gguf\"\ndraft = \"hf:o/r:d.gguf\"\n",
        )
        .unwrap_err();
        let text = error.to_string();
        assert!(text.contains("model.draft"), "{text}");
        assert!(text.contains("config.speculative"), "{text}");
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
    }

    #[test]
    fn draft_model_path_inside_speculative_refused() {
        let error = recipe_with_config(
            "[config]\nspeculative = { type = \"mtp\", model = \"/tmp/draft.gguf\" }\n",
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
