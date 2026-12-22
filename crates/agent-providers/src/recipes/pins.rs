//! Provider types and pinned builds in the agent (design D14, D15): what each provider is (the
//! type its plugin reports and its option schema), which providers a recipe is listed under,
//! registering trusted pinned artifacts as host-added providers, and trusting a pin.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use querymt::plugin::LLMProviderFactory;
use querymt::plugin::host::PluginRegistry;
use querymt_recipes::document::{Pin, Recipe};
use querymt_recipes::provider::{
    self, ConfirmOutcome, Confirmation, Pins, SignatureChecker, SignatureResult, Trust,
    TrustDecision, TrustedPin,
};
use querymt_recipes::resolve::ProviderView;
use serde_json::Value;

use super::{RecipeService, SelectError, lock};
use crate::model_registry::RecipePin;

/// What a provider is, as far as recipes are concerned.
#[derive(Debug, Clone)]
pub struct ProviderFact {
    /// The name the provider is configured (or host-added) under.
    pub name: String,
    /// The type its plugin reports (`<base>` or `<base>+<build>`).
    pub provider_type: String,
    /// Its option schema, when its factory is loaded.
    pub schema: Option<Value>,
    /// The provider is a trusted pinned build added by the host, not a configured one.
    pub host_added: bool,
    /// The factory is loaded.
    pub loaded: bool,
    /// The pinned artifact is on this machine (loaded, or in the plugin cache).
    pub cached: bool,
}

impl ProviderFact {
    pub fn from_factory(
        name: &str,
        factory: &dyn LLMProviderFactory,
        host_added: bool,
    ) -> ProviderFact {
        ProviderFact {
            name: name.to_string(),
            provider_type: factory.name().to_string(),
            schema: serde_json::from_str(&factory.config_schema()).ok(),
            host_added,
            loaded: true,
            cached: true,
        }
    }

    /// A host-added provider whose artifact is not loaded: its options are not known.
    pub fn unloaded_host_added(name: &str, provider_type: &str, cached: bool) -> ProviderFact {
        ProviderFact {
            name: name.to_string(),
            provider_type: provider_type.to_string(),
            schema: None,
            host_added: true,
            loaded: false,
            cached,
        }
    }

    /// A configured provider of a known type and no schema (tests).
    pub fn configured(name: &str, provider_type: &str) -> ProviderFact {
        ProviderFact {
            name: name.to_string(),
            provider_type: provider_type.to_string(),
            schema: None,
            host_added: false,
            loaded: true,
            cached: true,
        }
    }

    pub fn view(&self) -> ProviderView<'_> {
        ProviderView {
            provider_type: &self.provider_type,
            schema: self.schema.as_ref(),
        }
    }

    /// Whether the files of a recipe on this provider can be used without fetching the
    /// provider first.
    pub fn fetched(&self) -> bool {
        !self.host_added || self.loaded || self.cached
    }
}

/// The providers of an agent, by name.
#[derive(Debug, Clone, Default)]
pub struct ProviderMap {
    facts: Vec<ProviderFact>,
    /// Host-added providers are allowed (no provider is locked by a profile).
    host_added_allowed: bool,
}

impl ProviderMap {
    pub fn new(facts: Vec<ProviderFact>, host_added_allowed: bool) -> Self {
        Self {
            facts,
            host_added_allowed,
        }
    }

    /// One configured provider (tests and callers that know exactly one).
    pub fn single(name: &str, provider_type: &str) -> Self {
        Self::new(vec![ProviderFact::configured(name, provider_type)], true)
    }

    pub fn facts(&self) -> &[ProviderFact] {
        &self.facts
    }

    pub fn get(&self, name: &str) -> Option<&ProviderFact> {
        self.facts.iter().find(|fact| fact.name == name)
    }

    pub fn host_added_allowed(&self) -> bool {
        self.host_added_allowed
    }

