//! Rows as text, with the colours of the theme and of the syntax.

use std::ops::Range;

use crate::render::highlight::{FileHighlights, Highlight};
use crate::render::replace::{added_first, has_markers};
use crate::render::rows::{Change, Piece, Row};
use crate::render::style::{BOLD, DEFAULT_FOREGROUND, DIM, LOST_FOREGROUND, SyntaxMode};
use crate::render::{Renderer, start_after_operator_gap};
use semdiff_core::model::FileStatus;
use semdiff_core::report::FileChange;
use semdiff_staging::{Side, StagePlan};

/// New-side syntax highlights for a file (kept as a wrapper so `SyntaxMode::All`
/// can still tint deleted files without a new side).
pub(super) struct FileSyntax<'a> {
    new: Option<FileHighlights<'a>>,
}

/// Syntax highlighting applied to a block's rows: dimmed on context lines,
/// default-background on entire new files / added entities (`whole_added`),
/// and, with `SyntaxMode::All`, subtle red/green backgrounds on changed lines
/// (syntax foregrounds on added lines and monochrome text on removed lines).
#[derive(Clone, Copy)]
pub(super) struct RowHighlights<'a> {
    pub(super) new: Option<&'a FileHighlights<'a>>,
    pub(super) whole_added: bool,
}

impl<'a> RowHighlights<'a> {
    pub(super) fn of(syntax: &'a FileSyntax<'a>, whole_added: bool) -> Self {
        Self {
            new: syntax.new.as_ref(),
            whole_added,
        }
    }
}

