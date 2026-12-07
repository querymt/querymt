use querymt_agent_core::session::domain::RevertState;
use querymt_agent_core::session::store::{CustomModel, LLMConfig, RemoteSessionBookmark};
use std::path::PathBuf;
use time::OffsetDateTime;

pub(super) fn parse_llm_params(params: &str) -> Result<Option<serde_json::Value>, rusqlite::Error> {
    if params.trim().is_empty() {
        return Ok(None);
    }
    let value: serde_json::Value = serde_json::from_str(params).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })?;
    if value.as_object().is_none_or(|obj| obj.is_empty()) {
        Ok(None)
    } else {
        Ok(Some(value))
    }
}

pub(super) fn parse_llm_config_row(row: &rusqlite::Row<'_>) -> Result<LLMConfig, rusqlite::Error> {
    let params_str: String = row.get(4)?;
    Ok(LLMConfig {
        id: row.get(0)?,
        name: row.get(1)?,
        provider: row.get(2)?,
        model: row.get(3)?,
        protocol: String::new(),
        endpoint: String::new(),
        params: parse_llm_params(&params_str)?,
        created_at: row.get::<_, Option<String>>(5)?.and_then(|s| {
            OffsetDateTime::parse(&s, &time::format_description::well_known::Rfc3339).ok()
        }),
        updated_at: row.get::<_, Option<String>>(6)?.and_then(|s| {
            OffsetDateTime::parse(&s, &time::format_description::well_known::Rfc3339).ok()
        }),
        provider_node_id: None,
    })
}

fn parse_rfc3339(text: String) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(&text, &time::format_description::well_known::Rfc3339).ok()
}

/// A `revert_states` row read as `public_id, message_id, snapshot_id,
/// backend_id, workspace_root, created_at, restore_failed`, the first column
/// being `first`.
pub(super) fn parse_revert_state_row(
    row: &rusqlite::Row<'_>,
    first: usize,
    session_id: &str,
) -> Result<RevertState, rusqlite::Error> {
    let created_at_str: String = row.get(first + 5)?;
    Ok(RevertState {
        public_id: row.get(first)?,
        session_id: session_id.to_string(),
        message_id: row.get(first + 1)?,
        snapshot_id: querymt_agent_core::snapshot_id::SnapshotId::from(
            row.get::<_, String>(first + 2)?,
        ),
        backend_id: row.get(first + 3)?,
        workspace_root: row.get::<_, Option<String>>(first + 4)?.map(PathBuf::from),
        restore_failed: row.get(first + 6)?,
        created_at: OffsetDateTime::parse(
            &created_at_str,
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap_or_else(|_| OffsetDateTime::now_utc()),
    })
}

/// A `remote_session_bookmarks` row read as `session_id, node_id, peer_label,
/// cwd, created_at, title, fork_origin`, the first column being `first`.
pub(super) fn parse_bookmark_row(
    row: &rusqlite::Row<'_>,
    first: usize,
) -> Result<RemoteSessionBookmark, rusqlite::Error> {
    Ok(RemoteSessionBookmark {
        session_id: row.get(first)?,
        node_id: row.get(first + 1)?,
        peer_label: row.get(first + 2)?,
        cwd: row.get(first + 3)?,
        created_at: row.get(first + 4)?,
        title: row.get(first + 5)?,
        fork_origin: row
            .get::<_, Option<String>>(first + 6)?
            .and_then(|origin| origin.parse().ok()),
    })
}

/// A `custom_models` row read as `provider, model_id, display_name,
/// config_json, source_type, source_ref, family, quant, created_at,
/// updated_at`.
pub(super) fn parse_custom_model_row(
    row: &rusqlite::Row<'_>,
) -> Result<CustomModel, rusqlite::Error> {
    let config_json: String = row.get(3)?;
    let config_json = serde_json::from_str(&config_json).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(CustomModel {
        provider: row.get(0)?,
        model_id: row.get(1)?,
        display_name: row.get(2)?,
        config_json,
        source_type: row.get(4)?,
        source_ref: row.get(5)?,
        family: row.get(6)?,
        quant: row.get(7)?,
        created_at: row.get::<_, String>(8).ok().and_then(parse_rfc3339),
        updated_at: row.get::<_, String>(9).ok().and_then(parse_rfc3339),
    })
}
