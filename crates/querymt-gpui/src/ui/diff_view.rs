//! The diff viewer of the app: the kit's `gpui_kit::component::diff` over
//! patches built by [`crate::session::patch`] (design D1, D2, D5, D6).
//!
//! The turn changes panel and the edit cards both show a [`DiffView`]. It
//! owns the retained `DiffState`, rebuilds its files only when the patch
//! changes, and installs the app's highlighter so diffs colour like code
//! blocks. This is the only module that uses the kit's diff API.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::diff::{
    Diff, DiffChangeIndicator, DiffFile, DiffHunkSeparator, DiffInlineUnit, DiffMode, DiffState,
};
use gpui_kit::component::highlighter::HighlightTheme;
use gpui_kit::component::scroll::Scrollbar;
use gpui_kit::component::{StyledExt as _, Theme, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::code::language_for_path;
use super::kit;
use super::session_pane::SessionPane;
use super::session_view::workspace_relative;
use crate::highlight::highlight_code;
use crate::session::patch::TurnPatch;
use crate::session::result_view::ResultView;
use crate::store::DiffLayout;
use crate::theme::Palette;

/// The rem the viewer is laid out with, whatever the interface size is. The
/// kit sizes its code from the window's rem (`rem * mono_font_size / 16`), so
/// at the default rem of 16 the code is exactly the Code size, as in every
/// other tool card; at another interface size the diff would grow or shrink
/// with it. Code follows the code size only (see Typography in
/// `knowledge/ui.md`), so the viewer, and the arithmetic that fits a card to
/// it, use this rem.
pub(super) const DIFF_REM: f32 = 16.;

/// `child` laid out, prepared and painted with the rem [`DIFF_REM`].
pub(super) struct PinRem {
    child: AnyElement,
}

impl PinRem {
    pub(super) fn new(child: impl IntoElement) -> Self {
        Self {
            child: child.into_any_element(),
        }
    }
}

impl Element for PinRem {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let layout = window.with_rem_size(Some(px(DIFF_REM)), |window| {
            self.child.request_layout(window, cx)
        });
        (layout, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_rem_size(Some(px(DIFF_REM)), |window| self.child.prepaint(window, cx));
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_rem_size(Some(px(DIFF_REM)), |window| self.child.paint(window, cx));
    }
}

/// A file with more changed lines than this is shown without syntax colours.
pub(super) const MAX_HIGHLIGHT_LINES: usize = 5000;
/// Longest line, in bytes, given syntax colours or word emphasis.
pub(super) const MAX_LINE_LEN: usize = 1000;
/// Unchanged lines shown around a change of whole-file text.
pub(super) const CONTEXT_LINES: usize = 3;
/// Shortest run of unchanged lines folded into one row; a shorter run is
/// shown. Set on the state, and used by [`section_rows`] to fit edit cards.
pub(super) const MIN_COLLAPSED_LINES: usize = 2;
/// The language that has no grammar: its lines get no colours.
const PLAIN: &str = "text";

/// The rows the viewer lays out for one of its files, as first shown: no
/// fold opened, not collapsed. An edit card is as tall as these rows, up to
/// its maximum height.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct SectionRows {
    /// Hunk separators and fold rows, each 1.5 rem tall in the kit.
    pub(super) bars: usize,
    /// Code rows in the unified layout: a changed line pair takes a row per
    /// side.
    pub(super) unified: usize,
    /// Code rows in the split layout: one per line pair.
    pub(super) split: usize,
    /// No line rows: the kit shows a notice instead (an empty change).
    pub(super) notice: bool,
}

/// One row of the kit's side-by-side alignment.
struct Pair {
    changed: bool,
    original: Option<String>,
    modified: Option<String>,
}

/// The text of one row of a file as the viewer lays it out, tabs expanded:
/// one per line pair. A changed pair is a row per side in the unified
/// layout, and one row of two columns in the split layout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WrapRow {
    pub(super) changed: bool,
    pub(super) original: Option<SharedString>,
    pub(super) modified: Option<SharedString>,
}

/// Files whose patch text is longer than this keep no row texts: wrapping
/// their lines is not measured, so a wrapped card takes its whole block.
const WRAP_TEXT_LIMIT: usize = 200_000;

/// The rows the kit lays out for the single-file patch `text`, following its
/// projection (gpui-component 0.12 `diff/parser.rs` pairing, `diff/state.rs`
/// `visible_pairs` and `project_file`): within each hunk, a run of removed
/// and added lines pairs up by position; unchanged lines further than
/// [`CONTEXT_LINES`] from a change fold into one row per run, unless the run
/// is shorter than [`MIN_COLLAPSED_LINES`]. With `fold` off (a viewer of
/// snippets only, see [`Parsed::fold`]) nothing folds.
#[cfg(test)]
pub(super) fn section_rows(text: &str, fold: bool) -> SectionRows {
    section_layout(text, fold, false).0
}

