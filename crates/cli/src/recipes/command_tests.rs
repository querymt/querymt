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
            trust_provider: None,
            interactive: true,
            io: StepIo {
                err: &mut err,
                prompter: &mut prompt,
                downloader: &downloader,
                progress: None,
                pin: None,
            },
            out: &mut out,
        };
        if pull_it {
            pull(
                &fx.env,
                reference,
                Some(&fx.providers),
                &mut ask,
                std::future::pending(),
            )
            .await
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

#[tokio::test]
async fn list_show_and_pull_both_model_forms() {
    let fx = Fx::new();
    fresh_empty_catalog(&fx);
    let sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let root = fx.cache.path().join("models--o--r");
    let snapshot = root.join("snapshots").join(sha);
    std::fs::create_dir_all(&snapshot).unwrap();
    std::fs::create_dir_all(root.join("refs")).unwrap();
    for (id, model) in [("snapshot", "hf:o/r"), ("gguf", "hf:o/r:small.gguf")] {
        fx.save(&format!("format = 1\nid = '{id}'\ntitle = 'V'\n[provider]\nfactory = 'vllm_cpp'\n[model]\nref = '{model}'\n"));
    }
    assert!(
        run_list(
            &fx,
            ListArgs {
                json: true,
                ..ListArgs::default()
            }
        )
        .await
        .out
        .contains("not downloaded")
    );
    for file in [
        "config.json",
        "tokenizer.json",
        "model.safetensors",
        "small.gguf",
    ] {
        std::fs::write(snapshot.join(file), "fixture").unwrap();
    }
    std::fs::write(root.join("refs/main"), sha).unwrap();
    let listed = run_list(
        &fx,
        ListArgs {
            json: true,
            ..ListArgs::default()
        },
    )
    .await;
    listed.result.unwrap();
    let rows: Vec<serde_json::Value> = serde_json::from_str(&listed.out).unwrap();
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(row["provider_type"], "vllm_cpp");
        assert_eq!(row["state"], "ready");
        if row["id"] == "snapshot" {
            assert_eq!(row["model"], "o/r");
            assert_eq!(row["revision"], "main");
        } else {
            assert_eq!(row["model"], "small.gguf");
        }
    }
    for (id, text) in [
        ("snapshot", "hf:o/r at main"),
        ("gguf", "small.gguf from o/r"),
    ] {
        let mut out = Vec::new();
        show(&fx.env, id, None, false, None, &mut out)
            .await
            .unwrap();
        assert!(String::from_utf8(out).unwrap().contains(text));
        let mut out = Vec::new();
        show(&fx.env, id, None, true, None, &mut out).await.unwrap();
        let details: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(details["state"], "ready");
        if id == "snapshot" {
            assert_eq!(
                details["model"],
                json!({"ref":"hf:o/r", "repo":"o/r", "revision":"main"})
            );
        } else {
            assert_eq!(
                details["files"],
                json!([{"path":"small.gguf", "repo":"o/r"}])
            );
        }
        let pulled = run_ask(&fx, id, false, false, true).await;
        pulled.result.unwrap();
        assert_eq!(pulled.downloads, 0);
        assert_eq!(pulled.asked, 0);
        assert!(pulled.out.contains("is ready"));
    }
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
    // The header, two recipes, a blank line, the note about the hidden one and the hint.
    assert_eq!(lines.len(), 6, "{}", run.out);
    assert!(lines[0].starts_with("ID") && lines[0].contains("STATE"));
    assert!(lines[1].starts_with("alpha") && lines[2].starts_with("beta"));
    assert!(lines[1].contains("not downloaded"), "{}", lines[1]);
    assert!(
        lines[4].contains("1 more") && lines[4].contains("--all"),
        "{}",
        lines[4]
    );
    assert!(lines[5].contains("qmt -r <id>"), "{}", lines[5]);
    // Every recipe is saved and runs on llama_cpp: the columns that say so are left out.
    assert!(
        !run.out.contains("FROM") && !run.out.contains("TYPE"),
        "{}",
        run.out
    );
}

