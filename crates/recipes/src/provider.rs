//! Which providers run a recipe, whether their build supports it, and trusted pinned builds
//! (design D14, D15).
//!
//! A provider is known by the type its plugin reports (`<base>` or `<base>+<build>`), never by
//! the name it is configured under. Provider types and option schemas are passed in: this crate
//! loads no plugin.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use querymt_utils::provider_type::split_provider_type;
use serde_json::Value;

use crate::document::{Pin, Recipe, RecipeError, VLLM_PROVIDER};

// ---- which providers run a recipe ------------------------------------------------------------

/// Whether a provider reporting `provider_type` runs a recipe for `recipe_type`.
///
/// A recipe for `<base>` runs on every provider of that base, built or not; a recipe for
/// `<base>+<build>` runs only on providers reporting exactly that type. The configured name and
/// a pin are never read.
pub fn runs(recipe_type: &str, provider_type: &str) -> bool {
    if recipe_type == provider_type {
        return true;
    }
    match (
        split_provider_type(recipe_type),
        split_provider_type(provider_type),
    ) {
        (Ok(recipe), Ok(provider)) => recipe.build.is_none() && recipe.base == provider.base,
        _ => false,
    }
}

/// A configured provider and the type its plugin reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderInfo {
    pub name: String,
    pub provider_type: String,
}

/// A provider a recipe is listed under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// The provider's name: the first part of the recipe's model id.
    pub name: String,
    pub provider_type: String,
    /// The provider is the host-added one that loads the recipe's pinned artifact.
    pub host_added: bool,
}

/// The name of the host-added provider for a pin: `<type>-<first 12 hex digits of the digest>`.
pub fn host_added_name(factory: &str, pin: &Pin) -> String {
    format!("{factory}-{}", pin.short_digest())
}

/// The providers that run `recipe`, in the order given. When no configured provider does and the
/// recipe has a pin, the one host-added provider that loads the pinned artifact. Without a pin
/// such a recipe has no provider.
pub fn targets(recipe: &Recipe, providers: &[ProviderInfo]) -> Vec<Target> {
    let factory = &recipe.provider.factory;
    let configured: Vec<Target> = providers
        .iter()
        .filter(|p| runs(factory, &p.provider_type))
        .map(|p| Target {
            name: p.name.clone(),
            provider_type: p.provider_type.clone(),
            host_added: false,
        })
        .collect();
    if !configured.is_empty() {
        return configured;
    }
    match &recipe.provider.pin {
        Some(pin) => vec![Target {
            name: host_added_name(factory, pin),
            provider_type: factory.clone(),
            host_added: true,
        }],
        None => Vec::new(),
    }
}

// ---- support ---------------------------------------------------------------------------------

/// Whether a provider's build accepts the options of a recipe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Support {
    Supported,
    /// `option` is the first option the provider does not accept, `reason` says why.
    Unsupported {
        option: String,
        reason: String,
    },
    /// The provider's options cannot be read (its artifact is not fetched yet).
    Unknown,
}

impl Support {
    pub fn as_str(&self) -> &'static str {
        match self {
            Support::Supported => "supported",
            Support::Unsupported { .. } => "unsupported",
            Support::Unknown => "unknown",
        }
    }

    pub fn is_supported(&self) -> bool {
        matches!(self, Support::Supported)
    }

    pub fn is_unsupported(&self) -> bool {
        matches!(self, Support::Unsupported { .. })
    }

    /// The first option the provider does not accept, for an unsupported recipe.
    pub fn option(&self) -> Option<&str> {
        match self {
            Support::Unsupported { option, .. } => Some(option),
            _ => None,
        }
    }

    /// The reason, for an unsupported recipe.
    pub fn reason(&self) -> Option<&str> {
        match self {
            Support::Unsupported { reason, .. } => Some(reason),
            _ => None,
        }
    }
}

/// Support of a recipe and of each of its variants on one provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecipeSupport {
    pub recipe: Support,
    pub variants: Vec<(String, Support)>,
}

impl RecipeSupport {
    /// Support of the recipe (`None`) or of one variant.
    pub fn of(&self, variant: Option<&str>) -> &Support {
        match variant {
            None => &self.recipe,
            Some(id) => self
                .variants
                .iter()
                .find(|(v, _)| v == id)
                .map(|(_, s)| s)
                .unwrap_or(&Support::Unknown),
        }
    }
}

/// Check the effective options of `recipe` (with `variant`, if given) against the JSON Schema of
/// the provider `provider` (its name, or its type), by name and by value, as
/// [`provider_options`] gives them. `None` (the schema cannot be read) gives `Unknown`.
///
/// `[model] revision` never makes a recipe unsupported: a provider build whose schema has no
/// option `revision` (llama_cpp before revision pinning) runs the recipe's files at the
/// repository's default revision, and the first such recipe logs a warning.
pub fn support(
    recipe: &Recipe,
    variant: Option<&str>,
    schema: Option<&Value>,
    provider: &str,
) -> Support {
    let Some(schema) = schema else {
        return Support::Unknown;
    };
    let options = match provider_options(recipe, variant, Some(schema), provider) {
        Ok(options) => Value::Object(options),
        Err(_) => return Support::Unknown,
    };
    check_against_schema(schema, &options)
}

/// [`support`] for the recipe and every variant.
pub fn support_all(recipe: &Recipe, schema: Option<&Value>, provider: &str) -> RecipeSupport {
    RecipeSupport {
        recipe: support(recipe, None, schema, provider),
        variants: recipe
            .variants
            .iter()
            .map(|v| (v.id.clone(), support(recipe, Some(&v.id), schema, provider)))
            .collect(),
    }
}

// ---- the recipe's revision on a provider -----------------------------------------------------

/// Set once the warning that a provider cannot pin revisions has been logged: once per process.
static REVISION_WARNED: AtomicBool = AtomicBool::new(false);

