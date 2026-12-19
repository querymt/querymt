//! `recipes::match_tests`: a recipe applied to an explicit llama.cpp model.

use serde_json::json;

use super::plan::{PlanInput, plan_run};
use super::testing::*;

fn explicit(model: &str) -> PlanInput {
    let mut input = input();
    input.provider = Some("llama_cpp".into());
    input.model = Some(model.into());
    input
}

fn ready() -> Fx {
    let fx = Fx::new();
    fx.save(&recipe_doc(
        "qwen4-q4",
        "[config]\ntemperature = 1.0\ntop_k = 20\n",
    ));
    fx.cache_model();
    fx
}

#[tokio::test]
async fn explicit_model_with_a_covering_recipe() {
    let fx = ready();
    let mut input = explicit(&format!("hf:{REPO}:{FILE}"));
    input.flags = vec![("temperature".into(), json!(0.2))];
    let plan = plan_run(&input, &fx.env, &fx.providers).await.unwrap();
    let used = plan.recipe.as_ref().expect("the recipe is applied");
    assert_eq!(used.id, "qwen4-q4");
    assert!(used.matched);
    assert!(
        plan.messages
            .iter()
            .any(|m| m.contains("qwen4-q4") && m.contains("--no-recipe")),
        "{:?}",
        plan.messages
    );
    // The recipe's options come first; the explicit flag still wins.
    let temperatures: Vec<_> = plan
        .params
        .iter()
        .filter(|(k, _)| k == "temperature")
        .map(|(_, v)| v.clone())
        .collect();
    assert_eq!(temperatures, vec![json!(1.0), json!(0.2)]);
    assert!(
        plan.params
            .iter()
            .any(|(k, v)| k == "top_k" && *v == json!(20))
    );
    assert!(plan.action.is_none(), "nothing is downloaded or saved");
}

#[tokio::test]
async fn explicit_model_is_not_pinned_by_a_covering_recipe() {
    let pinned = "29b3d2c34632b7d5f2df1a915c00cba1657d00b2";
    let fx = Fx::new();
    fx.save(&recipe_doc(
        "qwen4-q4",
        &format!("revision = \"{pinned}\"\n[config]\ntop_k = 20\n"),
    ));
    // A recipe only covers a model whose files it has at its revision.
    let snapshot = fx
        .cache
        .path()
        .join(format!("models--{}", REPO.replace('/', "--")))
        .join("snapshots")
        .join(pinned);
    std::fs::create_dir_all(&snapshot).unwrap();
    std::fs::write(snapshot.join(FILE), b"gguf").unwrap();
    let input = explicit(&format!("hf:{REPO}:{FILE}"));
    let plan = plan_run(&input, &fx.env, &fx.providers).await.unwrap();
    assert!(plan.recipe.as_ref().is_some_and(|used| used.matched));
    assert!(plan.params.iter().any(|(k, _)| k == "top_k"));
    // The user named the file, not a revision: the recipe's revision does not apply.
    assert!(
        !plan.params.iter().any(|(k, _)| k == "revision"),
        "{:?}",
        plan.params
    );
}

#[tokio::test]
async fn recipe_turned_off() {
    let fx = ready();
    let mut input = explicit(&format!("hf:{REPO}:{FILE}"));
    input.no_recipe = true;
    input.flags = vec![("temperature".into(), json!(0.2))];
    let plan = plan_run(&input, &fx.env, &fx.providers).await.unwrap();
    assert!(plan.recipe.is_none());
    assert!(plan.params.is_empty(), "main applies the flags itself");
    assert!(plan.messages.is_empty(), "no recipe line");
}

#[tokio::test]
async fn local_file_path() {
    let fx = ready();
    let plan = plan_run(&explicit("/models/qwen.gguf"), &fx.env, &fx.providers)
        .await
        .unwrap();
    assert!(plan.recipe.is_none());
    assert!(plan.messages.is_empty());
}
