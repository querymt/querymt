//! Content store: long strings and tool definitions are stored once in
//! `content_blobs` and referenced from the JSON of parts and events
//! (design D4).
//!
//! A stored row is valid both inline and shared, so conversion of old rows can
//! be lazy and partial. A shared string is replaced in its JSON by a reference
//! string, so the field keeps its JSON type:
//!
//! * `U+001E` `qmt-blob:` id: a text of `SHARE_MIN_BYTES` bytes or more
//!   (`SHARE_ALWAYS_BYTES` in projection events, see [`share_min_bytes`]);
//! * `U+001E` `qmt-json:` id: one tool definition (compact JSON).
//!
//! A string that itself starts with `U+001E` gets one more `U+001E` in front,
//! so no stored text can be mistaken for a reference. The short fields that
//! SQL compares (`$.data.call_id`, `run_id`, `delegation_id`, `tool_name`,
//! `finish_reason`, `provider`, `model` and everything inside `accounting`)
//! are never touched.
//!
//! Callers write the row and then link it to the blobs `intern` returned
//! ([`link_part`], [`link_event`]); the links cascade away with the row and a
//! trigger removes a blob when its last link goes. Code never changes which
//! blobs a stored row references in place: it writes a new row or deletes the
//! row.
//!
//! Rows written before the content store existed and not yet converted hold
//! plain text, which may contain strings that start with `U+001E`. They are
//! the rows with ids in `(done, target]` of `storage_maintenance`
//! ([`PlainRows`]); readers pass that flag to [`decode_rows`] (or
//! [`resolve_many`] for callers that need the text), which take such a row
//! exactly as stored. Every other row is in stored form.

mod decode;

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};

use rusqlite::{Connection, OptionalExtension, params};
use serde::de::DeserializeOwned;
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Strings of at least this many bytes are shared (task 1.4: 256 gave the
/// largest net saving on the measured database).
pub(super) const SHARE_MIN_BYTES: usize = 256;

/// Strings of at least this many bytes are shared in every record, projection
/// events included (the bound of `session-storage-footprint` / "Large content
/// is stored once").
pub(super) const SHARE_ALWAYS_BYTES: usize = 1024;

/// Events that carry a projection struct (task, intent, decision,
/// alternative, progress entry, artifact, delegation). Their text is held
/// again by its own table, which is not shared, and can repeat across events
/// of one projection below [`SHARE_ALWAYS_BYTES`]: `task_created`,
/// `task_updated` and `task_status_changed` each embed the whole task, so
/// unchanged text such as `acceptance_criteria` is stored once per event.
/// The threshold is kept for its measured trade-off (design D4, DEV-10): each
/// shared string costs a blob row and two link-index entries more than
/// inline text, and every read of the event pays for resolving it.
const PROJECTION_EVENTS: [&str; 9] = [
    "intent_updated",
    "task_created",
    "task_updated",
    "task_status_changed",
    "decision_recorded",
    "alternative_recorded",
    "progress_recorded",
    "artifact_recorded",
    "delegation_requested",
];

const ESC: char = '\u{1e}';
const BLOB_PREFIX: &str = "\u{1e}qmt-blob:";
const JSON_PREFIX: &str = "\u{1e}qmt-json:";
/// How `U+001E` appears inside serialized JSON.
const ESCAPED_MARK: &str = "\\u001e";

/// Fields under `$.data` that SQL reads: always inline. `provider` and
/// `model` are read by the recent-models query.
const PROTECTED: [&str; 8] = [
    "call_id",
    "run_id",
    "delegation_id",
    "tool_name",
    "finish_reason",
    "accounting",
    "provider",
    "model",
];

/// Whether the content store tables exist (migration `0045` has run).
pub(super) fn exists(conn: &Connection) -> Result<bool, rusqlite::Error> {
    conn.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'content_blobs')",
    )?
    .query_row([], |row| row.get(0))
}

/// Runs `read` in one read snapshot, so rows selected by one statement and
/// the blobs they reference, fetched by a later one, come from the same
/// state of the database: another connection that deletes the last row
/// referencing a blob in between cannot make the read fail with a missing
/// blob. Works inside and outside a transaction (a savepoint).
pub(super) fn in_snapshot<T>(
    conn: &Connection,
    read: impl FnOnce() -> Result<T, rusqlite::Error>,
) -> Result<T, rusqlite::Error> {
    conn.execute_batch("SAVEPOINT content_read")?;
    let result = read();
    // A read changes nothing, so releasing is right on success and failure.
    let released = conn.execute_batch("RELEASE content_read");
    let value = result?;
    released?;
    Ok(value)
}

/// Which stored rows hold plain text: rows written before the content store
/// existed (ids up to the conversion target set by migration `0045`) that
/// conversion has not reached yet (ids above its cursor). Every other row was
/// written by [`intern`].
#[derive(Debug, Clone, Copy)]
pub(super) struct PlainRows {
    /// `(done, target]` of `message_parts.id`.
    parts: (i64, i64),
    /// `(done, target]` of `event_journal.stream_seq`.
    events: (i64, i64),
}

impl PlainRows {
    /// Reads the conversion state. A database without the content store
    /// (opened without migrations) holds plain text only.
    pub(super) fn load(conn: &Connection) -> Result<Self, rusqlite::Error> {
        // `storage_maintenance` and the content store tables are created
        // together by migration `0045`.
        if !exists(conn)? {
            return Ok(Self {
                parts: (0, i64::MAX),
                events: (0, i64::MAX),
            });
        }
        let mut stmt = conn.prepare_cached("SELECT key, value FROM storage_maintenance")?;
        let mut state = Self {
            parts: (0, 0),
            events: (0, 0),
        };
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        for row in rows {
            let (key, value) = row?;
            match key.as_str() {
                "parts_done" => state.parts.0 = value,
                "parts_target" => state.parts.1 = value,
                "events_done" => state.events.0 = value,
                "events_target" => state.events.1 = value,
                _ => {}
            }
        }
        Ok(state)
    }

    /// Whether the part row `id` holds plain text.
    pub(super) fn part(&self, id: i64) -> bool {
        id > self.parts.0 && id <= self.parts.1
    }

    /// Whether the event row `stream_seq` holds plain text.
    pub(super) fn event(&self, stream_seq: i64) -> bool {
        stream_seq > self.events.0 && stream_seq <= self.events.1
    }
}

/// Why a stored text could not be resolved.
#[derive(Debug)]
pub(super) enum ContentError {
    /// A reference names a blob that does not exist.
    MissingBlob(i64),
    /// A reference whose id is not a number.
    BadReference(String),
    /// The stored text or a shared definition is not valid JSON.
    Decode(serde_json::Error),
}

impl std::fmt::Display for ContentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingBlob(id) => write!(f, "shared content {id} is missing"),
            Self::BadReference(text) => write!(f, "malformed content reference {text:?}"),
            Self::Decode(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for ContentError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Decode(err) => Some(err),
            _ => None,
        }
    }
}

/// A row text after [`intern`]: the text to store and the blobs it references.
pub(super) struct Interned {
    pub(super) text: String,
    pub(super) blob_ids: Vec<i64>,
}

impl Interned {
    fn inline(text: &str) -> Self {
        Self {
            text: text.to_string(),
            blob_ids: Vec::new(),
        }
    }
}

