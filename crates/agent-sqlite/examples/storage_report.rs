//! Storage report for a session database (design D1 of
//! `overhaul-sqlite-session-storage`).
//!
//! ```text
//! cargo run -p querymt-agent-sqlite --example storage_report -- <path/to/sessions.db>
//! ```
//!
//! Sections 1-5 read the file through a raw read-only connection (`PRAGMA
//! query_only = ON`), without migrations or schema checks, so any journal
//! shape can be measured as it is. Section 6 opens the storage read-only
//! (without migrations) only when the database already has a content store;
//! a failure there fails the report like one in sections 1-5. Run it on
//! a copy (`sqlite3 -readonly sessions.db ".backup copy.db"`) when the
//! original is in use. It prints:
//!
//! 1. bytes per table and index (`dbstat`);
//! 2. bytes by event `kind` and by message part type;
//! 3. net saving of sharing strings at 128, 256, 512 and 1024 bytes;
//! 4. saving of sharing tool definitions;
//! 5. bytes of rows this change leaves duplicated;
//! 6. shared content: entries, bytes, references and the result of the
//!    content store check (only when the database has a content store).
//!
//! It reads the columns `kind`, `payload_json`, `part_type` and
//! `content_json`, which exist in the old and in the new journal shape.

use querymt_agent_sqlite::session::sqlite_storage::SqliteStorage;
use rusqlite::Connection;
use serde_json::Value;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;

/// Thresholds (bytes) at which string sharing is evaluated.
const THRESHOLDS: [usize; 4] = [128, 256, 512, 1024];
/// Estimated bytes of a shared entry: the `content_blobs` row plus its unique
/// hash index (design D4).
const ENTRY_OVERHEAD: i64 = 77;
/// Estimated bytes of one reference: two link-index entries plus the
/// reference string (design D4).
const REFERENCE_OVERHEAD: i64 = 48;

/// Net bytes saved by storing a text of `len` bytes, held by `count` rows,
/// once in the content store: `(N - 1) * L - 77 - 48 * N`. Negative when the
/// text is held once (sharing then only costs).
fn net_saving(len: i64, count: i64) -> i64 {
    (count - 1) * len - ENTRY_OVERHEAD - REFERENCE_OVERHEAD * count
}

fn mib(bytes: i64) -> String {
    format!("{:.2} MiB", bytes as f64 / (1024.0 * 1024.0))
}

fn pct(part: i64, whole: i64) -> String {
    if whole <= 0 {
        "n/a".to_string()
    } else {
        format!("{:.1}%", part as f64 * 100.0 / whole as f64)
    }
}

fn hash_str(s: &str) -> u64 {
    // `DefaultHasher::new()` uses fixed keys: deterministic within a build.
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut hasher);
    hasher.finish()
}

/// Occurrences of distinct texts: hash -> (byte length, count).
#[derive(Default)]
struct Occurrences(HashMap<u64, (u32, u32)>);

impl Occurrences {
    fn add(&mut self, text: &str) {
        let entry = self
            .0
            .entry(hash_str(text))
            .or_insert((text.len() as u32, 0));
        entry.1 += 1;
    }
}

#[derive(Default)]
struct Tally {
    entries: i64,
    references: i64,
    inline_bytes: i64,
    net: i64,
}

fn tally(occurrences: &Occurrences, min_len: usize) -> Tally {
    let mut t = Tally::default();
    for &(len, count) in occurrences.0.values() {
        if (len as usize) < min_len {
            continue;
        }
        let (len, count) = (len as i64, count as i64);
        t.entries += 1;
        t.references += count;
        t.inline_bytes += len * count;
        t.net += net_saving(len, count);
    }
    t
}

/// Walks every string of `value`, recording those of 128 bytes or more.
fn walk_strings(value: &Value, out: &mut Occurrences) {
    match value {
        Value::String(s) => {
            if s.len() >= THRESHOLDS[0] {
                out.add(s);
            }
        }
        Value::Array(items) => items.iter().for_each(|v| walk_strings(v, out)),
        Value::Object(map) => map.values().for_each(|v| walk_strings(v, out)),
        _ => {}
    }
}

/// The tool-definition array of a part or event, if it has one.
fn tool_array<'a>(value: &'a Value, key: &str) -> Option<&'a Vec<Value>> {
    value.get("data")?.get(key)?.as_array()
}

