//! The shared "summary, one question, save, download" step.

use std::future::Future;
use std::io::Write;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use async_trait::async_trait;
use querymt_provider_common::{DownloadProgress, HfFileRef, ProgressCallback};
use querymt_recipes::document::{Pin, Recipe};
use querymt_recipes::provider::{Pins, SignatureChecker, TrustDecision, TrustedPin, decide};
use querymt_recipes::store::{SaveOutcome, StoreError};

use super::show::{human_bytes, summary};
use super::{Env, Origin};

/// What a command wants done with a recipe before it can be used.
#[derive(Debug, Clone)]
pub struct Action {
    pub recipe: Recipe,
    pub origin: Origin,
    /// Write the recipe to the saved recipes folder.
    pub save: bool,
    /// Replace a different saved recipe with the same id.
    pub replace: bool,
    /// Files to download.
    pub download: Vec<HfFileRef>,
    /// Resolve a vLLM model's file list after confirmation.
    pub discover: bool,
    /// Ask once before doing it.
    pub ask: bool,
    /// Print the summary (when anything is saved or downloaded, or asked).
    pub show_summary: bool,
    /// The provider the recipe will run on, for the summary.
    pub provider: Option<String>,
    /// The pinned provider build the recipe runs on, when it runs on a host-added provider.
    pub pin: Option<PinAction>,
}

/// A pinned provider build to trust, fetch and load before the recipe's files (design D11).
#[derive(Debug, Clone)]
pub struct PinAction {
    /// The provider type the recipe is for (and the artifact must report).
    pub factory: String,
    pub pin: Pin,
    /// `--trust-provider`: answers the question for this digest only.
    pub trust_digest: Option<String>,
    /// A terminal can answer the question.
    pub terminal: bool,
}

/// Fetches a trusted pinned artifact: adds it to the plugin registry as a provider, loads it
/// and checks the type it reports. Tests pass a fake.
#[async_trait]
pub trait PinFetcher: Send + Sync {
    async fn fetch(&self, entry: &TrustedPin) -> Result<(), String>;
}

/// What the pin part of the step talks to.
pub struct PinIo<'a> {
    /// The signature check, which fetches no artifact.
    pub checker: &'a dyn SignatureChecker,
    pub fetcher: &'a dyn PinFetcher,
}

impl Action {
    /// Whether there is anything to save, download or trust.
    pub fn is_needed(&self) -> bool {
        self.has_files_to_do() || self.pin.is_some()
    }

    /// Whether there are files or a recipe to save (the question about them).
    fn has_files_to_do(&self) -> bool {
        self.save || self.discover || !self.download.is_empty()
    }

    /// The download size when the recipe states it.
    pub fn download_bytes(&self) -> Option<u64> {
        if self.download.is_empty() && !self.discover {
            None
        } else {
            self.recipe.model.size_bytes
        }
    }
}

/// How the step ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepOutcome {
    Done,
    /// The user answered no; nothing was saved or downloaded.
    Declined,
    /// Ctrl+C during the download.
    Interrupted,
}

/// Reads the answer to the question.
pub trait Prompter: Send {
    fn confirm(&mut self, question: &str) -> bool;
}

/// Downloads files. Dropping the returned future stops the download.
#[async_trait]
pub trait Downloader: Send + Sync {
    async fn download(
        &self,
        files: &[HfFileRef],
        revision: Option<&str>,
        total_hint: Option<u64>,
        progress: ProgressCallback,
    ) -> Result<(), String>;
}

/// The real downloader: the Hugging Face cache, through `querymt-provider-common`.
pub struct HfDownloader;

#[async_trait]
impl Downloader for HfDownloader {
    async fn download(
        &self,
        files: &[HfFileRef],
        revision: Option<&str>,
        total_hint: Option<u64>,
        progress: ProgressCallback,
    ) -> Result<(), String> {
        querymt_provider_common::download_hf_files(files, revision, total_hint, progress)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

/// Asks on stderr and reads one line from stdin.
pub struct StdinPrompter;

impl Prompter for StdinPrompter {
    fn confirm(&mut self, question: &str) -> bool {
        eprint!("{question} [y/N] ");
        let _ = std::io::stderr().flush();
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line).is_err() {
            return false;
        }
        matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
    }
}

/// Where the one-line progress is drawn. `None` without a terminal.
pub type ProgressLine = Arc<dyn Fn(&str) + Send + Sync>;

/// The real terminal display: the line is redrawn in place on stderr.
pub fn terminal_progress_line() -> ProgressLine {
    Arc::new(|text: &str| {
        eprint!("\r\x1b[2K{text}");
        let _ = std::io::stderr().flush();
    })
}

/// What the step talks to.
pub struct StepIo<'a> {
    pub err: &'a mut dyn Write,
    pub prompter: &'a mut dyn Prompter,
    pub downloader: &'a dyn Downloader,
    pub progress: Option<ProgressLine>,
    /// Needed for a recipe with a pinned provider build.
    pub pin: Option<PinIo<'a>>,
}