/// Which kind of value a walked string stands for.
#[derive(Clone, Copy, PartialEq)]
enum Slot {
    /// An element of a tool definition list.
    Tool,
    /// Any other string.
    Text,
}

/// The `$.data` key that holds tool definitions, by the record's `type`.
fn tool_key(root: &Value) -> Option<&'static str> {
    root.get("type")
        .and_then(Value::as_str)
        .and_then(tool_key_of_tag)
}

/// The `$.data` key that holds tool definitions for the record type `tag`.
fn tool_key_of_tag(tag: &str) -> Option<&'static str> {
    match tag {
        // Parts are tagged with their variant name (`ToolBaseline`), events
        // with their snake_case tag (`tools_available`).
        "ToolBaseline" | "tool_baseline" | "tools_available" => Some("tools"),
        "ToolChange" | "tool_change" => Some("added"),
        _ => None,
    }
}

/// The type tag of a serialized record, read from the text: the adjacently
/// tagged serde form puts it first. `None` when the text does not start with
/// it, or when the tag holds an escape (its text is then not its value).
fn record_tag(text: &str) -> Option<&str> {
    let (tag, _) = text.strip_prefix("{\"type\":\"")?.split_once('"')?;
    (!tag.contains('\\')).then_some(tag)
}

/// Cheap check on serialized text: tool records start with their type tag
/// (the adjacently tagged serde form puts it first).
fn is_tool_record(text: &str) -> bool {
    [
        "{\"type\":\"ToolBaseline\"",
        "{\"type\":\"ToolChange\"",
        "{\"type\":\"tool_baseline\"",
        "{\"type\":\"tool_change\"",
        "{\"type\":\"tools_available\"",
    ]
    .iter()
    .any(|prefix| text.starts_with(prefix))
}

/// The size from which strings of this record are shared: [`SHARE_ALWAYS_BYTES`]
/// for [`PROJECTION_EVENTS`], [`SHARE_MIN_BYTES`] for every other part and
/// event. Reads the type tag, which the adjacently tagged serde form puts
/// first.
fn share_min_bytes(text: &str) -> usize {
    match record_tag(text) {
        Some(tag) if PROJECTION_EVENTS.contains(&tag) => SHARE_ALWAYS_BYTES,
        _ => SHARE_MIN_BYTES,
    }
}

/// Whether [`intern`] has anything to do with this text.
fn needs_work(text: &str, min_bytes: usize) -> bool {
    text.len() >= min_bytes || text.contains(ESCAPED_MARK) || is_tool_record(text)
}

/// Visits every string of `root` that may be shared: everything under
/// `$.data` except the protected fields, and each element of the tool list as
/// a [`Slot::Tool`] without descending into it.
fn walk<E>(
    root: &mut Value,
    f: &mut dyn FnMut(&mut Value, Slot) -> Result<(), E>,
) -> Result<(), E> {
    let key = tool_key(root);
    let Some(Value::Object(data)) = root.as_object_mut().and_then(|map| map.get_mut("data")) else {
        return Ok(());
    };
    for (name, value) in data.iter_mut() {
        if PROTECTED.contains(&name.as_str()) {
            continue;
        }
        if Some(name.as_str()) == key
            && let Value::Array(items) = value
        {
            for item in items {
                f(item, Slot::Tool)?;
            }
            continue;
        }
        walk_text(value, f)?;
    }
    Ok(())
}

