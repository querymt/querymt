//! Exact session lookup and optional turn excerpts.

use serde::{Deserialize, Serialize};

pub const LOOKUP_METHOD: &str = "querymt/session/lookup";
pub const MAX_LOOKUP_IDS: usize = 64;

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LookupRequest {
    pub session_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_last_turn: bool,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct LookupResponse {
    pub sessions: Vec<LookupEntry>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LookupEntry {
    pub session_id: String,
    #[serde(flatten)]
    pub result: LookupResult,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum LookupResult {
    Found {
        #[serde(flatten)]
        metadata: ReferenceMetadata,
        // Missing means the caller did not ask; null means no preview available.
        #[serde(
            rename = "lastTurn",
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present_preview"
        )]
        last_turn: Option<Option<TurnPreview>>,
        #[serde(
            rename = "glanceStatus",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        glance_status: Option<Box<GlanceStatus>>,
    },
    NotFound,
    Ambiguous,
}

fn present_preview<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Option<TurnPreview>>, D::Error> {
    Option::deserialize(d).map(Some)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferenceMetadata {
    pub title: Option<String>,
    pub cwd: Option<String>,
    #[serde(flatten)]
    pub location: ReferenceLocation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_origin: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "location", rename_all = "camelCase")]
pub enum ReferenceLocation {
    Local,
    Remote { owner: ReferenceOwner },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferenceOwner {
    pub node_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// A read-only snapshot for an intentional hover. Neither field requires a loaded session.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionGlance {
    pub status: GlanceStatus,
    pub last_turn: Option<TurnPreview>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GlanceStatus {
    pub lifecycle: Option<GlanceLifecycle>,
    /// Null means unknown; a known empty plan has total zero.
    pub tasks: Option<GlanceTasks>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct GlanceLifecycle {
    pub archived: bool,
    pub resolved: bool,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
pub struct GlanceTasks {
    pub done: u32,
    pub active: u32,
    pub total: u32,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnPreview {
    pub completed_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_excerpt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_excerpt: Option<String>,
}