/// [`section_rows`], and with `keep` the text of every row shown.
pub(super) fn section_layout(text: &str, fold: bool, keep: bool) -> (SectionRows, Vec<WrapRow>) {
    fn flush(pairs: &mut Vec<Pair>, del: &mut Vec<String>, add: &mut Vec<String>) {
        let (mut del, mut add) = (
            std::mem::take(del).into_iter(),
            std::mem::take(add).into_iter(),
        );
        loop {
            let (original, modified) = (del.next(), add.next());
            if original.is_none() && modified.is_none() {
                break;
            }
            pairs.push(Pair {
                changed: true,
                original,
                modified,
            });
        }
    }
    fn count(
        pairs: &[Pair],
        fold: bool,
        keep: bool,
        rows: &mut SectionRows,
        texts: &mut Vec<WrapRow>,
    ) {
        let n = pairs.len();
        let mut visible = vec![!fold; n];
        let mut i = 0;
        while i < n {
            if !pairs[i].changed {
                i += 1;
                continue;
            }
            let start = i;
            while i < n && pairs[i].changed {
                i += 1;
            }
            let end = (i + CONTEXT_LINES).min(n);
            visible[start.saturating_sub(CONTEXT_LINES)..end].fill(true);
        }
        i = 0;
        while i < n {
            if visible[i] {
                i += 1;
                continue;
            }
            let start = i;
            while i < n && !visible[i] {
                i += 1;
            }
            if i - start < MIN_COLLAPSED_LINES {
                visible[start..i].fill(true);
            }
        }
        i = 0;
        while i < n {
            if !visible[i] {
                while i < n && !visible[i] {
                    i += 1;
                }
                rows.bars += 1;
                continue;
            }
            let pair = &pairs[i];
            rows.split += 1;
            rows.unified += if pair.changed {
                usize::from(pair.original.is_some()) + usize::from(pair.modified.is_some())
            } else {
                1
            };
            if keep {
                let text = |t: &Option<String>| t.as_deref().map(|t| expand_tabs(t).into());
                texts.push(WrapRow {
                    changed: pair.changed,
                    original: text(&pair.original),
                    modified: text(&pair.modified),
                });
            }
            i += 1;
        }
    }

    let mut rows = SectionRows::default();
    let mut texts = Vec::new();
    let mut hunk: Option<Vec<Pair>> = None;
    let (mut del, mut add): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    // The text of a line without its `+`, `-` or space.
    let body = |line: &str| line.get(1..).unwrap_or_default().to_owned();
    for line in text.lines() {
        if line.starts_with("@@") {
            if let Some(mut pairs) = hunk.take() {
                flush(&mut pairs, &mut del, &mut add);
                count(&pairs, fold, keep, &mut rows, &mut texts);
            }
            hunk = Some(Vec::new());
            rows.bars += 1;
            continue;
        }
        // File headers come before the first hunk.
        let Some(pairs) = hunk.as_mut() else {
            continue;
        };
        match line.as_bytes().first() {
            Some(b'+') => add.push(if keep { body(line) } else { String::new() }),
            Some(b'-') => del.push(if keep { body(line) } else { String::new() }),
            // "\ No newline at end of file"
            Some(b'\\') => {}
            // A context line, also one whose space an editor stripped.
            _ => {
                flush(pairs, &mut del, &mut add);
                let text = if keep { body(line) } else { String::new() };
                pairs.push(Pair {
                    changed: false,
                    original: Some(text.clone()),
                    modified: Some(text),
                });
            }
        }
    }
    if let Some(mut pairs) = hunk.take() {
        flush(&mut pairs, &mut del, &mut add);
        count(&pairs, fold, keep, &mut rows, &mut texts);
    }
    rows.notice = rows.unified == 0;
    (rows, texts)
}

/// What a file header shows, by the section's key.
#[derive(Clone)]
struct HeaderInfo {
    path: String,
    label: Option<(usize, usize)>,
    added: usize,
    removed: usize,
}

/// The file at the top of the viewer, as of the last frame (design D2).
///
/// The kit exposes no scroll position, so this is read from the drawing:
/// in a frame the viewer draws the pinned header (the file whose lines meet
/// the viewport top) before the rows, and the rows from the top down, so the
/// first header drawn after [`DiffView::element`] is the file at the top.
#[derive(Default)]
struct TopFile {
    /// Bumped by every [`DiffView::element`].
    frame: u64,
    /// The frame `path` was recorded in.
    seen: u64,
    path: Option<SharedString>,
}

/// A patch's files in a retained viewer state. Cheap to clone: the state is
/// shared.
#[derive(Clone)]
pub(super) struct DiffView {
    pub(super) state: Entity<DiffState>,
    /// What the files were built from: the `uid` of each tool call (never
    /// reused, unlike an address). The files are rebuilt only when it
    /// changes.
    pub(super) signature: Vec<u64>,
    headers: Rc<HashMap<SharedString, HeaderInfo>>,
    /// The theme the installed highlighter resolves colours against.
    theme: Arc<HighlightTheme>,
    /// How many times the colours were set again for a new theme.
    pub(super) recolours: usize,
    /// Files (sections, for the viewer), added and removed lines of the patch.
    pub(super) files: usize,
    /// Sections the viewer shows as files.
    pub(super) sections: usize,
    pub(super) added: usize,
    pub(super) removed: usize,
    /// Keys of the files shown without syntax colours: over the limit.
    pub(super) plain: Vec<SharedString>,
    /// The rows each file lays out, by key: an edit card is fitted to them.
    rows: Rc<HashMap<SharedString, SectionRows>>,
    /// The text of the rows of each file, to count the rows its lines take
    /// when they wrap. A file without an entry is too large to measure.
    texts: Rc<HashMap<SharedString, Vec<WrapRow>>>,
    /// The code rows each file takes with its lines wrapped, as last
    /// measured for [`WrapKey`].
    wrapped: Rc<RefCell<Option<WrappedRows>>>,
    /// The lines whose width decides whether an edit card scrolls sideways.
    wide: Rc<WideLines>,
    /// The edit card's width as last laid out; zero before.
    card_width: Rc<Cell<Pixels>>,
    /// The file at the top, scrolled back to when the files are replaced.
    top: Rc<RefCell<TopFile>>,
}

