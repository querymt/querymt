//! `recipes::step_tests`: summary, one question, save, download.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use querymt_recipes::document::Recipe;
use querymt_recipes::files::download_refs;

use super::Origin;
use super::step::{Action, StepIo, StepOutcome, progress_line, run_step};
use super::testing::*;

fn action(fx: &Fx, ask: bool) -> Action {
    action_of(fx, ask, "")
}

fn action_of(fx: &Fx, ask: bool, model_extra: &str) -> Action {
    let recipe = Recipe::parse(&recipe_doc("qwen4-q4", model_extra)).unwrap();
    Action {
        download: download_refs(&recipe, &fx.env.cache_root),
        recipe,
        origin: Origin::Url("example.com".into()),
        save: true,
        replace: false,
        ask,
        show_summary: true,
    }
}

fn lines_probe() -> querymt_provider_common::DownloadProgress {
    querymt_provider_common::DownloadProgress {
        bytes_downloaded: 1_500_000_000,
        bytes_total: Some(3_000_000_000),
        percent: Some(50.0),
        speed_bps: Some(50_000_000),
        eta_seconds: Some(30),
        status: querymt_provider_common::DownloadStatus::Downloading,
    }
}

#[tokio::test]
async fn new_recipe_from_a_url() {
    let fx = Fx::new();
    let downloader = FakeDownloader::default();
    let mut prompt = Prompt::new(true);
    let mut err = Vec::new();
    let mut io = StepIo {
        err: &mut err,
        prompter: &mut prompt,
        downloader: &downloader,
        progress: None,
    };
    let outcome = run_step(&action(&fx, true), &fx.env, &mut io, std::future::pending())
        .await
        .unwrap();
    assert_eq!(outcome, StepOutcome::Done);
    assert_eq!(prompt.asked.len(), 1, "asked once");
    assert!(fx.env.store.get("qwen4-q4").is_some(), "saved");
    let calls = downloader.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0][0].file, FILE);
    let shown = String::from_utf8(err).unwrap();
    assert!(
        shown.contains("Recipe qwen4-q4") || shown.contains("(qwen4-q4)"),
        "{shown}"
    );
    assert!(shown.contains(REPO) && shown.contains(FILE), "{shown}");
}

#[tokio::test]
async fn user_declines() {
    let fx = Fx::new();
    let downloader = FakeDownloader::default();
    let mut prompt = Prompt::new(false);
    let mut err = Vec::new();
    let mut io = StepIo {
        err: &mut err,
        prompter: &mut prompt,
        downloader: &downloader,
        progress: None,
    };
    let outcome = run_step(&action(&fx, true), &fx.env, &mut io, std::future::pending())
        .await
        .unwrap();
    // `main` turns anything but `Done` into a non-zero exit status.
    assert_eq!(outcome, StepOutcome::Declined);
    assert!(fx.env.store.get("qwen4-q4").is_none(), "nothing saved");
    assert!(
        downloader.calls.lock().unwrap().is_empty(),
        "nothing downloaded"
    );
}

#[tokio::test]
async fn yes_flag() {
    let fx = Fx::new();
    let downloader = FakeDownloader::default();
    let mut prompt = Prompt::new(false);
    let mut err = Vec::new();
    let mut io = StepIo {
        err: &mut err,
        prompter: &mut prompt,
        downloader: &downloader,
        progress: None,
    };
    let outcome = run_step(
        &action(&fx, false),
        &fx.env,
        &mut io,
        std::future::pending(),
    )
    .await
    .unwrap();
    assert_eq!(outcome, StepOutcome::Done);
    assert!(prompt.asked.is_empty(), "no question");
    assert!(fx.env.store.get("qwen4-q4").is_some());
    assert_eq!(downloader.calls.lock().unwrap().len(), 1);
    assert!(
        String::from_utf8(err).unwrap().contains("qwen4-q4"),
        "summary printed"
    );
}

#[tokio::test]
async fn progress_on_a_terminal() {
    let fx = Fx::new();
    let downloader = FakeDownloader::default();
    let mut prompt = Prompt::new(true);
    let mut err = Vec::new();
    let lines: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = lines.clone();
    let mut io = StepIo {
        err: &mut err,
        prompter: &mut prompt,
        downloader: &downloader,
        progress: Some(Arc::new(move |text: &str| {
            sink.lock().unwrap().push(text.to_string())
        })),
    };
    // Two missing files: the model and its projector.
    let two = action_of(&fx, false, &format!("mmproj = \"hf:{REPO}:mmproj.gguf\"\n"));
    assert_eq!(two.download.len(), 2);
    run_step(&two, &fx.env, &mut io, std::future::pending())
        .await
        .unwrap();
    assert_eq!(downloader.calls.lock().unwrap()[0].len(), 2);
    let lines = lines.lock().unwrap();
    assert_eq!(lines.len(), 1);
    // The totals cover both files: 1.5 GB of 3.0 GB, with speed and time left.
    assert_eq!(
        lines[0],
        "Downloading 1.5 GB / 3.0 GB (50%), 50.0 MB/s, 30s left"
    );
    assert_eq!(progress_line(&lines_probe()), lines[0]);
}

#[tokio::test]
async fn interrupted_download() {
    let fx = Fx::new();
    let downloader = FakeDownloader {
        hang: true,
        ..FakeDownloader::default()
    };
    let started = downloader.started.clone();
    let mut prompt = Prompt::new(true);
    let mut err = Vec::new();
    let mut io = StepIo {
        err: &mut err,
        prompter: &mut prompt,
        downloader: &downloader,
        progress: None,
    };
    // Ctrl+C arrives once the download runs.
    let cancel = async move {
        while !started.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    };
    let outcome = run_step(&action(&fx, false), &fx.env, &mut io, cancel)
        .await
        .unwrap();
    assert_eq!(outcome, StepOutcome::Interrupted, "non-zero result, no run");
    assert!(
        downloader.dropped.load(Ordering::SeqCst),
        "the downloader was stopped"
    );
}
