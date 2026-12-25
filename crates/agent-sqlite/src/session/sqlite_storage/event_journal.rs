use crate::error::{SqliteResultExt, session_db_error};
use async_trait::async_trait;
use rusqlite::{OptionalExtension, params};
use uuid::Uuid;

use querymt_agent_core::events::{AgentEventKind, DurableEvent, EventOrigin};
use querymt_agent_core::session::domain::DelegationStatus;
use querymt_agent_core::session::error::{SessionError, SessionResult};
use querymt_agent_core::session::projection::{
    EventJournal, HistoryPageDirection, NewDurableEvent, RunLifecycle, SelectionRepeat,
    last_unfinished_run_in, slice_history_page,
};

use querymt_agent_core::replay::todo_plan_of;

use super::content_store;
use super::todo_plan::{project_todo_plan, recompute_todo_plan};
use super::{SqliteStorage, blocking};
use crate::session::repo_delegation::transition_status as end_delegation;

/// Columns read for a [`DurableEvent`], in the order [`read_raw`]
/// expects. `j` is the `journal_sessions` row, `e` the `event_journal` row.
const EVENT_COLUMNS: &str = "e.event_id, e.stream_seq, j.public_id, e.timestamp, e.origin, \
     e.source_node, e.payload_json, e.session_seq";

/// The events of one session: the session resolves through the unique index on
/// `journal_sessions.public_id`, then its events through the per-session
/// indexes. `CROSS JOIN` fixes that order for the planner.
const SESSION_EVENTS: &str =
    "FROM journal_sessions j CROSS JOIN event_journal e ON e.session_ref = j.id";

/// Query behind [`EventJournal::load_session_range`].
///
/// Each branch repeats the predicate of one partial order index
/// (`idx_event_journal_session_order` for local rows,
/// `idx_event_journal_relayed_order` for relayed rows) so SQLite searches that
/// index by session and number range; the compound select merges the two
/// ordered branches (`MERGE (UNION ALL)`).
/// `range_read_uses_the_per_session_order_indexes` checks the plan.
pub(super) const LOAD_SESSION_RANGE_SQL: &str = "\
     SELECT e.event_id, e.stream_seq, ?1 AS public_id, e.timestamp, e.origin, \
            e.source_node, e.payload_json, e.session_seq \
     FROM event_journal e \
     WHERE e.session_ref = (SELECT id FROM journal_sessions WHERE public_id = ?1) \
       AND e.session_seq IS NOT NULL AND e.source_node_id IS NULL \
       AND e.session_seq > ?2 AND e.session_seq <= ?3 \
     UNION ALL \
     SELECT e.event_id, e.stream_seq, ?1, e.timestamp, e.origin, \
            e.source_node, e.payload_json, e.session_seq \
     FROM event_journal e \
     WHERE e.session_ref = (SELECT id FROM journal_sessions WHERE public_id = ?1) \
       AND e.session_seq IS NOT NULL AND e.source_node_id IS NOT NULL \
       AND e.session_seq > ?2 AND e.session_seq <= ?3 \
     ORDER BY session_seq";

/// Query behind [`EventJournal::last_provider_changed`]. The literal kind
/// lets SQLite use the partial index `idx_event_journal_provider_changed`:
/// one index probe, no scan of the session's other rows, whatever the
/// journal's length.
pub(super) const LAST_PROVIDER_CHANGED_SQL: &str = "\
     SELECT e.event_id, e.stream_seq, j.public_id, e.timestamp, e.origin, \
            e.source_node, e.payload_json, e.session_seq \
     FROM journal_sessions j CROSS JOIN event_journal e ON e.session_ref = j.id \
     WHERE j.public_id = ?1 AND e.kind = 'provider_changed' \
     ORDER BY e.stream_seq DESC \
     LIMIT 1";

/// The configuration and node a session's runs use, as `get_session_control`
/// resolves them: the active mode's binding, else the session row's. No row
/// when the session has no control state.
const CURRENT_BINDING_SQL: &str = "\
     SELECT CASE WHEN b.mode IS NULL THEN s.llm_config_id ELSE b.llm_config_id END, \
            CASE WHEN b.mode IS NULL THEN s.provider_node_id ELSE b.provider_node_id END \
     FROM sessions s \
     JOIN session_control_states c ON c.session_id = s.id \
     LEFT JOIN session_mode_model_bindings b \
       ON b.session_id = s.id AND b.mode = c.active_mode \
     WHERE s.public_id = ?1";

/// Query behind [`EventJournal::latest_source_seq`]. `source_seq IS NOT NULL`
/// repeats the predicate of `idx_event_journal_source_identity`, so SQLite
/// searches that index by session and source and reads no other row.
pub(super) const LATEST_SOURCE_SEQ_SQL: &str = "SELECT MAX(source_seq) FROM event_journal \
     WHERE session_ref = (SELECT id FROM journal_sessions WHERE public_id = ?1) \
       AND source_node_id = ?2 AND source_seq IS NOT NULL";

/// Query behind [`EventJournal::last_unfinished_run`].
///
/// The `kind IN (...)` list must match the predicate of the partial index
/// `idx_event_journal_run_lifecycle` exactly (same literals, same order):
/// SQLite only uses a partial index when the query predicate matches it
/// structurally, and bound parameters never do. The literals are the
/// `RUN_STARTED_TAG` / `RUN_COMPLETED_TAG` values;
/// `last_unfinished_run_query_uses_run_lifecycle_index` checks both.
pub(super) const LAST_UNFINISHED_RUN_SQL: &str = "SELECT e.kind, json_extract(e.payload_json, '$.data.run_id') \
     FROM event_journal e \
     WHERE e.session_ref = (SELECT id FROM journal_sessions WHERE public_id = ?1) \
     AND e.kind IN ('run_started', 'run_completed') \
     AND e.origin = 'local' \
     ORDER BY e.stream_seq ASC";

#[async_trait]
impl EventJournal for SqliteStorage {
    async fn append_durable(&self, event: &NewDurableEvent) -> SessionResult<DurableEvent> {
        let event_clone = event.clone();

        // One transaction, so a todowrite's plan row never lags its event.
        blocking::with_conn(&self.conn, move |conn| {
            insert_single_transactional(conn, &event_clone)
        })
        .await
    }

    async fn append_durable_batch(
        &self,
        events: &[NewDurableEvent],
    ) -> Vec<SessionResult<DurableEvent>> {
        if events.is_empty() {
            return Vec::new();
        }
        let batch = events.to_vec();
        let count = batch.len();

        let joined =
            blocking::with_conn(&self.conn, move |conn| Ok(insert_batch(conn, &batch))).await;
        match joined {
            Ok(results) => results,
            Err(e) => {
                // The whole batch failed together. `SessionError` is not
                // `Clone`, so the first slot keeps the typed error and the
                // others carry its rendered chain.
                let message = e.to_string();
                let mut first = Some(e);
                (0..count)
                    .map(|_| {
                        Err(first
                            .take()
                            .unwrap_or_else(|| SessionError::Other(message.clone())))
                    })
                    .collect()
            }
        }
    }

