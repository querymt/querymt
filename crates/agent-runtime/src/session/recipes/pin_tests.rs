//! Pinned provider builds in the agent: trusted pins become providers, load under their trust,
//! and sessions on them (design D15). The registry pull is a fake [`FakeLoader`].

use std::sync::Arc;

use querymt::plugin::host::SignaturePolicy;
use querymt_recipes::provider::Trust;
use serde_json::json;

use super::select_tests::Fx;
use super::test_support::*;
use super::*;

fn rejection(error: AgentError) -> (String, serde_json::Value) {
    match error {
        AgentError::ModelSelectionRejected { message, data } => (message, data),
        other => panic!("expected a recipe rejection, got {other:?}"),
    }
}

/// A fixture with a pinned recipe `r` whose files are cached, trusted as `trust`, and a fake
/// loader that reports `reported`.
async fn pinned(trust: Trust, reported: &str) -> (Fx, Arc<FakeLoader>) {
    let f = Fx::new().await;
    let loader = FakeLoader::new(reported);
    f.fixture.service.set_pin_loader(loader.clone());
    save_typed(
        &f.fixture,
        "r",
        BUILD,
        Some(""),
        "[config]\nn_ctx = 65536\n",
    );
    cache_file(&f.fixture, "m.gguf");
    trust_artifact(&f.fixture, BUILD, trust);
    f.fixture
        .service
        .register_pins(&f.config.provider.plugin_registry());
    (f, loader)
}

fn entry(f: &Fx) -> querymt_recipes::provider::TrustedPin {
    f.fixture.service.pins().entries()[0].clone()
}

#[tokio::test]
async fn artifact_reports_another_type() {
    let (f, _loader) = pinned(Trust::Digest, "llama_cpp").await;
    let registry = f.config.provider.plugin_registry();
    let error = f
        .fixture
        .service
        .load_pinned(&registry, &entry(&f))
        .await
        .unwrap_err();
    let SelectError::PinUnavailable { message, .. } = error else {
        panic!("expected the artifact to be refused")
    };
    assert!(
        message.contains(BUILD) && message.contains("llama_cpp"),
        "{message}"
    );
    // The provider is gone, the trust entry stays.
    assert!(registry.added_provider(PINNED_PROVIDER).is_none());
    assert!(f.fixture.service.pins().is_trusted(ARTIFACT));
}

#[tokio::test]
async fn confirmed_unsigned_artifact_loads() {
    let (f, loader) = pinned(Trust::Digest, BUILD).await;
    let registry = f.config.provider.plugin_registry();
    let added = registry
        .added_provider(PINNED_PROVIDER)
        .expect("registered");
    assert_eq!(added.signature_policy, SignaturePolicy::DigestOnly);
    assert!(added.locked);
    assert_eq!(added.path, ARTIFACT);
    assert_eq!(added.kind.as_deref(), Some("native"));
    let fact = f
        .fixture
        .service
        .load_pinned(&registry, &entry(&f))
        .await
        .unwrap();
    assert_eq!(fact.provider_type, BUILD);
    assert!(fact.host_added && fact.loaded);
    assert_eq!(loader.loads(), 1);
}

#[tokio::test]
async fn signature_no_longer_verifies_at_load() {
    let (f, loader) = pinned(Trust::Digest, BUILD).await;
    // The trust entry says which signature the registry verifies at load.
    let mut pins = Pins::load(f.fixture.service.dir()).unwrap();
    let mut signed = entry(&f);
    signed.trust = Trust::Signer;
    signed.signer = Some("acme/llama-cpp-club3090".to_string());
    pins.trust(signed);
    pins.save(f.fixture.service.dir()).unwrap();
    f.fixture.service.reload();
    // The registration made under `digest` is replaced, not kept, when the entry changes.
    let registry = f.config.provider.plugin_registry();
    f.fixture.service.register_pins(&registry);
    let added = registry.added_provider(PINNED_PROVIDER).unwrap();
    assert_eq!(
        added.signature_policy,
        SignaturePolicy::Signer("acme/llama-cpp-club3090".to_string())
    );
    assert_eq!(added.signer.as_deref(), Some("acme/llama-cpp-club3090"));
    // The registry refuses the artifact whose signature no longer verifies, and the error
    // names the artifact and the signer: the session's selection fails with it.
    loader
        .cached
        .lock()
        .unwrap()
        .insert(PINNED_PROVIDER.to_string());
    *loader.fail.lock().unwrap() = Some(format!(
        "Failed to fetch OCI plugin from '{ARTIFACT}': the signature does not verify for 'acme/llama-cpp-club3090'"
    ));
    let (message, data) = rejection(
        f.select(&format!("{PINNED_PROVIDER}/recipe:r"), None)
            .await
            .unwrap_err(),
    );
    assert_eq!(data["error"], "provider_unavailable");
    assert!(message.contains(ARTIFACT) && message.contains("acme/llama-cpp-club3090"));
}

