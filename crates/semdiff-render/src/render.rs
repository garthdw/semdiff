//! Pure rendering of a report to text (optionally ANSI): no I/O.

pub(crate) mod align;
mod highlight;
pub(crate) mod images;
mod paint;
mod records;
mod replace;
mod rows;
pub(crate) mod style;
mod window;

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::{Range, RangeInclusive};

use osc1717e::LineKind;

use crate::render::align::{
    HunkFile, PlacedRow, RowRun, diff_rows, hunk_rows, insert_removed, mark_relined_end,
    moved_lines, moved_rows, order_changed_rows, row_parts, row_position, row_run,
    unchanged_by_git, unemphasise_mostly_changed, unemphasise_one_sided_runs,
    unemphasise_unmatched,
};
use crate::render::images::{Drawing, ImageMode, Picture};
use crate::render::paint::{FileSyntax, RowHighlights};
use crate::render::records::{EntityTag, Tags, kept_blank, starts_with_entity, unit_contains};
use crate::render::replace::{line_end_row, mark_whitespace, only_stretch, word_spans};
use crate::render::rows::{
    Change, Emphasis, Piece, Row, Run, carriage_return, dedent_deep_rows, deep_length, has_word,
    range_lines, shared_prefix_length, span_lines, text_line, whole_line,
};
use crate::render::style::{
    BOLD, ChangedLines, Collapse, Colors, DIM, Icons, Palette, SyntaxMode, Theme,
};
use crate::render::window::{
    HunkBlocks, Inside, changed_inside, enclose_in_blocks, encloses, hunk_scopes, member_labels,
    window,
};
use semdiff_core::file_lines::{FileLines, RelinedEnd, contains_line, text_lines};
use semdiff_core::images::format_of;
use semdiff_core::model::{
    ChangeKind, ChangedTokens, EntityChange, FileStatus, FormattingChange, ImpactSummary, chain,
    module_id,
};
use semdiff_core::report::{FallbackReason, FileChange, FileMode, Report};
use semdiff_lang_api::extract::{Span, is_id_inside};
use semdiff_lang_api::tokens::occurrences;
use semdiff_lang_api::{Comments, Language};
use semdiff_lang_api::{FastMap, FastSet};
use semdiff_staging::StagePlan;
use semdiff_staging::{
    ChangeUnit, LinePair, LineRange, SegmentKind, Side, Sides, TokenRange, UnitKind,
};

#[derive(Debug, Clone)]
pub struct RenderOptions {
    pub color: bool,
    pub theme: Theme,
    pub colors: Colors,
    pub icons: Icons,
    pub collapse: Collapse,
    /// Changed tokens get a background; without it they get the line's colour
    /// and the rest of a line with changed tokens keeps the terminal's.
    pub emphasis: bool,
    /// Syntax-highlight entire new files, entire added entities and context
    /// lines (or all lines with red/green backgrounds) when colour is on.
    pub syntax: SyntaxMode,
    pub changed_lines: ChangedLines,
    /// Columns available for the file header's entity list.
    pub width: usize,
    /// Unchanged lines kept around each change; the rest are elided.
    pub context: usize,
    /// Announce OSC 1717 and state, before each row, which diff line it shows.
    pub osc1717: bool,
    /// The file's header line and its entity list, for a viewer that shows
    /// the path itself. A binary file's header is all it has, so it stays.
    pub file_header: bool,
    /// Consumer badges for the entity headers, by entity id.
    pub impact: HashMap<String, ImpactSummary>,
    /// How an image file is previewed under its header.
    pub images: ImageMode,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            color: false,
            theme: Theme::Dark,
            colors: Colors::default(),
            icons: Icons::Plain,
            collapse: Collapse::default(),
            emphasis: true,
            syntax: SyntaxMode::Added,
            changed_lines: ChangedLines::RemovedFirst,
            width: 120,
            context: 3,
            osc1717: false,
            file_header: true,
            impact: HashMap::new(),
            images: ImageMode::Off,
        }
    }
}

/// A block's rendered rows, and its runs of rows between `⋯` rows.
#[derive(Default)]
struct Block {
    lines: Vec<String>,
    runs: Vec<RowRun>,
    /// How many rows at the start place the entity under its parent.
    placed: usize,
    /// The rows naming children with blocks of their own: (row, child ids).
    members: Vec<(usize, Vec<String>)>,
    /// The indentation its rows of text share, before any is stripped.
    indentation: Option<String>,
    /// The width of its change-unit labels, 0 without a margin.
    margin: usize,
}

/// For each block (by index), its member rows: the blocks that go in a
/// row's place, or `None` to keep the row.
type Nesting = FastMap<usize, Vec<(usize, Option<Vec<usize>>)>>;

/// What every entity block of a file is built from.
#[derive(Clone, Copy)]
struct FileView<'a> {
    file: &'a FileChange,
    tags: Tags<'a>,
    plan: Option<&'a StagePlan>,
    module: &'a str,
    orphans: &'a [LinePair],
    comments: Comments,
    old_lines: &'a [&'a str],
    new_lines: &'a [&'a str],
    language: Option<Language>,
    /// The spans of the changed entities other than the module, old and new.
    holders: &'a [Holders; 2],
    /// Syntax highlights for the file's sides.
    highlights: Option<&'a FileSyntax>,
}

/// An entity's block as the file shows it.
struct ShownBlock<'a> {
    entity: &'a EntityChange,
    header: String,
    /// The breadcrumb and line records its first row keeps when its header is
    /// hidden and its rows are drawn inline in its parent.
    line_records: String,
    rows: Vec<String>,
    /// The new line of its first change.
    first_change: Option<usize>,
    members: Vec<(usize, Vec<String>)>,
    /// The records that give its rows back to it after a child's block: its
    /// stage record (for a row without one of its own) and its breadcrumb.
    resume: (String, String),
    /// The indentation its rows of text share, before any is stripped.
    indentation: Option<String>,
    /// The width of its change-unit labels, 0 without a margin.
    margin: usize,
    /// Whether the header omits the entity's name because the first row has it.
    named_by_first_row: bool,
}

/// `diff_rows`, but with a blank line that git keeps as context. One blank
/// line is like another, so the row diff can pair it with the wrong one,
/// and draw the lines between out of order. Not where a line of code is
/// paired across it, unless its two ends are `drawn_apart` anyway, in two
/// units.
fn rows_with_kept_blanks<'a>(
    lines: &FileLines,
    old: Run<'a, '_>,
    new: Run<'a, '_>,
    emphasis: &Emphasis,
    drawn_apart: &impl Fn(&Row) -> bool,
) -> Vec<Row<'a>> {
    let rows = diff_rows(old, new, emphasis);
    let split = rows.iter().find_map(|row| {
        let (old_line, new_line) = kept_blank(lines, row)?;
        let old_at = old_line.checked_sub(old.number)?;
        let new_at = new_line.checked_sub(new.number)?;
        let text = *new.lines.get(new_at)?;
        let mut crossing = Vec::new();
        for row in &rows {
            if let Row::Context { old, new, .. } | Row::Replaced { old, new, .. } = *row
                && (old < old_line) != (new < new_line)
                && !row.is_blank()
            {
                if !drawn_apart(row) {
                    return None;
                }
                crossing.push((old, new));
            }
        }
        (old_at < old.lines.len()).then(|| {
            let kept = Row::context(text, old_line, new_line);
            (old_at, new_at, kept, crossing)
        })
    });
    let Some((old_at, new_at, kept, crossing)) = split else {
        return rows;
    };
    let (old_spans, new_spans);
    let emphasis = match emphasis {
        Emphasis::Tokens {
            old: old_tokens,
            new: new_tokens,
            moved,
            renamed,
        } if !crossing.is_empty() => {
            old_spans = with_whole_lines(old_tokens, old, crossing.iter().map(|&(old, _)| old));
            new_spans = with_whole_lines(new_tokens, new, crossing.iter().map(|&(_, new)| new));
            &Emphasis::Tokens {
                old: &old_spans,
                new: &new_spans,
                moved: moved.clone(),
                renamed: *renamed,
            }
        }
        _ => emphasis,
    };
    let mut rows = rows_with_kept_blanks(
        lines,
        old.slice(0..old_at),
        new.slice(0..new_at),
        emphasis,
        drawn_apart,
    );
    rows.push(kept);
    rows.extend(rows_with_kept_blanks(
        lines,
        old.slice(old_at + 1..old.lines.len()),
        new.slice(new_at + 1..new.lines.len()),
        emphasis,
        drawn_apart,
    ));
    rows
}

/// The spans with all of `lines` of a run marked: lines cut off from their
/// pair, which are removed or added on their side.
fn with_whole_lines(
    spans: &[Vec<Range<usize>>],
    run: Run,
    lines: impl Iterator<Item = usize>,
) -> Vec<Vec<Range<usize>>> {
    let mut spans = spans.to_vec();
    for offset in lines.filter_map(|line| line.checked_sub(run.number)) {
        if let (Some(text), Some(marked)) =
            (run.lines.get(offset), spans.get_mut(run.index + offset))
        {
            let indentation = text.len() - text.trim_start().len();
            marked.clear();
            marked.push(indentation..text.trim_end().len());
        }
    }
    spans
}

/// What a mode of input has to show, in order.
pub(crate) enum Item<'a> {
    File(&'a FileChange),
    /// Passed through as it is.
    Text(&'a str),
}

pub fn render(report: &Report, options: &RenderOptions) -> String {
    render_items(
        report.files.iter().map(Item::File),
        options,
        report.files.len() > 1,
    )
}

/// `paths`: more than one file is shown, so block headers name theirs.
pub(crate) fn render_items<'a>(
    items: impl IntoIterator<Item = Item<'a>>,
    options: &RenderOptions,
    paths: bool,
) -> String {
    let mut writer = ItemWriter::new(options, paths);
    for item in items {
        writer.push(item);
    }
    writer.finish()
}

/// The output of items rendered one at a time, so that a caller need hold
/// no more than the item it is on. Files are separated by a blank line,
/// unless other text lies between them.
pub(crate) struct ItemWriter<'a> {
    renderer: Renderer<'a>,
    output: String,
    after_file: bool,
}

impl<'a> ItemWriter<'a> {
    /// `paths`: whether block headers name their file, as they do when the
    /// output shows more than one.
    pub(crate) fn new(options: &'a RenderOptions, paths: bool) -> Self {
        let mut output = String::new();
        if options.osc1717 {
            output.push_str(osc1717e::HANDSHAKE);
        }
        Self {
            renderer: Renderer::new(options, paths),
            output,
            after_file: false,
        }
    }

    pub(crate) fn push(&mut self, item: Item) {
        match item {
            Item::File(file) => {
                let lines = self.renderer.file(file);
                self.push_file(lines);
            }
            Item::Text(text) => self.push_text(text),
        }
    }

    pub(crate) fn push_text(&mut self, text: &str) {
        self.output.push_str(text);
        self.after_file = false;
    }

    /// A line outside any file diff, with the bar of a diffstat's in colour.
    pub(crate) fn push_line(&mut self, line: &str) {
        let Some((start, added, removed)) = diffstat_bar(line) else {
            self.push_text(line);
            return;
        };
        self.output.push_str(start);
        let palette = &self.renderer.palette;
        for (tint, bar) in [(&palette.added, added), (&palette.removed, removed)] {
            if !bar.is_empty() {
                let bar = self.renderer.paint(&tint.foreground, bar);
                self.output.push_str(&bar);
            }
        }
        self.push_text("\n");
    }

    /// A file's lines from a `Renderer` with the writer's options, which a
    /// caller can run on other threads.
    pub(crate) fn push_file(&mut self, mut lines: Vec<String>) {
        lines.push(String::new());
        if self.after_file {
            self.output.push('\n');
        }
        self.output.push_str(&lines.join("\n"));
        self.after_file = true;
    }

    pub(crate) fn finish(self) -> String {
        self.output
    }
}

/// A line that `git diff --stat` writes for a file, such as ` a.rs | 3 ++-`, cut
/// into what is before its bar, the `+`s and the `-`s. A commit message, which
/// may quote one, is indented further.
fn diffstat_bar(line: &str) -> Option<(&str, &str, &str)> {
    let line = line.strip_suffix('\n')?;
    if line.strip_prefix(' ')?.starts_with(' ') {
        return None;
    }
    let (_, change) = line.rsplit_once(" | ")?;
    let (count, bar) = change.trim_start().split_once(' ')?;
    let removed = bar.trim_start_matches('+');
    if count.parse::<usize>().is_err() || removed.contains(|c| c != '-') {
        return None;
    }
    let (start, _) = line.split_at_checked(line.len() - bar.len())?;
    let (added, _) = bar.split_at_checked(bar.len() - removed.len())?;
    Some((start, added, removed))
}

/// The most rows an image preview takes.
const PREVIEW_ROWS: usize = 16;

/// Columns between the old and new previews.
const PREVIEW_GAP: usize = 3;

struct ImageView {
    stats: String,
    preview: Vec<String>,
}

pub(crate) struct Renderer<'a> {
    options: &'a RenderOptions,
    palette: Palette,
    /// Whether block headers name their file: only where there are others.
    paths: bool,
}

impl<'a> Renderer<'a> {
    pub(crate) fn new(options: &'a RenderOptions, paths: bool) -> Self {
        Self {
            options,
            palette: Palette::new(options.theme, &options.colors, options.emphasis),
            paths,
        }
    }

    fn header(&self, path: &str, old_path: Option<&str>, details: &str) -> String {
        let name = match old_path {
            Some(old_path) => format!("{old_path} → {path}"),
            None => path.to_owned(),
        };
        format!(
            "{}{}{}",
            self.diff_line(LineKind::FileHeader, None, None, path),
            self.paint(BOLD, &name),
            self.paint(DIM, &format!(" · {details}"))
        )
    }

