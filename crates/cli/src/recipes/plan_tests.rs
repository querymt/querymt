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
    let plan = plan_run(&input, &fx.env).await.unwrap();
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
async fn chat_with_a_recipe() {
    // No prompt on a terminal: the plan is the same, and main starts the chat.
    let fx = ready_fx("");
    let mut input = input();
    input.recipe = Some("qwen4-q4".into());
    input.interactive = true;
    let plan = plan_run(&input, &fx.env).await.unwrap();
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
    let error = plan_run(&input, &fx.env).await.unwrap_err().to_string();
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
    let error = plan_run(&input, &fx.env).await.unwrap_err().to_string();
    assert!(
        error.contains("llama.cpp provider is not set up"),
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
    let plan = plan_run(&input, &fx.env).await.unwrap();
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
    let plan = plan_run(&input, &fx.env).await.unwrap();
    assert_eq!(last(&plan, "temperature"), Some(&json!(0.7)));
}

#[tokio::test]
async fn variant_the_recipe_lacks() {
    let fx = Fx::new();
    fx.save(&recipe_doc("qwen38-27b-iq4xs", VARIANTS));
    let mut input = input();
    input.recipe = Some("qwen38-27b-iq4xs".into());
    input.variant = Some("fast".into());
    let error = plan_run(&input, &fx.env).await.unwrap_err().to_string();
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
    let plan = plan_run(&input, &fx.env).await.unwrap();
    assert_eq!(last(&plan, "temperature"), Some(&json!(0.2)));
    assert_eq!(last(&plan, "top_k"), Some(&json!(20)));
}

#[tokio::test]
async fn option_flag_replaces_a_recipe_option() {
    let fx = ready_fx("[config]\nn_ctx = 131072\n");
    let mut input = input();
    input.recipe = Some("qwen4-q4".into());
    input.options = vec![("n_ctx".into(), json!(32768))];
    let plan = plan_run(&input, &fx.env).await.unwrap();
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
    let plan = plan_run(&input, &fx.env).await.unwrap();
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
    let error = plan_run(&input, &fx.env).await.unwrap_err().to_string();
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
    let plan = plan_run(&input, &fx.env).await.unwrap();
    assert!(plan.action.is_none());
}

#[tokio::test]
async fn recipe_that_does_not_fit() {
    let mut fx = ready_fx("[requires]\ngpus = 1\nvram_gb = 24\n");
    fx.env.machine.gpus_gb = Some(vec![16.0]);
    let mut input = input();
    input.recipe = Some("qwen4-q4".into());
    let plan = plan_run(&input, &fx.env).await.unwrap();
    assert!(plan.recipe.is_some(), "the run continues");
    assert!(
        plan.messages
            .iter()
            .any(|m| m.contains("warning") && m.contains("24 GB")),
        "{:?}",
        plan.messages
    );
}