fn walk_text<E>(
    value: &mut Value,
    f: &mut dyn FnMut(&mut Value, Slot) -> Result<(), E>,
) -> Result<(), E> {
    match value {
        Value::String(_) => f(value, Slot::Text),
        Value::Array(items) => {
            for item in items {
                walk_text(item, f)?;
            }
            Ok(())
        }
        Value::Object(map) => {
            for (_, item) in map.iter_mut() {
                walk_text(item, f)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// The id of the blob holding `content`, written if it is new.
///
/// Content that is already stored (the common case: it is shared because it
/// repeats) is found with a read; an upsert would rewrite the row and log a
/// page on every hit. The upsert stays for a miss, so a row another
/// connection inserted after the read still yields its id.
fn blob_id(conn: &Connection, content: &str) -> Result<i64, rusqlite::Error> {
    let hash = Sha256::digest(content.as_bytes());
    if let Some(id) = conn
        .prepare_cached("SELECT id FROM content_blobs WHERE hash = ?1")?
        .query_row([hash.as_slice()], |row| row.get(0))
        .optional()?
    {
        return Ok(id);
    }
    conn.prepare_cached(
        "INSERT INTO content_blobs (hash, content) VALUES (?1, ?2) \
         ON CONFLICT(hash) DO UPDATE SET hash = excluded.hash RETURNING id",
    )?
    .query_row(params![hash.as_slice(), content], |row| row.get(0))
}

/// Prepares a part or event text for storage.
///
/// `text` must be plain, as serialized by the caller: it is not a text that
/// [`intern`] returned earlier (its references would be escaped again). A text
/// below its sharing size ([`share_min_bytes`]) without `U+001E` that is not a
/// tool record is returned unchanged without being parsed. Blob rows are written on `conn`,
/// so call it inside the transaction that writes the row, then link the row to
/// [`Interned::blob_ids`].
pub(super) fn intern(conn: &Connection, text: &str) -> Result<Interned, rusqlite::Error> {
    let min_bytes = share_min_bytes(text);
    if !needs_work(text, min_bytes) {
        return Ok(Interned::inline(text));
    }
    let Ok(mut root) = serde_json::from_str::<Value>(text) else {
        return Ok(Interned::inline(text));
    };
    let mut ids = BTreeSet::new();
    let mut changed = false;
    walk(&mut root, &mut |value,
                          slot|
     -> Result<(), rusqlite::Error> {
        match slot {
            Slot::Tool => {
                let content = serde_json::to_string(value)
                    .map_err(|err| rusqlite::Error::ToSqlConversionFailure(Box::new(err)))?;
                let id = blob_id(conn, &content)?;
                ids.insert(id);
                *value = Value::String(format!("{JSON_PREFIX}{id}"));
                changed = true;
            }
            Slot::Text => {
                let Value::String(string) = value else {
                    return Ok(());
                };
                if string.len() >= min_bytes {
                    let id = blob_id(conn, string)?;
                    ids.insert(id);
                    *string = format!("{BLOB_PREFIX}{id}");
                    changed = true;
                } else if string.starts_with(ESC) {
                    string.insert(0, ESC);
                    changed = true;
                }
            }
        }
        Ok(())
    })?;
    if !changed {
        return Ok(Interned::inline(text));
    }
    let text = serde_json::to_string(&root)
        .map_err(|err| rusqlite::Error::ToSqlConversionFailure(Box::new(err)))?;
    Ok(Interned {
        text,
        blob_ids: ids.into_iter().collect(),
    })
}

/// Links a part row to the blobs it references.
pub(super) fn link_part(
    conn: &Connection,
    part_id: i64,
    blob_ids: &[i64],
) -> Result<(), rusqlite::Error> {
    if blob_ids.is_empty() {
        return Ok(());
    }
    let mut stmt = conn.prepare_cached(
        "INSERT OR IGNORE INTO message_part_blobs (part_id, blob_id) VALUES (?1, ?2)",
    )?;
    for blob in blob_ids {
        stmt.execute(params![part_id, blob])?;
    }
    Ok(())
}

/// Links an event row (by its `stream_seq`) to the blobs it references.
pub(super) fn link_event(
    conn: &Connection,
    stream_seq: i64,
    blob_ids: &[i64],
) -> Result<(), rusqlite::Error> {
    if blob_ids.is_empty() {
        return Ok(());
    }
    let mut stmt = conn.prepare_cached(
        "INSERT OR IGNORE INTO event_blobs (stream_seq, blob_id) VALUES (?1, ?2)",
    )?;
    for blob in blob_ids {
        stmt.execute(params![stream_seq, blob])?;
    }
    Ok(())
}

fn reference_id(text: &str, prefix: &str) -> Result<i64, ContentError> {
    text[prefix.len()..]
        .parse()
        .map_err(|_| ContentError::BadReference(text.to_string()))
}

/// The reference a walked string holds, if any.
fn reference_of(value: &Value, slot: Slot) -> Option<Result<i64, ContentError>> {
    let Value::String(text) = value else {
        return None;
    };
    let prefix = match slot {
        Slot::Tool => JSON_PREFIX,
        Slot::Text => BLOB_PREFIX,
    };
    text.starts_with(prefix).then(|| reference_id(text, prefix))
}

/// Blob ids referenced by a parsed row.
fn references_of(root: &mut Value) -> Result<BTreeSet<i64>, ContentError> {
    let mut ids = BTreeSet::new();
    walk(root, &mut |value, slot| {
        if let Some(id) = reference_of(value, slot) {
            ids.insert(id?);
        }
        Ok(())
    })?;
    Ok(ids)
}

/// Counts every reference of a parsed row into `uses` (one per occurrence:
/// the same text may appear twice in one record).
fn count_references(root: &mut Value, uses: &mut HashMap<i64, usize>) -> Result<(), ContentError> {
    let mut found = Vec::new();
    walk(root, &mut |value, slot| {
        if let Some(id) = reference_of(value, slot) {
            found.push(id?);
        }
        Ok(())
    })?;
    // Counted only once the whole row parsed, so a row that fails is not
    // substituted and leaves no uses behind.
    for id in found {
        *uses.entry(id).or_default() += 1;
    }
    Ok(())
}

/// Turns stored texts back into the plain JSON text the caller needs, for
/// callers that work on the text (a fork copies it). Readers that
/// deserialize use [`decode_rows`], which does not serialize and parse the
/// substituted rows again.
///
/// Each input is a stored text and whether its row holds plain text
/// ([`PlainRows`]). Plain texts and texts without `U+001E` are returned as
/// they are. All references of all texts are fetched with one query. The
/// result has one entry per input; a text that cannot be resolved (missing
/// blob, malformed reference, invalid JSON) is an `Err` for that entry only,
/// so the caller can name the row. A missing blob is never replaced by empty
/// text.
pub(super) fn resolve_many<'a>(
    conn: &Connection,
    stored: &[(&'a str, bool)],
) -> Result<Vec<Result<Cow<'a, str>, ContentError>>, rusqlite::Error> {
    Ok(resolve_rows(conn, stored)?
        .into_iter()
        .map(|row| match row {
            Ok(Resolved::Stored(text)) => Ok(Cow::Borrowed(text)),
            Ok(Resolved::Value(root)) => serde_json::to_string(&root)
                .map(Cow::Owned)
                .map_err(ContentError::Decode),
            Err(err) => Err(err),
        })
        .collect())
}

/// Like [`resolve_many`], but deserializes each row into `T` (a message part
/// or an event kind), with the same result.
///
/// A row that holds references is deserialized from its stored text in one
/// pass, the content of each reference handed to `T` in place of the
/// reference ([`decode::Decoder`]); the content of all rows is fetched with
/// one query. A row the decoder cannot decode the same way as the reference
/// path takes that path ([`resolve_rows`], then `from_value`), which also
/// reports every error.
pub(super) fn decode_rows<T: DeserializeOwned>(
    conn: &Connection,
    stored: &[(&str, bool)],
) -> Result<DecodedRows<T>, rusqlite::Error> {
    decode_rows_counted(conn, stored).map(|(rows, _)| rows)
}

/// The rows [`decode_rows`] decoded, in input order. An iterator rather than
/// a vector, so the caller moves each decoded value once more at most: an
/// event kind is several hundred bytes, and moving a few thousand of them
/// through intermediate vectors showed in the read profile.
pub(super) type DecodedRows<T> = std::iter::Map<
    std::vec::IntoIter<Option<Result<T, ContentError>>>,
    fn(Option<Result<T, ContentError>>) -> Result<T, ContentError>,
>;

fn decoded_row<T>(row: Option<Result<T, ContentError>>) -> Result<T, ContentError> {
    row.expect("every row is decoded by one of the paths")
}

/// [`decode_rows`], and how many rows took the reference path.
fn decode_rows_counted<T: DeserializeOwned>(
    conn: &Connection,
    stored: &[(&str, bool)],
) -> Result<(DecodedRows<T>, usize), rusqlite::Error> {
    /// How a row is decoded.
    enum Plan {
        /// Nothing to resolve: deserialized as stored.
        Stored,
        /// By the decoder.
        Typed {
            tool_key: Option<&'static str>,
            escaped: usize,
        },
        /// By the reference path.
        Reference,
    }

    let mut uses: HashMap<i64, usize> = HashMap::new();
    let plans: Vec<Plan> = stored
        .iter()
        .map(|(text, plain)| {
            if *plain || !text.contains(ESCAPED_MARK) {
                return Plan::Stored;
            }
            match record_tag(text) {
                Some(tag) => Plan::Typed {
                    tool_key: tool_key_of_tag(tag),
                    escaped: decode::scan(text, &mut uses),
                },
                None => Plan::Reference,
            }
        })
        .collect();
    let blobs = fetch_blobs(conn, uses.keys().copied())?;
    let decoder = decode::Decoder::new(blobs, uses);

    let mut out: Vec<Option<Result<T, ContentError>>> = Vec::with_capacity(stored.len());
    let mut fallback = Vec::new();
    for (index, ((text, _), plan)) in stored.iter().zip(plans).enumerate() {
        let decoded = match plan {
            Plan::Stored => Some(serde_json::from_str(text).map_err(ContentError::Decode)),
            Plan::Typed { tool_key, escaped } => decoder.decode(text, tool_key, escaped).map(Ok),
            Plan::Reference => None,
        };
        if decoded.is_none() {
            fallback.push(index);
        }
        out.push(decoded);
    }
    drop(decoder);

    let fallbacks = fallback.len();
    if !fallback.is_empty() {
        let rows: Vec<(&str, bool)> = fallback.iter().map(|&index| stored[index]).collect();
        for (index, row) in fallback.into_iter().zip(resolve_rows(conn, &rows)?) {
            out[index] = Some(match row {
                Ok(Resolved::Stored(text)) => {
                    serde_json::from_str(text).map_err(ContentError::Decode)
                }
                Ok(Resolved::Value(root)) => {
                    serde_json::from_value(root).map_err(ContentError::Decode)
                }
                Err(err) => Err(err),
            });
        }
    }
    let rows = out.into_iter().map(decoded_row as fn(_) -> _);
    Ok((rows, fallbacks))
}

/// The content of the blobs `ids`, with one query. An id without a blob is
/// left out; the reader that needs it reports it missing.
fn fetch_blobs(
    conn: &Connection,
    ids: impl ExactSizeIterator<Item = i64>,
) -> Result<HashMap<i64, String>, rusqlite::Error> {
    let mut blobs = HashMap::with_capacity(ids.len());
    if ids.len() == 0 {
        return Ok(blobs);
    }
    let ids = serde_json::to_string(&ids.collect::<Vec<_>>())
        .map_err(|err| rusqlite::Error::ToSqlConversionFailure(Box::new(err)))?;
    let mut stmt = conn.prepare_cached(
        "SELECT id, content FROM content_blobs WHERE id IN (SELECT value FROM json_each(?1))",
    )?;
    let rows = stmt.query_map([ids], |row| {
        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (id, content) = row?;
        blobs.insert(id, content);
    }
    Ok(blobs)
}

/// A row after substitution: its stored text (nothing to resolve) or the
/// substituted value.
enum Resolved<'a> {
    Stored(&'a str),
    Value(Value),
}

fn resolve_rows<'a>(
    conn: &Connection,
    stored: &[(&'a str, bool)],
) -> Result<Vec<Result<Resolved<'a>, ContentError>>, rusqlite::Error> {
    let mut parsed: Vec<Option<Result<Value, ContentError>>> = Vec::with_capacity(stored.len());
    // References still to substitute per blob: the last one takes the
    // content instead of a copy.
    let mut uses: HashMap<i64, usize> = HashMap::new();
    for (text, plain) in stored {
        if *plain || !text.contains(ESCAPED_MARK) {
            parsed.push(None);
            continue;
        }
        let mut root = match serde_json::from_str::<Value>(text) {
            Ok(root) => root,
            Err(err) => {
                parsed.push(Some(Err(ContentError::Decode(err))));
                continue;
            }
        };
        match count_references(&mut root, &mut uses) {
            Ok(()) => parsed.push(Some(Ok(root))),
            Err(err) => parsed.push(Some(Err(err))),
        }
    }

    let mut blobs = fetch_blobs(conn, uses.keys().copied())?;

    let mut out = Vec::with_capacity(stored.len());
    for ((text, _), parsed) in stored.iter().zip(parsed) {
        let result = match parsed {
            None => Ok(Resolved::Stored(text)),
            Some(Err(err)) => Err(err),
            Some(Ok(mut root)) => {
                substitute(&mut root, &mut blobs, &mut uses).map(|()| Resolved::Value(root))
            }
        };
        out.push(result);
    }
    Ok(out)
}

/// Replaces the references of `root` by their content. `uses` counts the
/// references of all rows not substituted yet; a blob's last reference moves
/// its content out of `blobs`, earlier ones copy it.
fn substitute(
    root: &mut Value,
    blobs: &mut HashMap<i64, String>,
    uses: &mut HashMap<i64, usize>,
) -> Result<(), ContentError> {
    walk(root, &mut |value, slot| {
        if let Some(id) = reference_of(value, slot) {
            let id = id?;
            let last = match uses.get_mut(&id) {
                Some(left) => {
                    *left = left.saturating_sub(1);
                    *left == 0
                }
                None => false,
            };
            *value = match slot {
                Slot::Text if last => {
                    Value::String(blobs.remove(&id).ok_or(ContentError::MissingBlob(id))?)
                }
                Slot::Text => {
                    Value::String(blobs.get(&id).ok_or(ContentError::MissingBlob(id))?.clone())
                }
                Slot::Tool => {
                    let content = blobs.get(&id).ok_or(ContentError::MissingBlob(id))?;
                    serde_json::from_str(content).map_err(ContentError::Decode)?
                }
            };
        } else if slot == Slot::Text
            && let Value::String(text) = value
            && text.starts_with(ESC)
        {
            text.remove(0);
        }
        Ok(())
    })
}

/// Resolves one stored text; `plain` as in [`resolve_many`].
pub(super) fn resolve<'a>(
    conn: &Connection,
    stored: &'a str,
    plain: bool,
) -> Result<Result<Cow<'a, str>, ContentError>, rusqlite::Error> {
    Ok(resolve_many(conn, &[(stored, plain)])?.remove(0))
}

/// Resolves a string value read with `json_extract` from a stored row (a
/// field of `$.data` that may have been shared), for code that reads such a
/// field in SQL and needs the text. A string of a plain row, or without a
/// leading `U+001E`, is returned as it is, without touching the database.
pub(super) fn resolve_string<'a>(
    conn: &Connection,
    value: &'a str,
    plain: bool,
) -> Result<Result<Cow<'a, str>, ContentError>, rusqlite::Error> {
    if plain || !value.starts_with(ESC) {
        return Ok(Ok(Cow::Borrowed(value)));
    }
    if !value.starts_with(BLOB_PREFIX) {
        return Ok(Ok(Cow::Owned(value[ESC.len_utf8()..].to_string())));
    }
    let id = match reference_id(value, BLOB_PREFIX) {
        Ok(id) => id,
        Err(err) => return Ok(Err(err)),
    };
    let content: Option<String> = conn
        .prepare_cached("SELECT content FROM content_blobs WHERE id = ?1")?
        .query_row([id], |row| row.get(0))
        .map(Some)
        .or_else(|err| match err {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })?;
    Ok(content.map(Cow::Owned).ok_or(ContentError::MissingBlob(id)))
}

/// Statistics of the content store, for the report.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ContentStats {
    /// Rows of `content_blobs`.
    pub entries: u64,
    /// Bytes of content held once.
    pub bytes: u64,
    /// Link rows of parts and events.
    pub references: u64,
}