    /// `one_block`: the rows are one entity's, so moved blocks are marked
    /// (`moved_rows`) and the block dedents as a whole; a file's line diff
    /// spans unrelated hunks, and each dedents on its own.
    fn rows(
        &self,
        tags: &Tags,
        mut rows: Vec<Row>,
        one_block: bool,
        highlights: Option<RowHighlights<'_>>,
    ) -> Block {
        let indentation = if one_block {
            dedent_deep_rows(&mut rows, tags.dedent)
        } else {
            for hunk in rows.split_mut(|row| matches!(row, Row::Elided(_))) {
                dedent_deep_rows(hunk, None);
            }
            None
        };
        let units = tags.entity.map_or(&[][..], |entity| entity.units);
        let unit_of = tags.units_of(&rows);
        let staged_by = Tags {
            entity: tags.staged,
            ..*tags
        }
        .units_of(&rows);
        let moved = if one_block {
            moved_rows(&rows)
        } else {
            vec![false; rows.len()]
        };
        unemphasise_one_sided_runs(&mut rows, &moved);
        unemphasise_mostly_changed(&mut rows);
        unemphasise_unmatched(&mut rows);
        // Rows of one part are next to each other in the file.
        let parts = if one_block {
            row_parts(&rows, &moved, &staged_by, tags.lines)
        } else {
            Vec::new()
        };
        let mut placed: Vec<PlacedRow> = rows
            .into_iter()
            .zip(unit_of)
            .zip(staged_by)
            .zip(moved)
            .map(|(((row, unit), staged_by), moved)| PlacedRow {
                row,
                unit,
                staged_by,
                moved,
            })
            .collect();
        if one_block {
            for part in &parts {
                let part = placed.get_mut(part.clone()).unwrap_or_default();
                order_changed_rows(part, self.options.emphasis, self.options.changed_lines);
            }
        } else {
            order_changed_rows(
                &mut placed,
                self.options.emphasis,
                self.options.changed_lines,
            );
        }
        let unit_of: Vec<_> = placed.iter().map(|placed| placed.unit).collect();
        let (margins, margin) = self.unit_margins(units, &unit_of, tags.margin);
        let runs = parts
            .into_iter()
            .filter_map(|part| row_run(part, &placed, tags.lines))
            .collect();
        Block {
            lines: placed
                .iter()
                .zip(&margins)
                .map(|(placed, margin)| {
                    self.tagged_row(
                        tags,
                        &placed.row,
                        margin,
                        placed.unit,
                        placed.moved,
                        highlights,
                    )
                })
                .collect(),
            runs,
            placed: 0,
            members: placed
                .iter()
                .enumerate()
                .filter_map(|(index, placed)| match &placed.row {
                    Row::Member { children, .. } if !children.is_empty() => {
                        Some((index, children.to_vec()))
                    }
                    _ => None,
                })
                .collect(),
            indentation,
            margin,
        }
    }

    /// The change-unit column in front of each row, only when records are
    /// requested and the entity has units: `u1 ─` for a one-row unit,
    /// `u2 ┌`, `│`, `└` for a longer one. Where git's line order interleaves
    /// two units, each unbroken run of a unit's rows gets a bracket of its own.
    /// `least`: the width of the labels at least, for rows composed with
    /// others'. The width, 0 without a margin.
    fn unit_margins(
        &self,
        units: &[ChangeUnit],
        unit_of: &[Option<usize>],
        least: usize,
    ) -> (Vec<String>, usize) {
        let own = units
            .iter()
            .map(|unit| unit.index)
            .max()
            .filter(|_| self.options.osc1717)
            .map_or(0, |widest| widest.to_string().len() + 1);
        let width = own.max(least);
        if width == 0 {
            return (vec![String::new(); unit_of.len()], 0);
        }
        // The first and last row of each run of a unit's rows that no other
        // unit's row interrupts, and the run each row of a unit is in.
        let mut runs: Vec<(usize, usize, usize)> = Vec::new();
        let mut run_of = vec![None; unit_of.len()];
        for (position, unit) in unit_of.iter().enumerate() {
            let Some(unit) = *unit else {
                continue;
            };
            match runs.last_mut() {
                Some((last_unit, _, last)) if *last_unit == unit => *last = position,
                _ => runs.push((unit, position, position)),
            }
            if let Some(slot) = run_of.get_mut(position) {
                *slot = Some(runs.len() - 1);
            }
        }
        let margins = run_of
            .iter()
            .enumerate()
            .map(|(position, run)| {
                let (label, glyph) = match run.and_then(|run| runs.get(run)) {
                    Some(&(unit, first, last)) if first == last => (format!("u{unit}"), '─'),
                    Some(&(unit, first, _)) if first == position => (format!("u{unit}"), '┌'),
                    Some(&(_, _, last)) if last == position => (String::new(), '└'),
                    Some(_) => (String::new(), '│'),
                    None if runs
                        .iter()
                        .any(|&(_, first, last)| first < position && position < last) =>
                    {
                        (String::new(), '│')
                    }
                    None => (String::new(), ' '),
                };
                self.paint(DIM, &format!("{label:<width$} {glyph} "))
            })
            .collect();
        (margins, width)
    }

    /// `old` and `new`: the file's lines, to name the scope of each hunk;
    /// empty where they are not known.
    fn line_diff_file(
        &self,
        tags: &Tags,
        old_path: Option<&str>,
        details: &str,
        preview: Vec<String>,
        (rows, scopes): (Vec<Row>, HunkBlocks),
        highlights: Option<RowHighlights<'_>>,
    ) -> Vec<String> {
        let mut lines = if self.options.file_header {
            vec![self.header(tags.path, old_path, details), String::new()]
        } else {
            Vec::new()
        };
        if !preview.is_empty() {
            lines.extend(preview);
            lines.push(String::new());
        }
        for (index, row) in self
            .rows(tags, rows, false, highlights)
            .lines
            .into_iter()
            .enumerate()
        {
            if let Some((scope, shown)) = scopes.get(&index) {
                let span = shown
                    .as_ref()
                    .map_or_default(|shown| self.paint(DIM, &format!(" {}", span_label(shown))));
                lines.push(self.breadcrumb(tags.path, scope) + &span);
            }
            lines.push(row);
        }
        lines
    }

