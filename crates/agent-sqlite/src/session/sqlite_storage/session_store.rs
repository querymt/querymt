use crate::error::{SqliteResultExt, session_db_error};
use async_trait::async_trait;
use querymt::LLMParams;
use querymt::chat::ChatRole;
use rusqlite::{OptionalExtension, params, params_from_iter};
use std::path::{Path, PathBuf};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::session::repo_artifact::SqliteArtifactRepository;
use crate::session::repo_decision::SqliteDecisionRepository;
use crate::session::repo_delegation::SqliteDelegationRepository;
use crate::session::repo_intent::SqliteIntentRepository;
use crate::session::repo_progress::SqliteProgressRepository;
use crate::session::repo_session::SqliteSessionRepository;
use crate::session::repo_task::{SqliteTaskRepository, map_task_row};
use querymt_agent_core::agent_mode::AgentMode;
use querymt_agent_core::model::{AgentMessage, MessagePart};
use querymt_agent_core::session::domain::{
    Alternative, AlternativeStatus, Artifact, Decision, DecisionStatus, Delegation,
    DelegationStatus, ForkInfo, ForkOrigin, ForkPointType, IntentSnapshot, ProgressEntry,
    ProgressKind, RevertState, Task, TaskKind, TaskStatus,
};
use querymt_agent_core::session::error::{SessionError, SessionResult};
use querymt_agent_core::session::lifecycle::{SessionLifecycle, SessionLifecyclePatch};
use querymt_agent_core::session::repository::{
    ArtifactRepository, DecisionRepository, DelegationRepository, IntentRepository,
    ProgressRepository, SessionRepository, TaskRepository,
};
use querymt_agent_core::session::store::{
    CustomModel, DelegateAssignmentWrite, DelegateAssignments, GeneratedTitleMode, LLMConfig,
    RemoteSessionBookmark, Session, SessionExecutionConfig, SessionStore, SessionTitleMutation,
    SessionTitleState, TaskPatch, extract_llm_config_values,
};
use querymt_agent_core::session_control::{SessionControlState, SessionModelBinding};
use std::collections::{HashMap, HashSet};

use super::SqliteStorage;
use super::row_parsers::{parse_llm_config_row, parse_llm_params};
use querymt_agent_core::events::AgentEventKind;
use querymt_agent_core::session::prompt_records::UserPromptRecord;
use tracing::Instrument;

/// Messages of a session in history order. `id` is insertion order, so it
/// breaks ties between messages stored in the same second.
pub(super) const HISTORY_MESSAGES_SQL: &str = "SELECT id, public_id, role, created_at, parent_message_id, source_provider, source_model FROM messages WHERE session_id = ? ORDER BY created_at, id";

/// All parts of a session, walked per message through `idx_message_parts_message`.
pub(super) const HISTORY_PARTS_SQL: &str = "SELECT message_id, content_json FROM message_parts WHERE message_id IN (SELECT id FROM messages WHERE session_id = ?) ORDER BY message_id, sort_order";

/// Prompt and steering records with their position in history order.
///
/// The `part_type IN ('prompt', 'steering')` term must stay textually identical
/// to the predicate of `idx_message_parts_prompt` for SQLite to use that index.
/// `?1` is the internal session id, `?2` is NULL (all) or a JSON array of
/// message public ids.
pub(super) const USER_PROMPTS_SQL: &str = "WITH ordered AS (
  SELECT id, ROW_NUMBER() OVER (ORDER BY created_at, id) - 1 AS ord
  FROM messages WHERE session_id = ?1)
SELECT m.public_id, o.ord, m.created_at, p.content_json
FROM ordered o
JOIN messages m ON m.id = o.id
JOIN message_parts p ON p.id = (
  SELECT id FROM message_parts
  WHERE message_id = m.id AND part_type IN ('prompt', 'steering')
  ORDER BY sort_order LIMIT 1)
WHERE ?2 IS NULL OR m.public_id IN (SELECT value FROM json_each(?2))
ORDER BY o.ord";

fn read_title_message_text(
    stmt: &mut rusqlite::Statement<'_>,
    id: i64,
    kind: &str,
    limit: usize,
) -> rusqlite::Result<String> {
    let mut rows = stmt.query(params![id, kind, limit as i64])?;
    let mut result = String::new();
    let mut remaining = limit;
    while let Some(row) = rows.next()? {
        let fragment = row.get_ref(0)?.as_str()?.trim();
        if fragment.is_empty() || remaining == 0 {
            continue;
        }
        if !result.is_empty() {
            if remaining == 1 {
                break;
            }
            result.push('\n');
            remaining -= 1;
        }
        for c in fragment.chars().take(remaining) {
            result.push(c);
            remaining -= 1;
        }
        if remaining == 0 {
            break;
        }
    }
    Ok(result)
}

fn read_delegate_assignments(
    conn: &rusqlite::Connection,
    session_id: &str,
) -> SessionResult<(i64, DelegateAssignments)> {
    let row = conn
        .query_row(
            "SELECT s.id, d.revision FROM sessions s
             LEFT JOIN session_delegate_assignments d ON d.session_id = s.id
             WHERE s.public_id = ?1",
            [session_id],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<i64>>(1)?)),
        )
        .optional()
        .db()?;
    let (id, revision) = row.ok_or_else(|| SessionError::SessionNotFound(session_id.to_owned()))?;
    let revision = u64::try_from(revision.unwrap_or(0))
        .map_err(|_| SessionError::Other("Negative delegate assignment revision".into()))?;
    let mut stmt = conn
        .prepare(
            "SELECT agent_id, model_id, provider_node_id, reasoning_effort
         FROM session_delegate_assignment_overrides WHERE session_id = ?1",
        )
        .db()?;
    let rows = stmt
        .query_map([id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
            ))
        })
        .db()?;
    let mut overrides = std::collections::BTreeMap::new();
    let mut reasoning_overrides = std::collections::BTreeMap::new();
    for row in rows {
        let (agent_id, model_id, node_id, reasoning_effort) = row.db()?;
        if model_id.is_none() && (node_id.is_some() || reasoning_effort.is_none()) {
            return Err(SessionError::Other(
                "Invalid delegate assignment row".into(),
            ));
        }
        if let Some(model_id) = model_id {
            overrides.insert(
                agent_id.clone(),
                querymt_agent_core::delegation::model_overrides::DelegateModelOverride {
                    model_id,
                    node_id,
                },
            );
        }
        if let Some(reasoning_effort) = reasoning_effort {
            let reasoning_effort = reasoning_effort
                .parse()
                .map_err(|error: String| {
                    rusqlite::Error::FromSqlConversionFailure(
                        3,
                        rusqlite::types::Type::Text,
                        Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, error)),
                    )
                })
                .db()?;
            reasoning_overrides.insert(agent_id, reasoning_effort);
        }
    }
    validate_delegate_assignments(&overrides, &reasoning_overrides, SessionError::Other)?;
    Ok((
        id,
        DelegateAssignments {
            revision,
            overrides,
            reasoning_overrides,
        },
    ))
}

fn validate_delegate_assignments(
    overrides: &std::collections::BTreeMap<
        String,
        querymt_agent_core::delegation::model_overrides::DelegateModelOverride,
    >,
    reasoning_overrides: &std::collections::BTreeMap<
        String,
        querymt_agent_core::delegation::model_overrides::DelegateReasoningEffort,
    >,
    error: impl Fn(String) -> SessionError,
) -> SessionResult<()> {
    for (agent_id, model) in overrides {
        if agent_id.is_empty()
            || agent_id.trim() != agent_id
            || model.model_id.is_empty()
            || model.model_id.trim() != model.model_id
            || model
                .node_id
                .as_ref()
                .is_some_and(|node_id| node_id.is_empty() || node_id.trim() != node_id)
        {
            return Err(error("Invalid delegate assignment identity".into()));
        }
    }
    if reasoning_overrides
        .keys()
        .any(|agent_id| agent_id.is_empty() || agent_id.trim() != agent_id)
    {
        return Err(error(
            "Invalid delegate reasoning assignment identity".into(),
        ));
    }
    Ok(())
}

fn insert_intent_snapshot(
    conn: &rusqlite::Connection,
    mut snapshot: IntentSnapshot,
) -> rusqlite::Result<IntentSnapshot> {
    let created_at = snapshot
        .created_at
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default();
    conn.execute(
        "INSERT INTO intent_snapshots (session_id, task_id, summary, constraints, next_step_hint, revision, source, source_ref, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        params![
            snapshot.session_id,
            snapshot.task_id,
            &snapshot.summary,
            &snapshot.constraints,
            &snapshot.next_step_hint,
            snapshot.revision as i64,
            &snapshot.source,
            &snapshot.source_ref,
            created_at,
        ],
    )?;
    snapshot.id = conn.last_insert_rowid();

    crate::session::schema::refresh_session_fts(conn, snapshot.session_id)?;

    Ok(snapshot)
}

/// An `event_journal` row copied into a fork.
struct JournalRow {
    timestamp: i64,
    origin: String,
    source_node: Option<String>,
    kind: String,
    payload_json: String,
}

fn map_task_lifecycle_error(error: SessionError) -> SessionError {
    match error {
        e if e.db_message_contains("revision_conflict") => {
            SessionError::InvalidOperation("task revision conflict".to_string())
        }
        e if e.db_message_contains("invalid_task_transition") => {
            SessionError::InvalidOperation("invalid task status transition".to_string())
        }
        e if e.db_message_contains("current_task_conflict") => {
            SessionError::InvalidOperation("a different current task already exists".to_string())
        }
        ref e @ SessionError::Database(_) if e.is_no_rows() => {
            SessionError::TaskNotFound("task is not owned by this session".to_string())
        }
        other => other,
    }
}

fn encode_peer_session_origin(
    origin: querymt_agent_core::session::domain_schedule::ScheduleOrigin,
) -> SessionResult<String> {
    use querymt_agent_core::session::domain_schedule::ScheduleOrigin;
    if !matches!(origin, ScheduleOrigin::Peer { .. }) {
        return Err(SessionError::InvalidOperation(
            "authenticated peer origin required".into(),
        ));
    }
    serde_json::to_string(&origin).map_err(|err| SessionError::InvalidOperation(err.to_string()))
}

#[async_trait]
impl SessionStore for SqliteStorage {
    async fn create_session(
        &self,
        name: Option<String>,
        cwd: Option<std::path::PathBuf>,
        parent_session_id: Option<String>,
        fork_origin: Option<ForkOrigin>,
    ) -> SessionResult<Session> {
        let repo = SqliteSessionRepository::new(self.conn.clone());
        repo.create_session(name, cwd, parent_session_id, fork_origin)
            .await
    }

    async fn get_session(&self, session_id: &str) -> SessionResult<Option<Session>> {
        let repo = SqliteSessionRepository::new(self.conn.clone());
        repo.get_session(session_id).await
    }

    fn supports_session_lifecycle(&self) -> bool {
        true
    }

    async fn get_session_lifecycle(&self, session_id: &str) -> SessionResult<SessionLifecycle> {
        let mut lifecycles = self
            .get_session_lifecycles(&[session_id.to_owned()])
            .await?;
        lifecycles
            .remove(session_id)
            .ok_or_else(|| SessionError::SessionNotFound(session_id.to_owned()))
    }

    async fn patch_session_lifecycle(
        &self,
        session_id: &str,
        patch: &SessionLifecyclePatch,
    ) -> SessionResult<SessionLifecycle> {
        patch.validate()?;
        let session_id = session_id.to_owned();
        let patch = patch.clone();
        self.run_blocking_session(move |conn| {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .db()?;
            let internal_id: Option<i64> = tx
                .query_row(
                    "SELECT id FROM sessions WHERE public_id = ?1",
                    params![session_id],
                    |row| row.get(0),
                )
                .optional()
                .db()?;
            let Some(internal_id) = internal_id else {
                return Err(SessionError::SessionNotFound(session_id));
            };

            let now = if patch.resolved == Some(true) || patch.archived == Some(true) {
                Some(
                    OffsetDateTime::now_utc()
                        .format(&time::format_description::well_known::Rfc3339)
                        .map_err(|error| SessionError::SerializationError(error.to_string()))?,
                )
            } else {
                None
            };
            let resolved = patch
                .resolved
                .map(|value| if value { 1_i64 } else { 0_i64 });
            let archived = patch
                .archived
                .map(|value| if value { 1_i64 } else { 0_i64 });
            tx.execute(
                "INSERT INTO session_lifecycle (session_id, resolved_at, archived_at)
                 VALUES (?1, CASE WHEN ?2 = 1 THEN ?3 ELSE NULL END,
                         CASE WHEN ?4 = 1 THEN ?5 ELSE NULL END)
                 ON CONFLICT(session_id) DO UPDATE SET
                     resolved_at = CASE
                         WHEN ?2 IS NULL THEN session_lifecycle.resolved_at
                         WHEN ?2 = 0 THEN NULL
                         WHEN session_lifecycle.resolved_at IS NULL THEN ?3
                         ELSE session_lifecycle.resolved_at
                     END,
                     archived_at = CASE
                         WHEN ?4 IS NULL THEN session_lifecycle.archived_at
                         WHEN ?4 = 0 THEN NULL
                         WHEN session_lifecycle.archived_at IS NULL THEN ?5
                         ELSE session_lifecycle.archived_at
                     END",
                params![internal_id, resolved, now, archived, now],
            )
            .db()?;

            let lifecycle = tx
                .query_row(
                    "SELECT s.public_id, l.resolved_at, l.archived_at
                 FROM sessions s JOIN session_lifecycle l ON l.session_id = s.id
                 WHERE s.id = ?1",
                    params![internal_id],
                    |row| {
                        let session_id: String = row.get(0)?;
                        let resolved_at: Option<String> = row.get(1)?;
                        let archived_at: Option<String> = row.get(2)?;
                        Ok(SessionLifecycle {
                            session_id,
                            resolved: resolved_at.is_some(),
                            archived: archived_at.is_some(),
                            resolved_at,
                            archived_at,
                        })
                    },
                )
                .db()?;
            tx.commit().db()?;
            Ok(lifecycle)
        })
        .await
    }