    async fn append_delegation_end(
        &self,
        event: &NewDurableEvent,
        from: &[DelegationStatus],
    ) -> SessionResult<Option<DurableEvent>> {
        let Some((delegation_id, end)) = event.kind.delegation_end() else {
            return Err(SessionError::InvalidOperation(format!(
                "a {} event does not end a delegation",
                event.kind.tag()
            )));
        };
        let delegation_id = delegation_id.to_owned();
        let event = event.clone();
        let from = from.to_vec();
        blocking::with_conn(&self.conn, move |conn| {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(session_db_error)?;
            let mut ended = false;
            for status in from {
                ended =
                    end_delegation(&tx, &delegation_id, status, end).map_err(session_db_error)?;
                if ended {
                    break;
                }
            }
            if !ended {
                return Ok(None);
            }
            let inserted = insert_journal_event(
                &tx,
                &event,
                event.source_node_id.as_deref(),
                event.source_seq,
            )
            .map_err(session_db_error)?
            .ok_or_else(duplicate_source_rejected)?;
            tx.commit().map_err(session_db_error)?;
            Ok(Some(inserted))
        })
        .await
    }

    async fn append_selection(
        &self,
        event: &NewDurableEvent,
        repeat: SelectionRepeat,
    ) -> SessionResult<Option<DurableEvent>> {
        if !matches!(event.kind, AgentEventKind::ProviderChanged { .. }) {
            return Err(SessionError::InvalidOperation(format!(
                "a {} event does not record a model selection",
                event.kind.tag()
            )));
        }
        let event = event.clone();
        blocking::with_conn(&self.conn, move |conn| {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(session_db_error)?;
            if !selection_is_current(&tx, &event) || selection_is_recorded(&tx, &event, repeat) {
                return Ok(None);
            }
            let inserted = insert_journal_event(
                &tx,
                &event,
                event.source_node_id.as_deref(),
                event.source_seq,
            )
            .map_err(session_db_error)?
            .ok_or_else(duplicate_source_rejected)?;
            tx.commit().map_err(session_db_error)?;
            Ok(Some(inserted))
        })
        .await
    }

    async fn max_session_seq(&self, session_id: &str) -> SessionResult<i64> {
        let key = session_id.to_string();
        blocking::with_conn_sqlite(&self.conn, move |conn| {
            conn.query_row(
                // Local numbering only: relayed rows carry the host's numbers.
                // The `session_seq IS NOT NULL` term lets SQLite answer MAX from
                // the partial unique index instead of scanning the session's rows.
                "SELECT COALESCE(MAX(session_seq), 0) FROM event_journal \
                 WHERE session_ref = (SELECT id FROM journal_sessions WHERE public_id = ?1) \
                 AND source_node_id IS NULL AND session_seq IS NOT NULL",
                params![key],
                |row| row.get::<_, i64>(0),
            )
        })
        .await
    }

    async fn load_session_stream(
        &self,
        session_id: &str,
        after_seq: Option<i64>,
        limit: Option<usize>,
    ) -> SessionResult<Vec<DurableEvent>> {
        let session_id = session_id.to_string();

        blocking::with_conn_sqlite(&self.conn, move |conn| {
            let after = after_seq.unwrap_or(0);
            // SQLite's negative LIMIT means unlimited; explicit limits never wrap.
            let lim = limit.map_or(-1, |limit| i64::try_from(limit).unwrap_or(i64::MAX));

            let mut stmt = conn.prepare_cached(&format!(
                "SELECT {EVENT_COLUMNS} {SESSION_EVENTS} \
                 WHERE j.public_id = ?1 AND e.stream_seq > ?2 \
                 ORDER BY e.stream_seq ASC \
                 LIMIT ?3"
            ))?;

            // Read in index order (no temp sort), then restore production
            // order only if the journal holds out-of-order sequenced rows.
            let mut events = query_events(conn, &mut stmt, params![session_id, after, lim])?;
            restore_production_order(&mut events);

            Ok(events)
        })
        .await
    }