    /// An image file's stats for its header and its preview rows (none
    /// without colour or with `ImageMode::Off`). `None` when the file is no
    /// image or neither side reads as one.
    fn image_view(&self, file: &FileChange) -> Option<ImageView> {
        fn side<'bytes>(
            path: &str,
            bytes: Option<&'bytes [u8]>,
        ) -> Option<(usize, Option<Picture<'bytes>>)> {
            let bytes = bytes?;
            let picture = format_of(path).and_then(|format| images::probe(bytes, format).ok());
            Some((bytes.len(), picture))
        }
        // A side that no longer reads, such as a working-tree file deleted
        // since the diff, has no image to show, as a side without one.
        let old_bytes = file.old_image.as_ref().and_then(|image| image.read().ok());
        let new_bytes = file.new_image.as_ref().and_then(|image| image.read().ok());
        let old = side(
            file.old_path.as_deref().unwrap_or(&file.path),
            old_bytes.as_deref(),
        );
        let new = side(&file.path, new_bytes.as_deref());
        let describe = |picture: &Option<Picture>| {
            picture
                .as_ref()
                .map_or_else(|| "unreadable".to_owned(), Picture::describe)
        };
        let stats = match (&old, &new) {
            (Some((old_size, old_picture)), Some((new_size, new_picture)))
                if old_picture.is_some() || new_picture.is_some() =>
            {
                let new_label = match (old_picture, new_picture) {
                    (Some(old_picture), Some(new_picture))
                        if old_picture.format == new_picture.format =>
                    {
                        format!("{}×{}", new_picture.width, new_picture.height)
                    }
                    _ => describe(new_picture),
                };
                format!(
                    "{} → {new_label} · {} → {}",
                    describe(old_picture),
                    images::size_label(*old_size),
                    images::size_label(*new_size)
                )
            }
            (Some((size, Some(picture))), None) | (None, Some((size, Some(picture)))) => {
                format!("{} · {}", picture.describe(), images::size_label(*size))
            }
            _ => return None,
        };
        let preview = if self.options.images == ImageMode::Off {
            Vec::new()
        } else {
            self.preview(
                old.and_then(|(_, picture)| picture),
                new.and_then(|(_, picture)| picture),
            )
        };
        Some(ImageView { stats, preview })
    }

    /// The pictures side by side, old on the left under an `old` / `new`
    /// label when both exist.
    fn preview(&self, old: Option<Picture>, new: Option<Picture>) -> Vec<String> {
        let both = old.is_some() && new.is_some();
        let panel = if both {
            self.options.width.saturating_sub(PREVIEW_GAP) / 2
        } else {
            self.options.width
        };
        let draw = |picture: Option<Picture>| {
            let Some(picture) = picture else {
                return (0, Drawing::default());
            };
            let (columns, rows) = picture.cells(panel, PREVIEW_ROWS);
            match picture.draw(self.options.images, columns, rows, self.options.theme) {
                Ok(drawing) => (columns, drawing),
                Err(error) => {
                    let message: String = format!("preview failed: {error}")
                        .chars()
                        .take(panel)
                        .collect();
                    let drawing = Drawing {
                        commands: Vec::new(),
                        rows: vec![self.paint(DIM, &message)],
                    };
                    (message.chars().count(), drawing)
                }
            }
        };
        let ((left_columns, left), (_, right)) = (draw(old), draw(new));
        let mut lines = if both {
            let gap = " ".repeat(PREVIEW_GAP);
            let label = format!(
                "{}{}{gap}{}",
                self.paint(&self.palette.removed.foreground, "old"),
                " ".repeat(panel.saturating_sub("old".len())),
                self.paint(&self.palette.added.foreground, "new")
            );
            let left_padding = " ".repeat(panel.saturating_sub(left_columns));
            let rows = (0..left.rows.len().max(right.rows.len())).map(|row| {
                let right = right.rows.get(row).map_or("", String::as_str);
                match left.rows.get(row) {
                    Some(left) => format!("{left}{left_padding}{gap}{right}"),
                    None => format!("{}{gap}{right}", " ".repeat(panel)),
                }
            });
            std::iter::once(label).chain(rows).collect()
        } else {
            [left.rows, right.rows].concat()
        };
        // One image's chunks must reach the terminal with no other graphics
        // command between them: old's, then new's, all on the first line.
        if let Some(first) = lines.first_mut() {
            first.insert_str(0, &[left.commands, right.commands].concat().concat());
        }
        lines
    }

    pub(crate) fn hunk_file(&self, file: &HunkFile) -> Vec<String> {
        let old_lines: Vec<&str> = text_lines(&file.old_text).collect();
        let new_lines: Vec<&str> = text_lines(&file.new_text).collect();
        let rows = hunk_rows(&file.hunks, old_lines.len());
        let scopes = hunk_scopes(&rows, &old_lines, &new_lines);
        self.line_diff_file(
            &Tags {
                path: &file.path,
                lines: None,
                entity: None,
                staged: None,
                whole: false,
                dedent: None,
                margin: 0,
            },
            file.old_path.as_deref(),
            &format!("line diff{}", state(file.status)),
            Vec::new(),
            (rows, scopes),
            None,
        )
    }

    /// An entity's block, or its blocks when it is the module, whose runs of
    /// lines between other entities are unrelated; none when its changes are
    /// all its children's.
    fn entity_blocks<'file>(
        &self,
        view: &FileView<'file>,
        entity: &'file EntityChange,
    ) -> Vec<ShownBlock<'file>> {
        let FileView {
            file,
            tags,
            plan,
            module,
            orphans,
            comments,
            old_lines,
            new_lines,
            language,
            holders,
            highlights,
        } = *view;
        // An entity that a syntax error keeps from being staged has none.
        let units = plan
            .filter(|_| {
                entity.id == module || tags.lines.is_none_or(|lines| !lines.refuses(&entity.id))
            })
            .map(|plan| plan.change_units(&entity.id));
        let staged = units.as_deref().map(|units| EntityTag {
            id: &entity.id,
            units,
            inside_statement: plan.is_some_and(|plan| plan.is_inside_statement(&entity.id)),
        });
        let tags = Tags {
            // The module's rows are its units in both views.
            entity: staged.filter(|_| self.options.osc1717 || entity.id == module),
            staged,
            whole: matches!(entity.change, ChangeKind::Added | ChangeKind::Deleted),
            ..tags
        };
        // A module entity whose own tokens did not change shows git's
        // changed lines outside the other entities: moved statements,
        // whitespace, the file's end.
        let quiet = entity.id == module
            && !entity.parse_error
            && entity.changed_tokens.old.is_empty()
            && entity.changed_tokens.new.is_empty();
        let whitespace: Vec<LinePair> = if quiet {
            // Whitespace, the file's end and the module's units; another
            // line there is an unchanged entity's that git aligns with its
            // twin. A file whose text differs only next to a syntax error has
            // neither units nor other entities: every line is the module's.
            let units = plan
                .map(|plan| plan.change_units(module))
                .filter(|units| !units.is_empty() || file.entities.len() > 1);
            let (old_moved_along, new_moved_along): (FastSet<usize>, FastSet<usize>) = tags
                .lines
                .into_iter()
                .flat_map(|lines| lines.blanks_moved_along(&file.entities))
                .unzip();
            let relined_end = tags.lines.and_then(|lines| lines.relined_end);
            let owned = |text: &[&str], old: Option<usize>, new: Option<usize>| {
                let line = old.or(new).unwrap_or_default();
                let moved_along = old.is_some_and(|line| old_moved_along.contains(&line))
                    || new.is_some_and(|line| new_moved_along.contains(&line));
                relined_end.is_some_and(|end| old == Some(end.old) || new == Some(end.new))
                    || !moved_along
                        && text
                            .get(line.wrapping_sub(1))
                            .is_none_or(|text| text.trim().is_empty())
                    || units
                        .as_ref()
                        .is_none_or(|units| units.iter().any(|unit| unit_contains(unit, old, new)))
            };
            tags.lines
                .map_or_default(|lines| lines.outside(&file.entities, module))
                .into_iter()
                .flat_map(|(old, new)| {
                    let removed = old
                        .into_iter()
                        .flatten()
                        .filter(|&line| owned(old_lines, Some(line), None))
                        .map(|line| (Some(line..=line), None));
                    let added = new
                        .into_iter()
                        .flatten()
                        .filter(|&line| owned(new_lines, None, Some(line)))
                        .map(|line| (None, Some(line..=line)));
                    removed.chain(added).collect::<Vec<LinePair>>()
                })
                .collect()
        } else if entity.id == module {
            orphans.to_vec()
        } else {
            Vec::new()
        };
        let unit_rows = (entity.id == module)
            .then(|| {
                self.module_rows(
                    &tags,
                    entity,
                    &file.entities,
                    plan?,
                    old_lines,
                    new_lines,
                    highlights,
                )
            })
            .flatten()
            .or_else(|| {
                moved_in_list(entity, language).then(|| {
                    self.moved_into_rows(
                        &tags,
                        entity,
                        &file.entities,
                        old_lines,
                        new_lines,
                        true,
                        highlights,
                    )
                })
            });
        let Block {
            lines: mut body,
            runs,
            placed,
            members,
            indentation,
            margin,
        } = unit_rows.unwrap_or_else(|| {
            self.body(
                &tags,
                entity,
                &file.entities,
                plan,
                &whitespace,
                old_lines,
                new_lines,
                language,
                highlights,
            )
        });
        // Its changes are its children's blocks.
        if body.is_empty() && entity.change == ChangeKind::Modified {
            return Vec::new();
        }
        // A first row, past the comments above the entity, that names it
        // says what the header's last name would.
        let comment_lines = leading_comment_lines(entity, old_lines, new_lines, comments);
        let own_rows = body.get(placed..).unwrap_or(&body);
        let named_by_first_row = entity.id != module
            && !entity.renamed
            && !entity.reparented
            // Without its name its parent would seem to have moved.
            && !entity.moved
            // An index would match any row showing the same number.
            && entity.kind != "item"
            && entity
                .breadcrumb
                .last()
                .is_some_and(|name| {
                    let name = language.map_or(name.as_str(), |language| language.written_name(name));
                    first_rows_name(own_rows, comment_lines, name)
                });
        let (records, line_records) = self.entity_records(
            &tags,
            entity,
            body.is_empty(),
            file.entities.iter().filter(|member| {
                member.id != entity.id
                    && plan.is_some_and(|plan| plan.is_inside_statement(&member.id))
            }),
        );
        let resume = (
            self.stage_record(&tags, None),
            self.breadcrumb_record(&tags, entity),
        );
        let [old_holders, new_holders] = holders;
        let holds_changes = old_holders.holds(entity.old_span.as_ref())
            || new_holders.holds(entity.new_span.as_ref());
        let header = |has_whitespace: bool, shown: Option<&RangeInclusive<usize>>| {
            self.entity_header(
                &file.path,
                entity,
                has_whitespace,
                named_by_first_row,
                holds_changes,
                shown,
            )
        };
        if entity.id != module || runs.is_empty() {
            let has_whitespace = entity.id == module && !orphans.is_empty();
            return vec![ShownBlock {
                entity,
                header: records + &header(has_whitespace, None),
                line_records,
                rows: body,
                first_change: None,
                members,
                resume,
                indentation,
                margin,
                named_by_first_row,
            }];
        }
        // The module's lines between other entities are unrelated: each
        // run of them is a block of its own, whose header has the lines
        // it shows. Each header names and stages the module; the first
        // also has the records of its changed lines.
        let mut parts = Vec::new();
        for run in runs.into_iter().rev() {
            let rows = body.split_off(run.rows.start);
            let has_whitespace = run.row_lines.iter().any(|&(old, new)| {
                orphans.iter().any(|(old_lines, new_lines)| {
                    let holds = |lines: &Option<RangeInclusive<usize>>, line: Option<usize>| {
                        lines
                            .as_ref()
                            .zip(line)
                            .is_some_and(|(lines, line)| lines.contains(&line))
                    };
                    holds(old_lines, old) || holds(new_lines, new)
                })
            });
            let run_members = members
                .iter()
                .filter(|(row, _)| run.rows.contains(row))
                .map(|(row, ids)| (row - run.rows.start, ids.clone()))
                .collect();
            parts.push(ShownBlock {
                entity,
                header: header(has_whitespace, run.lines.as_ref()),
                line_records: String::new(),
                rows: rows.into_iter().take(run.rows.len()).collect(),
                first_change: run.first_change,
                members: run_members,
                resume: resume.clone(),
                indentation: None,
                margin,
                named_by_first_row: false,
            });
        }
        parts.reverse();
        let mut records = Some(records);
        for part in &mut parts {
            let header_records = records
                .take()
                .unwrap_or_else(|| format!("{}{}", part.resume.0, part.resume.1));
            part.header = header_records + &part.header;
        }
        parts
    }

    pub(crate) fn file(&self, file: &FileChange) -> Vec<String> {
        let old_path = file.old_path.as_deref();
        let image = self.image_view(file);
        if matches!(file.mode, FileMode::Binary) {
            let Some(ImageView { stats, preview }) = image else {
                return vec![self.header(&file.path, old_path, "binary file changed")];
            };
            let details = format!("{stats}{}", state(file.status));
            let mut lines = vec![self.header(&file.path, old_path, &details)];
            if !preview.is_empty() {
                lines.push(String::new());
                lines.extend(preview);
            }
            return lines;
        }
        let old_text = file.old_text.as_deref().unwrap_or_default();
        let new_text = file.new_text.as_deref().unwrap_or_default();
        let old_lines: Vec<&str> = text_lines(old_text).collect();
        let language = file.language();
        let comments = language.map_or_default(|language| language.info().comments);
        let new_lines: Vec<&str> = text_lines(new_text).collect();
        let source = FileLines::new(old_text, new_text, file.plan().ok(), &file.entities);
        let tags = Tags {
            path: &file.path,
            lines: Some(&source),
            entity: None,
            staged: None,
            whole: false,
            dedent: None,
            margin: 0,
        };
        // A file added or deleted whole has no other side for entities to
        // explain, so its entity blocks would only repeat its lines. One with
        // syntax errors has no entities where their boundaries were unreliable.
        let whole = matches!(file.status, FileStatus::Added | FileStatus::Deleted);
        let unreliable = file.parse_errors() && file.entities.is_empty() && !whole;
        if !file.supported() || whole || unreliable {
            let rows = window(
                mark_whitespace(
                    mark_relined_end(
                        diff_rows(
                            Run {
                                lines: &old_lines,
                                index: 0,
                                number: 1,
                            },
                            Run {
                                lines: &new_lines,
                                index: 0,
                                number: 1,
                            },
                            &Emphasis::Words,
                        ),
                        source.relined_end,
                    ),
                    &old_lines,
                    &new_lines,
                    Some(&source),
                    |_| true,
                ),
                self.options.context,
                (&[], &[]),
                &[],
                None,
            );
            let (stats, preview) = image
                .map_or_default(|ImageView { stats, preview }| (format!("{stats} · "), preview));
            let details = format!(
                "{stats}{}{}",
                match &file.mode {
                    FileMode::LineDiff(FallbackReason::Minified(language)) => {
                        format!("{} · minified, line diff", language.info().label)
                    }
                    FileMode::LineDiff(FallbackReason::ParseTimedOut(language)) => {
                        format!("{} · too slow to parse, line diff", language.info().label)
                    }
                    FileMode::Entities { language, .. } if unreliable => {
                        format!("{} · syntax error, line diff", language.info().label)
                    }
                    FileMode::Entities { language, .. } => language.info().label.to_owned(),
                    FileMode::Binary | FileMode::LineDiff(FallbackReason::Unsupported) => {
                        "line diff".to_owned()
                    }
                },
                state(file.status)
            );
            let in_data = language.is_some_and(|language| language.info().is_data);
            let scoped_rows = if unreliable && in_data {
                enclose_in_blocks(rows, &old_lines, &new_lines)
            } else {
                let scopes = hunk_scopes(&rows, &old_lines, &new_lines);
                (rows, scopes)
            };
            let highlights = file
                .supported()
                .then(|| self.file_syntax(language, new_text, file.status))
                .flatten();
            let row_highlights = highlights
                .as_ref()
                .map(|syntax| RowHighlights::of(syntax, file.status == FileStatus::Added));
            return self.line_diff_file(
                &tags,
                old_path,
                &details,
                preview,
                scoped_rows,
                row_highlights,
            );
        }

        let mut lines: Vec<String> = self
            .options
            .file_header
            .then(|| self.file_header(file))
            .into_iter()
            .collect();
        // Entities whose block shows no rows, listed under the file header;
        // the other blocks name theirs.
        let mut rowless: Vec<&EntityChange> = Vec::new();
        let plan = file.plan().ok();
        let orphans = plan.map_or_default(StagePlan::orphan_lines);
        let module = module_id(&file.path);
        let start = |entity: &EntityChange| {
            entity
                .new_span
                .as_ref()
                .map(|span| span.start_line)
                .or_else(|| {
                    let old = entity.old_span.as_ref()?.start_line;
                    Some(source.new_of(old))
                })
        };
        // A move in a list keeps the header that says where it came from.
        let is_field = |entity: &EntityChange| {
            is_field_kind(entity, language) && !moved_in_list(entity, language)
        };
        let groups = field_groups(&file.entities, &module, is_field, start);
        let holders = Side::BOTH.map(|side| {
            Holders::new(
                file.entities
                    .iter()
                    .filter(|entity| entity.id != module)
                    .filter_map(|entity| side.pick(&entity.old_span, &entity.new_span).as_ref()),
            )
        });
        let highlights = self.file_syntax(language, new_text, file.status);
        let view = FileView {
            file,
            tags,
            plan,
            module: &module,
            orphans: &orphans,
            comments,
            old_lines: &old_lines,
            new_lines: &new_lines,
            language,
            holders: &holders,
            highlights: highlights.as_ref(),
        };
        let mut blocks: Vec<ShownBlock> = Vec::new();
        for entity in &file.entities {
            blocks.extend(self.entity_blocks(&view, entity));
        }
        // The module's blocks go where the first change each shows is, so
        // that the blocks read down the file; its span is the whole file.
        let (module_blocks, mut ordered): (Vec<_>, Vec<_>) = blocks
            .into_iter()
            .partition(|block| block.entity.id == module);
        for block in module_blocks {
            let to = block.first_change.map_or(0, |first| {
                ordered
                    .iter()
                    .position(|other| {
                        other
                            .first_change
                            .or_else(|| start(other.entity))
                            .is_some_and(|line| line >= first)
                    })
                    .unwrap_or(ordered.len())
            });
            ordered.insert(to, block);
        }
        // A group's block, where its first field's would be, has a row for
        // each field (its block goes there) and `⋯` rows between them.
        for group in &groups {
            let mut fields: Vec<&EntityChange> = file
                .entities
                .iter()
                .filter(|entity| parent_id(entity) == Some(group.id.as_str()))
                .collect();
            fields.sort_by_key(|field| start(field));
            // Its fields' blocks' margins line up with the widest.
            let margin = ordered
                .iter()
                .filter(|block| parent_id(block.entity) == Some(group.id.as_str()))
                .map(|block| block.margin)
                .max()
                .unwrap_or_default();
            let (blank, _) = self.unit_margins(&[], &[None], margin);
            let blank = blank.into_iter().next().unwrap_or_default();
            let mut rows = Vec::new();
            let mut members = Vec::new();
            let mut end: Option<usize> = None;
            for field in fields {
                let first = start(field);
                let gap = end
                    .zip(first)
                    .map_or(0, |(end, first)| first.saturating_sub(end + 1));
                if gap > 0 {
                    rows.push(blank.clone() + &self.row(&Row::Elided(gap), false));
                }
                members.push((rows.len(), vec![field.id.clone()]));
                rows.push(String::new());
                // A deleted field takes no new line.
                end = field
                    .new_span
                    .as_ref()
                    .map(|span| span.end_line)
                    .or_else(|| first.map(|first| first.saturating_sub(1)));
            }
            let group_tags = Tags {
                entity: Some(EntityTag {
                    id: &group.id,
                    units: &[],
                    inside_statement: false,
                }),
                whole: false,
                ..view.tags
            };
            let breadcrumb = self.breadcrumb_record(&group_tags, group);
            let at = ordered
                .iter()
                .position(|block| parent_id(block.entity) == Some(group.id.as_str()))
                .unwrap_or(ordered.len());
            ordered.insert(
                at,
                ShownBlock {
                    entity: group,
                    header: breadcrumb.clone()
                        + &self.entity_header(&file.path, group, false, false, false, None),
                    line_records: String::new(),
                    rows,
                    first_change: None,
                    members,
                    resume: (String::new(), breadcrumb),
                    indentation: None,
                    margin,
                    named_by_first_row: false,
                },
            );
        }
        // A child's block goes in its parent's, indented, in place of the row
        // naming it.
        let block_of: FastMap<&str, usize> = ordered
            .iter()
            .enumerate()
            .filter(|(_, block)| block.entity.id != module)
            .map(|(index, block)| (block.entity.id.as_str(), index))
            .collect();
        // A child whose own block is hidden (its changes are all its
        // children's) stands for the outermost of those children's blocks.
        let resolve = |id: &str| -> Vec<usize> {
            if let Some(&index) = block_of.get(id) {
                return vec![index];
            }
            let inside_of = |index: usize, outer: &str| {
                ordered
                    .get(index)
                    .is_some_and(|block| is_id_inside(&block.entity.id, outer))
            };
            let inside: Vec<usize> = (0..ordered.len())
                .filter(|&index| inside_of(index, id))
                .collect();
            inside
                .iter()
                .copied()
                .filter(|&index| {
                    !inside.iter().any(|&outer| {
                        outer != index
                            && ordered
                                .get(outer)
                                .is_some_and(|block| inside_of(index, &block.entity.id))
                    })
                })
                .collect()
        };
        // Each member row of each block: the blocks that go in its place, or
        // `None` to keep the row (no block names its children). A block goes
        // in one place only.
        let mut claimed: FastSet<usize> = FastSet::default();
        let mut nesting: Nesting = FastMap::default();
        for (index, block) in ordered.iter().enumerate() {
            for (row, ids) in &block.members {
                let resolved: Vec<usize> = ids.iter().flat_map(|id| resolve(id)).collect();
                let children = (!resolved.is_empty()).then(|| {
                    resolved
                        .into_iter()
                        .filter(|&child| child != index && claimed.insert(child))
                        .collect()
                });
                nesting.entry(index).or_default().push((*row, children));
            }
        }
        let children_of = |index: usize| {
            nesting
                .get(&index)
                .into_iter()
                .flatten()
                .flat_map(|(_, children)| children.iter().flatten().copied())
        };
        // A field's block with rows is rows of its parent's, which is not the
        // module's.
        let inline: FastSet<usize> = (0..ordered.len())
            .filter(|&parent| {
                ordered
                    .get(parent)
                    .is_some_and(|block| block.entity.id != module)
            })
            .flat_map(children_of)
            .filter(|&child| {
                ordered
                    .get(child)
                    .is_some_and(|block| is_field(block.entity) && !block.rows.is_empty())
            })
            .collect();
        // Blocks shown as one dedent as one, by what they all share, and line
        // up their change-unit margins.
        for root in (0..ordered.len()).filter(|root| !inline.is_empty() && !claimed.contains(root))
        {
            let mut members = vec![root];
            let mut next = 0;
            while let Some(&index) = members.get(next) {
                next += 1;
                members.extend(children_of(index).filter(|child| inline.contains(child)));
            }
            let strip = members
                .iter()
                .filter_map(|&index| ordered.get(index)?.indentation.as_deref())
                .reduce(|shared, indentation| {
                    shared
                        .get(..shared_prefix_length(shared, indentation))
                        .unwrap_or_default()
                })
                .map_or(0, deep_length);
            let margin = members
                .iter()
                .filter_map(|&index| ordered.get(index).map(|block| block.margin))
                .max()
                .unwrap_or_default();
            for index in members {
                let Some(entity) = ordered
                    .get(index)
                    .filter(|block| {
                        block.margin != margin
                            || block
                                .indentation
                                .as_deref()
                                .is_some_and(|own| deep_length(own) != strip)
                    })
                    .map(|block| block.entity)
                else {
                    continue;
                };
                let view = FileView {
                    tags: Tags {
                        dedent: Some(strip),
                        margin,
                        ..view.tags
                    },
                    ..view
                };
                if let (Some(rebuilt), Some(slot)) = (
                    self.entity_blocks(&view, entity).into_iter().next(),
                    ordered.get_mut(index),
                ) {
                    *slot = rebuilt;
                }
            }
        }
        fn show<'a>(
            index: usize,
            ordered: &[ShownBlock<'a>],
            nesting: &Nesting,
            inline: &FastSet<usize>,
            lines: &mut Vec<String>,
            rowless: &mut Vec<&'a EntityChange>,
        ) {
            let Some(block) = ordered.get(index) else {
                return;
            };
            // Shown inline, its first row takes its header's line records.
            let shown_inline = inline.contains(&index);
            if !shown_inline {
                lines.push(block.header.clone());
            }
            if block.rows.is_empty() {
                rowless.push(block.entity);
            }
            let members = nesting.get(&index).map_or(&[][..], Vec::as_slice);
            let mut after_child = shown_inline;
            let mut line_records = shown_inline.then_some(block.line_records.as_str());
            for (row_index, row) in block.rows.iter().enumerate() {
                let children = members
                    .iter()
                    .find(|(member_row, _)| *member_row == row_index)
                    .and_then(|(_, children)| children.as_ref());
                let Some(children) = children else {
                    let (stage, breadcrumb) = &block.resume;
                    let stage = if starts_with_entity(row) { "" } else { stage };
                    if after_child {
                        let breadcrumb = line_records.take().unwrap_or(breadcrumb.as_str());
                        lines.push(format!("{stage}{breadcrumb}{row}"));
                    } else {
                        lines.push(row.clone());
                    }
                    after_child = false;
                    continue;
                };
                for &child in children {
                    let mut child_lines = Vec::new();
                    show(child, ordered, nesting, inline, &mut child_lines, rowless);
                    if inline.contains(&child) {
                        lines.extend(child_lines);
                    } else {
                        lines.extend(child_lines.iter().map(|line| indented(line)));
                    }
                    after_child = true;
                }
            }
        }
        let top_level: Vec<usize> = (0..ordered.len())
            .filter(|index| !claimed.contains(index))
            .collect();
        let mut previous_collapsed = false;
        let mut position = 0;
        while let Some(&index) = top_level.get(position) {
            let Some(block) = ordered.get(index) else {
                position += 1;
                continue;
            };
            if !lines.is_empty() && (!previous_collapsed || !block.rows.is_empty()) {
                lines.push(String::new());
            }
            let mut end = position + 1;
            if self.groupable_added(block, &module)
                && let Some(mut prev_span) = block.entity.new_span.as_ref()
            {
                while let Some(&next_index) = top_level.get(end)
                    && let Some(next_block) = ordered.get(next_index)
                    && self.groupable_added(next_block, &module)
                    && let Some(next_span) = next_block.entity.new_span.as_ref()
                    && blank_between(&new_lines, prev_span, next_span)
                {
                    prev_span = next_span;
                    end += 1;
                }
            }
            if end - position >= 2 {
                let members = top_level.get(position..end).unwrap_or_default();
                let first = ordered.get(index);
                let last = top_level
                    .get(end - 1)
                    .and_then(|&last_index| ordered.get(last_index));
                if let (Some(first), Some(last)) = (first, last)
                    && let (Some(start_span), Some(end_span)) = (
                        first.entity.new_span.as_ref(),
                        last.entity.new_span.as_ref(),
                    )
                {
                    let span = start_span.start_line..=end_span.end_line;
                    let mut span_records = String::new();
                    for &group_index in members {
                        if let Some(member) = ordered.get(group_index) {
                            span_records.push_str(
                                member
                                    .line_records
                                    .strip_prefix(member.resume.1.as_str())
                                    .unwrap_or_default(),
                            );
                        }
                    }
                    lines.push(format!(
                        "{span_records}{}{}",
                        self.breadcrumb(&file.path, ""),
                        self.paint(DIM, &format!(" {} added", span_label(&span))),
                    ));
                }
                let mut prev_end: Option<usize> = None;
                for &group_index in members {
                    let Some(member) = ordered.get(group_index) else {
                        continue;
                    };
                    if let (Some(prev), Some(span)) = (prev_end, member.entity.new_span.as_ref())
                        && span.start_line > prev + 1
                    {
                        lines.push(String::new());
                    }
                    for (row_index, row) in member.rows.iter().enumerate() {
                        if row_index == 0 {
                            lines.push(format!("{}{row}", member.resume.1));
                        } else {
                            lines.push(row.clone());
                        }
                    }
                    prev_end = member.entity.new_span.as_ref().map(|span| span.end_line);
                }
                previous_collapsed = false;
            } else {
                previous_collapsed = block.rows.is_empty();
                show(index, &ordered, &nesting, &inline, &mut lines, &mut rowless);
            }
            position = end;
        }
        if self.options.file_header && !rowless.is_empty() {
            let list = std::iter::once(String::new()).chain(self.entity_list(&rowless));
            lines.splice(1..1, list);
        }
        lines
    }

    /// The path, language and entity count.
    fn file_header(&self, file: &FileChange) -> String {
        let count = file.entities.len();
        let noun = if count == 1 { "entity" } else { "entities" };
        let language = file.language().map_or("", |language| language.info().label);
        self.header(
            &file.path,
            file.old_path.as_deref(),
            &format!(
                "{language} · {count} {noun}{}{}",
                state(file.status),
                self.stage_note(file)
            ),
        )
    }

    fn entity_list(&self, entities: &[&EntityChange]) -> Vec<String> {
        let mut lines: Vec<String> = Vec::new();
        let mut current = String::new();
        // Of `current` as shown, without its colour codes.
        let mut width = 0;
        // A type and its `impl` read the same: one item says both.
        let mut listed = FastSet::default();
        for entity in entities {
            let item = format!(
                "{} {}",
                symbol(entity.change, self.options.icons),
                chain(entity, "⇢")
            );
            if !listed.insert(item.clone()) {
                continue;
            }
            let item_width = item.chars().count();
            if !current.is_empty() && width + 3 + item_width > self.options.width {
                lines.push(std::mem::take(&mut current));
                width = 0;
            }
            current.push_str(if current.is_empty() { "  " } else { "   " });
            width += if width == 0 { 2 } else { 3 } + item_width;
            let style = match entity.change {
                ChangeKind::Added => Some(&*self.palette.added.foreground),
                ChangeKind::Deleted => Some(&*self.palette.removed.foreground),
                ChangeKind::Moved => Some(&*self.palette.moved),
                ChangeKind::Renamed => Some(&*self.palette.renamed),
                ChangeKind::FormattingOnly => Some(DIM),
                ChangeKind::Modified => None,
            };
            match style {
                Some(style) => current.push_str(&self.paint(style, &item)),
                None => current.push_str(&item),
            }
        }
        lines.push(current);
        lines
    }

    fn groupable_added(&self, block: &ShownBlock, module: &str) -> bool {
        let entity = block.entity;
        entity.id != module
            && entity.change == ChangeKind::Added
            && block.named_by_first_row
            && block.members.is_empty()
            && !block.rows.is_empty()
            && !entity.renamed
            && !entity.moved
            && !entity.reparented
            && entity.formatting_only.is_none()
            && !entity.parse_error
            && entity.new_span.is_some()
            && self
                .options
                .impact
                .get(&entity.id)
                .and_then(|summary| summary.badge(false))
                .is_none()
    }

    fn entity_header(
        &self,
        path: &str,
        entity: &EntityChange,
        has_whitespace: bool,
        named_by_first_row: bool,
        holds_changes: bool,
        shown: Option<&RangeInclusive<usize>>,
    ) -> String {
        let moved = entity
            .moved
            .then(|| entity.old_span.as_ref().zip(entity.new_span.as_ref()))
            .flatten();
        let palette = &self.palette;
        let mut words: Vec<(Cow<str>, &str)> = Vec::new();
        if entity.renamed {
            words.push(("renamed".into(), &palette.renamed));
        }
        if let Some((old, new)) = moved {
            words.push((
                format!("moved L{} → L{}", old.start_line, new.start_line).into(),
                &palette.moved,
            ));
        }
        if entity.formatting_only == Some(FormattingChange::Reordered) {
            words.push(("reordered".into(), DIM));
        } else if entity.formatting_only.is_some() {
            words.push(("formatting only".into(), DIM));
        } else if matches!(entity.change, ChangeKind::Renamed | ChangeKind::Moved) && !holds_changes
        {
            // `unchanged` takes the colour of the change words before it.
            let style: &str = match words.last() {
                Some((_, style)) => style,
                None => DIM,
            };
            let unchanged = if entity.renamed {
                "body unchanged"
            } else {
                "unchanged"
            };
            words.push((unchanged.into(), style));
        }
        match entity.change {
            ChangeKind::Added => words.push(("added".into(), DIM)),
            ChangeKind::Deleted => words.push(("deleted".into(), DIM)),
            _ => {}
        }
        if entity.parse_error {
            words.push(("syntax error, line diff".into(), DIM));
        }
        if has_whitespace {
            words.push(("whitespace between entities".into(), DIM));
        }
        let span = shown
            .cloned()
            .or_else(|| {
                let span = entity.new_span.as_ref().or(entity.old_span.as_ref())?;
                Some(span.lines())
            })
            .filter(|_| moved.is_none())
            .map(|lines| (format!(" {}", span_label(&lines)), DIM));
        let words = words.into_iter().enumerate().map(|(index, (word, style))| {
            let separator = if index == 0 { " " } else { ", " };
            (format!("{separator}{word}"), style)
        });
        // Neighbouring pieces of one colour are painted as one.
        let mut runs: Vec<(String, &str)> = Vec::new();
        for (text, style) in span.into_iter().chain(words) {
            match runs.last_mut() {
                Some((run, last)) if *last == style => run.push_str(&text),
                _ => runs.push((text, style)),
            }
        }
        let tail: String = runs
            .iter()
            .map(|(text, style)| self.paint(style, text))
            .collect();
        let badge = self
            .options
            .impact
            .get(&entity.id)
            .and_then(|summary| summary.badge(entity.change == ChangeKind::Deleted))
            .map_or_default(|text| self.paint(DIM, &format!("  ↳ {text}")));
        let chain = if named_by_first_row {
            entity
                .breadcrumb
                .get(1..entity.breadcrumb.len().saturating_sub(1))
                .unwrap_or_default()
                .join(" › ")
        } else {
            chain(entity, " → ")
        };
        format!("{}{tail}{badge}", self.breadcrumb(path, &chain))
    }

    /// `── path › chain`, the start of a block's header, without whichever
    /// is empty or, with one file, its path.
    fn breadcrumb(&self, path: &str, chain: &str) -> String {
        let lead = match (self.paths, chain.is_empty()) {
            (true, true) => format!("── {path}"),
            (true, false) => format!("── {path} › "),
            (false, true) => "──".to_owned(),
            (false, false) => "── ".to_owned(),
        };
        if chain.is_empty() {
            return self.paint(DIM, &lead);
        }
        format!("{}{}", self.paint(DIM, &lead), self.paint(BOLD, chain))
    }

    /// The module entity's rows in the view that stages by unit: each unit's
    /// lines, and git's changed lines outside every entity that no unit
    /// covers, with the unchanged lines between them as context. Built from
    /// the units rather than the token diff, so that what a unit shows is
    /// what it stages even where equal lines (two identical comments) let the
    /// token diff and staging pair them differently.
    #[allow(clippy::too_many_arguments)]
    fn module_rows(
        &self,
        tags: &Tags,
        entity: &EntityChange,
        entities: &[EntityChange],
        plan: &StagePlan,
        old_text: &[&str],
        new_text: &[&str],
        highlights: Option<&FileSyntax>,
    ) -> Option<Block> {
        let entity_tag = tags.entity?;
        let lines = tags.lines?;
        if entity_tag.units.is_empty() || entity.parse_error {
            return None;
        }
        // A blank line git changes right above a unit's lines is staged with
        // that unit (it is the lead of the unit's statement).
        let extend = |range: Option<LineRange>, text: &[&str], old: bool| {
            range.map(|mut range| {
                while range.start_line > 1 {
                    let above = range.start_line - 1;
                    let (old_line, new_line) = if old {
                        (Some(above), None)
                    } else {
                        (None, Some(above))
                    };
                    let blank = text
                        .get(above - 1)
                        .is_some_and(|text| text.trim().is_empty());
                    let taken = entity_tag
                        .units
                        .iter()
                        .any(|unit| unit_contains(unit, old_line, new_line));
                    if !blank || taken || !lines.is_changed(old_line, new_line) {
                        break;
                    }
                    range.start_line = above;
                }
                range
            })
        };
        let mut extended: Vec<ChangeUnit> = entity_tag
            .units
            .iter()
            .map(|unit| ChangeUnit {
                index: unit.index,
                kind: unit.kind,
                old_lines: extend(unit.old_lines, old_text, true),
                new_lines: extend(unit.new_lines, new_text, false),
                statement_kinds: unit.statement_kinds.clone(),
                moved: unit.moved,
            })
            .collect();
        // The line break the last line gained or lost is staged with the unit
        // that reaches the end of the file: that line, when it is the
        // module's own (not the end of a class), is in the unit.
        if let Some(RelinedEnd {
            old: old_line,
            new: new_line,
            ..
        }) = lines.relined_end
            && !contains_line(&entity.nested_lines, new_line)
            && let Some(unit) = extended.iter_mut().find(|unit| {
                unit.new_lines
                    .is_some_and(|range| range.end_line == new_text.len())
            })
        {
            let widen = |range: Option<LineRange>, line: usize| {
                Some(range.map_or(
                    LineRange {
                        start_line: line,
                        end_line: line,
                    },
                    |range| LineRange {
                        start_line: range.start_line.min(line),
                        end_line: range.end_line.max(line),
                    },
                ))
            };
            unit.old_lines = widen(unit.old_lines, old_line);
            unit.new_lines = widen(unit.new_lines, new_line);
        }
        let units = extended.as_slice();
        let tags = &Tags {
            entity: Some(EntityTag {
                units,
                ..entity_tag
            }),
            ..*tags
        };
        let covered = |old: Option<usize>, new: Option<usize>| {
            units.iter().any(|unit| unit_contains(unit, old, new))
        };
        // A line git changes that no unit stages, beside one a unit does, is
        // one staging keeps where git pairs it otherwise (two imports swapped:
        // git moves one, the units the other). Each is paired, in order, with
        // the same text on the other side, so that it shows as kept and the
        // line moved past it as moved.
        let unstaged = |span: Option<&Span>, nested: &[RangeInclusive<usize>], old: bool| {
            let side = |line: usize| {
                if old {
                    (Some(line), None)
                } else {
                    (None, Some(line))
                }
            };
            let text = if old { old_text } else { new_text };
            span.map_or_else(Vec::new, |span| {
                span.lines()
                    .filter(|&line| {
                        let (old_line, new_line) = side(line);
                        let beside_unit = [line - 1, line + 1].into_iter().any(|beside| {
                            let (old_line, new_line) = side(beside);
                            covered(old_line, new_line)
                        });
                        !contains_line(nested, line)
                            && lines.is_changed(old_line, new_line)
                            && !covered(old_line, new_line)
                            && beside_unit
                            && text.get(line - 1).is_some_and(|text| has_word(text))
                    })
                    .collect::<Vec<usize>>()
            })
        };
        let old_unstaged = unstaged(entity.old_span.as_ref(), &entity.old_nested_lines, true);
        let mut kept_pairs: Vec<(usize, usize)> = Vec::new();
        let mut from = 0;
        for new in unstaged(entity.new_span.as_ref(), &entity.nested_lines, false) {
            let text = new_text.get(new - 1);
            if let Some(offset) = old_unstaged
                .get(from..)
                .and_then(|rest| rest.iter().position(|&old| old_text.get(old - 1) == text))
                && let Some(&old) = old_unstaged.get(from + offset)
            {
                kept_pairs.push((old, new));
                from += offset + 1;
            }
        }
        // A removed line right after a kept line staging pairs sits after
        // that line; elsewhere, where git has it.
        let new_of = |old: usize| {
            (1..old)
                .rev()
                .take_while(|&line| lines.is_changed(Some(line), None))
                .find_map(|line| kept_pairs.iter().find(|&&(kept, _)| kept == line))
                .map_or_else(|| lines.new_of(old), |&(_, new)| new + 1)
        };
        let mut segments: Vec<SegmentRun> = units
            .iter()
            .flat_map(|unit| {
                let whitespace =
                    unit.kind == UnitKind::Statements && unit.statement_kinds.is_empty();
                let (old, new) = unit.lines();
                let places = if unit.moved {
                    vec![(old, None), (None, new)]
                } else {
                    vec![(old, new)]
                };
                places.into_iter().map(move |lines| (lines, whitespace))
            })
            .map(|((old, new), whitespace)| {
                let at = new.as_ref().map_or_else(
                    || old.as_ref().map_or(0, |old| new_of(*old.start())),
                    |new| *new.start(),
                );
                SegmentRun {
                    at,
                    lines: (old, new),
                    whitespace,
                }
            })
            .collect();
        // The line break at the end of the file is the module's change that no
        // unit stages; any other line git changes outside the units is
        // whitespace staged with an item, or a line of an unchanged entity git
        // aligns elsewhere.
        if let Some(end) = lines.relined_end.filter(|end| end.new == new_text.len()) {
            let outside = lines.outside(entities, &entity.id);
            let holds = |side: Side, line: usize| {
                outside.iter().any(|(old, new)| {
                    side.pick(old, new)
                        .as_ref()
                        .is_some_and(|lines| lines.contains(&line))
                })
            };
            if holds(Side::Old, end.old)
                && holds(Side::New, end.new)
                && !covered(Some(end.old), Some(end.new))
                && !kept_pairs.contains(&(end.old, end.new))
            {
                let lines = (Some(end.old..=end.old), Some(end.new..=end.new));
                segments.push(SegmentRun {
                    at: end.new,
                    lines,
                    whitespace: false,
                });
            }
        }
        segments.sort_by_key(|segment| (segment.at, segment.lines.1.is_some()));
        let whole = |text: &[&str]| Span {
            start_line: 1,
            end_line: text.len(),
            start_byte: 0,
            end_byte: 0,
        };
        let tokens = &entity.changed_tokens;
        let old_spans = line_spans(&tokens.old, Some(&whole(old_text)), old_text);
        let new_spans = line_spans(&tokens.new, Some(&whole(new_text)), new_text);
        // A declaration on lines of its own inside one of the module's
        // statements is named where that statement shows, also right after its
        // last line, where it is staged apart from it. So is one that a
        // unit's lines are around (a new wrapper). The module's top-level
        // entities are blocks of their own, also when they are indented.
        let children = changed_inside(entity, entities, |side, member, span| {
            let (text, unit_lines): (_, fn(&ChangeUnit) -> Option<LineRange>) = match side {
                Side::New => (new_text, |unit| unit.new_lines),
                Side::Old => (old_text, |unit| unit.old_lines),
            };
            let in_statement = plan.is_inside_statement(&member.id);
            let indented = || {
                text_line(text, span.start_line)
                    .is_some_and(|line| line.starts_with(char::is_whitespace))
            };
            units.iter().filter_map(unit_lines).any(|unit| {
                unit.start_line < span.start_line
                    && if in_statement {
                        span.start_line <= unit.end_line + 1
                    } else {
                        span.end_line < unit.end_line && indented()
                    }
            })
        });
        Some(self.render_segments(
            tags,
            entity,
            Sides {
                old: SegmentSide {
                    text: old_text,
                    first: 1,
                    spans: &old_spans,
                },
                new: SegmentSide {
                    text: new_text,
                    first: 1,
                    spans: &new_spans,
                },
            },
            SegmentLayout {
                segments: &segments,
                kept_pairs: &kept_pairs,
                children: &children,
                whitespace: &[],
            },
            SegmentScope::Module,
            highlights,
        ))
    }

    /// Where a member moved into another parent, or within a list
    /// (`in_list`), now sits, its body unchanged: the parent's opening line,
    /// in a list the sibling above, the member's first line and the line
    /// after it. A parent shown as a change of its own already places the member,
    /// so the header alone says the move.
    #[allow(clippy::too_many_arguments)]
    fn moved_into_rows(
        &self,
        tags: &Tags,
        entity: &EntityChange,
        entities: &[EntityChange],
        old_text: &[&str],
        new_text: &[&str],
        in_list: bool,
        highlights: Option<&FileSyntax>,
    ) -> Block {
        let (Some(old_span), Some(new_span)) = (&entity.old_span, &entity.new_span) else {
            return Block::default();
        };
        let Some(mut rows) = opener_rows(tags, entities, new_span, old_text, new_text, in_list)
        else {
            return Block::default();
        };
        rows.extend(
            text_line(new_text, new_span.start_line).map(|text| Row::Context {
                text,
                old: old_span.start_line,
                new: new_span.start_line,
                hidden: Vec::new(),
                moved: true,
            }),
        );
        let rest = new_span.end_line - new_span.start_line;
        if rest > 0 {
            rows.push(Row::Elided(rest));
        }
        rows.extend(line_after(tags, new_span.end_line, new_text));
        self.rows(
            tags,
            rows,
            true,
            highlights.map(|syntax| RowHighlights::of(syntax, false)),
        )
    }

    /// The lines of an entity added or deleted whole, `first` the number of
    /// the first, as added or removed rows, between `before` and `after`;
    /// the lines of each of its `members`, shown as entities of their own, as
    /// one `Row::Member` in their place.
    #[allow(clippy::too_many_arguments)]
    fn whole_rows<'text>(
        &self,
        tags: &Tags,
        lines: &[&'text str],
        first: usize,
        entity: &EntityChange,
        entities: &[EntityChange],
        (before, after): (Vec<Row<'text>>, Option<Row<'text>>),
        highlights: Option<RowHighlights<'_>>,
    ) -> Block {
        let change = match entity.change {
            ChangeKind::Deleted => Change::Removed,
            _ => Change::Added,
        };
        let side = change.side();
        let nested = match side {
            Side::New => &entity.nested_lines,
            Side::Old => &entity.old_nested_lines,
        };
        let members = member_labels(&entity.members, entities, side);
        let placed = before.len();
        let mut rows = before;
        for (number, text) in (first..).zip(lines) {
            if !contains_line(nested, number) {
                let (old, new) = match side {
                    Side::New => (None, Some(number)),
                    Side::Old => (Some(number), None),
                };
                rows.push(Row::Changed {
                    change,
                    text,
                    spans: Vec::new(),
                    old,
                    new,
                });
            }
            rows.extend(
                members
                    .iter()
                    .filter(|(start, _)| *start == number)
                    .map(|(_, label)| Row::Member {
                        label,
                        children: &[],
                    }),
            );
        }
        rows.extend(after);
        Block {
            placed,
            ..self.rows(tags, rows, true, highlights)
        }
    }

    /// The row of a line that stays when the entity on it is added or deleted:
    /// the braces of a class around its method.
    fn kept_line_row<'text>(
        tags: &Tags,
        entity: &EntityChange,
        entities: &[EntityChange],
        old_text: &[&'text str],
        new_text: &[&'text str],
        language: Option<Language>,
    ) -> Option<Row<'text>> {
        let side = match entity.change {
            ChangeKind::Deleted => Side::Old,
            ChangeKind::Added => Side::New,
            _ => return None,
        };
        let only_line = |entity: &EntityChange| {
            side.pick(entity.old_span.as_ref(), entity.new_span.as_ref())
                .filter(|span| span.start_line == span.end_line)
                .map(|span| span.start_line)
        };
        let line = only_line(entity)?;
        let name = entity.breadcrumb.last()?;
        let name = language.map_or(name.as_str(), |language| language.written_name(name));
        let (text, other_text) = match side {
            Side::Old => (text_line(old_text, line)?, new_text),
            Side::New => (text_line(new_text, line)?, old_text),
        };
        let lines = tags.lines?;
        let is_other_change =
            |owner: &str| owner != entity.id && entities.iter().any(|other| other.id == owner);
        let row = lines.changed_with(side, line).find_map(|other| {
            let stretch = only_stretch(text, text_line(other_text, other)?, name)?;
            let changed = text.get(stretch.clone())?;
            let (old, new, piece, kept) = match side {
                Side::Old => (
                    line,
                    other,
                    Piece::Removed(changed),
                    lines.row_owner(None, Some(other)),
                ),
                Side::New => (
                    other,
                    line,
                    Piece::Added(changed),
                    lines.row_owner(Some(other), None),
                ),
            };
            if kept.is_some_and(|(owner, _)| is_other_change(owner)) {
                return None;
            }
            Some(Row::Replaced {
                before: text.get(..stretch.start)?,
                pieces: vec![piece, Piece::Unchanged(text.get(stretch.end..)?)],
                old,
                new,
                hidden: Vec::new(),
            })
        })?;
        let alone = !entities
            .iter()
            .any(|other| other.id != entity.id && only_line(other) == Some(line));
        alone.then_some(row)
    }

    #[allow(clippy::too_many_arguments)]
    fn body(
        &self,
        tags: &Tags,
        entity: &EntityChange,
        entities: &[EntityChange],
        plan: Option<&StagePlan>,
        whitespace: &[LinePair],
        old_text: &[&str],
        new_text: &[&str],
        language: Option<Language>,
        highlights: Option<&FileSyntax>,
    ) -> Block {
        // A renamed field is a row of its parent's block: its key's change
        // shows there.
        let is_field = is_field_kind(entity, language);
        let collapse = Collapse {
            renamed: self.options.collapse.renamed && !is_field,
            ..self.options.collapse
        };
        let (old_span, new_span) = (entity.old_span.as_ref(), entity.new_span.as_ref());
        let old_lines = span_lines(old_text, old_span);
        let new_lines = span_lines(new_text, new_span);
        let (old_first, new_first) = (first_line(old_span), first_line(new_span));
        // The span of an entity added or deleted whole, with the lines that it
        // stages next to it.
        let whole_span = |span: Option<&Span>, side: Side| {
            span.map(|span| {
                tags.lines.map_or(span.lines(), |lines| {
                    lines.whole_lines(&entity.id, span, side)
                })
            })
        };
        if let Some(row) = Self::kept_line_row(tags, entity, entities, old_text, new_text, language)
        {
            let highlights = highlights.map(|syntax| RowHighlights::of(syntax, false));
            return self.rows(tags, vec![row], true, highlights);
        }
        match entity.change {
            ChangeKind::Deleted if !collapse.deleted => {
                let lines = whole_span(old_span, Side::Old);
                self.whole_rows(
                    tags,
                    range_lines(old_text, lines.as_ref()),
                    lines.map_or(old_first, |lines| *lines.start()),
                    entity,
                    entities,
                    Default::default(),
                    highlights.map(|syntax| RowHighlights::of(syntax, false)),
                )
            }
            ChangeKind::Deleted => {
                let Some(first) = old_lines.first() else {
                    return Block::default();
                };
                let shown = (old_first..old_first + old_lines.len())
                    .filter(|&line| !contains_line(&entity.old_nested_lines, line))
                    .count();
                let text = match shown {
                    1 => (*first).to_owned(),
                    count => format!("{first} … {count} lines"),
                };
                let mut row = Row::Changed {
                    change: Change::Removed,
                    text: &text,
                    spans: Vec::new(),
                    old: Some(old_first),
                    new: None,
                };
                // A deleted entity has no units, so its header record stages
                // it whole, unless a statement of another entity stages it.
                let stage = self
                    .stage_record_elsewhere(tags, Some(old_first), None)
                    .filter(|_| tags.entity.is_some_and(|tag| tag.inside_statement))
                    .unwrap_or_else(|| self.stage_record(tags, None));
                let indentation = dedent_deep_rows(std::slice::from_mut(&mut row), tags.dedent);
                let (margins, margin) = self.unit_margins(&[], &[None], tags.margin);
                let margin_text = margins.into_iter().next().unwrap_or_default();
                Block {
                    lines: vec![
                        stage
                            + &self.line_records(tags, entity)
                            + &margin_text
                            + &self.row(&row, false),
                    ],
                    runs: Vec::new(),
                    placed: 0,
                    members: Vec::new(),
                    indentation,
                    margin,
                }
            }
            ChangeKind::Added => {
                // A parent git adds is a change shown elsewhere.
                let mut before = new_span
                    .and_then(|span| opener_rows(tags, entities, span, old_text, new_text, false))
                    .unwrap_or_default();
                if !matches!(before.first(), Some(Row::Context { .. })) {
                    before.clear();
                }
                // Rows that place the entity already show what is above it.
                let lines = whole_span(new_span, Side::New).map(|lines| {
                    if before.is_empty() {
                        lines
                    } else {
                        new_first..=*lines.end()
                    }
                });
                let after = lines
                    .as_ref()
                    .filter(|_| !before.is_empty())
                    .and_then(|lines| line_after(tags, *lines.end(), new_text));
                let around = (before, after);
                self.whole_rows(
                    tags,
                    range_lines(new_text, lines.as_ref()),
                    lines.map_or(new_first, |lines| *lines.start()),
                    entity,
                    entities,
                    around,
                    highlights.map(|syntax| RowHighlights::of(syntax, true)),
                )
            }
            ChangeKind::Moved if entity.reparented => self.moved_into_rows(
                tags, entity, entities, old_text, new_text, false, highlights,
            ),
            change if collapse.collapses(change) => Block::default(),
            ChangeKind::Modified
            | ChangeKind::Renamed
            | ChangeKind::Moved
            | ChangeKind::FormattingOnly => {
                if !entity.parse_error
                    && let (Some(lines), Some(old_span), Some(new_span)) =
                        (tags.lines, old_span, new_span)
                    && let Some(block) = self.segment_entity_rows(
                        tags, entity, entities, plan, lines, whitespace, old_span, new_span,
                        old_text, new_text, highlights,
                    )
                {
                    return block;
                }
                let old = Run {
                    lines: old_lines,
                    index: 0,
                    number: old_first,
                };
                let new = Run {
                    lines: new_lines,
                    index: 0,
                    number: new_first,
                };
                let changed_inside = changed_inside(entity, entities, |side, _, span| {
                    side.pick(old_span, new_span)
                        .is_some_and(|outer| encloses(outer, span))
                });
                let unit_of = |old, new| tags.unit_of(old, new);
                let in_two_units = |old, new| {
                    matches!(
                        (unit_of(Some(old), None), unit_of(None, Some(new))),
                        (Some(old_unit), Some(new_unit)) if old_unit != new_unit
                    )
                };
                let (rows, split) = if entity.parse_error {
                    (diff_rows(old, new, &Emphasis::Words), FastSet::default())
                } else {
                    let tokens = &entity.changed_tokens;
                    let mut old_spans = line_spans(&tokens.old, old_span, old_lines);
                    let mut new_spans = line_spans(&tokens.new, new_span, new_lines);
                    mark_hidden_parents(
                        entity,
                        entities,
                        (old_lines, new_lines),
                        (&mut old_spans, &mut new_spans),
                    );
                    let moved = moved_lines(old_lines, &old_spans, new_lines, &new_spans);
                    // A move that staging splits across units shows both ends,
                    // so each unit has its rows. Only a line that occurs once
                    // on each side has ends that can be told apart.
                    let mut split: FastSet<&str> = moved
                        .iter()
                        .filter(|&(_, &once)| once)
                        .map(|(&text, _)| text)
                        .collect();
                    let unit_of_text = |side: Side| -> FastMap<&str, usize> {
                        let (lines, first) = match side {
                            Side::Old => (old_lines, old_first),
                            Side::New => (new_lines, new_first),
                        };
                        (first..)
                            .zip(lines)
                            .map(|(number, line)| (number, line.trim()))
                            .filter(|(_, text)| split.contains(text))
                            .filter_map(|(number, text)| {
                                let unit = match side {
                                    Side::Old => unit_of(Some(number), None),
                                    Side::New => unit_of(None, Some(number)),
                                };
                                Some((text, unit?))
                            })
                            .collect()
                    };
                    let (old_units, new_units) = (unit_of_text(Side::Old), unit_of_text(Side::New));
                    split.retain(|text| old_units.get(text) != new_units.get(text));
                    let moved = moved
                        .into_keys()
                        .filter(|text| !split.contains(text))
                        .collect();
                    let renamed = entity
                        .old_breadcrumb
                        .as_ref()
                        .and_then(|old| old.last())
                        .zip(entity.breadcrumb.last())
                        .filter(|_| is_field && entity.renamed)
                        .map(|(old, new)| (old.as_str(), new.as_str()));
                    let emphasis = Emphasis::Tokens {
                        old: &old_spans,
                        new: &new_spans,
                        moved,
                        renamed,
                    };
                    let rows = match tags.lines {
                        Some(lines) => {
                            rows_with_kept_blanks(lines, old, new, &emphasis, &|row| match *row {
                                Row::Context { text, old, new, .. } => {
                                    split.contains(text.trim()) || in_two_units(old, new)
                                }
                                Row::Replaced { old, new, .. } => in_two_units(old, new),
                                _ => false,
                            })
                        }
                        None => diff_rows(old, new, &emphasis),
                    };
                    (rows, split)
                };
                // A split move is a removal and an addition, wherever the
                // token diff paired its ends; so is a changed or context line
                // whose ends are staged by different units.
                let mut whole = Vec::with_capacity(rows.len());
                for row in rows {
                    match row {
                        Row::Changed {
                            old: Some(old),
                            new: Some(new),
                            ..
                        } if unit_of(Some(old), None) != unit_of(None, Some(new)) => {
                            whole.push(whole_line(Side::Old, old_text, old));
                            whole.push(whole_line(Side::New, new_text, new));
                        }
                        Row::Replaced {
                            old,
                            new,
                            ref hidden,
                            ..
                        } if std::iter::once(&old)
                            .chain(hidden)
                            .any(|&old| unit_of(Some(old), None) != unit_of(None, Some(new))) =>
                        {
                            for &line in std::iter::once(&old).chain(hidden) {
                                whole.push(whole_line(Side::Old, old_text, line));
                            }
                            whole.push(whole_line(Side::New, new_text, new));
                        }
                        Row::Context {
                            text,
                            old,
                            new,
                            hidden,
                            ..
                        } if split.contains(text.trim()) || in_two_units(old, new) => {
                            // The old lines the row stands for, a reflow's
                            // hidden ones too, are drawn as they were.
                            for line in std::iter::once(old).chain(hidden) {
                                insert_removed(&mut whole, old_text, line);
                            }
                            whole.push(whole_line(Side::New, new_text, new));
                        }
                        row => whole.push(row),
                    }
                }
                let relined_end = tags.lines.and_then(|lines| lines.relined_end);
                let rows = mark_relined_end(whole, relined_end);
                let rows = if entity.parse_error {
                    mark_whitespace(rows, old_text, new_text, tags.lines, |_| true)
                } else {
                    rows
                };
                let mut rows = window(
                    rows,
                    self.options.context,
                    (&entity.old_nested_lines, &entity.nested_lines),
                    &changed_inside,
                    tags.lines.filter(|_| self.options.osc1717),
                );
                insert_whitespace_rows(
                    &mut rows,
                    whitespace,
                    old_text,
                    new_text,
                    tags.lines,
                    relined_end,
                );
                // A block whose changes are all its children's is theirs.
                if !changed_inside.is_empty() && !rows.iter().any(Row::is_change) {
                    return Block::default();
                }
                self.rows(
                    tags,
                    rows,
                    true,
                    highlights.map(|syntax| RowHighlights::of(syntax, false)),
                )
            }
        }
    }

    fn render_segments(
        &self,
        tags: &Tags,
        entity: &EntityChange,
        sides: Sides<SegmentSide<'_, '_>>,
        layout: SegmentLayout<'_>,
        scope: SegmentScope,
        highlights: Option<&FileSyntax>,
    ) -> Block {
        let Some(lines) = tags.lines else {
            return Block::default();
        };
        let units = tags.entity.map_or(&[][..], |entity| entity.units);
        let is_module = scope == SegmentScope::Module;
        let SegmentLayout {
            segments,
            kept_pairs,
            children,
            whitespace,
        } = layout;
        let (old_text, new_text) = (sides.old.text, sides.new.text);
        let (old_first, new_first) = (sides.old.first, sides.new.first);
        let new_end = if is_module {
            new_text.len()
        } else {
            entity
                .new_span
                .as_ref()
                .map_or(new_text.len(), |span| span.end_line)
        };
        let in_segment = |line: usize| {
            segments.iter().any(|segment| {
                segment
                    .lines
                    .1
                    .as_ref()
                    .is_some_and(|new| new.contains(&line))
            })
        };
        let covered = |old: Option<usize>, new: Option<usize>| {
            units.iter().any(|unit| unit_contains(unit, old, new))
        };
        let emphasis = Emphasis::Tokens {
            old: sides.old.spans,
            new: sides.new.spans,
            moved: FastSet::default(),
            renamed: None,
        };
        fn run<'a, 'b>(
            text: &'b [&'a str],
            first: usize,
            range: Option<&RangeInclusive<usize>>,
        ) -> Run<'a, 'b> {
            let (start, end) = range.map_or((first, 0), |range| (*range.start(), *range.end()));
            Run {
                lines: text
                    .get(start.saturating_sub(1)..end.min(text.len()))
                    .unwrap_or_default(),
                index: start.saturating_sub(first),
                number: start,
            }
        }
        let own = |line: usize| {
            if is_module {
                entity
                    .new_span
                    .as_ref()
                    .is_some_and(|span| span.lines().contains(&line))
            } else {
                (new_first..=new_end).contains(&line)
            }
        };
        let context = |from: usize, to: usize| {
            (from..to).filter_map(|line| {
                if in_segment(line) || !own(line) {
                    return None;
                }
                let old = lines
                    .old_of(line)
                    .filter(|&old| is_module || !covered(Some(old), None))
                    .or_else(|| {
                        kept_pairs
                            .iter()
                            .find(|&&(_, kept)| kept == line)
                            .map(|&(old, _)| old)
                    })
                    .or_else(|| contains_line(&entity.nested_lines, line).then_some(line))?;
                Some(Row::context(
                    new_text.get(line.checked_sub(1)?).copied()?,
                    old,
                    line,
                ))
            })
        };
        let mut rows = Vec::new();
        let mut relaid: Vec<RangeInclusive<usize>> = Vec::new();
        let mut next = if is_module { 1 } else { new_first };
        let context_end = new_end + 1;
        for segment in segments {
            rows.extend(context(next, segment.at));
            next = next.max(segment.at);
            let (old, new) = &segment.lines;
            let old_run = run(old_text, old_first, old.as_ref());
            let new_run = run(new_text, new_first, new.as_ref());
            if is_module {
                let has_spans = |spans: &[Vec<Range<usize>>], run: &Run| {
                    (0..run.lines.len()).any(|offset| {
                        spans
                            .get(run.index + offset)
                            .is_some_and(|spans| !spans.is_empty())
                    })
                };
                // Lines a unit changes that the token diff paired elsewhere
                // still show as changed.
                let segment_emphasis = if has_spans(sides.old.spans, &old_run)
                    || has_spans(sides.new.spans, &new_run)
                {
                    &emphasis
                } else {
                    relaid.extend(new.clone());
                    &Emphasis::Words
                };
                // Whitespace on a line of code (an entity's line end) shows as
                // that, not as whatever else changed on the line.
                let line_ends = (segment.whitespace && old_run.lines.len() == new_run.lines.len())
                    .then(|| {
                        (old_run.number..)
                            .zip(old_run.lines)
                            .zip((new_run.number..).zip(new_run.lines))
                            .map(|((old, old_line), (new, new_line))| {
                                line_end_row(
                                    old_line,
                                    new_line,
                                    old,
                                    new,
                                    carriage_return(lines, old, new),
                                )
                                .unwrap_or_else(|| Row::context(new_line, old, new))
                            })
                            .collect::<Vec<_>>()
                    });
                rows.extend(
                    line_ends.unwrap_or_else(|| diff_rows(old_run, new_run, segment_emphasis)),
                );
                // A declaration staged apart from its statement has no rows here.
                for child in children {
                    let side_range = match child.side {
                        Side::New => new,
                        Side::Old => old,
                    };
                    if side_range
                        .as_ref()
                        .is_some_and(|range| range.end() + 1 == *child.lines.start())
                    {
                        rows.push(child.row());
                    }
                }
            } else {
                rows.extend(diff_rows(old_run, new_run, &emphasis));
            }
            if let Some(new) = new {
                next = next.max(new.end() + 1);
            }
        }
        rows.extend(context(next, context_end));
        let relined_end = if is_module {
            // A line that moved shows where it was and where it is.
            lines.relined_end.filter(|end| {
                !units.iter().any(|unit| {
                    unit.moved
                        && unit_contains(unit, Some(end.old), None)
                        && unit_contains(unit, None, Some(end.new))
                })
            })
        } else {
            lines.relined_end
        };
        let rows = mark_relined_end(
            unchanged_by_git(rows, lines, kept_pairs, units),
            relined_end,
        );
        let rows = if is_module {
            mark_whitespace(rows, old_text, new_text, Some(lines), |line| {
                contains_line(&relaid, line)
            })
        } else {
            rows
        };
        let mut rows = window(
            rows,
            self.options.context,
            (&entity.old_nested_lines, &entity.nested_lines),
            children,
            tags.lines.filter(|_| self.options.osc1717),
        );
        if !whitespace.is_empty() {
            insert_whitespace_rows(
                &mut rows,
                whitespace,
                old_text,
                new_text,
                tags.lines,
                relined_end,
            );
        }
        if !is_module && !children.is_empty() && !rows.iter().any(Row::is_change) {
            return Block::default();
        }
        self.rows(
            tags,
            rows,
            true,
            highlights.map(|syntax| RowHighlights::of(syntax, false)),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn segment_entity_rows(
        &self,
        tags: &Tags,
        entity: &EntityChange,
        entities: &[EntityChange],
        plan: Option<&StagePlan>,
        lines: &FileLines,
        whitespace: &[LinePair],
        old_span: &Span,
        new_span: &Span,
        old_text: &[&str],
        new_text: &[&str],
        highlights: Option<&FileSyntax>,
    ) -> Option<Block> {
        let units = tags.entity?.units;
        if units.is_empty() {
            return None;
        }
        let (old_first, new_first) = (old_span.start_line, new_span.start_line);
        let old_lines = range_lines(old_text, Some(&old_span.lines()));
        let new_lines = range_lines(new_text, Some(&new_span.lines()));
        let covered = |old: Option<usize>, new: Option<usize>| {
            units.iter().any(|unit| unit_contains(unit, old, new))
        };
        let is_unstaged =
            |line: usize, span: &Span, nested: &[RangeInclusive<usize>], old: bool| {
                let (old_line, new_line) = if old {
                    (Some(line), None)
                } else {
                    (None, Some(line))
                };
                span.lines().contains(&line)
                    && !contains_line(nested, line)
                    && lines.is_changed(old_line, new_line)
                    && !covered(old_line, new_line)
            };
        // Seed kept pairs directly from StagePlan's aligned Kept segments.
        let mut kept_pairs: Vec<(usize, usize)> = plan.map_or_default(|plan| {
            plan.segments(&entity.id)
                .into_iter()
                .filter(|segment| segment.kind == SegmentKind::Kept)
                .filter_map(|segment| {
                    let (old, new) = segment.old_lines.zip(segment.new_lines)?;
                    if old.end_line - old.start_line != new.end_line - new.start_line {
                        return None;
                    }
                    Some(
                        (old.start_line..=old.end_line)
                            .zip(new.start_line..=new.end_line)
                            .filter(|&(old_line, new_line)| {
                                is_unstaged(old_line, old_span, &entity.old_nested_lines, true)
                                    && is_unstaged(new_line, new_span, &entity.nested_lines, false)
                                    && old_text.get(old_line.saturating_sub(1))
                                        == new_text.get(new_line.saturating_sub(1))
                            })
                            .collect::<Vec<_>>(),
                    )
                })
                .flatten()
                .collect()
        });
        let kept_old: FastSet<usize> = kept_pairs.iter().map(|&(old, _)| old).collect();
        let kept_new: FastSet<usize> = kept_pairs.iter().map(|&(_, new)| new).collect();
        let old_unstaged: Vec<usize> = old_span
            .lines()
            .filter(|&line| {
                is_unstaged(line, old_span, &entity.old_nested_lines, true)
                    && old_text
                        .get(line.saturating_sub(1))
                        .is_some_and(|text| has_word(text))
            })
            .collect();
        let mut from = 0;
        for new in new_span.lines().filter(|&line| {
            is_unstaged(line, new_span, &entity.nested_lines, false)
                && new_text
                    .get(line.saturating_sub(1))
                    .is_some_and(|text| has_word(text))
        }) {
            if kept_new.contains(&new) {
                continue;
            }
            let text = new_text.get(new.saturating_sub(1));
            if let Some(offset) = old_unstaged.get(from..).and_then(|rest| {
                rest.iter().position(|&old| {
                    !kept_old.contains(&old) && old_text.get(old.saturating_sub(1)) == text
                })
            }) && let Some(&old) = old_unstaged.get(from + offset)
            {
                kept_pairs.push((old, new));
                from += offset + 1;
            }
        }
        // Extend each kept unstaged line through matching non-blank delimiter
        // lines right below it (such as the `}` closing a swapped `if {}`).
        let mut extended_kept = Vec::new();
        for &(kept_old, kept_new) in &kept_pairs {
            let (mut old, mut new) = (kept_old + 1, kept_new + 1);
            while is_unstaged(old, old_span, &entity.old_nested_lines, true)
                && is_unstaged(new, new_span, &entity.nested_lines, false)
                && let (Some(&old_line), Some(&new_line)) = (
                    old_text.get(old.saturating_sub(1)),
                    new_text.get(new.saturating_sub(1)),
                )
                && !old_line.trim().is_empty()
                && old_line == new_line
            {
                if !kept_pairs.contains(&(old, new)) {
                    extended_kept.push((old, new));
                }
                old += 1;
                new += 1;
            }
        }
        kept_pairs.extend(extended_kept);
        let in_kept = |old: Option<usize>, new: Option<usize>| {
            kept_pairs
                .iter()
                .any(|&(kept_old, kept_new)| old == Some(kept_old) || new == Some(kept_new))
        };
        let has_uncovered = |span: &Span, nested: &[RangeInclusive<usize>], old: bool| {
            span.lines().any(|line| {
                let (old_line, new_line) = if old {
                    (Some(line), None)
                } else {
                    (None, Some(line))
                };
                is_unstaged(line, span, nested, old) && !in_kept(old_line, new_line)
            })
        };
        // Only take the segment-driven path when units and kept unstaged
        // lines (plus their matching trailing delimiters) cover every line
        // git changed inside the entity.
        if has_uncovered(old_span, &entity.old_nested_lines, true)
            || has_uncovered(new_span, &entity.nested_lines, false)
        {
            return None;
        }
        let changed_inside = changed_inside(entity, entities, |side, _, span| {
            side.pick(Some(old_span), Some(new_span))
                .is_some_and(|outer| encloses(outer, span))
        });
        let mut segments: Vec<SegmentRun> = units
            .iter()
            .flat_map(|unit| {
                let (old, new) = unit.lines();
                if unit.moved {
                    vec![(old, None), (None, new)]
                } else {
                    vec![(old, new)]
                }
            })
            .filter(|(old, new)| old.is_some() || new.is_some())
            .map(|(old, new)| {
                let at = new.as_ref().map_or_else(
                    || {
                        old.as_ref()
                            .map_or(new_first, |old| lines.new_of(*old.start()))
                    },
                    |new| *new.start(),
                );
                SegmentRun {
                    at,
                    lines: (old, new),
                    whitespace: false,
                }
            })
            .collect();
        // Deleted child entities live only on `Side::Old`; adding a run for
        // any uncovered one lets `window()` place its `Row::Member` marker.
        for child in changed_inside
            .iter()
            .filter(|child| child.side == Side::Old)
        {
            let covered_by_segment = segments.iter().any(|segment| {
                segment.lines.0.as_ref().is_some_and(|old| {
                    old.start() <= child.lines.start() && child.lines.end() <= old.end()
                })
            });
            if !covered_by_segment {
                segments.push(SegmentRun {
                    at: lines.new_of(*child.lines.start()),
                    lines: (Some(child.lines.clone()), None),
                    whitespace: false,
                });
            }
        }
        segments.sort_by_key(|segment| (segment.at, segment.lines.1.is_some()));
        let tokens = &entity.changed_tokens;
        let mut old_spans = line_spans(&tokens.old, Some(old_span), old_lines);
        let mut new_spans = line_spans(&tokens.new, Some(new_span), new_lines);
        mark_hidden_parents(
            entity,
            entities,
            (old_lines, new_lines),
            (&mut old_spans, &mut new_spans),
        );
        Some(self.render_segments(
            tags,
            entity,
            Sides {
                old: SegmentSide {
                    text: old_text,
                    first: old_first,
                    spans: &old_spans,
                },
                new: SegmentSide {
                    text: new_text,
                    first: new_first,
                    spans: &new_spans,
                },
            },
            SegmentLayout {
                segments: &segments,
                kept_pairs: &kept_pairs,
                children: &changed_inside,
                whitespace,
            },
            SegmentScope::Entity,
            highlights,
        ))
    }
}

