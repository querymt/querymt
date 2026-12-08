//! The shared "summary, one question, save, download" step.

use std::future::Future;
use std::io::Write;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use async_trait::async_trait;
use querymt_provider_common::{DownloadProgress, HfFileRef, ProgressCallback};
use querymt_recipes::document::Recipe;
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
    /// Ask once before doing it.
    pub ask: bool,
    /// Print the summary (when anything is saved or downloaded, or asked).
    pub show_summary: bool,
}

impl Action {
    /// Whether there is anything to save or download.
    pub fn is_needed(&self) -> bool {
        self.save || !self.download.is_empty()
    }

    /// The download size when the recipe states it.
    pub fn download_bytes(&self) -> Option<u64> {
        if self.download.is_empty() {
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
    if action.show_summary {
        let _ = writeln!(
            io.err,
            "{}",
            summary(&action.recipe, &action.origin, action.download_bytes())
        );
    }
    if action.ask {
        let what = match (action.save, action.download.is_empty()) {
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
    let revision = action.recipe.model.revision.clone();
    let hint = action.recipe.model.size_bytes;
    let download = io
        .downloader
        .download(&action.download, revision.as_deref(), hint, callback);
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

/// Resolves on Ctrl+C.
pub async fn ctrl_c() {
    let _ = tokio::signal::ctrl_c().await;
}