    async fn load_delegation_terminals(
        &self,
        session_id: &str,
        delegation_ids: &[String],
    ) -> SessionResult<Vec<DurableEvent>> {
        if delegation_ids.is_empty() {
            return Ok(Vec::new());
        }
        let session_id = session_id.to_string();
        let ids = serde_json::to_string(delegation_ids)
            .map_err(|err| SessionError::Other(err.to_string()))?;
        blocking::with_conn_sqlite(&self.conn, move |conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {EVENT_COLUMNS} {SESSION_EVENTS} WHERE j.public_id = ?1 \
                 AND e.kind IN (?3, ?4, ?5) \
                 AND json_extract(e.payload_json, '$.data.delegation_id') IN (SELECT value FROM json_each(?2)) \
                 ORDER BY e.stream_seq ASC"
            ))?;
            query_events(
                conn,
                &mut stmt,
                params![
                    session_id,
                    ids,
                    AgentEventKind::DELEGATION_COMPLETED_TAG,
                    AgentEventKind::DELEGATION_FAILED_TAG,
                    AgentEventKind::DELEGATION_CANCELLED_TAG,
                ],
            )
        })
        .await
    }

    async fn last_provider_changed(&self, session_id: &str) -> SessionResult<Option<DurableEvent>> {
        let session_id = session_id.to_string();

        blocking::with_conn_sqlite(&self.conn, move |conn| {
            let mut stmt = conn.prepare_cached(LAST_PROVIDER_CHANGED_SQL)?;
            Ok(query_events(conn, &mut stmt, params![session_id])?
                .into_iter()
                .next())
        })
        .await
    }

    async fn last_unfinished_run(&self, session_id: &str) -> SessionResult<Option<String>> {
        let session_id = session_id.to_string();

        blocking::with_conn_sqlite(&self.conn, move |conn| {
            // Only run lifecycle rows are decoded; the partial run lifecycle
            // index bounds the scan to this session. Only this node's own
            // events count: mirrored events of a remote host describe runs
            // that host owns and closes, so they must never look orphaned
            // here (even after the session's bookmark is gone).
            let mut stmt = conn.prepare_cached(LAST_UNFINISHED_RUN_SQL)?;
            let rows = stmt
                .query_map(params![session_id], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(last_unfinished_run_in(rows.into_iter().filter_map(
                |(kind, run_id)| {
                    let run_id = run_id?;
                    match kind.as_str() {
                        AgentEventKind::RUN_STARTED_TAG => Some((RunLifecycle::Started, run_id)),
                        AgentEventKind::RUN_COMPLETED_TAG => {
                            Some((RunLifecycle::Completed, run_id))
                        }
                        _ => None,
                    }
                },
            )))
        })
        .await
    }

    async fn load_session_page(
        &self,
        session_id: &str,
        after_seq: Option<i64>,
        limit: Option<usize>,
    ) -> SessionResult<Vec<DurableEvent>> {
        let session_id = session_id.to_string();

        blocking::with_conn_sqlite(&self.conn, move |conn| {
            let after = after_seq.unwrap_or(0);
            let lim = limit.map_or(-1, |limit| i64::try_from(limit).unwrap_or(i64::MAX));
            let mut stmt = conn.prepare_cached(&format!(
                "SELECT {EVENT_COLUMNS} {SESSION_EVENTS} \
                 WHERE j.public_id = ?1 AND e.stream_seq > ?2 \
                 ORDER BY e.stream_seq ASC \
                 LIMIT ?3"
            ))?;
            query_events(conn, &mut stmt, params![session_id, after, lim])
        })
        .await
    }

    async fn load_session_page_before(
        &self,
        session_id: &str,
        before_seq: Option<i64>,
        limit: usize,
    ) -> SessionResult<Vec<DurableEvent>> {
        let session_id = session_id.to_string();

        blocking::with_conn_sqlite(&self.conn, move |conn| {
            let before = before_seq.unwrap_or(i64::MAX);
            let lim = i64::try_from(limit).unwrap_or(i64::MAX);
            let mut stmt = conn.prepare_cached(&format!(
                "SELECT {EVENT_COLUMNS} {SESSION_EVENTS} \
                 WHERE j.public_id = ?1 AND e.stream_seq < ?2 \
                 ORDER BY e.stream_seq DESC \
                 LIMIT ?3"
            ))?;
            let mut events = query_events(conn, &mut stmt, params![session_id, before, lim])?;
            events.reverse();
            Ok(events)
        })
        .await
    }

    async fn preview_tail(
        &self,
        session_id: &str,
    ) -> SessionResult<Option<(Vec<DurableEvent>, Option<String>)>> {
        let session_id = session_id.to_string();
        blocking::with_conn_sqlite(&self.conn, move |conn| {
            let tx = conn.transaction()?;
            let undo: Option<String> = tx.query_row(
                "SELECT r.message_id FROM revert_states r JOIN sessions s ON s.id = r.session_id
                 WHERE s.public_id = ?1 AND r.restore_failed = 0 ORDER BY r.id DESC LIMIT 1",
                [&session_id], |r| r.get(0),
            ).optional()?;
            // The budget counts the shared content an event references, which
            // the read resolves into it, not only the stored text: each text
            // at its size as a JSON string (`json_quote`), escapes included,
            // once per reference: `event_blobs` links a blob once per event
            // even when the payload refers to it several times, and the read
            // expands every reference. A reference is stored as
            // `\u001eqmt-blob:<id>"` (or `qmt-json:` for a tool definition);
            // the closing quote keeps id 12 from matching id 123.
            // A database opened without migrations may not have the content
            // store yet.
            let shared_bytes = if content_store::exists(&tx)? {
                "+ COALESCE((SELECT SUM(length(CAST(json_quote(b.content) AS BLOB)) * MAX(1,
                                 (length(e.payload_json) - length(replace(e.payload_json, 'qmt-blob:' || l.blob_id || '\"', '')))
                                     / length('qmt-blob:' || l.blob_id || '\"')
                                 + (length(e.payload_json) - length(replace(e.payload_json, 'qmt-json:' || l.blob_id || '\"', '')))
                                     / length('qmt-json:' || l.blob_id || '\"')))
                             FROM event_blobs l JOIN content_blobs b ON b.id = l.blob_id
                             WHERE l.stream_seq = e.stream_seq), 0)"
            } else {
                ""
            };
            let mut candidates = tx.prepare(&format!(
                "SELECT e.stream_seq, CASE
                    WHEN e.origin = 'local' AND e.kind IN ('run_started', 'run_completed', 'prompt_received', 'assistant_message_stored', 'tool_call_start')
                    THEN length(CAST(e.payload_json AS BLOB)) {shared_bytes}
                 END FROM event_journal e
                 WHERE e.session_ref = (SELECT id FROM journal_sessions WHERE public_id = ?1)
                 ORDER BY e.stream_seq DESC LIMIT 512",
            ))?;
            let mut payload = tx.prepare(&format!(
                "SELECT {EVENT_COLUMNS} {SESSION_EVENTS}
                 WHERE j.public_id = ?1 AND e.stream_seq = ?2 AND e.origin = 'local'"
            ))?;
            let mut rows = candidates.query([&session_id])?;
            let mut events = Vec::new();
            let mut budget = 2 * 1024 * 1024_i64;
            while let Some(row) = rows.next()? {
                let Some(bytes) = row.get::<_, Option<i64>>(1)? else { continue };
                if bytes > budget {
                    break;
                }
                budget -= bytes;
                let seq: i64 = row.get(0)?;
                events.extend(query_events(&tx, &mut payload, params![session_id, seq])?);
            }
            events.reverse();
            Ok(Some((events, undo)))
        }).await
    }

    async fn load_history_page(
        &self,
        session_id: &str,
        source_node_id: Option<&str>,
        direction: HistoryPageDirection,
        limit: usize,
    ) -> SessionResult<Vec<(i64, DurableEvent)>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let Some(node_id) = source_node_id else {
            let events = match direction {
                HistoryPageDirection::Forward { after } => {
                    self.load_session_page(session_id, Some(after), Some(limit))
                        .await?
                }
                HistoryPageDirection::Backward { before } => {
                    self.load_session_page_before(session_id, before, limit)
                        .await?
                }
            };
            return Ok(events
                .into_iter()
                .map(|event| (event.stream_seq, event))
                .collect());
        };
        let session = session_id.to_owned();
        let node = node_id.to_owned();
        let paged = blocking::with_conn(
            &self.conn,
            move |conn| -> SessionResult<Option<Vec<(i64, DurableEvent)>>> {
                let (cursor, complete) = read_sync_row(conn, &session, &node).db()?;
                let mut covered = read_coverage(conn, &session, &node).db()?;
                if cursor > 0 {
                    covered.insert(1, cursor);
                }
                if !complete && covered.is_empty() {
                    // Cursorless legacy copies are visible: take the slow path.
                    return Ok(None);
                }
                let read = |lo: i64,
                            hi: i64,
                            desc: bool,
                            take: usize|
                 -> SessionResult<Vec<(i64, DurableEvent)>> {
                    let sql = format!(
                        "SELECT {EVENT_COLUMNS}, e.source_seq {SESSION_EVENTS} \
                         WHERE j.public_id = ?1 AND e.source_node_id = ?2 \
                         AND e.source_seq BETWEEN ?3 AND ?4 \
                         ORDER BY e.source_seq {} LIMIT ?5",
                        if desc { "DESC" } else { "ASC" }
                    );
                    let mut stmt = conn.prepare_cached(&sql).db()?;
                    let take = i64::try_from(take).unwrap_or(i64::MAX);
                    query_positioned(
                        conn,
                        &mut stmt,
                        params![session, node, lo, hi, take],
                        |position, event| Some((position.unwrap_or(0), event)),
                    )
                    .db()
                };
                let mut out: Vec<(i64, DurableEvent)> = Vec::new();
                match direction {
                    HistoryPageDirection::Forward { after } => {
                        for &(a, b) in covered.ranges() {
                            if b <= after {
                                continue;
                            }
                            let lo = a.max(after.saturating_add(1));
                            out.extend(read(lo, b, false, limit - out.len())?);
                            if out.len() >= limit {
                                break;
                            }
                        }
                    }
                    HistoryPageDirection::Backward { before } => {
                        for &(a, b) in covered.ranges().iter().rev() {
                            let hi = before.map_or(b, |before| b.min(before.saturating_sub(1)));
                            if hi < a {
                                continue;
                            }
                            out.extend(read(a, hi, true, limit - out.len())?);
                            if out.len() >= limit {
                                break;
                            }
                        }
                        out.reverse();
                    }
                }
                Ok(Some(out))
            },
        )
        .await?;
        match paged {
            Some(page) => Ok(page),
            None => {
                let history = self.load_remote_history(session_id, node_id).await?;
                Ok(slice_history_page(history, direction, limit))
            }
        }
    }

    async fn load_session_range(
        &self,
        session_id: &str,
        after_session_seq: i64,
        up_to_session_seq: Option<i64>,
    ) -> SessionResult<Vec<DurableEvent>> {
        let session_id = session_id.to_string();

        blocking::with_conn_sqlite(&self.conn, move |conn| {
            let upper = up_to_session_seq.unwrap_or(i64::MAX);
            // Two branches, one per partial order index (local and relayed rows),
            // merged in order: no temporary sort and no read of other rows.
            let mut stmt = conn.prepare_cached(LOAD_SESSION_RANGE_SQL)?;
            query_events(
                conn,
                &mut stmt,
                params![session_id, after_session_seq, upper],
            )
        })
        .await
    }

    async fn load_global_stream(
        &self,
        after_seq: Option<i64>,
        limit: Option<usize>,
    ) -> SessionResult<Vec<DurableEvent>> {
        blocking::with_conn_sqlite(&self.conn, move |conn| {
            let after = after_seq.unwrap_or(0);
            // SQLite's negative LIMIT means unlimited; explicit limits never wrap.
            let lim = limit.map_or(-1, |limit| i64::try_from(limit).unwrap_or(i64::MAX));

            let mut stmt = conn.prepare_cached(&format!(
                "SELECT {EVENT_COLUMNS} \
                 FROM event_journal e JOIN journal_sessions j ON j.id = e.session_ref \
                 WHERE e.stream_seq > ? \
                 ORDER BY e.stream_seq ASC \
                 LIMIT ?"
            ))?;

            query_events(conn, &mut stmt, params![after, lim])
        })
        .await
    }

    async fn delete_session_events_range(
        &self,
        session_id: &str,
        from_seq: i64,
        before_seq: Option<i64>,
    ) -> SessionResult<usize> {
        let session_id = session_id.to_string();
        let before_seq = before_seq.unwrap_or(i64::MAX);

        let result = blocking::with_conn_sqlite(&self.conn, move |conn| {
            // Conversation-tail deletion must not erase incurred spend or the
            // evidence that generation happened without an accounting basis:
            // * attempt start/settlement records are the accounting ledger;
            // * a request-end without `accounting` is a legacy generation
            //   record whose cost cannot be reconstructed, so it is kept to
            //   keep historical coverage honestly incomplete.
            // Run lifecycle rows are kept as well: the delete starts at a
            // prompt inside a run, so removing only some of a run's
            // start/completion pair would leave it open or start-less.
            // Model selections (`provider_changed`) are kept because undo
            // does not revert the selection: the rows still describe the one
            // in force, and the next run compares its window against them.
            // Retained rows keep their numbers; the resulting gaps are valid.
            let tx = conn.unchecked_transaction()?;
            let deleted = tx.execute(
                "DELETE FROM event_journal \
                 WHERE session_ref = (SELECT id FROM journal_sessions WHERE public_id = ?1) \
                    AND stream_seq >= ?2 AND stream_seq < ?3 \
                    AND kind NOT IN (?4, ?5, ?6, ?7, ?8) \
                   AND NOT (kind = ?9 \
                            AND json_extract(payload_json, '$.data.accounting') IS NULL)",
                params![
                    session_id,
                    from_seq,
                    before_seq,
                    AgentEventKind::LLM_ATTEMPT_STARTED_TAG,
                    AgentEventKind::LLM_ATTEMPT_SETTLED_TAG,
                    AgentEventKind::RUN_STARTED_TAG,
                    AgentEventKind::RUN_COMPLETED_TAG,
                    AgentEventKind::PROVIDER_CHANGED_TAG,
                    AgentEventKind::LLM_REQUEST_END_TAG,
                ],
            )?;
            if deleted > 0 {
                tx.execute(
                    "INSERT INTO event_journal_history_epoch (session_id, epoch) VALUES (?1, 1) \
                     ON CONFLICT(session_id) DO UPDATE SET epoch = epoch + 1",
                    params![session_id],
                )?;
                // The cut may have removed the session's last todowrite.
                let session_db_id: Option<i64> = tx
                    .query_row(
                        "SELECT id FROM sessions WHERE public_id = ?1",
                        params![session_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                if let Some(session_db_id) = session_db_id {
                    recompute_todo_plan(&tx, session_db_id)?;
                }
            }
            tx.commit()?;
            Ok(deleted)
        })
        .await;
        self.wake_maintenance();
        result
    }

    async fn history_epoch(&self, session_id: &str) -> SessionResult<u64> {
        let session_id = session_id.to_string();

        blocking::with_conn_sqlite(&self.conn, move |conn| {
            let epoch: Option<i64> = conn
                .query_row(
                    "SELECT epoch FROM event_journal_history_epoch WHERE session_id = ?1",
                    params![session_id],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(epoch.unwrap_or(0).max(0) as u64)
        })
        .await
    }

    async fn append_durable_from_source(
        &self,
        event: &NewDurableEvent,
    ) -> SessionResult<Option<DurableEvent>> {
        let (source_node_id, source_seq) = match (&event.source_node_id, event.source_seq) {
            (Some(node_id), Some(seq)) => (node_id.clone(), seq),
            _ => {
                return Err(SessionError::Other(
                    "append_durable_from_source requires source_node_id and source_seq; \
                     use append_durable for events without source identity"
                        .to_string(),
                ));
            }
        };
        let event_clone = event.clone();

        blocking::with_conn(&self.conn, move |conn| {
            // Duplicate replay is a no-op (plan §15/§16): no insert and no
            // stream_seq allocation. The source-existence check, sequence
            // allocation, and insert all run inside one Immediate transaction
            // so concurrent writers serialize at the database level (not just
            // in-process via the connection mutex); the partial unique index
            // (idx_event_journal_source_identity) remains the durable backstop.
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .db()?;

            let existing: Option<i64> = tx
                .query_row(
                    "SELECT stream_seq FROM event_journal \
                     WHERE session_ref = (SELECT id FROM journal_sessions WHERE public_id = ?1) \
                       AND source_node_id = ?2 AND source_seq = ?3",
                    params![event_clone.session_id, source_node_id, source_seq],
                    |row| row.get(0),
                )
                .optional()
                .db()?;
            if existing.is_some() {
                return Ok(None);
            }

            let inserted =
                insert_journal_event(&tx, &event_clone, Some(&source_node_id), Some(source_seq))
                    .db()?;
            if inserted.is_none() {
                // Lost the race against a concurrent duplicate writer: dropping
                // the transaction rolls back (releasing the allocated sequence)
                // and the replay reports no-op.
                return Ok(None);
            }
            tx.commit().db()?;
            Ok(inserted)
        })
        .await
    }

    async fn latest_source_seq(
        &self,
        session_id: &str,
        source_node_id: &str,
    ) -> SessionResult<Option<i64>> {
        let session_id = session_id.to_string();
        let source_node_id = source_node_id.to_string();

        blocking::with_conn_sqlite(&self.conn, move |conn| {
            conn.query_row(
                LATEST_SOURCE_SEQ_SQL,
                params![session_id, source_node_id],
                |row| row.get(0),
            )
        })
        .await
    }

    async fn remote_sync_cursor(
        &self,
        session_id: &str,
        source_node_id: &str,
    ) -> SessionResult<Option<i64>> {
        let session_id = session_id.to_owned();
        let source_node_id = source_node_id.to_owned();
        blocking::with_conn_sqlite(&self.conn, move |conn| {
            conn.query_row(
                "SELECT source_seq FROM remote_session_sync WHERE session_id = ?1 AND source_node_id = ?2",
                params![session_id, source_node_id],
                |row| row.get(0),
            ).optional()
        }).await
    }

    async fn advance_remote_sync_cursor(
        &self,
        session_id: &str,
        source_node_id: &str,
        source_seq: i64,
        complete: bool,
    ) -> SessionResult<()> {
        let session_id = session_id.to_owned();
        let source_node_id = source_node_id.to_owned();
        blocking::with_conn_sqlite(&self.conn, move |conn| {
            conn.execute(
                "INSERT INTO remote_session_sync (session_id, source_node_id, source_seq, complete)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (session_id, source_node_id) DO UPDATE SET
                 source_seq = MAX(source_seq, excluded.source_seq),
                 complete = MAX(complete, excluded.complete)",
                params![session_id, source_node_id, source_seq, complete],
            )
            .map(|_| ())
        })
        .await
    }

    async fn load_remote_session_stream(
        &self,
        session_id: &str,
        source_node_id: &str,
    ) -> SessionResult<Vec<DurableEvent>> {
        let session_id = session_id.to_owned();
        let source_node_id = source_node_id.to_owned();
        blocking::with_conn_sqlite(&self.conn, move |conn| {
            // Legacy rows remain intact. Once an authoritative snapshot is
            // complete, prefer it over cursorless copies of the same history.
            let mut stmt = conn.prepare(&format!(
                "SELECT {EVENT_COLUMNS} {SESSION_EVENTS} WHERE j.public_id = ?1 AND (
                     e.source_node_id = ?2 OR (e.source_node_id IS NULL AND NOT EXISTS (
                         SELECT 1 FROM remote_session_sync
                         WHERE session_id = ?1 AND source_node_id = ?2 AND complete = 1
                     ))
                 ) ORDER BY CASE WHEN e.source_seq IS NULL THEN 0 ELSE 1 END, e.source_seq, e.stream_seq"
            ))?;
            query_events(conn, &mut stmt, params![session_id, source_node_id])
        }).await
    }

    async fn load_remote_history(
        &self,
        session_id: &str,
        source_node_id: &str,
    ) -> SessionResult<Vec<(i64, DurableEvent)>> {
        let session_id = session_id.to_owned();
        let source_node_id = source_node_id.to_owned();
        blocking::with_conn(&self.conn, move |conn| {
            let (cursor, complete) = read_sync_row(conn, &session_id, &source_node_id).db()?;
            let mut covered = read_coverage(conn, &session_id, &source_node_id).db()?;
            if cursor > 0 {
                covered.insert(1, cursor);
            }
            // Cursorless legacy copies stay visible only until any
            // source-identified history exists for this session.
            let include_legacy = !complete && covered.is_empty();
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {EVENT_COLUMNS}, e.source_seq {SESSION_EVENTS} \
                     WHERE j.public_id = ?1 AND ( \
                         e.source_node_id = ?2 OR (e.source_node_id IS NULL AND ?3)) \
                     ORDER BY CASE WHEN e.source_seq IS NULL THEN 0 ELSE 1 END, e.source_seq, e.stream_seq"
                ))
                .db()?;
            query_positioned(
                conn,
                &mut stmt,
                params![session_id, source_node_id, include_legacy],
                |source_seq, event| match source_seq {
                    Some(seq) if covered.contains(seq) => Some((seq, event)),
                    Some(_) => None,
                    None => Some((event.stream_seq, event)),
                },
            )
            .db()
        })
        .await
    }

    async fn remote_coverage(
        &self,
        session_id: &str,
        source_node_id: &str,
    ) -> SessionResult<Vec<(i64, i64)>> {
        let session_id = session_id.to_owned();
        let source_node_id = source_node_id.to_owned();
        blocking::with_conn(&self.conn, move |conn| {
            Ok(read_coverage(conn, &session_id, &source_node_id)
                .db()?
                .ranges()
                .to_vec())
        })
        .await
    }

    async fn add_remote_coverage(
        &self,
        session_id: &str,
        source_node_id: &str,
        start: i64,
        end: i64,
    ) -> SessionResult<()> {
        let session_id = session_id.to_owned();
        let source_node_id = source_node_id.to_owned();
        blocking::with_conn(&self.conn, move |conn| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).db()?;
            let mut set = read_coverage(&tx, &session_id, &source_node_id).db()?;
            set.insert(start, end);
            tx.execute(
                "DELETE FROM remote_session_coverage WHERE session_id = ?1 AND source_node_id = ?2",
                params![session_id, source_node_id],
            ).db()?;
            for (a, b) in set.ranges() {
                tx.execute(
                    "INSERT INTO remote_session_coverage (session_id, source_node_id, start_seq, end_seq) \
                     VALUES (?1, ?2, ?3, ?4)",
                    params![session_id, source_node_id, a, b],
                ).db()?;
            }
            tx.commit().db()?;
            Ok(())
        })
        .await
    }

    async fn remote_history_epoch(
        &self,
        session_id: &str,
        source_node_id: &str,
    ) -> SessionResult<Option<u64>> {
        let session_id = session_id.to_owned();
        let source_node_id = source_node_id.to_owned();
        blocking::with_conn(&self.conn, move |conn| {
            let epoch: Option<i64> = conn
                .query_row(
                    "SELECT epoch FROM remote_session_epoch WHERE session_id = ?1 AND source_node_id = ?2",
                    params![session_id, source_node_id],
                    |row| row.get(0),
                )
                .optional().db()?;
            Ok(epoch.map(|epoch| epoch.max(0) as u64))
        })
        .await
    }

    async fn set_remote_history_epoch(
        &self,
        session_id: &str,
        source_node_id: &str,
        epoch: u64,
    ) -> SessionResult<()> {
        let session_id = session_id.to_owned();
        let source_node_id = source_node_id.to_owned();
        blocking::with_conn(&self.conn, move |conn| {
            conn.execute(
                "INSERT INTO remote_session_epoch (session_id, source_node_id, epoch) VALUES (?1, ?2, ?3) \
                 ON CONFLICT (session_id, source_node_id) DO UPDATE SET epoch = excluded.epoch",
                params![session_id, source_node_id, i64::try_from(epoch).unwrap_or(i64::MAX)],
            ).db()?;
            Ok(())
        })
        .await
    }

    async fn reset_remote_source(
        &self,
        session_id: &str,
        source_node_id: &str,
    ) -> SessionResult<usize> {
        let session_id = session_id.to_owned();
        let source_node_id = source_node_id.to_owned();
        let result = blocking::with_conn(&self.conn, move |conn| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).db()?;
            let deleted = tx.execute(
                "DELETE FROM event_journal \
                 WHERE session_ref = (SELECT id FROM journal_sessions WHERE public_id = ?1) \
                   AND source_node_id = ?2",
                params![session_id, source_node_id],
            ).db()?;
            tx.execute(
                "DELETE FROM remote_session_coverage WHERE session_id = ?1 AND source_node_id = ?2",
                params![session_id, source_node_id],
            ).db()?;
            tx.execute(
                "DELETE FROM remote_session_epoch WHERE session_id = ?1 AND source_node_id = ?2",
                params![session_id, source_node_id],
            ).db()?;
            // Cursor back to 0 but marked authoritative, so cursorless legacy
            // copies of the rewritten history never reappear.
            tx.execute(
                "INSERT INTO remote_session_sync (session_id, source_node_id, source_seq, complete) \
                 VALUES (?1, ?2, 0, 1) \
                 ON CONFLICT (session_id, source_node_id) DO UPDATE SET source_seq = 0, complete = 1",
                params![session_id, source_node_id],
            ).db()?;
            tx.commit().db()?;
            Ok(deleted)
        })
        .await;
        self.wake_maintenance();
        result
    }

    async fn max_stream_seq(&self, session_id: &str) -> SessionResult<i64> {
        let session_id = session_id.to_string();

        blocking::with_conn_sqlite(&self.conn, move |conn| {
            conn.query_row(
                "SELECT COALESCE(MAX(stream_seq), 0) FROM event_journal \
                 WHERE session_ref = (SELECT id FROM journal_sessions WHERE public_id = ?1)",
                params![session_id],
                |row| row.get(0),
            )
        })
        .await
    }
}