pub(super) fn stats(conn: &Connection) -> Result<ContentStats, rusqlite::Error> {
    let (entries, bytes): (i64, i64) = conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(length(CAST(content AS BLOB))), 0) FROM content_blobs",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let references: i64 = conn.query_row(
        "SELECT (SELECT COUNT(*) FROM message_part_blobs) + (SELECT COUNT(*) FROM event_blobs)",
        [],
        |row| row.get(0),
    )?;
    Ok(ContentStats {
        entries: entries as u64,
        bytes: bytes as u64,
        references: references as u64,
    })
}

/// Checks the invariant of the store and returns every problem found (empty
/// when it holds): every reference has a link row, every link row has a
/// reference, no blob is unlinked, and every blob's hash matches its content.
/// Plain rows ([`PlainRows`]) hold no references and must have no link rows.
/// Reads one snapshot, so a concurrent writer cannot make it report a problem
/// that no state of the database had.
pub(super) fn verify(conn: &Connection) -> Result<Vec<String>, rusqlite::Error> {
    in_snapshot(conn, || verify_snapshot(conn))
}

fn verify_snapshot(conn: &Connection) -> Result<Vec<String>, rusqlite::Error> {
    let mut problems = Vec::new();
    let plain = PlainRows::load(conn)?;
    let existing: BTreeSet<i64> = conn
        .prepare("SELECT id FROM content_blobs")?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    for (table, key, link_table, link_key, label) in [
        (
            "message_parts",
            "id",
            "message_part_blobs",
            "part_id",
            "part",
        ),
        (
            "event_journal",
            "stream_seq",
            "event_blobs",
            "stream_seq",
            "event",
        ),
    ] {
        let text_column = if table == "message_parts" {
            "content_json"
        } else {
            "payload_json"
        };
        let mut linked: HashMap<i64, BTreeSet<i64>> = HashMap::new();
        let mut stmt = conn.prepare(&format!("SELECT {link_key}, blob_id FROM {link_table}"))?;
        for row in stmt.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))? {
            let (owner, blob) = row?;
            linked.entry(owner).or_default().insert(blob);
        }
        let mut stmt = conn.prepare(&format!(
            "SELECT {key}, {text_column} FROM {table} WHERE instr({text_column}, '{ESCAPED_MARK}') > 0"
        ))?;
        let mut seen = BTreeSet::new();
        for row in stmt.query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })? {
            let (owner, text) = row?;
            let is_plain = if table == "message_parts" {
                plain.part(owner)
            } else {
                plain.event(owner)
            };
            if is_plain {
                // Plain text holds no references; its link rows, if any, are
                // reported below as links without a reference.
                continue;
            }
            seen.insert(owner);
            let referenced = match serde_json::from_str::<Value>(&text) {
                Ok(mut root) => match references_of(&mut root) {
                    Ok(ids) => ids,
                    Err(err) => {
                        problems.push(format!("{label} {owner}: {err}"));
                        continue;
                    }
                },
                Err(err) => {
                    problems.push(format!("{label} {owner}: not valid JSON: {err}"));
                    continue;
                }
            };
            for id in referenced.iter().filter(|id| !existing.contains(id)) {
                problems.push(format!("{label} {owner}: blob {id} does not exist"));
            }
            let links = linked.get(&owner).cloned().unwrap_or_default();
            for id in referenced.difference(&links) {
                problems.push(format!(
                    "{label} {owner}: reference to blob {id} has no link row"
                ));
            }
            for id in links.difference(&referenced) {
                problems.push(format!(
                    "{label} {owner}: link row to blob {id} has no reference"
                ));
            }
        }
        for owner in linked.keys().filter(|owner| !seen.contains(owner)) {
            problems.push(format!("{label} {owner}: link rows but no reference"));
        }
    }

    let mut stmt = conn.prepare(
        "SELECT id FROM content_blobs \
         WHERE id NOT IN (SELECT blob_id FROM message_part_blobs) \
           AND id NOT IN (SELECT blob_id FROM event_blobs)",
    )?;
    for id in stmt.query_map([], |row| row.get::<_, i64>(0))? {
        problems.push(format!("blob {}: no link row names it", id?));
    }
    let mut stmt = conn.prepare("SELECT id, hash, content FROM content_blobs")?;
    for row in stmt.query_map([], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, Vec<u8>>(1)?,
            row.get::<_, String>(2)?,
        ))
    })? {
        let (id, hash, content) = row?;
        if hash.as_slice() != Sha256::digest(content.as_bytes()).as_slice() {
            problems.push(format!("blob {id}: hash does not match its content"));
        }
    }
    Ok(problems)
}