/// The options `recipe` (with `variant`) gives the provider `provider` (its name, or its type)
/// whose option schema is `schema`: [`Recipe::effective_options`], without `revision` when the
/// schema rejects that option. Every path that hands a recipe's options to a provider, or
/// checks them against one, uses this.
///
/// `revision` is dropped only when the schema is known and refuses it (a llama_cpp build before
/// revision pinning, whose config denies unknown fields). That build fetches every file at the
/// repository's default revision, as for a recipe without `revision`; the first time in the
/// process a revision is dropped, a warning names the provider and the recipe. With no schema
/// (`None`: the plugin's schema cannot be read, or a host-added build is not fetched yet)
/// `revision` is kept: a build that has the option fetches the pinned files, and one that
/// lacks it refuses the option by name when the provider is created, instead of silently
/// running other files than the recipe pins.
pub fn provider_options(
    recipe: &Recipe,
    variant: Option<&str>,
    schema: Option<&Value>,
    provider: &str,
) -> Result<serde_json::Map<String, Value>, RecipeError> {
    provider_options_warning(recipe, variant, schema, provider, &REVISION_WARNED)
}

fn provider_options_warning(
    recipe: &Recipe,
    variant: Option<&str>,
    schema: Option<&Value>,
    provider: &str,
    warned: &AtomicBool,
) -> Result<serde_json::Map<String, Value>, RecipeError> {
    let mut options = recipe.effective_options(variant)?;
    if recipe.provider.base() == VLLM_PROVIDER {
        // These files are selected by the recipe, not by the factory.
        options.remove(REVISION);
    } else if options.contains_key(REVISION) && rejects(schema, &options, REVISION) {
        options.remove(REVISION);
        warn_unpinned(recipe, provider, warned);
    }
    Ok(options)
}

/// The revision the provider `provider` fetches the files of `recipe` at: the recipe's
/// `[model] revision`, or `None` (the repository default, as for a recipe without one) when
/// [`provider_options`] drops it. File state, cache lookups and downloads made for one provider
/// use this, so that they look where that provider fetches.
pub fn fetch_revision<'r>(
    recipe: &'r Recipe,
    schema: Option<&Value>,
    provider: &str,
) -> Option<&'r str> {
    fetch_revision_warning(recipe, schema, provider, &REVISION_WARNED)
}

fn fetch_revision_warning<'r>(
    recipe: &'r Recipe,
    schema: Option<&Value>,
    provider: &str,
    warned: &AtomicBool,
) -> Option<&'r str> {
    let revision = recipe.model.revision.as_deref()?;
    if recipe.provider.base() == VLLM_PROVIDER {
        return Some(revision);
    }
    let Ok(options) = recipe.effective_options(None) else {
        return Some(revision);
    };
    if rejects(schema, &options, REVISION) {
        warn_unpinned(recipe, provider, warned);
        return None;
    }
    Some(revision)
}

const REVISION: &str = "revision";

/// Whether the provider schema `schema` refuses `option` of `options`: an unknown option, or a
/// value it does not accept. `false` without a schema or with one that cannot be compiled.
pub fn rejects(
    schema: Option<&Value>,
    options: &serde_json::Map<String, Value>,
    option: &str,
) -> bool {
    let Some(schema) = schema else {
        return false;
    };
    let options = Value::Object(options.clone());
    failures(schema, &options).is_some_and(|failures| {
        failures.iter().any(|(refused, _)| {
            refused
                .strip_prefix(option)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
        })
    })
}

/// Log, once per process (`warned`), that `provider` cannot pin the revision of `recipe`.
fn warn_unpinned(recipe: &Recipe, provider: &str, warned: &AtomicBool) -> bool {
    if warned.swap(true, Ordering::Relaxed) {
        return false;
    }
    log::warn!(
        "plugin too old to pin revisions: provider `{provider}` has no option `revision`, so \
         recipe `{}` (and any other recipe with `[model] revision`) runs its files at the \
         repository's default revision instead of `{}`; update the plugin to pin them",
        recipe.id,
        recipe.model.revision.as_deref().unwrap_or_default()
    );
    true
}

/// Refuses every external `$ref`: the support check reads no file and no URL (design D1), even
/// where the workspace enables `jsonschema`'s retrieving features for other crates.
struct NoRetrieval;

impl jsonschema::Retrieve for NoRetrieval {
    fn retrieve(
        &self,
        uri: &jsonschema::Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        Err(format!("external schema reference `{}` is not read", uri.as_str()).into())
    }
}

fn check_against_schema(schema: &Value, options: &Value) -> Support {
    let Some(failures) = failures(schema, options) else {
        return Support::Unknown;
    };
    match failures.into_iter().next() {
        None => Support::Supported,
        Some((option, reason)) => Support::Unsupported { option, reason },
    }
}

/// The options `schema` refuses, as `(option, reason)`, sorted. `None` when the schema cannot be
/// compiled.
fn failures(schema: &Value, options: &Value) -> Option<Vec<(String, String)>> {
    let validator = jsonschema::options()
        .with_retriever(NoRetrieval)
        .build(schema)
        .ok()?;
    let mut failures: Vec<(String, String)> = validator
        .iter_errors(options)
        .map(|error| {
            use jsonschema::error::ValidationErrorKind as Kind;
            let path = pointer_to_option(&error.instance_path().to_string());
            if let Kind::AdditionalProperties { unexpected } = error.kind() {
                let name = unexpected.first().cloned().unwrap_or_default();
                let option = if path.is_empty() {
                    name
                } else {
                    format!("{path}.{name}")
                };
                let reason = format!("this provider has no option `{option}`");
                return (option, reason);
            }
            let option = path;
            let reason = if option.is_empty() {
                format!("the provider does not accept the recipe's options: {error}")
            } else {
                format!("this provider does not accept the value of `{option}`: {error}")
            };
            (option, reason)
        })
        .collect();
    failures.sort();
    Some(failures)
}