    async fn get_session_lifecycles(
        &self,
        session_ids: &[String],
    ) -> SessionResult<HashMap<String, SessionLifecycle>> {
        if session_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let session_ids = session_ids.to_vec();
        self.run_blocking_session(move |conn| {
            let mut lifecycles = HashMap::with_capacity(session_ids.len());
            for chunk in session_ids.chunks(500) {
                let placeholders = std::iter::repeat_n("?", chunk.len())
                    .collect::<Vec<_>>()
                    .join(",");
                let mut stmt = conn
                    .prepare(&format!(
                        "SELECT s.public_id, l.resolved_at, l.archived_at
                     FROM sessions s LEFT JOIN session_lifecycle l ON l.session_id = s.id
                     WHERE s.public_id IN ({placeholders})"
                    ))
                    .db()?;
                let rows = stmt
                    .query_map(params_from_iter(chunk.iter()), |row| {
                        let session_id: String = row.get(0)?;
                        let resolved_at: Option<String> = row.get(1)?;
                        let archived_at: Option<String> = row.get(2)?;
                        Ok(SessionLifecycle {
                            session_id,
                            resolved: resolved_at.is_some(),
                            archived: archived_at.is_some(),
                            resolved_at,
                            archived_at,
                        })
                    })
                    .db()?;
                for row in rows {
                    let lifecycle = row.db()?;
                    lifecycles.insert(lifecycle.session_id.clone(), lifecycle);
                }
            }
            if let Some(missing_id) = session_ids.iter().find(|id| !lifecycles.contains_key(*id)) {
                return Err(SessionError::SessionNotFound(missing_id.clone()));
            }
            Ok(lifecycles)
        })
        .await
    }

    fn supports_session_pins(&self) -> bool {
        true
    }

    async fn set_session_pinned(
        &self,
        session_id: &str,
        pinned: bool,
    ) -> SessionResult<(querymt_agent_core::session::store::SessionPin, bool)> {
        let session_id = session_id.to_owned();
        self.run_blocking_session(move |conn| {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .db()?;
            let internal_id: Option<i64> = tx
                .query_row(
                    "SELECT id FROM sessions WHERE public_id = ?1",
                    params![session_id],
                    |row| row.get(0),
                )
                .optional()
                .db()?;
            let Some(internal_id) = internal_id else {
                return Err(SessionError::SessionNotFound(session_id));
            };

            let changed = if pinned {
                let pinned_at = OffsetDateTime::now_utc()
                    .format(&time::format_description::well_known::Rfc3339)
                    .map_err(|error| SessionError::SerializationError(error.to_string()))?;
                tx.execute(
                    "INSERT OR IGNORE INTO session_pins (session_id, pinned_at) VALUES (?1, ?2)",
                    params![internal_id, pinned_at],
                )
                .db()?
            } else {
                tx.execute(
                    "DELETE FROM session_pins WHERE session_id = ?1",
                    params![internal_id],
                )
                .db()?
            } > 0;
            let pinned_at = tx
                .query_row(
                    "SELECT pinned_at FROM session_pins WHERE session_id = ?1",
                    params![internal_id],
                    |row| row.get(0),
                )
                .optional()
                .db()?;
            tx.commit().db()?;
            Ok((
                querymt_agent_core::session::store::SessionPin {
                    session_id,
                    pinned,
                    pinned_at,
                },
                changed,
            ))
        })
        .await
    }

    async fn get_session_pins(
        &self,
        session_ids: &[String],
    ) -> SessionResult<HashMap<String, querymt_agent_core::session::store::SessionPin>> {
        if session_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let session_ids = session_ids.to_vec();
        self.run_blocking_session(move |conn| {
            let mut pins = HashMap::with_capacity(session_ids.len());
            for chunk in session_ids.chunks(500) {
                let placeholders = std::iter::repeat_n("?", chunk.len())
                    .collect::<Vec<_>>()
                    .join(",");
                let mut stmt = conn
                    .prepare(&format!(
                        "SELECT s.public_id, p.pinned_at
                     FROM sessions s LEFT JOIN session_pins p ON p.session_id = s.id
                     WHERE s.public_id IN ({placeholders})"
                    ))
                    .db()?;
                let rows = stmt
                    .query_map(params_from_iter(chunk.iter()), |row| {
                        let session_id: String = row.get(0)?;
                        let pinned_at: Option<String> = row.get(1)?;
                        Ok(querymt_agent_core::session::store::SessionPin {
                            session_id,
                            pinned: pinned_at.is_some(),
                            pinned_at,
                        })
                    })
                    .db()?;
                for row in rows {
                    let pin = row.db()?;
                    pins.insert(pin.session_id.clone(), pin);
                }
            }
            if let Some(missing_id) = session_ids.iter().find(|id| !pins.contains_key(*id)) {
                return Err(SessionError::SessionNotFound(missing_id.clone()));
            }
            Ok(pins)
        })
        .await
    }

    async fn set_session_name(
        &self,
        session_id: &str,
        name: Option<String>,
    ) -> SessionResult<String> {
        let repo = SqliteSessionRepository::new(self.conn.clone());
        repo.set_session_name(session_id, name).await
    }

    fn supports_session_titles(&self) -> bool {
        true
    }

    async fn recent_session_title_text(
        &self,
        session_id: &str,
    ) -> SessionResult<Vec<(ChatRole, String)>> {
        let session = self.resolve_session_internal_id(session_id).await?;
        self.run_blocking(move |conn| {
            // The newest successful undo hides its target prompt and everything after it,
            // even before the next prompt physically rewinds the stored history.
            let tx = conn.transaction()?;
            let frontier = tx
                .query_row(
                    "SELECT m.id FROM revert_states r LEFT JOIN messages m
                       ON m.public_id = r.message_id AND m.session_id = r.session_id
                     WHERE r.session_id = ? AND NOT r.restore_failed ORDER BY r.id DESC LIMIT 1",
                    [session],
                    |row| row.get::<_, Option<i64>>(0),
                )
                .optional()?;
            if frontier == Some(None) {
                // A rewind may already have removed the frontier but not its frame.
                return Ok(Vec::new());
            }
            // Plain user text is a prompt only in sessions that predate prompt parts. Newer
            // sessions use it for injected run input such as delegation wait results. The
            // oldest user text or prompt message decides, so this reads from the session start.
            let legacy: bool = tx.query_row(
                "SELECT NOT EXISTS (SELECT 1 FROM message_parts WHERE part_type = 'prompt'
                   AND message_id = (SELECT m.id FROM messages m
                     WHERE m.session_id = ?1 AND m.role = 'User'
                       AND EXISTS (SELECT 1 FROM message_parts p WHERE p.message_id = m.id
                                   AND p.part_type IN ('prompt','text'))
                     ORDER BY m.created_at, m.id LIMIT 1))",
                [session],
                |row| row.get(0),
            )?;
            let mut messages = tx.prepare(
                "SELECT id, role FROM messages
                 WHERE session_id = ?1 AND (?2 IS NULL OR id < ?2)
                 ORDER BY created_at DESC, id DESC LIMIT 128",
            )?;
            let mut kind = tx.prepare(
                "SELECT CASE
                   WHEN EXISTS (SELECT 1 FROM message_parts WHERE message_id = ?1
                                AND part_type = 'compaction_request') THEN 'boundary'
                   WHEN ?2 = 'User' AND EXISTS (SELECT 1 FROM message_parts WHERE message_id = ?1
                                AND (part_type = 'prompt' OR (?3 AND part_type = 'text')))
                        THEN 'prompt'
                   WHEN ?2 = 'Assistant' AND EXISTS (SELECT 1 FROM message_parts WHERE message_id = ?1
                                AND part_type IN ('text','output'))
                        AND NOT EXISTS (SELECT 1 FROM message_parts WHERE message_id = ?1
                                AND part_type = 'tool_use') THEN 'assistant'
                   ELSE '' END",
            )?;
            // Decode only the eligible text fields in SQLite. Do not copy entire prompts,
            // native outputs or base64 attachments across the storage boundary.
            let mut text = tx.prepare(
                "WITH parts AS MATERIALIZED (
                   SELECT part_type, content_json, sort_order FROM message_parts
                   WHERE message_id = ?1 AND part_type IN ('text','prompt','output')
                   ORDER BY sort_order LIMIT 32
                 ), fragments AS (
                   SELECT sort_order, 0 AS item, 0 AS part,
                          json_extract(content_json, '$.data.content') AS text
                   FROM parts WHERE part_type = 'text'
                   UNION ALL
                   SELECT p.sort_order, 0, b.key, json_extract(b.value, '$.text')
                   FROM parts p, json_each(p.content_json, '$.data.blocks') b
                   WHERE ?2 = 'prompt' AND p.part_type = 'prompt' AND b.key < 32
                         AND json_extract(b.value, '$.type') = 'text'
                   UNION ALL
                   SELECT p.sort_order, i.key, b.key, json_extract(b.value, '$.text')
                   FROM parts p, json_each(p.content_json, '$.data.output.items') i,
                        json_each(i.value, '$.parts') b
                   WHERE ?2 = 'assistant' AND p.part_type = 'output' AND i.key < 32 AND b.key < 32
                         AND json_extract(i.value, '$.type') = 'message'
                         AND json_extract(i.value, '$.role') = 'Assistant'
                         AND COALESCE(json_extract(i.value, '$.phase'), 'final_answer') = 'final_answer'
                         AND json_extract(b.value, '$.type') = 'text'
                         AND COALESCE(json_extract(p.content_json, '$.data.output.finish_reason'), 'Stop') = 'Stop'
                         AND COALESCE(json_extract(p.content_json, '$.data.output.status'), 'completed') = 'completed'
                         AND NOT EXISTS (SELECT 1 FROM json_each(p.content_json, '$.data.output.items') x
                                         WHERE json_extract(x.value, '$.type') = 'function_call')
                 )
                 SELECT substr(text, 1, ?3) FROM fragments WHERE text IS NOT NULL
                 ORDER BY sort_order, item, part LIMIT 32",
            )?;
            let mut output = Vec::new();
            let mut assistant = None;
            let mut remaining = 4096;
            let mut turns = 0;
            let mut rows = messages.query(params![session, frontier.flatten()])?;
            while let Some(row) = rows.next()? {
                let id = row.get::<_, i64>(0)?;
                let role = row.get::<_, String>(1)?;
                let kind = kind.query_row(params![id, role, legacy], |r| r.get::<_, String>(0))?;
                match kind.as_str() {
                    "boundary" => break,
                    "assistant" if assistant.is_none() => {
                        let candidate = read_title_message_text(&mut text, id, &kind, remaining)?;
                        if !candidate.is_empty() {
                            assistant = Some(candidate);
                        }
                    }
                    "prompt" => {
                        let user = read_title_message_text(&mut text, id, &kind, remaining)?;
                        remaining -= user.chars().count();
                        if let Some(reply) = assistant.take() {
                            let reply: String = reply.chars().take(remaining).collect();
                            remaining -= reply.chars().count();
                            if !reply.is_empty() {
                                output.push((ChatRole::Assistant, reply));
                            }
                        }
                        if !user.is_empty() {
                            output.push((ChatRole::User, user));
                        }
                        turns += 1;
                        if turns == 3 || remaining == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
            }
            output.reverse();
            Ok(output)
        })
        .await
    }

    async fn get_session_title_state(
        &self,
        session_id: &str,
    ) -> SessionResult<Option<SessionTitleState>> {
        SqliteSessionRepository::new(self.conn.clone())
            .get_session_title_state(session_id)
            .await
    }

    async fn set_manual_session_title(
        &self,
        session_id: &str,
        name: Option<String>,
    ) -> SessionResult<SessionTitleMutation> {
        SqliteSessionRepository::new(self.conn.clone())
            .set_manual_session_title(session_id, name)
            .await
    }

    async fn claim_automatic_session_title(&self, session_id: &str) -> SessionResult<Option<u64>> {
        SqliteSessionRepository::new(self.conn.clone())
            .claim_automatic_session_title(session_id)
            .await
    }

    async fn commit_generated_session_title(
        &self,
        session_id: &str,
        expected_revision: u64,
        title: String,
        mode: GeneratedTitleMode,
    ) -> SessionResult<Option<SessionTitleMutation>> {
        SqliteSessionRepository::new(self.conn.clone())
            .commit_generated_session_title(session_id, expected_revision, title, mode)
            .await
    }

    async fn set_session_cwd(
        &self,
        session_id: &str,
        cwd: Option<std::path::PathBuf>,
    ) -> SessionResult<()> {
        let repo = SqliteSessionRepository::new(self.conn.clone());
        repo.set_session_cwd(session_id, cwd).await
    }

    async fn list_sessions(&self) -> SessionResult<Vec<Session>> {
        let repo = SqliteSessionRepository::new(self.conn.clone());
        repo.list_sessions().await
    }

    async fn delete_session(&self, session_id: &str) -> SessionResult<()> {
        let repo = SqliteSessionRepository::new(self.conn.clone());
        repo.delete_session(session_id).await
    }

