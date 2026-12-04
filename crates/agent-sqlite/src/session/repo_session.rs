//! SQLite implementation of SessionRepository

use async_trait::async_trait;
use parking_lot::Mutex;
use querymt_agent_core::session::domain::{ForkInfo, ForkOrigin, ForkPointType};
use querymt_agent_core::session::error::{SessionError, SessionResult};
use querymt_agent_core::session::repository::SessionRepository;
use querymt_agent_core::session::store::{
    GeneratedTitleMode, Session, SessionTitleMutation, SessionTitleState,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

/// SQLite implementation of SessionRepository
#[derive(Clone)]
pub struct SqliteSessionRepository {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteSessionRepository {
    pub fn new(conn: Arc<Mutex<Connection>>) -> Self {
        Self { conn }
    }

    async fn run_blocking<F, R>(&self, f: F) -> SessionResult<R>
    where
        F: FnOnce(&mut Connection) -> Result<R, rusqlite::Error> + Send + 'static,
        R: Send + 'static,
    {
        crate::session::sqlite_storage::blocking::with_conn_sqlite(&self.conn, f).await
    }

    async fn resolve_session_internal_id(&self, session_public_id: &str) -> SessionResult<i64> {
        let query_value = session_public_id.to_string();
        let error_value = query_value.clone();
        match self
            .run_blocking(move |conn| {
                conn.query_row(
                    "SELECT id FROM sessions WHERE public_id = ?",
                    params![query_value],
                    |row| row.get(0),
                )
            })
            .await
        {
            Ok(id) => Ok(id),
            Err(ref e) if e.is_no_rows() => Err(SessionError::SessionNotFound(error_value)),
            Err(e) => Err(e),
        }
    }

    async fn resolve_task_internal_id(&self, task_public_id: &str) -> SessionResult<i64> {
        let query_value = task_public_id.to_string();
        let error_value = query_value.clone();
        match self
            .run_blocking(move |conn| {
                conn.query_row(
                    "SELECT id FROM tasks WHERE public_id = ?",
                    params![query_value],
                    |row| row.get(0),
                )
            })
            .await
        {
            Ok(id) => Ok(id),
            Err(ref e) if e.is_no_rows() => Err(SessionError::TaskNotFound(error_value)),
            Err(e) => Err(e),
        }
    }
}

impl SqliteSessionRepository {
    /// Create a session row; when `intent` is present the durable
    /// pending-isolation barrier is written in the same transaction.
    pub(crate) async fn create_session_with_isolation_intent(
        &self,
        name: Option<String>,
        cwd: Option<std::path::PathBuf>,
        parent_session_id: Option<String>,
        fork_origin: Option<ForkOrigin>,
        intent: Option<querymt_agent_core::session::store::PendingForkIsolation>,
        peer_origin_json: Option<String>,
    ) -> SessionResult<Session> {
        let cwd = cwd.map(|cwd| normalize_session_cwd(&cwd)).transpose()?;
        let now = OffsetDateTime::now_utc();
        let now_str = format_rfc3339(&now);
        let public_id = Uuid::now_v7().to_string();
        let public_id_for_insert = public_id.clone();
        let name_for_insert = name.clone();
        let cwd_for_insert = cwd.as_ref().map(|p| p.to_string_lossy().to_string());
        let cwd_clone = cwd.clone();

        // Resolve parent public ID to internal ID if provided.
        // If the parent is not found (e.g. deleted, or cross-store in tests),
        // proceed without the FK — fork_origin is still preserved.
        let parent_internal_id = if let Some(parent_id) = &parent_session_id {
            match self.get_session(parent_id).await {
                Ok(Some(parent_session)) => Some(parent_session.id),
                _ => {
                    tracing::debug!(
                        parent_session_id = %parent_id,
                        "Parent session not found in store; storing fork_origin without parent FK"
                    );
                    None
                }
            }
        } else {
            None
        };

        let fork_origin_str = fork_origin.as_ref().map(|fo| fo.to_string());
        let fork_origin_clone = fork_origin;

        let intent_json = intent
            .map(|intent| serde_json::to_string(&intent))
            .transpose()
            .map_err(|err| SessionError::InvalidOperation(err.to_string()))?;
        let inserted_id = self
            .run_blocking(move |conn| {
                // Take the write lock up front (honoring the busy timeout)
                // rather than upgrading a deferred read transaction, which
                // fails immediately with "database is locked" when other
                // processes write concurrently.
                let tx = conn
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                tx.execute(
                    "INSERT INTO sessions (public_id, name, cwd, created_at, updated_at, current_intent_snapshot_id, active_task_id, llm_config_id, parent_session_id, fork_origin, session_kind, fork_point_type, fork_point_ref, fork_instructions, peer_origin_json) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    params![
                        public_id_for_insert,
                        name_for_insert,
                        cwd_for_insert,
                        now_str,
                        now_str,
                        Option::<i64>::None,
                        Option::<i64>::None,
                        Option::<i64>::None,
                        parent_internal_id,
                        fork_origin_str,
                        Option::<String>::None,
                        Option::<String>::None,
                        Option::<String>::None,
                        Option::<String>::None,
                        peer_origin_json,
                    ],
                )?;
                let inserted = tx.last_insert_rowid();
                // The non-runnable isolation barrier commits atomically with
                // the session row: interruption can never leave an isolated
                // session looking like a legacy local one.
                if let Some(intent_json) = intent_json {
                    tx.execute(
                        "INSERT INTO session_fork_isolation_intents (session_id, intent_json) VALUES (?, ?)",
                        params![inserted, intent_json],
                    )?;
                }
                tx.commit()?;
                Ok(inserted)
            })
            .await?;

        Ok(Session {
            id: inserted_id,
            public_id,
            name,
            cwd: cwd_clone,
            created_at: Some(now),
            updated_at: Some(now),
            current_intent_snapshot_id: None,
            active_task_id: None,
            llm_config_id: None,
            parent_session_id: parent_internal_id,
            fork_origin: fork_origin_clone,
            session_kind: None,
            fork_point_type: None,
            fork_point_ref: None,
            fork_instructions: None,
        })
    }
}

#[async_trait]
impl SessionRepository for SqliteSessionRepository {
    async fn create_session(
        &self,
        name: Option<String>,
        cwd: Option<std::path::PathBuf>,
        parent_session_id: Option<String>,
        fork_origin: Option<ForkOrigin>,
    ) -> SessionResult<Session> {
        self.create_session_with_isolation_intent(
            name,
            cwd,
            parent_session_id,
            fork_origin,
            None,
            None,
        )
        .await
    }

    async fn get_session(&self, session_id: &str) -> SessionResult<Option<Session>> {
        let session_id = session_id.to_string();
        self.run_blocking(move |conn| {
            conn.query_row(
                "SELECT id, public_id, name, cwd, created_at, updated_at, current_intent_snapshot_id, active_task_id, llm_config_id, parent_session_id, fork_origin, session_kind, fork_point_type, fork_point_ref, fork_instructions FROM sessions WHERE public_id = ?",
                params![session_id],
                map_row_to_session,
            )
            .optional()
        })
        .await
    }

    async fn list_sessions(&self) -> SessionResult<Vec<Session>> {
        self.run_blocking(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, public_id, name, cwd, created_at, updated_at, current_intent_snapshot_id, active_task_id, llm_config_id, parent_session_id, fork_origin, session_kind, fork_point_type, fork_point_ref, fork_instructions FROM sessions ORDER BY updated_at DESC",
            )?;
            let sessions_iter = stmt.query_map([], map_row_to_session)?;
            sessions_iter.collect::<Result<Vec<_>, _>>()
        })
        .await
    }

    async fn delete_session(&self, session_id: &str) -> SessionResult<()> {
        let session_id = session_id.to_string();
        let session_id_for_delete = session_id.clone();
        let affected = self
            .run_blocking(move |conn| {
                conn.execute(
                    "DELETE FROM sessions WHERE public_id = ?",
                    params![session_id_for_delete],
                )
            })
            .await?;

        if affected == 0 {
            return Err(SessionError::SessionNotFound(session_id));
        }
        Ok(())
    }

    async fn set_session_name(
        &self,
        session_id: &str,
        name: Option<String>,
    ) -> SessionResult<String> {
        Ok(self
            .set_manual_session_title(session_id, name)
            .await?
            .state
            .updated_at)
    }

    fn supports_session_titles(&self) -> bool {
        true
    }

    async fn get_session_title_state(
        &self,
        session_id: &str,
    ) -> SessionResult<Option<SessionTitleState>> {
        let session_id = session_id.to_owned();
        self.run_blocking(move |conn| read_title_state(conn, &session_id))
            .await
    }

    async fn set_manual_session_title(
        &self,
        session_id: &str,
        name: Option<String>,
    ) -> SessionResult<SessionTitleMutation> {
        let id = session_id.to_owned();
        self.run_blocking(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(before) = read_title_state(&tx, &id)? else {
                return Ok(None);
            };
            let now = format_rfc3339(&OffsetDateTime::now_utc());
            tx.execute(
                "UPDATE sessions SET name = ?, updated_at = ?, title_revision = title_revision + 1
                 WHERE public_id = ?",
                params![name, now, id],
            )?;
            let mutation = title_mutation(&tx, &id, before)?;
            tx.commit()?;
            Ok(Some(mutation))
        })
        .await?
        .ok_or_else(|| SessionError::SessionNotFound(session_id.to_owned()))
    }

    async fn claim_automatic_session_title(&self, session_id: &str) -> SessionResult<Option<u64>> {
        let id = session_id.to_owned();
        self.run_blocking(move |conn| {
            conn.query_row(
                "UPDATE sessions SET automatic_title_claimed = 1
                 WHERE public_id = ? AND automatic_title_claimed = 0
                 RETURNING CASE WHEN name IS NULL AND generated_title IS NULL THEN title_revision END",
                [&id],
                |row| row.get::<_, Option<i64>>(0)?.map(|value| title_revision(0, value)).transpose(),
            ).optional().map(Option::flatten)
        }).await
    }

    async fn commit_generated_session_title(
        &self,
        session_id: &str,
        expected_revision: u64,
        title: String,
        mode: GeneratedTitleMode,
    ) -> SessionResult<Option<SessionTitleMutation>> {
        let Ok(expected_revision) = i64::try_from(expected_revision) else {
            return Ok(None);
        };
        let id = session_id.to_owned();
        self.run_blocking(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(before) = read_title_state(&tx, &id)? else { return Ok(None) };
            let changed = match mode {
                GeneratedTitleMode::Automatic => tx.execute(
                    "UPDATE sessions SET generated_title = ?1, title_revision = title_revision + 1
                     WHERE public_id = ?2 AND title_revision = ?3 AND automatic_title_claimed = 1
                       AND name IS NULL AND generated_title IS NULL",
                    params![title, id, expected_revision],
                )?,
                GeneratedTitleMode::Replace => {
                    let now = format_rfc3339(&OffsetDateTime::now_utc());
                    tx.execute(
                        "UPDATE sessions SET generated_title = ?1, title_revision = title_revision + 1,
                             name = NULL, updated_at = ?4
                         WHERE public_id = ?2 AND title_revision = ?3",
                        params![title, id, expected_revision, now],
                    )?
                }
            };
            if changed == 0 {
                return Ok(None);
            }
            let mutation = title_mutation(&tx, &id, before)?;
            tx.commit()?;
            Ok(Some(mutation))
        }).await
    }

    async fn set_session_cwd(
        &self,
        session_id: &str,
        cwd: Option<std::path::PathBuf>,
    ) -> SessionResult<()> {
        let cwd = cwd.map(|cwd| normalize_session_cwd(&cwd)).transpose()?;
        let session_id = session_id.to_string();
        let cwd_for_write = cwd.as_ref().map(|p| p.to_string_lossy().to_string());
        let updated_at = format_rfc3339(&OffsetDateTime::now_utc());

        self.run_blocking(move |conn| {
            let affected = conn.execute(
                "UPDATE sessions SET cwd = ?, updated_at = ? WHERE public_id = ?",
                params![cwd_for_write, updated_at, session_id],
            )?;
            if affected == 0 {
                return Err(rusqlite::Error::QueryReturnedNoRows);
            }
            Ok(())
        })
        .await?;

        Ok(())
    }

    async fn set_current_intent_snapshot(
        &self,
        session_id: &str,
        snapshot_id: Option<&str>,
    ) -> SessionResult<()> {
        let session_internal_id = self.resolve_session_internal_id(session_id).await?;
        let snapshot_internal_id = parse_optional_numeric_id(snapshot_id, "snapshot")?;
        let updated_at = format_rfc3339(&OffsetDateTime::now_utc());

        self.run_blocking(move |conn| {
            let affected = conn.execute(
                "UPDATE sessions SET current_intent_snapshot_id = ?, updated_at = ? WHERE id = ?",
                params![snapshot_internal_id, updated_at, session_internal_id],
            )?;
            if affected == 0 {
                return Err(rusqlite::Error::QueryReturnedNoRows);
            }
            Ok(())
        })
        .await
    }

    async fn set_active_task(&self, session_id: &str, task_id: Option<&str>) -> SessionResult<()> {
        let session_internal_id = self.resolve_session_internal_id(session_id).await?;
        let internal_task_id = if let Some(task_id) = task_id {
            Some(self.resolve_task_internal_id(task_id).await?)
        } else {
            None
        };
        let updated_at = format_rfc3339(&OffsetDateTime::now_utc());

        self.run_blocking(move |conn| {
            let affected = conn.execute(
                "UPDATE sessions SET active_task_id = ?, updated_at = ? WHERE id = ?",
                params![internal_task_id, updated_at, session_internal_id],
            )?;
            if affected == 0 {
                return Err(rusqlite::Error::QueryReturnedNoRows);
            }
            Ok(())
        })
        .await
    }

    async fn fork_session(
        &self,
        parent_id: &str,
        fork_point_type: ForkPointType,
        fork_point_ref: &str,
        fork_origin: ForkOrigin,
        additional_instructions: Option<String>,
    ) -> SessionResult<String> {
        let parent_public_id = parent_id.to_string();
        let parent_session = self
            .get_session(&parent_public_id)
            .await?
            .ok_or_else(|| SessionError::SessionNotFound(parent_public_id.clone()))?;
        let parent_internal_id = parent_session.id;
        let parent_llm_config_id = parent_session.llm_config_id;
        let parent_cwd = parent_session
            .cwd
            .as_ref()
            .map(|p| p.to_string_lossy().to_string());
        let now = OffsetDateTime::now_utc();
        let now_str = format_rfc3339(&now);
        let fork_name = format!("Fork of {}", parent_public_id);
        let new_public_id = Uuid::now_v7().to_string();
        let new_public_id_for_insert = new_public_id.clone();
        let fork_point_ref_str = fork_point_ref.to_string();
        let fork_origin_str = fork_origin.to_string();
        let fork_point_type_str = fork_point_type.to_string();
        let instructions_for_insert = additional_instructions;

        self.run_blocking(move |conn| {
            let tx = conn.transaction()?;
            tx.execute(
                "INSERT INTO sessions (public_id, name, cwd, created_at, updated_at, llm_config_id, parent_session_id, fork_origin, session_kind, fork_point_type, fork_point_ref, fork_instructions) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    new_public_id_for_insert,
                    fork_name,
                    parent_cwd,
                    now_str,
                    now_str,
                    parent_llm_config_id,
                    parent_internal_id,
                    fork_origin_str,
                    Option::<String>::None,
                    fork_point_type_str,
                    fork_point_ref_str,
                    instructions_for_insert,
                ],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await?;
        Ok(new_public_id)
    }

    async fn get_session_fork_info(&self, session_id: &str) -> SessionResult<Option<ForkInfo>> {
        if let Some(session) = self.get_session(session_id).await? {
            if session.parent_session_id.is_none() {
                return Ok(None);
            }
            Ok(Some(ForkInfo {
                parent_session_id: session.parent_session_id,
                fork_origin: session.fork_origin,
                fork_point_type: session.fork_point_type,
                fork_point_ref: session.fork_point_ref,
                fork_instructions: session.fork_instructions,
            }))
        } else {
            Ok(None)
        }
    }

    async fn get_session_ref_by_internal_id(
        &self,
        session_internal_id: i64,
    ) -> SessionResult<Option<(String, Option<std::path::PathBuf>)>> {
        self.run_blocking(move |conn| {
            conn.query_row(
                "SELECT public_id, cwd FROM sessions WHERE id = ?",
                params![session_internal_id],
                |row| {
                    let public_id: String = row.get(0)?;
                    let cwd: Option<String> = row.get(1)?;
                    Ok((public_id, cwd))
                },
            )
            .optional()
        })
        .await
        .map(|opt| opt.map(|(public_id, cwd)| (public_id, cwd.map(std::path::PathBuf::from))))
    }

    async fn list_child_sessions(&self, parent_id: &str) -> SessionResult<Vec<String>> {
        let parent_internal_id = self.resolve_session_internal_id(parent_id).await?;
        self.run_blocking(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT public_id FROM sessions WHERE parent_session_id = ? ORDER BY created_at ASC",
            )?;
            let ids_iter = stmt.query_map(params![parent_internal_id], |row| row.get(0))?;
            ids_iter.collect::<Result<Vec<String>, _>>()
        })
        .await
    }
}