/// Remote sync cursor and completeness flag (`(0, false)` when absent).
fn read_sync_row(
    conn: &rusqlite::Connection,
    session_id: &str,
    source_node_id: &str,
) -> Result<(i64, bool), rusqlite::Error> {
    Ok(conn
        .query_row(
            "SELECT source_seq, complete FROM remote_session_sync \
             WHERE session_id = ?1 AND source_node_id = ?2",
            params![session_id, source_node_id],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)? != 0)),
        )
        .optional()?
        .unwrap_or((0, false)))
}

/// Stored transferred `source_seq` ranges of one remote source.
fn read_coverage(
    conn: &rusqlite::Connection,
    session_id: &str,
    source_node_id: &str,
) -> Result<querymt_agent_core::session::ranges::RangeSet, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT start_seq, end_seq FROM remote_session_coverage \
         WHERE session_id = ?1 AND source_node_id = ?2 ORDER BY start_seq",
    )?;
    let ranges = stmt
        .query_map(params![session_id, source_node_id], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(querymt_agent_core::session::ranges::RangeSet::from_ranges(
        ranges,
    ))
}

/// Whether the `provider_changed` `event` names the session's current binding.
/// A session without control state has none to differ from; one that cannot be
/// read is not confirmed.
fn selection_is_current(conn: &rusqlite::Connection, event: &NewDurableEvent) -> bool {
    let AgentEventKind::ProviderChanged {
        config_id,
        provider_node_id,
        ..
    } = &event.kind
    else {
        return false;
    };
    let current = conn
        .query_row(CURRENT_BINDING_SQL, params![event.session_id], |row| {
            Ok((
                row.get::<_, Option<i64>>(0)?,
                row.get::<_, Option<String>>(1)?,
            ))
        })
        .optional();
    match current {
        Ok(None) => true,
        Ok(Some((config, node))) => config == Some(*config_id) && node == *provider_node_id,
        Err(err) => {
            log::warn!(
                "session {}: model binding unreadable, selection not recorded: {err}",
                event.session_id
            );
            false
        }
    }
}