fn duration_text(seconds: u64) -> String {
    let (h, m, s) = (seconds / 3600, (seconds % 3600) / 60, seconds % 60);
    if h > 0 {
        format!("{h}h {m:02}m")
    } else if m > 0 {
        format!("{m}m {s:02}s")
    } else {
        format!("{s}s")
    }
}

/// The text of the progress line: bytes done of the total over all files, speed, time left.
pub fn progress_line(p: &DownloadProgress) -> String {
    let mut text = match p.bytes_total {
        Some(total) if total > 0 => format!(
            "Downloading {} / {} ({:.0}%)",
            human_bytes(p.bytes_downloaded),
            human_bytes(total),
            (p.bytes_downloaded as f64 / total as f64 * 100.0).min(100.0)
        ),
        _ => format!("Downloading {}", human_bytes(p.bytes_downloaded)),
    };
    if let Some(speed) = p.speed_bps {
        text.push_str(&format!(", {}/s", human_bytes(speed)));
    }
    if let Some(eta) = p.eta_seconds {
        text.push_str(&format!(", {} left", duration_text(eta)));
    }
    text
}

/// Print the summary, ask once, save, download. `cancel` resolves when the user interrupts
/// (Ctrl+C); it stops the download.
pub async fn run_step(
    action: &Action,
    env: &Env,
    io: &mut StepIo<'_>,
    cancel: impl Future<Output = ()>,
) -> Result<StepOutcome> {
    if !action.is_needed() {
        return Ok(StepOutcome::Done);
    }
    // The pinned build comes first: nothing is fetched or recorded until it is trusted.
    let mut trusted: Option<TrustedPin> = None;
    let mut record_trust = false;
    if let Some(pin_action) = &action.pin {
        let Some(pin_io) = io.pin.as_ref() else {
            return Err(anyhow!("cannot check the provider build's signature here"));
        };
        let mut pins = Pins::load(env.store.dir()).map_err(|e| anyhow!("{e}"))?;
        // An entry recorded under another type does not make the artifact trusted as this one.
        if pins
            .find(&pin_action.pin.artifact)
            .is_some_and(|entry| entry.factory != pin_action.factory)
        {
            pins.remove(&pin_action.pin.artifact);
        }
        match decide(&pins, &pin_action.factory, &pin_action.pin, pin_io.checker).await {
            TrustDecision::AlreadyTrusted(entry) => trusted = Some(entry),
            TrustDecision::TrustedByHostSigner(entry) => {
                trusted = Some(entry);
                record_trust = true;
            }
            TrustDecision::NeedsConfirmation(confirmation) => {
                let digest = confirmation.digest.clone();
                match &pin_action.trust_digest {
                    Some(given) if given.eq_ignore_ascii_case(&digest) => {}
                    Some(given) => {
                        return Err(anyhow!(
                            "`--trust-provider {given}` does not match the digest the recipe pins ({digest}); nothing was fetched"
                        ));
                    }
                    None if !pin_action.terminal => {
                        return Err(anyhow!(
                            "recipe `{}` needs the provider build {} ({digest}), which is not trusted, and there is no terminal to ask on: pass `--trust-provider {digest}`",
                            action.recipe.id,
                            confirmation.artifact
                        ));
                    }
                    None => {
                        let _ = writeln!(
                            io.err,
                            "The recipe runs on a provider build that is not trusted yet:\n  Artifact: {}\n  Digest:   {digest}\n  {}",
                            confirmation.artifact,
                            confirmation.describe()
                        );
                        // `--yes` does not answer this one.
                        if !io
                            .prompter
                            .confirm("Trust this provider build and load it?")
                        {
                            let _ = writeln!(io.err, "Nothing was fetched or recorded.");
                            return Ok(StepOutcome::Declined);
                        }
                    }
                }
                trusted = Some(confirmation.entry);
                record_trust = true;
            }
        }
    }
    if action.show_summary {
        let _ = writeln!(
            io.err,
            "{}",
            summary(
                &action.recipe,
                &action.origin,
                action.download_bytes(),
                action.provider.as_deref()
            )
        );
    }
    if action.ask && action.has_files_to_do() {
        let what = match (action.save, action.download.is_empty() && !action.discover) {
            (true, false) => "Save this recipe and download its files?",
            (true, true) => "Save this recipe?",
            _ => "Download its files?",
        };
        if !io.prompter.confirm(what) {
            let _ = writeln!(io.err, "Nothing was saved or downloaded.");
            return Ok(StepOutcome::Declined);
        }
    }
    if action.save {
        match env.store.save(&action.recipe, action.replace) {
            Ok(SaveOutcome::Created) => {
                let _ = writeln!(io.err, "Saved recipe `{}`.", action.recipe.id);
            }
            Ok(SaveOutcome::Replaced) => {
                let _ = writeln!(io.err, "Replaced recipe `{}`.", action.recipe.id);
            }
            Ok(SaveOutcome::Unchanged) => {}
            Err(StoreError::Exists(id)) => {
                return Err(anyhow!(
                    "a different recipe with the id `{id}` is already saved; use `qmt recipes add --replace` to replace it"
                ));
            }
            Err(e) => return Err(anyhow!("{e}")),
        }
    }
    if let (Some(entry), Some(pin_io)) = (&trusted, io.pin.as_ref()) {
        if record_trust {
            let mut pins = Pins::load(env.store.dir()).map_err(|e| anyhow!("{e}"))?;
            pins.trust(entry.clone());
            pins.save(env.store.dir())
                .map_err(|e| anyhow!("could not record the trust: {e}"))?;
            let _ = writeln!(io.err, "Trusted provider build {}.", entry.artifact);
        }
        let _ = writeln!(io.err, "Fetching the provider build {} ...", entry.artifact);
        pin_io
            .fetcher
            .fetch(entry)
            .await
            .map_err(|e| anyhow!("the provider build could not be used: {e}"))?;
    }
    if action.discover {
        return run_vllm_download(action, env, io, cancel).await;
    }
    if action.download.is_empty() {
        return Ok(StepOutcome::Done);
    }

    let terminal = io.progress.clone();
    if terminal.is_none() {
        let _ = writeln!(
            io.err,
            "Downloading {} file(s) from Hugging Face ...",
            action.download.len()
        );
    }
    let callback: ProgressCallback = match terminal.clone() {
        Some(draw) => Box::new(move |p| draw(&progress_line(&p))),
        None => Box::new(|_| {}),
    };
    // Each reference names the revision it is fetched at (`files::download_refs_at`): the
    // recipe's, or none for a provider build that fetches at the repository's default.
    let hint = action.recipe.model.size_bytes;
    let download = io
        .downloader
        .download(&action.download, None, hint, callback);
    tokio::pin!(download);
    tokio::pin!(cancel);
    let result = tokio::select! {
        result = &mut download => Some(result),
        () = &mut cancel => None,
    };
    if terminal.is_some() {
        let _ = writeln!(io.err);
    }
    match result {
        None => {
            let _ = writeln!(io.err, "Download interrupted.");
            Ok(StepOutcome::Interrupted)
        }
        Some(Ok(())) => {
            if terminal.is_none() {
                let _ = writeln!(io.err, "Download finished.");
            }
            Ok(StepOutcome::Done)
        }
        Some(Err(e)) => Err(anyhow!("the download failed: {e}")),
    }
}