/// Lines shaped to find the widest, as the kit does.
const WIDE_CANDIDATES: usize = 8;

/// What the kit's content width follows (gpui-component 0.12 `diff/mod.rs`
/// `measure_code_width`): the lines widest in display cells, tabs expanded to
/// 4-column stops, and the digits of the largest line number. The shaped
/// width is kept per code font.
#[derive(Default)]
struct WideLines {
    lines: Vec<SharedString>,
    digits: usize,
    /// The widest shaped line, for the code font it was shaped in.
    shaped: RefCell<Option<(FontKey, Pixels)>>,
}

/// A code font: the rem and font size (as bits) and the family.
type FontKey = (u32, u32, SharedString);

/// What the wrapped rows of a card depend on: the width the text wraps at and
/// the code font (as bits and family), and the layout.
type WrapKey = (u32, u32, SharedString, bool);

/// The code rows each file takes wrapped, by file, as measured for a key.
type WrappedRows = (WrapKey, HashMap<SharedString, usize>);

/// The rows `row` takes, `lines` giving the lines of one text.
fn row_count(row: &WrapRow, split: bool, lines: impl Fn(&str) -> usize) -> usize {
    let side = |t: &Option<SharedString>| t.as_deref().map_or(0, &lines);
    if !row.changed {
        // An unchanged line is one text on both sides.
        return side(&row.modified).max(1);
    }
    if split {
        side(&row.original).max(side(&row.modified)).max(1)
    } else {
        side(&row.original) + side(&row.modified)
    }
}

