//! The recipe document: types, limits and validation.

use std::fmt;

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::allowed;

/// Largest recipe document, in bytes.
pub const MAX_DOCUMENT_BYTES: usize = 32 * 1024;
/// The document format this build reads.
pub const FORMAT: i64 = 1;
/// The only provider base recipes are defined for.
pub const PROVIDER: &str = "llama_cpp";
/// The format 1 snapshot and standalone GGUF factory.
pub const VLLM_PROVIDER: &str = "vllm_cpp";
/// Prefix of the model part of a recipe model id: `<provider>/recipe:<id>[@<variant>]`.
pub const MODEL_PREFIX: &str = "recipe:";

/// A recipe is invalid, or cannot be used as asked. `key` names the offending key (`model.ref`,
/// `config.n_ctx`); it is empty when no single key is at fault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecipeError {
    pub key: String,
    pub message: String,
}

impl RecipeError {
    pub fn new(key: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            message: message.into(),
        }
    }

    pub fn general(message: impl Into<String>) -> Self {
        Self::new("", message)
    }
}

impl fmt::Display for RecipeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.key.is_empty() {
            f.write_str(&self.message)
        } else {
            write!(f, "`{}`: {}", self.key, self.message)
        }
    }
}

impl std::error::Error for RecipeError {}

/// How far a recipe is trusted. Declared best first, so the derived order ranks recipes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Status {
    Production,
    Caveats,
    Experimental,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Production => "production",
            Status::Caveats => "caveats",
            Status::Experimental => "experimental",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "production" => Some(Status::Production),
            "caveats" => Some(Status::Caveats),
            "experimental" => Some(Status::Experimental),
            _ => None,
        }
    }
}

/// One file of a Hugging Face repository: `hf:<owner>/<repo>:<path>`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HfFile {
    pub repo: String,
    pub path: String,
}

impl HfFile {
    /// Parse `value`, naming `key` in errors. `gguf` requires the path to end in `.gguf`.
    pub fn parse(key: &str, value: &str, gguf: bool) -> Result<Self, RecipeError> {
        let wanted = "must be a Hugging Face file `hf:<owner>/<repo>:<path>`";
        let Some(rest) = value.strip_prefix("hf:") else {
            return Err(RecipeError::new(key, wanted));
        };
        let Some((repo, path)) = rest.split_once(':') else {
            return Err(RecipeError::new(key, wanted));
        };
        if !valid_hf_repo(repo)
            || path.is_empty()
            || path.starts_with('/')
            || path.ends_with('/')
            || path.contains(':')
            || path.split('/').any(|s| s.is_empty() || s == "..")
        {
            return Err(RecipeError::new(key, wanted));
        }
        if gguf && !path.ends_with(".gguf") {
            return Err(RecipeError::new(
                key,
                format!("must name a file ending in `.gguf`, as `hf:{repo}:<file>.gguf`"),
            ));
        }
        Ok(Self {
            repo: repo.to_string(),
            path: path.to_string(),
        })
    }

    /// `hf:<repo>:<path>`, the id a cached file of this kind has in the model list.
    pub fn canonical(&self) -> String {
        querymt_provider_common::canonical_id_from_hf(&self.repo, &self.path)
    }

    /// The provider-common reference, at `revision`.
    pub fn to_ref(&self, revision: Option<&str>) -> querymt_provider_common::HfFileRef {
        let file = querymt_provider_common::HfFileRef::new(&self.repo, &self.path);
        match revision {
            Some(revision) => file.with_revision(revision),
            None => file,
        }
    }
}

fn valid_hf_repo(repo: &str) -> bool {
    repo.split_once('/').is_some_and(|(owner, name)| {
        let part = |s: &str| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        };
        part(owner) && part(name)
    })
}

/// The primary model artifact of a recipe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelArtifact {
    File(HfFile),
    Snapshot(String),
}

impl ModelArtifact {
    /// A file reference, if this is not a snapshot.
    pub fn file(&self) -> Option<&HfFile> {
        match self {
            Self::File(file) => Some(file),
            Self::Snapshot(_) => None,
        }
    }

    /// The repository, for either model form.
    pub fn repo(&self) -> &str {
        match self {
            Self::File(file) => &file.repo,
            Self::Snapshot(repo) => repo,
        }
    }

    /// The file path or, for a snapshot, the repository itself.
    pub fn display_name(&self) -> &str {
        match self {
            Self::File(file) => &file.path,
            Self::Snapshot(repo) => repo,
        }
    }

    /// The canonical recipe reference including its `hf:` prefix.
    pub fn canonical(&self) -> String {
        match self {
            Self::File(file) => file.canonical(),
            Self::Snapshot(repo) => format!("hf:{repo}"),
        }
    }
}

/// A pinned provider build (`provider.artifact` and its companions).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pin {
    /// `oci://<registry>/<repository>@sha256:<64 hex digits>`.
    pub artifact: String,
    /// `native` or `wasm`.
    pub kind: String,
    /// At most one feature tag.
    pub features: Vec<String>,
    /// A GitHub repository `<owner>/<name>` the artifact is signed by.
    pub signer: Option<String>,
}

impl Pin {
    /// The digest of the artifact, `sha256:<64 hex digits>`.
    pub fn digest(&self) -> &str {
        self.artifact
            .rsplit_once('@')
            .map(|(_, digest)| digest)
            .unwrap_or_default()
    }

    /// The first 12 hex digits of the digest.
    pub fn short_digest(&self) -> &str {
        let digest = self.digest();
        let hex = digest.strip_prefix("sha256:").unwrap_or(digest);
        &hex[..hex.len().min(12)]
    }
}

/// The `[provider]` table: the provider type the recipe is for, and an optional pinned build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSpec {
    /// `<base>` or `<base>+<build>`.
    pub factory: String,
    pub pin: Option<Pin>,
}

impl ProviderSpec {
    /// The base of the provider type.
    pub fn base(&self) -> &str {
        querymt_utils::provider_type::provider_base(&self.factory)
    }

    /// The build of the provider type, if it names one.
    pub fn build(&self) -> Option<&str> {
        self.factory.split_once('+').map(|(_, build)| build)
    }
}