/// `/speculative/type` → `speculative.type`.
fn pointer_to_option(pointer: &str) -> String {
    pointer
        .split('/')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(".")
}

// ---- trusted pins file -----------------------------------------------------------------------

/// How a trusted artifact is verified when it is loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trust {
    /// Its signature verifies for the signer QueryMT trusts for its own plugins.
    HostSigner,
    /// Its signature verifies for the entry's `signer`.
    Signer,
    /// Only its digest is checked.
    Digest,
}

impl Trust {
    pub fn as_str(self) -> &'static str {
        match self {
            Trust::HostSigner => "host-signer",
            Trust::Signer => "signer",
            Trust::Digest => "digest",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "host-signer" => Some(Trust::HostSigner),
            "signer" => Some(Trust::Signer),
            "digest" => Some(Trust::Digest),
            _ => None,
        }
    }
}

/// One `[[provider]]` entry of `recipes/providers.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedPin {
    pub artifact: String,
    /// The provider type the artifact must report.
    pub factory: String,
    pub kind: String,
    pub features: Vec<String>,
    pub signer: Option<String>,
    pub trust: Trust,
}

impl TrustedPin {
    /// The digest of the artifact, `sha256:<64 hex digits>`.
    pub fn digest(&self) -> &str {
        self.artifact
            .rsplit_once('@')
            .map(|(_, d)| d)
            .unwrap_or_default()
    }

    /// The registry entry of this trusted artifact (design D15): locked, so the registry checks
    /// its digest, `kind` and `features`, and with the signature policy `trust` stands for.
    pub fn provider_config(&self) -> querymt::plugin::host::ProviderConfig {
        use querymt::plugin::host::{ProviderConfig, SignaturePolicy};
        let (signature_policy, signer) = match self.trust {
            Trust::HostSigner => (SignaturePolicy::HostSigner, None),
            Trust::Signer => (
                SignaturePolicy::Signer(self.signer.clone().unwrap_or_default()),
                self.signer.clone(),
            ),
            Trust::Digest => (SignaturePolicy::DigestOnly, None),
        };
        ProviderConfig {
            name: self.provider_name(),
            path: self.artifact.clone(),
            locked: true,
            factory: Some(self.factory.clone()),
            kind: Some(self.kind.clone()),
            features: self.features.clone(),
            signer,
            signature_policy,
            ..ProviderConfig::default()
        }
    }

    /// The name the agent registers the provider under (`<type>-<12 hex digits>`).
    pub fn provider_name(&self) -> String {
        let digest = self.digest();
        let hex = digest.strip_prefix("sha256:").unwrap_or(digest);
        format!("{}-{}", self.factory, &hex[..hex.len().min(12)])
    }
}

/// The error of an invalid pins file: the file, the key, and what is wrong.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{file}: {key}: {message}")]
pub struct PinsError {
    pub file: String,
    pub key: String,
    pub message: String,
}

const PINS_FILE: &str = "providers.toml";
const PINS_NAME: &str = "recipes/providers.toml";

/// The trusted pinned artifacts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pins {
    entries: Vec<TrustedPin>,
}

impl Pins {
    pub fn entries(&self) -> &[TrustedPin] {
        &self.entries
    }

    /// The path of the file in the recipes folder.
    pub fn path_in(recipes_dir: &Path) -> PathBuf {
        recipes_dir.join(PINS_FILE)
    }

    /// The trust entry of `artifact`, if any.
    pub fn find(&self, artifact: &str) -> Option<&TrustedPin> {
        self.entries.iter().find(|e| e.artifact == artifact)
    }

    /// Whether the artifact is trusted.
    pub fn is_trusted(&self, artifact: &str) -> bool {
        self.find(artifact).is_some()
    }

    /// Record trust; an entry for the same artifact is replaced.
    pub fn trust(&mut self, entry: TrustedPin) {
        match self
            .entries
            .iter_mut()
            .find(|e| e.artifact == entry.artifact)
        {
            Some(existing) => *existing = entry,
            None => self.entries.push(entry),
        }
    }