/// Whether the session's most recent `provider_changed` already records
/// `event`. One that cannot be read does not.
fn selection_is_recorded(
    conn: &rusqlite::Connection,
    event: &NewDurableEvent,
    repeat: SelectionRepeat,
) -> bool {
    let last = conn
        .prepare_cached(LAST_PROVIDER_CHANGED_SQL)
        .and_then(|mut stmt| query_events(conn, &mut stmt, params![event.session_id]));
    match last {
        Ok(last) => last
            .first()
            .is_some_and(|last| repeat.matches(&last.kind, &event.kind)),
        Err(err) => {
            log::warn!(
                "session {}: last selection unreadable: {err}",
                event.session_id
            );
            false
        }
    }
}

/// Shared event-journal insertion: derives the storage columns from the event,
/// resolves the session key, and inserts the row (its rowid is the stream sequence). Returns `None`
/// when the partial source-identity unique index
/// (`idx_event_journal_source_identity`) suppressed the insert as a duplicate
/// replay of `(session_ref, source_node_id, source_seq)`; unrelated constraint
/// failures still propagate.
fn insert_journal_event(
    conn: &rusqlite::Connection,
    event: &NewDurableEvent,
    source_node_id: Option<&str>,
    source_seq: Option<i64>,
) -> Result<Option<DurableEvent>, rusqlite::Error> {
    // Unset producer sequence is stored as NULL, never 0, so the unique
    // (session_ref, session_seq) index only constrains real sequence numbers.
    let session_seq = event.session_seq.filter(|seq| *seq > 0);
    let kind_tag = event.kind.tag();

    let plain_json = serde_json::to_string(&event.kind)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    // Long strings and tool definitions go to the content store (design D4).
    let interned = content_store::intern(conn, &plain_json)?;
    let payload_json = interned.text;

    let origin_str = match &event.origin {
        EventOrigin::Local => "local",
        EventOrigin::Remote => "remote",
        EventOrigin::Unknown(s) => s.as_str(),
    };

    let event_uuid = Uuid::now_v7();
    let timestamp = time::OffsetDateTime::now_utc().unix_timestamp();

    // The session's integer key. Relayed sessions have no `sessions` row, so
    // the journal keeps its own table of ids. A known session is a read only:
    // the upsert counts as a changed row and rewrites the key's pages on every
    // append. It stays for the miss, so a row another connection inserted
    // still yields its id (design D5).
    let known: Option<i64> = conn
        .prepare_cached("SELECT id FROM journal_sessions WHERE public_id = ?1")?
        .query_row(params![event.session_id], |row| row.get(0))
        .optional()?;
    let session_ref: i64 = match known {
        Some(id) => id,
        None => conn
            .prepare_cached(
                "INSERT INTO journal_sessions (public_id) VALUES (?1) \
                 ON CONFLICT (public_id) DO UPDATE SET public_id = excluded.public_id \
                 RETURNING id",
            )?
            .query_row(params![event.session_id], |row| row.get(0))?,
    };

    // `stream_seq` is the rowid (AUTOINCREMENT, never reused). The conflict
    // target matches idx_event_journal_source_identity so duplicate replays are
    // skipped here instead of surfacing as constraint errors.
    let inserted = conn
        .prepare_cached(
            "INSERT INTO event_journal \
             (session_ref, session_seq, timestamp, origin, source_node, source_node_id, source_seq, kind, event_id, payload_json) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (session_ref, source_node_id, source_seq) \
             WHERE source_node_id IS NOT NULL AND source_seq IS NOT NULL DO NOTHING",
        )?
        .execute(params![
            session_ref,
            session_seq,
            timestamp,
            origin_str,
            event.source_node,
            source_node_id,
            source_seq,
            kind_tag,
            event_uuid,
            payload_json,
        ])?;
    if inserted == 0 {
        return Ok(None);
    }
    let stream_seq = conn.last_insert_rowid();
    content_store::link_event(conn, stream_seq, &interned.blob_ids)?;
    let event_id = event_uuid.hyphenated().to_string();

    // The tool name is matched first; arguments are parsed only for todowrite.
    if let Some(entries) = todo_plan_of(&event.kind) {
        project_todo_plan(conn, &event.session_id, &entries)?;
    }

    Ok(Some(DurableEvent {
        event_id,
        stream_seq,
        session_seq: session_seq.unwrap_or(0),
        session_id: event.session_id.clone(),
        timestamp,
        origin: event.origin.clone(),
        source_node: event.source_node.clone(),
        kind: event.kind.clone(),
    }))
}