/// The `[model]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSpec {
    pub model: ModelArtifact,
    pub mmproj: Option<HfFile>,
    pub shards: Vec<HfFile>,
    pub draft: Option<HfFile>,
    pub revision: Option<String>,
    pub size_bytes: Option<u64>,
}

/// The `[requires]` table.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Requires {
    pub vram_gb: Option<f64>,
    pub gpus: u32,
    pub ram_gb: Option<f64>,
}

/// A `[[variant]]` entry.
#[derive(Debug, Clone, PartialEq)]
pub struct Variant {
    pub id: String,
    pub name: String,
    pub config: Map<String, Value>,
}

/// A `[[measured]]` entry.
#[derive(Debug, Clone, PartialEq)]
pub struct Measured {
    pub hardware: String,
    pub date: Option<String>,
    pub vram_mib: Option<u64>,
    pub tokens_per_second: Option<f64>,
    pub note: Option<String>,
}

/// A valid recipe.
#[derive(Debug, Clone, PartialEq)]
pub struct Recipe {
    pub id: String,
    pub title: String,
    pub source: Option<String>,
    pub author: Option<String>,
    pub license: Option<String>,
    pub status: Status,
    pub caveats: Vec<String>,
    pub provider: ProviderSpec,
    pub model: ModelSpec,
    pub config: Map<String, Value>,
    pub variants: Vec<Variant>,
    pub requires: Option<Requires>,
    pub measured: Vec<Measured>,
    /// The document this recipe was read from, byte for byte.
    pub raw: String,
    /// SHA-256 of `raw`, lowercase hex.
    pub digest: String,
}

const TOP_KEYS: &[&str] = &[
    "format", "id", "title", "source", "author", "license", "status", "caveats", "provider",
    "model", "config", "variant", "requires", "measured",
];

/// SHA-256 of `bytes` as lowercase hex.
pub fn digest_of(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Whether `id` is a valid recipe or variant id.
pub fn valid_id(id: &str) -> bool {
    let mut chars = id.chars();
    id.len() <= 64
        && chars
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
}

const ID_RULE: &str =
    "must be 1-64 characters from a-z, 0-9, '.', '_' and '-', starting with a letter or digit";

/// Split the model part of a recipe model id (`recipe:<id>[@<variant>]`).
pub fn parse_model_selector(model: &str) -> Option<(&str, Option<&str>)> {
    let rest = model.strip_prefix(MODEL_PREFIX)?;
    match rest.split_once('@') {
        Some((id, variant)) => Some((id, Some(variant))),
        None => Some((rest, None)),
    }
}

/// The model part of a recipe model id.
pub fn model_selector(id: &str, variant: Option<&str>) -> String {
    match variant {
        Some(variant) => format!("{MODEL_PREFIX}{id}@{variant}"),
        None => format!("{MODEL_PREFIX}{id}"),
    }
}

// ---- table helpers -------------------------------------------------------------------------

type Table = toml::Table;

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_string()
    } else {
        format!("{path}.{key}")
    }
}

fn expect_no_keys(table: &Table, path: &str) -> Result<(), RecipeError> {
    match table.keys().next() {
        Some(key) => Err(RecipeError::new(
            join(path, key),
            "is not a key of the recipe format",
        )),
        None => Ok(()),
    }
}

fn take_string(
    table: &mut Table,
    path: &str,
    key: &str,
    min: usize,
    max: usize,
) -> Result<Option<String>, RecipeError> {
    let Some(value) = table.remove(key) else {
        return Ok(None);
    };
    let full = join(path, key);
    let toml::Value::String(text) = value else {
        return Err(RecipeError::new(full, "must be a string"));
    };
    let len = text.chars().count();
    if len < min || len > max {
        return Err(RecipeError::new(
            full,
            format!("must be {min}-{max} characters"),
        ));
    }
    Ok(Some(text))
}

fn require<T>(value: Option<T>, path: &str, key: &str) -> Result<T, RecipeError> {
    value.ok_or_else(|| RecipeError::new(join(path, key), "is required"))
}

fn number(value: &toml::Value) -> Option<f64> {
    match value {
        toml::Value::Float(f) => Some(*f),
        toml::Value::Integer(i) => Some(*i as f64),
        _ => None,
    }
}

fn take_positive_number(
    table: &mut Table,
    path: &str,
    key: &str,
) -> Result<Option<f64>, RecipeError> {
    let Some(value) = table.remove(key) else {
        return Ok(None);
    };
    match number(&value) {
        Some(n) if n > 0.0 && n.is_finite() => Ok(Some(n)),
        _ => Err(RecipeError::new(
            join(path, key),
            "must be a number above 0",
        )),
    }
}

fn take_positive_int(table: &mut Table, path: &str, key: &str) -> Result<Option<u64>, RecipeError> {
    let Some(value) = table.remove(key) else {
        return Ok(None);
    };
    match value {
        toml::Value::Integer(i) if i > 0 => Ok(Some(i as u64)),
        _ => Err(RecipeError::new(
            join(path, key),
            "must be an integer above 0",
        )),
    }
}

fn take_table(table: &mut Table, path: &str, key: &str) -> Result<Option<Table>, RecipeError> {
    match table.remove(key) {
        None => Ok(None),
        Some(toml::Value::Table(t)) => Ok(Some(t)),
        Some(_) => Err(RecipeError::new(join(path, key), "must be a table")),
    }
}

fn take_tables(table: &mut Table, key: &str) -> Result<Vec<Table>, RecipeError> {
    match table.remove(key) {
        None => Ok(Vec::new()),
        Some(toml::Value::Array(items)) => items
            .into_iter()
            .enumerate()
            .map(|(i, item)| match item {
                toml::Value::Table(t) => Ok(t),
                _ => Err(RecipeError::new(format!("{key}[{i}]"), "must be a table")),
            })
            .collect(),
        Some(_) => Err(RecipeError::new(key, "must be an array of tables")),
    }
}

fn take_options(
    table: &mut Table,
    path: &str,
    key: &str,
    provider: &ProviderSpec,
) -> Result<Option<Map<String, Value>>, RecipeError> {
    let Some(config) = take_table(table, path, key)? else {
        return Ok(None);
    };
    let full = join(path, key);
    let value = serde_json::to_value(toml::Value::Table(config))
        .map_err(|e| RecipeError::new(&full, e.to_string()))?;
    let Value::Object(map) = value else {
        return Err(RecipeError::new(full, "must be a table"));
    };
    if provider.base() == VLLM_PROVIDER {
        allowed::check_vllm_options(&full, &map)?;
    } else {
        allowed::check_options(&full, &map, provider.build().is_some())?;
    }
    Ok(Some(map))
}

