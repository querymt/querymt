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
        discover: false,
        recipe,
        origin: Origin::Url("example.com".into()),
        save: true,
        replace: false,
        ask,
        show_summary: true,
        provider: None,
        pin: None,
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
        pin: None,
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
        pin: None,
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
        pin: None,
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
        pin: None,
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
        pin: None,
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

// ---- pinned provider builds (16.2) ----

use querymt_recipes::provider::{Pins, SignatureResult, Trust};

use super::step::{PinAction, PinIo};

fn pinned_action(trust_digest: Option<&str>, terminal: bool, ask: bool) -> Action {
    let recipe = Recipe::parse(&build_recipe_doc("p", Some(""), "")).unwrap();
    let pin = recipe.provider.pin.clone().unwrap();
    Action {
        recipe,
        origin: Origin::Saved,
        save: false,
        replace: false,
        download: Vec::new(),
        discover: false,
        ask,
        show_summary: false,
        provider: Some("llama_cpp+club3090-3f2a9c1e77b0".into()),
        pin: Some(PinAction {
            factory: BUILD.into(),
            pin,
            trust_digest: trust_digest.map(str::to_string),
            terminal,
        }),
    }
}

struct PinRun {
    result: anyhow::Result<StepOutcome>,
    asked: Vec<String>,
    err: String,
    fetched: usize,
    pins: Pins,
}

async fn run_pin(
    fx: &Fx,
    action: &Action,
    answer: bool,
    host: SignatureResult,
    named: SignatureResult,
) -> PinRun {
    let downloader = FakeDownloader::default();
    let mut prompt = Prompt::new(answer);
    let mut err = Vec::new();
    let checker = FakeChecker { host, named };
    let fetcher = FakeFetcher::default();
    let result = {
        let mut io = StepIo {
            err: &mut err,
            prompter: &mut prompt,
            downloader: &downloader,
            progress: None,
            pin: Some(PinIo {
                checker: &checker,
                fetcher: &fetcher,
            }),
        };
        run_step(action, &fx.env, &mut io, std::future::pending()).await
    };
    PinRun {
        result,
        asked: prompt.asked,
        err: String::from_utf8(err).unwrap(),
        fetched: fetcher.fetched.lock().unwrap().len(),
        pins: Pins::load(fx.env.store.dir()).unwrap(),
    }
}

#[tokio::test]
async fn pin_confirmed_at_the_terminal() {
    let fx = Fx::new();
    let run = run_pin(
        &fx,
        &pinned_action(None, true, true),
        true,
        SignatureResult::NotVerified,
        SignatureResult::NotVerified,
    )
    .await;
    assert_eq!(run.result.unwrap(), StepOutcome::Done);
    assert_eq!(run.asked.len(), 1, "{:?}", run.asked);
    // The question shows the artifact, its digest and what was verified.
    assert!(
        run.err.contains(ARTIFACT) && run.err.contains(DIGEST),
        "{}",
        run.err
    );
    assert!(run.err.contains("No signature verified"), "{}", run.err);
    let entry = run.pins.find(ARTIFACT).expect("recorded as trusted");
    assert_eq!(entry.trust, Trust::Digest);
    assert_eq!(run.fetched, 1);
}

#[tokio::test]
async fn yes_flag_does_not_trust_a_pin() {
    let fx = Fx::new();
    // `--yes` leaves `ask` off; the question about the artifact is still asked.
    let run = run_pin(
        &fx,
        &pinned_action(None, true, false),
        false,
        SignatureResult::NotVerified,
        SignatureResult::NotVerified,
    )
    .await;
    assert_eq!(run.asked.len(), 1);
    assert_eq!(run.result.unwrap(), StepOutcome::Declined);
    assert!(run.pins.entries().is_empty(), "nothing is recorded");
    assert_eq!(run.fetched, 0, "nothing is fetched");
}

#[tokio::test]
async fn trust_flag_with_the_digest() {
    let fx = Fx::new();
    let run = run_pin(
        &fx,
        &pinned_action(Some(DIGEST), false, false),
        false,
        SignatureResult::NotVerified,
        SignatureResult::NotVerified,
    )
    .await;
    assert_eq!(run.result.unwrap(), StepOutcome::Done);
    assert!(run.asked.is_empty(), "no question");
    assert!(run.pins.is_trusted(ARTIFACT));
    assert_eq!(run.fetched, 1);
}

#[tokio::test]
async fn trust_flag_with_another_digest() {
    let fx = Fx::new();
    let other = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let run = run_pin(
        &fx,
        &pinned_action(Some(other), false, false),
        true,
        SignatureResult::NotVerified,
        SignatureResult::NotVerified,
    )
    .await;
    let error = run.result.unwrap_err().to_string();
    assert!(error.contains(DIGEST), "{error}");
    assert_eq!(run.fetched, 0);
    assert!(run.pins.entries().is_empty());
}

#[tokio::test]
async fn pin_without_a_terminal() {
    let fx = Fx::new();
    let run = run_pin(
        &fx,
        &pinned_action(None, false, false),
        true,
        SignatureResult::NotVerified,
        SignatureResult::NotVerified,
    )
    .await;
    let error = run.result.unwrap_err().to_string();
    assert!(
        error.contains("--trust-provider") && error.contains(DIGEST),
        "{error}"
    );
    assert!(run.asked.is_empty());
    assert_eq!(run.fetched, 0);
}

#[tokio::test]
async fn pin_signed_by_the_trusted_signer() {
    let fx = Fx::new();
    let run = run_pin(
        &fx,
        &pinned_action(None, false, false),
        false,
        SignatureResult::Verified,
        SignatureResult::NotVerified,
    )
    .await;
    assert_eq!(run.result.unwrap(), StepOutcome::Done);
    assert!(run.asked.is_empty(), "no question");
    assert_eq!(run.pins.find(ARTIFACT).unwrap().trust, Trust::HostSigner);
    assert_eq!(run.fetched, 1);
}