    /// Withdraw trust. Returns whether there was an entry.
    pub fn remove(&mut self, artifact: &str) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.artifact != artifact);
        self.entries.len() != before
    }

    /// Read `<recipes_dir>/providers.toml`. A missing file trusts nothing. An invalid file is an
    /// error and none of its entries is used.
    pub fn load(recipes_dir: &Path) -> Result<Pins, PinsError> {
        let path = Self::path_in(recipes_dir);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Pins::default()),
            Err(e) => return Err(pins_error("", format!("cannot be read: {e}"))),
        };
        Self::parse(&text)
    }

    /// Parse the text of a pins file.
    pub fn parse(text: &str) -> Result<Pins, PinsError> {
        let mut table: toml::Table = toml::from_str(text)
            .map_err(|e| pins_error("", format!("not a valid TOML document: {e}")))?;
        let entries = match table.remove("provider") {
            None => Vec::new(),
            Some(toml::Value::Array(items)) => items,
            Some(_) => {
                return Err(pins_error(
                    "provider",
                    "must be an array of [[provider]] tables",
                ));
            }
        };
        if let Some(key) = table.keys().next() {
            return Err(pins_error(key, "is not a key of the pins file"));
        }
        let mut pins = Pins::default();
        for (i, item) in entries.into_iter().enumerate() {
            let toml::Value::Table(mut entry) = item else {
                return Err(pins_error(format!("provider[{i}]"), "must be a table"));
            };
            let key = |name: &str| format!("provider[{i}].{name}");
            let mut string = |name: &str| -> Result<Option<String>, PinsError> {
                match entry.remove(name) {
                    None => Ok(None),
                    Some(toml::Value::String(s)) if !s.is_empty() => Ok(Some(s)),
                    Some(_) => Err(pins_error(key(name), "must be a non-empty string")),
                }
            };
            let artifact =
                string("artifact")?.ok_or_else(|| pins_error(key("artifact"), "is required"))?;
            if let Err(e) = check_artifact(&artifact) {
                return Err(pins_error(key("artifact"), e));
            }
            if pins.is_trusted(&artifact) {
                return Err(pins_error(key("artifact"), "is listed twice"));
            }
            let factory =
                string("factory")?.ok_or_else(|| pins_error(key("factory"), "is required"))?;
            if split_provider_type(&factory).is_err() {
                return Err(pins_error(
                    key("factory"),
                    "must be a provider type `<base>` or `<base>+<build>`",
                ));
            }
            let kind = string("kind")?.unwrap_or_else(|| "native".to_string());
            if !matches!(kind.as_str(), "native" | "wasm") {
                return Err(pins_error(key("kind"), "must be native or wasm"));
            }
            let signer = string("signer")?;
            let trust_text =
                string("trust")?.ok_or_else(|| pins_error(key("trust"), "is required"))?;
            let trust = Trust::parse(&trust_text)
                .ok_or_else(|| pins_error(key("trust"), "must be host-signer, signer or digest"))?;
            if trust == Trust::Signer && signer.is_none() {
                return Err(pins_error(
                    key("signer"),
                    "is required when trust is `signer`",
                ));
            }
            let features = match entry.remove("features") {
                None => Vec::new(),
                Some(toml::Value::Array(items)) => {
                    let mut out = Vec::new();
                    for item in items {
                        match item {
                            toml::Value::String(s) if !s.is_empty() => out.push(s),
                            _ => {
                                return Err(pins_error(
                                    key("features"),
                                    "must be an array of strings",
                                ));
                            }
                        }
                    }
                    if out.len() > 1 {
                        return Err(pins_error(key("features"), "may name at most one feature"));
                    }
                    out
                }
                Some(_) => {
                    return Err(pins_error(key("features"), "must be an array of strings"));
                }
            };
            if let Some(extra) = entry.keys().next() {
                return Err(pins_error(key(extra), "is not a key of a pins entry"));
            }
            pins.entries.push(TrustedPin {
                artifact,
                factory,
                kind,
                features,
                signer,
                trust,
            });
        }
        Ok(pins)
    }

    /// The text of the file.
    pub fn render(&self) -> String {
        let mut out = String::from(
            "# Provider builds you trusted (qmt recipes, QueryMT Desktop). Remove an entry to withdraw trust.\n",
        );
        for entry in &self.entries {
            out.push_str("\n[[provider]]\n");
            out.push_str(&format!("artifact = {}\n", toml_string(&entry.artifact)));
            out.push_str(&format!("factory = {}\n", toml_string(&entry.factory)));
            out.push_str(&format!("kind = {}\n", toml_string(&entry.kind)));
            if !entry.features.is_empty() {
                out.push_str(&format!(
                    "features = [{}]\n",
                    entry
                        .features
                        .iter()
                        .map(|f| toml_string(f))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            if let Some(signer) = &entry.signer {
                out.push_str(&format!("signer = {}\n", toml_string(signer)));
            }
            out.push_str(&format!("trust = {}\n", toml_string(entry.trust.as_str())));
        }
        out
    }

    /// Write the file into `recipes_dir`, creating the folder. The file is replaced only once the
    /// new text is written in full, so a failed write keeps the previous entries.
    pub fn save(&self, recipes_dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(recipes_dir)?;
        let path = Self::path_in(recipes_dir);
        let partial = recipes_dir.join(format!(".{PINS_FILE}.{}.tmp", std::process::id()));
        let written =
            std::fs::write(&partial, self.render()).and_then(|()| std::fs::rename(&partial, &path));
        if written.is_err() {
            let _ = std::fs::remove_file(&partial);
        }
        written
    }
}

fn toml_string(value: &str) -> String {
    toml::Value::String(value.to_string()).to_string()
}

fn pins_error(key: impl Into<String>, message: impl Into<String>) -> PinsError {
    PinsError {
        file: PINS_NAME.to_string(),
        key: key.into(),
        message: message.into(),
    }
}

/// `oci://<image>@sha256:<64 hex digits>`, by the rule recipes and profile pins share
/// (`ProviderConfig::parse_pinned_reference`, design D15).
fn check_artifact(artifact: &str) -> Result<(), &'static str> {
    use querymt::plugin::host::{PinnedReferenceError as E, ProviderConfig};
    ProviderConfig::parse_pinned_reference(artifact)
        .map(|_| ())
        .map_err(|error| match error {
            E::NotOci => "must start with oci://",
            E::NoDigest => "must pin a digest with @sha256:",
            E::EmptyImage => "names no image",
            E::InvalidDigest => "has an invalid digest",
        })
}

// ---- the trust decision ----------------------------------------------------------------------

/// The answer of a signature check that fetches no artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureResult {
    Verified,
    NotVerified,
    /// The registry could not be reached.
    Unchecked,
}

/// Checks the signature of an artifact for a signer (a GitHub repository), or for the signer
/// QueryMT trusts for its own plugins when `signer` is `None`, without fetching the artifact.
#[async_trait]
pub trait SignatureChecker: Send + Sync {
    async fn check(&self, artifact: &str, signer: Option<&str>) -> SignatureResult;
}

/// What the user is shown before trusting an artifact that is not signed by the host's signer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confirmation {
    pub artifact: String,
    pub digest: String,
    pub factory: String,
    /// What was verified.
    pub outcome: ConfirmOutcome,
    /// The entry recorded when the user confirms.
    pub entry: TrustedPin,
}

/// What the signature check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmOutcome {
    /// The signature verified for the signer the recipe names.
    SignedBy(String),
    /// No signature verified.
    Unsigned,
    /// The signature could not be checked.
    Unchecked,
}

