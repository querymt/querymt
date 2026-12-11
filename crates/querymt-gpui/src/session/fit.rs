//! How the generic tool card lays out what it shows: JSON fitted to a width,
//! text with its tab-separated columns aligned, and for every line its hang,
//! the place its wrapped rows continue under, so that a wrapped line never
//! starts again at the left edge.
//!
//! Pure and UI-free, computed once when the arguments or the result arrive
//! (`ArgsView::of`, `ResultView::of`). The JSON stays JSON: the same keys in
//! the same order, only the whitespace differs from an indented dump.

use serde_json::Value;

/// Columns a result's JSON is fitted to: a compact pane's card holds about 84
/// characters of the code face at its default size, the main window's more.
pub const RESULT_WIDTH: usize = 80;
/// Columns of the arguments, which share their rows with the heading's mark
/// and its copy button.
pub const ARGS_WIDTH: usize = 72;

/// Containers nested deeper than this never go on one line.
const INLINE_DEPTH: usize = 2;
/// A long array of scalars fills its lines when no item is wider than this;
/// otherwise it has one item per line.
const FILL_ITEM: usize = 24;
/// The furthest column a JSON line's wrapped rows continue at (under its
/// string value); beyond it they continue two columns in.
const JSON_HANG_MAX: usize = 40;
/// The furthest column a tab-separated row's wrapped rows continue at (under
/// its last column); beyond it they continue two columns in.
const CELL_HANG_MAX: usize = 56;
/// Widest a tab column grows: a longer cell pushes only its own row on.
const CELL_MAX: usize = 40;
/// Spaces between aligned tab columns.
const CELL_GAP: usize = 2;

/// Lines, and per line the byte offset its wrapped rows continue under.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fitted {
    /// The lines, joined with `\n`.
    pub text: String,
    /// One per line: a byte offset inside the line, 0 when the line has none.
    pub hangs: Vec<usize>,
}

impl Fitted {
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn line_count(&self) -> usize {
        self.hangs.len()
    }

    fn push(&mut self, line: String, hang: usize) {
        if !self.hangs.is_empty() {
            self.text.push('\n');
        }
        self.text.push_str(&line);
        self.hangs.push(hang);
    }
}

/// `value` as JSON laid out for `width` columns: a container that fits goes
/// on one line (unless nested deeper than [`INLINE_DEPTH`]), objects of the
/// same keys in an array line up as columns, a long array of short scalars
/// fills its lines, and everything else is indented one entry per line.
pub fn json(value: &Value, width: usize) -> Fitted {
    let mut out = Fitted::default();
    emit(&mut out, value, 0, "", "", width);
    out
}

/// The hang of a line with no layout of its own: two characters past its
/// indentation (where a list item's text starts), 0 when the line ends
/// before.
pub fn hang_of(line: &str) -> usize {
    let indent = line.len() - line.trim_start().len();
    line[indent..]
        .char_indices()
        .nth(2)
        .map_or(0, |(at, _)| indent + at)
}

