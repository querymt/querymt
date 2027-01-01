//! Recipes offered to mesh peers and resolved for them (`add-peer-side-recipes`): what a node
//! says of its recipes, and what a request from a peer for `recipe:<id>` comes to.

use querymt::plugin::host::PluginRegistry;
use querymt_recipes::provider::Trust;
use serde_json::json;

use super::select_tests::{Fx, ready};
use super::test_support::*;
use super::*;

/// What a peer's request for `model` runs with, or why it is refused.
async fn resolve_peer_recipe(
    config: &querymt_agent_kernel::agent::agent_config::KernelContext,
    provider: &str,
    model: &str,
) -> Result<Option<LLMParams>, AgentError> {
    crate::ext_recipes::resolve_peer_recipe(config, provider, model)
        .map(|resolved| resolved.params)
        .transpose()
}

/// The path of `file` in the cache of `f`, as [`cache_file`] puts it there.
fn cached(f: &Fixture, file: &str) -> String {
    let repo = format!("models--{}", REPO.replace('/', "--"));
    let path = f.cache.path().join(repo).join("snapshots/abc").join(file);
    path.to_str().unwrap().to_string()
}

async fn offers(l: &Listing) -> Vec<RecipeOffer> {
    crate::model_registry::enumerate_local_catalog(&l.config)
        .await
        .recipe_offers
}

fn weights() -> String {
    format!("hf:{REPO}:m.gguf")
}

fn rejection(error: AgentError) -> Value {
    match error {
        AgentError::ModelSelectionRejected { data, .. } => data,
        other => panic!("expected a recipe rejection, got {other:?}"),
    }
}

#[tokio::test]
async fn vllm_recipes_are_local_only() {
    let l = listing(&[
        ("llama_cpp", "llama_cpp", OPEN_SCHEMA),
        ("local", "vllm_cpp", OPEN_SCHEMA),
    ])
    .await;
    save(&l.f, "llama", "m.gguf", "");
    cache_file(&l.f, "m.gguf");
    let snapshot = super::test_support::save_vllm(&l.f, "v", None);
    for file in ["config.json", "tokenizer.json", "model.safetensors"] {
        std::fs::write(snapshot.join(file), "fixture").unwrap();
    }
    let entries = l.models().await;
    let vllm = entries.iter().find(|m| m.id == "local/recipe:v").unwrap();
    let summary = vllm.recipe.as_ref().unwrap();
    assert_eq!(summary.state, "ready");
    assert_eq!(summary.model_file, "o/r");
    assert!(vllm.quant.is_none() && vllm.family.is_none());
    let advertised = offers(&l).await;
    assert_eq!(advertised.len(), 1);
    assert_eq!(advertised[0].summary.id, "llama");
    let refused = crate::ext_recipes::resolve_peer_recipe(&l.config, "local", "recipe:v").unwrap();
    assert!(refused.model.is_none());
    assert!(refused.params.is_err());
    assert!(l.f.service.active_download().is_none());
    assert!(
        resolve_peer_recipe(&l.config, "llama_cpp", "recipe:llama")
            .await
            .is_ok()
    );
}

const VARIANTS: &str = "[config]\nn_ctx = 65536\n[[variant]]\nid = \"fast\"\nname = \"Fast\"\n[variant.config]\nn_ctx = 8192\n[[variant]]\nid = \"slow\"\nname = \"Slow\"\n[variant.config]\nn_ctx = 4096\n";

#[tokio::test]
async fn a_recipe_on_a_configured_provider_is_offered_with_its_variants_and_model() {
    let l = listing(&[("llama_cpp", "llama_cpp", OPEN_SCHEMA)]).await;
    save(&l.f, "qwen4-q4", "m.gguf", VARIANTS);
    let offers = offers(&l).await;
    assert_eq!(offers.len(), 1, "{offers:?}");
    let offer = &offers[0];
    assert_eq!(offer.provider, "llama_cpp");
    assert_eq!(offer.summary.id, "qwen4-q4");
    assert_eq!(offer.summary.title, "Title qwen4-q4");
    assert_eq!(offer.summary.variant, None, "the recipe, not a variant");
    let variants: Vec<_> = offer.variants.iter().map(|v| v.id.as_str()).collect();
    assert_eq!(variants, ["fast", "slow"]);
    assert_eq!(offer.resolves_to, weights());
    assert_eq!(offer.context_tokens, Some(65536));
}

