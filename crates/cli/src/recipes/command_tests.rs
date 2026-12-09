//! `recipes::command_tests`: each command against temporary folders, with stdout and stderr
//! captured.

use querymt_recipes::catalog::CatalogManager;
use querymt_recipes::reference::encode_link;
use serde_json::json;

use super::commands::{Ask, ListArgs, add, list, pull, remove, show};
use super::step::StepIo;
use super::testing::*;

struct Run {
    result: anyhow::Result<()>,
    out: String,
    err: String,
    downloads: usize,
    asked: usize,
}

async fn run_list(fx: &Fx, args: ListArgs) -> Run {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let result = list(&fx.env, args, &mut out, &mut err).await;
    Run {
        result,
        out: String::from_utf8(out).unwrap(),
        err: String::from_utf8(err).unwrap(),
        downloads: 0,
        asked: 0,
    }
}

async fn run_ask(fx: &Fx, reference: &str, replace: bool, yes: bool, pull_it: bool) -> Run {
    let downloader = FakeDownloader::default();
    let mut prompt = Prompt::new(true);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let result = {
        let mut ask = Ask {
            yes,
            interactive: true,
            io: StepIo {
                err: &mut err,
                prompter: &mut prompt,
                downloader: &downloader,
                progress: None,
            },
            out: &mut out,
        };
        if pull_it {
            pull(&fx.env, reference, &mut ask, std::future::pending()).await
        } else {
            add(
                &fx.env,
                reference,
                replace,
                &mut ask,
                std::future::pending(),
            )
            .await
        }
    };
    Run {
        result,
        out: String::from_utf8(out).unwrap(),
        err: String::from_utf8(err).unwrap(),
        downloads: downloader.calls.lock().unwrap().len(),
        asked: prompt.asked.len(),
    }
}

fn fresh_empty_catalog(fx: &Fx) {
    fx.catalog_copy("querymt", EMPTY_CATALOG);
}

fn three_recipes() -> Fx {
    let fx = Fx::new();
    fresh_empty_catalog(&fx);
    fx.save(&recipe_doc("alpha", ""));
    fx.save(&recipe_doc("beta", ""));
    fx.save(&recipe_doc("gamma", "[requires]\ngpus = 1\nvram_gb = 48\n"));
    fx
}

#[tokio::test]
async fn default_list() {
    let fx = three_recipes();
    let run = run_list(&fx, ListArgs::default()).await;
    run.result.unwrap();
    let lines: Vec<&str> = run.out.lines().collect();
    assert_eq!(lines.len(), 3, "{}", run.out);
    assert!(lines[0].starts_with("alpha") && lines[1].starts_with("beta"));
    assert!(lines[0].contains("not downloaded") && lines[0].contains("saved"));
    assert!(
        lines[2].contains("1 more") && lines[2].contains("--all"),
        "{}",
        lines[2]
    );
}

#[tokio::test]
async fn list_everything() {
    let fx = three_recipes();
    let run = run_list(
        &fx,
        ListArgs {
            all: true,
            json: false,
        },
    )
    .await;
    run.result.unwrap();
    let lines: Vec<&str> = run.out.lines().collect();
    assert_eq!(lines.len(), 3, "{}", run.out);
    assert!(
        lines[2].starts_with("gamma") && lines[2].contains(" no "),
        "{}",
        lines[2]
    );

    let json = run_list(
        &fx,
        ListArgs {
            all: true,
            json: true,
        },
    )
    .await;
    let rows: serde_json::Value = serde_json::from_str(&json.out).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 3);
    assert_eq!(rows[2]["fit"], "no");
}

#[tokio::test]
async fn catalog_host_unreachable() {
    let mut fx = Fx::new();
    let embedded = json!({"format": 1, "name": "querymt", "recipes": [{
        "format": 1, "id": "carried", "title": "Carried recipe",
        "provider": {"factory": "llama_cpp"}, "model": {"ref": format!("hf:{REPO}:{FILE}")},
    }]});
    fx.env.catalogs = CatalogManager::with_embedded(fx.dir.path(), embedded.to_string());
    // No local copy: the catalog is stale, and its host does not answer.
    let run = run_list(&fx, ListArgs::default()).await;
    run.result.unwrap();
    assert!(run.out.starts_with("carried"), "{}", run.out);
    assert!(run.err.contains("catalog `querymt`"), "{}", run.err);
}

