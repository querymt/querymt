//! `recipes::plan_tests`: what the command line asks for, as a plan.

use serde_json::{Value, json};

use super::plan::{RunPlan, plan_run};
use super::testing::*;

const VARIANTS: &str = "[config]\ntemperature = 1.0\ntop_k = 20\n[[variant]]\nid = \"instruct\"\nname = \"Instruct\"\n[variant.config]\ntemperature = 0.7\n";

fn last<'a>(plan: &'a RunPlan, key: &str) -> Option<&'a Value> {
    plan.params
        .iter()
        .rev()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
}

#[tokio::test]
async fn invalid_saved_vllm_recipe_reports_the_option_error_by_id() {
    let fx = Fx::new();
    let store = &fx.env.store;
    std::fs::create_dir_all(store.dir()).unwrap();
    for (id, factory, reference) in [
        ("bad-vllm", "vllm_cpp+test", "hf:o/r"),
        ("bad-llama", "llama_cpp", "hf:o/r:m.gguf"),
    ] {
        std::fs::write(
            store.path_of(id),
            format!("format = 1\nid = '{id}'\ntitle = 'Test'\n[provider]\nfactory = '{factory}'\n[model]\nref = '{reference}'\n[config]\nn_ctx = -1\n"),
        ).unwrap();
    }
    let mut input = input();
    input.recipe = Some("bad-vllm".into());
    assert_eq!(
        plan_run(&input, &fx.env, &fx.providers)
            .await
            .unwrap_err()
            .to_string(),
        "`config.n_ctx`: use `max_model_len` for vllm_cpp"
    );
    input.recipe = Some("bad-llama".into());
    assert_eq!(
        plan_run(&input, &fx.env, &fx.providers)
            .await
            .unwrap_err()
            .to_string(),
        "no recipe with the id `bad-llama` is saved or in a catalog"
    );
}

#[tokio::test]
async fn named_provider_runs_a_ready_variant() {
    let mut fx = Fx::new();
    let commit = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let snapshot = fx.cache.path().join("models--o--r/snapshots").join(commit);
    std::fs::create_dir_all(&snapshot).unwrap();
    for file in ["config.json", "tokenizer.json", "model.safetensors"] {
        std::fs::write(snapshot.join(file), "fixture").unwrap();
    }
    fx.save(&format!("format = 1\nid = 'v'\ntitle = 'V'\n[provider]\nfactory = 'vllm_cpp'\n[model]\nref = 'hf:o/r'\nrevision = '{commit}'\n{VARIANTS}"));
    fx.providers = FakeProviders::new(&[("alias", "vllm_cpp", None), ("other", "llama_cpp", None)]);
    let mut input = input();
    input.providers = ["alias", "other"]
        .into_iter()
        .map(|name| super::plan::ProviderRef {
            name: name.into(),
            factory: None,
        })
        .collect();
    input.recipe = Some("v@instruct".into());
    input.provider_flag = Some("alias".into());
    input.flags = vec![("temperature".into(), json!(0.2))];
    let mut plan = plan_run(&input, &fx.env, &fx.providers).await.unwrap();
    assert_eq!(plan.provider.as_deref(), Some("alias"));
    assert!(!plan.asks());
    plan.bind_cached_model(&fx.env.cache_root).unwrap();
    assert_eq!(last(&plan, "model"), Some(&json!(snapshot)));
    assert_eq!(last(&plan, "temperature"), Some(&json!(0.2)));
    for key in ["revision", "hf_revision", "hf_file", "hf_cache_dir"] {
        assert_eq!(last(&plan, key), Some(&Value::Null));
    }
    input.provider_flag = Some("other".into());
    assert!(
        plan_run(&input, &fx.env, &fx.providers)
            .await
            .unwrap_err()
            .to_string()
            .contains("reports `llama_cpp`")
    );
}

fn ready_fx(extra: &str) -> Fx {
    let fx = Fx::new();
    fx.save(&recipe_doc("qwen4-q4", extra));
    fx.cache_model();
    fx
}

#[tokio::test]
async fn prompt_with_a_ready_recipe() {
    let fx = ready_fx(VARIANTS);
    let mut input = input();
    input.recipe = Some("qwen4-q4".into());
    let plan = plan_run(&input, &fx.env, &fx.providers).await.unwrap();
    assert_eq!(plan.provider.as_deref(), Some("llama_cpp"));
    assert!(plan.action.is_none(), "nothing to save or download");
    assert!(!plan.asks());
    assert_eq!(
        last(&plan, "model"),
        Some(&json!(format!("hf:{REPO}:{FILE}")))
    );
    assert_eq!(last(&plan, "temperature"), Some(&json!(1.0)));
}