#[tokio::test]
async fn list_everything() {
    let fx = three_recipes();
    let run = run_list(
        &fx,
        ListArgs {
            all: true,
            ..ListArgs::default()
        },
    )
    .await;
    run.result.unwrap();
    let lines: Vec<&str> = run.out.lines().collect();
    // The header, three recipes, a blank line and the hint.
    assert_eq!(lines.len(), 6, "{}", run.out);
    assert!(lines[0].contains("FIT"), "{}", lines[0]);
    assert!(
        lines[3].starts_with("gamma") && lines[3].contains("does not fit"),
        "{}",
        lines[3]
    );
    assert!(
        !run.out.contains("more recipe"),
        "nothing is hidden: {}",
        run.out
    );

    let json = run_list(
        &fx,
        ListArgs {
            all: true,
            json: true,
            ..ListArgs::default()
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
    assert!(
        run.out
            .lines()
            .nth(1)
            .is_some_and(|l| l.starts_with("carried")),
        "{}",
        run.out
    );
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
    assert!(
        run.out
            .lines()
            .nth(1)
            .is_some_and(|l| l.starts_with("alpha")),
        "{}",
        run.out
    );
    assert!(run.err.contains("broken.toml"), "{}", run.err);
    assert!(run.err.contains("title"), "the cause: {}", run.err);
}

#[tokio::test]
async fn show_a_recipe_from_a_link() {
    let fx = Fx::new();
    let link = encode_link(&recipe_doc("linked", "[config]\ntemperature = 1.0\n"));
    let mut out = Vec::new();
    show(&fx.env, &link, None, false, None, &mut out)
        .await
        .unwrap();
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
    let error = show(&fx.env, &link, None, false, None, &mut out)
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

fn open_schema() -> serde_json::Value {
    json!({"properties": {"model": {}, "n_ctx": {}, "flash_attention": {}}})
}

fn closed_schema() -> serde_json::Value {
    json!({"properties": {"model": {}, "n_ctx": {}}, "additionalProperties": false})
}

#[tokio::test]
async fn list_shows_the_provider_type() {
    let fx = Fx::new();
    fresh_empty_catalog(&fx);
    fx.save(&recipe_doc("alpha", ""));
    fx.save(&build_recipe_doc("beta", None, ""));
    let run = run_list(&fx, ListArgs::default()).await;
    run.result.unwrap();
    let lines: Vec<&str> = run.out.lines().collect();
    assert!(lines[0].contains("TYPE"), "two types: {}", run.out);
    let alpha = lines.iter().find(|l| l.starts_with("alpha")).unwrap();
    let beta = lines.iter().find(|l| l.starts_with("beta")).unwrap();
    assert!(
        alpha.contains("llama_cpp") && !alpha.contains(BUILD),
        "{alpha}"
    );
    assert!(beta.contains(BUILD), "{beta}");

    let json = run_list(
        &fx,
        ListArgs {
            all: true,
            json: true,
            ..ListArgs::default()
        },
    )
    .await;
    let rows: serde_json::Value = serde_json::from_str(&json.out).unwrap();
    assert_eq!(rows[0]["provider_type"], "llama_cpp");
    assert_eq!(rows[1]["provider_type"], BUILD);
}

#[tokio::test]
async fn show_names_the_providers_that_run_it() {
    let mut fx = Fx::new();
    fx.save(&recipe_doc(
        "qwen4-q4",
        "[config]\nflash_attention = \"enabled\"\n",
    ));
    fx.env.providers = unnamed_providers(&["llama_cpp", "fubar"]);
    fx.providers = FakeProviders::new(&[
        ("llama_cpp", "llama_cpp", Some(open_schema())),
        ("fubar", "llama_cpp", Some(closed_schema())),
    ]);
    let mut out = Vec::new();
    show(
        &fx.env,
        "qwen4-q4",
        None,
        false,
        Some(&fx.providers),
        &mut out,
    )
    .await
    .unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(text.contains("llama_cpp: supported"), "{text}");
    let fubar = text.lines().find(|l| l.contains("fubar:")).expect(&text);
    assert!(
        fubar.contains("not supported") && fubar.contains("flash_attention"),
        "{text}"
    );
}

#[tokio::test]
async fn show_a_pinned_recipe() {
    let mut fx = Fx::new();
    fx.save(&build_recipe_doc(
        "dspark",
        Some("signer = \"querymt/club3090\"\n"),
        "",
    ));
    fx.env.providers = unnamed_providers(&["llama_cpp"]);
    let mut out = Vec::new();
    show(
        &fx.env,
        "dspark",
        None,
        false,
        Some(&fx.providers),
        &mut out,
    )
    .await
    .unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(text.contains(ARTIFACT), "{text}");
    assert!(text.contains(DIGEST), "{text}");
    assert!(text.contains("querymt/club3090"), "{text}");
    assert!(text.contains("Trusted:  no"), "{text}");
}

/// DEV-20: `pull` asks the plugin of a provider without a `factory` key for its type before it
/// proposes the recipe's pinned build, as `qmt -r` does.
#[tokio::test]
async fn pull_uses_a_configured_build_without_a_factory_key() {
    let mut fx = Fx::new();
    fresh_empty_catalog(&fx);
    fx.save(&build_recipe_doc("dspark", Some(""), ""));
    fx.env.providers = unnamed_providers(&["fubar"]);
    fx.providers = FakeProviders::new(&[("fubar", BUILD, None)]);
    // The step has no signature check here (`pin: None`): proposing the pin would fail.
    let run = run_ask(&fx, "dspark", false, true, true).await;
    run.result.unwrap();
    assert_eq!(
        *fx.providers.loads.lock().unwrap(),
        vec!["fubar".to_string()]
    );
    assert_eq!(run.downloads, 1, "its files are downloaded");

    // A provider of the base type does not run a build recipe: the pin is proposed.
    let mut fx = Fx::new();
    fresh_empty_catalog(&fx);
    fx.save(&build_recipe_doc("dspark", Some(""), ""));
    fx.env.providers = unnamed_providers(&["llama_cpp"]);
    let run = run_ask(&fx, "dspark", false, true, true).await;
    let error = run.result.unwrap_err().to_string();
    assert!(error.contains("signature"), "{error}");
    assert_eq!(run.downloads, 0, "nothing is downloaded");
}