/// Records one row: tool definitions as whole elements, every other string by
/// the string walk.
fn record_row(
    value: &Value,
    tools_key: Option<&str>,
    strings: &mut Occurrences,
    tools: &mut Occurrences,
) {
    let array = tools_key.and_then(|key| tool_array(value, key));
    match array {
        Some(array) => {
            for definition in array {
                if let Ok(text) = serde_json::to_string(definition) {
                    tools.add(&text);
                }
            }
            // Strings outside the tool array still count as strings.
            if let Some(data) = value.get("data").and_then(Value::as_object) {
                for (key, v) in data {
                    if Some(key.as_str()) != tools_key {
                        walk_strings(v, strings);
                    }
                }
            }
        }
        None => walk_strings(value, strings),
    }
}

fn part_tools_key(part_type: &str) -> Option<&'static str> {
    match part_type {
        "tool_baseline" => Some("tools"),
        "tool_change" => Some("added"),
        _ => None,
    }
}

fn event_tools_key(kind: &str) -> Option<&'static str> {
    (kind == "tools_available").then_some("tools")
}

fn table_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [name],
        |_| Ok(()),
    )
    .is_ok()
}

fn section_sizes(conn: &Connection, file_bytes: i64) -> rusqlite::Result<()> {
    println!("== 1. Bytes per table and index (dbstat) ==");
    let page_size: i64 = conn.query_row("PRAGMA page_size", [], |r| r.get(0))?;
    let page_count: i64 = conn.query_row("PRAGMA page_count", [], |r| r.get(0))?;
    let free_pages: i64 = conn.query_row("PRAGMA freelist_count", [], |r| r.get(0))?;
    println!(
        "file: {} ({} pages of {} bytes), free pages: {} ({})",
        mib(file_bytes),
        page_count,
        page_size,
        free_pages,
        mib(free_pages * page_size)
    );
    let mut stmt = conn.prepare(
        "SELECT d.name, COALESCE(m.type, 'other'), SUM(d.pgsize), m.tbl_name
         FROM dbstat d LEFT JOIN sqlite_master m ON m.name = d.name
         GROUP BY d.name ORDER BY 3 DESC",
    )?;
    // `tbl_name` is the table an object belongs to, so automatic indexes
    // (`sqlite_autoindex_*`) count toward their table.
    let rows: Vec<(String, String, i64, Option<String>)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    for (name, kind, bytes, _) in rows.iter().take(40) {
        println!(
            "  {:<48} {:<6} {:>14} {:>7}",
            name,
            kind,
            mib(*bytes),
            pct(*bytes, file_bytes)
        );
    }
    if rows.len() > 40 {
        println!("  ... {} more objects", rows.len() - 40);
    }
    let table_bytes = |name: &str| -> i64 {
        rows.iter()
            .find(|(n, _, _, _)| n == name)
            .map(|(_, _, b, _)| *b)
            .unwrap_or(0)
    };
    let owned_by = |table: &str| -> i64 {
        rows.iter()
            .filter(|(_, _, _, t)| t.as_deref() == Some(table))
            .map(|(_, _, b, _)| *b)
            .sum()
    };
    let journal_total = owned_by("event_journal");
    println!(
        "journal share (event_journal table and its indexes): {} ({})",
        mib(journal_total),
        pct(journal_total, file_bytes)
    );
    let parts_total = owned_by("message_parts");
    println!(
        "parts share (message_parts table and its indexes): {} ({})",
        mib(parts_total),
        pct(parts_total, file_bytes)
    );
    let _ = table_bytes;
    Ok(())
}