/// `text` with the columns of its tab-separated lines aligned (each run of
/// lines with tabs is one table), and per line the byte offset of its last
/// column when its wrapped rows continue under it. `None` without tabs, or
/// with escape sequences or other control characters, whose width the
/// columns cannot be measured with (the terminal's tab stops apply then).
pub fn align_tabs(text: &str) -> Option<(String, Vec<Option<usize>>)> {
    if !text.contains('\t') {
        return None;
    }
    let lines: Vec<&str> = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    if lines
        .iter()
        .any(|l| l.chars().any(|c| c.is_control() && c != '\t'))
    {
        return None;
    }
    let mut out = String::with_capacity(text.len() + text.len() / 4);
    let mut hangs = Vec::with_capacity(lines.len());
    let mut push = |out: &mut String, line: &str, hang: Option<usize>| {
        if !hangs.is_empty() {
            out.push('\n');
        }
        out.push_str(line);
        hangs.push(hang);
    };
    let mut i = 0;
    while i < lines.len() {
        if !lines[i].contains('\t') {
            push(&mut out, lines[i], None);
            i += 1;
            continue;
        }
        let end = (i..lines.len())
            .find(|&j| !lines[j].contains('\t'))
            .unwrap_or(lines.len());
        let rows: Vec<Vec<&str>> = lines[i..end]
            .iter()
            .map(|l| l.split('\t').collect())
            .collect();
        let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
        // A row's last cell does not size its column: it ends the row.
        let widths: Vec<usize> = (0..columns.saturating_sub(1))
            .map(|j| {
                rows.iter()
                    .filter(|row| row.len() > j + 1)
                    .map(|row| cols(row[j]).min(CELL_MAX))
                    .max()
                    .unwrap_or(0)
            })
            .collect();
        for row in &rows {
            let last = row.len() - 1;
            let mut line = String::new();
            for (j, cell) in row[..last].iter().enumerate() {
                line.push_str(cell);
                let pad = widths[j].saturating_sub(cols(cell)) + CELL_GAP;
                line.extend(std::iter::repeat_n(' ', pad));
            }
            let start = line.len();
            line.push_str(row[last]);
            let hang = (last > 0 && start < line.len() && cols(&line[..start]) <= CELL_HANG_MAX)
                .then_some(start);
            push(&mut out, &line, hang);
        }
        i = end;
    }
    Some((out, hangs))
}

/// Characters of `text`: its columns in the code face.
fn cols(text: &str) -> usize {
    text.chars().count()
}

/// How deep containers nest in `value`: 0 for a scalar or an empty one.
fn depth(value: &Value) -> usize {
    match value {
        Value::Object(map) => map.values().map(depth).max().map_or(0, |d| d + 1),
        Value::Array(items) => items.iter().map(depth).max().map_or(0, |d| d + 1),
        _ => 0,
    }
}

/// A key or string value as JSON writes it, quoted and escaped.
fn quoted(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_else(|_| format!("\"{text}\""))
}

/// `value` on one line: `{ "a": 1, "b": [1, 2] }`.
fn inline(value: &Value) -> String {
    match value {
        Value::Object(map) if map.is_empty() => "{}".into(),
        Value::Object(map) => {
            let entries: Vec<String> = map
                .iter()
                .map(|(k, v)| format!("{}: {}", quoted(k), inline(v)))
                .collect();
            format!("{{ {} }}", entries.join(", "))
        }
        Value::Array(items) => {
            let items: Vec<String> = items.iter().map(inline).collect();
            format!("[{}]", items.join(", "))
        }
        scalar => scalar.to_string(),
    }
}

/// Writes `value` at `indent`, after `prefix` (`"key": `) and before
/// `suffix` (a comma or nothing).
fn emit(out: &mut Fitted, value: &Value, indent: usize, prefix: &str, suffix: &str, width: usize) {
    let pad = " ".repeat(indent);
    let scalar = !matches!(value, Value::Object(_) | Value::Array(_));
    if scalar || depth(value) <= INLINE_DEPTH {
        let line = format!("{pad}{prefix}{}{suffix}", inline(value));
        if scalar || depth(value) == 0 || cols(&line) <= width {
            // A string's wrapped rows continue under its first character.
            let at = pad.len() + prefix.len() + 1;
            let hang = if value.is_string() && cols(&line[..at]) <= JSON_HANG_MAX {
                at
            } else {
                hang_of(&line)
            };
            out.push(line, hang);
            return;
        }
    }
    let inner = indent + 2;
    match value {
        Value::Object(map) => {
            let open = format!("{pad}{prefix}{{");
            let hang = hang_of(&open);
            out.push(open, hang);
            let last = map.len() - 1;
            for (i, (key, item)) in map.iter().enumerate() {
                let key = format!("{}: ", quoted(key));
                emit(
                    out,
                    item,
                    inner,
                    &key,
                    if i == last { "" } else { "," },
                    width,
                );
            }
        }
        Value::Array(items) => {
            let open = format!("{pad}{prefix}[");
            let hang = hang_of(&open);
            out.push(open, hang);
            if !table(out, items, inner, width) && !fill(out, items, inner, width) {
                let last = items.len() - 1;
                for (i, item) in items.iter().enumerate() {
                    emit(
                        out,
                        item,
                        inner,
                        "",
                        if i == last { "" } else { "," },
                        width,
                    );
                }
            }
        }
        _ => unreachable!("scalars are written on one line"),
    }
    let close = if value.is_object() { '}' } else { ']' };
    out.push(format!("{pad}{close}{suffix}"), 0);
}