#[tokio::test]
async fn invalid_saved_file() {
    let fx = three_recipes();
    std::fs::write(
        fx.dir.path().join("broken.toml"),
        "format = 1\nid = \"broken\"\n",
    )
    .unwrap();
    let run = run_list(&fx, ListArgs::default()).await;
    run.result.unwrap();
    assert!(run.out.starts_with("alpha"), "{}", run.out);
    assert!(run.err.contains("broken.toml"), "{}", run.err);
    assert!(run.err.contains("title"), "the cause: {}", run.err);
}

#[tokio::test]
async fn show_a_recipe_from_a_link() {
    let fx = Fx::new();
    let link = encode_link(&recipe_doc("linked", "[config]\ntemperature = 1.0\n"));
    let mut out = Vec::new();
    show(&fx.env, &link, None, false, &mut out).await.unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(
        text.contains("Recipe linked") && text.contains("temperature = 1.0"),
        "{text}"
    );
    assert!(text.contains(FILE) && text.contains(REPO));
    assert!(fx.env.store.get("linked").is_none(), "nothing is saved");
}

#[tokio::test]
async fn show_an_invalid_recipe() {
    let fx = Fx::new();
    let link = encode_link(&recipe_doc("bad", "[config]\nsystem = \"hi\"\n"));
    let mut out = Vec::new();
    let error = show(&fx.env, &link, None, false, &mut out)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("config.system"), "{error}");
}

const URL: &str = "https://example.com/qwen4.toml";

#[tokio::test]
async fn add_from_a_url() {
    let fx = Fx::new();
    fx.transport
        .set(URL, Ok(recipe_doc("qwen4-q4", "").into_bytes()));
    let run = run_ask(&fx, URL, false, false, false).await;
    run.result.unwrap();
    assert_eq!(run.asked, 1);
    assert!(fx.env.store.get("qwen4-q4").is_some());
    assert!(
        run.out.contains("qwen4-q4") && run.out.contains("qmt -r qwen4-q4"),
        "{}",
        run.out
    );
    assert_eq!(run.downloads, 0, "add downloads nothing");
}

#[tokio::test]
async fn add_over_a_different_saved_recipe() {
    let fx = Fx::new();
    fx.save(&recipe_doc("qwen4-q4", "[config]\ntemperature = 0.5\n"));
    fx.transport
        .set(URL, Ok(recipe_doc("qwen4-q4", "").into_bytes()));
    let run = run_ask(&fx, URL, false, true, false).await;
    let error = run.result.unwrap_err().to_string();
    assert!(
        error.contains("qwen4-q4") && error.contains("--replace"),
        "{error}"
    );
    assert!(
        fx.env
            .store
            .get("qwen4-q4")
            .unwrap()
            .config
            .contains_key("temperature")
    );

    let replaced = run_ask(&fx, URL, true, true, false).await;
    replaced.result.unwrap();
    assert!(
        !fx.env
            .store
            .get("qwen4-q4")
            .unwrap()
            .config
            .contains_key("temperature")
    );
}

#[tokio::test]
async fn pull_a_catalog_recipe() {
    let fx = Fx::new();
    let catalog = json!({"format": 1, "name": "querymt", "recipes": [{
        "format": 1, "id": "cat-recipe", "title": "Catalog recipe",
        "provider": {"factory": "llama_cpp"}, "model": {"ref": format!("hf:{REPO}:{FILE}")},
    }]});
    fx.catalog_copy("querymt", &catalog.to_string());
    let run = run_ask(&fx, "cat-recipe", false, true, true).await;
    run.result.unwrap();
    assert_eq!(run.downloads, 1, "its files are downloaded");
    assert_eq!(run.asked, 0, "--yes");
    assert!(run.out.contains("qmt -r cat-recipe"), "{}", run.out);
    assert!(
        fx.env.store.get("cat-recipe").is_none(),
        "a catalog recipe is not copied"
    );
}

#[tokio::test]
async fn remove_a_catalog_recipe() {
    let fx = Fx::new();
    let catalog = json!({"format": 1, "name": "querymt", "recipes": [{
        "format": 1, "id": "cat-recipe", "title": "Catalog recipe",
        "provider": {"factory": "llama_cpp"}, "model": {"ref": format!("hf:{REPO}:{FILE}")},
    }]});
    fx.catalog_copy("querymt", &catalog.to_string());
    let mut out = Vec::new();
    let error = remove(&fx.env, "cat-recipe", &mut out)
        .unwrap_err()
        .to_string();
    assert!(error.contains("not saved"), "{error}");

    fx.save(&recipe_doc("mine", ""));
    remove(&fx.env, "mine", &mut out).unwrap();
    assert!(fx.env.store.get("mine").is_none());
}