    async fn get_history(&self, session_id: &str) -> SessionResult<Vec<AgentMessage>> {
        // Resolve session public_id → internal i64
        // `debug`: the full history is read several times per turn by middleware
        // and execution; load and replay paths are covered by the info-level
        // `session_store.get_user_prompts` span and their own callers' spans.
        let span = tracing::debug_span!(
            "session_store.get_history",
            session.id = %session_id,
            rows = tracing::field::Empty,
            bytes = tracing::field::Empty,
        );
        let record_span = span.clone();
        async move {
            let session_internal_id = self.resolve_session_internal_id(session_id).await?;
            let session_id_str = session_id.to_string();

            let (messages, rows, bytes) = self
                .run_blocking(move |conn| {
                    // 1. Fetch Messages with public_id and internal parent_message_id
                    let mut stmt = conn.prepare(HISTORY_MESSAGES_SQL)?;

                    // Build a map: internal_id → public_id for parent resolution
                    let mut id_map: std::collections::HashMap<i64, String> =
                        std::collections::HashMap::new();
                    let messages_data: Vec<(
                        i64,
                        String,
                        String,
                        i64,
                        Option<i64>,
                        Option<String>,
                        Option<String>,
                    )> = stmt
                        .query_map(params![session_internal_id], |row| {
                            let internal_id: i64 = row.get(0)?;
                            let public_id: String = row.get(1)?;
                            let role_str: String = row.get(2)?;
                            let created_at: i64 = row.get(3)?;
                            let parent_internal_id: Option<i64> = row.get(4)?;
                            let source_provider: Option<String> = row.get(5)?;
                            let source_model: Option<String> = row.get(6)?;
                            Ok((
                                internal_id,
                                public_id,
                                role_str,
                                created_at,
                                parent_internal_id,
                                source_provider,
                                source_model,
                            ))
                        })?
                        .collect::<Result<Vec<_>, _>>()?;

                    // Build id_map
                    for (internal_id, public_id, _, _, _, _, _) in &messages_data {
                        id_map.insert(*internal_id, public_id.clone());
                    }

                    // Convert to AgentMessage, resolving parent_message_id
                    let mut messages: Vec<AgentMessage> = messages_data
                        .into_iter()
                        .map(
                            |(
                                _internal_id,
                                public_id,
                                role_str,
                                created_at,
                                parent_internal_id,
                                source_provider,
                                source_model,
                            )| {
                                let role = match role_str.as_str() {
                                    "User" => ChatRole::User,
                                    "Assistant" => ChatRole::Assistant,
                                    _ => ChatRole::User, // Default fallback
                                };

                                let parent_message_id =
                                    parent_internal_id.and_then(|pid| id_map.get(&pid).cloned());

                                AgentMessage {
                                    id: public_id,
                                    session_id: session_id_str.clone(),
                                    role,
                                    parts: Vec::new(), // Will populate next
                                    created_at,
                                    parent_message_id,
                                    source_provider,
                                    source_model,
                                }
                            },
                        )
                        .collect();

                    // 2. Fetch Parts for all messages in this session (by internal message_id)
                    let mut part_stmt = conn.prepare(HISTORY_PARTS_SQL)?;

                    let parts_iter = part_stmt.query_map(params![session_internal_id], |row| {
                        let message_internal_id: i64 = row.get(0)?;
                        let content: String = row.get(1)?;
                        let part: MessagePart = serde_json::from_str(&content).map_err(|e| {
                            rusqlite::Error::FromSqlConversionFailure(
                                0,
                                rusqlite::types::Type::Text,
                                Box::new(e),
                            )
                        })?;
                        Ok((message_internal_id, part, content.len()))
                    })?;

                    // Group parts by message internal_id, then convert to public_id
                    let mut parts_map: std::collections::HashMap<String, Vec<MessagePart>> =
                        std::collections::HashMap::new();
                    let mut rows = 0usize;
                    let mut bytes = 0usize;
                    for res in parts_iter {
                        let (message_internal_id, part, len) = res?;
                        rows += 1;
                        bytes += len;
                        if let Some(public_id) = id_map.get(&message_internal_id) {
                            parts_map.entry(public_id.clone()).or_default().push(part);
                        }
                    }

                    // Attach parts to messages
                    for msg in &mut messages {
                        if let Some(parts) = parts_map.remove(&msg.id) {
                            msg.parts = parts;
                        }
                    }

                    Ok((messages, rows, bytes))
                })
                .await?;
            record_span.record("rows", rows as u64);
            record_span.record("bytes", bytes as u64);
            Ok(messages)
        }
        .instrument(span)
        .await
    }

    async fn get_user_prompts(
        &self,
        session_id: &str,
        message_ids: Option<&[String]>,
    ) -> SessionResult<Vec<UserPromptRecord>> {
        let span = tracing::info_span!(
            "session_store.get_user_prompts",
            session.id = %session_id,
            rows = tracing::field::Empty,
            bytes = tracing::field::Empty,
        );
        let record_span = span.clone();
        async move {
            let session_internal_id = self.resolve_session_internal_id(session_id).await?;
            // One JSON-array parameter: no host-parameter limit, no dynamic SQL.
            let ids_json = match message_ids {
                Some(ids) => Some(
                    serde_json::to_string(ids)
                        .map_err(|e| SessionError::Other(format!("encode message ids: {e}")))?,
                ),
                None => None,
            };

            let (records, rows_read, bytes) = self
                .run_blocking(move |conn| {
                    let mut stmt = conn.prepare(USER_PROMPTS_SQL)?;
                    let rows = stmt.query_map(params![session_internal_id, ids_json], |row| {
                        let message_id: String = row.get(0)?;
                        let order: i64 = row.get(1)?;
                        let timestamp: i64 = row.get(2)?;
                        let content: String = row.get(3)?;
                        let part: MessagePart = serde_json::from_str(&content).map_err(|e| {
                            rusqlite::Error::FromSqlConversionFailure(
                                3,
                                rusqlite::types::Type::Text,
                                Box::new(e),
                            )
                        })?;
                        let blocks = match part {
                            MessagePart::Prompt { blocks }
                            | MessagePart::Steering { blocks, .. } => Some(blocks),
                            _ => None,
                        };
                        Ok((message_id, order, timestamp, blocks, content.len()))
                    })?;
                    let mut records = Vec::new();
                    let mut rows_read = 0usize;
                    let mut bytes = 0usize;
                    for row in rows {
                        let (message_id, order, timestamp, blocks, len) = row?;
                        // `rows` and `bytes` describe the same set: every row read.
                        rows_read += 1;
                        bytes += len;
                        match blocks {
                            Some(blocks) => records.push(UserPromptRecord {
                                message_id,
                                message_order: order as u64,
                                timestamp,
                                blocks,
                            }),
                            // The row's `part_type` says prompt/steering but its JSON
                            // decodes to another part: corrupt data, not a record.
                            None => tracing::warn!(
                                message_id = %message_id,
                                "prompt part row does not decode to a prompt or steering part; skipped"
                            ),
                        }
                    }
                    Ok((records, rows_read, bytes))
                })
                .await?;
            record_span.record("rows", rows_read as u64);
            record_span.record("bytes", bytes as u64);
            Ok(records)
        }
        .instrument(span)
        .await
    }