/// Reorder events read in `stream_seq` (insert) order into producer
/// `session_seq` order.
///
/// Rows with `session_seq == 0` (legacy or unsequenced annotations) keep their
/// insert-order slot; the sequenced rows are sorted among the slots they
/// occupy. Already ordered input (the common case) is left untouched without
/// allocating.
fn restore_production_order(events: &mut [DurableEvent]) {
    let is_ordered = events
        .iter()
        .filter(|event| event.session_seq > 0)
        .map(|event| event.session_seq)
        .is_sorted();
    if is_ordered {
        return;
    }
    let slots: Vec<usize> = events
        .iter()
        .enumerate()
        .filter_map(|(index, event)| (event.session_seq > 0).then_some(index))
        .collect();
    let mut sequenced: Vec<DurableEvent> = slots.iter().map(|&i| events[i].clone()).collect();
    sequenced.sort_by_key(|event| (event.session_seq, event.stream_seq));
    for (slot, event) in slots.into_iter().zip(sequenced) {
        events[slot] = event;
    }
}

/// Persist a batch in one transaction. Each event runs in its own savepoint,
/// so one rejected event (a duplicate source identity or a constraint failure)
/// rolls back alone and its neighbours are kept.
fn insert_batch(
    conn: &mut rusqlite::Connection,
    events: &[NewDurableEvent],
) -> Vec<SessionResult<DurableEvent>> {
    let begin = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate);
    // Nothing of the batch is written yet: when another connection held the
    // write lock past the busy timeout, each event gets its own transaction
    // instead of the batch failing. Those transactions share one busy
    // timeout between them (see `insert_one_by_one`).
    let busy = match &begin {
        Err(err)
            if matches!(
                crate::error::classify(err),
                querymt_agent_core::session::error::DbErrorKind::Busy
            ) =>
        {
            Some(err.to_string())
        }
        _ => None,
    };
    if let Some(err) = busy {
        drop(begin);
        log::debug!("journal batch could not start, writing events one by one: {err}");
        return insert_one_by_one(conn, events);
    }
    let mut tx = match begin {
        Ok(tx) => tx,
        Err(err) => return failed_batch(events.len(), err),
    };
    let mut results = Vec::with_capacity(events.len());
    for event in events {
        let result = (|| {
            let savepoint = tx.savepoint().map_err(session_db_error)?;
            let inserted = insert_journal_event(
                &savepoint,
                event,
                event.source_node_id.as_deref(),
                event.source_seq,
            )
            .map_err(session_db_error)?
            .ok_or_else(duplicate_source_rejected)?;
            savepoint.commit().map_err(session_db_error)?;
            Ok(inserted)
        })();
        match result {
            // Some errors (disk full, I/O, `RAISE(ROLLBACK)`) make SQLite roll
            // back the whole transaction. Nothing of the batch is stored then,
            // and a further savepoint would start and commit on its own.
            Err(err) if tx.is_autocommit() => return failed_batch_with(events.len(), err),
            other => results.push(other),
        }
    }
    match tx.commit() {
        Ok(()) => results,
        Err(err) => failed_batch(events.len(), err),
    }
}

