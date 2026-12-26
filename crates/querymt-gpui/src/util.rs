//! Small helpers: clock, timestamps, labels.

/// The app version: the published release or nightly version when CI set
/// `QMT_VERSION` at build time, else the crate version (see `build.rs`).
pub const APP_VERSION: &str = env!("QMT_BUILD_VERSION");

/// A fast hasher for signatures a frame computes over many values (the
/// catalog, the transcript's rows): eight bytes per step, as rustc's
/// `FxHasher`. Not for maps that hold untrusted keys; it does not resist
/// collisions crafted on purpose. SipHash (`DefaultHasher`) cost a third of
/// a busy frame on a large catalog.
#[derive(Default, Clone, Copy)]
pub(crate) struct FastHasher(u64);

/// A `HashMap` with [`FastHasher`], for maps a frame builds and drops.
pub(crate) type FastMap<K, V> =
    std::collections::HashMap<K, V, std::hash::BuildHasherDefault<FastHasher>>;

/// A `HashSet` with [`FastHasher`].
pub(crate) type FastSet<K> =
    std::collections::HashSet<K, std::hash::BuildHasherDefault<FastHasher>>;

impl FastHasher {
    const SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;

    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(Self::SEED);
    }
}

impl std::hash::Hasher for FastHasher {
    fn write(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        for word in words {
            self.add(u64::from_le_bytes(*word));
        }
        if !rest.is_empty() {
            let mut word = [0; 8];
            word[..rest.len()].copy_from_slice(rest);
            self.add(u64::from_le_bytes(word));
        }
    }

    fn write_u8(&mut self, n: u8) {
        self.add(u64::from(n));
    }

    fn write_u32(&mut self, n: u32) {
        self.add(u64::from(n));
    }

    fn write_u64(&mut self, n: u64) {
        self.add(n);
    }

    fn write_usize(&mut self, n: usize) {
        self.add(n as u64);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod fast_hasher_tests {
    use super::FastHasher;
    use std::hash::{Hash, Hasher};

    fn hash(value: impl Hash) -> u64 {
        let mut h = FastHasher::default();
        value.hash(&mut h);
        h.finish()
    }

    // Row signatures rely on it: any one changed value changes the hash,
    // including in the tail of a string that is not a multiple of 8 bytes.
    #[test]
    fn one_changed_value_changes_the_hash() {
        assert_eq!(hash(("a/1", 3u64, true)), hash(("a/1", 3u64, true)));
        assert_ne!(hash(("a/1", 3u64, true)), hash(("a/1", 4u64, true)));
        assert_ne!(hash(("a/1", 3u64, true)), hash(("a/1", 3u64, false)));
        assert_ne!(hash("0123456789"), hash("0123456788"));
        assert_ne!(hash(("ab", "c")), hash(("a", "bc")));
        assert_ne!(hash(0u64), hash(1u64));
    }
}

pub fn now_ms() -> f64 {
    #[cfg(target_family = "wasm")]
    {
        js_sys::Date::now()
    }
    #[cfg(not(target_family = "wasm"))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64() * 1000.0)
            .unwrap_or(0.0)
    }
}

/// Parse `2026-11-07T23:26:14.731Z` (UTC, optional fraction / offset ignored) to epoch ms.
pub fn parse_rfc3339_ms(s: &str) -> Option<f64> {
    let num = |range: std::ops::Range<usize>| s.get(range)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, sec) = (num(11..13)?, num(14..16)?, num(17..19)?);
    // Days from civil (Howard Hinnant).
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (mo + if mo > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(((days * 86400 + h * 3600 + mi * 60 + sec) * 1000) as f64)
}

/// Current UTC time as `2026-11-07T23:26:14Z` (for diagnostic reports).
pub fn rfc3339_now() -> String {
    format_rfc3339((now_ms() / 1000.) as i64)
}

/// Epoch seconds as RFC 3339 UTC (civil from days, Howard Hinnant).
pub(crate) fn format_rfc3339(secs: i64) -> String {
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// The system's IANA time zone, or `UTC` when it cannot be read.
pub fn system_time_zone() -> String {
    iana_time_zone::get_timezone()
        .ok()
        .filter(|zone| !zone.is_empty())
        .unwrap_or_else(|| "UTC".into())
}

/// IANA zone names for a picker, sorted; always has UTC and the system zone.
pub fn time_zones() -> Vec<String> {
    let mut zones = known_time_zones();
    zones.push("UTC".into());
    zones.push(system_time_zone());
    zones.sort();
    zones.dedup();
    zones
}

/// Zones of the tz database's `zone1970.tab` (one per region).
#[cfg(not(target_family = "wasm"))]
fn known_time_zones() -> Vec<String> {
    let dirs = std::env::var("TZDIR").into_iter().chain(
        [
            "/usr/share/zoneinfo",
            "/etc/zoneinfo",
            "/usr/share/lib/zoneinfo",
        ]
        .map(String::from),
    );
    dirs.filter_map(|dir| std::fs::read_to_string(format!("{dir}/zone1970.tab")).ok())
        .map(|tab| parse_zone_tab(&tab))
        .find(|zones| !zones.is_empty())
        .unwrap_or_default()
}

#[cfg(target_family = "wasm")]
fn known_time_zones() -> Vec<String> {
    js_sys::Intl::supported_values_of(js_sys::Intl::SupportedValuesKey::TimeZone)
        .iter()
        .map(String::from)
        .collect()
}

/// Zone names of a `zone.tab`-style file: the third column of each entry.
#[cfg_attr(
    target_family = "wasm",
    allow(dead_code, reason = "not used by the web build")
)]
fn parse_zone_tab(tab: &str) -> Vec<String> {
    tab.lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split('\t').nth(2))
        .map(str::to_owned)
        .collect()
}