impl Confirmation {
    /// One line that says what was verified.
    pub fn describe(&self) -> String {
        match &self.outcome {
            ConfirmOutcome::SignedBy(signer) => {
                format!(
                    "The signature verified for {signer}, which QueryMT does not trust for its own plugins."
                )
            }
            ConfirmOutcome::Unsigned => "No signature verified.".to_string(),
            ConfirmOutcome::Unchecked => {
                "The signature could not be checked: the registry could not be reached.".to_string()
            }
        }
    }
}

/// The decision about a pinned artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustDecision {
    /// The digest is in the pins file.
    AlreadyTrusted(TrustedPin),
    /// Its signature verifies for the host's signer: record this entry, no question.
    TrustedByHostSigner(TrustedPin),
    /// The user must confirm; on confirmation record `Confirmation::entry`.
    NeedsConfirmation(Confirmation),
}

/// Decide whether the artifact pinned by a recipe of type `factory` is trusted (design D15).
pub async fn decide(
    pins: &Pins,
    factory: &str,
    pin: &Pin,
    checker: &dyn SignatureChecker,
) -> TrustDecision {
    if let Some(entry) = pins.find(&pin.artifact) {
        return TrustDecision::AlreadyTrusted(entry.clone());
    }
    let entry = |trust: Trust| TrustedPin {
        artifact: pin.artifact.clone(),
        factory: factory.to_string(),
        kind: pin.kind.clone(),
        features: pin.features.clone(),
        signer: if trust == Trust::HostSigner {
            None
        } else {
            pin.signer.clone()
        },
        trust,
    };
    let confirm = |outcome: ConfirmOutcome, trust: Trust| {
        TrustDecision::NeedsConfirmation(Confirmation {
            artifact: pin.artifact.clone(),
            digest: pin.digest().to_string(),
            factory: factory.to_string(),
            outcome,
            entry: entry(trust),
        })
    };
    match checker.check(&pin.artifact, None).await {
        SignatureResult::Verified => TrustDecision::TrustedByHostSigner(entry(Trust::HostSigner)),
        SignatureResult::Unchecked => confirm(ConfirmOutcome::Unchecked, Trust::Digest),
        SignatureResult::NotVerified => match &pin.signer {
            Some(signer) => match checker.check(&pin.artifact, Some(signer)).await {
                SignatureResult::Verified => {
                    confirm(ConfirmOutcome::SignedBy(signer.clone()), Trust::Signer)
                }
                SignatureResult::Unchecked => confirm(ConfirmOutcome::Unchecked, Trust::Digest),
                SignatureResult::NotVerified => confirm(ConfirmOutcome::Unsigned, Trust::Digest),
            },
            None => confirm(ConfirmOutcome::Unsigned, Trust::Digest),
        },
    }
}