#[tokio::test]
async fn a_pinned_recipe_runs_its_files_at_its_revision() {
    let pinned = "29b3d2c34632b7d5f2df1a915c00cba1657d00b2";
    let fx = Fx::new();
    fx.save(&recipe_doc(
        "qwen4-q4",
        &format!("revision = \"{pinned}\"\n"),
    ));
    let snapshot = fx
        .cache
        .path()
        .join(format!("models--{}", REPO.replace('/', "--")))
        .join("snapshots")
        .join(pinned);
    std::fs::create_dir_all(&snapshot).unwrap();
    std::fs::write(snapshot.join(FILE), b"gguf").unwrap();
    let mut input = input();
    input.recipe = Some("qwen4-q4".into());
    let plan = plan_run(&input, &fx.env, &fx.providers).await.unwrap();
    assert!(plan.action.is_none(), "the pinned file is cached");
    assert_eq!(last(&plan, "revision"), Some(&json!(pinned)));
}

/// The schema of a llama_cpp build before revision pinning (1.2.0): no `revision`, and unknown
/// options are denied.
fn schema_without_revision() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {"model": {"type": "string"}, "top_k": {"type": "integer"}}
    })
}

/// `qmt -r` with a pinned recipe on that build: not refused, no `revision` option, and the
/// files count, and download, at the repository default, where that build fetches them.
#[tokio::test]
async fn a_pinned_recipe_on_a_build_without_revision_runs_unpinned() {
    let pinned = "29b3d2c34632b7d5f2df1a915c00cba1657d00b2";
    let mut fx = Fx::new();
    fx.providers = super::testing::FakeProviders::new(&[(
        "llama_cpp",
        "llama_cpp",
        Some(schema_without_revision()),
    )]);
    fx.save(&recipe_doc(
        "qwen4-q4",
        &format!("revision = \"{pinned}\"\n[config]\ntop_k = 20\n"),
    ));
    let mut input = input();
    input.recipe = Some("qwen4-q4".into());

    // Not downloaded yet: the download is unpinned.
    let plan = plan_run(&input, &fx.env, &fx.providers).await.unwrap();
    let action = plan.action.as_ref().expect("the file is downloaded first");
    assert_eq!(action.download.len(), 1);
    assert_eq!(action.download[0].revision, None);
    assert!(last(&plan, "revision").is_none(), "{:?}", plan.params);
    assert_eq!(last(&plan, "top_k"), Some(&json!(20)));

    // Downloaded by that build, into the snapshot of the default branch: ready.
    fx.cache_model();
    let plan = plan_run(&input, &fx.env, &fx.providers).await.unwrap();
    assert!(
        plan.action.is_none(),
        "{:?}",
        plan.action.map(|a| a.download)
    );
    assert!(last(&plan, "revision").is_none());
}

#[tokio::test]
async fn chat_with_a_recipe() {
    // No prompt on a terminal: the plan is the same, and main starts the chat.
    let fx = ready_fx("");
    let mut input = input();
    input.recipe = Some("qwen4-q4".into());
    input.interactive = true;
    let plan = plan_run(&input, &fx.env, &fx.providers).await.unwrap();
    assert_eq!(plan.recipe.as_ref().unwrap().id, "qwen4-q4");
    assert_eq!(plan.provider.as_deref(), Some("llama_cpp"));
    assert!(!plan.asks());
}

#[tokio::test]
async fn recipe_together_with_a_model() {
    let fx = ready_fx("");
    let mut input = input();
    input.recipe = Some("qwen4-q4".into());
    input.model_flag = Some("other.gguf".into());
    let error = plan_run(&input, &fx.env, &fx.providers)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("--recipe") && error.contains("--model"),
        "{error}"
    );
}

#[tokio::test]
async fn llama_cpp_provider_not_configured() {
    let fx = ready_fx("");
    let mut input = input();
    input.recipe = Some("qwen4-q4".into());
    input.providers.clear();
    let error = plan_run(&input, &fx.env, &fx.providers)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("no provider of type `llama_cpp` is set up"),
        "{error}"
    );
    assert!(error.contains("providers.toml"), "{error}");
}