impl Renderer<'_> {
    pub(super) fn paint(&self, style: &str, text: &str) -> String {
        if self.options.color {
            format!("\x1b[{style}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }

    /// `moved`: a changed row of a block that moved, marked `‹` where it
    /// was and `›` where it is.
    pub(super) fn row(&self, row: &Row, moved: bool) -> String {
        match row {
            Row::Context {
                text, moved: true, ..
            } => self.marked(Change::Added, true, text, &[]),
            Row::Context { text, .. } => self.paint(DIM, &format!("  {text}")),
            Row::Elided(count) => {
                let noun = if *count == 1 { "line" } else { "lines" };
                self.paint(DIM, &format!("  ⋯ {count} unchanged {noun}"))
            }
            Row::Member { label, .. } => self.paint(DIM, &format!("  ⋯ {label}")),
            Row::Changed {
                change,
                text,
                spans,
                ..
            } => self.marked(*change, moved, text, spans),
            Row::Replaced { before, pieces, .. } => self.replaced(before, pieces),
        }
    }

    /// The colour of the `~` of a line drawn from `pieces`. A joined line can
    /// have pieces of one side only.
    fn replaced_marker_foreground(&self, pieces: &[Piece]) -> &str {
        let lost = pieces
            .iter()
            .any(|piece| matches!(piece, Piece::Removed(_)));
        let gained = pieces.iter().any(|piece| matches!(piece, Piece::Added(_)));
        match (lost, gained) {
            (true, true) => &self.palette.mixed,
            (true, false) => &self.palette.removed.foreground,
            (false, _) => &self.palette.added.foreground,
        }
    }

    /// Neutral tint, like a loss-only line: neither colour dominates.
    fn replaced(&self, before: &str, pieces: &[Piece]) -> String {
        if !self.options.color {
            let mut line = format!("~ {before}");
            for piece in added_first(pieces) {
                match piece {
                    Piece::Unchanged(text) => line.push_str(text),
                    Piece::Removed(text) => line.push_str(&format!("[-{text}-]")),
                    Piece::Added(text) => line.push_str(&format!("{{+{text}+}}")),
                }
            }
            return line;
        }
        let palette = &self.palette;
        let rest = palette.spanned_foreground(LOST_FOREGROUND);
        let marker_foreground = self.replaced_marker_foreground(pieces);
        let mut line = format!("\x1b[{marker_foreground}m~\x1b[{rest}m {before}");
        let mut struck = false;
        // A foreground cannot show whitespace, so a span of it has its
        // background either way, which the next piece then clears.
        let mut background = false;
        for piece in added_first(pieces) {
            let (tint, text) = match piece {
                Piece::Unchanged(text) => (None, text),
                Piece::Removed(text) => (Some(&palette.removed), text),
                Piece::Added(text) => (Some(&palette.added), text),
            };
            let whitespace = tint.filter(|_| text.trim().is_empty() && !palette.span_background);
            let start = match (whitespace, tint) {
                (Some(tint), _) => tint.emphasis.to_string(),
                (None, Some(tint)) => palette.span_start(tint).to_owned(),
                (None, None) => palette.span_end(rest).to_owned(),
            };
            let start = if background && whitespace.is_none() {
                format!("49;{start}")
            } else {
                start
            };
            background = whitespace.is_some();
            let strike = match (struck, matches!(piece, Piece::Removed(_))) {
                (false, true) => ";9",
                (true, false) => ";29",
                _ => "",
            };
            struck = matches!(piece, Piece::Removed(_));
            line.push_str(&format!("\x1b[{start}{strike}m{text}"));
        }
        line.push_str("\x1b[0m");
        line
    }

    fn marked(&self, change: Change, moved: bool, text: &str, spans: &[Range<usize>]) -> String {
        let palette = &self.palette;
        let (marker, tint) = match (moved, change.side()) {
            (true, Side::Old) => ('‹', &palette.moved_from),
            (true, Side::New) => ('›', &palette.moved_to),
            (false, Side::Old) => (change.marker(), &palette.removed),
            (false, Side::New) => (change.marker(), &palette.added),
        };
        // The line's foreground and that of the rest of it when it has spans.
        let foregrounds = self.options.color.then(|| {
            let line = if change == Change::Lost {
                LOST_FOREGROUND
            } else {
                &tint.foreground
            };
            (line, self.palette.spanned_foreground(line))
        });
        let (open, close) = if let Some((_, rest)) = foregrounds {
            let (strike_on, strike_off) = if change == Change::Lost {
                (";9", ";29")
            } else {
                ("", "")
            };
            (
                format!("\x1b[{}{strike_on}m", self.palette.span_start(tint)),
                format!("\x1b[{}{strike_off}m", self.palette.span_end(rest)),
            )
        } else if change.side() == Side::Old {
            ("[-".to_owned(), "-]".to_owned())
        } else {
            ("{+".to_owned(), "+}".to_owned())
        };
        let spans = if foregrounds.is_none() && has_markers(text) {
            &[]
        } else {
            spans
        };
        let mut body = String::new();
        let mut cursor = 0;
        let mut painted = false;
        for span in spans {
            let start = span.start.max(cursor).min(text.len());
            let end = span.end.min(text.len());
            if start >= end {
                continue;
            }
            let start = start_after_operator_gap(text, cursor, start);
            body.push_str(text.get(cursor..start).unwrap_or_default());
            let span_text = text.get(start..end).unwrap_or_default();
            // As in `replaced`, a foreground cannot show whitespace.
            if foregrounds.is_some() && !palette.span_background && span_text.trim().is_empty() {
                body.push_str(&format!(
                    "\x1b[{}m{span_text}\x1b[49m{close}",
                    tint.emphasis
                ));
            } else {
                body.push_str(&open);
                body.push_str(span_text);
                body.push_str(&close);
            }
            painted = true;
            cursor = end;
        }
        body.push_str(text.get(cursor..).unwrap_or_default());
        match foregrounds {
            Some((line, rest)) => {
                let marker_foreground = if change == Change::Lost && !moved {
                    &tint.foreground
                } else {
                    line
                };
                let body_foreground = if painted { rest } else { line };
                if marker_foreground == body_foreground {
                    format!("\x1b[{line}m{marker} {body}\x1b[0m")
                } else {
                    format!(
                        "\x1b[{marker_foreground}m{marker}\x1b[{body_foreground}m {body}\x1b[0m"
                    )
                }
            }
            None => format!("{marker} {body}"),
        }
    }

    pub(super) fn highlighted_line(
        &self,
        prefix: &str,
        text: &str,
        line_number: usize,
        highlights: &FileHighlights,
        dim: bool,
    ) -> String {
        if text.is_empty() {
            if dim {
                return format!("\x1b[{DIM}m  \x1b[0m");
            }
            return format!("\x1b[{}m+ \x1b[0m", self.palette.added.foreground);
        }
        let Some((original_len, spans)) = highlights.line(line_number) else {
            return format!("{prefix}{text}\x1b[0m");
        };
        let reset = |previous: Highlight| {
            if dim && previous == Highlight::Strong {
                // `22` clears both bold and dim, so re-enable dim right after.
                "22;2"
            } else {
                previous.reset_sgr()
            }
        };
        let removed = original_len.saturating_sub(text.len());
        let mut line = prefix.to_owned();
        let mut cursor = 0;
        let mut active: Option<Highlight> = None;
        for (span, style) in spans {
            let start = span
                .start
                .saturating_sub(removed)
                .max(cursor)
                .min(text.len());
            let end = span.end.saturating_sub(removed).min(text.len());
            if start >= end {
                continue;
            }
            if cursor < start {
                if let Some(previous) = active.take() {
                    line.push_str(&format!("\x1b[{}m", reset(previous)));
                }
                line.push_str(text.get(cursor..start).unwrap_or_default());
            }
            if active != Some(*style) {
                match active {
                    Some(previous) if previous.is_attribute() || style.is_attribute() => {
                        line.push_str(&format!(
                            "\x1b[{};{}m",
                            reset(previous),
                            style.sgr(self.options.theme)
                        ));
                    }
                    _ => line.push_str(&format!("\x1b[{}m", style.sgr(self.options.theme))),
                }
                active = Some(*style);
            }
            line.push_str(text.get(start..end).unwrap_or_default());
            cursor = end;
        }
        if cursor < text.len() {
            if let Some(previous) = active {
                line.push_str(&format!("\x1b[{}m", reset(previous)));
            }
            line.push_str(text.get(cursor..).unwrap_or_default());
        }
        line.push_str("\x1b[0m");
        line
    }

    /// Renders a changed line (`-`, `+`, or `~` gain/loss) with red/green
    /// backgrounds (`SyntaxMode::All`), applying syntax foregrounds on added
    /// lines and monochrome text on removed lines. With `SyntaxMode::Faded`,
    /// added lines show only the green `+` over syntax highlighting, removed
    /// lines are faded red with strikethrough and no background, and `~`
    /// gain/loss lines dim unchanged syntax around bright green / faded red+strike
    /// changed spans.
    pub(super) fn highlighted_changed(
        &self,
        change: Change,
        text: &str,
        spans: &[Range<usize>],
        highlights: Option<(&FileHighlights, usize)>,
    ) -> String {
        if self.options.syntax == SyntaxMode::Faded {
            match change {
                Change::Added => {
                    let marker_fg = &self.palette.added.foreground;
                    let prefix = format!("\x1b[{marker_fg}m+\x1b[{DEFAULT_FOREGROUND}m ");
                    return match highlights {
                        Some((file, line_number)) => {
                            self.highlighted_line(&prefix, text, line_number, file, false)
                        }
                        None => format!("{prefix}{text}\x1b[0m"),
                    };
                }
                Change::Removed => {
                    let marker_fg = &self.palette.removed.foreground;
                    let content_start = text
                        .find(|character: char| !character.is_whitespace())
                        .unwrap_or(text.len());
                    if content_start == text.len() {
                        return format!("\x1b[{marker_fg}m-\x1b[0m");
                    }
                    let (indent, rest) = text.split_at(content_start);
                    return format!(
                        "\x1b[{marker_fg}m-\x1b[{DEFAULT_FOREGROUND}m {indent}\x1b[{DIM};{marker_fg};9m{rest}\x1b[0m"
                    );
                }
                Change::Gained | Change::Lost => {
                    return self.dim_inline_changed(change, text, spans, highlights);
                }
            }
        }
        let marker = change.marker();
        let (marker_fg, line_bg, token_bg) = match change {
            Change::Removed => (
                &*self.palette.removed.foreground,
                Some(&*self.palette.syntax_bg.removed_line),
                &*self.palette.syntax_bg.removed_token,
            ),
            Change::Added => (
                &*self.palette.added.foreground,
                Some(&*self.palette.syntax_bg.added_line),
                &*self.palette.syntax_bg.added_token,
            ),
            Change::Gained => (
                &*self.palette.added.foreground,
                None,
                &*self.palette.syntax_bg.added_token,
            ),
            Change::Lost => (
                &*self.palette.removed.foreground,
                None,
                &*self.palette.syntax_bg.removed_token,
            ),
        };
        let mut line = match line_bg {
            Some(bg) => format!("\x1b[{bg};{marker_fg}m{marker}\x1b[{DEFAULT_FOREGROUND}m "),
            None => format!("\x1b[{marker_fg}m{marker}\x1b[{DEFAULT_FOREGROUND}m "),
        };
        if text.is_empty() {
            line.push_str("\x1b[0m");
            return line;
        }
        let (removed, syntax_spans) = highlights
            .and_then(|(file, line_number)| file.line(line_number))
            .map_or((0, &[][..]), |(original_len, spans)| {
                (original_len.saturating_sub(text.len()), spans)
            });

        // Adjust changed spans the same way `marked` does.
        let mut change_spans: Vec<Range<usize>> = Vec::with_capacity(spans.len());
        let mut cursor = 0;
        for span in spans {
            let start = span.start.max(cursor).min(text.len());
            let end = span.end.min(text.len());
            if start < end {
                let start = start_after_operator_gap(text, cursor, start);
                change_spans.push(start..end);
                cursor = end;
            }
        }

        let mut adjusted_syntax: Vec<(Range<usize>, Highlight)> =
            Vec::with_capacity(syntax_spans.len());
        for (span, style) in syntax_spans {
            let start = span.start.saturating_sub(removed).min(text.len());
            let end = span.end.saturating_sub(removed).min(text.len());
            if start < end {
                adjusted_syntax.push((start..end, *style));
            }
        }

        let mut boundaries =
            Vec::with_capacity(2 + (adjusted_syntax.len() + change_spans.len()) * 2);
        boundaries.push(0);
        boundaries.push(text.len());
        for (range, _) in &adjusted_syntax {
            boundaries.push(range.start);
            boundaries.push(range.end);
        }
        for range in &change_spans {
            boundaries.push(range.start);
            boundaries.push(range.end);
        }
        boundaries.sort_unstable();
        boundaries.dedup();

        let strike_changed = change == Change::Lost;
        let base_bg = line_bg.unwrap_or("49");
        let mut active_fg: Option<Highlight> = None;
        let mut in_change = false;
        let mut syntax_index = 0;
        let mut change_index = 0;

        for window in boundaries.windows(2) {
            let [start, end] = *window else { continue };
            if start >= end {
                continue;
            }
            while adjusted_syntax
                .get(syntax_index)
                .is_some_and(|(range, _)| range.end <= start)
            {
                syntax_index += 1;
            }
            while change_spans
                .get(change_index)
                .is_some_and(|range| range.end <= start)
            {
                change_index += 1;
            }
            let next_fg = adjusted_syntax
                .get(syntax_index)
                .filter(|(range, _)| range.start <= start && start < range.end)
                .map(|(_, style)| *style);
            let next_change = change_spans
                .get(change_index)
                .is_some_and(|range| range.start <= start && start < range.end);

            let mut codes: Vec<&str> = Vec::new();
            if next_change != in_change {
                codes.push(if next_change { token_bg } else { base_bg });
                if strike_changed {
                    codes.push(if next_change { "9" } else { "29" });
                }
                in_change = next_change;
            }
            if next_fg != active_fg {
                match (active_fg, next_fg) {
                    (Some(previous), None) => codes.push(previous.reset_sgr()),
                    (Some(previous), Some(style))
                        if previous.is_attribute() || style.is_attribute() =>
                    {
                        codes.push(previous.reset_sgr());
                        codes.push(style.sgr(self.options.theme));
                    }
                    (_, Some(style)) => codes.push(style.sgr(self.options.theme)),
                    (None, None) => {}
                }
                active_fg = next_fg;
            }
            if !codes.is_empty() {
                line.push_str(&format!("\x1b[{}m", codes.join(";")));
            }
            line.push_str(text.get(start..end).unwrap_or_default());
        }
        line.push_str("\x1b[0m");
        line
    }

    /// Renders an inline `~` gain/loss line for `SyntaxMode::Faded`: dimmed
    /// syntax on unchanged text, bright green or faded red+strikethrough on
    /// changed spans (with no background except pure whitespace spans).
    fn dim_inline_changed(
        &self,
        change: Change,
        text: &str,
        spans: &[Range<usize>],
        highlights: Option<(&FileHighlights, usize)>,
    ) -> String {
        let marker = change.marker();
        let tint = match change {
            Change::Gained => &self.palette.added,
            Change::Lost => &self.palette.removed,
            Change::Added | Change::Removed => unreachable!(),
        };
        let marker_foreground = &tint.foreground;
        let mut line =
            format!("\x1b[{marker_foreground}m{marker}\x1b[{DIM};{DEFAULT_FOREGROUND}m ");
        if text.is_empty() {
            line.push_str("\x1b[0m");
            return line;
        }
        let (removed, syntax_spans) = highlights
            .and_then(|(file, line_number)| file.line(line_number))
            .map_or((0, &[][..]), |(original_len, spans)| {
                (original_len.saturating_sub(text.len()), spans)
            });

        let mut cursor = 0;
        let mut active_fg: Option<Highlight> = None;
        for span in spans {
            let start = span.start.max(cursor).min(text.len());
            let end = span.end.min(text.len());
            if start >= end {
                continue;
            }
            let start = start_after_operator_gap(text, cursor, start);
            if cursor < start {
                self.push_syntax_slice(
                    &mut line,
                    &mut active_fg,
                    text.get(cursor..start).unwrap_or_default(),
                    removed + cursor,
                    syntax_spans,
                    true,
                );
            }
            if let Some(previous) = active_fg.take() {
                let reset = if previous == Highlight::Strong {
                    "22;2"
                } else {
                    previous.reset_sgr()
                };
                line.push_str(&format!("\x1b[{reset}m"));
            }
            let span_text = text.get(start..end).unwrap_or_default();
            if span_text.trim().is_empty() {
                if change == Change::Lost {
                    line.push_str(&format!("\x1b[{};9m{span_text}\x1b[49;29m", tint.emphasis));
                } else {
                    line.push_str(&format!("\x1b[{}m{span_text}\x1b[49m", tint.emphasis));
                }
            } else if change == Change::Lost {
                line.push_str(&format!(
                    "\x1b[{DIM};{};9m{span_text}\x1b[{DIM};{DEFAULT_FOREGROUND};29m",
                    tint.foreground
                ));
            } else {
                line.push_str(&format!(
                    "\x1b[22;{BOLD};{}m{span_text}\x1b[22;{DIM};{DEFAULT_FOREGROUND}m",
                    tint.foreground
                ));
            }
            cursor = end;
        }
        if cursor < text.len() {
            self.push_syntax_slice(
                &mut line,
                &mut active_fg,
                text.get(cursor..).unwrap_or_default(),
                removed + cursor,
                syntax_spans,
                true,
            );
        }
        line.push_str("\x1b[0m");
        line
    }

    fn push_syntax_slice(
        &self,
        line: &mut String,
        active_fg: &mut Option<Highlight>,
        slice: &str,
        slice_start: usize,
        syntax_spans: &[(Range<usize>, Highlight)],
        dim: bool,
    ) {
        let reset = |previous: Highlight| {
            if dim && previous == Highlight::Strong {
                "22;2"
            } else {
                previous.reset_sgr()
            }
        };
        let slice_end = slice_start + slice.len();
        let mut cursor = slice_start;
        for (span, style) in syntax_spans {
            if span.end <= slice_start {
                continue;
            }
            if span.start >= slice_end {
                break;
            }
            let start = span.start.max(cursor);
            let end = span.end.min(slice_end);
            if start >= end {
                continue;
            }
            if cursor < start {
                if let Some(previous) = active_fg.take() {
                    line.push_str(&format!("\x1b[{}m", reset(previous)));
                }
                line.push_str(
                    slice
                        .get(cursor - slice_start..start - slice_start)
                        .unwrap_or_default(),
                );
            }
            if *active_fg != Some(*style) {
                match *active_fg {
                    Some(previous) if previous.is_attribute() || style.is_attribute() => {
                        line.push_str(&format!(
                            "\x1b[{};{}m",
                            reset(previous),
                            style.sgr(self.options.theme)
                        ));
                    }
                    _ => line.push_str(&format!("\x1b[{}m", style.sgr(self.options.theme))),
                }
                *active_fg = Some(*style);
            }
            line.push_str(
                slice
                    .get(start - slice_start..end - slice_start)
                    .unwrap_or_default(),
            );
            cursor = end;
        }
        if cursor < slice_end {
            if let Some(previous) = active_fg.take() {
                line.push_str(&format!("\x1b[{}m", reset(previous)));
            }
            line.push_str(slice.get(cursor - slice_start..).unwrap_or_default());
        }
    }

    /// Renders an inline-replaced (`~`) line with syntax foregrounds for new-side
    /// text and subtle red/green backgrounds for removed and added pieces. With
    /// `SyntaxMode::Faded`, unchanged syntax is dimmed and changed pieces take
    /// bright green or faded red+strikethrough foregrounds with no background
    /// (except pure whitespace spans, which foregrounds cannot show).
    pub(super) fn highlighted_replaced(
        &self,
        before: &str,
        pieces: &[Piece],
        new_line: usize,
        highlights: &FileHighlights,
    ) -> String {
        let new_len: usize = before.len()
            + pieces
                .iter()
                .map(|piece| match piece {
                    Piece::Unchanged(text) | Piece::Added(text) => text.len(),
                    Piece::Removed(_) => 0,
                })
                .sum::<usize>();
        let (removed, syntax_spans) = highlights
            .line(new_line)
            .map_or((0, &[][..]), |(original_len, spans)| {
                (original_len.saturating_sub(new_len), spans)
            });

        let dim = self.options.syntax == SyntaxMode::Faded;
        let span_bg = !dim;
        let marker_foreground = self.replaced_marker_foreground(pieces);
        let mut line = if dim {
            format!("\x1b[{marker_foreground}m~\x1b[{DIM};{DEFAULT_FOREGROUND}m ")
        } else {
            format!("\x1b[{marker_foreground}m~\x1b[{DEFAULT_FOREGROUND}m ")
        };
        let mut active_fg: Option<Highlight> = None;

        let mut new_offset = 0;
        self.push_syntax_slice(
            &mut line,
            &mut active_fg,
            before,
            removed + new_offset,
            syntax_spans,
            dim,
        );
        new_offset += before.len();

        let added_bg = &*self.palette.syntax_bg.added_token;
        let added_fg = &*self.palette.added.foreground;
        let removed_bg = &*self.palette.syntax_bg.removed_token;
        let removed_fg = &*self.palette.removed.foreground;

        for piece in added_first(pieces) {
            match piece {
                Piece::Unchanged(text) => {
                    self.push_syntax_slice(
                        &mut line,
                        &mut active_fg,
                        text,
                        removed + new_offset,
                        syntax_spans,
                        dim,
                    );
                    new_offset += text.len();
                }
                Piece::Added(text) => {
                    if span_bg {
                        line.push_str(&format!("\x1b[{added_bg}m"));
                        self.push_syntax_slice(
                            &mut line,
                            &mut active_fg,
                            text,
                            removed + new_offset,
                            syntax_spans,
                            false,
                        );
                        line.push_str("\x1b[49m");
                    } else if text.trim().is_empty() {
                        if let Some(previous) = active_fg.take() {
                            let reset = if previous == Highlight::Strong {
                                "22;2"
                            } else {
                                previous.reset_sgr()
                            };
                            line.push_str(&format!("\x1b[{reset}m"));
                        }
                        line.push_str(&format!(
                            "\x1b[{}m{text}\x1b[49m",
                            self.palette.added.emphasis
                        ));
                    } else {
                        if let Some(previous) = active_fg.take() {
                            let reset = if previous == Highlight::Strong {
                                "22;2"
                            } else {
                                previous.reset_sgr()
                            };
                            line.push_str(&format!("\x1b[{reset}m"));
                        }
                        line.push_str(&format!(
                            "\x1b[22;{BOLD};{added_fg}m{text}\x1b[22;{DIM};{DEFAULT_FOREGROUND}m"
                        ));
                    }
                    new_offset += text.len();
                }
                Piece::Removed(text) => {
                    if let Some(previous) = active_fg.take() {
                        let reset = if dim && previous == Highlight::Strong {
                            "22;2"
                        } else {
                            previous.reset_sgr()
                        };
                        line.push_str(&format!("\x1b[{reset}m"));
                    }
                    if span_bg {
                        line.push_str(&format!(
                            "\x1b[{removed_bg};{removed_fg};9m{text}\x1b[49;{DEFAULT_FOREGROUND};29m"
                        ));
                    } else if text.trim().is_empty() {
                        line.push_str(&format!(
                            "\x1b[{};9m{text}\x1b[49;29m",
                            self.palette.removed.emphasis
                        ));
                    } else {
                        line.push_str(&format!(
                            "\x1b[{DIM};{removed_fg};9m{text}\x1b[{DIM};{DEFAULT_FOREGROUND};29m"
                        ));
                    }
                }
            }
        }
        line.push_str("\x1b[0m");
        line
    }

    pub(super) fn file_syntax<'a>(
        &self,
        file: &'a FileChange,
        new_text: &'a str,
    ) -> Option<FileSyntax<'a>> {
        if !self.options.color || self.options.syntax == SyntaxMode::Off {
            return None;
        }
        let new = file
            .language()
            .filter(|_| file.status != FileStatus::Deleted && !new_text.is_empty())
            .and_then(|language| {
                let diffed = file.plan().ok().and_then(StagePlan::new_tree);
                FileHighlights::new(language, new_text, diffed)
            });
        (new.is_some() || self.options.syntax.tints_changes()).then_some(FileSyntax { new })
    }
}