#[tokio::test]
async fn a_recipe_under_two_providers_has_one_offer_each() {
    let l = listing(&[
        ("llama_cpp", "llama_cpp", OPEN_SCHEMA),
        ("fubar", "llama_cpp", OPEN_SCHEMA),
    ])
    .await;
    save(&l.f, "qwen4-q4", "m.gguf", "");
    let mut providers: Vec<_> = offers(&l).await.into_iter().map(|o| o.provider).collect();
    providers.sort();
    assert_eq!(providers, ["fubar", "llama_cpp"]);
}

#[tokio::test]
async fn a_recipe_for_a_build_the_node_does_not_have_is_not_offered() {
    let l = listing(&[("llama_cpp", "llama_cpp", OPEN_SCHEMA)]).await;
    save_typed(&l.f, "qwen4-dspark", BUILD, None, "");
    assert!(offers(&l).await.is_empty());
}

#[tokio::test]
async fn a_recipe_on_an_untrusted_or_unloaded_pin_is_not_offered() {
    let l = listing(&[]).await;
    save_typed(&l.f, "r", BUILD, Some(""), "");
    // Not trusted: nothing is offered.
    assert!(offers(&l).await.is_empty());

    // Trusted, and registered as a provider, but not loaded: a peer's request never loads it,
    // so it is not offered either.
    trust_artifact(&l.f, BUILD, Trust::Digest);
    cache_file(&l.f, "m.gguf");
    let loader = FakeLoader::new(BUILD);
    l.f.service.set_pin_loader(loader.clone());
    l.f.service.register_pins(&l.registry);
    assert!(offers(&l).await.is_empty());
    assert_eq!(loader.loads(), 0, "nothing was fetched or loaded");

    // Once the node itself has loaded the build, the recipe is offered under it.
    l.f.service
        .load_pinned(&l.registry, &l.f.service.pins().entries()[0].clone())
        .await
        .unwrap();
    let offers = offers(&l).await;
    assert_eq!(offers.len(), 1, "{offers:?}");
    assert_eq!(offers[0].provider, PINNED_PROVIDER);
    assert!(offers[0].summary.pin.as_ref().unwrap().trusted);
}

