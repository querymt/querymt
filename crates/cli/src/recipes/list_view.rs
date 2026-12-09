//! The table `qmt recipes list` prints.
//!
//! One line per recipe under a header. A column that would say the same on every line is left
//! out (the provider type of a list of `llama_cpp` recipes, the origin of a list of saved ones),
//! and the title gives way when the line would be wider than the terminal. The model file and
//! every other fact are in `qmt recipes show` and `--json`.

/// What a line says about one recipe.
#[derive(Debug, Clone)]
pub struct ListRow {
    pub id: String,
    pub title: String,
    pub provider_type: String,
    /// The download size, written out; `None` when the recipe does not state it.
    pub size: Option<String>,
    /// `ready` or `not downloaded`.
    pub state: &'static str,
    pub fit: FitText,
    pub origin: String,
}

/// Whether the recipe fits this machine, as a line says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FitText {
    Fits,
    DoesNotFit,
    Unknown,
}

impl FitText {
    fn text(self) -> &'static str {
        match self {
            FitText::Fits => "fits",
            FitText::DoesNotFit => "does not fit",
            FitText::Unknown => "unknown",
        }
    }
}

/// Where the table is printed.
#[derive(Debug, Clone, Copy, Default)]
pub struct Layout {
    /// Columns of the terminal. `None` (output that is not a terminal) never shortens a title.
    pub width: Option<usize>,
    /// Dim the header with ANSI escapes.
    pub color: bool,
}

/// The title keeps at least this many columns, however narrow the terminal is.
const MIN_TITLE: usize = 16;
const GAP: &str = "  ";

struct Column {
    header: &'static str,
    cells: Vec<String>,
    right: bool,
    /// The column that is shortened when the line is too wide.
    flexible: bool,
}

impl Column {
    fn new(header: &'static str, cells: Vec<String>) -> Self {
        Self {
            header,
            cells,
            right: false,
            flexible: false,
        }
    }

    fn natural_width(&self) -> usize {
        self.cells
            .iter()
            .map(|c| c.chars().count())
            .chain([self.header.chars().count()])
            .max()
            .unwrap_or(0)
    }
}

fn varies(values: impl Iterator<Item = String>) -> bool {
    let mut values = values;
    match values.next() {
        Some(first) => values.any(|v| v != first),
        None => false,
    }
}

/// `text` cut to `width` columns, with `…` where it was cut.
fn shorten(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_string();
    }
    let kept: String = text.chars().take(width.saturating_sub(1)).collect();
    format!("{}…", kept.trim_end())
}

fn pad(text: &str, width: usize, right: bool) -> String {
    let fill = width.saturating_sub(text.chars().count());
    if right {
        format!("{}{text}", " ".repeat(fill))
    } else {
        format!("{text}{}", " ".repeat(fill))
    }
}