/// `name` when it names a machine or a mesh: for a machine that could not
/// read its own name the agent sends "unknown".
pub fn known_name(name: &str) -> Option<&str> {
    Some(name).filter(|name| !matches!(name.trim(), "" | "unknown"))
}

/// A mesh peer id shortened for display: `12D3KooWAbCd…WxYz1234`.
pub fn short_peer(id: &str) -> String {
    let chars: Vec<char> = id.chars().collect();
    if chars.len() <= 21 {
        return id.to_string();
    }
    let head: String = chars[..12].iter().collect();
    let tail: String = chars[chars.len() - 8..].iter().collect();
    format!("{head}\u{2026}{tail}")
}

#[cfg(test)]
mod short_peer_tests {
    use super::short_peer;

    #[test]
    fn a_long_peer_id_keeps_its_ends_around_an_ellipsis() {
        assert_eq!(
            short_peer("12D3KooWAbCdEfGhIjKlMnOpQrStUvWxYz1234"),
            "12D3KooWAbCd\u{2026}WxYz1234"
        );
        assert_eq!(short_peer("peer-short"), "peer-short");
    }
}

pub fn workspace_name(cwd: &str) -> String {
    cwd.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or(cwd)
        .to_string()
}

/// Full timestamp for tooltips: `Nov 7, 2026, 23:26 UTC` (the zone is named
/// only when the timestamp is in UTC; offsets are not converted).
pub fn absolute_time(timestamp: &str) -> Option<String> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let num = |range: std::ops::Range<usize>| timestamp.get(range)?.parse::<u32>().ok();
    let (year, month, day) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hour, minute) = (num(11..13)?, num(14..16)?);
    let name = MONTHS.get(month.checked_sub(1)? as usize)?;
    let utc = timestamp.ends_with('Z') || timestamp.ends_with("+00:00");
    Some(format!(
        "{name} {day}, {year}, {hour:02}:{minute:02}{}",
        if utc { " UTC" } else { "" }
    ))
}