#[tokio::test]
async fn session_on_a_pinned_build_loaded_later() {
    let (f, loader) = pinned(Trust::Digest, BUILD).await;
    // The artifact was fetched before the restart: the agent registered the pin at start-up.
    loader
        .cached
        .lock()
        .unwrap()
        .insert(PINNED_PROVIDER.to_string());
    let model_id = format!("{PINNED_PROVIDER}/recipe:r");
    f.select(&model_id, None).await.unwrap();
    let bound = f.bound().await.effective_model;
    assert_eq!(bound.provider, PINNED_PROVIDER);
    assert_eq!(bound.model_id, model_id);
    // The prompt runs on the pinned artifact with the options the session was given.
    let _ = f
        .config
        .provider
        .build_provider_for_session(&f.session_id)
        .await;
    let received = loader.captured.lock().unwrap().last().cloned().unwrap();
    assert_eq!(received["n_ctx"], json!(65536));
    assert!(received["model"].as_str().unwrap().starts_with("hf:"));
}

#[tokio::test]
async fn trust_withdrawn_while_a_session_uses_the_pin() {
    let (f, loader) = pinned(Trust::Digest, BUILD).await;
    loader
        .cached
        .lock()
        .unwrap()
        .insert(PINNED_PROVIDER.to_string());
    f.select(&format!("{PINNED_PROVIDER}/recipe:r"), None)
        .await
        .unwrap();
    // The trust entry is removed by hand and the agent reads the file again.
    let mut pins = Pins::load(f.fixture.service.dir()).unwrap();
    pins.remove(ARTIFACT);
    pins.save(f.fixture.service.dir()).unwrap();
    f.fixture.service.reload();
    let registry = f.config.provider.plugin_registry();
    f.fixture.service.register_pins(&registry);
    assert!(registry.added_provider(PINNED_PROVIDER).is_none());
    // The loaded session's next prompt fails naming the artifact; no other provider runs it.
    f.config.provider.clear_provider_cache().await;
    let error = f
        .config
        .provider
        .build_provider_for_session(&f.session_id)
        .await
        .err()
        .expect("the prompt fails");
    assert!(error.to_string().contains(ARTIFACT), "{error}");
}

#[tokio::test]
async fn profile_with_locked_providers() {
    use querymt::plugin::host::{PluginConfig, PluginRegistry, ProviderConfig};
    let f = fixture();
    save_typed(&f, "r", BUILD, Some(""), "");
    trust_artifact(&f, BUILD, Trust::Digest);
    let registry = PluginRegistry::from_config_with_cache_path(
        PluginConfig {
            providers: vec![ProviderConfig {
                name: "locked".to_string(),
                path: ARTIFACT.to_string(),
                locked: true,
                ..ProviderConfig::default()
            }],
            #[cfg(feature = "plugin-loaders")]
            oci: None,
        },
        f.dir.path().join("plugins"),
    )
    .unwrap();
    f.service.register_pins(&registry);
    assert!(registry.list_added_provider_names().is_empty());
    let providers = f.service.providers(&registry);
    // The recipe only a pinned artifact could run has no provider here.
    let recipe = f.service.store().get("r").unwrap();
    assert!(f.service.targets_of(&recipe, &providers).is_empty());
    assert!(f.service.entries(&providers).is_empty());
}