fn parse_provider(table: &mut Table) -> Result<ProviderSpec, RecipeError> {
    let mut provider = take_table(table, "", "provider")?.ok_or_else(|| {
        RecipeError::new(
            "provider.factory",
            "is required: a [provider] table with `factory`, for example \"llama_cpp\"",
        )
    })?;
    let factory = require(
        take_string(&mut provider, "provider", "factory", 1, 80)?,
        "provider",
        "factory",
    )?;
    let parsed = querymt_utils::provider_type::split_provider_type(&factory).map_err(|_| {
        RecipeError::new(
            "provider.factory",
            format!(
                "`{factory}` is not a provider type; use `<base>` or `<base>+<build>`, for example `{PROVIDER}` or `{PROVIDER}+club3090`"
            ),
        )
    })?;
    if !matches!(parsed.base, PROVIDER | VLLM_PROVIDER) {
        return Err(RecipeError::new(
            "provider.factory",
            format!(
                "base `{}` is not supported; use `{PROVIDER}` or `{VLLM_PROVIDER}`",
                parsed.base
            ),
        ));
    }
    let artifact = take_string(&mut provider, "provider", "artifact", 1, 1024)?;
    let kind = take_string(&mut provider, "provider", "kind", 1, 16)?;
    let signer = take_string(&mut provider, "provider", "signer", 1, 200)?;
    let features = match provider.remove("features") {
        None => None,
        Some(toml::Value::Array(items)) => {
            let mut out = Vec::new();
            for (i, item) in items.into_iter().enumerate() {
                match item {
                    toml::Value::String(s) if !s.is_empty() => out.push(s),
                    _ => {
                        return Err(RecipeError::new(
                            format!("provider.features[{i}]"),
                            "must be a non-empty string",
                        ));
                    }
                }
            }
            if out.len() > 1 {
                return Err(RecipeError::new(
                    "provider.features",
                    "may name at most one feature",
                ));
            }
            Some(out)
        }
        Some(_) => {
            return Err(RecipeError::new(
                "provider.features",
                "must be an array of strings",
            ));
        }
    };
    expect_no_keys(&provider, "provider")?;
    let Some(artifact) = artifact else {
        for (key, present) in [
            ("kind", kind.is_some()),
            ("features", features.is_some()),
            ("signer", signer.is_some()),
        ] {
            if present {
                return Err(RecipeError::new(
                    format!("provider.{key}"),
                    "needs `provider.artifact`",
                ));
            }
        }
        return Ok(ProviderSpec { factory, pin: None });
    };
    check_pinned_artifact(&artifact)?;
    let kind = kind.unwrap_or_else(|| "native".to_string());
    if !matches!(kind.as_str(), "native" | "wasm") {
        return Err(RecipeError::new(
            "provider.kind",
            format!("`{kind}` is not valid; use native or wasm"),
        ));
    }
    if let Some(signer) = &signer {
        let ok = signer.split_once('/').is_some_and(|(owner, name)| {
            let part = |p: &str| {
                !p.is_empty()
                    && p.chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            };
            part(owner) && part(name)
        });
        if !ok {
            return Err(RecipeError::new(
                "provider.signer",
                "must be a GitHub repository `<owner>/<name>`",
            ));
        }
    }
    Ok(ProviderSpec {
        factory,
        pin: Some(Pin {
            artifact,
            kind,
            features: features.unwrap_or_default(),
            signer,
        }),
    })
}

/// `oci://<registry>/<repository>@sha256:<64 hex digits>`, checked by
/// `ProviderConfig::parse_pinned_reference`, the rule profile pins use (design D15).
fn check_pinned_artifact(artifact: &str) -> Result<(), RecipeError> {
    use querymt::plugin::host::{PinnedReferenceError as E, ProviderConfig};
    let message = match ProviderConfig::parse_pinned_reference(artifact) {
        Ok(_) => return Ok(()),
        Err(E::NotOci) => "must be `oci://<registry>/<repository>@sha256:<digest>`",
        Err(E::NoDigest) => {
            "must pin a digest: `oci://<registry>/<repository>@sha256:<64 hex digits>`; tags are not accepted"
        }
        Err(E::EmptyImage) => "names no image",
        Err(E::InvalidDigest) => "has an invalid digest; expected 64 hex digits after `@sha256:`",
    };
    Err(RecipeError::new("provider.artifact", message))
}

fn parse_model(table: &mut Table, vllm: bool) -> Result<ModelSpec, RecipeError> {
    let mut model = take_table(table, "", "model")?
        .ok_or_else(|| RecipeError::new("model", "is required: a [model] table with `ref`"))?;
    let reference = require(
        take_string(&mut model, "model", "ref", 1, 1024)?,
        "model",
        "ref",
    )?;
    let artifact = if vllm {
        let invalid = || {
            RecipeError::new(
                "model.ref",
                "must be a Hugging Face snapshot `hf:<owner>/<repo>` or a standalone GGUF `hf:<owner>/<repo>:<path>.gguf`",
            )
        };
        let rest = reference.strip_prefix("hf:").ok_or_else(invalid)?;
        let repo = rest.split_once(':').map_or(rest, |(repo, _)| repo);
        if !valid_hf_repo(repo) || repo.split('/').any(|part| matches!(part, "." | "..")) {
            return Err(invalid());
        }
        if rest.contains(':') {
            let file = HfFile::parse("model.ref", &reference, true)?;
            if file.path.contains(['\\', '\0', '?', '#'])
                || file
                    .path
                    .split('/')
                    .any(|part| part.trim().is_empty() || part == ".")
                || querymt_provider_common::is_split_gguf(&file.path)
            {
                return Err(invalid());
            }
            ModelArtifact::File(file)
        } else {
            ModelArtifact::Snapshot(rest.to_owned())
        }
    } else {
        ModelArtifact::File(HfFile::parse("model.ref", &reference, true)?)
    };
    if vllm {
        for key in ["mmproj", "shards", "draft"] {
            if model.contains_key(key) {
                return Err(RecipeError::new(
                    format!("model.{key}"),
                    "vllm_cpp recipes cannot set this option",
                ));
            }
        }
    }
    let mmproj = take_string(&mut model, "model", "mmproj", 1, 1024)?
        .map(|v| HfFile::parse("model.mmproj", &v, true))
        .transpose()?;
    let draft = take_string(&mut model, "model", "draft", 1, 1024)?
        .map(|v| HfFile::parse("model.draft", &v, true))
        .transpose()?;
    let shards = match model.remove("shards") {
        None => Vec::new(),
        Some(toml::Value::Array(items)) => items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let key = format!("model.shards[{i}]");
                match item {
                    toml::Value::String(s) => HfFile::parse(&key, s, false),
                    _ => Err(RecipeError::new(key, "must be a string")),
                }
            })
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => {
            return Err(RecipeError::new(
                "model.shards",
                "must be an array of strings",
            ));
        }
    };
    let revision = take_string(&mut model, "model", "revision", 1, 256)?;
    if let Some(revision) = &revision
        && let Err(err) = querymt_provider_common::validate_hf_revision(revision)
    {
        return Err(RecipeError::new("model.revision", err.to_string()));
    }
    let size_bytes = take_positive_int(&mut model, "model", "size_bytes")?;
    expect_no_keys(&model, "model")?;
    Ok(ModelSpec {
        model: artifact,
        mmproj,
        shards,
        draft,
        revision,
        size_bytes,
    })
}