    fn configured_infos(&self) -> Vec<provider::ProviderInfo> {
        self.facts
            .iter()
            .filter(|fact| !fact.host_added)
            .map(|fact| provider::ProviderInfo {
                name: fact.name.clone(),
                provider_type: fact.provider_type.clone(),
            })
            .collect()
    }
}

/// A provider a recipe is listed under.
#[derive(Debug, Clone)]
pub struct RecipeTarget {
    pub fact: ProviderFact,
    /// Set for a host-added provider.
    pub pin: Option<RecipePin>,
}

/// Fetches and loads a pinned artifact. Tests pass a fake that stands in for the registry pull.
#[async_trait]
pub trait PinLoader: Send + Sync {
    /// Whether the artifact is already in the plugin cache.
    fn cached(&self, registry: &PluginRegistry, entry: &TrustedPin) -> bool;
    /// Fetch (when needed) and load the added provider `name`.
    async fn load(
        &self,
        registry: &PluginRegistry,
        name: &str,
    ) -> Result<Arc<dyn LLMProviderFactory>, String>;
}

/// The real loader: the registry pulls the artifact (verifying it under the entry's signature
/// policy) and loads it.
pub struct RegistryLoader;

#[async_trait]
impl PinLoader for RegistryLoader {
    fn cached(&self, registry: &PluginRegistry, entry: &TrustedPin) -> bool {
        let reference = entry
            .artifact
            .strip_prefix("oci://")
            .unwrap_or(&entry.artifact);
        registry
            .cache_path
            .join("manifests")
            .join(format!("{}.json", reference.replace(['/', ':'], "_")))
            .exists()
    }

    async fn load(
        &self,
        registry: &PluginRegistry,
        name: &str,
    ) -> Result<Arc<dyn LLMProviderFactory>, String> {
        if let Some(factory) = registry.get(name).await {
            return Ok(factory);
        }
        // `get` only logs why it failed; load once more to give the user the reason, which
        // names the artifact and the check (digest, kind, features or signature) that failed.
        match registry.added_provider(name) {
            Some(config) => match registry.load_and_process_plugin(&config).await {
                Err(error) => Err(error.to_string()),
                Ok(_) => Err(format!(
                    "the pinned provider build `{}` could not be loaded; try again",
                    config.path
                )),
            },
            None => Err(format!(
                "the pinned provider build `{name}` is not trusted any more"
            )),
        }
    }
}

/// The real signature check: the registry's OCI downloader, without fetching the artifact.
pub struct RegistryChecker {
    pub registry: Arc<PluginRegistry>,
}

#[async_trait]
impl SignatureChecker for RegistryChecker {
    async fn check(&self, artifact: &str, signer: Option<&str>) -> SignatureResult {
        #[cfg(feature = "plugin-loaders")]
        {
            use querymt::plugin::host::SignatureCheck;
            let reference = artifact.strip_prefix("oci://").unwrap_or(artifact);
            match self
                .registry
                .oci_downloader
                .check_signature(reference, signer)
                .await
            {
                SignatureCheck::Verified => SignatureResult::Verified,
                SignatureCheck::NotVerified => SignatureResult::NotVerified,
                SignatureCheck::Unchecked => SignatureResult::Unchecked,
            }
        }
        #[cfg(not(feature = "plugin-loaders"))]
        {
            let _ = (&self.registry, artifact, signer);
            SignatureResult::Unchecked
        }
    }
}

/// How `trustProvider` ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustOutcome {
    /// Trust is recorded (or was): how the artifact is verified at load.
    Trusted(Trust),
    /// The user must confirm first.
    NeedsConfirmation(Confirmation),
    /// No saved or catalog recipe pins the artifact.
    UnknownArtifact,
    /// The pins file could not be written.
    NotSaved(String),
}

