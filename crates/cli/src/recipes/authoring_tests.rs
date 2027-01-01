//! `recipes::authoring_tests`: export, init, pack, update and sources.

use querymt_recipes::catalog::{Catalog, CatalogSource, Sources};
use querymt_recipes::document::Recipe;
use querymt_recipes::reference::decode_link;
use serde_json::json;

use super::authoring::{
    InitArgs, PackArgs, export, init_document, pack_folder, sources_add, sources_list,
    sources_remove, update,
};
use super::dispatch::f32_value;
use super::testing::*;

#[test]
fn export_as_a_file() {
    let fx = Fx::new();
    let doc = recipe_doc("qwen4-q4", "[config]\ntemperature = 1.0\n");
    fx.save(&doc);
    let mut out = Vec::new();
    export(&fx.env, "qwen4-q4", false, &mut out).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(text, doc, "stdout is the saved document and nothing else");
    assert_eq!(Recipe::parse(&text).unwrap().id, "qwen4-q4");
}

#[test]
fn export_as_a_link() {
    let fx = Fx::new();
    let doc = recipe_doc("qwen4-q4", "");
    fx.save(&doc);
    let mut out = Vec::new();
    export(&fx.env, "qwen4-q4", true, &mut out).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(text.lines().count(), 1);
    assert!(text.starts_with("qmt://recipe/"));
    let recipe = decode_link(text.trim()).unwrap();
    assert_eq!(recipe.raw, doc);
}

fn init_args(model: &str, options: Vec<(&str, serde_json::Value)>) -> InitArgs {
    InitArgs {
        model: model.into(),
        options: options
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
        id: None,
        title: None,
        provider_type: None,
    }
}

#[test]
fn recipe_from_options() {
    let args = init_args(
        &format!("hf:{REPO}:{FILE}"),
        vec![
            ("flash_attention", json!("enabled")),
            ("kv_cache_type_k", json!("q8_0")),
            ("temperature", f32_value(1.0)),
        ],
    );
    let text = init_document(&args).unwrap();
    let recipe = Recipe::parse(&text).expect("the printed document is a valid recipe");
    let file = recipe.model.model.file().unwrap();
    assert_eq!(file.path, FILE);
    assert_eq!(file.repo, REPO);
    assert_eq!(recipe.config.len(), 3);
    assert_eq!(recipe.config["flash_attention"], "enabled");
    assert_eq!(recipe.config["kv_cache_type_k"], "q8_0");
    assert_eq!(recipe.config["temperature"], 1.0);
    assert_eq!(recipe.id, "qwen4-35b-a3b-ud-q4_k_xl");
}

#[test]
fn option_recipes_cannot_set() {
    let args = init_args("hf:owner/repo:m.gguf", vec![("n_threads", json!(8))]);
    let error = init_document(&args).unwrap_err().to_string();
    assert!(error.contains("n_threads"), "{error}");
}

#[test]
fn local_model_path() {
    let error = init_document(&init_args("/models/m.gguf", vec![]))
        .unwrap_err()
        .to_string();
    assert!(error.contains("hf:<owner>/<repo>:<path>"), "{error}");
}

fn folder_with(ids: &[&str]) -> tempfile::TempDir {
    let folder = tempfile::tempdir().unwrap();
    for id in ids {
        std::fs::write(folder.path().join(format!("{id}.toml")), recipe_doc(id, "")).unwrap();
    }
    folder
}

#[test]
fn pack_a_folder() {
    let folder = folder_with(&["beta", "alpha"]);
    let target = tempfile::tempdir().unwrap();
    let file = target.path().join("catalog.json");
    let args = PackArgs {
        name: Some("mine".into()),
        out_file: Some(file.clone()),
        check: false,
    };
    pack_folder(folder.path(), &args, &mut Vec::new()).unwrap();
    let read = Catalog::from_json(&std::fs::read(&file).unwrap(), None).unwrap();
    assert_eq!(read.catalog.name, "mine");
    let ids: Vec<&str> = read.catalog.recipes.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, ["alpha", "beta"]);

    // Without `-o` the catalog goes to stdout.
    let mut out = Vec::new();
    let to_stdout = PackArgs {
        name: Some("mine".into()),
        ..PackArgs::default()
    };
    pack_folder(folder.path(), &to_stdout, &mut out).unwrap();
    assert_eq!(out, std::fs::read(&file).unwrap());
}