/// Writes each event in its own transaction after a batch could not start.
///
/// Waiting for the write lock is bounded across all of them by one busy
/// timeout of the connection, not one per event, so a batch blocked by another
/// connection returns within about two busy timeouts (the failed batch start
/// plus this budget). Once the budget is spent, the remaining events are not
/// attempted: each is answered with an `SQLITE_BUSY` database error (transient,
/// nothing stored), so the caller can retry or report them like any other
/// busy write. The connection's busy timeout is restored afterwards.
fn insert_one_by_one(
    conn: &mut rusqlite::Connection,
    events: &[NewDurableEvent],
) -> Vec<SessionResult<DurableEvent>> {
    let budget = conn
        .pragma_query_value(None, "busy_timeout", |row| row.get::<_, i64>(0))
        .map(|ms| std::time::Duration::from_millis(ms.max(0) as u64))
        .unwrap_or(std::time::Duration::from_secs(5));
    let deadline = std::time::Instant::now() + budget;
    let mut results = Vec::with_capacity(events.len());
    for event in events {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            results.push(Err(busy_budget_spent()));
            continue;
        }
        if let Err(err) = conn.busy_timeout(remaining) {
            results.push(Err(session_db_error(err)));
            continue;
        }
        results.push(insert_single_transactional(conn, event));
    }
    if let Err(err) = conn.busy_timeout(budget) {
        log::warn!("could not restore the journal busy timeout: {err}");
    }
    results
}

/// The error of an event not attempted because its batch spent its lock wait.
fn busy_budget_spent() -> SessionError {
    session_db_error(rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
        Some("journal write lock not acquired within the batch's busy timeout".into()),
    ))
}

/// Every event of a batch failed together with `err`; the first slot keeps the
/// typed error and the others carry its rendered chain.
fn failed_batch(count: usize, err: rusqlite::Error) -> Vec<SessionResult<DurableEvent>> {
    failed_batch_with(count, session_db_error(err))
}