fn parse_variants(table: &mut Table, provider: &ProviderSpec) -> Result<Vec<Variant>, RecipeError> {
    let mut variants: Vec<Variant> = Vec::new();
    for (i, mut entry) in take_tables(table, "variant")?.into_iter().enumerate() {
        let path = format!("variant[{i}]");
        let id = require(take_string(&mut entry, &path, "id", 1, 64)?, &path, "id")?;
        if !valid_id(&id) {
            return Err(RecipeError::new(format!("{path}.id"), ID_RULE));
        }
        if variants.iter().any(|v| v.id == id) {
            return Err(RecipeError::new(
                format!("{path}.id"),
                format!("`{id}` is used by two variants"),
            ));
        }
        let name = require(
            take_string(&mut entry, &path, "name", 1, 60)?,
            &path,
            "name",
        )?;
        let config = require(
            take_options(&mut entry, &path, "config", provider)?,
            &path,
            "config",
        )?;
        if config.is_empty() {
            return Err(RecipeError::new(
                format!("{path}.config"),
                "must set at least one option",
            ));
        }
        expect_no_keys(&entry, &path)?;
        variants.push(Variant { id, name, config });
    }
    Ok(variants)
}

fn parse_requires(table: &mut Table) -> Result<Option<Requires>, RecipeError> {
    let Some(mut requires) = take_table(table, "", "requires")? else {
        return Ok(None);
    };
    let vram_gb = take_positive_number(&mut requires, "requires", "vram_gb")?;
    let ram_gb = take_positive_number(&mut requires, "requires", "ram_gb")?;
    let gpus = match requires.remove("gpus") {
        None => None,
        Some(toml::Value::Integer(n)) if (1..=u32::MAX as i64).contains(&n) => Some(n as u32),
        Some(_) => {
            return Err(RecipeError::new(
                "requires.gpus",
                "must be an integer of 1 or more",
            ));
        }
    };
    expect_no_keys(&requires, "requires")?;
    if gpus.is_some() && vram_gb.is_none() {
        return Err(RecipeError::new(
            "requires.vram_gb",
            "is required when `requires.gpus` is set",
        ));
    }
    Ok(Some(Requires {
        vram_gb,
        gpus: gpus.unwrap_or(1),
        ram_gb,
    }))
}

fn valid_date(date: &str) -> bool {
    let b = date.as_bytes();
    b.len() == 10
        && b.iter().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                *c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
        && matches!(date[5..7].parse::<u32>(), Ok(1..=12))
        && matches!(date[8..10].parse::<u32>(), Ok(1..=31))
}

fn parse_measured(table: &mut Table) -> Result<Vec<Measured>, RecipeError> {
    let mut out = Vec::new();
    for (i, mut entry) in take_tables(table, "measured")?.into_iter().enumerate() {
        let path = format!("measured[{i}]");
        let hardware = require(
            take_string(&mut entry, &path, "hardware", 1, 120)?,
            &path,
            "hardware",
        )?;
        let date = take_string(&mut entry, &path, "date", 1, 32)?;
        if date.as_deref().is_some_and(|d| !valid_date(d)) {
            return Err(RecipeError::new(
                format!("{path}.date"),
                "must be a date as YYYY-MM-DD",
            ));
        }
        let vram_mib = take_positive_int(&mut entry, &path, "vram_mib")?;
        let tokens_per_second = take_positive_number(&mut entry, &path, "tokens_per_second")?;
        let note = take_string(&mut entry, &path, "note", 0, 300)?;
        expect_no_keys(&entry, &path)?;
        out.push(Measured {
            hardware,
            date,
            vram_mib,
            tokens_per_second,
            note,
        });
    }
    Ok(out)
}