pub(super) fn project_session_title(title: Option<String>, is_fallback: bool) -> Option<String> {
    if is_fallback {
        title.map(|summary| {
            querymt_agent_core::session::projection::truncate_with_ellipsis(&summary, 80)
        })
    } else {
        title
    }
}

fn title_revision(column: usize, value: i64) -> rusqlite::Result<u64> {
    u64::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(column, value))
}

fn read_title_state(
    conn: &Connection,
    session_id: &str,
) -> rusqlite::Result<Option<SessionTitleState>> {
    conn.query_row(
        "SELECT t.title, t.is_fallback, s.updated_at, s.title_revision
         FROM sessions s JOIN session_titles t ON t.id = s.id WHERE s.public_id = ?",
        [session_id],
        |row| {
            Ok(SessionTitleState {
                title: project_session_title(row.get(0)?, row.get(1)?),
                updated_at: row.get(2)?,
                revision: title_revision(3, row.get(3)?)?,
            })
        },
    )
    .optional()
}

fn title_mutation(
    conn: &Connection,
    id: &str,
    before: SessionTitleState,
) -> rusqlite::Result<SessionTitleMutation> {
    let state = read_title_state(conn, id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    Ok(SessionTitleMutation {
        title_changed: before.title != state.title,
        activity_changed: before.updated_at != state.updated_at,
        state,
    })
}

fn normalize_session_cwd(cwd: &Path) -> SessionResult<PathBuf> {
    let absolute = if cwd.is_absolute() {
        cwd.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| SessionError::InvalidOperation(format!("Failed to resolve cwd: {e}")))?
            .join(cwd)
    };
    Ok(absolute.components().collect())
}