fn insert_whitespace_rows<'t>(
    rows: &mut Vec<Row<'t>>,
    whitespace: &[LinePair],
    old_text: &[&'t str],
    new_text: &[&'t str],
    lines: Option<&FileLines>,
    relined_end: Option<RelinedEnd>,
) {
    let whitespace_rows = whitespace
        .iter()
        .flat_map(|(old, new)| [(old, Change::Removed), (new, Change::Added)])
        .flat_map(|(range, change)| {
            let removed = change == Change::Removed;
            range
                .iter()
                .flat_map(Clone::clone)
                .map(move |line| Row::Changed {
                    change,
                    text: if removed { old_text } else { new_text }
                        .get(line.wrapping_sub(1))
                        .copied()
                        .unwrap_or_default(),
                    spans: Vec::new(),
                    old: removed.then_some(line),
                    new: (!removed).then_some(line),
                })
        })
        .collect();
    for row in mark_relined_end(whitespace_rows, relined_end) {
        let at = row_position(&row, lines);
        let before = rows
            .iter()
            .position(|other| row_position(other, lines) > at)
            .unwrap_or(rows.len());
        rows.insert(before, row);
    }
}

struct SegmentSide<'a, 't> {
    text: &'a [&'t str],
    first: usize,
    spans: &'a [Vec<Range<usize>>],
}

