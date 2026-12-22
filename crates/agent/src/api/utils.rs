//! Shared utility functions for the simple API

use crate::acp::protocol::{ContentBlock, PromptRequest, TextContent};
use crate::agent::AgentRuntime;
use crate::events::{RunOutcome, StopType};
use crate::send_agent::SendAgent;
use anyhow::{Result, anyhow};
#[cfg(feature = "plugin-loaders")]
use querymt::dynamic::PluginRegistryDynamicExt;
use querymt::plugin::host::PluginRegistry;
use std::path::PathBuf;

/// Converts a path to an absolute path, canonicalizing if it exists
pub(super) fn to_absolute_path(path: PathBuf) -> Result<PathBuf> {
    if path.is_absolute() {
        path.canonicalize()
            .map_err(|e| anyhow!("Failed to canonicalize path {:?}: {}", path, e))
    } else {
        std::env::current_dir()
            .map_err(|e| anyhow!("Failed to get current directory: {}", e))?
            .join(&path)
            .canonicalize()
            .map_err(|e| anyhow!("Failed to canonicalize path {:?}: {}", path, e))
    }
}

pub(super) async fn default_registry() -> Result<PluginRegistry> {
    // Best-effort bootstrap of provider metadata used by plugin initialization paths.
    if let Err(err) = querymt::providers::update_providers_if_stale().await {
        log::warn!("Failed to update providers metadata cache: {}", err);
    }

    let cfg_path = querymt_utils::providers::get_providers_config(None).await?;
    #[cfg(feature = "plugin-loaders")]
    {
        PluginRegistry::from_path(&cfg_path)
            .map(|registry| registry.with_dynamic_loaders())
            .map_err(|e| anyhow!("Failed to load plugin registry: {}", e))
    }

    #[cfg(not(feature = "plugin-loaders"))]
    {
        PluginRegistry::from_path(&cfg_path)
            .map_err(|e| anyhow!("Failed to load plugin registry: {}", e))
    }
}

/// Send `prompt` to a session and return the text its run ended with. See
/// [`AgentSession::chat`](super::session::AgentSession::chat).
pub(super) async fn chat(agent: &AgentRuntime, session_id: &str, prompt: &str) -> Result<String> {
    let request = PromptRequest::new(
        session_id.to_string(),
        vec![ContentBlock::Text(TextContent::new(prompt))],
    );
    let response = agent
        .prompt(request)
        .await
        .map_err(|e| anyhow!(e.to_string()))?;
    let (outcome, text) = querymt_agent_core::meta::run_outcome(&response).ok_or_else(|| {
        anyhow!("the node that hosts the session did not report how the run ended; it may run an older version")
    })?;
    match outcome {
        RunOutcome::Completed => Ok(text),
        // What a declined reply had said is to be discarded.
        RunOutcome::Stopped {
            stop_type: StopType::ContentFilter,
            ..
        } => Err(outcome.into()),
        _ if text.is_empty() => Err(outcome.into()),
        _ => {
            let message = format!("{outcome}. The last reply was: {text}");
            Err(anyhow::Error::new(outcome).context(message))
        }
    }
}