pub fn render(rows: &[ListRow], layout: Layout) -> String {
    if rows.is_empty() {
        return String::new();
    }
    let cells = |f: &dyn Fn(&ListRow) -> String| rows.iter().map(f).collect::<Vec<_>>();
    let mut size = Column::new(
        "SIZE",
        cells(&|r| r.size.clone().unwrap_or_else(|| "-".to_string())),
    );
    size.right = true;
    let mut title = Column::new("TITLE", cells(&|r| r.title.clone()));
    title.flexible = true;
    let mut columns = vec![
        Column::new("ID", cells(&|r| r.id.clone())),
        title,
        size,
        Column::new("STATE", cells(&|r| r.state.to_string())),
    ];
    if varies(rows.iter().map(|r| r.provider_type.clone())) {
        columns.push(Column::new("TYPE", cells(&|r| r.provider_type.clone())));
    }
    // Most recipes state no requirements, so "unknown" says nothing; the column is for the
    // recipes that are known not to fit.
    if rows.iter().any(|r| r.fit == FitText::DoesNotFit) {
        columns.push(Column::new("FIT", cells(&|r| r.fit.text().to_string())));
    }
    if varies(rows.iter().map(|r| r.origin.clone())) {
        columns.push(Column::new("FROM", cells(&|r| r.origin.clone())));
    }

    let mut widths: Vec<usize> = columns.iter().map(Column::natural_width).collect();
    if let Some(total) = layout.width {
        let gaps = GAP.len() * (columns.len() - 1);
        let others: usize = columns
            .iter()
            .zip(&widths)
            .filter(|(c, _)| !c.flexible)
            .map(|(_, w)| *w)
            .sum();
        let room = total.saturating_sub(others + gaps).max(MIN_TITLE);
        for (column, width) in columns.iter().zip(widths.iter_mut()) {
            if column.flexible {
                *width = (*width).min(room);
            }
        }
    }

    let line = |texts: Vec<&str>| {
        let parts: Vec<String> = texts
            .iter()
            .zip(columns.iter().zip(&widths))
            .map(|(text, (column, width))| {
                let text = if column.flexible {
                    shorten(text, *width)
                } else {
                    (*text).to_string()
                };
                pad(&text, *width, column.right)
            })
            .collect();
        parts.join(GAP).trim_end().to_string()
    };
    let mut out = String::new();
    let header = line(columns.iter().map(|c| c.header).collect());
    if layout.color {
        out.push_str(&format!("\x1b[2m{header}\x1b[0m\n"));
    } else {
        out.push_str(&header);
        out.push('\n');
    }
    for ix in 0..rows.len() {
        out.push_str(&line(
            columns.iter().map(|c| c.cells[ix].as_str()).collect(),
        ));
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, title: &str) -> ListRow {
        ListRow {
            id: id.into(),
            title: title.into(),
            provider_type: "llama_cpp".into(),
            size: Some("9.8 GB".into()),
            state: "not downloaded",
            fit: FitText::Unknown,
            origin: "saved".into(),
        }
    }

    fn lines(text: &str) -> Vec<&str> {
        text.lines().collect()
    }

    #[test]
    fn a_header_names_the_columns_and_a_line_follows_per_recipe() {
        let out = render(
            &[row("alpha", "Alpha model"), row("beta-long-id", "Beta")],
            Layout::default(),
        );
        let lines = lines(&out);
        assert_eq!(lines.len(), 3, "{out}");
        assert!(
            lines[0].starts_with("ID") && lines[0].contains("TITLE"),
            "{out}"
        );
        assert!(lines[1].starts_with("alpha") && lines[2].starts_with("beta-long-id"));
        // The columns line up.
        assert_eq!(lines[1].find("Alpha"), lines[2].find("Beta"), "{out}");
        assert_eq!(lines[1].find("9.8"), lines[2].find("9.8"), "{out}");
    }

    #[test]
    fn a_column_that_is_the_same_on_every_line_is_left_out() {
        let out = render(&[row("a", "A"), row("b", "B")], Layout::default());
        for left_out in ["TYPE", "FIT", "FROM", "llama_cpp", "saved"] {
            assert!(!out.contains(left_out), "{left_out} in {out}");
        }
    }

    #[test]
    fn a_column_that_differs_is_shown() {
        let mut other = row("b", "B");
        other.provider_type = "llama_cpp+club3090".into();
        other.origin = "club-3090".into();
        let out = render(&[row("a", "A"), other], Layout::default());
        let lines = lines(&out);
        assert!(
            lines[0].contains("TYPE") && lines[0].contains("FROM"),
            "{out}"
        );
        assert!(
            lines[1].contains("llama_cpp") && lines[1].contains("saved"),
            "{out}"
        );
        assert!(
            lines[2].contains("llama_cpp+club3090") && lines[2].contains("club-3090"),
            "{out}"
        );
    }

    #[test]
    fn fit_is_shown_when_a_recipe_does_not_fit() {
        let mut big = row("big", "Big");
        big.fit = FitText::DoesNotFit;
        let mut fits = row("small", "Small");
        fits.fit = FitText::Fits;
        let out = render(&[fits, big, row("unsure", "Unsure")], Layout::default());
        let lines = lines(&out);
        assert!(lines[0].contains("FIT"), "{out}");
        assert!(lines[1].contains("fits"), "{out}");
        assert!(lines[2].contains("does not fit"), "{out}");
        assert!(lines[3].contains("unknown"), "{out}");
    }

    #[test]
    fn a_missing_size_is_a_dash() {
        let mut r = row("a", "A");
        r.size = None;
        assert!(lines(&render(&[r], Layout::default()))[1].contains(" -"));
    }

    #[test]
    fn the_title_gives_way_to_the_terminal_width() {
        let long = "Qwen 3.8 27B ukisai-swift15-gsq-rco-iq3s-mtp on 1 GPU";
        let rows = [row("qwen38-27b-swift15-iq3s-mtp", long), row("b", "Short")];
        let out = render(
            &rows,
            Layout {
                width: Some(80),
                color: false,
            },
        );
        for line in out.lines() {
            assert!(
                line.chars().count() <= 80,
                "{} wide: {line}",
                line.chars().count()
            );
        }
        let first = lines(&out)[1];
        assert!(first.contains('…'), "{out}");
        assert!(
            first.ends_with("not downloaded"),
            "state stays whole: {out}"
        );
        assert!(lines(&out)[2].contains("Short"), "{out}");
    }

    #[test]
    fn a_title_is_never_shortened_without_a_width() {
        let long = "x".repeat(200);
        let out = render(&[row("a", &long)], Layout::default());
        assert!(out.contains(&long));
    }

    #[test]
    fn a_very_narrow_terminal_still_leaves_the_title_readable() {
        let out = render(
            &[row("a", "A rather long title for a narrow terminal")],
            Layout {
                width: Some(20),
                color: false,
            },
        );
        assert!(lines(&out)[1].contains("A rather long"), "{out}");
    }

    #[test]
    fn the_header_is_dimmed_only_with_color() {
        let rows = [row("a", "A")];
        let plain = render(&rows, Layout::default());
        assert!(!plain.contains('\x1b'));
        let colored = render(
            &rows,
            Layout {
                width: None,
                color: true,
            },
        );
        assert!(colored.starts_with("\x1b[2mID"), "{colored:?}");
        assert!(!lines(&colored)[1].contains('\x1b'));
    }

    #[test]
    fn nothing_is_printed_for_no_recipes() {
        assert_eq!(render(&[], Layout::default()), "");
    }
}