impl Recipe {
    /// Parse and validate a recipe document.
    pub fn parse(text: &str) -> Result<Recipe, RecipeError> {
        if text.len() > MAX_DOCUMENT_BYTES {
            return Err(RecipeError::general(format!(
                "the recipe is larger than the {} KiB limit",
                MAX_DOCUMENT_BYTES / 1024
            )));
        }
        let mut table: Table = toml::from_str(text)
            .map_err(|e| RecipeError::general(format!("not a valid TOML document: {e}")))?;

        match table.remove("format") {
            Some(toml::Value::Integer(FORMAT)) => {}
            Some(toml::Value::Integer(n)) if n > FORMAT => {
                return Err(RecipeError::new(
                    "format",
                    format!("{n} needs a newer QueryMT; this one reads format {FORMAT}"),
                ));
            }
            Some(_) => return Err(RecipeError::new("format", "must be the integer 1")),
            None => return Err(RecipeError::new("format", "is required")),
        }
        let id = require(take_string(&mut table, "", "id", 1, 64)?, "", "id")?;
        if !valid_id(&id) {
            return Err(RecipeError::new("id", ID_RULE));
        }
        let title = require(take_string(&mut table, "", "title", 1, 120)?, "", "title")?;
        let source = take_string(&mut table, "", "source", 1, 2048)?;
        if source
            .as_deref()
            .is_some_and(|s| !s.starts_with("https://"))
        {
            return Err(RecipeError::new("source", "must be an https:// URL"));
        }
        let author = take_string(&mut table, "", "author", 1, 200)?;
        let license = take_string(&mut table, "", "license", 1, 200)?;

        let status = match take_string(&mut table, "", "status", 0, 64)? {
            None => Status::Experimental,
            Some(value) => Status::parse(&value).ok_or_else(|| {
                RecipeError::new(
                    "status",
                    format!("`{value}` is not valid; use production, caveats or experimental"),
                )
            })?,
        };
        let caveats = match table.remove("caveats") {
            None => Vec::new(),
            Some(toml::Value::Array(items)) => items
                .into_iter()
                .enumerate()
                .map(|(i, item)| match item {
                    toml::Value::String(s) if (1..=300).contains(&s.chars().count()) => Ok(s),
                    _ => Err(RecipeError::new(
                        format!("caveats[{i}]"),
                        "must be a string of 1-300 characters",
                    )),
                })
                .collect::<Result<Vec<_>, _>>()?,
            Some(_) => {
                return Err(RecipeError::new("caveats", "must be an array of strings"));
            }
        };
        if status == Status::Caveats && caveats.is_empty() {
            return Err(RecipeError::new(
                "caveats",
                "at least one caveat is required when status is `caveats`",
            ));
        }

        let provider = parse_provider(&mut table)?;
        let model = parse_model(&mut table, provider.base() == VLLM_PROVIDER)?;
        let config = take_options(&mut table, "", "config", &provider)?.unwrap_or_default();
        if model.draft.is_some() && !config.contains_key("speculative") {
            return Err(RecipeError::new(
                "model.draft",
                "needs `config.speculative` to be set",
            ));
        }
        let variants = parse_variants(&mut table, &provider)?;
        let requires = parse_requires(&mut table)?;
        let measured = parse_measured(&mut table)?;
        debug_assert!(TOP_KEYS.len() == 14);
        expect_no_keys(&table, "")?;

        Ok(Recipe {
            id,
            title,
            source,
            author,
            license,
            status,
            caveats,
            provider,
            model,
            config,
            variants,
            requires,
            measured,
            raw: text.to_string(),
            digest: digest_of(text.as_bytes()),
        })
    }

    /// The variant `id`, if the recipe has it.
    pub fn variant(&self, id: &str) -> Option<&Variant> {
        self.variants.iter().find(|v| v.id == id)
    }

    /// The model id: `<provider>/recipe:<id>[@<variant>]`.
    pub fn model_id(&self, provider: &str, variant: Option<&str>) -> String {
        format!("{provider}/{}", model_selector(&self.id, variant))
    }

    /// Every file the recipe names, in load order: model, projector, shards, draft.
    pub fn file_refs(&self) -> Vec<&HfFile> {
        let mut files = Vec::new();
        files.extend(self.model.model.file());
        files.extend(self.model.mmproj.as_ref());
        files.extend(&self.model.shards);
        files.extend(self.model.draft.as_ref());
        files
    }