#[test]
fn catalog_out_of_date() {
    let folder = folder_with(&["alpha"]);
    let target = tempfile::tempdir().unwrap();
    let file = target.path().join("catalog.json");
    let build = PackArgs {
        name: Some("mine".into()),
        out_file: Some(file.clone()),
        check: false,
    };
    pack_folder(folder.path(), &build, &mut Vec::new()).unwrap();
    let check = PackArgs {
        check: true,
        ..build
    };
    pack_folder(folder.path(), &check, &mut Vec::new()).expect("up to date");

    std::fs::write(
        folder.path().join("alpha.toml"),
        recipe_doc("alpha", "[config]\ntemperature = 0.1\n"),
    )
    .unwrap();
    let before = std::fs::read(&file).unwrap();
    let error = pack_folder(folder.path(), &check, &mut Vec::new())
        .unwrap_err()
        .to_string();
    assert!(error.contains("out of date"), "{error}");
    assert_eq!(
        std::fs::read(&file).unwrap(),
        before,
        "the file is unchanged"
    );
}

fn catalog_with(ids: &[&str]) -> String {
    let recipes: Vec<_> = ids
        .iter()
        .map(|id| {
            json!({"format": 1, "id": id, "title": format!("Recipe {id}"),
                "provider": {"factory": "llama_cpp"}, "model": {"ref": format!("hf:{REPO}:{FILE}")}})
        })
        .collect();
    json!({"format": 1, "name": "club", "recipes": recipes}).to_string()
}

const CLUB: &str = "https://example.com/catalog.json";

#[tokio::test]
async fn add_a_catalog() {
    let fx = Fx::new();
    fx.transport
        .set(CLUB, Ok(catalog_with(&["a", "b"]).into_bytes()));
    let mut out = Vec::new();
    sources_add(&fx.env, "club", CLUB, &mut out).await.unwrap();
    let mut listed = Vec::new();
    sources_list(&fx.env, &mut listed).unwrap();
    let listed = String::from_utf8(listed).unwrap();
    let club = listed
        .lines()
        .find(|l| l.starts_with("club"))
        .expect(&listed);
    assert!(club.contains(CLUB) && club.contains("2 recipes"), "{club}");

    let mut out = Vec::new();
    sources_remove(&fx.env, "club", &mut out).unwrap();
    let mut listed = Vec::new();
    sources_list(&fx.env, &mut listed).unwrap();
    assert!(!String::from_utf8(listed).unwrap().contains("club"));
}

#[tokio::test]
async fn add_a_url_that_is_not_a_catalog() {
    let fx = Fx::new();
    fx.transport
        .set(CLUB, Ok(b"<html>not a catalog</html>".to_vec()));
    let error = sources_add(&fx.env, "club", CLUB, &mut Vec::new())
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("not a usable catalog") && error.contains("JSON"),
        "{error}"
    );
    assert!(
        !fx.dir.path().join("sources.toml").exists(),
        "no source is saved"
    );
}

#[tokio::test]
async fn update_with_one_failing_catalog() {
    let fx = Fx::new();
    Sources {
        builtin: true,
        sources: vec![CatalogSource {
            name: "club".into(),
            url: CLUB.into(),
        }],
    }
    .save(fx.dir.path())
    .unwrap();
    let (endpoints, _) = fx.env.catalogs.endpoints();
    let builtin = endpoints.iter().find(|e| e.name == "querymt").unwrap();
    fx.transport.set(
        &builtin.url,
        Ok(catalog_with(&["a", "b"])
            .replace("club", "querymt")
            .into_bytes()),
    );
    // `club` does not answer: the fake host answers 404.
    let mut out = Vec::new();
    let result = update(&fx.env, &mut out).await;
    let text = String::from_utf8(out).unwrap();
    assert!(result.is_err(), "non-zero exit");
    assert!(text.contains("querymt: 2 recipes"), "{text}");
    assert!(text.contains("club: failed"), "{text}");
}

#[test]
fn default_provider_type() {
    let args = init_args("hf:owner/repo:m.gguf", vec![]);
    let recipe = Recipe::parse(&init_document(&args).unwrap()).unwrap();
    assert_eq!(recipe.provider.factory, "llama_cpp");
}

#[test]
fn recipe_for_a_patched_build() {
    let mut args = init_args("hf:owner/repo:m.gguf", vec![("dspark_window", json!(4))]);
    args.provider_type = Some("llama_cpp+club3090".into());
    let recipe = Recipe::parse(&init_document(&args).unwrap()).unwrap();
    assert_eq!(recipe.provider.factory, "llama_cpp+club3090");
    assert_eq!(recipe.config["dspark_window"], 4);
}