struct SegmentLayout<'a> {
    segments: &'a [SegmentRun],
    kept_pairs: &'a [(usize, usize)],
    children: &'a [Inside],
    whitespace: &'a [LinePair],
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SegmentScope {
    Module,
    Entity,
}

struct SegmentRun {
    at: usize,
    lines: LinePair,
    whitespace: bool,
}

/// The rows that place an entity under its parent: the parent's opening
/// line, the nearest line above that is less indented (past the `where` and
/// `{` lines that can follow a header), and `⋯` to the entity. Context where
/// git keeps it, `+` where git adds it; none where the gap holds lines git
/// changes, as `⋯` calls them unchanged. `None` where a parent added whole
/// already places the entity. `with_sibling`: the first line of the sibling
/// above shows too.
fn opener_rows<'a>(
    tags: &Tags,
    entities: &[EntityChange],
    span: &Span,
    old_text: &[&str],
    new_text: &[&'a str],
    with_sibling: bool,
) -> Option<Vec<Row<'a>>> {
    // A line that git takes for another's, although nothing stages it, is as
    // unchanged as one that git keeps.
    let old_of = |new: usize| {
        let lines = tags.lines?;
        lines.old_of(new).or_else(|| {
            let text = text_line(new_text, new).filter(|_| lines.is_stray(None, Some(new)))?;
            (1..=old_text.len()).find(|&old| {
                text_line(old_text, old) == Some(text) && lines.is_stray(Some(old), None)
            })
        })
    };
    let indent = |text: &str| text.len() - text.trim_start().len();
    let member_indent = text_line(new_text, span.start_line).map_or(0, indent);
    let opener = (1..span.start_line).rev().find_map(|line| {
        text_line(new_text, line)
            .filter(|text| {
                let trimmed = text.trim();
                !trimmed.is_empty()
                    && indent(text) < member_indent
                    && !trimmed.starts_with('{')
                    && trimmed != "where"
            })
            .map(|text| (line, text))
    });
    let added_whole = |line: usize| {
        entities.iter().any(|other| {
            other.change == ChangeKind::Added
                && other
                    .new_span
                    .as_ref()
                    .is_some_and(|span| span.lines().contains(&line))
        })
    };
    if opener.is_some_and(|(line, _)| old_of(line).is_none() && added_whole(line)) {
        return None;
    }
    let sibling = (opener.map_or(0, |(line, _)| line) + 1..span.start_line)
        .rev()
        .find(|&line| {
            with_sibling
                && text_line(new_text, line)
                    .is_some_and(|text| indent(text) == member_indent && has_word(text))
        });
    let mut rows = Vec::new();
    // At the top level nothing opens the list.
    let first = opener.or_else(|| {
        let line = sibling?;
        Some((line, text_line(new_text, line)?))
    });
    // Blank lines that came with the entity aside.
    if let Some((line, text)) = first.filter(|(line, _)| {
        tags.lines.is_some()
            && (line + 1..span.start_line).all(|gap| {
                old_of(gap).is_some()
                    || text_line(new_text, gap).is_some_and(|text| text.trim().is_empty())
            })
    }) {
        rows.push(match old_of(line) {
            Some(old) => Row::context(text, old, line),
            None => Row::Changed {
                change: Change::Added,
                text,
                spans: Vec::new(),
                old: None,
                new: Some(line),
            },
        });
        let mut kept = 0;
        for gap in line + 1..span.start_line {
            let old = old_of(gap);
            if old.is_some() && sibling != Some(gap) {
                kept += 1;
                continue;
            }
            if kept > 0 {
                rows.push(Row::Elided(std::mem::take(&mut kept)));
            }
            rows.extend(text_line(new_text, gap).map(|text| match old {
                Some(old) => Row::context(text, old, gap),
                None => Row::Changed {
                    change: Change::Added,
                    text,
                    spans: Vec::new(),
                    old: None,
                    new: Some(gap),
                },
            }));
        }
        if kept > 0 {
            rows.push(Row::Elided(kept));
        }
    }
    Some(rows)
}