fn pin_facts(recipe: &Recipe, pin: &Pin, trusted: bool) -> RecipePin {
    let _ = recipe;
    RecipePin {
        artifact: pin.artifact.clone(),
        signer: pin.signer.clone(),
        trusted,
    }
}

impl RecipeService {
    /// The trusted pinned artifacts as last read.
    pub fn pins(&self) -> Pins {
        self.pins.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Replace the signature check (tests); by default the registry's.
    pub fn set_signature_checker(&self, checker: Arc<dyn SignatureChecker>) {
        *self.checker.write().unwrap_or_else(|e| e.into_inner()) = Some(checker);
    }

    /// Replace the pinned artifact loader (tests); by default the registry's.
    pub fn set_pin_loader(&self, loader: Arc<dyn PinLoader>) {
        *self.loader.write().unwrap_or_else(|e| e.into_inner()) = loader;
    }

    pub(crate) fn pin_loader(&self) -> Arc<dyn PinLoader> {
        Arc::clone(&self.loader.read().unwrap_or_else(|e| e.into_inner()))
    }

    fn checker_for(&self, registry: &Arc<PluginRegistry>) -> Arc<dyn SignatureChecker> {
        match self
            .checker
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            Some(checker) => checker,
            None => Arc::new(RegistryChecker {
                registry: Arc::clone(registry),
            }),
        }
    }

    /// Whether the artifact `recipe` pins is trusted, as a build of the recipe's type.
    pub fn pin_trusted(&self, recipe: &Recipe) -> bool {
        recipe.provider.pin.as_ref().is_some_and(|pin| {
            self.pins()
                .find(&pin.artifact)
                .is_some_and(|entry| entry.factory == recipe.provider.factory)
        })
    }

    /// Whether profile-locked providers forbid host-added ones.
    pub fn host_added_forbidden(registry: &PluginRegistry) -> bool {
        registry.config.providers.iter().any(|p| p.locked)
    }

    /// Add every trusted pinned artifact to the registry as a provider, and drop the ones whose
    /// trust was withdrawn. Nothing is registered in a profile with locked providers.
    pub fn register_pins(&self, registry: &PluginRegistry) {
        let forbidden = Self::host_added_forbidden(registry);
        let pins = self.pins();
        let mismatched = lock(&self.mismatched).clone();
        let wanted: HashMap<String, TrustedPin> = if forbidden {
            HashMap::new()
        } else {
            pins.entries()
                .iter()
                .map(|entry| (entry.provider_name(), entry.clone()))
                .filter(|(name, _)| !mismatched.contains(name))
                .collect()
        };
        let mut registered = lock(&self.registered);
        for (name, entry) in &wanted {
            let config = entry.provider_config();
            if let Some(current) = registry.added_provider(name) {
                if current.signature_policy == config.signature_policy
                    && current.signer == config.signer
                    && current.kind == config.kind
                    && current.features == config.features
                {
                    registered.insert(name.clone());
                    continue;
                }
                // The entry was changed (for example by hand from `digest` to `signer`): drop
                // the registration and any factory loaded under the old verification.
                registry.remove_provider(name);
            }
            match registry.add_provider(config) {
                Ok(()) => {
                    registered.insert(name.clone());
                }
                Err(error) => log::warn!("pinned provider `{name}` was not added: {error}"),
            }
        }
        let withdrawn: Vec<String> = registered
            .iter()
            .filter(|name| !wanted.contains_key(*name))
            .cloned()
            .collect();
        for name in withdrawn {
            registry.remove_provider(&name);
            registered.remove(&name);
        }
    }