async fn run_vllm_download(
    action: &Action,
    env: &Env,
    io: &mut StepIo<'_>,
    cancel: impl Future<Output = ()>,
) -> Result<StepOutcome> {
    use querymt_recipes::{files::discover_vllm_download, machine::free_disk_bytes};

    let _ = writeln!(io.err, "Discovering files from Hugging Face ...");
    let terminal = io.progress.clone();
    let report = || -> ProgressCallback {
        match terminal.clone() {
            Some(draw) => Box::new(move |p| draw(&progress_line(&p))),
            None => Box::new(|_| {}),
        }
    };
    let download = async {
        let plan = discover_vllm_download(&action.recipe, &env.cache_root, report()).await?;
        if let Some(plan) = &plan {
            if let Some(free) = free_disk_bytes(&env.cache_root)
                && free < plan.bytes
            {
                return Err(format!(
                    "not enough disk space: {} bytes needed, {free} free",
                    plan.bytes
                ));
            }
            if !plan.missing.is_empty() {
                if terminal.is_none() {
                    let _ = writeln!(
                        io.err,
                        "Downloading {} file(s) from Hugging Face ...",
                        plan.missing.len()
                    );
                }
                io.downloader
                    .download(
                        &plan.missing,
                        None,
                        Some(plan.bytes),
                        plan.transfer_progress(report()),
                    )
                    .await?;
            }
        }
        Ok::<_, String>(plan)
    };
    let result = tokio::select! {
        biased;
        () = cancel => None,
        result = download => Some(result),
    };
    if terminal.is_some() {
        let _ = writeln!(io.err);
    }
    match result {
        None => {
            let _ = writeln!(io.err, "Download interrupted.");
            Ok(StepOutcome::Interrupted)
        }
        Some(Ok(plan)) => {
            if let Some(plan) = plan {
                plan.finish(&env.cache_root)
                    .map_err(|e| anyhow!("the download failed: {e}"))?;
            }
            if terminal.is_none() {
                let _ = writeln!(io.err, "Download finished.");
            }
            Ok(StepOutcome::Done)
        }
        Some(Err(e)) => Err(anyhow!("the download failed: {e}")),
    }
}

pub async fn ctrl_c() {
    let _ = tokio::signal::ctrl_c().await;
}