/// The line after `last`, as context, where git keeps it, unless it is blank
/// or only opens the next sibling (`{` of an array's next object).
fn line_after<'a>(tags: &Tags, last: usize, new_text: &[&'a str]) -> Option<Row<'a>> {
    let after = last + 1;
    let text = text_line(new_text, after).filter(|text| {
        let trimmed = text.trim();
        !trimmed.is_empty() && !trimmed.chars().all(|character| "{[(".contains(character))
    })?;
    let old = tags.lines.and_then(|lines| lines.old_of(after))?;
    Some(Row::context(text, old, after))
}

fn state(status: FileStatus) -> &'static str {
    match status {
        FileStatus::Added => " · new file",
        FileStatus::Deleted => " · deleted file",
        FileStatus::Modified | FileStatus::Renamed => "",
    }
}

fn first_line(span: Option<&Span>) -> usize {
    span.map_or(1, |span| span.start_line)
}

/// Where a highlight starting at `start` should begin. One that opens with
/// an operator takes in the whitespace before it, so `{+ + x+}` is not read as
/// `{++ x+}`; indentation and a previous highlight's edge are left alone.
fn start_after_operator_gap(text: &str, cursor: usize, start: usize) -> usize {
    let opens_with_operator = text
        .get(start..)
        .and_then(|rest| rest.chars().next())
        .is_some_and(|first| {
            !first.is_alphanumeric() && !first.is_whitespace() && !"_\"'`([{<".contains(first)
        });
    let before = text.get(cursor..start).unwrap_or_default();
    let trimmed = before.trim_end_matches([' ', '\t']);
    if opens_with_operator && trimmed.len() < before.len() && !trimmed.trim().is_empty() {
        cursor + trimmed.len()
    } else {
        start
    }
}

