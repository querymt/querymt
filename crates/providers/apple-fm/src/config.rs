//! Provider configuration (`[providers.config]` / `[agent.parameters]`) and its validation.

use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MODEL_SYSTEM: &str = "system";
pub const MODEL_CONTENT_TAGGING: &str = "content-tagging";
pub const MODELS: [&str; 2] = [MODEL_SYSTEM, MODEL_CONTENT_TAGGING];
pub const DEFAULT_WAIT_TIMEOUT_SECS: u64 = 300;
pub const WAIT_TIMEOUT_RANGE: std::ops::RangeInclusive<u64> = 1..=86400;
pub const DEFAULT_SPOTLIGHT_LIMIT: u32 = 25;
pub const SPOTLIGHT_LIMIT_RANGE: std::ops::RangeInclusive<u32> = 1..=100;

fn default_model() -> String {
    MODEL_SYSTEM.to_owned()
}

/// `sampling = "greedy"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GreedyMode {
    Greedy,
}

/// `sampling = { top_k = 40, seed = 1 }` or `{ top_p = 0.9, seed = 1 }`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SamplingParams {
    /// Sample from the `top_k` most likely tokens (integer >= 1).
    pub top_k: Option<i64>,
    /// Nucleus sampling threshold, in (0, 1].
    pub top_p: Option<f64>,
    /// Seed for reproducible sampling.
    pub seed: Option<u64>,
}

/// Sampling strategy: `"greedy"`, or top-k / top-p with an optional seed.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum SamplingConfig {
    Greedy(GreedyMode),
    Params(SamplingParams),
}

/// Structured output format (same shape as the builder's `schema()`).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JsonSchemaConfig {
    pub name: String,
    pub description: Option<String>,
    /// JSON Schema the response must match. Without it, output is free text.
    pub schema: Option<Value>,
    pub strict: Option<bool>,
}

/// `[spotlight]`: lets the model search the local Spotlight index (macOS 27+).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpotlightConfig {
    /// Directories to search (at least one; `~` is expanded; each must exist).
    pub scopes: Vec<String>,
    /// Maximum results per search, 1 to 100 (default 25).
    pub limit: Option<i64>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AppleFmConfig {
    /// `system` (default) or `content-tagging`.
    #[serde(default = "default_model")]
    pub model: String,
    /// Local Apple adapter file loaded onto the `system` model (`~` is expanded).
    pub adapter_path: Option<String>,
    /// Sampling temperature (finite, >= 0).
    pub temperature: Option<f64>,
    /// `"greedy"`, `{ top_k, seed }` or `{ top_p, seed }`; omitted means the framework default.
    pub sampling: Option<SamplingConfig>,
    /// Maximum tokens to generate (>= 1). A per-request `max_tokens` overrides it.
    pub max_tokens: Option<i64>,
    /// Constrains every response to this JSON Schema.
    pub json_schema: Option<JsonSchemaConfig>,
    /// Wait for a model that is still downloading instead of failing (default false).
    #[serde(default)]
    pub wait_until_ready: bool,
    /// How long a request waits for the model, 1 to 86400 seconds (default 300).
    pub wait_timeout_secs: Option<i64>,
    /// Search the local Spotlight index during generation (needs macOS 27+).
    pub spotlight: Option<SpotlightConfig>,
    /// System prompt, used as the model's instructions. Set by the builder's `system()`.
    #[serde(
        default,
        deserialize_with = "querymt::params::deserialize_system_vec",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[schemars(schema_with = "querymt::params::schema_for_system_prompts")]
    pub system: Vec<String>,
}

/// Validated sampling mode.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Sampling {
    Greedy,
    TopK { k: u32, seed: Option<u64> },
    TopP { p: f64, seed: Option<u64> },
}

/// Validated Spotlight settings with expanded scope paths.
#[derive(Debug, Clone, PartialEq)]
pub struct Spotlight {
    pub scopes: Vec<PathBuf>,
    pub limit: u32,
}

/// A config after `validate()`: ranges checked, paths expanded.
#[derive(Debug, Clone)]
pub struct ValidConfig {
    pub model: String,
    pub adapter_path: Option<PathBuf>,
    pub temperature: Option<f64>,
    pub sampling: Option<Sampling>,
    pub max_tokens: Option<u32>,
    pub wait_until_ready: bool,
    pub wait_timeout_secs: u64,
    pub spotlight: Option<Spotlight>,
}