    /// The providers of the registry: loaded factories (configured and host-added) and the
    /// host-added ones that are registered but not loaded.
    pub fn providers(&self, registry: &PluginRegistry) -> ProviderMap {
        let added: HashSet<String> = registry.list_added_provider_names().into_iter().collect();
        let pins = self.pins();
        let loader = self.pin_loader();
        let mut facts: Vec<ProviderFact> = registry
            .list_bindings()
            .into_iter()
            .map(|(name, factory)| {
                ProviderFact::from_factory(&name, factory.as_ref(), added.contains(&name))
            })
            .collect();
        for name in &added {
            if facts.iter().any(|fact| &fact.name == name) {
                continue;
            }
            if let Some(entry) = pins.entries().iter().find(|e| &e.provider_name() == name) {
                facts.push(ProviderFact::unloaded_host_added(
                    name,
                    &entry.factory,
                    loader.cached(registry, entry),
                ));
            }
        }
        facts.sort_by(|a, b| a.name.cmp(&b.name));
        ProviderMap::new(facts, !Self::host_added_forbidden(registry))
    }

    /// The providers `recipe` is listed under: every configured provider that runs it, else the
    /// host-added provider of its pin.
    pub fn targets_of(&self, recipe: &Recipe, providers: &ProviderMap) -> Vec<RecipeTarget> {
        let trusted = self.pin_trusted(recipe);
        provider::targets(recipe, &providers.configured_infos())
            .into_iter()
            .filter(|target| !target.host_added || providers.host_added_allowed())
            .map(|target| {
                if target.host_added {
                    let fact = providers.get(&target.name).cloned().unwrap_or_else(|| {
                        ProviderFact::unloaded_host_added(
                            &target.name,
                            &target.provider_type,
                            false,
                        )
                    });
                    let pin = recipe
                        .provider
                        .pin
                        .as_ref()
                        .map(|pin| pin_facts(recipe, pin, trusted));
                    RecipeTarget { fact, pin }
                } else {
                    let fact = providers.get(&target.name).cloned().unwrap_or_else(|| {
                        ProviderFact::configured(&target.name, &target.provider_type)
                    });
                    RecipeTarget { fact, pin: None }
                }
            })
            .collect()
    }

    /// The pinned artifact a download of `recipe` must fetch and load first: `Some` when no
    /// configured provider runs the recipe and its host-added provider is not loaded yet.
    /// `NotTrusted` (nothing fetched) when the artifact is not trusted.
    pub fn pin_to_fetch(
        &self,
        recipe: &Recipe,
        registry: &PluginRegistry,
    ) -> Result<Option<TrustedPin>, SelectError> {
        let providers = self.providers(registry);
        let targets = self.targets_of(recipe, &providers);
        let Some(target) = targets
            .first()
            .filter(|_| targets.iter().all(|t| t.fact.host_added))
        else {
            return Ok(None);
        };
        let artifact = recipe
            .provider
            .pin
            .as_ref()
            .map(|pin| pin.artifact.clone())
            .unwrap_or_default();
        let entry = self
            .pins()
            .find(&artifact)
            .filter(|entry| entry.factory == recipe.provider.factory)
            .cloned()
            .ok_or(SelectError::NotTrusted { artifact })?;
        Ok((!target.fact.loaded).then_some(entry))
    }

    /// Load the trusted pinned artifact of `entry` (fetching it when needed) and check the type
    /// it reports. A wrong type removes the provider again; the trust entry stays.
    pub(crate) async fn load_pinned(
        &self,
        registry: &PluginRegistry,
        entry: &TrustedPin,
    ) -> Result<ProviderFact, SelectError> {
        let name = entry.provider_name();
        let unavailable = |message: String| SelectError::PinUnavailable {
            artifact: entry.artifact.clone(),
            message,
        };
        let loaded = registry
            .list_bindings()
            .into_iter()
            .find(|(bound, _)| bound == &name)
            .map(|(_, factory)| factory);
        let factory = match loaded {
            Some(factory) => factory,
            None => self
                .pin_loader()
                .load(registry, &name)
                .await
                .map_err(unavailable)?,
        };
        if factory.name() != entry.factory {
            registry.remove_provider(&name);
            lock(&self.registered).remove(&name);
            lock(&self.mismatched).insert(name);
            return Err(unavailable(
                provider::type_mismatch(&entry.factory, factory.name()).to_string(),
            ));
        }
        Ok(ProviderFact::from_factory(&name, factory.as_ref(), true))
    }