/// The marked bytes of each line.
type LineSpans = [Vec<Range<usize>>];

/// Marks every changed word on the first and last line of an entity where a
/// parent has code too, if the parent has a syntax error: it is a line diff
/// then, which leaves such a line to the entity.
fn mark_hidden_parents(
    entity: &EntityChange,
    entities: &[EntityChange],
    (old_lines, new_lines): (&[&str], &[&str]),
    (old_spans, new_spans): (&mut LineSpans, &mut LineSpans),
) {
    let Some(span) = &entity.new_span else {
        return;
    };
    let shared = |line: usize| {
        entities.iter().any(|parent| {
            parent.parse_error
                && !contains_line(&parent.nested_lines, line)
                && parent
                    .new_span
                    .as_ref()
                    .is_some_and(|outer| encloses(outer, span))
        })
    };
    let last_index = |lines: &[&str]| lines.len().saturating_sub(1);
    let first = shared(span.start_line).then_some((0, 0));
    let last = shared(span.end_line).then(|| (last_index(old_lines), last_index(new_lines)));
    for (old, new) in first.into_iter().chain(last) {
        if let (Some(old_line), Some(new_line), Some(old_marks), Some(new_marks)) = (
            old_lines.get(old),
            new_lines.get(new),
            old_spans.get_mut(old),
            new_spans.get_mut(new),
        ) {
            (*old_marks, *new_marks) = word_spans(old_line, new_line);
        }
    }
}