/// Compact age like the Svelte app: `now`, `5m`, `2h`, `3d`, then `Oct 31`.
pub fn short_time(timestamp: &str) -> String {
    let Some(ms) = parse_rfc3339_ms(timestamp) else {
        return String::new();
    };
    let secs = ((now_ms() - ms) / 1000.0).max(0.0) as u64;
    match secs {
        0..60 => "now".into(),
        60..3600 => format!("{}m", secs / 60),
        3600..86400 => format!("{}h", secs / 3600),
        86400..604800 => format!("{}d", secs / 86400),
        _ => {
            const MONTHS: [&str; 12] = [
                "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
            ];
            let month = timestamp
                .get(5..7)
                .and_then(|m| m.parse::<usize>().ok())
                .unwrap_or(1);
            let day = timestamp
                .get(8..10)
                .and_then(|d| d.parse::<u32>().ok())
                .unwrap_or(1);
            format!("{} {day}", MONTHS[(month.clamp(1, 12)) - 1])
        }
    }
}

pub fn human_size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1048576 => format!("{:.0} KB", bytes as f64 / 1024.0),
        _ => format!("{:.1} MB", bytes as f64 / 1048576.0),
    }
}

/// YAML front matter leading a message (desktop `extractMessageFrontMatter`).
#[derive(Clone, Debug, PartialEq)]
pub struct FrontMatter {
    /// Exact prefix, delimiters and line endings included.
    pub source: String,
    /// The YAML between the delimiters.
    pub yaml: String,
}

/// Split `text` into its front matter and the body after it: a first line
/// `---`, then YAML up to a line `---` or `...`. Without a closing line the
/// text is ordinary Markdown (a leading rule) and is left whole.
pub fn split_front_matter(text: &str) -> Option<(FrontMatter, &str)> {
    let bom = if text.starts_with('\u{feff}') {
        '\u{feff}'.len_utf8()
    } else {
        0
    };
    let is_delim = |line: &str, marks: &[&str]| {
        let line = line.strip_suffix('\r').unwrap_or(line);
        marks.iter().any(|m| {
            line.strip_prefix(m)
                .is_some_and(|rest| rest.chars().all(|c| c == ' ' || c == '\t'))
        })
    };
    let first_end = text[bom..].find('\n')? + bom;
    if !is_delim(&text[bom..first_end], &["---"]) {
        return None;
    }
    let yaml_start = first_end + 1;
    let mut pos = yaml_start;
    for line in text[yaml_start..].split_inclusive('\n') {
        let next = pos + line.len();
        if is_delim(line.strip_suffix('\n').unwrap_or(line), &["---", "..."]) {
            let front = FrontMatter {
                source: text[..next].to_string(),
                yaml: text[yaml_start..pos].to_string(),
            };
            return Some((front, &text[next..]));
        }
        pos = next;
    }
    None
}

/// Longest agent-message header recognized, in bytes. It also bounds how much
/// of a streaming reply [`reply_body`] holds back.
const REPLY_HEADER_MAX: usize = 4096;

/// What an agent-message header names besides its `type`, each with a value.
const REPLY_HEADER_FIELDS: [&str; 4] = ["kind", "from", "to", "message_id"];

/// Where the text to show starts in a reply, or a waiting message, that may
/// lead with an agent-message header: front matter whose first key is
/// `type: agent_message`. Zero shows all of it.
///
/// A header counts only when it is complete, flat and followed by a body, so
/// text that merely looks like one stays visible. While `streaming`, a text
/// that can still become such a reply is held back whole (its length is
/// returned). The caller decides whether a header may stand here at all.
pub fn reply_body(text: &str, streaming: bool) -> usize {
    let held = if streaming { text.len() } else { 0 };
    match split_front_matter(text) {
        Some((front, body)) if front.source.len() <= REPLY_HEADER_MAX => {
            if !header_keys(&front.yaml)
                .is_some_and(|keys| REPLY_HEADER_FIELDS.iter().all(|key| keys.contains(key)))
            {
                return 0;
            }
            // Blank lines after the header go, indentation stays.
            let blank = body.len() - body.trim_start().len();
            if blank == body.len() {
                return held;
            }
            let lines = body[..blank].rfind('\n').map_or(0, |at| at + 1);
            text.len() - body.len() + lines
        }
        None if opens_header(text) => held,
        _ => 0,
    }
}