/// The offer of a split model says `ready` only when a request for it would run: when one
/// snapshot has every part.
#[tokio::test]
async fn a_split_model_in_two_snapshots_is_not_offered_as_ready() {
    let l = listing(&[("llama_cpp", "llama_cpp", OPEN_SCHEMA)]).await;
    save(&l.f, "split", "m-00001-of-00002.gguf", "");
    cache_file(&l.f, "m-00001-of-00002.gguf");
    let repo = format!("models--{}", REPO.replace('/', "--"));
    let other = l.f.cache.path().join(repo).join("snapshots/other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("m-00002-of-00002.gguf"), b"gguf").unwrap();
    assert_eq!(offers(&l).await[0].summary.state, "missing");
    let error = resolve_peer_recipe(&l.config, "llama_cpp", "recipe:split").await;
    assert_eq!(
        rejection(error.unwrap_err())["error"],
        "recipe_not_downloaded"
    );
}

#[tokio::test]
async fn offered_state_and_fit_are_the_nodes_own() {
    let l = listing(&[("llama_cpp", "llama_cpp", OPEN_SCHEMA)]).await;
    // The files are cached on this node only, and the recipe needs more GPU memory than the
    // node has (the fixture's machine has one 16 GB GPU).
    save(&l.f, "ready", "m.gguf", "");
    save(&l.f, "heavy", "m.gguf", "[requires]\nvram_gb = 48\n");
    save(&l.f, "absent", "other.gguf", "");
    cache_file(&l.f, "m.gguf");
    let offers = offers(&l).await;
    let by_id = |id: &str| {
        offers
            .iter()
            .find(|o| o.summary.id == id)
            .unwrap_or_else(|| panic!("no offer for {id}"))
    };
    assert_eq!(by_id("ready").summary.state, "ready");
    // A recipe that states no requirement neither fits nor misses.
    assert_eq!(by_id("ready").summary.fit, "unknown");
    assert_eq!(by_id("absent").summary.state, "missing");
    let heavy = by_id("heavy");
    assert_eq!(heavy.summary.fit, "no");
    assert!(heavy.summary.fit_reason.as_ref().unwrap().contains("48 GB"));
    assert_eq!(heavy.summary.support, "supported");
}

#[tokio::test]
async fn a_recipe_resolves_to_its_model_and_options() {
    let f = Fx::new().await;
    ready(
        &f,
        "r",
        "[config]\nn_ctx = 131072\nkv_cache_type_k = \"q8_0\"\n",
    );
    let resolved = resolve_peer_recipe(&f.config, "llama_cpp", "recipe:r")
        .await
        .unwrap()
        .expect("a recipe");
    assert_eq!(resolved.model, Some(cached(&f.fixture, "m.gguf")));
    let custom = resolved.custom.expect("the recipe's options");
    assert_eq!(custom["n_ctx"], json!(131072));
    assert_eq!(custom["kv_cache_type_k"], json!("q8_0"));
}

/// Every file is named by its path, so the build has nothing to fetch, and the grant is still
/// judged by the model's reference.
#[tokio::test]
async fn a_peers_recipe_names_its_files_by_path() {
    let f = Fx::new().await;
    let hf = |file: &str| format!("hf:{REPO}:{file}");
    let extra = format!(
        "mmproj = \"{}\"\ndraft = \"{}\"\n[config]\nspeculative = {{ type = \"mtp\" }}\n",
        hf("mmproj-F16.gguf"),
        hf("d.gguf")
    );
    save(&f.fixture, "r", "m.gguf", &extra);
    for file in ["m.gguf", "mmproj-F16.gguf", "d.gguf"] {
        cache_file(&f.fixture, file);
    }
    let resolved =
        crate::ext_recipes::resolve_peer_recipe(&f.config, "llama_cpp", "recipe:r").unwrap();
    assert_eq!(resolved.model, Some(weights()));
    let params = resolved.params.unwrap();
    assert_eq!(params.model, Some(cached(&f.fixture, "m.gguf")));
    let custom = params.custom.unwrap();
    assert_eq!(
        custom["mmproj_path"],
        json!(cached(&f.fixture, "mmproj-F16.gguf"))
    );
    assert_eq!(
        custom["speculative"]["model"],
        json!(cached(&f.fixture, "d.gguf"))
    );
}

/// A recipe that names no projector uses the one that is cached beside the model, and else runs
/// as text only instead of looking for one.
#[tokio::test]
async fn a_peers_recipe_without_a_projector_looks_for_none_on_the_hub() {
    let f = Fx::new().await;
    ready(&f, "r", "");
    let options = || async {
        let resolved = resolve_peer_recipe(&f.config, "llama_cpp", "recipe:r").await;
        resolved.unwrap().unwrap().custom.unwrap()
    };
    let text = options().await;
    assert_eq!(text["text_only"], json!(true));
    assert!(!text.contains_key("mmproj_path"));
    cache_file(&f.fixture, "mmproj-F16.gguf");
    let vision = options().await;
    assert_eq!(
        vision["mmproj_path"],
        json!(cached(&f.fixture, "mmproj-F16.gguf"))
    );
    assert!(!vision.contains_key("text_only"));
}

#[tokio::test]
async fn a_peer_gets_the_options_of_the_variant_it_names() {
    let f = Fx::new().await;
    ready(
        &f,
        "r",
        "[config]\nn_ctx = 131072\n[[variant]]\nid = \"instruct\"\nname = \"Instruct\"\n[variant.config]\nenable_thinking = false\n",
    );
    let base = resolve_peer_recipe(&f.config, "llama_cpp", "recipe:r")
        .await
        .unwrap()
        .unwrap();
    assert!(!base.custom.unwrap().contains_key("enable_thinking"));
    let variant = resolve_peer_recipe(&f.config, "llama_cpp", "recipe:r@instruct")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(variant.model, Some(cached(&f.fixture, "m.gguf")));
    assert_eq!(variant.custom.unwrap()["enable_thinking"], json!(false));
}

#[tokio::test]
async fn a_recipe_replaced_on_the_node_is_resolved_as_it_is_now() {
    let f = Fx::new().await;
    ready(&f, "r", "[config]\nn_ctx = 4096\n");
    let first = resolve_peer_recipe(&f.config, "llama_cpp", "recipe:r")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.custom.unwrap()["n_ctx"], json!(4096));
    save(&f.fixture, "r", "m.gguf", "[config]\nn_ctx = 8192\n");
    let second = resolve_peer_recipe(&f.config, "llama_cpp", "recipe:r")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(second.custom.unwrap()["n_ctx"], json!(8192));
}