/// Changed byte ranges per line of an entity, from token ranges.
fn line_spans(
    ranges: &[TokenRange],
    span: Option<&Span>,
    lines: &[&str],
) -> Vec<Vec<Range<usize>>> {
    let mut spans = vec![Vec::new(); lines.len()];
    let Some(span) = span else {
        return spans;
    };
    for range in ranges {
        for line in range.start_line.max(span.start_line)..=range.end_line {
            let index = line - span.start_line;
            let text = lines.get(index).copied().unwrap_or_default();
            let length = text.len();
            // A range spanning lines takes the whitespace between its
            // tokens, but a line's indentation is no part of its change.
            let start = if line == range.start_line {
                range.start_column
            } else {
                length - text.trim_start().len()
            };
            let end = if line == range.end_line {
                range.end_column
            } else {
                length
            };
            if let Some(slot) = spans.get_mut(index) {
                slot.push(start.min(end)..end);
            }
        }
    }
    spans
}

fn span_label(lines: &RangeInclusive<usize>) -> String {
    if lines.start() == lines.end() {
        format!("L{}", lines.start())
    } else {
        format!("L{}–{}", lines.start(), lines.end())
    }
}

fn symbol(change: ChangeKind, icons: Icons) -> char {
    // Octicons where a `diff-*` icon exists; none says "moved".
    let (plain, nerd) = match change {
        ChangeKind::Added => ('+', '\u{f457}'),
        ChangeKind::Deleted => ('−', '\u{f458}'),
        ChangeKind::Modified => ('*', '\u{f459}'),
        ChangeKind::Renamed => ('→', '\u{f45a}'),
        ChangeKind::Moved => ('↕', '\u{f443}'),
        ChangeKind::FormattingOnly => ('≡', '\u{f474}'),
    };
    match icons {
        Icons::Plain => plain,
        Icons::Nerd => nerd,
    }
}

/// The spans of a file's changed entities on one side, to tell which span
/// holds another: encloses it without being the same span.
struct Holders {
    /// `(start, end)` of each span, ascending.
    spans: Vec<(usize, usize)>,
    /// The soonest end of the spans from each one on.
    soonest_end: Vec<usize>,
}

impl Holders {
    fn new<'a>(spans: impl Iterator<Item = &'a Span>) -> Self {
        let mut spans: Vec<(usize, usize)> =
            spans.map(|span| (span.start_byte, span.end_byte)).collect();
        spans.sort_unstable();
        let mut soonest_end: Vec<usize> = spans
            .iter()
            .rev()
            .scan(usize::MAX, |soonest, &(_, end)| {
                *soonest = end.min(*soonest);
                Some(*soonest)
            })
            .collect();
        soonest_end.reverse();
        Self { spans, soonest_end }
    }

    /// Whether another span lies within `outer`: one that starts with it and
    /// ends sooner (the first such span ends soonest), or one that starts
    /// after it and ends by its end.
    fn holds(&self, outer: Option<&Span>) -> bool {
        semdiff_staging::work::did(semdiff_staging::work::Work::HoldsChanges);
        let Some(&Span {
            start_byte: start,
            end_byte: end,
            ..
        }) = outer
        else {
            return false;
        };
        let starting_with = self.spans.partition_point(|&(other, _)| other < start);
        let starting_after = self.spans.partition_point(|&(other, _)| other <= start);
        self.spans
            .get(starting_with)
            .is_some_and(|&(other, other_end)| other == start && other_end < end)
            || self
                .soonest_end
                .get(starting_after)
                .is_some_and(|&soonest| soonest <= end)
    }
}

/// Whether the entity's kind is one of `LanguageInfo::field_kinds`.
fn is_field_kind(entity: &EntityChange, language: Option<Language>) -> bool {
    language.is_some_and(|language| language.info().field_kinds.contains(&entity.kind.as_str()))
}

/// Whether the entity only moved among siblings whose order counts: the
/// entries of a list, a block that `LanguageInfo::container_key` names (a
/// menu's buttons), or any of a language's where `siblings_override`.
fn moved_in_list(entity: &EntityChange, language: Option<Language>) -> bool {
    entity.change == ChangeKind::Moved
        && !entity.reparented
        && language.is_some_and(|language| {
            language.info().siblings_override
                || language.info().container_key.is_some_and(|key| {
                    parent_id(entity).and_then(|parent| parent.rsplit("::").next()) == Some(key)
                })
        })
}

/// The id of the entity `entity`'s id is built on.
fn parent_id(entity: &EntityChange) -> Option<&str> {
    entity.id.rsplit_once("::").map(|(parent, _)| parent)
}

/// The breadcrumb of the entity's parent: an array item is an index on its
/// array's name (`include[1]`), not a name after it.
fn parent_breadcrumb(entity: &EntityChange) -> Vec<String> {
    let Some((name, parent)) = entity.breadcrumb.split_last() else {
        return Vec::new();
    };
    let array = (entity.kind == "item")
        .then(|| name.rsplit_once('[').map(|(array, _)| array))
        .flatten()
        .filter(|array| !array.is_empty());
    parent
        .iter()
        .cloned()
        .chain(array.map(str::to_owned))
        .collect()
}

fn blank_between(lines: &[&str], previous: &Span, next: &Span) -> bool {
    next.start_line > previous.end_line
        && lines
            .get(previous.end_line..next.start_line - 1)
            .is_some_and(|gap| gap.iter().all(|line| line.trim().is_empty()))
}

/// The parents of changed fields (`LanguageInfo::field_kinds`) with no
/// changed entity around them, two or more fields to a parent, to show the
/// fields in one block: unchanged, spanning the fields' new lines.
fn field_groups(
    entities: &[EntityChange],
    module: &str,
    is_field: impl Fn(&EntityChange) -> bool,
    start: impl Fn(&EntityChange) -> Option<usize>,
) -> Vec<EntityChange> {
    let mut groups: Vec<(&str, Vec<&EntityChange>)> = Vec::new();
    for entity in entities.iter().filter(|entity| is_field(entity)) {
        // The path and the parent's name at least.
        let Some(parent) = parent_id(entity).filter(|_| parent_breadcrumb(entity).len() > 1) else {
            continue;
        };
        let changed_around = entities
            .iter()
            .any(|other| other.id != module && is_id_inside(&entity.id, &other.id));
        if changed_around {
            continue;
        }
        match groups.iter_mut().find(|(id, _)| *id == parent) {
            Some((_, fields)) => fields.push(entity),
            None => groups.push((parent, vec![entity])),
        }
    }
    groups
        .into_iter()
        .filter(|(_, fields)| fields.len() > 1)
        .map(|(id, fields)| {
            let first = fields.iter().filter_map(|field| start(field)).min();
            let last = fields
                .iter()
                .filter_map(|field| {
                    field
                        .new_span
                        .as_ref()
                        .map(|span| span.end_line)
                        .or_else(|| start(field))
                })
                .max();
            let breadcrumb = fields
                .first()
                .map_or_else(Vec::new, |field| parent_breadcrumb(field));
            EntityChange {
                id: id.to_owned(),
                old_id: None,
                kind: String::new(),
                change: ChangeKind::Modified,
                renamed: false,
                moved: false,
                reparented: false,
                formatting_only: None,
                parse_error: false,
                breadcrumb,
                old_breadcrumb: None,
                old_span: None,
                new_span: first.zip(last).map(|(first, last)| Span {
                    start_line: first,
                    end_line: last.max(first),
                    start_byte: 0,
                    end_byte: 0,
                }),
                changed_tokens: ChangedTokens::default(),
                nested_lines: Vec::new(),
                old_nested_lines: Vec::new(),
                members: Vec::new(),
            }
        })
        .collect()
}

/// `line` two columns further in (a nested block's, so its extent shows),
/// after the OSC records it starts with.
fn indented(line: &str) -> String {
    let mut at = 0;
    while let Some(rest) = line.get(at..)
        && rest.starts_with("\x1b]")
        && let Some(end) = rest.find('\x07')
    {
        at += end + 1;
    }
    let (records, shown) = line.split_at_checked(at).unwrap_or(("", line));
    format!("{records}  {shown}")
}

/// `row` as the terminal shows it, without colours or OSC records.
fn visible_text(row: &str) -> String {
    let mut text = String::new();
    let mut rest = row;
    while let Some(start) = rest.find('\x1b') {
        text.push_str(&rest[..start]);
        let tail = &rest[start + 1..];
        rest = match tail.strip_prefix(']') {
            Some(record) => record.find('\x07').map_or("", |end| &record[end + 1..]),
            None => tail
                .find(|character: char| character.is_ascii_alphabetic())
                .map_or("", |end| &tail[end + 1..]),
        };
    }
    text.push_str(rest);
    text
}

/// Whether a row of `body` up to the one after its `comment_lines` names
/// `name`, unless a `⋯` row hides the lines before it.
fn first_rows_name(body: &[String], comment_lines: usize, name: &str) -> bool {
    body.iter()
        .map(|row| visible_text(row))
        .take(comment_lines + 1)
        .take_while(|text| !text.trim_start().starts_with('⋯'))
        .any(|text| !occurrences(text.as_bytes(), name).is_empty())
}

/// How many lines at the start of the entity's span (old for a deleted one)
/// are the comments above it.
fn leading_comment_lines(
    entity: &EntityChange,
    old_lines: &[&str],
    new_lines: &[&str],
    comments: Comments,
) -> usize {
    let (lines, span) = match entity.change {
        ChangeKind::Deleted => (old_lines, entity.old_span.as_ref()),
        _ => (new_lines, entity.new_span.as_ref()),
    };
    let mut in_block = false;
    span_lines(lines, span)
        .iter()
        .take_while(|line| {
            let text = line.trim();
            let opens_block = comments.opens_block(text);
            let comment = in_block || opens_block || text.starts_with(comments.line);
            if in_block || opens_block {
                in_block = !comments.closes_block(text);
            }
            comment
        })
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_spanning_lines_leaves_out_their_indentation() {
        let span = Span {
            start_line: 1,
            end_line: 3,
            start_byte: 0,
            end_byte: 0,
        };
        let range = |start_line, start_column, end_line, end_column| TokenRange {
            start_byte: 0,
            end_byte: 0,
            start_line,
            start_column,
            end_line,
            end_column,
        };
        let lines = ["  x(1, 2);", "  start(c);", "  }"];
        let spans = line_spans(
            &[range(1, 5, 2, 9), range(2, 11, 3, 0)],
            Some(&span),
            &lines,
        );
        let counts: Vec<usize> = spans.iter().map(Vec::len).collect();
        assert_eq!(counts, [1, 2, 1]);
        assert_eq!(spans.concat(), [5..10, 2..9, 11..11, 0..0]);
    }

    #[test]
    fn kept_line_row_uses_the_languages_written_name() {
        let old = r#"<div><section id="cart"></section><p>ok</p></div>
"#;
        let new = "<div><p>ok</p></div>\n";
        let languages = semdiff_core::Languages::new(semdiff_languages::ALL);
        let side = |text: &str| Some(("index.html".to_owned(), text.as_bytes().to_vec()));
        let output =
            crate::render_contents(&languages, side(old), side(new), &RenderOptions::default());
        assert!(
            output.contains(r#"~ <div>[-<section id="cart"></section>-]<p>ok</p></div>"#),
            "expected inline removal of section#cart, got:\n{output}"
        );
    }
}