#[tokio::test]
async fn variant_by_flag() {
    let fx = Fx::new();
    let url = "https://example.com/qwen38.toml";
    fx.transport.set(
        url,
        Ok(recipe_doc("qwen38-27b-iq4xs", VARIANTS).into_bytes()),
    );
    let mut input = input();
    input.recipe = Some(url.into());
    input.variant = Some("instruct".into());
    input.yes = true;
    let plan = plan_run(&input, &fx.env, &fx.providers).await.unwrap();
    assert_eq!(last(&plan, "temperature"), Some(&json!(0.7)));
    assert_eq!(plan.recipe.unwrap().variant.as_deref(), Some("instruct"));
}

#[tokio::test]
async fn variant_in_the_id() {
    let fx = Fx::new();
    fx.save(&recipe_doc("qwen38-27b-iq4xs", VARIANTS));
    fx.cache_model();
    let mut input = input();
    input.recipe = Some("qwen38-27b-iq4xs@instruct".into());
    let plan = plan_run(&input, &fx.env, &fx.providers).await.unwrap();
    assert_eq!(last(&plan, "temperature"), Some(&json!(0.7)));
}

#[tokio::test]
async fn variant_the_recipe_lacks() {
    let fx = Fx::new();
    fx.save(&recipe_doc("qwen38-27b-iq4xs", VARIANTS));
    let mut input = input();
    input.recipe = Some("qwen38-27b-iq4xs".into());
    input.variant = Some("fast".into());
    let error = plan_run(&input, &fx.env, &fx.providers)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("fast") && error.contains("instruct"),
        "{error}"
    );
}

#[tokio::test]
async fn flag_replaces_a_recipe_option() {
    let fx = ready_fx(VARIANTS);
    let mut input = input();
    input.recipe = Some("qwen4-q4".into());
    input.flags = vec![("temperature".into(), json!(0.2))];
    let plan = plan_run(&input, &fx.env, &fx.providers).await.unwrap();
    assert_eq!(last(&plan, "temperature"), Some(&json!(0.2)));
    assert_eq!(last(&plan, "top_k"), Some(&json!(20)));
}

#[tokio::test]
async fn option_flag_replaces_a_recipe_option() {
    let fx = ready_fx("[config]\nn_ctx = 131072\n");
    let mut input = input();
    input.recipe = Some("qwen4-q4".into());
    input.options = vec![("n_ctx".into(), json!(32768))];
    let plan = plan_run(&input, &fx.env, &fx.providers).await.unwrap();
    assert_eq!(last(&plan, "n_ctx"), Some(&json!(32768)));
}

#[tokio::test]
async fn catalog_recipe_that_is_ready() {
    let fx = Fx::new();
    let catalog = json!({"format": 1, "name": "querymt", "recipes": [{
        "format": 1, "id": "cat-recipe", "title": "Catalog recipe",
        "provider": {"factory": "llama_cpp"}, "model": {"ref": format!("hf:{REPO}:{FILE}")},
    }]});
    fx.catalog_copy("querymt", &catalog.to_string());
    fx.cache_model();
    let mut input = input();
    input.recipe = Some("cat-recipe".into());
    let plan = plan_run(&input, &fx.env, &fx.providers).await.unwrap();
    assert!(plan.action.is_none(), "nothing is saved or downloaded");
    assert!(!plan.asks());
}

#[tokio::test]
async fn piped_prompt_with_a_missing_download() {
    let fx = Fx::new();
    fx.save(&recipe_doc("qwen4-q4", ""));
    let mut input = input();
    input.recipe = Some("qwen4-q4".into());
    input.interactive = false;
    let error = plan_run(&input, &fx.env, &fx.providers)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("--yes") && error.contains("qmt recipes pull"),
        "{error}"
    );
}

#[tokio::test]
async fn piped_prompt_with_a_ready_recipe() {
    let fx = ready_fx("");
    let mut input = input();
    input.recipe = Some("qwen4-q4".into());
    input.interactive = false;
    let plan = plan_run(&input, &fx.env, &fx.providers).await.unwrap();
    assert!(plan.action.is_none());
}

#[tokio::test]
async fn recipe_that_does_not_fit() {
    let mut fx = ready_fx("[requires]\ngpus = 1\nvram_gb = 24\n");
    fx.env.machine.gpus_gb = Some(vec![16.0]);
    let mut input = input();
    input.recipe = Some("qwen4-q4".into());
    let plan = plan_run(&input, &fx.env, &fx.providers).await.unwrap();
    assert!(plan.recipe.is_some(), "the run continues");
    assert!(
        plan.messages
            .iter()
            .any(|m| m.contains("warning") && m.contains("24 GB")),
        "{:?}",
        plan.messages
    );
}