    /// The provider options of the recipe, or of one variant of it (design D3): `[config]`
    /// overlaid by the variant key by key, plus `model`, `mmproj_path`, `shards` and
    /// `speculative.model` from `[model]`.
    pub fn effective_options(
        &self,
        variant: Option<&str>,
    ) -> Result<Map<String, Value>, RecipeError> {
        let mut options = self.config.clone();
        if let Some(id) = variant {
            let found = self.variant(id).ok_or_else(|| {
                let ids: Vec<&str> = self.variants.iter().map(|v| v.id.as_str()).collect();
                RecipeError::new(
                    "variant",
                    if ids.is_empty() {
                        format!("`{id}` is not a variant of `{}`; it has none", self.id)
                    } else {
                        format!(
                            "`{id}` is not a variant of `{}`; its variants are {}",
                            self.id,
                            ids.join(", ")
                        )
                    },
                )
            })?;
            for (key, value) in &found.config {
                options.insert(key.clone(), value.clone());
            }
        }
        options.insert("model".into(), Value::String(self.model.model.canonical()));
        // The provider fetches every file of the recipe at this revision, the one they were
        // downloaded at.
        if let Some(revision) = &self.model.revision {
            options.insert("revision".into(), Value::String(revision.clone()));
        }
        if let Some(mmproj) = &self.model.mmproj {
            options.insert("mmproj_path".into(), Value::String(mmproj.canonical()));
        }
        if !self.model.shards.is_empty() {
            options.insert(
                "shards".into(),
                Value::Array(
                    self.model
                        .shards
                        .iter()
                        .map(|s| Value::String(s.canonical()))
                        .collect(),
                ),
            );
        }
        if let Some(draft) = &self.model.draft
            && let Some(Value::Object(speculative)) = options.get_mut("speculative")
        {
            speculative.insert("model".into(), Value::String(draft.canonical()));
        }
        Ok(options)
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    /// A minimal valid document with `extra` appended after `[model]`.
    pub fn doc(extra: &str) -> String {
        format!(
            "format = 1\nid = \"qwen4-q4\"\ntitle = \"Qwen4 Q4\"\n[provider]\nfactory = \"llama_cpp\"\n[model]\nref = \"hf:unsloth/Qwen4-35B-A3B-GGUF:Qwen4-35B-A3B-UD-Q4_K_XL.gguf\"\n{extra}"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::doc;
    use super::*;

    fn err(text: &str) -> RecipeError {
        Recipe::parse(text).unwrap_err()
    }

    fn vllm_doc(factory: &str, reference: &str, extra: &str) -> String {
        format!(
            "format = 1\nid = 'r'\ntitle = 'R'\n[provider]\nfactory = '{factory}'\n[model]\nref = '{reference}'\n{extra}"
        )
    }

    #[test]
    fn vllm_model_references_are_factory_specific() {
        for factory in ["vllm_cpp", "vllm_cpp+test"] {
            for reference in ["hf:o/r", "hf:o/r:sub/model.gguf"] {
                let recipe = Recipe::parse(&vllm_doc(
                    factory,
                    reference,
                    "revision = 'main'\nsize_bytes = 12",
                ))
                .unwrap();
                assert_eq!(recipe.provider.base(), "vllm_cpp");
                assert_eq!(recipe.effective_options(None).unwrap()["model"], reference);
                assert_eq!(
                    recipe.file_refs().len(),
                    usize::from(reference.ends_with(".gguf"))
                );
            }
            for reference in [
                "/model.gguf",
                "https://example.com/model.gguf",
                "hf:o/r:m.safetensors",
                "hf:o/r:m-00002-of-00002.gguf",
                "hf:o/r:m-00001-of-00002.gguf",
                "hf:o/r:q4",
                "hf:o/r/extra",
            ] {
                assert_eq!(
                    err(&vllm_doc(factory, reference, "")).key,
                    "model.ref",
                    "{reference}"
                );
            }
            for extra in [
                "mmproj = 'hf:o/r:p.gguf'",
                "shards = []",
                "draft = 'hf:o/r:d.gguf'",
            ] {
                assert_eq!(
                    err(&vllm_doc(factory, "hf:o/r", extra)).key,
                    format!("model.{}", extra.split_whitespace().next().unwrap())
                );
            }
        }
        assert_eq!(
            err(&vllm_doc("llama_cpp", "hf:o/r", "")).to_string(),
            "`model.ref`: must be a Hugging Face file `hf:<owner>/<repo>:<path>`"
        );
    }

    #[test]
    fn vllm_options_stay_separate() {
        let config = "[config]\ntemperature = 0.7\ntop_p = 0.9\ntop_k = 20\nmin_p = 0.1\nrepeat_penalty = 1.1\npresence_penalty = -1\nfrequency_penalty = 1\nmax_tokens = 512\nenable_thinking = false\nmax_model_len = 4096\nnum_blocks = 129\nprefix_caching = true\ntool_parser = 'hermes'\nreasoning_parser = 'qwen3'\n[[variant]]\nid = 'test'\nname = 'Test'\n[variant.config]\ntemperature = 0.1\n";
        let recipe = Recipe::parse(&vllm_doc("vllm_cpp", "hf:o/r", config)).unwrap();
        let mut effective = recipe.effective_options(None).unwrap();
        effective.insert("temperature".into(), serde_json::json!(0.1));
        assert_eq!(recipe.effective_options(Some("test")).unwrap(), effective);
        assert!(
            Recipe::parse(&vllm_doc(
                "llama_cpp",
                "hf:o/r:m.gguf",
                "[config]\nn_ctx = 4096"
            ))
            .is_ok()
        );
        for factory in ["vllm_cpp", "vllm_cpp+test"] {
            for (key, value) in [
                ("n_ctx", "20"),
                ("n_threads", "2"),
                ("device", "'cpu'"),
                ("seed", "10"),
                ("kv_cache_memory_bytes", "100"),
                ("max_num_seqs", "2"),
                ("hf_file", "'x'"),
                ("hf_cache_dir", "'x'"),
                ("revision", "'x'"),
                ("hf_revision", "'x'"),
                ("offline", "true"),
                ("num_blocks", "1"),
                ("num_blocks", "2147483648"),
                ("num_blocks", "2.0"),
                ("max_model_len", "0"),
                ("top_k", "-1"),
                ("temperature", "3"),
                ("tool_parser", "''"),
            ] {
                for (table, prefix) in [
                    ("[config]", "config"),
                    (
                        "[[variant]]\nid = 'v'\nname = 'V'\n[variant.config]",
                        "variant[0].config",
                    ),
                ] {
                    let extra = format!("{table}\n{key} = {value}");
                    assert_eq!(
                        err(&vllm_doc(factory, "hf:o/r", &extra)).key,
                        format!("{prefix}.{key}")
                    );
                }
            }
        }
    }

    #[test]
    fn minimal_recipe_is_valid() {
        let recipe = Recipe::parse(&doc("")).unwrap();
        assert_eq!(recipe.status, Status::Experimental);
        assert!(recipe.variants.is_empty());
        assert!(recipe.requires.is_none());
        assert_eq!(recipe.id, "qwen4-q4");
    }

    #[test]
    fn id_with_invalid_characters_refused() {
        let e = err(&doc("").replace("qwen4-q4", "Qwen4 Q4"));
        assert_eq!(e.key, "id");
        assert!(e.message.contains("a-z"));
    }

    #[test]
    fn newer_format_refused() {
        let e = err(&doc("").replace("format = 1", "format = 2"));
        assert_eq!(e.key, "format");
        assert!(e.message.contains("newer QueryMT"));
    }

    #[test]
    fn oversized_document_refused() {
        let big = format!("{}\n# {}", doc(""), "x".repeat(MAX_DOCUMENT_BYTES));
        let e = err(&big);
        assert!(e.message.contains("32 KiB"), "{e}");
    }

    #[test]
    fn caveats_status_without_a_caveat_refused() {
        let e = err(&format!("status = \"caveats\"\n{}", doc("")));
        assert_eq!(e.key, "caveats");
    }

    #[test]
    fn unknown_status_refused() {
        let e = err(&format!("status = \"stable\"\n{}", doc("")));
        assert_eq!(e.key, "status");
        for word in ["production", "caveats", "experimental"] {
            assert!(e.message.contains(word), "{e}");
        }
    }

    #[test]
    fn unsupported_provider_refused() {
        let e = err(&doc("").replace("llama_cpp", "vllm"));
        assert_eq!(e.key, "provider.factory");
        assert!(e.message.contains("llama_cpp"));
    }

    fn with_provider(provider: &str) -> String {
        format!(
            "format = 1\nid = \"r\"\ntitle = \"R\"\n[provider]\n{provider}\n[model]\nref = \"hf:o/r:m.gguf\"\n"
        )
    }

    const DIGEST: &str = "3f2a9c1e77b0aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn recipe_for_a_patched_build_accepted() {
        let recipe = Recipe::parse(&with_provider("factory = \"llama_cpp+club3090\"")).unwrap();
        assert_eq!(recipe.provider.factory, "llama_cpp+club3090");
        assert_eq!(recipe.provider.base(), "llama_cpp");
        assert_eq!(recipe.provider.build(), Some("club3090"));
        assert!(recipe.provider.pin.is_none());
    }

    #[test]
    fn recipe_without_a_provider_type_refused() {
        let text = "format = 1\nid = \"r\"\ntitle = \"R\"\n[model]\nref = \"hf:o/r:m.gguf\"\n";
        assert_eq!(err(text).key, "provider.factory");
        assert_eq!(err(&with_provider("")).key, "provider.factory");
    }

    #[test]
    fn malformed_provider_type_refused() {
        let e = err(&with_provider("factory = \"llama_cpp+\""));
        assert_eq!(e.key, "provider.factory");
        assert!(e.message.contains("<base>+<build>"), "{e}");
    }

    #[test]
    fn pin_with_a_digest_accepted() {
        let recipe = Recipe::parse(&with_provider(&format!(
            "factory = \"llama_cpp+club3090\"\nartifact = \"oci://ghcr.io/acme/llama-cpp-club3090@sha256:{DIGEST}\"\nsigner = \"acme/llama-cpp-club3090\""
        )))
        .unwrap();
        let pin = recipe.provider.pin.unwrap();
        assert_eq!(pin.kind, "native");
        assert!(pin.features.is_empty());
        assert_eq!(pin.signer.as_deref(), Some("acme/llama-cpp-club3090"));
        assert_eq!(pin.digest(), format!("sha256:{DIGEST}"));
        assert_eq!(pin.short_digest(), "3f2a9c1e77b0");
    }

    #[test]
    fn pin_by_tag_refused() {
        let e = err(&with_provider(
            "factory = \"llama_cpp+club3090\"\nartifact = \"oci://ghcr.io/acme/llama-cpp-club3090:v1\"",
        ));
        assert_eq!(e.key, "provider.artifact");
        assert!(e.message.contains("@sha256:"), "{e}");
    }

    #[test]
    fn signer_without_an_artifact_refused() {
        let e = err(&with_provider(
            "factory = \"llama_cpp+club3090\"\nsigner = \"acme/x\"",
        ));
        assert_eq!(e.key, "provider.signer");
        assert!(e.message.contains("provider.artifact"), "{e}");
        let e = err(&with_provider("factory = \"llama_cpp\"\nkind = \"wasm\""));
        assert_eq!(e.key, "provider.kind");
    }

    #[test]
    fn pin_keys_are_checked() {
        let base = format!("factory = \"llama_cpp\"\nartifact = \"oci://r/i@sha256:{DIGEST}\"\n");
        let ok = Recipe::parse(&with_provider(&format!(
            "{base}kind = \"wasm\"\nfeatures = [\"cuda12.9\"]"
        )))
        .unwrap();
        assert_eq!(ok.provider.pin.unwrap().features, ["cuda12.9"]);
        assert_eq!(
            err(&with_provider(&format!("{base}kind = \"exe\""))).key,
            "provider.kind"
        );
        assert_eq!(
            err(&with_provider(&format!("{base}features = [\"a\", \"b\"]"))).key,
            "provider.features"
        );
        assert_eq!(
            err(&with_provider(&format!("{base}signer = \"nope\""))).key,
            "provider.signer"
        );
        assert_eq!(
            err(&with_provider(&format!("{base}extra = 1"))).key,
            "provider.extra"
        );
    }

    #[test]
    fn provider_key_in_the_model_table_refused() {
        let text = doc("").replace("ref =", "provider = \"llama_cpp\"\nref =");
        assert_eq!(err(&text).key, "model.provider");
    }

    #[test]
    fn missing_model_file_refused() {
        let text =
            "format = 1\nid = \"a\"\ntitle = \"A\"\n[provider]\nfactory = \"llama_cpp\"\n[model]\n";
        assert_eq!(err(text).key, "model.ref");
    }

    #[test]
    fn recipe_with_projector_and_shard() {
        let text = doc("").replace(
            "[model]\n",
            "[model]\nmmproj = \"hf:unsloth/Qwen4-35B-A3B-GGUF:mmproj-F16.gguf\"\nshards = [\"hf:unsloth/Qwen4-35B-A3B-GGUF:engram/e.gguf_file\"]\n",
        );
        let recipe = Recipe::parse(&text).unwrap();
        assert_eq!(recipe.file_refs().len(), 3);
    }

    #[test]
    fn size_of_zero_refused() {
        let text = doc("").replace("[model]\n", "[model]\nsize_bytes = 0\n");
        assert_eq!(err(&text).key, "model.size_bytes");
    }

    #[test]
    fn local_path_refused() {
        let text = doc("").replace(
            "hf:unsloth/Qwen4-35B-A3B-GGUF:Qwen4-35B-A3B-UD-Q4_K_XL.gguf",
            "/models/qwen.gguf",
        );
        let e = err(&text);
        assert_eq!(e.key, "model.ref");
        assert!(e.message.contains("hf:<owner>/<repo>:<path>"));
    }

    #[test]
    fn quantization_tag_refused() {
        let text = doc("").replace("Qwen4-35B-A3B-UD-Q4_K_XL.gguf", "Q4_K_M");
        let e = err(&text);
        assert_eq!(e.key, "model.ref");
        assert!(e.message.contains(".gguf"));
    }

    #[test]
    fn shard_with_another_extension_accepted() {
        let text = doc("").replace(
            "[model]\n",
            "[model]\nshards = [\"hf:unsloth/Qwen4-35B-A3B-GGUF:engram/Qwen4-35B-A3B-engram-Q8_0.gguf_file\"]\n",
        );
        assert!(Recipe::parse(&text).is_ok());
    }

    #[test]
    fn unknown_top_level_key_refused() {
        let e = err(&format!("command = \"llama-server\"\n{}", doc("")));
        assert_eq!(e.key, "command");
    }
}

#[cfg(test)]
mod variant_tests {
    use super::fixtures::doc;
    use super::*;
    use serde_json::json;

    const WITH_VARIANT: &str = "[config]\ntemperature = 1.0\ntop_k = 20\n[[variant]]\nid = \"instruct\"\nname = \"Instruct\"\n[variant.config]\ntemperature = 0.7\nenable_thinking = false\n";

    #[test]
    fn variant_replaces_sampling_options() {
        let recipe = Recipe::parse(&doc(WITH_VARIANT)).unwrap();
        let options = recipe.effective_options(Some("instruct")).unwrap();
        assert_eq!(options["temperature"], json!(0.7));
        assert_eq!(options["top_k"], json!(20));
        assert_eq!(options["enable_thinking"], json!(false));
    }

    #[test]
    fn recipe_used_without_a_variant() {
        let recipe = Recipe::parse(&doc(WITH_VARIANT)).unwrap();
        let options = recipe.effective_options(None).unwrap();
        assert_eq!(options["temperature"], json!(1.0));
        assert_eq!(options["top_k"], json!(20));
        assert!(!options.contains_key("enable_thinking"));
        assert_eq!(
            options["model"],
            json!("hf:unsloth/Qwen4-35B-A3B-GGUF:Qwen4-35B-A3B-UD-Q4_K_XL.gguf")
        );
    }

    #[test]
    fn effective_options_carry_companion_files() {
        let text = doc("")
            .replace(
                "[model]\n",
                "[model]\nmmproj = \"hf:o/r:mm.gguf\"\ndraft = \"hf:o/r:d.gguf\"\nshards = [\"hf:o/r:s.bin\"]\nrevision = \"29b3d2c3\"\n",
            )
            + "[config]\nspeculative = { type = \"draft\", n_max = 4 }\n";
        let options = Recipe::parse(&text)
            .unwrap()
            .effective_options(None)
            .unwrap();
        assert_eq!(options["revision"], json!("29b3d2c3"));
        assert_eq!(options["mmproj_path"], json!("hf:o/r:mm.gguf"));
        assert_eq!(options["shards"], json!(["hf:o/r:s.bin"]));
        assert_eq!(options["speculative"]["model"], json!("hf:o/r:d.gguf"));
        assert_eq!(options["speculative"]["n_max"], json!(4));
    }

    #[test]
    fn duplicate_variant_id_refused() {
        let text = doc(
            "[[variant]]\nid = \"instruct\"\nname = \"A\"\n[variant.config]\ntop_k = 1\n[[variant]]\nid = \"instruct\"\nname = \"B\"\n[variant.config]\ntop_k = 2\n",
        );
        let e = Recipe::parse(&text).unwrap_err();
        assert!(e.message.contains("instruct"), "{e}");
    }

    #[test]
    fn unknown_variant_requested() {
        let recipe = Recipe::parse(&doc(WITH_VARIANT)).unwrap();
        let e = recipe.effective_options(Some("fast")).unwrap_err();
        assert!(
            e.message.contains("fast") && e.message.contains("instruct"),
            "{e}"
        );
    }

    /// `[model] revision` becomes a path in the Hugging Face cache (`refs/<revision>`): one that
    /// could leave it is refused; ref names with `/` are not.
    #[test]
    fn revision_that_could_leave_the_cache_is_refused() {
        let with = |revision: &str| {
            Recipe::parse(&doc("").replace(
                "[model]\n",
                &format!("[model]\nrevision = {}\n", toml::Value::from(revision)),
            ))
        };
        for bad in ["../x", "a/../../b", "/abs", "a\\b", "a\u{0}b"] {
            let err = with(bad).unwrap_err();
            assert_eq!(err.key, "model.revision", "{bad:?}");
        }
        for good in [
            "main",
            "refs/pr/5",
            "v1.0",
            "29b3d2c34632b7d5f2df1a915c00cba1657d00b2",
        ] {
            assert!(with(good).is_ok(), "{good}");
        }
    }

    #[test]
    fn model_id_of_a_recipe() {
        let recipe = Recipe::parse(&doc("").replace("qwen4-q4", "qwen38-27b-iq4xs")).unwrap();
        assert_eq!(
            recipe.model_id("llama_cpp", None),
            "llama_cpp/recipe:qwen38-27b-iq4xs"
        );
    }

    #[test]
    fn model_id_of_a_variant() {
        let recipe = Recipe::parse(&doc("").replace("qwen4-q4", "qwen38-27b-iq4xs")).unwrap();
        assert_eq!(
            recipe.model_id("llama_cpp", Some("instruct")),
            "llama_cpp/recipe:qwen38-27b-iq4xs@instruct"
        );
        assert_eq!(
            parse_model_selector("recipe:qwen38-27b-iq4xs@instruct"),
            Some(("qwen38-27b-iq4xs", Some("instruct")))
        );
        assert_eq!(parse_model_selector("qwen"), None);
    }

    #[test]
    fn single_card_requirement() {
        let recipe = Recipe::parse(&doc("[requires]\nvram_gb = 24\n")).unwrap();
        let requires = recipe.requires.unwrap();
        assert_eq!(requires.vram_gb, Some(24.0));
        assert_eq!(requires.gpus, 1);
        assert_eq!(requires.ram_gb, None);
    }

    #[test]
    fn gpu_count_without_memory_refused() {
        let e = Recipe::parse(&doc("[requires]\ngpus = 2\n")).unwrap_err();
        assert_eq!(e.key, "requires.vram_gb");
    }

    #[test]
    fn measured_entry_is_shown() {
        let recipe = Recipe::parse(&doc(
            "[[measured]]\nhardware = \"1× RTX 3090\"\nvram_mib = 22290\ndate = \"2026-01-31\"\n",
        ))
        .unwrap();
        assert_eq!(recipe.measured.len(), 1);
        assert_eq!(recipe.measured[0].hardware, "1× RTX 3090");
        assert_eq!(recipe.measured[0].vram_mib, Some(22290));
    }

    #[test]
    fn measured_entry_without_hardware_refused() {
        let e = Recipe::parse(&doc("[[measured]]\nvram_mib = 1\n")).unwrap_err();
        assert_eq!(e.key, "measured[0].hardware");
    }

    #[test]
    fn digest_follows_content() {
        let a = Recipe::parse(&doc("")).unwrap();
        let b = Recipe::parse(&doc("").replace("Qwen4 Q4", "Qwen4 Q5")).unwrap();
        assert_ne!(a.digest, b.digest);
        assert_eq!(a.digest.len(), 64);
        assert_eq!(a.digest, Recipe::parse(&doc("")).unwrap().digest);
    }
}