fn failed_batch_with(count: usize, first: SessionError) -> Vec<SessionResult<DurableEvent>> {
    let message = first.to_string();
    let mut first = Some(first);
    (0..count)
        .map(|_| {
            Err(first
                .take()
                .unwrap_or_else(|| SessionError::Other(message.clone())))
        })
        .collect()
}

/// Persist one event in its own transaction. The sequence allocation, the
/// event row and the todo-plan projection commit together or not at all, so a
/// failed projection or a rejected duplicate leaves no partial append behind.
fn insert_single_transactional(
    conn: &mut rusqlite::Connection,
    event: &NewDurableEvent,
) -> SessionResult<DurableEvent> {
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(session_db_error)?;
    let inserted = insert_journal_event(
        &tx,
        event,
        event.source_node_id.as_deref(),
        event.source_seq,
    )
    .map_err(session_db_error)?
    .ok_or_else(duplicate_source_rejected)?;
    tx.commit().map_err(session_db_error)?;
    Ok(inserted)
}

/// The error for an append the source-identity unique index suppressed.
fn duplicate_source_rejected() -> SessionError {
    SessionError::Other(
        "duplicate source-identity event rejected by the journal unique index".to_string(),
    )
}

/// A journal row as stored: the payload is not decoded yet because it may
/// hold references to shared content.
struct RawEvent {
    event_id: String,
    stream_seq: i64,
    session_id: String,
    timestamp: i64,
    origin: EventOrigin,
    source_node: Option<String>,
    payload_json: String,
    session_seq: i64,
    /// The extra column 8 (`source_seq`) of the paged and remote reads.
    position: Option<i64>,
}

fn read_raw(row: &rusqlite::Row) -> Result<RawEvent, rusqlite::Error> {
    // Read first so a bad id can name its row.
    let stream_seq: i64 = row.get(1)?;
    let session_id: String = row.get(2)?;
    // The id is the 16-byte UUID; an id that was not a canonical UUID when the
    // journal was rebuilt is kept as text.
    let event_id: String = match row.get_ref(0)? {
        rusqlite::types::ValueRef::Blob(bytes) => Uuid::from_slice(bytes)
            .map(|id| id.hyphenated().to_string())
            .map_err(|err| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Blob,
                    Box::new(crate::error::CorruptStoredRow {
                        what: format!("event id of event {stream_seq} of session {session_id}"),
                        source: Box::new(err),
                    }),
                )
            })?,
        rusqlite::types::ValueRef::Text(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        other => {
            return Err(rusqlite::Error::InvalidColumnType(
                0,
                "event_id".to_string(),
                other.data_type(),
            ));
        }
    };
    let origin_str: String = row.get(4)?;
    let origin = match origin_str.as_str() {
        "local" => EventOrigin::Local,
        "remote" => EventOrigin::Remote,
        other => EventOrigin::Unknown(other.to_string()),
    };
    let position = if row.as_ref().column_count() > 8 {
        row.get::<_, Option<i64>>(8)?
    } else {
        None
    };
    Ok(RawEvent {
        event_id,
        stream_seq,
        session_id,
        timestamp: row.get(3)?,
        origin,
        source_node: row.get(5)?,
        payload_json: row.get(6)?,
        session_seq: row.get::<_, Option<i64>>(7)?.unwrap_or(0),
        position,
    })
}

/// Rows decoded per blob query. Bounds the stored text held at once to one
/// batch, so a long read does not keep every stored payload next to the
/// decoded events.
const DECODE_BATCH: usize = 256;

/// Reads and decodes the rows of `stmt` with their extra column 8, in one
/// read snapshot, and keeps what `emit` makes of each row (position and
/// event) in order. Rows are decoded in batches of [`DECODE_BATCH`],
/// resolving the shared content of each batch with one query. Each event is
/// handed to `emit` as it is built, so callers that reshape or filter the
/// rows do not copy every event through another vector.
fn query_positioned<P: rusqlite::Params, O>(
    conn: &rusqlite::Connection,
    stmt: &mut rusqlite::Statement,
    params: P,
    mut emit: impl FnMut(Option<i64>, DurableEvent) -> Option<O>,
) -> Result<Vec<O>, rusqlite::Error> {
    content_store::in_snapshot(conn, || {
        let plain = content_store::PlainRows::load(conn)?;
        let mut out = Vec::new();
        let mut batch = Vec::with_capacity(DECODE_BATCH);
        let mut rows = stmt.query(params)?;
        while let Some(row) = rows.next()? {
            batch.push(read_raw(row)?);
            if batch.len() == DECODE_BATCH {
                decode_positioned(
                    conn,
                    &plain,
                    std::mem::take(&mut batch),
                    &mut out,
                    &mut emit,
                )?;
            }
        }
        decode_positioned(conn, &plain, batch, &mut out, &mut emit)?;
        Ok(out)
    })
}

/// Reads and decodes the rows of `stmt`, resolving their shared content
/// batch by batch (see [`query_positioned`]).
fn query_events<P: rusqlite::Params>(
    conn: &rusqlite::Connection,
    stmt: &mut rusqlite::Statement,
    params: P,
) -> Result<Vec<DurableEvent>, rusqlite::Error> {
    query_positioned(conn, stmt, params, |_, event| Some(event))
}

/// Decodes raw rows into `out` through `emit`, resolving their shared content
/// with one query. A payload that cannot be decoded, or whose shared content
/// is missing, fails with an error naming the session and `stream_seq`.
fn decode_positioned<O>(
    conn: &rusqlite::Connection,
    plain: &content_store::PlainRows,
    raw: Vec<RawEvent>,
    out: &mut Vec<O>,
    emit: &mut impl FnMut(Option<i64>, DurableEvent) -> Option<O>,
) -> Result<(), rusqlite::Error> {
    if raw.is_empty() {
        return Ok(());
    }
    let texts: Vec<(&str, bool)> = raw
        .iter()
        .map(|row| (row.payload_json.as_str(), plain.event(row.stream_seq)))
        .collect();
    let decoded = content_store::decode_rows::<AgentEventKind>(conn, &texts)?;
    drop(texts);
    out.reserve(raw.len());
    for (row, decoded) in raw.into_iter().zip(decoded) {
        let kind = decoded.map_err(|err| {
            let source: Box<dyn std::error::Error + Send + Sync + 'static> = match err {
                // A payload that does not decode keeps the serde error as source.
                content_store::ContentError::Decode(err) => Box::new(err),
                other => Box::new(other),
            };
            rusqlite::Error::FromSqlConversionFailure(
                6,
                rusqlite::types::Type::Text,
                Box::new(crate::error::CorruptStoredRow {
                    what: format!("event {} of session {}", row.stream_seq, row.session_id),
                    source,
                }),
            )
        })?;
        let event = DurableEvent {
            event_id: row.event_id,
            stream_seq: row.stream_seq,
            session_seq: row.session_seq,
            session_id: row.session_id,
            timestamp: row.timestamp,
            origin: row.origin,
            source_node: row.source_node,
            kind,
        };
        if let Some(item) = emit(row.position, event) {
            out.push(item);
        }
    }
    Ok(())
}