#[tokio::test]
async fn a_model_that_is_not_a_recipe_is_left_alone() {
    let f = Fx::new().await;
    ready(&f, "r", "");
    for model in [weights().as_str(), "gpt-4", "file:/models/m.gguf", ""] {
        assert!(
            resolve_peer_recipe(&f.config, "llama_cpp", model)
                .await
                .unwrap()
                .is_none(),
            "{model}"
        );
    }
}

#[tokio::test]
async fn an_unknown_recipe_or_variant_is_refused_by_name() {
    let f = Fx::new().await;
    ready(&f, "r", VARIANTS);
    let data = rejection(
        resolve_peer_recipe(&f.config, "llama_cpp", "recipe:nope")
            .await
            .unwrap_err(),
    );
    assert_eq!(data["error"], "recipe_unknown");
    assert_eq!(data["recipe"], "nope");

    let data = rejection(
        resolve_peer_recipe(&f.config, "llama_cpp", "recipe:r@missing")
            .await
            .unwrap_err(),
    );
    assert_eq!(data["error"], "recipe_variant_unknown");
    assert_eq!(data["variants"], json!(["fast", "slow"]));
}

#[tokio::test]
async fn a_recipe_whose_files_are_missing_starts_no_download() {
    let f = Fx::new().await;
    save(&f.fixture, "r", "m.gguf", "size_bytes = 1000\n");
    let data = rejection(
        resolve_peer_recipe(&f.config, "llama_cpp", "recipe:r")
            .await
            .unwrap_err(),
    );
    assert_eq!(data["error"], "recipe_not_downloaded");
    assert_eq!(data["recipe"], "r");
    assert_eq!(data["missing_bytes"], json!(1000));
    assert!(f.fixture.service.active_download().is_none());
    assert_eq!(
        std::fs::read_dir(f.fixture.cache.path()).unwrap().count(),
        0,
        "nothing was written to the cache"
    );
}

#[tokio::test]
async fn a_provider_that_does_not_support_the_recipe_is_refused_by_option() {
    let l = listing(&[("fubar", BUILD, CLOSED_SCHEMA)]).await;
    save_typed(&l.f, "r", BUILD, None, "[config]\ndspark_window = 4\n");
    cache_file(&l.f, "m.gguf");
    let data = rejection(
        resolve_peer_recipe(&l.config, "fubar", "recipe:r")
            .await
            .unwrap_err(),
    );
    assert_eq!(data["error"], "recipe_not_supported");
    assert_eq!(data["option"], "dspark_window");
}