/// The error for a recipe whose pinned artifact reports another type than the recipe's.
pub fn type_mismatch(recipe_type: &str, reported: &str) -> RecipeError {
    RecipeError::general(format!(
        "the pinned provider build reports `{reported}`, but the recipe is for `{recipe_type}`"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::Recipe;

    const DIGEST: &str = "3f2a9c1e77b0aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    pub(super) fn recipe(provider: &str) -> Recipe {
        Recipe::parse(&format!(
            "format = 1\nid = \"r\"\ntitle = \"R\"\n[provider]\n{provider}\n[model]\nref = \"hf:o/r:m.gguf\"\n"
        ))
        .unwrap()
    }

    fn info(name: &str, provider_type: &str) -> ProviderInfo {
        ProviderInfo {
            name: name.into(),
            provider_type: provider_type.into(),
        }
    }

    fn names(targets: &[Target]) -> Vec<&str> {
        targets.iter().map(|t| t.name.as_str()).collect()
    }

    #[test]
    fn provider_named_freely() {
        let r = recipe("factory = \"llama_cpp\"");
        let t = targets(&r, &[info("fubar", "llama_cpp")]);
        assert_eq!(names(&t), ["fubar"]);
        assert!(!t[0].host_added);
    }

    #[test]
    fn base_recipe_on_a_patched_build() {
        let r = recipe("factory = \"llama_cpp\"");
        assert_eq!(
            names(&targets(&r, &[info("p", "llama_cpp+club3090")])),
            ["p"]
        );
        assert!(runs("llama_cpp", "llama_cpp+club3090"));
    }

    #[test]
    fn build_recipe_on_the_base_provider() {
        let r = recipe("factory = \"llama_cpp+club3090\"");
        assert!(targets(&r, &[info("p", "llama_cpp")]).is_empty());
        assert!(!runs("llama_cpp+club3090", "llama_cpp"));
        assert!(!runs("llama_cpp+club3090", "llama_cpp+other"));
        assert!(runs("llama_cpp+club3090", "llama_cpp+club3090"));
    }

    #[test]
    fn provider_of_another_engine() {
        let r = recipe("factory = \"llama_cpp\"");
        assert!(targets(&r, &[info("m", "mistralrs")]).is_empty());
        assert!(!runs("llama_cpp", "mistralrs"));
        assert!(!runs("llama_cpp", "llama_cppx"));
    }

    fn pinned(signer: &str) -> Recipe {
        recipe(&format!(
            "factory = \"llama_cpp+club3090\"\nartifact = \"oci://ghcr.io/acme/llama-cpp-club3090@sha256:{DIGEST}\"{signer}"
        ))
    }

    #[test]
    fn pin_does_not_narrow_the_match() {
        // A provider of the recipe's type, loaded from another artifact, runs it; the pin is
        // not used.
        let t = targets(&pinned(""), &[info("mine", "llama_cpp+club3090")]);
        assert_eq!(names(&t), ["mine"]);
        assert!(!t[0].host_added);
    }

    #[test]
    fn pinned_recipe_without_a_configured_build() {
        let t = targets(&pinned(""), &[info("p", "llama_cpp")]);
        assert_eq!(names(&t), ["llama_cpp+club3090-3f2a9c1e77b0"]);
        assert!(t[0].host_added);
        assert_eq!(t[0].provider_type, "llama_cpp+club3090");
    }

    #[test]
    fn build_recipe_without_a_pin_or_a_provider() {
        let r = recipe("factory = \"llama_cpp+club3090\"");
        assert!(targets(&r, &[]).is_empty());
        assert!(targets(&r, &[info("p", "llama_cpp")]).is_empty());
    }

    #[test]
    fn one_model_id_per_provider() {
        let r = recipe("factory = \"llama_cpp\"");
        let t = targets(
            &r,
            &[info("llama_cpp", "llama_cpp"), info("fubar", "llama_cpp")],
        );
        let ids: Vec<String> = t.iter().map(|t| r.model_id(&t.name, None)).collect();
        assert_eq!(ids, ["llama_cpp/recipe:r", "fubar/recipe:r"]);
    }

    #[test]
    fn artifact_that_reports_another_type_is_named() {
        let e = type_mismatch("llama_cpp+club3090", "llama_cpp");
        let text = e.to_string();
        assert!(
            text.contains("llama_cpp+club3090") && text.contains("`llama_cpp`"),
            "{text}"
        );
    }
}

#[cfg(test)]
mod support_tests {
    use super::tests::recipe;
    use super::*;
    use serde_json::json;

    fn base_schema() -> Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "model": {"type": "string"},
                "n_ctx": {"type": "integer", "minimum": 0},
                "speculative": {
                    "type": "object",
                    "properties": {"type": {"type": "string", "enum": ["mtp", "ngram"]}},
                    "required": ["type"]
                }
            }
        })
    }

    fn patched_schema() -> Value {
        let mut schema = base_schema();
        schema["properties"]["dspark_window"] = json!({"type": "integer"});
        schema["properties"]["speculative"]["properties"]["type"]["enum"] =
            json!(["mtp", "ngram", "draft-dspark"]);
        schema
    }

    #[test]
    fn external_schema_reference_is_not_read() {
        let r = recipe("factory = \"llama_cpp\"");
        let schema = json!({
            "type": "object",
            "properties": {"n_ctx": {"$ref": "http://127.0.0.1:1/options.json"}}
        });
        assert_eq!(support(&r, None, Some(&schema), "p"), Support::Unknown);
    }

    #[test]
    fn recipe_every_build_supports() {
        let r = recipe("factory = \"llama_cpp\"");
        let r = Recipe::parse(&format!("{}[config]\nn_ctx = 131072\n", r.raw)).unwrap();
        assert_eq!(
            support(&r, None, Some(&base_schema()), "p"),
            Support::Supported
        );
        assert_eq!(
            support(&r, None, Some(&patched_schema()), "p"),
            Support::Supported
        );
    }

    #[test]
    fn option_the_build_lacks() {
        let r = recipe("factory = \"llama_cpp+club3090\"");
        let r = Recipe::parse(&format!("{}[config]\ndspark_window = 4\n", r.raw)).unwrap();
        match support(&r, None, Some(&base_schema()), "p") {
            Support::Unsupported { option, reason } => {
                assert_eq!(option, "dspark_window");
                assert!(reason.contains("dspark_window"), "{reason}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            support(&r, None, Some(&patched_schema()), "p"),
            Support::Supported
        );
    }

    #[test]
    fn value_only_the_patched_build_accepts() {
        let r = recipe("factory = \"llama_cpp\"");
        let r = Recipe::parse(&format!(
            "{}[config]\nspeculative = {{ type = \"draft-dspark\" }}\n",
            r.raw
        ))
        .unwrap();
        match support(&r, None, Some(&base_schema()), "p") {
            Support::Unsupported { option, .. } => assert_eq!(option, "speculative.type"),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            support(&r, None, Some(&patched_schema()), "p"),
            Support::Supported
        );
    }

    #[test]
    fn support_unknown_before_the_artifact_is_fetched() {
        let r = recipe("factory = \"llama_cpp\"");
        assert_eq!(support(&r, None, None, "p"), Support::Unknown);
        assert_eq!(support_all(&r, None, "p").recipe, Support::Unknown);
    }

    const PINNED: &str = "29b3d2c34632b7d5f2df1a915c00cba1657d00b2";

    fn pinned_recipe() -> Recipe {
        let r = recipe("factory = \"llama_cpp\"");
        Recipe::parse(&format!(
            "{}revision = \"{PINNED}\"\n[config]\nn_ctx = 8192\n",
            r.raw
        ))
        .unwrap()
    }

    fn with_revision(mut schema: Value) -> Value {
        schema["properties"]["revision"] = json!({"type": ["string", "null"]});
        schema
    }

    /// llama_cpp 1.2.0 has no option `revision` and denies unknown options: a pinned recipe
    /// stays supported, its options and file lookups lose the revision, and one warning is
    /// logged however often the rule is applied.
    #[test]
    fn a_schema_without_revision_drops_it_and_warns_once() {
        let r = pinned_recipe();
        let schema = base_schema();
        assert_eq!(
            support(&r, None, Some(&schema), "llama_cpp"),
            Support::Supported
        );
        assert!(
            !support_all(&r, Some(&schema), "llama_cpp")
                .recipe
                .is_unsupported()
        );

        let warned = AtomicBool::new(false);
        let options =
            provider_options_warning(&r, None, Some(&schema), "llama_cpp", &warned).unwrap();
        assert!(!options.contains_key("revision"), "{options:?}");
        assert_eq!(options["model"], json!("hf:o/r:m.gguf"));
        assert_eq!(options["n_ctx"], json!(8192));
        assert!(warned.load(Ordering::Relaxed), "the drop is warned about");
        assert_eq!(
            fetch_revision_warning(&r, Some(&schema), "llama_cpp", &warned),
            None,
            "the files are looked for at the repository default"
        );
        // The warning fires once per process: the flag is set, later drops log nothing.
        assert!(!warn_unpinned(&r, "llama_cpp", &warned));
        let fresh = AtomicBool::new(false);
        assert!(warn_unpinned(&r, "llama_cpp", &fresh));
        assert!(!warn_unpinned(&r, "other", &fresh));
    }

    #[test]
    fn a_schema_with_revision_gets_it() {
        let r = pinned_recipe();
        let schema = with_revision(base_schema());
        assert_eq!(
            support(&r, None, Some(&schema), "llama_cpp"),
            Support::Supported
        );
        let warned = AtomicBool::new(false);
        let options =
            provider_options_warning(&r, None, Some(&schema), "llama_cpp", &warned).unwrap();
        assert_eq!(options["revision"], json!(PINNED));
        assert_eq!(
            fetch_revision_warning(&r, Some(&schema), "llama_cpp", &warned),
            Some(PINNED)
        );
        assert!(!warned.load(Ordering::Relaxed), "nothing is dropped");
    }

    /// Without a schema support stays unknown and the revision is passed: a build that lacks
    /// the option refuses it by name instead of running other files than the recipe pins.
    #[test]
    fn without_a_schema_the_revision_is_passed() {
        let r = pinned_recipe();
        assert_eq!(support(&r, None, None, "llama_cpp"), Support::Unknown);
        let warned = AtomicBool::new(false);
        let options = provider_options_warning(&r, None, None, "llama_cpp", &warned).unwrap();
        assert_eq!(options["revision"], json!(PINNED));
        assert_eq!(
            fetch_revision_warning(&r, None, "llama_cpp", &warned),
            Some(PINNED)
        );
        assert!(!warned.load(Ordering::Relaxed));
    }

    /// Only `revision` is forgiven: another option the build lacks still makes the recipe
    /// unsupported, also next to a dropped revision.
    #[test]
    fn other_missing_options_still_make_it_unsupported() {
        // Only a recipe for a build may set an option outside the allowed list.
        let r = pinned_recipe();
        let r = Recipe::parse(
            &r.raw
                .replace("n_ctx = 8192", "dspark_window = 4")
                .replace("\"llama_cpp\"", "\"llama_cpp+club3090\""),
        )
        .unwrap();
        match support(&r, None, Some(&base_schema()), "llama_cpp") {
            Support::Unsupported { option, .. } => assert_eq!(option, "dspark_window"),
            other => panic!("{other:?}"),
        }
        // An unpinned recipe is unaffected.
        let unpinned = recipe("factory = \"llama_cpp\"");
        let warned = AtomicBool::new(false);
        let options =
            provider_options_warning(&unpinned, None, Some(&base_schema()), "p", &warned).unwrap();
        assert!(!options.contains_key("revision"));
        assert!(!warned.load(Ordering::Relaxed));
        assert_eq!(fetch_revision_warning(&unpinned, None, "p", &warned), None);
    }

    #[test]
    fn variants_are_checked_on_their_own() {
        let r = recipe("factory = \"llama_cpp+club3090\"");
        let r = Recipe::parse(&format!(
            "{}[[variant]]\nid = \"v\"\nname = \"V\"\n[variant.config]\ndspark_window = 4\n",
            r.raw
        ))
        .unwrap();
        let all = support_all(&r, Some(&base_schema()), "p");
        assert_eq!(all.recipe, Support::Supported);
        assert!(all.of(Some("v")).is_unsupported());
        assert!(all.of(None).is_supported());
    }
}

#[cfg(test)]
mod pins_tests {
    use super::*;
    use std::sync::Mutex;

    const DIGEST: &str = "3f2a9c1e77b0aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn artifact() -> String {
        format!("oci://ghcr.io/acme/llama-cpp-club3090@sha256:{DIGEST}")
    }

    fn pin(signer: Option<&str>) -> Pin {
        Pin {
            artifact: artifact(),
            kind: "native".into(),
            features: Vec::new(),
            signer: signer.map(str::to_string),
        }
    }

    /// Answers per signer: `None` is the host's signer.
    struct Fake {
        host: SignatureResult,
        named: SignatureResult,
        asked: Mutex<Vec<Option<String>>>,
    }

    impl Fake {
        fn new(host: SignatureResult, named: SignatureResult) -> Self {
            Self {
                host,
                named,
                asked: Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait]
    impl SignatureChecker for Fake {
        async fn check(&self, _artifact: &str, signer: Option<&str>) -> SignatureResult {
            self.asked.lock().unwrap().push(signer.map(str::to_string));
            if signer.is_none() {
                self.host
            } else {
                self.named
            }
        }
    }

    #[tokio::test]
    async fn artifact_signed_by_the_trusted_signer() {
        let fake = Fake::new(SignatureResult::Verified, SignatureResult::NotVerified);
        let decision = decide(&Pins::default(), "llama_cpp+club3090", &pin(None), &fake).await;
        match decision {
            TrustDecision::TrustedByHostSigner(entry) => {
                assert_eq!(entry.trust, Trust::HostSigner);
                assert_eq!(entry.factory, "llama_cpp+club3090");
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn artifact_signed_by_the_signer_the_recipe_names() {
        let fake = Fake::new(SignatureResult::NotVerified, SignatureResult::Verified);
        let decision = decide(
            &Pins::default(),
            "llama_cpp+club3090",
            &pin(Some("acme/llama-cpp-club3090")),
            &fake,
        )
        .await;
        let TrustDecision::NeedsConfirmation(confirm) = decision else {
            panic!("confirmation expected");
        };
        assert!(confirm.describe().contains("acme/llama-cpp-club3090"));
        assert_eq!(confirm.digest, format!("sha256:{DIGEST}"));
        assert_eq!(confirm.entry.trust, Trust::Signer);
        assert_eq!(
            confirm.entry.signer.as_deref(),
            Some("acme/llama-cpp-club3090")
        );
    }

    #[tokio::test]
    async fn artifact_without_a_signature() {
        let fake = Fake::new(SignatureResult::NotVerified, SignatureResult::NotVerified);
        let decision = decide(&Pins::default(), "llama_cpp+club3090", &pin(None), &fake).await;
        let TrustDecision::NeedsConfirmation(confirm) = decision else {
            panic!("confirmation expected");
        };
        assert!(confirm.describe().contains("No signature verified"));
        assert_eq!(confirm.entry.trust, Trust::Digest);
    }

    #[tokio::test]
    async fn signature_cannot_be_checked() {
        let fake = Fake::new(SignatureResult::Unchecked, SignatureResult::Unchecked);
        let decision = decide(
            &Pins::default(),
            "llama_cpp+club3090",
            &pin(Some("acme/x")),
            &fake,
        )
        .await;
        let TrustDecision::NeedsConfirmation(confirm) = decision else {
            panic!("confirmation expected");
        };
        assert!(confirm.describe().contains("could not be checked"));
    }

    #[tokio::test]
    async fn recipe_pins_a_new_digest() {
        let fake = Fake::new(SignatureResult::NotVerified, SignatureResult::NotVerified);
        let mut pins = Pins::default();
        let first = decide(&pins, "llama_cpp+club3090", &pin(None), &fake).await;
        let TrustDecision::NeedsConfirmation(confirm) = first else {
            panic!()
        };
        pins.trust(confirm.entry);
        // The same artifact is trusted now, without a signature check.
        let again = decide(&pins, "llama_cpp+club3090", &pin(None), &fake).await;
        assert!(matches!(again, TrustDecision::AlreadyTrusted(_)));
        // Another digest is not.
        let mut other = pin(None);
        other.artifact = format!(
            "oci://ghcr.io/acme/llama-cpp-club3090@sha256:{}",
            "b".repeat(64)
        );
        let decision = decide(&pins, "llama_cpp+club3090", &other, &fake).await;
        assert!(matches!(decision, TrustDecision::NeedsConfirmation(_)));
    }

    #[test]
    fn no_pins_file() {
        let dir = tempfile::tempdir().unwrap();
        let pins = Pins::load(dir.path()).unwrap();
        assert!(pins.entries().is_empty());
        assert!(!pins.is_trusted(&artifact()));
    }

    #[test]
    fn trust_entry_removed_by_hand() {
        let dir = tempfile::tempdir().unwrap();
        let mut pins = Pins::default();
        pins.trust(TrustedPin {
            artifact: artifact(),
            factory: "llama_cpp+club3090".into(),
            kind: "native".into(),
            features: vec!["cuda12.9".into()],
            signer: Some("acme/x".into()),
            trust: Trust::Signer,
        });
        pins.save(dir.path()).unwrap();
        assert!(Pins::load(dir.path()).unwrap().is_trusted(&artifact()));
        assert_eq!(Pins::load(dir.path()).unwrap(), pins);
        // The user deletes the entry.
        std::fs::write(Pins::path_in(dir.path()), "").unwrap();
        assert!(!Pins::load(dir.path()).unwrap().is_trusted(&artifact()));
    }

    #[test]
    fn invalid_pins_file() {
        let text = format!(
            "[[provider]]\nartifact = \"{}\"\nfactory = \"llama_cpp+club3090\"\ntrust = \"always\"\n",
            artifact()
        );
        let error = Pins::parse(&text).unwrap_err();
        assert_eq!(error.key, "provider[0].trust");
        assert!(error.to_string().contains("recipes/providers.toml"));
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(Pins::path_in(dir.path()), text).unwrap();
        assert!(Pins::load(dir.path()).is_err());
    }

    #[test]
    fn pins_file_keys() {
        let entry = |extra: &str| {
            format!(
                "[[provider]]\nartifact = \"{}\"\nfactory = \"llama_cpp\"\n{extra}",
                artifact()
            )
        };
        // Defaults: kind native, no features, no signer.
        let pins = Pins::parse(&entry("trust = \"digest\"\n")).unwrap();
        let e = &pins.entries()[0];
        assert_eq!(
            (e.kind.as_str(), e.features.len(), e.signer.is_none()),
            ("native", 0, true)
        );
        assert_eq!(e.provider_name(), "llama_cpp-3f2a9c1e77b0");
        // Accepted values.
        let ok =
            entry("trust = \"signer\"\nsigner = \"a/b\"\nkind = \"wasm\"\nfeatures = [\"f\"]\n");
        assert_eq!(Pins::parse(&ok).unwrap().entries()[0].features, ["f"]);
        // Rejected values, each naming its key.
        for (extra, key) in [
            ("", "provider[0].trust"),
            ("trust = \"signer\"\n", "provider[0].signer"),
            ("trust = \"digest\"\nkind = \"exe\"\n", "provider[0].kind"),
            (
                "trust = \"digest\"\nfeatures = [\"a\", \"b\"]\n",
                "provider[0].features",
            ),
            ("trust = \"digest\"\nextra = 1\n", "provider[0].extra"),
        ] {
            assert_eq!(Pins::parse(&entry(extra)).unwrap_err().key, key, "{extra}");
        }
        let twice = format!(
            "{}{}",
            entry("trust = \"digest\"\n"),
            entry("trust = \"digest\"\n")
        );
        assert_eq!(Pins::parse(&twice).unwrap_err().key, "provider[1].artifact");
        let tag = "[[provider]]\nartifact = \"oci://x/y:v1\"\nfactory = \"llama_cpp\"\ntrust = \"digest\"\n";
        assert_eq!(Pins::parse(tag).unwrap_err().key, "provider[0].artifact");
        assert_eq!(Pins::parse("other = 1\n").unwrap_err().key, "other");
    }
}