/// Expands a leading `~` or `~/` with `home`. Other paths are returned unchanged.
pub fn expand_tilde(path: &str, home: Option<&Path>) -> PathBuf {
    match (path, home) {
        ("~", Some(home)) => home.to_path_buf(),
        (p, Some(home)) if p.starts_with("~/") => home.join(&p[2..]),
        _ => PathBuf::from(path),
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

impl AppleFmConfig {
    /// Checks ranges, paths and key combinations. Errors name the offending key.
    pub fn validate(&self) -> Result<ValidConfig, String> {
        self.validate_with_home(home_dir().as_deref())
    }

    pub(crate) fn validate_with_home(&self, home: Option<&Path>) -> Result<ValidConfig, String> {
        if !MODELS.contains(&self.model.as_str()) {
            return Err(format!(
                "model: unknown model {:?}; accepted models are {}",
                self.model,
                MODELS.join(", ")
            ));
        }

        let adapter_path = match &self.adapter_path {
            None => None,
            Some(raw) => {
                if self.model != MODEL_SYSTEM {
                    return Err(format!(
                        "adapter_path: adapters apply only to the `{MODEL_SYSTEM}` model, \
                         not `{}`",
                        self.model
                    ));
                }
                let path = expand_tilde(raw, home);
                if !path.exists() {
                    return Err(format!(
                        "adapter_path: file does not exist: {}",
                        path.display()
                    ));
                }
                Some(path)
            }
        };

        if let Some(t) = self.temperature
            && !(t.is_finite() && t >= 0.0)
        {
            return Err(format!(
                "temperature: must be a finite number >= 0, got {t}"
            ));
        }

        let max_tokens = match self.max_tokens {
            None => None,
            Some(n) if (1..=i64::from(u32::MAX)).contains(&n) => Some(n as u32),
            Some(n) => return Err(format!("max_tokens: must be an integer >= 1, got {n}")),
        };

        let sampling = match &self.sampling {
            None => None,
            Some(SamplingConfig::Greedy(_)) => Some(Sampling::Greedy),
            Some(SamplingConfig::Params(p)) => Some(match (p.top_k, p.top_p) {
                (Some(_), Some(_)) => {
                    return Err("sampling: only one of `top_k` and `top_p` may be set".to_owned());
                }
                (None, None) => {
                    return Err("sampling: set `top_k` or `top_p`, or use \"greedy\"".to_owned());
                }
                (Some(k), None) => {
                    if !(1..=i64::from(u32::MAX)).contains(&k) {
                        return Err(format!("sampling.top_k: must be an integer >= 1, got {k}"));
                    }
                    Sampling::TopK {
                        k: k as u32,
                        seed: p.seed,
                    }
                }
                (None, Some(top_p)) => {
                    if !(top_p.is_finite() && top_p > 0.0 && top_p <= 1.0) {
                        return Err(format!(
                            "sampling.top_p: must be in the range (0, 1], got {top_p}"
                        ));
                    }
                    Sampling::TopP {
                        p: top_p,
                        seed: p.seed,
                    }
                }
            }),
        };

        let wait_timeout_secs = match self.wait_timeout_secs {
            None => DEFAULT_WAIT_TIMEOUT_SECS,
            Some(n) => match u64::try_from(n)
                .ok()
                .filter(|v| WAIT_TIMEOUT_RANGE.contains(v))
            {
                Some(v) => v,
                None => {
                    return Err(format!(
                        "wait_timeout_secs: must be in the range {} to {}, got {n}",
                        WAIT_TIMEOUT_RANGE.start(),
                        WAIT_TIMEOUT_RANGE.end()
                    ));
                }
            },
        };

        let spotlight = match &self.spotlight {
            None => None,
            Some(s) => {
                if s.scopes.is_empty() {
                    return Err("spotlight.scopes: at least one directory is required".to_owned());
                }
                let mut scopes = Vec::with_capacity(s.scopes.len());
                for raw in &s.scopes {
                    let path = expand_tilde(raw, home);
                    if !path.is_dir() {
                        return Err(format!(
                            "spotlight.scopes: not an existing directory: {}",
                            path.display()
                        ));
                    }
                    scopes.push(path);
                }
                let limit = match s.limit {
                    None => DEFAULT_SPOTLIGHT_LIMIT,
                    Some(n) => match u32::try_from(n)
                        .ok()
                        .filter(|v| SPOTLIGHT_LIMIT_RANGE.contains(v))
                    {
                        Some(v) => v,
                        None => {
                            return Err(format!(
                                "spotlight.limit: must be in the range {} to {}, got {n}",
                                SPOTLIGHT_LIMIT_RANGE.start(),
                                SPOTLIGHT_LIMIT_RANGE.end()
                            ));
                        }
                    },
                };
                Some(Spotlight { scopes, limit })
            }
        };

        Ok(ValidConfig {
            model: self.model.clone(),
            adapter_path,
            temperature: self.temperature,
            sampling,
            max_tokens,
            wait_until_ready: self.wait_until_ready,
            wait_timeout_secs,
            spotlight,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(value: Value) -> Result<AppleFmConfig, serde_json::Error> {
        serde_json::from_value(value)
    }

    fn err(value: Value) -> String {
        parse(value).unwrap().validate().unwrap_err()
    }

    #[test]
    fn model_defaults_to_system() {
        let cfg = parse(json!({})).unwrap();
        assert_eq!(cfg.model, "system");
        let valid = cfg.validate().unwrap();
        assert_eq!(valid.model, "system");
        assert_eq!(valid.wait_timeout_secs, 300);
        assert!(!valid.wait_until_ready);
        assert!(valid.temperature.is_none() && valid.sampling.is_none());
        assert!(valid.max_tokens.is_none() && valid.spotlight.is_none());
    }

    #[test]
    fn accepted_values_parse_for_every_key() {
        let dir = tempfile::tempdir().unwrap();
        let adapter = dir.path().join("a.fmadapter");
        std::fs::write(&adapter, b"x").unwrap();
        let cfg = parse(json!({
            "model": "system",
            "adapter_path": adapter,
            "temperature": 0.0,
            "sampling": {"top_k": 40, "seed": 7},
            "max_tokens": 500,
            "json_schema": {"name": "out", "description": "d", "schema": {"type": "object"}, "strict": true},
            "wait_until_ready": true,
            "wait_timeout_secs": 86400,
            "spotlight": {"scopes": [dir.path()], "limit": 100},
            "system": ["Be brief.", {"text": "Be kind."}],
        }))
        .unwrap();
        let valid = cfg.validate().unwrap();
        assert_eq!(valid.adapter_path.as_deref(), Some(adapter.as_path()));
        assert_eq!(
            valid.sampling,
            Some(Sampling::TopK {
                k: 40,
                seed: Some(7)
            })
        );
        assert_eq!(valid.max_tokens, Some(500));
        assert_eq!(valid.wait_timeout_secs, 86400);
        assert!(valid.wait_until_ready);
        assert_eq!(valid.spotlight.unwrap().limit, 100);
        assert_eq!(cfg.system, ["Be brief.", "Be kind."]);

        let tagging = parse(json!({"model": "content-tagging", "sampling": "greedy"})).unwrap();
        assert_eq!(tagging.validate().unwrap().sampling, Some(Sampling::Greedy));
        let top_p = parse(json!({"sampling": {"top_p": 1.0}})).unwrap();
        assert_eq!(
            top_p.validate().unwrap().sampling,
            Some(Sampling::TopP { p: 1.0, seed: None })
        );
    }

    #[test]
    fn unknown_model_rejected() {
        let msg = err(json!({"model": "gpt-4o"}));
        assert!(msg.contains("model") && msg.contains("gpt-4o"), "{msg}");
        assert!(
            msg.contains("system") && msg.contains("content-tagging"),
            "{msg}"
        );
    }

    #[test]
    fn missing_adapter_file_rejected() {
        let msg = err(json!({"adapter_path": "/definitely/not/here.fmadapter"}));
        assert!(msg.contains("adapter_path") && msg.contains("/definitely/not/here.fmadapter"));
    }

    #[test]
    fn adapter_with_content_tagging_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let adapter = dir.path().join("a.fmadapter");
        std::fs::write(&adapter, b"x").unwrap();
        let msg = err(json!({"model": "content-tagging", "adapter_path": adapter}));
        assert!(
            msg.contains("adapters apply only to the `system` model"),
            "{msg}"
        );
    }

    #[test]
    fn adapter_tilde_is_expanded() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.fmadapter"), b"x").unwrap();
        let cfg = parse(json!({"adapter_path": "~/a.fmadapter"})).unwrap();
        let valid = cfg.validate_with_home(Some(dir.path())).unwrap();
        assert_eq!(valid.adapter_path.unwrap(), dir.path().join("a.fmadapter"));
    }

    #[test]
    fn unknown_provider_key_rejected() {
        let e = parse(json!({"top_k": 40})).unwrap_err().to_string();
        assert!(e.contains("top_k"), "{e}");
    }

    #[test]
    fn wait_timeout_out_of_range() {
        for bad in [0, -1, 86401] {
            let msg = err(json!({"wait_timeout_secs": bad}));
            assert!(
                msg.contains("wait_timeout_secs") && msg.contains("1 to 86400"),
                "{msg}"
            );
        }
    }

    #[test]
    fn top_p_out_of_range_rejected() {
        for bad in [json!(1.5), json!(0.0), json!(-0.1)] {
            let msg = err(json!({"sampling": {"top_p": bad}}));
            assert!(
                msg.contains("sampling.top_p") && msg.contains("(0, 1]"),
                "{msg}"
            );
        }
    }

    #[test]
    fn top_k_below_one_rejected() {
        let msg = err(json!({"sampling": {"top_k": 0}}));
        assert!(msg.contains("sampling.top_k"), "{msg}");
    }

    #[test]
    fn both_top_k_and_top_p_rejected() {
        let msg = err(json!({"sampling": {"top_k": 40, "top_p": 0.9}}));
        assert!(msg.contains("only one of `top_k` and `top_p`"), "{msg}");
    }

    #[test]
    fn negative_temperature_rejected() {
        let msg = err(json!({"temperature": -0.5}));
        assert!(msg.contains("temperature"), "{msg}");
    }

    #[test]
    fn max_tokens_below_one_rejected() {
        let msg = err(json!({"max_tokens": 0}));
        assert!(msg.contains("max_tokens"), "{msg}");
    }

    #[test]
    fn spotlight_without_a_scope_rejected() {
        let msg = err(json!({"spotlight": {"scopes": []}}));
        assert!(msg.contains("spotlight.scopes"), "{msg}");
    }

    #[test]
    fn spotlight_scope_missing_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f.txt");
        std::fs::write(&file, b"x").unwrap();
        for bad in [dir.path().join("nope"), file] {
            let msg = err(json!({"spotlight": {"scopes": [bad]}}));
            assert!(
                msg.contains("spotlight.scopes") && msg.contains(&bad.display().to_string()),
                "{msg}"
            );
        }
    }

    #[test]
    fn spotlight_limit_out_of_range() {
        let dir = tempfile::tempdir().unwrap();
        for bad in [0, 101] {
            let msg = err(json!({"spotlight": {"scopes": [dir.path()], "limit": bad}}));
            assert!(
                msg.contains("spotlight.limit") && msg.contains("1 to 100"),
                "{msg}"
            );
        }
        let ok = parse(json!({"spotlight": {"scopes": [dir.path()]}}))
            .unwrap()
            .validate()
            .unwrap();
        assert_eq!(ok.spotlight.unwrap().limit, 25);
    }

    /// Every ```toml block in the docs page marked `# apple_fm-example` must parse as a
    /// provider config (the `[providers.config]` tables) and validate.
    #[test]
    fn docs_example_config_parses() {
        let doc = include_str!("../../../../docs/docs/plugins/apple_fm.md");
        let mut examples = 0;
        for block in doc.split("```toml").skip(1) {
            let body = block.split("```").next().unwrap();
            if !body.contains("# apple_fm-example") {
                continue;
            }
            examples += 1;
            let parsed: toml::Table = toml::from_str(body).unwrap();
            let config = parsed
                .get("providers")
                .map(|p| match p {
                    toml::Value::Array(items) => items[0].get("config").unwrap().clone(),
                    other => other.get("config").unwrap().clone(),
                })
                .expect("example has [providers.config]");
            let value: Value = serde_json::to_value(config).unwrap();
            let cfg: AppleFmConfig = serde_json::from_value(value).unwrap();
            cfg.validate()
                .unwrap_or_else(|e| panic!("example does not validate: {e}"));
        }
        assert!(
            examples >= 2,
            "the page must hold the plain and the spotlight example"
        );
    }

    #[test]
    fn config_schema_lists_every_key() {
        let schema = serde_json::to_value(schemars::schema_for!(AppleFmConfig)).unwrap();
        let props = schema["properties"].as_object().unwrap();
        for key in [
            "model",
            "adapter_path",
            "temperature",
            "sampling",
            "max_tokens",
            "json_schema",
            "wait_until_ready",
            "wait_timeout_secs",
            "spotlight",
            "system",
        ] {
            assert!(props.contains_key(key), "schema lacks {key}");
        }
    }
}