fn section_kinds(conn: &Connection) -> rusqlite::Result<()> {
    println!("\n== 2. Bytes by event kind and by part type ==");
    let mut stmt = conn.prepare(
        "SELECT kind, COUNT(*), SUM(octet_length(payload_json)) FROM event_journal
         GROUP BY kind ORDER BY 3 DESC",
    )?;
    let events: Vec<(String, i64, i64)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    let total: i64 = events.iter().map(|e| e.2).sum();
    println!(
        "events: {} rows, {} of payload",
        events.iter().map(|e| e.1).sum::<i64>(),
        mib(total)
    );
    for (kind, rows, bytes) in events.iter().take(25) {
        println!(
            "  {:<36} {:>9} rows {:>14} {:>7}",
            kind,
            rows,
            mib(*bytes),
            pct(*bytes, total)
        );
    }
    let mut stmt = conn.prepare(
        "SELECT part_type, COUNT(*), SUM(octet_length(content_json)) FROM message_parts
         GROUP BY part_type ORDER BY 3 DESC",
    )?;
    let parts: Vec<(String, i64, i64)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    let total: i64 = parts.iter().map(|e| e.2).sum();
    println!(
        "parts: {} rows, {} of content",
        parts.iter().map(|e| e.1).sum::<i64>(),
        mib(total)
    );
    for (kind, rows, bytes) in &parts {
        println!(
            "  {:<36} {:>9} rows {:>14} {:>7}",
            kind,
            rows,
            mib(*bytes),
            pct(*bytes, total)
        );
    }
    Ok(())
}

/// Collects string and tool-definition occurrences over every part and event.
fn collect(conn: &Connection) -> rusqlite::Result<(Occurrences, Occurrences, i64, i64)> {
    let mut strings = Occurrences::default();
    let mut tools = Occurrences::default();
    let (mut part_rows, mut event_rows) = (0i64, 0i64);

    let mut stmt = conn.prepare("SELECT part_type, content_json FROM message_parts")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let part_type: String = row.get(0)?;
        let json: String = row.get(1)?;
        part_rows += 1;
        if let Ok(value) = serde_json::from_str::<Value>(&json) {
            record_row(&value, part_tools_key(&part_type), &mut strings, &mut tools);
        }
    }
    let mut stmt = conn.prepare("SELECT kind, payload_json FROM event_journal")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let kind: String = row.get(0)?;
        let json: String = row.get(1)?;
        event_rows += 1;
        if let Ok(value) = serde_json::from_str::<Value>(&json) {
            record_row(&value, event_tools_key(&kind), &mut strings, &mut tools);
        }
    }
    Ok((strings, tools, part_rows, event_rows))
}

fn section_sharing(strings: &Occurrences, part_rows: i64, event_rows: i64) {
    println!(
        "\n== 3. Net saving of sharing strings (overhead: entry {ENTRY_OVERHEAD} B, reference {REFERENCE_OVERHEAD} B) =="
    );
    println!("scanned {part_rows} parts and {event_rows} events");
    println!(
        "  {:>10} {:>12} {:>12} {:>14} {:>16}",
        "threshold", "entries", "references", "inline bytes", "net saving"
    );
    for threshold in THRESHOLDS {
        let t = tally(strings, threshold);
        println!(
            "  {:>10} {:>12} {:>12} {:>14} {:>16}  (net {} bytes)",
            threshold,
            t.entries,
            t.references,
            mib(t.inline_bytes),
            mib(t.net),
            t.net
        );
    }
}

fn section_tools(tools: &Occurrences) {
    println!(
        "\n== 4. Saving of sharing tool definitions (tool_baseline, tool_change, tools_available) =="
    );
    let t = tally(tools, 0);
    println!(
        "  distinct definitions: {}, references: {}, inline bytes: {}, net saving: {} (net {} bytes)",
        t.entries,
        t.references,
        mib(t.inline_bytes),
        mib(t.net),
        t.net
    );
}

fn section_duplicated(conn: &Connection) -> rusqlite::Result<()> {
    println!(
        "\n== 5. Bytes left duplicated (table row and journal event carry the same struct) =="
    );
    let tables = [
        "tasks",
        "delegations",
        "intent_snapshots",
        "decisions",
        "artifacts",
        "progress_entries",
    ];
    let mut table_total = 0i64;
    for table in tables {
        if !table_exists(conn, table) {
            println!("  table {table:<20} absent");
            continue;
        }
        let bytes: i64 = conn.query_row(
            "SELECT COALESCE(SUM(pgsize), 0) FROM dbstat WHERE name = ?1",
            [table],
            |r| r.get(0),
        )?;
        table_total += bytes;
        println!("  table {table:<20} {:>14}", mib(bytes));
    }
    let kinds = [
        "task_created",
        "task_updated",
        "task_status_changed",
        "intent_updated",
        "decision_recorded",
        "alternative_recorded",
        "alternative_discarded",
        "progress_recorded",
        "artifact_recorded",
        "delegation_requested",
        "delegation_completed",
        "delegation_failed",
        "delegation_cancelled",
        "delegation_cancel_requested",
    ];
    let mut event_total = 0i64;
    for kind in kinds {
        let (rows, bytes): (i64, i64) = conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(octet_length(payload_json)), 0)
             FROM event_journal WHERE kind = ?1",
            [kind],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        event_total += bytes;
        println!("  event {kind:<30} {rows:>9} rows {:>14}", mib(bytes));
    }
    println!(
        "  total: tables {} + events {} = {}",
        mib(table_total),
        mib(event_total),
        mib(table_total + event_total)
    );
    Ok(())
}