    /// The provider named in a recipe model id, ready to run `recipe_id`: a configured one is
    /// loaded when needed; a host-added one must be trusted and is fetched and loaded (its type
    /// checked). Nothing untrusted is fetched or loaded.
    pub async fn provider_for_selection(
        &self,
        registry: &PluginRegistry,
        provider: &str,
        recipe_id: &str,
    ) -> Result<ProviderFact, SelectError> {
        if let Some(added) = registry.added_provider(provider) {
            let entry = self
                .pins()
                .entries()
                .iter()
                .find(|entry| entry.provider_name() == provider)
                .cloned();
            return match entry {
                Some(entry) => {
                    let loaded = registry
                        .list_bindings()
                        .iter()
                        .any(|(name, _)| name == provider);
                    if !loaded && !self.pin_loader().cached(registry, &entry) {
                        // Selecting never fetches: the recipe is not ready until its download
                        // brought the pinned artifact.
                        Ok(ProviderFact::unloaded_host_added(
                            provider,
                            &entry.factory,
                            false,
                        ))
                    } else {
                        self.load_pinned(registry, &entry).await
                    }
                }
                None => Err(SelectError::NotTrusted {
                    artifact: added.path,
                }),
            };
        }
        self.configured_provider(registry, provider, recipe_id)
            .await
    }

    /// The provider named in a recipe model id for a request from another node. Like
    /// [`Self::provider_for_selection`], except that nothing is ever fetched or loaded on a
    /// peer's behalf: a provider that is not loaded here is refused.
    pub fn provider_for_peer(
        &self,
        registry: &PluginRegistry,
        provider: &str,
        recipe_id: &str,
    ) -> Result<ProviderFact, SelectError> {
        let added = registry.added_provider(provider);
        let not_loaded = match &added {
            Some(added) => {
                let pins = self.pins();
                let entry = pins
                    .entries()
                    .iter()
                    .find(|entry| entry.provider_name() == provider)
                    .ok_or_else(|| SelectError::NotTrusted {
                        artifact: added.path.clone(),
                    })?;
                SelectError::PinUnavailable {
                    artifact: entry.artifact.clone(),
                    message: "the build is not loaded on this node".to_string(),
                }
            }
            None => {
                self.refuse_unregistered_pin(provider, recipe_id)?;
                if registry.list_provider_names().contains(&provider) {
                    SelectError::ProviderNotLoaded(provider.to_string())
                } else {
                    SelectError::UnknownProvider(provider.to_string())
                }
            }
        };
        registry
            .list_bindings()
            .into_iter()
            .find(|(name, _)| name == provider)
            .map(|(_, factory)| {
                ProviderFact::from_factory(provider, factory.as_ref(), added.is_some())
            })
            .ok_or(not_loaded)
    }

    /// The name a pin would be added under, with nothing registered, is not trusted.
    fn refuse_unregistered_pin(&self, provider: &str, recipe_id: &str) -> Result<(), SelectError> {
        let snapshot = self.snapshot();
        if let Ok(found) = snapshot.set.find(recipe_id)
            && let Some(pin) = &found.recipe.provider.pin
            && provider::host_added_name(&found.recipe.provider.factory, pin) == provider
        {
            return Err(SelectError::NotTrusted {
                artifact: pin.artifact.clone(),
            });
        }
        Ok(())
    }

    /// A configured provider, loaded when needed.
    async fn configured_provider(
        &self,
        registry: &PluginRegistry,
        provider: &str,
        recipe_id: &str,
    ) -> Result<ProviderFact, SelectError> {
        self.refuse_unregistered_pin(provider, recipe_id)?;
        match registry.get(provider).await {
            Some(factory) => Ok(ProviderFact::from_factory(
                provider,
                factory.as_ref(),
                false,
            )),
            None => Err(SelectError::UnknownProvider(provider.to_string())),
        }
    }