fn closed_schema() -> Value {
    json!({"properties": {"model": {}, "n_ctx": {}}, "additionalProperties": false})
}

#[tokio::test]
async fn one_provider_runs_the_recipe() {
    let mut fx = ready_fx("");
    fx.providers = FakeProviders::new(&[("fubar", "llama_cpp", None)]);
    let mut input = input();
    input.providers = unnamed_providers(&["fubar"]);
    input.recipe = Some("qwen4-q4".into());
    let plan = plan_run(&input, &fx.env, &fx.providers).await.unwrap();
    assert_eq!(plan.provider.as_deref(), Some("fubar"));
}

#[tokio::test]
async fn two_providers_run_the_recipe() {
    let mut fx = ready_fx("");
    fx.providers = FakeProviders::new(&[
        ("llama_cpp", "llama_cpp", None),
        ("fubar", "llama_cpp", None),
    ]);
    let mut input = input();
    input.providers = unnamed_providers(&["llama_cpp", "fubar"]);
    input.recipe = Some("qwen4-q4".into());
    let error = plan_run(&input, &fx.env, &fx.providers)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("`llama_cpp`") && error.contains("`fubar`") && error.contains("--provider"),
        "{error}"
    );
}

#[tokio::test]
async fn provider_chosen_with_a_flag() {
    let mut fx = ready_fx("");
    fx.providers = FakeProviders::new(&[
        ("llama_cpp", "llama_cpp", None),
        ("fubar", "llama_cpp", None),
    ]);
    let mut input = input();
    input.providers = unnamed_providers(&["llama_cpp", "fubar"]);
    input.recipe = Some("qwen4-q4".into());
    input.provider_flag = Some("fubar".into());
    let plan = plan_run(&input, &fx.env, &fx.providers).await.unwrap();
    assert_eq!(plan.provider.as_deref(), Some("fubar"));
    // Only the chosen provider's plugin was asked.
    assert_eq!(*fx.providers.loads.lock().unwrap(), ["fubar"]);
}

#[tokio::test]
async fn provider_of_another_type_chosen() {
    let mut fx = ready_fx("");
    fx.providers = FakeProviders::new(&[("mrs", "mistralrs", None)]);
    let mut input = input();
    input.providers = unnamed_providers(&["mrs"]);
    input.recipe = Some("qwen4-q4".into());
    input.provider_flag = Some("mrs".into());
    let error = plan_run(&input, &fx.env, &fx.providers)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("llama_cpp") && error.contains("mistralrs"),
        "{error}"
    );
}

#[tokio::test]
async fn recipe_the_chosen_build_does_not_support() {
    let mut fx = Fx::new();
    fx.save(&build_recipe_doc(
        "dspark",
        None,
        "[config]\ndspark_window = 4\n",
    ));
    fx.providers = FakeProviders::new(&[("fubar", BUILD, Some(closed_schema()))]);
    let mut input = input();
    input.providers = unnamed_providers(&["fubar"]);
    input.recipe = Some("dspark".into());
    input.provider_flag = Some("fubar".into());
    input.yes = true;
    let error = plan_run(&input, &fx.env, &fx.providers)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("dspark_window") && error.contains("fubar"),
        "{error}"
    );
}

#[tokio::test]
async fn pinned_recipe_runs_on_the_host_added_provider() {
    let mut fx = Fx::new();
    fx.save(&build_recipe_doc("dspark", Some(""), ""));
    fx.cache_model();
    // A provider of the recipe's base does not run a recipe for the build; the pin does.
    fx.providers = FakeProviders::new(&[("llama_cpp", "llama_cpp", None)]);
    let mut input = input();
    input.recipe = Some("dspark".into());
    input.trust_provider = Some(DIGEST.into());
    let plan = plan_run(&input, &fx.env, &fx.providers).await.unwrap();
    assert_eq!(
        plan.provider.as_deref(),
        Some("llama_cpp+club3090-3f2a9c1e77b0")
    );
    let pin = plan
        .action
        .expect("the pin is trusted and fetched")
        .pin
        .unwrap();
    assert_eq!(pin.factory, BUILD);
    assert_eq!(pin.trust_digest.as_deref(), Some(DIGEST));
}