/// Section 6: the content store, when the database has one. Only such a
/// database (migration `0045` or later) is opened as storage, read-only.
/// A database without a store is skipped; any other failure is returned.
async fn section_content_store(path: PathBuf, has_store: bool) -> Result<(), String> {
    println!("\n== 6. Shared content ==");
    if !has_store {
        println!("  no content store (database not upgraded yet)");
        return Ok(());
    }
    let storage = SqliteStorage::open_read_only(path)
        .await
        .map_err(|err| format!("cannot open the content store: {err}"))?;
    let stats = storage
        .content_store_stats()
        .await
        .map_err(|err| format!("content store statistics failed: {err}"))?;
    println!(
        "  entries {:>10}  bytes {:>14}  references {:>10}",
        stats.entries,
        mib(stats.bytes as i64),
        stats.references
    );
    let problems = storage
        .verify_content_store()
        .await
        .map_err(|err| format!("content store verification failed: {err}"))?;
    if problems.is_empty() {
        println!("  verify: ok");
    } else {
        println!("  verify: {} problems", problems.len());
        for problem in problems.iter().take(20) {
            println!("    {problem}");
        }
    }
    Ok(())
}

#[tokio::main]
async fn main() {
    let Some(path) = std::env::args().nth(1).map(PathBuf::from) else {
        eprintln!("usage: storage_report <path/to/sessions.db>");
        std::process::exit(2);
    };
    if !path.exists() {
        eprintln!("no such file: {}", path.display());
        std::process::exit(2);
    }
    let file_bytes = std::fs::metadata(&path)
        .map(|m| m.len() as i64)
        .unwrap_or(0);
    // A raw read-only connection: unlike `SqliteStorage`, it does not require
    // the re-keyed journal, so databases of every journal shape are measured.
    let conn = match Connection::open_with_flags(
        &path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        Ok(conn) => conn,
        Err(err) => {
            eprintln!("cannot open {}: {err}", path.display());
            std::process::exit(1);
        }
    };
    let result = tokio::task::spawn_blocking(move || -> rusqlite::Result<bool> {
        conn.execute_batch("PRAGMA query_only = ON;")?;
        section_sizes(&conn, file_bytes)?;
        section_kinds(&conn)?;
        let (strings, tools, part_rows, event_rows) = collect(&conn)?;
        section_sharing(&strings, part_rows, event_rows);
        section_tools(&tools);
        section_duplicated(&conn)?;
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master \
             WHERE type = 'table' AND name = 'content_blobs')",
            [],
            |row| row.get(0),
        )
    })
    .await;
    match result {
        Ok(Ok(has_store)) => {
            if let Err(err) = section_content_store(path, has_store).await {
                eprintln!("report failed: {err}");
                std::process::exit(1);
            }
        }
        Ok(Err(err)) => {
            eprintln!("report failed: {err}");
            std::process::exit(1);
        }
        Err(err) => {
            eprintln!("report task failed: {err}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn net_saving_counts_overhead() {
        // A text of 1000 bytes held once: nothing saved, entry plus one
        // reference lost: 0 - 77 - 48 = -125.
        assert_eq!(net_saving(1000, 1), -125);
        // Held twice: 1 * 1000 - 77 - 96 = 827.
        assert_eq!(net_saving(1000, 2), 827);
        // Held five times: 4 * 1000 - 77 - 240 = 3683.
        assert_eq!(net_saving(1000, 5), 3683);
    }
}