fn format_rfc3339(dt: &OffsetDateTime) -> String {
    dt.format(&Rfc3339).unwrap_or_default()
}

fn parse_rfc3339(value: &str) -> Result<OffsetDateTime, rusqlite::Error> {
    OffsetDateTime::parse(value, &Rfc3339).map_err(|_| rusqlite::Error::InvalidQuery)
}

fn map_row_to_session(row: &rusqlite::Row) -> Result<Session, rusqlite::Error> {
    let created_at = parse_rfc3339(&row.get::<_, String>(4)?)?;
    let updated_at = parse_rfc3339(&row.get::<_, String>(5)?)?;

    Ok(Session {
        id: row.get(0)?,
        public_id: row.get(1)?,
        name: row.get(2)?,
        cwd: row
            .get::<_, Option<String>>(3)?
            .map(std::path::PathBuf::from),
        created_at: Some(created_at),
        updated_at: Some(updated_at),
        current_intent_snapshot_id: row.get(6)?,
        active_task_id: row.get(7)?,
        llm_config_id: row.get(8)?,
        parent_session_id: row.get(9)?,
        fork_origin: row
            .get::<_, Option<String>>(10)?
            .and_then(|s| s.parse::<ForkOrigin>().ok()),
        session_kind: row.get(11)?,
        fork_point_type: row
            .get::<_, Option<String>>(12)?
            .and_then(|s| s.parse::<ForkPointType>().ok()),
        fork_point_ref: row.get(13)?,
        fork_instructions: row.get(14)?,
    })
}

fn parse_optional_numeric_id(value: Option<&str>, label: &str) -> SessionResult<Option<i64>> {
    if let Some(value) = value {
        value
            .parse::<i64>()
            .map(Some)
            .map_err(|_| SessionError::InvalidOperation(format!("Invalid {} id: {}", label, value)))
    } else {
        Ok(None)
    }
}