/// Objects of the same keys, in the same order, as rows whose entries line
/// up in columns. `false` (nothing written) when `items` are not such rows
/// or the rows do not fit.
fn table(out: &mut Fitted, items: &[Value], indent: usize, width: usize) -> bool {
    let Some(Value::Object(first)) = items.first() else {
        return false;
    };
    if items.len() < 2 || first.is_empty() {
        return false;
    }
    let keys: Vec<&String> = first.keys().collect();
    let last = keys.len() - 1;
    let mut cells: Vec<Vec<String>> = Vec::with_capacity(items.len());
    for item in items {
        let Value::Object(map) = item else {
            return false;
        };
        if map.len() != keys.len()
            || !map.keys().zip(&keys).all(|(a, b)| a == *b)
            || map.values().any(|v| depth(v) > 1)
        {
            return false;
        }
        cells.push(
            map.iter()
                .enumerate()
                .map(|(j, (k, v))| {
                    let comma = if j == last { "" } else { "," };
                    format!("{}: {}{comma}", quoted(k), inline(v))
                })
                .collect(),
        );
    }
    let widths: Vec<usize> = (0..keys.len())
        .map(|j| cells.iter().map(|row| cols(&row[j])).max().unwrap_or(0))
        .collect();
    // `{ ` + cells and the spaces between them + ` }` + `,`
    let row_cols = indent + 2 + widths.iter().sum::<usize>() + last + 3;
    if row_cols > width {
        return false;
    }
    let pad = " ".repeat(indent);
    let last_row = cells.len() - 1;
    for (i, row) in cells.iter().enumerate() {
        let mut line = format!("{pad}{{ ");
        for (j, cell) in row.iter().enumerate() {
            if j > 0 {
                line.push(' ');
            }
            line.push_str(cell);
            line.extend(std::iter::repeat_n(' ', widths[j] - cols(cell)));
        }
        line.push_str(" }");
        if i != last_row {
            line.push(',');
        }
        let hang = hang_of(&line);
        out.push(line, hang);
    }
    true
}