/// The keys of an agent-message header, `type: agent_message` first: one
/// `key: value` per line, each key once, a needed one not null. `None` for
/// any other YAML.
fn header_keys(yaml: &str) -> Option<Vec<&str>> {
    let mut keys = Vec::new();
    for line in yaml.lines() {
        let (key, value) = line.split_once(": ")?;
        let null = matches!(value.trim(), "null" | "Null" | "NULL");
        if null && REPLY_HEADER_FIELDS.contains(&key) {
            return None;
        }
        let value = header_value(value.trim())?;
        let fits = match keys.as_slice() {
            [] => key == "type" && value == "agent_message",
            seen => is_header_key(key) && !seen.contains(&key),
        };
        if !fits {
            return None;
        }
        keys.push(key);
    }
    Some(keys)
}

fn is_header_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// A non-empty one-line YAML string, quoted or plain. Anything else a value
/// can be (a block, a list, a map, an alias, a comment, `~`) is `None`.
fn header_value(value: &str) -> Option<String> {
    let value = if value.starts_with('"') {
        // A double-quoted YAML string of one line reads as a JSON string.
        serde_json::from_str(value).ok()?
    } else if let Some(rest) = value.strip_prefix('\'') {
        let inner = rest.strip_suffix('\'')?;
        (!inner.contains('\'')).then(|| inner.to_owned())?
    } else {
        let plain = value.starts_with(|c: char| c.is_alphanumeric())
            && !value.contains(": ")
            && !value.contains(" #")
            && !value.ends_with(':');
        plain.then(|| value.to_owned())?
    };
    (!value.trim().is_empty()).then_some(value)
}

/// More text can still make `text`, which has no closing line yet, a reply
/// with an agent-message header.
fn opens_header(text: &str) -> bool {
    if text.len() > REPLY_HEADER_MAX {
        return false;
    }
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some((first, rest)) = text.split_once('\n') else {
        // `trim_end`: blanks may follow the mark, as in `split_front_matter`.
        return "---".starts_with(text) || text.trim_end() == "---";
    };
    let (lines, last) = rest.split_at(rest.rfind('\n').map_or(0, |at| at + 1));
    let Some(keys) = header_keys(lines).filter(|_| first.trim_end() == "---") else {
        return false;
    };
    if keys.is_empty() {
        return ["agent_message", "\"agent_message\"", "'agent_message'"]
            .iter()
            .any(|name| format!("type: {name}").starts_with(last.trim_end()));
    }
    // The line being written: a closing mark or the next key.
    let (key, value) = last.split_once(':').unwrap_or((last, ""));
    "---".starts_with(last)
        || "...".starts_with(last)
        || is_header_key(key) && (value.is_empty() || value.starts_with(' '))
}