    async fn add_message(&self, session_id: &str, message: AgentMessage) -> SessionResult<()> {
        // Resolve session public_id → internal i64
        let session_internal_id = self.resolve_session_internal_id(session_id).await?;

        // Resolve parent message public_id → internal i64 if present
        let parent_internal_id = if let Some(ref parent_public_id) = message.parent_message_id {
            Some(self.resolve_message_internal_id(parent_public_id).await?)
        } else {
            None
        };

        let msg = message.clone();

        self.run_blocking(move |conn| {
            let tx = conn.transaction()?;

            let role_str = match msg.role {
                ChatRole::User => "User",
                ChatRole::Assistant => "Assistant",
            };

            // Insert message with public_id and internal session_id/parent_message_id
            tx.execute(
                "INSERT INTO messages (public_id, session_id, role, created_at, parent_message_id, source_provider, source_model) VALUES (?, ?, ?, ?, ?, ?, ?)",
                params![
                    msg.id,
                    session_internal_id,
                    role_str,
                    msg.created_at,
                    parent_internal_id,
                    msg.source_provider,
                    msg.source_model
                ],
            )?;

            // Get the internal message_id that was just inserted
            let message_internal_id: i64 = tx.last_insert_rowid();

            for (idx, part) in msg.parts.iter().enumerate() {
                let content_json = serde_json::to_string(part).map_err(|e| {
                    rusqlite::Error::ToSqlConversionFailure(Box::new(e))
                })?;

                // Use internal message_id for FK
                tx.execute(
                    "INSERT INTO message_parts (message_id, part_type, content_json, sort_order) VALUES (?, ?, ?, ?)",
                    params![message_internal_id, part.type_name(), content_json, idx as i32],
                )?;
            }

            // Update session with internal ID
            tx.execute(
                "UPDATE sessions SET updated_at = ? WHERE id = ?",
                params![OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339).unwrap_or_default(), session_internal_id],
            )?;

            tx.commit()?;
            Ok(())
        })
        .await
    }

    async fn create_session_with_isolation_intent(
        &self,
        name: Option<String>,
        cwd: Option<std::path::PathBuf>,
        parent_session_id: Option<String>,
        fork_origin: Option<ForkOrigin>,
        intent: Option<querymt_agent_core::session::store::PendingForkIsolation>,
    ) -> SessionResult<Session> {
        let repo = SqliteSessionRepository::new(self.conn.clone());
        repo.create_session_with_isolation_intent(
            name,
            cwd,
            parent_session_id,
            fork_origin,
            intent,
            None,
        )
        .await
    }

    async fn create_peer_session(
        &self,
        origin: querymt_agent_core::session::domain_schedule::ScheduleOrigin,
    ) -> SessionResult<Session> {
        let origin = encode_peer_session_origin(origin)?;
        SqliteSessionRepository::new(self.conn.clone())
            .create_session_with_isolation_intent(None, None, None, None, None, Some(origin))
            .await
    }

    async fn peer_session_origin(
        &self,
        session_id: &str,
    ) -> SessionResult<Option<querymt_agent_core::session::domain_schedule::ScheduleOrigin>> {
        let session_id = session_id.to_owned();
        let json: Option<String> = self
            .run_blocking(move |conn| {
                conn.query_row(
                    "SELECT peer_origin_json FROM sessions WHERE public_id = ?",
                    [session_id],
                    |row| row.get(0),
                )
            })
            .await?;
        json.map(|origin| {
            serde_json::from_str(&origin)
                .map_err(|err| SessionError::InvalidOperation(err.to_string()))
        })
        .transpose()
    }

    async fn fork_session(
        &self,
        source_session_id: &str,
        target_message_id: &str,
        fork_origin: ForkOrigin,
    ) -> SessionResult<String> {
        self.fork_session_with_isolation_intent(
            source_session_id,
            target_message_id,
            fork_origin,
            None,
        )
        .await
    }

    async fn get_pending_fork_isolation(
        &self,
        session_id: &str,
    ) -> SessionResult<Option<querymt_agent_core::session::store::PendingForkIsolation>> {
        let session_id = session_id.to_string();
        let json: Option<String> = self
            .run_blocking(move |conn| {
                conn.query_row(
                    "SELECT intent_json FROM session_fork_isolation_intents i
                 JOIN sessions s ON s.id = i.session_id WHERE s.public_id = ?",
                    params![session_id],
                    |row| row.get(0),
                )
                .optional()
            })
            .await?;
        json.map(|json| {
            serde_json::from_str(&json).map_err(|err| {
                SessionError::InvalidOperation(format!(
                    "invalid pending fork isolation intent: {err}"
                ))
            })
        })
        .transpose()
    }

    async fn complete_fork_isolation(&self, session_id: &str) -> SessionResult<()> {
        let session_id = session_id.to_string();
        self.run_blocking(move |conn| {
            let tx = conn.transaction()?;
            let (cwd, checkout, relative): (String, String, String) = tx.query_row(
                "SELECT s.cwd, w.checkout_path, w.relative_cwd FROM sessions s
                 JOIN workspaces w ON w.owner_session_id = s.public_id
                 WHERE s.public_id = ? AND w.lifecycle = 'ready'",
                params![session_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            if Path::new(&cwd) != Path::new(&checkout).join(relative) {
                return Err(rusqlite::Error::InvalidQuery);
            }
            tx.execute(
                "DELETE FROM session_fork_isolation_intents
                 WHERE session_id = (SELECT id FROM sessions WHERE public_id = ?)",
                params![session_id],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    async fn fork_session_with_context(
        &self,
        source_session_id: &str,
        target_message_id: &str,
        fork_origin: ForkOrigin,
        intent: Option<querymt_agent_core::session::store::PendingForkIsolation>,
        peer: Option<querymt_agent_core::session::domain_schedule::ScheduleOrigin>,
    ) -> SessionResult<String> {
        let peer_origin_json = peer.map(encode_peer_session_origin).transpose()?;
        let intent_json = intent
            .map(|intent| serde_json::to_string(&intent))
            .transpose()
            .map_err(|err| SessionError::InvalidOperation(err.to_string()))?;
        // Resolve source session public_id → internal i64
        let source_session_internal_id =
            self.resolve_session_internal_id(source_session_id).await?;
        let source_session_public_id = source_session_id.to_string();

        // Resolve target message public_id → internal i64
        let target_message_internal_id =
            self.resolve_message_internal_id(target_message_id).await?;

        self.run_blocking(move |conn| {
            let tx = conn.transaction()?;

            // A restricted fork point must belong to the source conversation.
            if peer_origin_json.is_some() {
                tx.query_row("SELECT id FROM messages WHERE id = ? AND session_id = ?", params![target_message_internal_id, source_session_internal_id], |_| Ok(()))?;
            }

            // 1. Create New Session with UUID v7 public_id
            let new_session_public_id = Uuid::now_v7().to_string();
            let now = OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339).unwrap_or_default();

            // Inherit parent config and workspace for the forked session.
            let (parent_llm_config_id, parent_cwd): (Option<i64>, Option<String>) = tx
                .query_row(
                    "SELECT llm_config_id, cwd FROM sessions WHERE id = ?",
                    params![source_session_internal_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?
                .unwrap_or((None, None));

            let cwd = if peer_origin_json.is_some() { None } else { parent_cwd.as_deref() };
            tx.execute(
                "INSERT INTO sessions (public_id, name, cwd, created_at, updated_at, llm_config_id, parent_session_id, fork_origin, fork_point_type, fork_point_ref, peer_origin_json) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    new_session_public_id,
                    "Fork of session", // Temporary name
                    cwd,
                    now.clone(),
                    now,
                    parent_llm_config_id,
                    source_session_internal_id,
                    fork_origin.to_string(),
                    ForkPointType::MessageIndex.to_string(),
                    target_message_internal_id,
                    peer_origin_json,
                ],
            )?;

            // Get new session internal ID
            let new_session_internal_id: i64 = tx.last_insert_rowid();
            // The copied conversation and its startup barrier commit together:
            // interruption cannot leave an isolated fork looking legacy-local.
            if let Some(intent_json) = intent_json {
                tx.execute(
                    "INSERT INTO session_fork_isolation_intents (session_id, intent_json) VALUES (?, ?)",
                    params![new_session_internal_id, intent_json],
                )?;
            }

            // 2. Identify messages to copy (up to target_message_id internal ID).
            // Use deterministic internal-id ordering so same-second timestamps don't truncate
            // assistant turns unpredictably.
            let messages_to_copy = {
                let mut stmt = tx.prepare(
                    "SELECT id, public_id, role, created_at, source_provider, source_model FROM messages WHERE session_id = ? ORDER BY id ASC"
                )?;

                let messages: Vec<(i64, String, String, i64, Option<String>, Option<String>)> = stmt.query_map(params![source_session_internal_id], |row| {
                    Ok((
                        row.get(0)?, // internal id
                        row.get(1)?, // public_id
                        row.get(2)?, // role
                        row.get(3)?, // created_at
                        row.get(4)?, // source_provider
                        row.get(5)?  // source_model
                    ))
                })?.collect::<Result<Vec<_>, _>>()?;

                let mut to_copy = Vec::new();
                for m in messages {
                    let msg_internal_id = m.0;
                    to_copy.push(m);
                    if msg_internal_id == target_message_internal_id {
                        break;
                    }
                }
                to_copy
            };

            let copied_message_ids: std::collections::HashSet<String> = messages_to_copy
                .iter()
                .map(|(_, public_id, _, _, _, _)| public_id.clone())
                .collect();

            let conversational_events_to_copy: Vec<(JournalRow, AgentEventKind)> = {
                let mut stmt = tx.prepare(
                    "SELECT timestamp, origin, source_node, kind, payload_json \
                     FROM event_journal \
                     WHERE session_id = ? \
                     ORDER BY stream_seq ASC",
                )?;

                let rows: Vec<JournalRow> = stmt
                    .query_map(params![source_session_public_id], |row| {
                        Ok(JournalRow {
                            timestamp: row.get(0)?,
                            origin: row.get(1)?,
                            source_node: row.get(2)?,
                            kind: row.get(3)?,
                            payload_json: row.get(4)?,
                        })
                    })?
                    .collect::<Result<Vec<_>, _>>()?;

                // Allowlist: only prompts and assistant messages that belong
                // to the copied message range. Rows that do not decode are
                // dropped. The decoded kind is kept so the copy can point at
                // the fork's own message ids.
                rows.into_iter()
                    .filter_map(|row| {
                        let kind = serde_json::from_str::<AgentEventKind>(&row.payload_json).ok()?;
                        match &kind {
                            AgentEventKind::PromptReceived {
                                message_id: Some(message_id),
                                ..
                            }
                            | AgentEventKind::AssistantMessageStored {
                                message_id: Some(message_id),
                                ..
                            } if copied_message_ids.contains(message_id) => Some((row, kind)),
                            _ => None,
                        }
                    })
                    .collect()
            };

            // Old public id -> the copy's public id, filled while copying
            // messages below. Copied events must reference the fork's own
            // messages: prompt records, replay and undo all resolve a prompt
            // event through its `message_id`.
            let mut copied_message_id_map: std::collections::HashMap<String, String> =
                std::collections::HashMap::with_capacity(messages_to_copy.len());

            // 3. Copy messages and their parts with new UUID v7 public_ids
            for (
                old_internal_id,
                old_public_id,
                role,
                created_at,
                source_provider,
                source_model,
            ) in messages_to_copy
            {
                let new_msg_public_id = Uuid::now_v7().to_string();
                copied_message_id_map.insert(old_public_id, new_msg_public_id.clone());

                // Insert Message with new public_id and internal session_id
                tx.execute(
                    "INSERT INTO messages (public_id, session_id, role, created_at, parent_message_id, source_provider, source_model) VALUES (?, ?, ?, ?, ?, ?, ?)",
                    params![
                        new_msg_public_id,
                        new_session_internal_id,
                        role,
                        created_at,
                        Option::<i64>::None,
                        source_provider,
                        source_model
                    ],
                )?;

                // Get new message internal ID
                let new_msg_internal_id: i64 = tx.last_insert_rowid();

                // Copy Parts using internal message_id
                {
                    let mut part_stmt = tx.prepare(
                        "SELECT part_type, content_json, sort_order FROM message_parts WHERE message_id = ?"
                    )?;

                    let parts: Vec<(String, String, i32)> = part_stmt.query_map(params![old_internal_id], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                    })?.collect::<Result<Vec<_>, _>>()?;

                    for (ptype, mut content, order) in parts {
                        if ptype == "turn_snapshot_start" || ptype == "turn_snapshot_patch" {
                            let mut part: querymt_agent_core::model::MessagePart = serde_json::from_str(&content).map_err(|err| rusqlite::Error::ToSqlConversionFailure(Box::new(err)))?;
                            match &mut part {
                                querymt_agent_core::model::MessagePart::TurnSnapshotStart { inherited, workspace_root, .. } |
                                querymt_agent_core::model::MessagePart::TurnSnapshotPatch { inherited, workspace_root, .. } => {
                                    *inherited = true;
                                    if workspace_root.is_none() { *workspace_root = parent_cwd.as_ref().map(PathBuf::from); }
                                }
                                _ => {}
                            }
                            content = serde_json::to_string(&part).map_err(|err| rusqlite::Error::ToSqlConversionFailure(Box::new(err)))?;
                        }
                        tx.execute(
                            "INSERT INTO message_parts (message_id, part_type, content_json, sort_order) VALUES (?, ?, ?, ?)",
                            params![new_msg_internal_id, ptype, content, order],
                        )?;
                    }
                }
            }

            // Accounting ownership is never inherited: `llm_attempt_started` /
            // `llm_attempt_settled` stay with the session that dispatched the
            // attempt, so a fork starts its own spend scope and copied
            // assistant messages (and their usage) create no fork charges.
            // The filter above is an allowlist; do not widen it to accounting.
            // Copy only conversational durable events into the fork timeline.
            // Risk/tradeoff: operational events (tool calls, llm lifecycle, provider/task/progress/
            // delegation telemetry) are intentionally excluded because replaying them in a fork can
            // create contradictory state and duplicate execution traces. The downside is inherited
            // UI telemetry before the fork point is intentionally partial.
            for (index, (row, mut event_kind)) in
                conversational_events_to_copy.into_iter().enumerate()
            {
                let JournalRow {
                    timestamp,
                    origin,
                    source_node,
                    kind,
                    payload_json,
                } = row;
                // Re-point the event at the fork's copy of its message. The
                // allowlist guarantees the old id is in the map.
                let payload_json = match &mut event_kind {
                    AgentEventKind::PromptReceived {
                        message_id: Some(message_id),
                        ..
                    }
                    | AgentEventKind::AssistantMessageStored {
                        message_id: Some(message_id),
                        ..
                    } => match copied_message_id_map.get(message_id.as_str()) {
                        Some(new_id) => {
                            *message_id = new_id.clone();
                            serde_json::to_string(&event_kind).map_err(|err| {
                                rusqlite::Error::ToSqlConversionFailure(Box::new(err))
                            })?
                        }
                        None => payload_json,
                    },
                    _ => payload_json,
                };
                // Copied events are numbered 1..n so the fork's own sequencer
                // continues after them.
                let session_seq = index as i64 + 1;
                let new_event_id = Uuid::now_v7().to_string();
                let stream_seq: i64 = tx.query_row(
                    "UPDATE event_journal_seq SET next_seq = next_seq + 1 WHERE id = 1 RETURNING next_seq - 1",
                    [],
                    |row| row.get(0),
                )?;

                tx.execute(
                    "INSERT INTO event_journal (event_id, stream_seq, session_id, timestamp, origin, source_node, kind, payload_json, session_seq) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    params![
                        new_event_id,
                        stream_seq,
                        new_session_public_id,
                        timestamp,
                        origin,
                        source_node,
                        kind,
                        payload_json,
                        session_seq,
                    ],
                )?;
            }

            // User forks inherit an independent routing snapshot; delegated children do not.
            if fork_origin == ForkOrigin::User {
                let copied = tx.execute(
                    "INSERT INTO session_delegate_assignments (session_id, revision)
                     SELECT ?1, 0 FROM session_delegate_assignments WHERE session_id = ?2",
                    params![new_session_internal_id, source_session_internal_id],
                )?;
                if copied > 0 {
                    tx.execute(
                        "INSERT INTO session_delegate_assignment_overrides
                         (session_id, agent_id, model_id, provider_node_id, reasoning_effort)
                         SELECT ?1, agent_id, model_id, provider_node_id, reasoning_effort
                         FROM session_delegate_assignment_overrides WHERE session_id = ?2",
                        params![new_session_internal_id, source_session_internal_id],
                    )?;
                }
            }

            // Forks inherit an independent copy of the source session's control state.
            tx.execute(
                "INSERT INTO session_control_states
                 (session_id, active_mode, reasoning_effort, revision, created_at, updated_at)
                 SELECT ?1, active_mode, reasoning_effort, revision, ?2, ?2
                 FROM session_control_states WHERE session_id = ?3",
                params![new_session_internal_id, now, source_session_internal_id],
            )?;
            tx.execute(
                "INSERT INTO session_mode_model_bindings
                 (session_id, mode, model_id, provider, model, llm_config_id, provider_node_id)
                 SELECT ?1, mode, model_id, provider, model, llm_config_id, provider_node_id
                 FROM session_mode_model_bindings WHERE session_id = ?2",
                params![new_session_internal_id, source_session_internal_id],
            )?;

            tx.commit()?;
            Ok(new_session_public_id)
        })
        .await
    }

    async fn create_or_get_llm_config(&self, input: &LLMParams) -> SessionResult<LLMConfig> {
        let (provider, model, params) = extract_llm_config_values(input)?;
        let name = input.name.clone();

        let params_str = if let Some(ref p) = params {
            serde_json::to_string(p)?
        } else {
            serde_json::to_string(&serde_json::Value::Object(serde_json::Map::new()))?
        };

        self.run_blocking(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT id, name, provider, model, params, created_at, updated_at FROM llm_configs WHERE provider = ? AND model = ? AND params = ?",
            )?;
            if let Some(config) = stmt
                .query_row(params![provider, model, params_str], parse_llm_config_row)
                .optional()?
            {
                return Ok(config);
            }

            let now = OffsetDateTime::now_utc()
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_default();

            // Insert without explicit id to let INTEGER PRIMARY KEY autoincrement
            conn.execute(
                "INSERT INTO llm_configs (name, provider, model, params, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?)",
                params![
                    name,
                    provider,
                    model,
                    params_str,
                    now.clone(),
                    now,
                ],
            )?;

            // Get the autoincremented id
            let id: i64 = conn.last_insert_rowid();

            Ok(LLMConfig {
                id,
                name,
                provider,
                model,
                protocol: String::new(),
                endpoint: String::new(),
                params: parse_llm_params(&params_str)?,
                created_at: OffsetDateTime::parse(
                    &now,
                    &time::format_description::well_known::Rfc3339,
                )
                .ok(),
                updated_at: OffsetDateTime::parse(
                    &now,
                    &time::format_description::well_known::Rfc3339,
                )
                .ok(),
                provider_node_id: None,
            })
        })
        .await
    }

    async fn get_llm_config(&self, id: i64) -> SessionResult<Option<LLMConfig>> {
        self.run_blocking(move |conn| {
            conn.query_row(
                "SELECT id, name, provider, model, params, created_at, updated_at FROM llm_configs WHERE id = ?",
                params![id],
                parse_llm_config_row,
            )
            .optional()
        })
        .await
    }

    async fn get_session_llm_config(&self, session_id: &str) -> SessionResult<Option<LLMConfig>> {
        let session_internal_id = self.resolve_session_internal_id(session_id).await?;
        self.run_blocking(move |conn| {
            conn.query_row(
                "SELECT c.id, c.name, c.provider, c.model, c.params, c.created_at, c.updated_at FROM llm_configs c INNER JOIN sessions s ON s.llm_config_id = c.id WHERE s.id = ?",
                params![session_internal_id],
                parse_llm_config_row,
            )
            .optional()
        })
        .await
    }

    async fn set_session_llm_config(&self, session_id: &str, config_id: i64) -> SessionResult<()> {
        // Resolve session public_id → internal i64
        let session_internal_id = self.resolve_session_internal_id(session_id).await?;

        self.run_blocking(move |conn| {
            let control_initialized = conn
                .query_row(
                    "SELECT 1 FROM session_control_states WHERE session_id = ?1",
                    params![session_internal_id],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if control_initialized {
                return Err(rusqlite::Error::InvalidParameterName(
                    "session_control_initialized".to_string(),
                ));
            }
            let affected = conn.execute(
                "UPDATE sessions SET llm_config_id = ?, updated_at = ? WHERE id = ?",
                params![
                    config_id,
                    OffsetDateTime::now_utc()
                        .format(&time::format_description::well_known::Rfc3339)
                        .unwrap_or_default(),
                    session_internal_id
                ],
            )?;
            if affected == 0 {
                return Err(rusqlite::Error::QueryReturnedNoRows);
            }
            Ok(())
        })
        .await
        .map_err(|e| match e {
            e if e.db_message_contains("session_control_initialized") => {
                SessionError::InvalidOperation(
                    "session LLM config must be changed through session control".to_string(),
                )
            }
            SessionError::Database(_) => SessionError::SessionNotFound(session_id.to_string()),
            _ => e,
        })
    }

    async fn get_session_control(
        &self,
        session_id: &str,
    ) -> SessionResult<Option<SessionControlState>> {
        let session_id = session_id.to_string();
        self.run_blocking(move |conn| {
            let Some((session_internal_id, active_mode, reasoning_effort, revision, effective_config_id, effective_node)) = conn
                .query_row(
                    "SELECT s.id, c.active_mode, c.reasoning_effort, c.revision, s.llm_config_id, s.provider_node_id
                     FROM sessions s
                     JOIN session_control_states c ON c.session_id = s.id
                     WHERE s.public_id = ?1",
                    params![session_id],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, Option<String>>(2)?, row.get::<_, i64>(3)? as u64, row.get::<_, Option<i64>>(4)?, row.get::<_, Option<String>>(5)?)),
                )
                .optional()?
            else {
                return Ok(None);
            };

            let active_mode = active_mode.parse::<AgentMode>().map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    1,
                    rusqlite::types::Type::Text,
                    Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, error)),
                )
            })?;
            let reasoning_effort = reasoning_effort
                .map(|value| serde_json::from_str(&format!("\"{value}\"")))
                .transpose()
                .map_err(|error| rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, Box::new(error)))?;

            let mut stmt = conn.prepare(
                "SELECT mode, model_id, provider, model, llm_config_id, provider_node_id
                 FROM session_mode_model_bindings WHERE session_id = ?1",
            )?;
            let bindings = stmt
                .query_map(params![session_internal_id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        SessionModelBinding {
                            model_id: row.get(1)?,
                            provider: row.get(2)?,
                            model: row.get(3)?,
                            llm_config_id: row.get(4)?,
                            provider_node_id: row.get(5)?,
                        },
                    ))
                })?
                .collect::<Result<HashMap<_, _>, _>>()?;

            let effective_config_id = effective_config_id.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
            let effective_model = bindings
                .get(active_mode.as_str())
                .cloned()
                .or_else(|| {
                    bindings
                        .values()
                        .find(|binding| binding.llm_config_id == effective_config_id && binding.provider_node_id == effective_node)
                        .cloned()
                })
                .ok_or(rusqlite::Error::QueryReturnedNoRows)?;

            Ok(Some(SessionControlState {
                revision,
                active_mode,
                reasoning_effort,
                effective_model,
                mode_models: bindings,
            }))
        })
        .await
    }

    async fn get_delegate_assignments(
        &self,
        session_id: &str,
    ) -> SessionResult<Option<DelegateAssignments>> {
        let session_id = session_id.to_owned();
        self.run_blocking_session(move |conn| {
            read_delegate_assignments(conn, &session_id).map(|(_, state)| Some(state))
        })
        .await
    }

    async fn set_delegate_assignment(
        &self,
        session_id: &str,
        agent_id: &str,
        model: Option<querymt_agent_core::delegation::model_overrides::DelegateModelOverride>,
        expected_revision: Option<u64>,
    ) -> SessionResult<DelegateAssignmentWrite> {
        self.set_delegate_assignment_with_reasoning(
            session_id,
            agent_id,
            model,
            None,
            expected_revision,
        )
        .await
    }

    async fn set_delegate_assignment_with_reasoning(
        &self,
        session_id: &str,
        agent_id: &str,
        model: Option<querymt_agent_core::delegation::model_overrides::DelegateModelOverride>,
        reasoning_effort: Option<
            Option<querymt_agent_core::delegation::model_overrides::DelegateReasoningEffort>,
        >,
        expected_revision: Option<u64>,
    ) -> SessionResult<DelegateAssignmentWrite> {
        let mut candidate = std::collections::BTreeMap::new();
        if let Some(model) = &model {
            candidate.insert(agent_id.to_owned(), model.clone());
        } else if agent_id.is_empty() || agent_id.trim() != agent_id {
            return Err(SessionError::InvalidOperation(
                "Delegate IDs must be nonempty and normalized".into(),
            ));
        }
        let mut reasoning_candidate = std::collections::BTreeMap::new();
        if let Some(Some(reasoning_effort)) = reasoning_effort {
            reasoning_candidate.insert(agent_id.to_owned(), reasoning_effort);
        }
        validate_delegate_assignments(
            &candidate,
            &reasoning_candidate,
            SessionError::InvalidOperation,
        )?;
        let session_id = session_id.to_owned();
        let agent_id = agent_id.to_owned();
        self.run_blocking_session(move |conn| {
            // An immediate transaction protects the read/modify/write across independent connections.
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .db()?;
            let (id, mut state) = read_delegate_assignments(&tx, &session_id)?;
            if let Some(expected) = expected_revision
                && expected != state.revision
            {
                return Err(SessionError::DelegateAssignmentRevisionConflict {
                    expected,
                    found: state.revision,
                });
            }
            let model_unchanged = state.overrides.get(&agent_id) == model.as_ref();
            let reasoning_unchanged = reasoning_effort
                .as_ref()
                .is_none_or(|value| state.reasoning_overrides.get(&agent_id) == value.as_ref());
            if model_unchanged && reasoning_unchanged {
                return Ok(DelegateAssignmentWrite {
                    assignments: state,
                    changed: false,
                });
            }
            match model {
                Some(model) => {
                    state.overrides.insert(agent_id.clone(), model);
                }
                None => {
                    state.overrides.remove(&agent_id);
                }
            }
            if let Some(reasoning_effort) = reasoning_effort {
                match reasoning_effort {
                    Some(reasoning_effort) => {
                        state
                            .reasoning_overrides
                            .insert(agent_id.clone(), reasoning_effort);
                    }
                    None => {
                        state.reasoning_overrides.remove(&agent_id);
                    }
                }
            }
            let revision = i64::try_from(state.revision)
                .ok()
                .and_then(|r| r.checked_add(1))
                .ok_or_else(|| {
                    SessionError::InvalidOperation("Delegate assignment revision exhausted".into())
                })?;
            state.revision = revision as u64;
            tx.execute(
                "INSERT INTO session_delegate_assignments (session_id, revision) VALUES (?1, ?2)
                 ON CONFLICT(session_id) DO UPDATE SET revision = excluded.revision",
                params![id, revision],
            )
            .db()?;
            let current_model = state.overrides.get(&agent_id);
            let current_reasoning = state.reasoning_overrides.get(&agent_id);
            if current_model.is_none() && current_reasoning.is_none() {
                tx.execute(
                    "DELETE FROM session_delegate_assignment_overrides
                     WHERE session_id = ?1 AND agent_id = ?2",
                    params![id, agent_id],
                )
                .db()?;
            } else {
                let reasoning_effort = current_reasoning.map(|effort| effort.as_str());
                tx.execute(
                    "INSERT INTO session_delegate_assignment_overrides
                     (session_id, agent_id, model_id, provider_node_id, reasoning_effort)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(session_id, agent_id) DO UPDATE SET
                       model_id = excluded.model_id,
                       provider_node_id = excluded.provider_node_id,
                       reasoning_effort = excluded.reasoning_effort",
                    params![
                        id,
                        agent_id,
                        current_model.map(|model| model.model_id.as_str()),
                        current_model.and_then(|model| model.node_id.as_deref()),
                        reasoning_effort,
                    ],
                )
                .db()?;
            }
            tx.commit().db()?;
            Ok(DelegateAssignmentWrite {
                assignments: state,
                changed: true,
            })
        })
        .await
    }

    async fn commit_session_control(
        &self,
        session_id: &str,
        expected_revision: u64,
        state: &SessionControlState,
    ) -> SessionResult<SessionControlState> {
        let session_id = session_id.to_string();
        let state = state.clone();
        self.run_blocking_session(move |conn| {
                let tx = conn.transaction().map_err(session_db_error)?;
                let session_internal_id: i64 = tx
                    .query_row(
                        "SELECT id FROM sessions WHERE public_id = ?1",
                        params![session_id],
                        |row| row.get(0),
                    )
                    .map_err(session_db_error)?;
                let current_revision = tx
                    .query_row(
                        "SELECT revision FROM session_control_states WHERE session_id = ?1",
                        params![session_internal_id],
                        |row| row.get::<_, i64>(0).map(|revision| revision as u64),
                    )
                    .optional()
                    .map_err(session_db_error)?
                    .unwrap_or(0);
                if current_revision != expected_revision {
                    return Err(SessionError::SessionControlRevisionConflict {
                        expected: expected_revision,
                        found: current_revision,
                    });
                }

                let now = OffsetDateTime::now_utc()
                    .format(&time::format_description::well_known::Rfc3339)
                    .unwrap_or_default();
                let reasoning_effort = state
                    .reasoning_effort
                    .map(|effort| serde_json::to_value(effort).unwrap_or_default().as_str().unwrap_or_default().to_string());
                tx.execute(
                    "INSERT INTO session_control_states (session_id, active_mode, reasoning_effort, revision, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?5)
                     ON CONFLICT(session_id) DO UPDATE SET active_mode = excluded.active_mode,
                        reasoning_effort = excluded.reasoning_effort, revision = excluded.revision,
                        updated_at = excluded.updated_at",
                    params![session_internal_id, state.active_mode.as_str(), reasoning_effort, state.revision as i64, now],
                )
                .map_err(session_db_error)?;
                tx.execute(
                    "DELETE FROM session_mode_model_bindings WHERE session_id = ?1",
                    params![session_internal_id],
                )
                .map_err(session_db_error)?;
                for (mode, binding) in &state.mode_models {
                    tx.execute(
                        "INSERT INTO session_mode_model_bindings
                         (session_id, mode, model_id, provider, model, llm_config_id, provider_node_id)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        params![session_internal_id, mode, binding.model_id, binding.provider, binding.model, binding.llm_config_id, binding.provider_node_id],
                    )
                    .map_err(session_db_error)?;
                }
                tx.execute(
                    "UPDATE sessions SET llm_config_id = ?1, provider_node_id = ?2, updated_at = ?3 WHERE id = ?4",
                    params![state.effective_model.llm_config_id, state.effective_model.provider_node_id, now, session_internal_id],
                )
                .map_err(session_db_error)?;
                tx.commit().map_err(session_db_error)?;
                Ok(state)
            })
            .await
    }

    async fn set_profile_binding(&self, session_id: &str, profile_id: &str) -> SessionResult<()> {
        self.set_session_runtime_binding(session_id, profile_id, None, None, None, None)
            .await
    }

    async fn set_session_runtime_binding(
        &self,
        session_id: &str,
        profile_id: &str,
        agent_id: Option<&str>,
        profile_fingerprint: Option<&str>,
        provider_lock_digest: Option<&str>,
        provider_locks_json: Option<&str>,
    ) -> SessionResult<()> {
        let session_id = session_id.to_string();
        let profile_id = profile_id.to_string();
        let agent_id = agent_id.map(str::to_string);
        let profile_fingerprint = profile_fingerprint.map(str::to_string);
        let provider_lock_digest = provider_lock_digest.map(str::to_string);
        let provider_locks_json = provider_locks_json.map(str::to_string);
        self.run_blocking(move |conn| {
            let transaction = conn.transaction()?;
            transaction.execute(
                "INSERT INTO profile_bindings (
                    session_id, profile_id, agent_id, profile_fingerprint,
                    provider_lock_digest, provider_locks_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(session_id) DO UPDATE SET
                    profile_id = excluded.profile_id,
                    agent_id = excluded.agent_id,
                    profile_fingerprint = excluded.profile_fingerprint,
                    provider_lock_digest = excluded.provider_lock_digest,
                    provider_locks_json = excluded.provider_locks_json",
                params![
                    session_id,
                    profile_id,
                    agent_id,
                    profile_fingerprint,
                    provider_lock_digest,
                    provider_locks_json
                ],
            )?;
            transaction.commit()
        })
        .await
    }

    async fn get_profile_binding(&self, session_id: &str) -> SessionResult<Option<String>> {
        let session_id = session_id.to_string();
        self.run_blocking(move |conn| {
            conn.query_row(
                "SELECT profile_id FROM profile_bindings WHERE session_id = ?1",
                params![session_id],
                |row| row.get(0),
            )
            .optional()
        })
        .await
    }

    async fn get_session_runtime_binding(
        &self,
        session_id: &str,
    ) -> SessionResult<Option<querymt_agent_core::session::store::SessionRuntimeBinding>> {
        let session_id = session_id.to_string();
        self.run_blocking(move |conn| {
            conn.query_row(
                "SELECT profile_id, agent_id, profile_fingerprint, provider_lock_digest, provider_locks_json FROM profile_bindings WHERE session_id = ?1",
                params![session_id],
                |row| {
                    Ok(querymt_agent_core::session::store::SessionRuntimeBinding {
                        profile_id: row.get(0)?,
                        agent_id: row.get(1)?,
                        profile_fingerprint: row.get(2)?,
                        provider_lock_digest: row.get(3)?,
                        provider_locks_json: row.get(4)?,
                    })
                },
            )
            .optional()
        })
        .await
    }

    async fn remove_profile_binding(&self, session_id: &str) -> SessionResult<()> {
        let session_id = session_id.to_string();
        self.run_blocking(move |conn| {
            conn.execute(
                "DELETE FROM profile_bindings WHERE session_id = ?1",
                params![session_id],
            )?;
            Ok(())
        })
        .await
    }

    async fn set_session_provider_node_id(
        &self,
        session_id: &str,
        provider_node_id: Option<&str>,
    ) -> SessionResult<()> {
        let session_internal_id = self.resolve_session_internal_id(session_id).await?;
        let provider_node_id_owned = provider_node_id.map(|s| s.to_string());
        self.run_blocking(move |conn| {
            conn.execute(
                "UPDATE sessions SET provider_node_id = ?, updated_at = ? WHERE id = ?",
                params![
                    provider_node_id_owned,
                    OffsetDateTime::now_utc()
                        .format(&time::format_description::well_known::Rfc3339)
                        .unwrap_or_default(),
                    session_internal_id
                ],
            )?;
            Ok(())
        })
        .await
    }

    async fn get_session_provider_node_id(
        &self,
        session_id: &str,
    ) -> SessionResult<Option<String>> {
        let session_internal_id = self.resolve_session_internal_id(session_id).await?;
        self.run_blocking(move |conn| {
            let result: rusqlite::Result<Option<String>> = conn.query_row(
                "SELECT provider_node_id FROM sessions WHERE id = ?",
                params![session_internal_id],
                |row| row.get(0),
            );
            match result {
                Ok(val) => Ok(val),
                Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                Err(e) => Err(e),
            }
        })
        .await
    }

    async fn set_session_execution_config(
        &self,
        session_id: &str,
        config: &SessionExecutionConfig,
    ) -> SessionResult<()> {
        let session_internal_id = self.resolve_session_internal_id(session_id).await?;
        let config_json = serde_json::to_string(config).map_err(|e| {
            querymt_agent_core::session::error::SessionError::InvalidOperation(format!(
                "Failed to serialize session execution config: {}",
                e
            ))
        })?;
        let now = OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default();

        self.run_blocking(move |conn| {
            conn.execute(
                "INSERT INTO session_execution_configs (session_id, config_json, created_at, updated_at) VALUES (?, ?, ?, ?) ON CONFLICT(session_id) DO UPDATE SET config_json = excluded.config_json, updated_at = excluded.updated_at",
                params![session_internal_id, config_json, now, now],
            )?;
            Ok(())
        })
        .await
    }

    async fn get_session_execution_config(
        &self,
        session_id: &str,
    ) -> SessionResult<Option<SessionExecutionConfig>> {
        let session_internal_id = self.resolve_session_internal_id(session_id).await?;
        self.run_blocking(move |conn| {
            let config_json: Option<String> = conn
                .query_row(
                    "SELECT config_json FROM session_execution_configs WHERE session_id = ?",
                    params![session_internal_id],
                    |row| row.get(0),
                )
                .optional()?;

            match config_json {
                Some(raw) => {
                    let config: SessionExecutionConfig =
                        serde_json::from_str(&raw).map_err(|e| {
                            rusqlite::Error::FromSqlConversionFailure(
                                0,
                                rusqlite::types::Type::Text,
                                Box::new(e),
                            )
                        })?;
                    Ok(Some(config))
                }
                None => Ok(None),
            }
        })
        .await
    }

    async fn list_custom_models(&self, provider: &str) -> SessionResult<Vec<CustomModel>> {
        let provider = provider.to_string();
        self.run_blocking(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT provider, model_id, display_name, config_json, source_type, source_ref, family, quant, created_at, updated_at FROM custom_models WHERE provider = ? ORDER BY updated_at DESC",
            )?;
            let rows = stmt.query_map(params![provider], |row| {
                let config_json: String = row.get(3)?;
                let parsed_json = serde_json::from_str(&config_json).map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        3,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })?;
                let created_at: Option<OffsetDateTime> = row
                    .get::<_, String>(8)
                    .ok()
                    .and_then(|s| OffsetDateTime::parse(&s, &time::format_description::well_known::Rfc3339).ok());
                let updated_at: Option<OffsetDateTime> = row
                    .get::<_, String>(9)
                    .ok()
                    .and_then(|s| OffsetDateTime::parse(&s, &time::format_description::well_known::Rfc3339).ok());
                Ok(CustomModel {
                    provider: row.get(0)?,
                    model_id: row.get(1)?,
                    display_name: row.get(2)?,
                    config_json: parsed_json,
                    source_type: row.get(4)?,
                    source_ref: row.get(5)?,
                    family: row.get(6)?,
                    quant: row.get(7)?,
                    created_at,
                    updated_at,
                })
            })?;
            rows.collect::<Result<Vec<_>, _>>()
        })
        .await
    }

    async fn get_custom_model(
        &self,
        provider: &str,
        model_id: &str,
    ) -> SessionResult<Option<CustomModel>> {
        let provider = provider.to_string();
        let model_id = model_id.to_string();
        self.run_blocking(move |conn| {
            conn.query_row(
                "SELECT provider, model_id, display_name, config_json, source_type, source_ref, family, quant, created_at, updated_at FROM custom_models WHERE provider = ? AND model_id = ?",
                params![provider, model_id],
                |row| {
                    let config_json: String = row.get(3)?;
                    let parsed_json = serde_json::from_str(&config_json).map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            3,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?;
                    let created_at: Option<OffsetDateTime> = row
                        .get::<_, String>(8)
                        .ok()
                        .and_then(|s| OffsetDateTime::parse(&s, &time::format_description::well_known::Rfc3339).ok());
                    let updated_at: Option<OffsetDateTime> = row
                        .get::<_, String>(9)
                        .ok()
                        .and_then(|s| OffsetDateTime::parse(&s, &time::format_description::well_known::Rfc3339).ok());
                    Ok(CustomModel {
                        provider: row.get(0)?,
                        model_id: row.get(1)?,
                        display_name: row.get(2)?,
                        config_json: parsed_json,
                        source_type: row.get(4)?,
                        source_ref: row.get(5)?,
                        family: row.get(6)?,
                        quant: row.get(7)?,
                        created_at,
                        updated_at,
                    })
                },
            )
            .optional()
        })
        .await
    }

    async fn upsert_custom_model(&self, model: &CustomModel) -> SessionResult<()> {
        let model = model.clone();
        self.run_blocking(move |conn| {
            let now = OffsetDateTime::now_utc()
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_default();
            let created_at = model
                .created_at
                .and_then(|ts| ts.format(&time::format_description::well_known::Rfc3339).ok())
                .unwrap_or_else(|| now.clone());
            let config_json = serde_json::to_string(&model.config_json)
                .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
            conn.execute(
                "INSERT INTO custom_models (provider, model_id, display_name, config_json, source_type, source_ref, family, quant, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(provider, model_id) DO UPDATE SET display_name = excluded.display_name, config_json = excluded.config_json, source_type = excluded.source_type, source_ref = excluded.source_ref, family = excluded.family, quant = excluded.quant, updated_at = excluded.updated_at",
                params![
                    model.provider,
                    model.model_id,
                    model.display_name,
                    config_json,
                    model.source_type,
                    model.source_ref,
                    model.family,
                    model.quant,
                    created_at,
                    now,
                ],
            )?;
            Ok(())
        })
        .await
    }

    async fn delete_custom_model(&self, provider: &str, model_id: &str) -> SessionResult<()> {
        let provider = provider.to_string();
        let model_id = model_id.to_string();
        self.run_blocking(move |conn| {
            conn.execute(
                "DELETE FROM custom_models WHERE provider = ? AND model_id = ?",
                params![provider, model_id],
            )?;
            Ok(())
        })
        .await
    }

    // Phase 3: Delegate to repository implementations
    async fn set_current_intent_snapshot(
        &self,
        session_id: &str,
        snapshot_id: Option<&str>,
    ) -> SessionResult<()> {
        let repo = SqliteSessionRepository::new(self.conn.clone());
        repo.set_current_intent_snapshot(session_id, snapshot_id)
            .await
    }

    async fn set_active_task(&self, session_id: &str, task_id: Option<&str>) -> SessionResult<()> {
        let repo = SqliteSessionRepository::new(self.conn.clone());
        repo.set_active_task(session_id, task_id).await
    }

    async fn get_session_fork_info(&self, session_id: &str) -> SessionResult<Option<ForkInfo>> {
        let repo = SqliteSessionRepository::new(self.conn.clone());
        repo.get_session_fork_info(session_id).await
    }

    async fn get_session_ref_by_internal_id(
        &self,
        session_internal_id: i64,
    ) -> SessionResult<Option<(String, Option<std::path::PathBuf>)>> {
        let repo = SqliteSessionRepository::new(self.conn.clone());
        repo.get_session_ref_by_internal_id(session_internal_id)
            .await
    }

    async fn list_child_sessions(&self, parent_id: &str) -> SessionResult<Vec<String>> {
        let repo = SqliteSessionRepository::new(self.conn.clone());
        repo.list_child_sessions(parent_id).await
    }

    // Task repository methods
    async fn create_task(&self, task: Task) -> SessionResult<Task> {
        let repo = SqliteTaskRepository::new(self.conn.clone());
        repo.create_task(task).await
    }

    async fn get_task(&self, task_id: &str) -> SessionResult<Option<Task>> {
        let repo = SqliteTaskRepository::new(self.conn.clone());
        repo.get_task(task_id).await
    }

    async fn create_and_bind_current_task(
        &self,
        session_id: &str,
        kind: TaskKind,
        expected_deliverable: String,
        acceptance_criteria: Option<String>,
        creation_key: &str,
    ) -> SessionResult<Task> {
        let session_id = session_id.to_string();
        let creation_key = creation_key.to_string();
        self.run_blocking(move |conn| {
            let tx = conn.transaction()?;
            let session_internal_id: i64 = tx.query_row(
                "SELECT id FROM sessions WHERE public_id = ?1",
                params![session_id],
                |row| row.get(0),
            )?;
            if let Some(existing) = tx
                .query_row(
                    "SELECT id, public_id, session_id, kind, status, expected_deliverable, acceptance_criteria, revision, creation_key, completion_evidence, completed_at, created_at, updated_at FROM tasks WHERE session_id = ?1 AND creation_key = ?2",
                    params![session_internal_id, creation_key],
                    map_task_row,
                )
                .optional()?
            {
                return Ok(existing);
            }
            let current_id: Option<i64> = tx.query_row(
                "SELECT active_task_id FROM sessions WHERE id = ?1",
                params![session_internal_id],
                |row| row.get(0),
            )?;
            if current_id.is_some() {
                return Err(rusqlite::Error::InvalidParameterName(
                    "current_task_conflict".to_string(),
                ));
            }
            let public_id = Uuid::now_v7().to_string();
            let now = OffsetDateTime::now_utc()
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_default();
            tx.execute(
                "INSERT INTO tasks (public_id, session_id, kind, status, expected_deliverable, acceptance_criteria, revision, creation_key, created_at, updated_at) VALUES (?1, ?2, ?3, 'active', ?4, ?5, 1, ?6, ?7, ?7)",
                params![public_id, session_internal_id, kind.to_string(), expected_deliverable, acceptance_criteria, creation_key, now],
            )?;
            let task_id = tx.last_insert_rowid();
            tx.execute(
                "UPDATE sessions SET active_task_id = ?1 WHERE id = ?2",
                params![task_id, session_internal_id],
            )?;
            let task = tx.query_row(
                "SELECT id, public_id, session_id, kind, status, expected_deliverable, acceptance_criteria, revision, creation_key, completion_evidence, completed_at, created_at, updated_at FROM tasks WHERE id = ?1",
                params![task_id],
                map_task_row,
            )?;
            tx.commit()?;
            Ok(task)
        })
        .await
        .map_err(|error| match error {
            e if e.db_message_contains("current_task_conflict") => {
                SessionError::InvalidOperation("a different current task already exists".to_string())
            }
            other => other,
        })
    }

    async fn patch_task_for_session(
        &self,
        session_id: &str,
        task_id: &str,
        expected_revision: u64,
        patch: TaskPatch,
        reason: &str,
    ) -> SessionResult<Task> {
        if reason.trim().is_empty() {
            return Err(SessionError::InvalidOperation(
                "task update reason is required".to_string(),
            ));
        }
        let session_internal_id = self.resolve_session_internal_id(session_id).await?;
        let task_id = task_id.to_string();
        self.run_blocking(move |conn| {
            let tx = conn.transaction()?;
            let current = tx.query_row(
                "SELECT id, public_id, session_id, kind, status, expected_deliverable, acceptance_criteria, revision, creation_key, completion_evidence, completed_at, created_at, updated_at FROM tasks WHERE public_id = ?1 AND session_id = ?2",
                params![task_id, session_internal_id], map_task_row,
            ).optional()?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
            if current.revision != expected_revision {
                return Err(rusqlite::Error::InvalidParameterName("revision_conflict".to_string()));
            }
            let status = patch.status.unwrap_or(current.status);
            if matches!(status, TaskStatus::Done) || matches!(current.status, TaskStatus::Done | TaskStatus::Cancelled) {
                return Err(rusqlite::Error::InvalidParameterName("invalid_task_transition".to_string()));
            }
            let deliverable = patch.expected_deliverable.or_else(|| current.expected_deliverable.clone());
            let criteria = patch.acceptance_criteria.or_else(|| current.acceptance_criteria.clone());
            let evidence = if status == TaskStatus::Cancelled {
                patch.cancellation_reason
            } else {
                current.completion_evidence.clone()
            };
            if deliverable == current.expected_deliverable
                && criteria == current.acceptance_criteria
                && status == current.status
                && evidence == current.completion_evidence
            {
                tx.commit()?;
                return Ok(current);
            }
            let now = OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339).unwrap_or_default();
            tx.execute(
                "UPDATE tasks SET expected_deliverable = ?1, acceptance_criteria = ?2, status = ?3, completion_evidence = ?4, revision = revision + 1, updated_at = ?5 WHERE id = ?6 AND revision = ?7",
                params![deliverable, criteria, status.to_string(), evidence, now, current.id, expected_revision as i64],
            )?;
            if status == TaskStatus::Active {
                let selected: Option<i64> = tx.query_row(
                    "SELECT active_task_id FROM sessions WHERE id = ?1",
                    params![session_internal_id],
                    |row| row.get(0),
                )?;
                if selected.is_some_and(|selected_id| selected_id != current.id) {
                    return Err(rusqlite::Error::InvalidParameterName(
                        "current_task_conflict".to_string(),
                    ));
                }
                tx.execute(
                    "UPDATE sessions SET active_task_id = ?1 WHERE id = ?2",
                    params![current.id, session_internal_id],
                )?;
            } else {
                tx.execute("UPDATE sessions SET active_task_id = NULL WHERE id = ?1 AND active_task_id = ?2", params![session_internal_id, current.id])?;
            }
            let task = tx.query_row(
                "SELECT id, public_id, session_id, kind, status, expected_deliverable, acceptance_criteria, revision, creation_key, completion_evidence, completed_at, created_at, updated_at FROM tasks WHERE id = ?1",
                params![current.id], map_task_row,
            )?;
            tx.commit()?;
            Ok(task)
        }).await.map_err(map_task_lifecycle_error)
    }

    async fn complete_task_for_session(
        &self,
        session_id: &str,
        task_id: &str,
        expected_revision: u64,
        completion_evidence: &str,
    ) -> SessionResult<Task> {
        if completion_evidence.trim().is_empty() {
            return Err(SessionError::InvalidOperation(
                "completion evidence is required".to_string(),
            ));
        }
        let session_internal_id = self.resolve_session_internal_id(session_id).await?;
        let task_id = task_id.to_string();
        let evidence = completion_evidence.to_string();
        self.run_blocking(move |conn| {
            let tx = conn.transaction()?;
            let current = tx.query_row(
                "SELECT id, public_id, session_id, kind, status, expected_deliverable, acceptance_criteria, revision, creation_key, completion_evidence, completed_at, created_at, updated_at FROM tasks WHERE public_id = ?1 AND session_id = ?2",
                params![task_id, session_internal_id], map_task_row,
            ).optional()?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
            if current.revision != expected_revision {
                return Err(rusqlite::Error::InvalidParameterName("revision_conflict".to_string()));
            }
            if current.kind == TaskKind::Recurring || matches!(current.status, TaskStatus::Done | TaskStatus::Cancelled) {
                return Err(rusqlite::Error::InvalidParameterName("invalid_task_transition".to_string()));
            }
            let now = OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339).unwrap_or_default();
            tx.execute("UPDATE tasks SET status = 'done', completion_evidence = ?1, completed_at = ?2, updated_at = ?2, revision = revision + 1 WHERE id = ?3 AND revision = ?4", params![evidence, now, current.id, expected_revision as i64])?;
            tx.execute("UPDATE sessions SET active_task_id = NULL WHERE id = ?1 AND active_task_id = ?2", params![session_internal_id, current.id])?;
            let task = tx.query_row(
                "SELECT id, public_id, session_id, kind, status, expected_deliverable, acceptance_criteria, revision, creation_key, completion_evidence, completed_at, created_at, updated_at FROM tasks WHERE id = ?1",
                params![current.id], map_task_row,
            )?;
            tx.commit()?;
            Ok(task)
        }).await.map_err(map_task_lifecycle_error)
    }

    async fn list_tasks(&self, session_id: &str) -> SessionResult<Vec<Task>> {
        let repo = SqliteTaskRepository::new(self.conn.clone());
        repo.list_tasks(session_id).await
    }

    async fn update_task_status(&self, task_id: &str, status: TaskStatus) -> SessionResult<()> {
        let repo = SqliteTaskRepository::new(self.conn.clone());
        repo.update_task_status(task_id, status).await
    }

    async fn update_task(&self, task: Task) -> SessionResult<()> {
        let repo = SqliteTaskRepository::new(self.conn.clone());
        repo.update_task(task).await
    }

    async fn delete_task(&self, task_id: &str) -> SessionResult<()> {
        let repo = SqliteTaskRepository::new(self.conn.clone());
        repo.delete_task(task_id).await
    }

    // Intent repository methods
    async fn create_intent_snapshot(&self, snapshot: IntentSnapshot) -> SessionResult<()> {
        let repo = SqliteIntentRepository::new(self.conn.clone());
        repo.create_intent_snapshot(snapshot).await
    }

    async fn create_and_set_current_intent_snapshot(
        &self,
        session_id: &str,
        snapshot: IntentSnapshot,
    ) -> SessionResult<IntentSnapshot> {
        let session_id = session_id.to_string();
        let query_session_id = session_id.clone();
        self.run_blocking(move |conn| {
            let tx = conn.transaction()?;
            let internal_session_id: i64 = tx.query_row(
                "SELECT id FROM sessions WHERE public_id = ?",
                params![query_session_id],
                |row| row.get(0),
            )?;
            if internal_session_id != snapshot.session_id {
                return Err(rusqlite::Error::QueryReturnedNoRows);
            }
            let stored = insert_intent_snapshot(&tx, snapshot)?;
            let updated_at = stored
                .created_at
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_default();
            let updated = tx.execute(
                "UPDATE sessions SET current_intent_snapshot_id = ?, updated_at = ? WHERE public_id = ?",
                params![stored.id, updated_at, query_session_id],
            )?;
            if updated == 0 {
                return Err(rusqlite::Error::QueryReturnedNoRows);
            }
            tx.commit()?;
            Ok(stored)
        })
        .await
        .map_err(|error| match error {
            ref e @ SessionError::Database(_) if e.is_no_rows() => {
                SessionError::SessionNotFound(session_id)
            }
            other => other,
        })
    }

    async fn get_intent_snapshot(
        &self,
        snapshot_id: &str,
    ) -> SessionResult<Option<IntentSnapshot>> {
        let repo = SqliteIntentRepository::new(self.conn.clone());
        repo.get_intent_snapshot(snapshot_id).await
    }

    async fn list_intent_snapshots(&self, session_id: &str) -> SessionResult<Vec<IntentSnapshot>> {
        let repo = SqliteIntentRepository::new(self.conn.clone());
        repo.list_intent_snapshots(session_id).await
    }

    async fn get_initial_intent_snapshot(
        &self,
        session_id: &str,
    ) -> SessionResult<Option<IntentSnapshot>> {
        let repo = SqliteIntentRepository::new(self.conn.clone());
        repo.get_initial_intent_snapshot(session_id).await
    }

    async fn get_current_intent_snapshot(
        &self,
        session_id: &str,
    ) -> SessionResult<Option<IntentSnapshot>> {
        let repo = SqliteIntentRepository::new(self.conn.clone());
        repo.get_current_intent_snapshot(session_id).await
    }

    // Decision repository methods
    async fn record_decision(&self, decision: Decision) -> SessionResult<()> {
        let repo = SqliteDecisionRepository::new(self.conn.clone());
        repo.record_decision(decision).await
    }

    async fn record_alternative(&self, alternative: Alternative) -> SessionResult<()> {
        let repo = SqliteDecisionRepository::new(self.conn.clone());
        repo.record_alternative(alternative).await
    }

    async fn get_decision(&self, decision_id: &str) -> SessionResult<Option<Decision>> {
        let repo = SqliteDecisionRepository::new(self.conn.clone());
        repo.get_decision(decision_id).await
    }

    async fn list_decisions(
        &self,
        session_id: &str,
        task_id: Option<&str>,
    ) -> SessionResult<Vec<Decision>> {
        let repo = SqliteDecisionRepository::new(self.conn.clone());
        repo.list_decisions(session_id, task_id).await
    }

    async fn list_alternatives(
        &self,
        session_id: &str,
        task_id: Option<&str>,
    ) -> SessionResult<Vec<Alternative>> {
        let repo = SqliteDecisionRepository::new(self.conn.clone());
        repo.list_alternatives(session_id, task_id).await
    }

    async fn update_decision_status(
        &self,
        decision_id: &str,
        status: DecisionStatus,
    ) -> SessionResult<()> {
        let repo = SqliteDecisionRepository::new(self.conn.clone());
        repo.update_decision_status(decision_id, status).await
    }

    async fn update_alternative_status(
        &self,
        alternative_id: &str,
        status: AlternativeStatus,
    ) -> SessionResult<()> {
        let repo = SqliteDecisionRepository::new(self.conn.clone());
        repo.update_alternative_status(alternative_id, status).await
    }

    // Progress repository methods
    async fn append_progress_entry(&self, entry: ProgressEntry) -> SessionResult<()> {
        let repo = SqliteProgressRepository::new(self.conn.clone());
        repo.append_progress_entry(entry).await
    }

    async fn get_progress_entry(&self, entry_id: &str) -> SessionResult<Option<ProgressEntry>> {
        let repo = SqliteProgressRepository::new(self.conn.clone());
        repo.get_progress_entry(entry_id).await
    }

    async fn list_progress_entries(
        &self,
        session_id: &str,
        task_id: Option<&str>,
    ) -> SessionResult<Vec<ProgressEntry>> {
        let repo = SqliteProgressRepository::new(self.conn.clone());
        repo.list_progress_entries(session_id, task_id).await
    }

    async fn list_progress_by_kind(
        &self,
        session_id: &str,
        kind: ProgressKind,
    ) -> SessionResult<Vec<ProgressEntry>> {
        let repo = SqliteProgressRepository::new(self.conn.clone());
        repo.list_progress_by_kind(session_id, kind).await
    }

    // Artifact repository methods
    async fn record_artifact(&self, artifact: Artifact) -> SessionResult<()> {
        let repo = SqliteArtifactRepository::new(self.conn.clone());
        repo.record_artifact(artifact).await
    }

    async fn get_artifact(&self, artifact_id: &str) -> SessionResult<Option<Artifact>> {
        let repo = SqliteArtifactRepository::new(self.conn.clone());
        repo.get_artifact(artifact_id).await
    }

    async fn list_artifacts(
        &self,
        session_id: &str,
        task_id: Option<&str>,
    ) -> SessionResult<Vec<Artifact>> {
        let repo = SqliteArtifactRepository::new(self.conn.clone());
        repo.list_artifacts(session_id, task_id).await
    }

    async fn list_artifacts_by_kind(
        &self,
        session_id: &str,
        kind: &str,
    ) -> SessionResult<Vec<Artifact>> {
        let repo = SqliteArtifactRepository::new(self.conn.clone());
        repo.list_artifacts_by_kind(session_id, kind).await
    }

    // Delegation repository methods
    async fn create_delegation(&self, delegation: Delegation) -> SessionResult<Delegation> {
        let repo = SqliteDelegationRepository::new(self.conn.clone());
        repo.create_delegation(delegation).await
    }

    async fn create_delegation_with_origin(
        &self,
        delegation: Delegation,
        origin: querymt_agent_core::session::domain_schedule::ScheduleOrigin,
    ) -> SessionResult<Delegation> {
        SqliteDelegationRepository::new(self.conn.clone())
            .create_with_origin(delegation, origin)
            .await
    }

    async fn delegation_origin(
        &self,
        delegation_id: &str,
    ) -> SessionResult<querymt_agent_core::session::domain_schedule::ScheduleOrigin> {
        SqliteDelegationRepository::new(self.conn.clone())
            .origin(delegation_id)
            .await
    }

    async fn get_delegation(&self, delegation_id: &str) -> SessionResult<Option<Delegation>> {
        let repo = SqliteDelegationRepository::new(self.conn.clone());
        repo.get_delegation(delegation_id).await
    }

    async fn list_delegations(&self, session_id: &str) -> SessionResult<Vec<Delegation>> {
        let repo = SqliteDelegationRepository::new(self.conn.clone());
        repo.list_delegations(session_id).await
    }

    async fn claim_delegation(
        &self,
        delegation_id: &str,
    ) -> SessionResult<querymt_agent_core::session::domain::DelegationClaim> {
        let repo = SqliteDelegationRepository::new(self.conn.clone());
        repo.claim_delegation(delegation_id).await
    }

    async fn transition_delegation_status(
        &self,
        delegation_id: &str,
        expected: DelegationStatus,
        next: DelegationStatus,
    ) -> SessionResult<bool> {
        let repo = SqliteDelegationRepository::new(self.conn.clone());
        repo.transition_delegation_status(delegation_id, expected, next)
            .await
    }

    async fn update_delegation(&self, delegation: Delegation) -> SessionResult<()> {
        let repo = SqliteDelegationRepository::new(self.conn.clone());
        repo.update_delegation(delegation).await
    }

    async fn set_delegation_planning_summary(
        &self,
        delegation_id: &str,
        planning_summary: &str,
    ) -> SessionResult<()> {
        let repo = SqliteDelegationRepository::new(self.conn.clone());
        repo.set_delegation_planning_summary(delegation_id, planning_summary)
            .await
    }

    async fn peek_revert_state(&self, session_id: &str) -> SessionResult<Option<RevertState>> {
        let session_internal_id = self.resolve_session_internal_id(session_id).await?;
        let session_id_str = session_id.to_string();

        self.run_blocking(move |conn| {
            conn.query_row(
                "SELECT public_id, message_id, snapshot_id, backend_id, workspace_root, created_at, restore_failed FROM revert_states WHERE session_id = ? ORDER BY id DESC LIMIT 1",
                params![session_internal_id],
                |row| {
                    let public_id: String = row.get(0)?;
                    let message_id: String = row.get(1)?;
                    let snapshot_id = querymt_agent_core::snapshot_id::SnapshotId::from(row.get::<_, String>(2)?);
                    let backend_id: String = row.get(3)?;
                    let workspace_root: Option<String> = row.get(4)?;
                    let created_at_str: String = row.get(5)?;
                    let restore_failed: bool = row.get(6)?;
                    let created_at = OffsetDateTime::parse(
                        &created_at_str,
                        &time::format_description::well_known::Rfc3339,
                    )
                    .unwrap_or_else(|_| OffsetDateTime::now_utc());

                    Ok(RevertState {
                        public_id,
                        session_id: session_id_str.clone(),
                        message_id,
                        snapshot_id,
                        backend_id,
                        workspace_root: workspace_root.map(PathBuf::from),
                        restore_failed,
                        created_at,
                    })
                },
            )
            .optional()
        })
        .await
    }

    async fn push_revert_state(&self, session_id: &str, state: RevertState) -> SessionResult<()> {
        let session_internal_id = self.resolve_session_internal_id(session_id).await?;

        self.run_blocking(move |conn| {
            let now = OffsetDateTime::now_utc()
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_default();
            conn.execute(
                "INSERT INTO revert_states (public_id, session_id, message_id, snapshot_id, backend_id, workspace_root, created_at, restore_failed) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    state.public_id,
                    session_internal_id,
                    state.message_id,
                    state.snapshot_id.as_str(),
                    state.backend_id,
                    state.workspace_root.as_ref().map(|p| p.to_string_lossy().into_owned()),
                    now,
                    state.restore_failed,
                ],
            )?;
            Ok(())
        })
        .await
    }

    async fn pop_revert_state(&self, session_id: &str) -> SessionResult<Option<RevertState>> {
        let session_internal_id = self.resolve_session_internal_id(session_id).await?;
        let session_id_str = session_id.to_string();

        self.run_blocking(move |conn| {
            let tx = conn.transaction()?;
            let state = tx
                .query_row(
                    "SELECT id, public_id, message_id, snapshot_id, backend_id, workspace_root, created_at, restore_failed FROM revert_states WHERE session_id = ? ORDER BY id DESC LIMIT 1",
                    params![session_internal_id],
                    |row| {
                        let id: i64 = row.get(0)?;
                        let public_id: String = row.get(1)?;
                        let message_id: String = row.get(2)?;
                        let snapshot_id =
                            querymt_agent_core::snapshot_id::SnapshotId::from(row.get::<_, String>(3)?);
                        let backend_id: String = row.get(4)?;
                        let workspace_root: Option<String> = row.get(5)?;
                        let created_at_str: String = row.get(6)?;
                        let restore_failed: bool = row.get(7)?;
                        let created_at = OffsetDateTime::parse(
                            &created_at_str,
                            &time::format_description::well_known::Rfc3339,
                        )
                        .unwrap_or_else(|_| OffsetDateTime::now_utc());

                        Ok((
                            id,
                            RevertState {
                                public_id,
                                session_id: session_id_str.clone(),
                                message_id,
                                snapshot_id,
                                backend_id,
                                workspace_root: workspace_root.map(PathBuf::from),
                                restore_failed,
                                created_at,
                            },
                        ))
                    },
                )
                .optional()?;

            if let Some((id, revert_state)) = state {
                tx.execute("DELETE FROM revert_states WHERE id = ?", params![id])?;
                tx.commit()?;
                Ok(Some(revert_state))
            } else {
                tx.commit()?;
                Ok(None)
            }
        })
        .await
    }

    async fn list_revert_states(&self, session_id: &str) -> SessionResult<Vec<RevertState>> {
        let session_internal_id = self.resolve_session_internal_id(session_id).await?;
        let session_id_str = session_id.to_string();

        self.run_blocking(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT public_id, message_id, snapshot_id, backend_id, workspace_root, created_at, restore_failed FROM revert_states WHERE session_id = ? ORDER BY id ASC",
            )?;
            let rows = stmt.query_map(params![session_internal_id], |row| {
                let public_id: String = row.get(0)?;
                let message_id: String = row.get(1)?;
                let snapshot_id = querymt_agent_core::snapshot_id::SnapshotId::from(row.get::<_, String>(2)?);
                let backend_id: String = row.get(3)?;
                let workspace_root: Option<String> = row.get(4)?;
                let created_at_str: String = row.get(5)?;
                let restore_failed: bool = row.get(6)?;
                let created_at = OffsetDateTime::parse(
                    &created_at_str,
                    &time::format_description::well_known::Rfc3339,
                )
                .unwrap_or_else(|_| OffsetDateTime::now_utc());

                Ok(RevertState {
                    public_id,
                    session_id: session_id_str.clone(),
                    message_id,
                    snapshot_id,
                    backend_id,
                    workspace_root: workspace_root.map(PathBuf::from),
                    restore_failed,
                    created_at,
                })
            })?;

            rows.collect::<Result<Vec<_>, rusqlite::Error>>()
        })
        .await
    }

    async fn clear_revert_states(&self, session_id: &str) -> SessionResult<()> {
        let session_internal_id = self.resolve_session_internal_id(session_id).await?;

        self.run_blocking(move |conn| {
            conn.execute(
                "DELETE FROM revert_states WHERE session_id = ?",
                params![session_internal_id],
            )?;
            Ok(())
        })
        .await
    }

    async fn delete_messages_after(
        &self,
        session_id: &str,
        message_id: &str,
    ) -> SessionResult<usize> {
        let session_internal_id = self.resolve_session_internal_id(session_id).await?;
        let message_internal_id = self.resolve_message_internal_id(message_id).await?;

        self.run_blocking(move |conn| {
            let tx = conn.transaction()?;

            // Delete message_parts for the target message and everything after it.
            // We use the internal auto-increment id (>= target) rather than
            // created_at timestamps which can collide at second resolution.
            tx.execute(
                "DELETE FROM message_parts WHERE message_id IN (
                    SELECT id FROM messages WHERE session_id = ? AND id >= ?
                )",
                params![session_internal_id, message_internal_id],
            )?;

            // Delete the target message and all messages after it
            let deleted: usize = tx.execute(
                "DELETE FROM messages WHERE session_id = ? AND id >= ?",
                params![session_internal_id, message_internal_id],
            )?;

            tx.commit()?;
            Ok(deleted)
        })
        .await
    }

    async fn mark_tool_results_compacted(
        &self,
        session_id: &str,
        call_ids: &[String],
    ) -> SessionResult<usize> {
        if call_ids.is_empty() {
            return Ok(0);
        }

        let session_internal_id = self.resolve_session_internal_id(session_id).await?;
        let call_ids_owned: Vec<String> = call_ids.to_vec();
        let now = time::OffsetDateTime::now_utc().unix_timestamp();

        self.run_blocking(move |conn| {
            let tx = conn.transaction()?;
            let mut total_updated = 0;

            // Get all message_parts for this session that are ToolResult type
            // Collect into Vec first to avoid borrowing issues with stmt/tx
            let parts_to_update: Vec<(i64, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT mp.id, mp.content_json
                     FROM message_parts mp
                     INNER JOIN messages m ON mp.message_id = m.id
                     WHERE m.session_id = ? AND mp.part_type = 'tool_result'",
                )?;

                stmt.query_map(params![session_internal_id], |row| {
                    let part_id: i64 = row.get(0)?;
                    let content_json: String = row.get(1)?;
                    Ok((part_id, content_json))
                })?
                .collect::<Result<Vec<_>, _>>()?
            };

            // Update each matching part
            for (part_id, content_json) in parts_to_update {
                // Parse the JSON to check if this is a matching call_id
                let mut part: serde_json::Value = serde_json::from_str(&content_json)
                    .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;

                // Check if the call_id matches one we want to compact
                let call_id = part
                    .get("data")
                    .and_then(|d| d.get("call_id"))
                    .and_then(|v| v.as_str());

                if let Some(cid) = call_id
                    && call_ids_owned.contains(&cid.to_string())
                {
                    // Check if not already compacted
                    let already_compacted = part
                        .get("data")
                        .and_then(|d| d.get("compacted_at"))
                        .map(|v| !v.is_null())
                        .unwrap_or(false);

                    if !already_compacted {
                        // Update the compacted_at field
                        if let Some(data) = part.get_mut("data")
                            && let Some(obj) = data.as_object_mut()
                        {
                            obj.insert("compacted_at".to_string(), serde_json::json!(now));
                        }

                        let updated_json = serde_json::to_string(&part)
                            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;

                        tx.execute(
                            "UPDATE message_parts SET content_json = ? WHERE id = ?",
                            params![updated_json, part_id],
                        )?;
                        total_updated += 1;
                    }
                }
            }

            tx.commit()?;
            Ok(total_updated)
        })
        .await
    }

    // ── Remote session bookmarks ─────────────────────────────────────────

    async fn save_remote_session_bookmark(
        &self,
        bookmark: &RemoteSessionBookmark,
    ) -> SessionResult<()> {
        let b = bookmark.clone();
        self.run_blocking(move |conn| {
            // Metadata-preserving UPSERT (per plan: never reset existing fields
            // to null, never overwrite the original creation time):
            // - `created_at` keeps the value from the FIRST insert.
            // - `cwd`/`title` are replaced only when the update supplies a
            //   fresh value (COALESCE(excluded, existing)).
            // - `node_id`/`peer_label` always reflect the latest confirmed node.
            conn.execute(
                "INSERT INTO remote_session_bookmarks
                     (session_id, node_id, peer_label, cwd, created_at, title, fork_origin)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(session_id) DO UPDATE SET
                     node_id = excluded.node_id,
                     peer_label = excluded.peer_label,
                     cwd = COALESCE(excluded.cwd, remote_session_bookmarks.cwd),
                     title = COALESCE(excluded.title, remote_session_bookmarks.title),
                     fork_origin = COALESCE(excluded.fork_origin, remote_session_bookmarks.fork_origin)",
                params![
                    b.session_id,
                    b.node_id,
                    b.peer_label,
                    b.cwd,
                    b.created_at,
                    b.title,
                    b.fork_origin.as_ref().map(|origin| origin.to_string()),
                ],
            )?;
            Ok(())
        })
        .await
    }

    async fn lookup_session_references(
        &self,
        session_ids: &[String],
    ) -> SessionResult<HashMap<String, querymt_agent_core::session::location::SessionReference>>
    {
        use querymt_agent_core::session::location::SessionReference;
        let ids = serde_json::to_string(session_ids)
            .map_err(|error| SessionError::InvalidOperation(error.to_string()))?;
        self.run_blocking_session(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT ids.value, s.public_id, t.title, s.cwd, s.fork_origin,
                        b.node_id, b.peer_label, b.cwd, b.created_at, b.title, b.fork_origin,
                        t.is_fallback
                 FROM json_each(?1) ids
                 LEFT JOIN sessions s ON s.public_id = ids.value
                 LEFT JOIN session_titles t ON t.id = s.id
                 LEFT JOIN remote_session_bookmarks b ON b.session_id = ids.value",
                )
                .db()?;
            let mut rows = stmt.query([ids]).db()?;
            let mut result = HashMap::new();
            while let Some(row) = rows.next().db()? {
                let id: String = row.get(0).db()?;
                let local = if row.get::<_, Option<String>>(1).db()?.is_some() {
                    Some(SessionReference::Local {
                        title: crate::session::repo_session::project_session_title(
                            row.get(2).db()?,
                            row.get(11).db()?,
                        ),
                        cwd: row.get(3).db()?,
                        fork_origin: row.get(4).db()?,
                    })
                } else {
                    None
                };
                let bookmark = if let Some(node_id) = row.get(5).db()? {
                    Some(RemoteSessionBookmark {
                        session_id: id.clone(),
                        node_id,
                        peer_label: row.get(6).db()?,
                        cwd: row.get(7).db()?,
                        created_at: row.get(8).db()?,
                        title: row.get(9).db()?,
                        fork_origin: row
                            .get::<_, Option<String>>(10)
                            .db()?
                            .and_then(|v| v.parse().ok()),
                    })
                } else {
                    None
                };
                if let Some(reference) = SessionReference::classify(local, bookmark) {
                    result.insert(id, reference);
                }
            }
            Ok(result)
        })
        .await
    }

    async fn resolve_session_locations(
        &self,
        session_ids: &[String],
    ) -> SessionResult<HashMap<String, querymt_agent_core::session::location::SessionLocation>>
    {
        if session_ids.is_empty() {
            return Ok(HashMap::new());
        }

        let session_ids = session_ids.to_vec();
        self.run_blocking_session(move |conn| {
            let mut locations = HashMap::with_capacity(session_ids.len());
            for chunk in session_ids.chunks(400) {
                let placeholders = vec!["?"; chunk.len()].join(", ");
                let tx = conn.transaction().db()?;
                let local_ids = {
                    let sql = format!(
                        "SELECT public_id FROM sessions WHERE public_id IN ({placeholders})"
                    );
                    let mut stmt = tx.prepare(&sql).db()?;
                    stmt.query_map(params_from_iter(chunk.iter().map(String::as_str)), |row| {
                        row.get::<_, String>(0)
                    })
                    .db()?
                    .collect::<Result<HashSet<_>, _>>()
                    .db()?
                };
                let bookmarks = {
                    let sql = format!(
                        "SELECT session_id, node_id, peer_label, cwd, created_at, title, fork_origin
                         FROM remote_session_bookmarks WHERE session_id IN ({placeholders})"
                    );
                    let mut stmt = tx.prepare(&sql).db()?;
                    let rows = stmt
                        .query_map(params_from_iter(chunk.iter().map(String::as_str)), |row| {
                            Ok(RemoteSessionBookmark {
                                session_id: row.get(0)?,
                                node_id: row.get(1)?,
                                peer_label: row.get(2)?,
                                cwd: row.get(3)?,
                                created_at: row.get(4)?,
                                title: row.get(5)?,
                                fork_origin: row
                                    .get::<_, Option<String>>(6)?
                                    .and_then(|origin| origin.parse().ok()),
                            })
                        })
                        .db()?;
                    rows.collect::<Result<Vec<_>, _>>()
                        .db()?
                        .into_iter()
                        .map(|bookmark| (bookmark.session_id.clone(), bookmark))
                        .collect::<HashMap<_, _>>()
                };

                for session_id in chunk {
                    let location = querymt_agent_core::session::location::classify_session_location(
                        local_ids.contains(session_id),
                        bookmarks.get(session_id).cloned(),
                    );
                    locations.insert(session_id.clone(), location);
                }
                tx.commit().db()?;
            }
            Ok(locations)
        })
        .await
    }

    async fn list_remote_session_bookmarks(&self) -> SessionResult<Vec<RemoteSessionBookmark>> {
        self.run_blocking(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT session_id, node_id, peer_label, cwd, created_at, title, fork_origin
                 FROM remote_session_bookmarks
                 ORDER BY created_at DESC",
            )?;
            let rows = stmt
                .query_map([], |row| {
                    Ok(RemoteSessionBookmark {
                        session_id: row.get(0)?,
                        node_id: row.get(1)?,
                        peer_label: row.get(2)?,
                        cwd: row.get(3)?,
                        created_at: row.get(4)?,
                        title: row.get(5)?,
                        fork_origin: row
                            .get::<_, Option<String>>(6)?
                            .and_then(|origin| origin.parse().ok()),
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
    }

    async fn get_remote_session_bookmark(
        &self,
        session_id: &str,
    ) -> SessionResult<Option<RemoteSessionBookmark>> {
        let sid = session_id.to_string();
        self.run_blocking(move |conn| {
            conn.query_row(
                "SELECT session_id, node_id, peer_label, cwd, created_at, title, fork_origin
                 FROM remote_session_bookmarks
                 WHERE session_id = ?1",
                params![sid],
                |row| {
                    Ok(RemoteSessionBookmark {
                        session_id: row.get(0)?,
                        node_id: row.get(1)?,
                        peer_label: row.get(2)?,
                        cwd: row.get(3)?,
                        created_at: row.get(4)?,
                        title: row.get(5)?,
                        fork_origin: row
                            .get::<_, Option<String>>(6)?
                            .and_then(|origin| origin.parse().ok()),
                    })
                },
            )
            .optional()
        })
        .await
    }

    async fn remove_remote_session_bookmark(&self, session_id: &str) -> SessionResult<()> {
        let sid = session_id.to_string();
        self.run_blocking(move |conn| {
            conn.execute(
                "DELETE FROM remote_session_bookmarks WHERE session_id = ?1",
                params![sid],
            )?;
            Ok(())
        })
        .await
    }
}