/// Insert statement of a part row: its id is above the conversion target, so
/// a row never takes an id the conversion cursor has yet to visit (the
/// `message_parts` rowid is not `AUTOINCREMENT` and ids of deleted rows at the
/// top would otherwise be reused). `?1` message id, `?2` part type, `?3`
/// content, `?4` sort order.
pub(super) const INSERT_PART_SQL: &str = "INSERT INTO message_parts \
     (id, message_id, part_type, content_json, sort_order) \
     VALUES ((SELECT MAX(COALESCE((SELECT MAX(id) FROM message_parts), 0), \
                         COALESCE((SELECT value FROM storage_maintenance \
                                   WHERE key = 'parts_target'), 0)) + 1), \
             ?1, ?2, ?3, ?4)";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::sqlite_storage::migrate_for_test;
    use serde_json::json;

    fn db() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute("PRAGMA foreign_keys = ON;", []).unwrap();
        migrate_for_test(&mut conn).unwrap();
        conn.execute(
            "INSERT INTO sessions (public_id, created_at, updated_at) VALUES ('s', 'x', 'x')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (public_id, session_id, role, created_at) \
             VALUES ('m', (SELECT id FROM sessions WHERE public_id = 's'), 'User', 1)",
            [],
        )
        .unwrap();
        conn
    }

    /// Stores `text` as a part the way a writer does, returns its id.
    fn store_part(conn: &Connection, text: &str) -> i64 {
        let interned = intern(conn, text).unwrap();
        conn.execute(
            INSERT_PART_SQL,
            params![
                conn.query_row("SELECT id FROM messages WHERE public_id = 'm'", [], |r| r
                    .get::<_, i64>(
                    0
                ))
                .unwrap(),
                "text",
                interned.text,
                0
            ],
        )
        .unwrap();
        let id = conn.last_insert_rowid();
        link_part(conn, id, &interned.blob_ids).unwrap();
        id
    }

    fn stored(conn: &Connection, id: i64) -> String {
        conn.query_row(
            "SELECT content_json FROM message_parts WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap()
    }

    fn read_back(conn: &Connection, id: i64) -> String {
        resolve(conn, &stored(conn, id), false)
            .unwrap()
            .unwrap()
            .into_owned()
    }

    fn blob_count(conn: &Connection) -> i64 {
        conn.query_row("SELECT COUNT(*) FROM content_blobs", [], |r| r.get(0))
            .unwrap()
    }

    fn text_part(content: &str) -> String {
        serde_json::to_string(&json!({"type": "text", "data": {"content": content}})).unwrap()
    }

    #[test]
    fn shared_content_round_trips() {
        let conn = db();
        let long = "lorem ipsum ".repeat(40);
        let a = store_part(&conn, &text_part(&long));
        let b = store_part(&conn, &text_part(&long));
        assert_eq!(blob_count(&conn), 1, "one entry for two rows");
        assert!(stored(&conn, a).contains("qmt-blob:"));
        assert!(!stored(&conn, a).contains("lorem"));
        assert_eq!(read_back(&conn, a), text_part(&long));
        assert_eq!(read_back(&conn, b), text_part(&long));
        assert_eq!(stats(&conn).unwrap().references, 2);
        assert_eq!(verify(&conn).unwrap(), Vec::<String>::new());
        // Removing one row keeps the shared text, removing the last removes it.
        conn.execute("DELETE FROM message_parts WHERE id = ?1", [a])
            .unwrap();
        assert_eq!(blob_count(&conn), 1);
        conn.execute("DELETE FROM message_parts WHERE id = ?1", [b])
            .unwrap();
        assert_eq!(blob_count(&conn), 0);
        assert_eq!(verify(&conn).unwrap(), Vec::<String>::new());
    }

    #[test]
    fn text_that_looks_like_a_reference_is_preserved() {
        let conn = db();
        let long = "x".repeat(300);
        let texts = [
            format!("{BLOB_PREFIX}1"),
            format!("{JSON_PREFIX}1"),
            format!("{ESC}{ESC}{BLOB_PREFIX}1"),
            format!("{ESC}"),
            format!("{ESC}{long}"),
            "\\u001eqmt-blob:1".to_string(),
        ];
        for text in texts {
            let part = text_part(&text);
            let id = store_part(&conn, &part);
            let back: Value = serde_json::from_str(&read_back(&conn, id)).unwrap();
            assert_eq!(back["data"]["content"], text.as_str());
            assert_eq!(read_back(&conn, id), part);
        }
        assert_eq!(verify(&conn).unwrap(), Vec::<String>::new());
    }

    #[test]
    fn threshold_counts_bytes() {
        let conn = db();
        let below = "a".repeat(SHARE_MIN_BYTES - 1);
        let at = "a".repeat(SHARE_MIN_BYTES);
        // 128 two-byte characters are 256 bytes but 128 characters.
        let wide = "é".repeat(SHARE_MIN_BYTES / 2);
        let wide_below = "é".repeat(SHARE_MIN_BYTES / 2 - 1);
        for (text, shared) in [
            (below, false),
            (at, true),
            (wide, true),
            (wide_below, false),
        ] {
            let part = text_part(&text);
            let before = blob_count(&conn);
            let id = store_part(&conn, &part);
            assert_eq!(
                blob_count(&conn) - before,
                i64::from(shared),
                "{}",
                text.len()
            );
            assert_eq!(stored(&conn, id).contains("qmt-blob:"), shared);
            assert_eq!(read_back(&conn, id), part);
        }
    }

    #[test]
    fn projection_events_share_only_from_the_spec_bound() {
        let conn = db();
        let event = |kind: &str, text: &str| {
            serde_json::to_string(
                &json!({"type": kind, "data": {"progress_entry": {"content": text}}}),
            )
            .unwrap()
        };
        let mid = "p".repeat(SHARE_ALWAYS_BYTES - 1);
        let large = "p".repeat(SHARE_ALWAYS_BYTES);
        for kind in PROJECTION_EVENTS {
            let interned = intern(&conn, &event(kind, &mid)).unwrap();
            assert!(interned.blob_ids.is_empty(), "{kind} below the bound");
            assert_eq!(interned.text, event(kind, &mid));
            let interned = intern(&conn, &event(kind, &large)).unwrap();
            assert_eq!(interned.blob_ids.len(), 1, "{kind} at the bound");
        }
        // Other events keep the lower threshold.
        let interned = intern(&conn, &event("tool_call_end", &mid)).unwrap();
        assert_eq!(interned.blob_ids.len(), 1);
        // A leading U+001E is still escaped in a projection event.
        let escaped = format!("{ESC}short");
        let text = event("progress_recorded", &escaped);
        let interned = intern(&conn, &text).unwrap();
        assert_ne!(interned.text, text);
        let back = resolve(&conn, &interned.text, false).unwrap().unwrap();
        assert_eq!(back, text);
    }

    #[test]
    fn repeated_references_resolve_in_every_row_and_place() {
        let conn = db();
        let long = "r".repeat(SHARE_MIN_BYTES * 2);
        let twice = serde_json::to_string(&json!({
            "type": "text", "data": {"content": long, "copy": [long, {"again": long}]}
        }))
        .unwrap();
        let ids: Vec<i64> = (0..3).map(|_| store_part(&conn, &twice)).collect();
        assert_eq!(blob_count(&conn), 1);
        let texts: Vec<String> = ids.iter().map(|id| stored(&conn, *id)).collect();
        let refs: Vec<(&str, bool)> = texts.iter().map(|text| (text.as_str(), false)).collect();
        let want: Value = serde_json::from_str(&twice).unwrap();
        for got in decode_rows::<Value>(&conn, &refs).unwrap() {
            assert_eq!(got.unwrap(), want);
        }
        for got in resolve_many(&conn, &refs).unwrap() {
            assert_eq!(got.unwrap(), twice);
        }
    }

    #[test]
    fn a_failed_row_does_not_break_the_others() {
        let conn = db();
        let long = "f".repeat(SHARE_MIN_BYTES);
        let good = store_part(&conn, &text_part(&long));
        let good_text = stored(&conn, good);
        // Stored form whose reference names a blob that does not exist.
        let bad_text = text_part(&format!("{BLOB_PREFIX}999999"));
        let bad_ref = good_text.replace("qmt-blob:", "qmt-blob:x");
        let refs = [
            (bad_text.as_str(), false),
            (bad_ref.as_str(), false),
            (good_text.as_str(), false),
            (good_text.as_str(), false),
        ];
        let got: Vec<_> = decode_rows::<Value>(&conn, &refs).unwrap().collect();
        assert!(matches!(got[0], Err(ContentError::MissingBlob(999_999))));
        assert!(matches!(got[1], Err(ContentError::BadReference(_))));
        let want: Value = serde_json::from_str(&text_part(&long)).unwrap();
        assert_eq!(got[2].as_ref().unwrap(), &want);
        assert_eq!(got[3].as_ref().unwrap(), &want);
    }

    #[test]
    fn interning_known_content_writes_nothing_to_the_blob() {
        let conn = db();
        let long = "k".repeat(SHARE_MIN_BYTES);
        store_part(&conn, &text_part(&long));
        let changes = |conn: &Connection| -> i64 {
            conn.query_row("SELECT total_changes()", [], |r| r.get(0))
                .unwrap()
        };
        let before = changes(&conn);
        let interned = intern(&conn, &text_part(&long)).unwrap();
        assert_eq!(interned.blob_ids.len(), 1);
        assert_eq!(changes(&conn), before, "a hit is a read only");
    }

    /// Stores each text as a part and decodes all of them in one batch.
    fn store_and_decode<T: DeserializeOwned>(
        conn: &Connection,
        texts: &[String],
    ) -> (Vec<Result<T, ContentError>>, usize) {
        let stored_texts: Vec<String> = texts
            .iter()
            .map(|text| stored(conn, store_part(conn, text)))
            .collect();
        let refs: Vec<(&str, bool)> = stored_texts
            .iter()
            .map(|text| (text.as_str(), false))
            .collect();
        let (rows, fallbacks) = decode_rows_counted(conn, &refs).unwrap();
        (rows.collect(), fallbacks)
    }

    fn tool(name: &str, description: &str) -> Value {
        json!({"type": "function", "function": {
            "name": name,
            "description": description,
            "parameters": {"type": "object", "properties": {"path": {"type": "string"}}},
        }})
    }

    #[test]
    fn typed_parts_decode_in_one_pass() {
        use querymt_agent_core::model::MessagePart;
        let conn = db();
        let long = "result line\n".repeat(100);
        let parts: Vec<MessagePart> = [
            json!({"type": "Text", "data": {"content": long}}),
            json!({"type": "ToolResult", "data": {
                "call_id": "call-1",
                "content": [
                    {"type": "text", "text": long},
                    {"type": "text", "text": format!("{ESC}short")},
                ],
                "is_error": false,
                "tool_name": "read_tool",
                "tool_arguments": format!("{{\"path\":\"{}\"}}", "p".repeat(300)),
            }}),
            json!({"type": "ToolBaseline", "data": {
                "tools": [tool("a", "first"), tool("b", &"d".repeat(400))],
                "origin": "provider/model",
            }}),
            json!({"type": "ToolChange", "data": {
                "added": [tool("c", "third")],
                "removed": ["a"],
            }}),
            json!({"type": "Text", "data": {"content": "short, stored as is"}}),
        ]
        .into_iter()
        .map(|value| serde_json::from_value(value).unwrap())
        .collect();
        let texts: Vec<String> = parts
            .iter()
            .map(|part| serde_json::to_string(part).unwrap())
            .collect();
        let (decoded, fallbacks) = store_and_decode::<MessagePart>(&conn, &texts);
        assert_eq!(fallbacks, 0);
        for (want, got) in parts.iter().zip(decoded) {
            assert_eq!(&got.unwrap(), want);
        }
    }

    #[test]
    fn typed_events_decode_in_one_pass() {
        use querymt_agent_core::events::AgentEventKind;
        let conn = db();
        let long = "x".repeat(SHARE_MIN_BYTES * 4);
        let events: Vec<AgentEventKind> = [
            json!({"type": "tool_call_end", "data": {
                "tool_call_id": "call-1", "tool_name": "shell", "is_error": false, "result": long,
            }}),
            json!({"type": "assistant_message_stored", "data": {
                "content": long, "thinking": format!("{ESC}{long}"), "message_id": "m-1",
            }}),
            json!({"type": "assistant_message_stored", "data": {"content": long}}),
            json!({"type": "tools_available", "data": {
                "tools": [tool("a", "first"), tool("b", "second")], "tools_hash": "7",
            }}),
        ]
        .into_iter()
        .map(|value| serde_json::from_value(value).unwrap())
        .collect();
        let texts: Vec<String> = events
            .iter()
            .map(|event| serde_json::to_string(event).unwrap())
            .collect();
        let (decoded, fallbacks) = store_and_decode::<AgentEventKind>(&conn, &texts);
        assert_eq!(fallbacks, 0);
        for (want, got) in events.iter().zip(decoded) {
            assert_eq!(
                serde_json::to_value(got.unwrap()).unwrap(),
                serde_json::to_value(want).unwrap()
            );
        }
    }

    #[test]
    fn rows_the_decoder_cannot_follow_take_the_reference_path() {
        let conn = db();
        let long = "y".repeat(SHARE_MIN_BYTES);
        let escaped = format!("{ESC}{BLOB_PREFIX}1");
        let texts = [
            // A protected member that starts with U+001E is not touched.
            serde_json::to_string(&json!({"type": "tool_call_end", "data": {
                "call_id": escaped, "result": long,
            }}))
            .unwrap(),
            // `data` before `type`: the tool list member is not known in time.
            serde_json::to_string(&json!({"data": {"content": long}, "type": "text"})).unwrap(),
            // A map key that starts with U+001E.
            serde_json::to_string(
                &json!({"type": "text", "data": {"content": long, escaped.clone(): 1}}),
            )
            .unwrap(),
        ];
        let (decoded, fallbacks) = store_and_decode::<Value>(&conn, &texts);
        assert_eq!(fallbacks, texts.len());
        for (want, got) in texts.iter().zip(decoded) {
            let want: Value = serde_json::from_str(want).unwrap();
            assert_eq!(got.unwrap(), want);
        }
        // A field the target type ignores is not walked: the row takes the
        // reference path and decodes the same.
        #[derive(serde::Deserialize, PartialEq, Debug)]
        #[serde(tag = "type", content = "data")]
        enum Narrow {
            #[serde(rename = "text")]
            Text { content: String },
        }
        let text = serde_json::to_string(
            &json!({"type": "text", "data": {"content": long, "dropped": long}}),
        )
        .unwrap();
        let (decoded, fallbacks) = store_and_decode::<Narrow>(&conn, &[text]);
        assert_eq!(fallbacks, 1);
        assert_eq!(
            decoded.into_iter().next().unwrap().unwrap(),
            Narrow::Text { content: long }
        );
    }

    #[test]
    fn decoding_a_row_with_a_missing_blob_names_it() {
        let conn = db();
        let id = store_part(&conn, &text_part(&"m".repeat(400)));
        let text = stored(&conn, id);
        conn.execute("PRAGMA foreign_keys = OFF;", []).unwrap();
        conn.execute("DELETE FROM content_blobs", []).unwrap();
        let (decoded, _) = decode_rows_counted::<Value>(&conn, &[(text.as_str(), false)]).unwrap();
        let err = decoded.into_iter().next().unwrap().unwrap_err();
        assert!(matches!(err, ContentError::MissingBlob(_)), "{err}");
    }

    #[test]
    fn a_compacted_part_keeps_the_one_pass_decoding() {
        use querymt_agent_core::model::MessagePart;
        let conn = db();
        let long = "z".repeat(SHARE_MIN_BYTES * 2);
        let part: MessagePart = serde_json::from_value(json!({"type": "ToolResult", "data": {
            "call_id": "call-1",
            "content": [{"type": "text", "text": long}],
            "is_error": false,
            "tool_name": "shell",
            "tool_arguments": null,
        }}))
        .unwrap();
        let id = store_part(&conn, &serde_json::to_string(&part).unwrap());
        // The statement `mark_tool_results_compacted` runs.
        conn.execute(
            "UPDATE message_parts SET content_json = json_set(content_json, '$.data.compacted_at', 9) \
             WHERE id = ?1",
            [id],
        )
        .unwrap();
        let text = stored(&conn, id);
        assert!(
            text.contains(ESCAPED_MARK),
            "SQLite keeps the escape: {text}"
        );
        let (decoded, fallbacks) =
            decode_rows_counted::<MessagePart>(&conn, &[(text.as_str(), false)]).unwrap();
        assert_eq!(fallbacks, 0);
        let MessagePart::ToolResult {
            content,
            compacted_at,
            ..
        } = decoded.into_iter().next().unwrap().unwrap()
        else {
            panic!("not a tool result");
        };
        assert_eq!(compacted_at, Some(9));
        assert_eq!(content[0].as_text(), Some(long.as_str()));
    }

    #[test]
    fn short_text_stays_inline() {
        let conn = db();
        let part = text_part("hello");
        let interned = intern(&conn, &part).unwrap();
        assert_eq!(interned.text, part);
        assert!(interned.blob_ids.is_empty());
        let id = store_part(&conn, &part);
        assert_eq!(stored(&conn, id), part);
        assert_eq!(blob_count(&conn), 0);
    }

    #[test]
    fn protected_fields_stay_inline() {
        let conn = db();
        let long = "k".repeat(500);
        let event = serde_json::to_string(&json!({
            "type": "tool_call_end",
            "data": {
                "call_id": long,
                "tool_name": long,
                "run_id": long,
                "delegation_id": long,
                "finish_reason": long,
                "accounting": {"note": long},
                "result": long,
            }
        }))
        .unwrap();
        let interned = intern(&conn, &event).unwrap();
        let value: Value = serde_json::from_str(&interned.text).unwrap();
        for field in [
            "call_id",
            "tool_name",
            "run_id",
            "delegation_id",
            "finish_reason",
        ] {
            assert_eq!(value["data"][field], long.as_str(), "{field}");
        }
        assert_eq!(value["data"]["accounting"]["note"], long.as_str());
        assert!(
            value["data"]["result"]
                .as_str()
                .unwrap()
                .contains("qmt-blob:")
        );
        assert_eq!(interned.blob_ids.len(), 1);
    }

    #[test]
    fn tool_definitions_are_shared_one_element_at_a_time() {
        let conn = db();
        let tool = |name: &str| json!({"type": "function", "function": {"name": name}});
        let part = serde_json::to_string(&json!({
            "type": "tool_baseline",
            "data": {"tools": [tool("a"), tool("b")], "origin": "p/m"}
        }))
        .unwrap();
        let first = store_part(&conn, &part);
        let second = store_part(&conn, &part);
        assert_eq!(blob_count(&conn), 2, "two definitions, whatever their size");
        assert_eq!(read_back(&conn, first), part);
        assert_eq!(read_back(&conn, second), part);
        assert_eq!(verify(&conn).unwrap(), Vec::<String>::new());
    }

    #[test]
    fn missing_blob_is_an_error_naming_it() {
        let conn = db();
        let id = store_part(&conn, &text_part(&"m".repeat(400)));
        conn.execute("PRAGMA foreign_keys = OFF;", []).unwrap();
        conn.execute("DELETE FROM content_blobs", []).unwrap();
        let err = resolve(&conn, &stored(&conn, id), false)
            .unwrap()
            .unwrap_err();
        assert!(matches!(err, ContentError::MissingBlob(_)), "{err}");
        assert!(!verify(&conn).unwrap().is_empty());
    }

    /// Deterministic generator (xorshift) for the property test.
    struct Rng {
        state: u64,
        /// Also generates what makes the typed decoder fall back: protected
        /// members that start with `U+001E`, and `"` followed by `U+001E`
        /// inside strings.
        adversarial: bool,
    }

    impl Rng {
        fn next(&mut self) -> u64 {
            self.state ^= self.state << 13;
            self.state ^= self.state >> 7;
            self.state ^= self.state << 17;
            self.state
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }

        /// A string of 0 to 4096 bytes, often around the threshold, with
        /// control characters, leading `U+001E` and reference look-alikes.
        fn string(&mut self) -> String {
            let len = match self.below(4) {
                0 => self.below(40) as usize,
                1 => SHARE_MIN_BYTES - 2 + self.below(5) as usize,
                2 => self.below(700) as usize,
                _ => self.below(4097) as usize,
            };
            let alphabet: Vec<char> = if self.adversarial {
                "abc xyz\n\t\"\\é€😀\u{0}\u{1}\u{1e}\u{1f}"
            } else {
                "abc xyz\n\t\\é€😀\u{0}\u{1}\u{1e}\u{1f}"
            }
            .chars()
            .collect();
            let mut out = String::new();
            match self.below(6) {
                0 => out.push(ESC),
                1 => out.push_str(BLOB_PREFIX),
                2 => out.push_str(JSON_PREFIX),
                _ => {}
            }
            while out.len() < len {
                out.push(alphabet[self.below(alphabet.len() as u64) as usize]);
            }
            out
        }

        fn tool(&mut self) -> Value {
            json!({"type": "function", "function": {
                "name": format!("tool{}", self.below(8)),
                "description": self.string(),
                "parameters": {"type": "object", "properties": {"a": {"type": "string"}}},
            }})
        }

        fn value(&mut self, depth: u32) -> Value {
            match self.below(if depth == 0 { 3 } else { 5 }) {
                0 => Value::String(self.string()),
                1 => json!(self.below(1000)),
                2 => Value::Null,
                3 => Value::Array((0..self.below(4)).map(|_| self.value(depth - 1)).collect()),
                _ => Value::Object(
                    (0..self.below(4))
                        .map(|n| (format!("k{n}"), self.value(depth - 1)))
                        .collect(),
                ),
            }
        }

        fn record(&mut self) -> String {
            let mut data = serde_json::Map::new();
            for n in 0..self.below(4) {
                data.insert(format!("f{n}"), self.value(3));
            }
            for name in PROTECTED {
                if self.below(3) == 0 {
                    let value = if self.adversarial {
                        self.string()
                    } else {
                        format!("{name}-{}", self.below(1000))
                    };
                    data.insert(name.to_string(), Value::String(value));
                }
            }
            let kind = match self.below(5) {
                0 => {
                    let tools: Vec<Value> = (0..self.below(41)).map(|_| self.tool()).collect();
                    data.insert("tools".into(), Value::Array(tools));
                    "tool_baseline"
                }
                1 => {
                    let tools: Vec<Value> = (0..self.below(6)).map(|_| self.tool()).collect();
                    data.insert("added".into(), Value::Array(tools));
                    data.insert("removed".into(), json!(["x"]));
                    "tool_change"
                }
                2 => {
                    let tools: Vec<Value> = (0..self.below(41)).map(|_| self.tool()).collect();
                    data.insert("tools".into(), Value::Array(tools));
                    "tools_available"
                }
                3 => "text",
                _ => "tool_result",
            };
            serde_json::to_string(&json!({"type": kind, "data": data})).unwrap()
        }
    }

    #[test]
    fn intern_then_resolve_returns_the_input() {
        intern_then_resolve(true);
    }

    #[test]
    fn typed_decoder_decodes_every_ordinary_row_itself() {
        intern_then_resolve(false);
    }

    fn intern_then_resolve(adversarial: bool) {
        let conn = db();
        let mut rng = Rng {
            state: 0x9E37_79B9_7F4A_7C15,
            adversarial,
        };
        let mut rows = Vec::new();
        for _ in 0..400 {
            let text = rng.record();
            let id = store_part(&conn, &text);
            rows.push((id, text));
        }
        for (id, text) in &rows {
            // Compare as values: the stored form may order nothing differently,
            // but the claim is on decoded content.
            let back: Value = serde_json::from_str(&read_back(&conn, *id)).unwrap();
            let want: Value = serde_json::from_str(text).unwrap();
            assert_eq!(back, want, "row {id}");
            assert_eq!(&read_back(&conn, *id), text, "row {id} text");
        }
        assert_eq!(verify(&conn).unwrap(), Vec::<String>::new());
        // Batched resolution gives the same answers.
        let texts: Vec<String> = rows.iter().map(|(id, _)| stored(&conn, *id)).collect();
        let refs: Vec<(&str, bool)> = texts.iter().map(|text| (text.as_str(), false)).collect();
        let resolved = resolve_many(&conn, &refs).unwrap();
        for ((id, want), got) in rows.iter().zip(resolved) {
            assert_eq!(got.unwrap(), want.as_str(), "row {id} batched");
        }
        // The typed decoder gives the same values. Without the adversarial
        // inputs it decodes every row itself; with them, it decodes some.
        let (decoded, fallbacks) = decode_rows_counted::<Value>(&conn, &refs).unwrap();
        for ((id, want), got) in rows.iter().zip(decoded) {
            let want: Value = serde_json::from_str(want).unwrap();
            assert_eq!(got.unwrap(), want, "row {id} decoded");
        }
        let with_marks = texts
            .iter()
            .filter(|text| text.contains(ESCAPED_MARK))
            .count();
        if adversarial {
            assert!(
                fallbacks < with_marks,
                "all {with_marks} rows took the reference path"
            );
        } else {
            assert!(with_marks > 100, "{with_marks} rows hold references");
            assert_eq!(fallbacks, 0, "of {with_marks} rows");
        }
        // Deleting every row removes every blob.
        conn.execute("DELETE FROM message_parts", []).unwrap();
        assert_eq!(blob_count(&conn), 0);
        assert_eq!(verify(&conn).unwrap(), Vec::<String>::new());
    }
}