/// Short scalars filling lines of `width` columns. `false` (nothing written)
/// when an item is a container or wider than [`FILL_ITEM`].
fn fill(out: &mut Fitted, items: &[Value], indent: usize, width: usize) -> bool {
    if items.len() < 2 {
        return false;
    }
    let mut texts = Vec::with_capacity(items.len());
    for item in items {
        if item.is_object() || item.is_array() {
            return false;
        }
        let text = inline(item);
        if cols(&text) > FILL_ITEM {
            return false;
        }
        texts.push(text);
    }
    let pad = " ".repeat(indent);
    let last = texts.len() - 1;
    let mut line = pad.clone();
    for (i, text) in texts.iter().enumerate() {
        let comma = if i == last { "" } else { "," };
        let started = line.len() > pad.len();
        if started && cols(&line) + 1 + cols(text) + comma.len() > width {
            out.push(std::mem::replace(&mut line, pad.clone()), pad.len());
        }
        if line.len() > pad.len() {
            line.push(' ');
        }
        line.push_str(text);
        line.push_str(comma);
    }
    out.push(line, pad.len());
    true
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn short_containers_share_a_line_and_the_text_stays_the_same_json() {
        let value = json!({
            "city": "Lisbon",
            "units": "metric",
            "window": { "from": "2026-03-02", "days": 3 },
            "stations": ["north", "harbour"],
            "notes": "a note long enough that this whole object cannot fit on one line"
        });
        let fitted = json(&value, RESULT_WIDTH);
        assert_eq!(
            fitted.text,
            "{\n  \
               \"city\": \"Lisbon\",\n  \
               \"units\": \"metric\",\n  \
               \"window\": { \"from\": \"2026-03-02\", \"days\": 3 },\n  \
               \"stations\": [\"north\", \"harbour\"],\n  \
               \"notes\": \"a note long enough that this whole object cannot fit on one line\"\n\
             }"
        );
        assert_eq!(fitted.line_count(), fitted.text.lines().count());
        // The same value, keys in the same order.
        let back: Value = serde_json::from_str(&fitted.text).unwrap();
        assert_eq!(back, value);
        assert_eq!(
            back.as_object().unwrap().keys().collect::<Vec<_>>(),
            value.as_object().unwrap().keys().collect::<Vec<_>>()
        );
    }

    #[test]
    fn objects_of_the_same_keys_line_up_as_columns() {
        let value = json!({ "days": [
            { "date": "2026-03-02", "high": 19, "low": 12, "sky": "clear" },
            { "date": "2026-03-03", "high": 7, "low": -1, "sky": "rain" }
        ]});
        let fitted = json(&value, RESULT_WIDTH);
        let lines: Vec<&str> = fitted.text.lines().collect();
        assert_eq!(
            lines[2],
            r#"    { "date": "2026-03-02", "high": 19, "low": 12, "sky": "clear" },"#
        );
        assert_eq!(
            lines[3],
            r#"    { "date": "2026-03-03", "high": 7,  "low": -1, "sky": "rain"  }"#
        );
        assert_eq!(serde_json::from_str::<Value>(&fitted.text).unwrap(), value);
    }

    #[test]
    fn long_arrays_of_short_scalars_fill_their_lines() {
        let ids: Vec<u32> = (1000..1030).collect();
        let fitted = json(&json!({ "ids": ids }), 40);
        assert!(fitted.text.lines().all(|l| l.chars().count() <= 40));
        assert_eq!(
            fitted.text.lines().nth(2),
            Some("    1000, 1001, 1002, 1003, 1004, 1005,")
        );
        assert_eq!(
            serde_json::from_str::<Value>(&fitted.text).unwrap(),
            json!({ "ids": ids })
        );
    }

    #[test]
    fn a_long_string_wraps_under_its_first_character() {
        let fitted = json(&json!({ "summary": "word ".repeat(30) }), RESULT_WIDTH);
        let line = fitted.text.lines().nth(1).unwrap();
        assert_eq!(&line[..fitted.hangs[1]], "  \"summary\": \"");
    }

    #[test]
    fn tab_columns_line_up_and_wrap_under_the_last_one() {
        let text = "T-1042\topen\thigh\tPrinter jams on duplex\r\n\
                    T-1043\tclosed\tlow\tTypo in onboarding email\n\
                    (2 tickets)\n";
        let (aligned, hangs) = align_tabs(text).unwrap();
        let lines: Vec<&str> = aligned.lines().collect();
        assert_eq!(lines[0], "T-1042  open    high  Printer jams on duplex");
        assert_eq!(lines[1], "T-1043  closed  low   Typo in onboarding email");
        assert_eq!(lines[2], "(2 tickets)");
        assert_eq!(&lines[0][hangs[0].unwrap()..], "Printer jams on duplex");
        assert_eq!(hangs[2], None);
        // Escapes have no width the columns could be measured with.
        assert_eq!(align_tabs("\x1b[31mred\x1b[0m\tcell"), None);
        assert_eq!(align_tabs("no tabs"), None);
    }
}