/// A session title as one line of text. Agents name a session after its first
/// prompt, so a title can hold several lines, code fences and other Markdown.
/// They do not say whether the user typed it: only sure markers go, and what
/// may be ordinary text (`__init__`, `2*3*4`, `<T>`, `C:\_x`) stays.
pub fn title_line(title: &str) -> String {
    let options = markdown::ParseOptions {
        constructs: markdown::Constructs {
            autolink: false,
            character_escape: false,
            character_reference: false,
            code_indented: false,
            definition: false,
            html_flow: false,
            html_text: false,
            gfm_strikethrough: true,
            // The parser panics on some lists ("1. ```", then "*"), so list
            // markers go by hand.
            list_item: false,
            ..Default::default()
        },
        gfm_strikethrough_single_tilde: false,
        ..Default::default()
    };
    // One number may start a sentence: "2024. What a year".
    let numbered = title.lines().filter_map(numbered_item).count() > 1;
    let source = title
        .lines()
        .map(|line| fence_on_own_line(list_item(line, numbered)))
        .collect::<String>();
    let mut text = String::new();
    match markdown::to_mdast(&source, &options) {
        Ok(root) => push_title(&root, &source, &mut text),
        Err(_) => text = source,
    }
    // Fences that are left had text on their line, or lost their other half.
    let text = text.replace("```", "\n");
    text.split(['\n', '\r'])
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn numbered_item(line: &str) -> Option<&str> {
    let line = line.trim_start();
    let rest = line.trim_start_matches(|c: char| c.is_ascii_digit());
    let item = rest.strip_prefix(". ").or(rest.strip_prefix(") "));
    item.filter(|_| rest.len() < line.len())
}

/// `line` without its list marker and task box.
fn list_item(line: &str, numbered: bool) -> &str {
    let strip = |text: &str, markers: [&str; 3]| {
        let marker = markers.into_iter().find(|m| text.starts_with(m));
        marker.map(|m| text.len() - text[m.len()..].trim_start().len())
    };
    let text = line.trim_start();
    if let Some(at) = strip(text, ["- ", "* ", "+ "]) {
        let item = &text[at..];
        return &item[strip(item, ["[ ] ", "[x] ", "[X] "]).unwrap_or(0)..];
    }
    numbered_item(line).filter(|_| numbered).unwrap_or(line)
}

/// `line`, with a fence that follows text on a line of its own: a prompt often
/// has "see this ```" where Markdown wants a new line.
fn fence_on_own_line(line: &str) -> String {
    if let Some(at) = line.find("```") {
        let (before, fence) = line.split_at(at);
        let language = fence.trim_start_matches('`').trim();
        if before.contains(char::is_alphabetic) && !language.contains(['`', ' ']) {
            return format!("{before}\n{fence}\n");
        }
    }
    format!("{line}\n")
}

/// Append the text of `node` without its Markdown markers, blocks on lines of
/// their own.
fn push_title(node: &markdown::mdast::Node, source: &str, out: &mut String) {
    use markdown::mdast::Node;
    let children = |out: &mut String| {
        for child in node.children().into_iter().flatten() {
            push_title(child, source, out);
        }
    };
    let span = node
        .position()
        .map_or(0..0, |p| p.start.offset..p.end.offset);
    let before = source[..span.start].chars().next_back();
    let after = source[span.end..].chars().next();
    let word = |c: Option<char>| {
        c.is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '\\' | '_'))
    };
    match node {
        Node::Text(text) => out.push_str(&text.value),
        Node::InlineCode(code) => out.push_str(&code.value),
        Node::Image(image) => out.push_str(&image.alt),
        Node::Break(_) => out.push('\n'),
        Node::Code(code) => {
            // More than a language word on the fence's line is text.
            if let (Some(first), Some(rest)) = (&code.lang, &code.meta) {
                out.push_str(&format!("{first} {rest}\n"));
            }
            out.push_str(&code.value);
            out.push('\n');
        }
        Node::Link(_) if word(before) => out.push_str(&source[span]),
        Node::Emphasis(_) | Node::Strong(_) | Node::Delete(_) => {
            let marker = if matches!(node, Node::Emphasis(_)) {
                1
            } else {
                2
            };
            let inner = &source[span.start + marker..span.end - marker];
            let name =
                source[span.clone()].starts_with('_') && !inner.contains(char::is_whitespace);
            let path = inner.starts_with('/') || inner.ends_with('/');
            let keep = name || path || word(before) || word(after);
            let marker = if keep {
                &source[span.start..span.start + marker]
            } else {
                ""
            };
            out.push_str(marker);
            children(out);
            out.push_str(marker);
        }
        Node::Paragraph(_) | Node::Heading(_) => {
            children(out);
            out.push('\n');
        }
        _ => children(out),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        format_rfc3339, parse_rfc3339_ms, parse_zone_tab, reply_body, split_front_matter,
        time_zones, title_line,
    };

    #[test]
    fn zone_tab_lists_the_zone_column() {
        let tab = "# comment\nAD\t+4230+00131\tEurope/Andorra\nUS\t+404251-0740023\tAmerica/New_York\tEastern (most areas)\n";
        assert_eq!(parse_zone_tab(tab), ["Europe/Andorra", "America/New_York"]);
        let zones = time_zones();
        assert!(zones.iter().any(|z| z == "UTC"));
        assert!(zones.is_sorted());
    }

    #[test]
    fn front_matter_is_split_from_the_body() {
        let text = "---\ntype: callback\nid: \"x\"\n---\nWorker turn returned.";
        let (fm, body) = split_front_matter(text).unwrap();
        assert_eq!(fm.yaml, "type: callback\nid: \"x\"\n");
        assert_eq!(fm.source, "---\ntype: callback\nid: \"x\"\n---\n");
        assert_eq!(body, "Worker turn returned.");
        // CRLF, BOM, `...` closing and trailing blanks on delimiters.
        let (fm, body) = split_front_matter("\u{feff}--- \r\na: 1\r\n...\t\r\nbody").unwrap();
        assert_eq!(fm.yaml, "a: 1\r\n");
        assert_eq!(body, "body");
        // Front matter only, closed at the end of the text.
        let (fm, body) = split_front_matter("---\na: 1\n---").unwrap();
        assert_eq!((fm.yaml.as_str(), body), ("a: 1\n", ""));
    }

    #[test]
    fn text_without_closed_front_matter_is_left_whole() {
        assert!(split_front_matter("--- \nnot closed\nstill text").is_none());
        assert!(split_front_matter("plain\n---\na: 1\n---\n").is_none());
        assert!(split_front_matter("---- \na\n---\n").is_none());
        assert!(split_front_matter("---").is_none());
        assert!(split_front_matter("").is_none());
    }

    const REPLY_HEADER: &str = "---\ntype: agent_message\nkind: \"answer\"\nfrom: 'a'\nto: b\nsent_at: 2026-12-20T09:12:34Z\nmessage_id: \"m-1\"\n---\n";

    #[test]
    fn a_reply_header_ends_where_the_body_starts() {
        for (gap, body) in [("", "Done."), ("\n \n", "    code\n"), ("", "---\nrule")] {
            let text = format!("{REPLY_HEADER}{gap}{body}");
            assert_eq!(&text[reply_body(&text, false)..], body);
        }
        let crlf = format!("\u{feff}{REPLY_HEADER}\nDone.").replace('\n', "\r\n");
        assert_eq!(&crlf[reply_body(&crlf, false)..], "Done.");
    }

    #[test]
    fn anything_but_a_complete_flat_header_is_text() {
        let with = |from: &str, to: &str| {
            assert!(REPLY_HEADER.contains(from));
            format!("{}\nDone.", REPLY_HEADER.replacen(from, to, 1))
        };
        for text in [
            // The type: another one, not first, nested, a comment, in a string.
            with("agent_message", "callback"),
            with("type: agent_message\n", ""),
            with("type: agent_message\n", "note: x\ntype: agent_message\n"),
            with("type: agent_message\n", "data:\n  type: agent_message\n"),
            with("type: agent_message\n", "# type: agent_message\n"),
            with("type: agent_message", "note: \"type: agent_message\""),
            with("agent_message", "agent_message # really"),
            // A field that is missing, empty, repeated or not one string.
            with("message_id: \"m-1\"\n", ""),
            with("message_id: \"m-1\"", "message_id: \"\""),
            with("message_id: \"m-1\"", "message_id:"),
            with("message_id: \"m-1\"", "message_id: null"),
            with("message_id: \"m-1\"", "message_id: Null"),
            with("kind: \"answer\"", "kind: NULL"),
            with("from: 'a'", "from: ~"),
            with("to: b", "to: null"),
            with("message_id: \"m-1\"", "message_id: \"m-1"),
            with("to: b", "to: b\nto: c"),
            with("to: b", "to: b\nnote: |\n  Real text."),
            with("to: b", "to: [b, c]"),
            with("to: b", "to: b\n\nReal text."),
            with("to: b", "to: b\nReal text: it failed"),
            // Not at the start, not closed, nothing after it, too long.
            format!("\n{REPLY_HEADER}\nDone."),
            format!("Done.\n{REPLY_HEADER}\nDone."),
            with("\"m-1\"\n---", "\"m-1\"\n----"),
            format!("{REPLY_HEADER}\n \n"),
            with("to: b", &format!("to: {}", "b".repeat(5000))),
        ] {
            assert_eq!(reply_body(&text, false), 0, "{text}");
        }
    }

    /// Quoted, or only starting like it, null is a string. An optional field
    /// may be null: a first message answers none.
    #[test]
    fn a_null_that_is_text_or_optional_keeps_the_header() {
        for (from, to) in [
            ("\"m-1\"", "\"null\""),
            ("\"m-1\"", "'~'"),
            ("\"m-1\"", "nullable-1"),
            ("to: b", "to: b\nin_reply_to: null"),
        ] {
            let text = format!("{}\nDone.", REPLY_HEADER.replacen(from, to, 1));
            assert_eq!(&text[reply_body(&text, false)..], "Done.", "{text}");
        }
    }

    #[test]
    fn a_streaming_text_is_held_only_while_it_can_become_a_header() {
        for end in 1..=REPLY_HEADER.len() {
            let text = &REPLY_HEADER[..end];
            assert_eq!(reply_body(text, true), end, "{text}");
            assert_eq!(reply_body(text, false), 0, "{text}");
        }
        let long = format!("---\ntype: agent_message\nkind: {}", "x".repeat(5000));
        for text in [
            "A",
            "- item",
            "----",
            "---\n\n",
            "---\ntitle",
            "---\ntype: callback",
            "---\ntype: agent_message\nJust text",
            "---\ntype: agent_message\nkind: a\n\n",
            &long,
        ] {
            assert_eq!(reply_body(text, true), 0, "{text}");
        }
    }

    #[test]
    fn rfc3339_round_trips() {
        assert_eq!(format_rfc3339(0), "1970-01-01T00:00:00Z");
        let s = "2026-11-07T23:26:14Z";
        let secs = (parse_rfc3339_ms(s).unwrap() / 1000.) as i64;
        assert_eq!(format_rfc3339(secs), s);
        assert_eq!(format_rfc3339(951_782_400), "2000-02-29T00:00:00Z");
    }

    #[test]
    fn a_title_is_one_line_without_markdown() {
        let fence = "```";
        for (title, line) in [
            (
                "see this\n```\non main [$] is 📦 v0.6.0 via 🦀 v1...",
                "see this on main [$] is 📦 v0.6.0 via 🦀 v1...",
            ),
            (
                "```rust\nfn main() {\n    run();\n}\n```",
                "fn main() { run(); }",
            ),
            (
                "see this ```text\non main\n``` please",
                "see this on main please",
            ),
            ("fix\n~~~\na\n~~~\n\nand b", "fix a and b"),
            // Cut off by the agent, also inside the language word.
            ("see this\n```...", "see this"),
            ("see this\n```ru...", "see this"),
            ("see this ``` on ma...", "see this on ma..."),
            (
                "# Plan\n\n- [ ] read **all** notes\n- write `a_b`",
                "Plan read all notes write a_b",
            ),
            ("1. read\n2. write", "read write"),
            ("1. ```\n* a", "1. a"),
            ("> quoted\n> twice\n\nwhy?", "quoted twice why?"),
            (
                "*Why* does [the page](https://x.y/z) ~~not~~ load?",
                "Why does the page not load?",
            ),
            ("__very important__: ***read***", "very important: read"),
            (
                "Überschrift\r\n===\r\nписьмо 👩‍👩‍👧 **да**",
                "Überschrift письмо 👩‍👩‍👧 да",
            ),
        ] {
            assert_eq!(title_line(title), line, "{title:?}");
        }
        for nothing in ["", " \n ", fence, "```rust", "```\n```", "---"] {
            assert_eq!(title_line(nothing), "", "{nothing:?}");
        }
    }

    #[test]
    fn a_title_keeps_ordinary_text() {
        for title in [
            "rename snake_case and __init__ in __init__.py",
            "why is 2 * 3 * 4 not 2*3*4 or 2**3**4",
            "a > b, a < b && c",
            "#123 and C# and F#",
            "Vec<T>, <T> and <std::string>",
            r"open C:\_new\*a*\x and \*this\*",
            "delete **/node_modules/** and src/**/*.rs, src/*/a*/b",
            "f(*args, **kwargs) and _private_",
            "~/notes and ~/work",
            "call table[0](x), [x] and [1]",
            "R&amp;D  with two spaces",
            "2024. What a year",
            "a | b\t| c",
            "one ` alone",
        ] {
            assert_eq!(title_line(title), title);
        }
        assert_eq!(title_line("two\nlines  here"), "two lines  here");
    }
}