#[tokio::test]
async fn a_pin_that_is_not_trusted_is_refused_and_nothing_is_fetched() {
    let l = listing(&[]).await;
    let loader = FakeLoader::new(BUILD);
    l.f.service.set_pin_loader(loader.clone());
    save_typed(&l.f, "r", BUILD, Some(""), "");
    cache_file(&l.f, "m.gguf");
    let data = rejection(
        resolve_peer_recipe(&l.config, PINNED_PROVIDER, "recipe:r")
            .await
            .unwrap_err(),
    );
    assert_eq!(data["error"], "provider_not_trusted");
    assert_eq!(data["artifact"], ARTIFACT);
    assert_eq!(loader.loads(), 0);
}

#[tokio::test]
async fn a_trusted_pin_that_is_not_loaded_is_not_loaded_for_a_peer() {
    let l = listing(&[]).await;
    let loader = FakeLoader::new(BUILD);
    l.f.service.set_pin_loader(loader.clone());
    save_typed(&l.f, "r", BUILD, Some(""), "");
    cache_file(&l.f, "m.gguf");
    trust_artifact(&l.f, BUILD, Trust::Digest);
    l.f.service.register_pins(&l.registry);
    let data = rejection(
        resolve_peer_recipe(&l.config, PINNED_PROVIDER, "recipe:r")
            .await
            .unwrap_err(),
    );
    assert_eq!(data["error"], "provider_unavailable");
    // A recipe this node does not have says nothing of the build.
    let data = rejection(
        resolve_peer_recipe(&l.config, PINNED_PROVIDER, "recipe:nope")
            .await
            .unwrap_err(),
    );
    assert_eq!(data, json!({"error": "recipe_unknown", "recipe": "nope"}));
    assert_eq!(
        loader.loads(),
        0,
        "the build was neither fetched nor loaded"
    );
}

/// A configured provider that this node has not loaded (its artifact may still have to be
/// pulled) is refused, not loaded.
#[tokio::test]
async fn a_configured_provider_that_is_not_loaded_is_not_loaded_for_a_peer() {
    let f = Fx::new().await;
    ready(&f, "r", "");
    let cache = tempfile::tempdir().unwrap();
    let config = serde_json::from_value(json!({
        "providers": [{"name": "llama_cpp", "path": "/nowhere/llama_cpp.wasm"}],
    }))
    .unwrap();
    let registry =
        PluginRegistry::from_config_with_cache_path(config, cache.path().to_path_buf()).unwrap();
    let refused = |provider: &str| {
        f.fixture
            .service
            .provider_for_peer(&registry, provider, "r")
            .unwrap_err()
    };
    let data = rejection(refused("llama_cpp").into_agent_error());
    assert_eq!(data["error"], "provider_unavailable");
    assert_eq!(data["provider"], "llama_cpp");
    assert!(matches!(refused("nope"), SelectError::UnknownProvider(_)));
}

/// A variant's offer carries the support of the variant's own options.
#[tokio::test]
async fn an_offer_judges_each_variant_by_its_own_options() {
    let l = listing(&[("fubar", BUILD, CLOSED_SCHEMA)]).await;
    save_typed(
        &l.f,
        "r",
        BUILD,
        None,
        "[[variant]]\nid = \"spark\"\nname = \"Spark\"\n[variant.config]\ndspark_window = 4\n",
    );
    cache_file(&l.f, "m.gguf");
    let offers = offers(&l).await;
    let offer = offers.iter().find(|o| o.summary.id == "r").unwrap();
    assert_eq!(offer.summary.support, "supported");
    assert_eq!(offer.variants[0].support, "unsupported");
    assert_eq!(offer.unsupported_option, None);
    assert_eq!(
        offer.variants[0].unsupported_option.as_deref(),
        Some("dspark_window")
    );
    assert_eq!(
        offer.variants[0].support_reason.as_deref(),
        Some("this provider has no option `dspark_window`")
    );
}