    /// The artifact a host-added provider name stands for, from the saved and catalog recipes
    /// (for an error about a pin whose trust is gone).
    pub fn artifact_of_provider(&self, provider: &str) -> Option<String> {
        let snapshot = self.snapshot();
        snapshot.set.entries().into_iter().find_map(|found| {
            let pin = found.recipe.provider.pin.as_ref()?;
            (provider::host_added_name(&found.recipe.provider.factory, pin) == provider)
                .then(|| pin.artifact.clone())
        })
    }

    /// The recipe pinning `artifact` (saved first, then the catalogs).
    fn recipe_pinning(&self, artifact: &str) -> Option<(String, Pin)> {
        let snapshot = self.snapshot();
        snapshot.set.entries().into_iter().find_map(|found| {
            let pin = found.recipe.provider.pin.as_ref()?;
            (pin.artifact == artifact).then(|| (found.recipe.provider.factory.clone(), pin.clone()))
        })
    }

    /// Trust the artifact `artifact` (design D15): record it when its signature verifies for the
    /// host's signer, or when `confirm` is set; otherwise report what the user must confirm.
    pub async fn trust_pin(
        &self,
        registry: &Arc<PluginRegistry>,
        artifact: &str,
        confirm: bool,
    ) -> TrustOutcome {
        let Some((factory, pin)) = self.recipe_pinning(artifact) else {
            return TrustOutcome::UnknownArtifact;
        };
        let checker = self.checker_for(registry);
        // Concurrent trust writes (here, the CLI) read the file again just before writing.
        let _writing = self.pins_writer.lock().await;
        let mut pins = match Pins::load(&self.dir) {
            Ok(pins) => pins,
            Err(error) => return TrustOutcome::NotSaved(error.to_string()),
        };
        // An entry recorded under another type does not make the artifact trusted as this one.
        if pins
            .find(artifact)
            .is_some_and(|entry| entry.factory != factory)
        {
            pins.remove(artifact);
        }
        let entry = match provider::decide(&pins, &factory, &pin, checker.as_ref()).await {
            TrustDecision::AlreadyTrusted(entry) => {
                return TrustOutcome::Trusted(entry.trust);
            }
            TrustDecision::TrustedByHostSigner(entry) => entry,
            TrustDecision::NeedsConfirmation(confirmation) => {
                if !confirm {
                    return TrustOutcome::NeedsConfirmation(confirmation);
                }
                confirmation.entry
            }
        };
        let trust = entry.trust;
        pins.trust(entry);
        if let Err(error) = pins.save(&self.dir) {
            return TrustOutcome::NotSaved(error.to_string());
        }
        lock(&self.mismatched).remove(&pins_name(&pin, &factory));
        self.reload();
        self.register_pins(registry);
        TrustOutcome::Trusted(trust)
    }
}

fn pins_name(pin: &Pin, factory: &str) -> String {
    provider::host_added_name(factory, pin)
}

/// What a client is told about an artifact that needs confirmation.
pub fn confirmation_data(confirmation: &Confirmation) -> Value {
    let (signature, signed_by) = match &confirmation.outcome {
        ConfirmOutcome::SignedBy(signer) => ("verified", Some(signer.as_str())),
        ConfirmOutcome::Unsigned => ("not_verified", None),
        ConfirmOutcome::Unchecked => ("unchecked", None),
    };
    let mut data = serde_json::json!({
        "error": "provider_confirmation_required",
        "artifact": confirmation.artifact,
        "digest": confirmation.digest,
        "factory": confirmation.factory,
        "signature": signature,
    });
    if let Some(signer) = signed_by {
        data["signed_by"] = serde_json::json!(signer);
    }
    data
}