/// The lines `text` takes when it wraps at `width`, in the code font.
fn wrapped_lines(
    text: &str,
    font: &Font,
    font_size: Pixels,
    width: Pixels,
    window: &Window,
) -> usize {
    if text.is_empty() {
        return 1;
    }
    let run = TextRun {
        len: text.len(),
        font: font.clone(),
        color: Hsla::default(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window
        .text_system()
        .shape_text(text.to_owned().into(), font_size, &[run], Some(width), None)
        .map_or(1, |lines| {
            lines
                .iter()
                .map(|line| line.wrap_boundaries().len() + 1)
                .sum()
        })
}

impl WideLines {
    fn of(files: &[DiffFile]) -> Self {
        let mut lines: Vec<(usize, String)> = Vec::with_capacity(WIDE_CANDIDATES + 1);
        let mut largest = 1;
        for file in files {
            for (position, text) in file.source_lines() {
                largest = largest.max(position.line());
                let display = expand_tabs(text);
                let cells = display.chars().count();
                if lines.len() == WIDE_CANDIDATES && lines.last().is_some_and(|(w, _)| *w >= cells)
                {
                    continue;
                }
                let ix = lines.partition_point(|(w, _)| *w >= cells);
                lines.insert(ix, (cells, display));
                lines.truncate(WIDE_CANDIDATES);
            }
        }
        Self {
            lines: lines.into_iter().map(|(_, l)| l.into()).collect(),
            digits: largest.to_string().len(),
            shaped: RefCell::default(),
        }
    }

    /// The widest line, shaped in the code font.
    fn width(
        &self,
        rem: Pixels,
        font_size: Pixels,
        family: &SharedString,
        window: &Window,
    ) -> Pixels {
        let key = (
            f32::from(rem).to_bits(),
            f32::from(font_size).to_bits(),
            family.clone(),
        );
        if let Some((k, w)) = &*self.shaped.borrow()
            && *k == key
        {
            return *w;
        }
        let font = Font {
            family: family.clone(),
            ..Default::default()
        };
        let width = self
            .lines
            .iter()
            .map(|text| {
                let run = TextRun {
                    len: text.len(),
                    font: font.clone(),
                    color: Hsla::default(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                window
                    .text_system()
                    .shape_line(text.clone(), font_size, &[run], None)
                    .width()
            })
            .fold(px(0.), Pixels::max);
        *self.shaped.borrow_mut() = Some((key, width));
        width
    }
}

/// `text` with tabs expanded to 4-column stops, as the kit displays it.
fn expand_tabs(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut column = 0;
    for ch in text.chars() {
        if ch == '\t' {
            let spaces = 4 - column % 4;
            out.extend(std::iter::repeat_n(' ', spaces));
            column += spaces;
        } else {
            out.push(ch);
            column += 1;
        }
    }
    out
}

pub(super) fn mode_of(layout: DiffLayout) -> DiffMode {
    match layout {
        DiffLayout::Unified => DiffMode::Unified,
        DiffLayout::Split => DiffMode::Split,
    }
}

pub(super) fn highlighter(
    theme: Arc<HighlightTheme>,
) -> impl Fn(&str, &str) -> Vec<(std::ops::Range<usize>, HighlightStyle)> + Send + Sync + 'static {
    move |language, code| highlight_code(language, code, theme.as_ref())
}

/// The files of `patch`, parsed one section at a time so a section the viewer
/// cannot read costs only that section. Also the headers, which show paths
/// relative to the workspace `cwd`, and the keys of the files too large to
/// colour.
fn parse(patch: &TurnPatch, cwd: &str) -> Parsed {
    // The kit folds unchanged runs for the whole viewer, not per file. A
    // viewer of edit snippets only shows every line of them, as an edit's
    // text is all there is to see; with any whole-file text it folds, and a
    // click on a fold row shows the lines.
    let fold = patch
        .files
        .iter()
        .any(|f| f.sections.iter().any(|s| !s.snippet));
    let mut files = Vec::new();
    let mut headers = HashMap::new();
    let mut plain = Vec::new();
    let mut rows = HashMap::new();
    let mut texts = HashMap::new();
    for file in &patch.files {
        let language = if file.added + file.removed > MAX_HIGHLIGHT_LINES {
            None
        } else {
            language_for_path(&file.path)
        };
        for section in &file.sections {
            let parsed = match DiffFile::parse(&section.text) {
                Ok(parsed) => parsed,
                Err(err) => {
                    tracing::warn!(
                        %err,
                        path = %file.path,
                        section = %section.key,
                        "diff section did not parse"
                    );
                    continue;
                }
            };
            for diff in parsed {
                // The viewer names a file by the path in its patch headers:
                // the section key for patches the app builds, the printed
                // path for a patch a tool printed (`patch::from_unified`).
                // Metadata is looked up by that name (`card_height`,
                // `render_header`), so it is stored by it too.
                let key: SharedString = diff.path().clone();
                if language.is_none() {
                    plain.push(key.clone());
                }
                let keep = section.text.len() <= WRAP_TEXT_LIMIT;
                let (section_rows, section_texts) = section_layout(&section.text, fold, keep);
                rows.insert(key.clone(), section_rows);
                if keep {
                    texts.insert(key.clone(), section_texts);
                }
                headers.insert(
                    key,
                    HeaderInfo {
                        path: workspace_relative(&file.path, cwd),
                        label: section.label,
                        added: section.added,
                        removed: section.removed,
                    },
                );
                files.push(diff.with_language(language.clone().unwrap_or_else(|| PLAIN.into())));
            }
        }
    }
    Parsed {
        files,
        headers,
        plain,
        rows,
        texts,
        fold,
    }
}

/// The viewer files of a patch and what the app keeps about each.
struct Parsed {
    /// Whether the viewer folds unchanged runs: some section is whole-file
    /// text.
    fold: bool,
    files: Vec<DiffFile>,
    headers: HashMap<SharedString, HeaderInfo>,
    plain: Vec<SharedString>,
    rows: HashMap<SharedString, SectionRows>,
    /// The text of the rows of each file (see [`WRAP_TEXT_LIMIT`]).
    texts: HashMap<SharedString, Vec<WrapRow>>,
}

impl DiffView {
    /// A viewer of `patch`, in `layout`; headers show paths relative to the
    /// workspace `cwd`.
    pub(super) fn new(
        patch: &TurnPatch,
        signature: Vec<u64>,
        layout: DiffLayout,
        cwd: &str,
        cx: &mut App,
    ) -> Self {
        let Parsed {
            files,
            headers,
            plain,
            rows,
            texts,
            fold,
        } = parse(patch, cwd);
        let headers_len = files.len();
        let wide = WideLines::of(&files);
        let theme = Theme::global(cx).highlight_theme.clone();
        let state = cx.new(|cx| {
            DiffState::new(files, cx)
                .with_mode(mode_of(layout))
                .with_context_lines(fold.then_some(CONTEXT_LINES))
                .with_min_collapsed_lines(MIN_COLLAPSED_LINES)
                // Bounded per line by `MAX_LINE_LEN` (design D5); the kit has
                // no per-file switch, and turning it off for the viewer would
                // drop the emphasis of every small file next to a large one.
                .with_inline_unit(Some(DiffInlineUnit::Word))
                .with_inline_max_line_length(MAX_LINE_LEN)
                .with_syntax_max_line_length(MAX_LINE_LEN)
                .with_syntax_highlighter(highlighter(theme.clone()))
        });
        Self {
            state,
            signature,
            headers: Rc::new(headers),
            theme,
            recolours: 0,
            files: patch.files.len(),
            sections: headers_len,
            added: patch.added(),
            removed: patch.removed(),
            plain,
            rows: Rc::new(rows),
            texts: Rc::new(texts),
            wrapped: Rc::default(),
            wide: Rc::new(wide),
            card_width: Rc::default(),
            top: Rc::default(),
        }
    }

    /// Records the edit card's width as laid out, and has `pane` render
    /// again when it changed: whether the lines scroll sideways, and so the
    /// card's height, follow it.
    pub(super) fn width_probe(&self, pane: WeakEntity<SessionPane>) -> impl IntoElement {
        let width = self.card_width.clone();
        canvas(
            move |bounds, _, cx| {
                if width.replace(bounds.size.width) != bounds.size.width {
                    pane.update(cx, |_, cx| cx.notify()).ok();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full()
    }

    /// Whether the kit shows its horizontal scrollbar over the card: the
    /// widest line with its gutters is wider than the card was laid out
    /// (gpui-component 0.12 `diff/mod.rs` `code_width`; the split columns
    /// share the width equally).
    fn scrolls_sideways(&self, rem: Pixels, split: bool, window: &Window, cx: &App) -> bool {
        let card = self.card_width.get();
        if card <= px(0.) {
            return false;
        }
        let theme = Theme::global(cx);
        let font_size = rem * (f32::from(theme.mono_font_size) / 16.);
        let text = self
            .wide
            .width(rem, font_size, &theme.mono_font_family, window);
        let gutter = font_size * 0.7 * self.wide.digits as f32 + rem;
        let content = if split {
            (text + gutter + rem * 2.) * 2.
        } else {
            text + gutter * 2. + rem * 2.
        };
        content > card
    }

    /// Whether the viewer shows file headers: a card's tool row names a
    /// single file already.
    fn headers_visible(&self, card: bool) -> bool {
        !card || self.sections > 1
    }

    /// Height of this viewer in an edit card, with every file as first laid
    /// out, so a short diff leaves no empty space under it. Sized as the kit
    /// sizes its rows (gpui-component 0.12 `diff/mod.rs`): a code row is 1.6
    /// times the code font of `rem * mono_font_size / 16`, hunk and fold rows
    /// are 1.5 rem (`h_6`), a header is its extra-small button (1.25 rem),
    /// `py_1` and two borders. Each row is laid out in whole device pixels
    /// of the window's scale factor. A collapsed file counts its header
    /// only; lines a reader reveals from a fold scroll inside this height.
    /// When the lines scroll sideways, the kit's horizontal scrollbar lies
    /// over the bottom of the viewer: the height leaves room for it.
    pub(super) fn card_height(&self, wrap: bool, window: &Window, cx: &App) -> Pixels {
        let (rem, scale) = (px(DIFF_REM), window.scale_factor());
        let device = |h: Pixels| px((f32::from(h) * scale).round() / scale);
        let mono = Theme::global(cx).mono_font_size;
        let row = device(rem * (f32::from(mono) / 16.) * 1.6);
        let bar = device(rem * 1.5);
        let header = device(rem * 1.75) + px(2.);
        let notice = device(rem * 2.5);
        let headers = self.headers_visible(true);
        let state = self.state.read(cx);
        let split = state.mode() == DiffMode::Split;
        let mut height = px(0.);
        for file in state.files() {
            if headers {
                height += header;
            }
            if state.is_file_collapsed(file.path()) {
                continue;
            }
            let rows = self.rows.get(file.path()).copied().unwrap_or_default();
            if rows.notice {
                height += notice;
                continue;
            }
            let code = if !wrap {
                if split { rows.split } else { rows.unified }
            } else if let Some(code) = self.wrapped_rows(file.path(), split, window, cx) {
                code
            } else {
                // Lines this file wraps were not measured: take it all, up
                // to the block the card is capped at.
                return px(1.0e6);
            };
            height += bar * rows.bars as f32 + row * code as f32;
        }
        // Wrapped lines have no sideways scrollbar.
        if !wrap && self.scrolls_sideways(rem, split, window, cx) {
            height += Scrollbar::width();
        }
        height
    }

    /// The code rows `path` takes with its lines wrapped to the card's width:
    /// a row is as many as its text has lines, and in the split layout a pair
    /// is as many as its taller side. `None` while the card has no width yet
    /// and for a file whose rows were not kept.
    fn wrapped_rows(
        &self,
        path: &SharedString,
        split: bool,
        window: &Window,
        cx: &App,
    ) -> Option<usize> {
        let card = self.card_width.get();
        let texts = self.texts.get(path)?;
        let theme = Theme::global(cx);
        let (rem, font_size) = (
            px(DIFF_REM),
            px(DIFF_REM) * (f32::from(theme.mono_font_size) / 16.),
        );
        // The kit's own widths (`diff/mod.rs` `code_width`): a gutter per
        // side and `2 rem` of padding, in each column for split.
        let gutter = font_size * 0.7 * self.wide.digits as f32 + rem;
        let text = if split {
            card / 2. - gutter - rem * 2.
        } else {
            card - gutter * 2. - rem * 2.
        };
        if card <= px(0.) || text <= px(1.) {
            // No layout yet: a row each, until the card is measured.
            return Some(texts.iter().map(|r| row_count(r, split, |_| 1)).sum());
        }
        let key: WrapKey = (
            f32::from(text).to_bits(),
            f32::from(font_size).to_bits(),
            theme.mono_font_family.clone(),
            split,
        );
        let mut cache = self.wrapped.borrow_mut();
        if cache.as_ref().is_none_or(|(k, _)| *k != key) {
            *cache = Some((key, HashMap::new()));
        }
        let (_, files) = cache.as_mut()?;
        if let Some(rows) = files.get(path) {
            return Some(*rows);
        }
        let font = Font {
            family: theme.mono_font_family.clone(),
            ..Default::default()
        };
        let rows = texts
            .iter()
            .map(|r| {
                row_count(r, split, |t| {
                    wrapped_lines(t, &font, font_size, text, window)
                })
            })
            .sum();
        files.insert(path.clone(), rows);
        Some(rows)
    }

    /// The file at the top of the viewer as of the last frame, by key.
    #[cfg(test)]
    pub(super) fn top_file(&self) -> Option<SharedString> {
        self.top.borrow().path.clone()
    }

    /// Show a changed `patch`: new files, back at the file that was at the
    /// top (its header, not the exact line; design D2). Folds of files still
    /// present stay; context expansion and selection reset.
    pub(super) fn set_patch(
        &mut self,
        patch: &TurnPatch,
        signature: Vec<u64>,
        cwd: &str,
        cx: &mut App,
    ) {
        let Parsed {
            files,
            headers,
            plain,
            rows,
            texts,
            fold,
        } = parse(patch, cwd);
        self.sections = files.len();
        self.rows = Rc::new(rows);
        self.texts = Rc::new(texts);
        self.wrapped = Rc::default();
        self.wide = Rc::new(WideLines::of(&files));
        // `set_files` resets the viewport; a file no longer present is not
        // scrolled to.
        let top = self.top.borrow().path.clone();
        self.state.update(cx, |state, cx| {
            state.set_context_lines(fold.then_some(CONTEXT_LINES), cx);
            state.set_files(files, cx);
            if let Some(top) = top {
                state.scroll_to_file(&top, cx);
            }
        });
        self.signature = signature;
        self.headers = Rc::new(headers);
        self.files = patch.files.len();
        self.added = patch.added();
        self.removed = patch.removed();
        self.plain = plain;
    }

    /// Follow the app's layout and theme: colours are set again when the
    /// theme's highlight palette changed.
    /// Returns whether the colours were set again.
    pub(super) fn sync(&mut self, layout: DiffLayout, cx: &mut App) -> bool {
        let mode = mode_of(layout);
        let theme = Theme::global(cx).highlight_theme.clone();
        let recolour = !Arc::ptr_eq(&theme, &self.theme);
        if recolour {
            self.theme = theme.clone();
            self.recolours += 1;
        }
        self.state.update(cx, |state, cx| {
            if state.mode() != mode {
                state.set_mode(mode, cx);
            }
            if recolour {
                state.set_syntax_highlighter(highlighter(theme), cx);
            }
        });
        recolour
    }

    /// Whether any file is folded to its header.
    pub(super) fn any_collapsed(&self, cx: &App) -> bool {
        let state = self.state.read(cx);
        state
            .files()
            .iter()
            .any(|f| state.is_file_collapsed(f.path()))
    }

    pub(super) fn set_all_collapsed(&self, collapsed: bool, cx: &mut App) {
        self.state
            .update(cx, |state, cx| state.set_all_files_collapsed(collapsed, cx));
    }

    /// The viewer element. `card`: inside an attached tool card, which paints
    /// the fill (design D7), so the viewer paints none and has no frame, and
    /// its headers scroll with the lines instead of pinning over them.
    ///
    /// `wrap`: long lines wrap to the viewer's width (the kit's soft wrap)
    /// instead of scrolling sideways.
    pub(super) fn element(
        &self,
        p: &Palette,
        mono: SharedString,
        mono_size: Pixels,
        card: bool,
        wrap: bool,
    ) -> Diff {
        let headers = self.headers.clone();
        let (p, state) = (*p, self.state.clone());
        let top = self.top.clone();
        top.borrow_mut().frame += 1;
        let diff = Diff::new(&self.state);
        #[cfg(test)]
        let diff = probe::rows(diff, &self.state);
        diff
            // A card's tool row names a single file already.
            .header_visible(self.headers_visible(card))
            .soft_wrap(wrap)
            .hunk_separator(DiffHunkSeparator::Metadata)
            .change_indicator(DiffChangeIndicator::Bars)
            .sticky_header(!card)
            .border_0()
            .when(card, |d| d.bg(gpui_kit::transparent_black()))
            .render_header(move |file, _, _| {
                {
                    let mut top = top.borrow_mut();
                    if top.seen != top.frame {
                        top.seen = top.frame;
                        top.path = Some(file.path().clone());
                    }
                }
                let info = headers
                    .get(file.path())
                    .cloned()
                    .unwrap_or_else(|| HeaderInfo {
                        path: file.path().to_string(),
                        label: None,
                        added: file.additions(),
                        removed: file.deletions(),
                    });
                let selector = format!("diff-header-{}", info.path);
                // The whole header folds the file, not only its chevron.
                let (state, key) = (state.clone(), file.path().to_string());
                h_flex()
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector)
                    .cursor_pointer()
                    .on_click(move |_, _, cx| {
                        state.update(cx, |state, cx| {
                            let folded = state.is_file_collapsed(&key);
                            state.set_file_collapsed(&key, !folded, cx);
                        })
                    })
                    .flex_1()
                    .min_w_0()
                    .gap(px(7.2))
                    .text_color(p.dim)
                    .child(kit::icon(IconName::FileCode, 15., p.dim))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(mono.clone())
                            .text_size(mono_size)
                            .text_color(p.text)
                            .child(info.path.clone()),
                    )
                    .when_some(info.label, |el, (i, n)| {
                        el.child(
                            div()
                                .flex_none()
                                .font_family(mono.clone())
                                .text_size(mono_size)
                                .child(format!("Change {i} of {n}")),
                        )
                    })
                    .child(
                        h_flex()
                            .flex_none()
                            .gap_1p5()
                            .font_family(mono.clone())
                            .text_size(mono_size)
                            .font_semibold()
                            .child(
                                div()
                                    .text_color(p.success)
                                    .child(format!("+{}", info.added)),
                            )
                            .child(
                                div()
                                    .text_color(p.danger)
                                    .child(format!("-{}", info.removed)),
                            ),
                    )
            })
    }
}

impl SessionPane {
    /// Keep a viewer for every expanded edit card of the open session, and
    /// drop the others (design D2). Built from the card's own call, so a card
    /// shows what that edit changed; rebuilt only when the call changes.
    pub(super) fn sync_diff_cards(&mut self, cx: &mut Context<Self>) {
        let (session_key, cwd) = self
            .view(cx)
            .map(|v| (format!("{}/{}", v.agent_id, v.session_id), v.cwd.clone()))
            .unwrap_or_default();
        if self.items.diff_cards_session != session_key {
            self.items.diff_cards_session = session_key;
            self.items.diff_cards.clear();
        }
        let layout = if self.density.is_compact() {
            DiffLayout::Unified
        } else {
            self.diff_layout(cx)
        };
        let calls = match (&self.session, self.items.expanded.is_empty()) {
            (Some(session), false) => session.read(cx).view.calls_with_diffs(&self.items.expanded),
            _ => Vec::new(),
        };
        self.items
            .diff_cards
            .retain(|id, _| calls.iter().any(|c| &c.id == id));
        for call in calls {
            let signature = vec![call.uid];
            let fresh = self
                .items
                .diff_cards
                .get(&call.id)
                .is_none_or(|v| v.signature != signature);
            if fresh {
                // An edit builds its patch from the call; a tool that printed
                // a patch (`git diff`) has it prepared in its result view.
                let patch = match call.view() {
                    ResultView::Patch(patch) if call.diffs.is_empty() => patch.clone(),
                    _ => TurnPatch::build(&cwd, [&*call]),
                };
                match self.items.diff_cards.get_mut(&call.id) {
                    Some(v) => v.set_patch(&patch, signature, &cwd, cx),
                    None => {
                        let view = DiffView::new(&patch, signature, layout, &cwd, cx);
                        self.items.diff_cards.insert(call.id.clone(), view);
                    }
                }
            }
            if let Some(v) = self.items.diff_cards.get_mut(&call.id) {
                v.sync(layout, cx);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse;
    use crate::session::patch::TurnPatch;
    use crate::session::{Diff, ToolCall};

    // desktop-diff-view / Turn that changed two files (headers name
    // workspace-relative paths)
    #[test]
    fn headers_show_workspace_relative_paths() {
        let whole = |path: &str, old: Option<&str>, new: &str| Diff {
            path: path.into(),
            old: old.map(str::to_owned),
            new: new.into(),
            old_start: None,
            new_start: None,
            snippet: false,
        };
        let mut call = ToolCall::default();
        call.diffs = vec![
            whole("/w/src/a.rs", Some("a\n"), "b\n"),
            whole("/elsewhere/b.rs", None, "c\n"),
        ];
        let patch = TurnPatch::build("/w", [&call]);
        let super::Parsed {
            files,
            headers,
            plain,
            ..
        } = parse(&patch, "/w");
        assert_eq!(files.len(), 2);
        assert!(plain.is_empty());
        let key = |ix: usize| patch.files[ix].sections[0].key.as_str();
        assert_eq!(headers[key(0)].path, "src/a.rs");
        // Outside the workspace: unchanged.
        assert_eq!(headers[key(1)].path, "/elsewhere/b.rs");
    }

    // A patch a tool printed keeps its own headers, so the viewer names the
    // file by the printed path: its rows and header are found by that name,
    // and an expanded card has room for its changed rows.
    #[test]
    fn rows_of_a_printed_patch_are_found() {
        let text = "diff --git a/src/a.rs b/src/a.rs\n\
                    --- a/src/a.rs\n\
                    +++ b/src/a.rs\n\
                    @@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n";
        let patch = crate::session::patch::from_unified(text).expect("a patch");
        let super::Parsed {
            files,
            headers,
            rows,
            ..
        } = parse(&patch, "");
        assert_eq!(files.len(), 1);
        let name = files[0].path();
        assert_eq!(name.as_ref(), "src/a.rs");
        assert_eq!(headers[name].path, "src/a.rs");
        let rows = rows.get(name).expect("rows by the viewer's name");
        assert_eq!((rows.bars, rows.unified, rows.split), (1, 4, 3));
    }

    // A viewer folds only when it shows whole-file text: the kit's context
    // limit is for the whole viewer, and a snippet shows every line.
    #[test]
    fn only_a_viewer_with_whole_file_text_folds() {
        let diff = |snippet: bool| Diff {
            path: "a.rs".into(),
            old: Some("a\nb\n".into()),
            new: "a\nc\n".into(),
            old_start: None,
            new_start: None,
            snippet,
        };
        let parsed = |snippet: bool| {
            let mut call = ToolCall::default();
            call.diffs = vec![diff(snippet)];
            parse(&TurnPatch::build("", [&call]), "").fold
        };
        assert!(!parsed(true));
        assert!(parsed(false));
    }

    /// The patch of one whole-file change of `path`, as the cards build it.
    fn patch_text(old: Option<&str>, new: &str) -> String {
        let mut call = ToolCall::default();
        call.diffs = vec![Diff {
            path: "a.rs".into(),
            old: old.map(str::to_owned),
            new: new.into(),
            old_start: None,
            new_start: None,
            snippet: false,
        }];
        let patch = TurnPatch::build("", [&call]);
        patch.files[0].sections[0].text.clone()
    }

    fn numbered(lines: std::ops::Range<usize>) -> String {
        lines.map(|n| format!("line {n}\n")).collect()
    }

    // An edit card is as tall as the rows the kit lays out: one hunk row, and
    // a changed line takes a row per side in unified, one in split.
    #[test]
    fn rows_of_a_one_line_change() {
        let rows = super::section_rows(&patch_text(Some("a\nb\nc\n"), "a\nB\nc\n"), true);
        assert_eq!(
            rows,
            super::SectionRows {
                bars: 1,
                unified: 4,
                split: 3,
                notice: false,
            }
        );
    }

    // The text of every row shown is kept, to count what wrapping adds.
    #[test]
    fn row_texts_follow_the_rows() {
        let patch = patch_text(Some("a\nb\n\tc\n"), "a\nB\n\tc\n");
        let (rows, texts) = super::section_layout(&patch, true, true);
        assert_eq!(texts.len(), rows.split);
        let row = |changed, original: Option<&str>, modified: Option<&str>| super::WrapRow {
            changed,
            original: original.map(Into::into),
            modified: modified.map(Into::into),
        };
        assert_eq!(
            texts,
            vec![
                row(false, Some("a"), Some("a")),
                row(true, Some("b"), Some("B")),
                // Tabs expand to 4-column stops, as the kit lays them out.
                row(false, Some("    c"), Some("    c")),
            ]
        );
        // Nothing is kept unless asked.
        assert!(super::section_layout(&patch, true, false).1.is_empty());
    }

    // A changed pair is a row per side in unified and the taller side in
    // split; an unchanged line is one row.
    #[test]
    fn wrapped_rows_of_a_pair() {
        let row = |changed, original: Option<&str>, modified: Option<&str>| super::WrapRow {
            changed,
            original: original.map(Into::into),
            modified: modified.map(Into::into),
        };
        let by_len = |t: &str| t.len().div_ceil(10).max(1);
        let pair = row(true, Some(&"x".repeat(25)), Some(&"y".repeat(35)));
        assert_eq!(super::row_count(&pair, false, by_len), 3 + 4);
        assert_eq!(super::row_count(&pair, true, by_len), 4);
        let same = row(false, Some(&"z".repeat(25)), Some(&"z".repeat(25)));
        assert_eq!(super::row_count(&same, false, by_len), 3);
        assert_eq!(super::row_count(&same, true, by_len), 3);
        // An added line has nothing on its original side.
        let added = row(true, None, Some(&"y".repeat(35)));
        assert_eq!(super::row_count(&added, false, by_len), 4);
        assert_eq!(super::row_count(&added, true, by_len), 4);
        // A blank line is a row.
        let blank = row(false, Some(""), Some(""));
        assert_eq!(super::row_count(&blank, false, by_len), 1);
    }

    // Unchanged lines beyond the context fold into one row per run.
    #[test]
    fn rows_fold_beyond_the_context() {
        let old = numbered(0..20);
        let new = old.replace("line 9\n", "line nine\n");
        let rows = super::section_rows(&patch_text(Some(&old), &new), true);
        // Lines 6..=12 show (3 around the change); 0..6 and 13..20 fold.
        assert_eq!((rows.bars, rows.unified, rows.split), (3, 8, 7));
        // A viewer of snippets only folds nothing: every line is a row.
        let rows = super::section_rows(&patch_text(Some(&old), &new), false);
        assert_eq!((rows.bars, rows.unified, rows.split), (1, 21, 20));
    }

    // A run shorter than `MIN_COLLAPSED_LINES` shows instead of folding.
    #[test]
    fn rows_show_a_run_too_short_to_fold() {
        let old = numbered(0..8);
        let new = old.replace("line 4\n", "line four\n");
        let rows = super::section_rows(&patch_text(Some(&old), &new), true);
        // Line 0 is one line past the context: shown, not folded.
        assert_eq!((rows.bars, rows.unified, rows.split), (1, 9, 8));
    }

    #[test]
    fn rows_of_a_new_file() {
        let rows = super::section_rows(&patch_text(None, "a\nb\nc\n"), true);
        assert_eq!((rows.bars, rows.unified, rows.split), (1, 3, 3));
    }

    // Removed and added lines pair by position, also when the sides differ.
    #[test]
    fn rows_pair_uneven_sides() {
        let rows = super::section_rows(&patch_text(Some("a\nb\nc\nd\n"), "a\nX\nd\n"), true);
        // a, -b, -c, +X, d: three pairs in the change (b/X, c/-) plus a and d.
        assert_eq!((rows.unified, rows.split), (5, 4));
    }
}

/// Test hook: counts the line rows the viewer lays out.
#[cfg(test)]
pub(super) mod probe {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use gpui_kit::component::diff::{
        Diff, DiffGutterMarker, DiffLinePosition, DiffSide, DiffState,
    };
    use gpui_kit::*;

    thread_local! {
        /// While set, every laid-out row among the first lines of the first
        /// file adds one.
        pub static ROWS: RefCell<Option<Rc<Cell<usize>>>> = const { RefCell::new(None) };
        /// While set to `(path, n)`, the modified lines 1..=n of `path` carry
        /// a row-high marker with the debug selector `diff-line-<n>`; `path` is the section key (`f0` for the first file), so a
        /// test can read where the viewer drew them.
        pub static LINES: RefCell<Option<(String, usize)>> = const { RefCell::new(None) };
    }

    pub(super) fn rows(diff: Diff, state: &Entity<DiffState>) -> Diff {
        let _ = state;
        if let Some((path, lines)) = LINES.with(|l| l.borrow().clone()) {
            let markers: Vec<_> = (1..=lines)
                .map(|n| {
                    DiffGutterMarker::new(
                        ("l", n),
                        DiffLinePosition::new(path.clone(), DiffSide::Modified, n),
                    )
                })
                .collect();
            return diff
                .gutter_markers(markers)
                .render_gutter_marker(|marker, _, _| {
                    let line = marker.position().line();
                    div()
                        .size_full()
                        .debug_selector(move || format!("diff-line-{line}"))
                });
        }
        let Some(rows) = ROWS.with(|r| r.borrow().clone()) else {
            return diff;
        };
        // The state is read by the diff itself; the section key is `f0`.
        let markers: Vec<_> = (1..=300)
            .map(|n| {
                DiffGutterMarker::new(("m", n), DiffLinePosition::new("f0", DiffSide::Modified, n))
            })
            .collect();
        diff.gutter_markers(markers)
            .render_gutter_marker(move |_, _, _| {
                rows.set(rows.get() + 1);
                div()
            })
    }
}
