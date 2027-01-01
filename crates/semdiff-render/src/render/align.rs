//! Which old line goes with which new one, and the order of the rows this gives:
//! what moved, what git calls unchanged, and which changes read as one.

use std::borrow::Cow;
use std::hash::Hash;
use std::ops::{Range, RangeInclusive};

use similar::DiffTag;

use crate::render::records::unit_contains;
use crate::render::replace::{CLOSERS, replace_rows};
use crate::render::rows::{
    Change, Emphasis, Piece, Row, Run, SEPARATORS, changed_and_kept, context_rows, has_word,
    is_hidden, one_side, pair_changed_and_kept, starts_changed, unpaired,
};
use crate::render::style::ChangedLines;
use semdiff_core::file_lines::{FileLines, RelinedEnd};
use semdiff_core::model::FileStatus;
use semdiff_lang_api::FastMap;
use semdiff_lang_api::tokens::is_word;
use semdiff_staging::token_diff::patience;
use semdiff_staging::{ChangeUnit, Side};

/// A run of a block's rows with no `⋯` row in it.
pub(super) struct RowRun {
    pub(super) rows: Range<usize>,
    /// The new line of its first change (where a removed line would be, for
    /// one).
    pub(super) first_change: Option<usize>,
    /// The new lines its rows show (old ones when it only removes).
    pub(super) lines: Option<RangeInclusive<usize>>,
    /// Each row's (old, new) lines.
    pub(super) row_lines: Vec<(Option<usize>, Option<usize>)>,
}

/// A file whose contents are not available, as the hunks of its diff.
pub(crate) struct HunkFile {
    pub path: String,
    pub old_path: Option<String>,
    pub status: FileStatus,
    pub hunks: Vec<Hunk>,
    /// Both sides' text, to name the scope of each hunk; empty where the
    /// repository does not have them.
    pub old_text: String,
    pub new_text: String,
}

/// One hunk of a unified diff.
pub(crate) struct Hunk {
    pub old_start: usize,
    pub new_start: usize,
    pub lines: Vec<HunkLine>,
}

pub(crate) struct HunkLine {
    pub origin: Origin,
    pub text: String,
    /// git's `\ No newline at end of file` follows the line.
    pub no_newline: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum Origin {
    Context,
    Added,
    Removed,
}

/// Unified rows for hunks, from `git diff`. Unchanged lines between hunks,
/// and after the last one (of `old_line_count`), are only known by count.
pub(crate) fn hunk_rows(hunks: &[Hunk], old_line_count: usize) -> Vec<Row<'_>> {
    let emphasis = Emphasis::Words;
    let mut rows = Vec::new();
    let mut next_old_line = 1;
    // The last hunk's changed lines with their numbers, for the end of file.
    let mut changed: Vec<(Side, usize, &HunkLine)> = Vec::new();
    for hunk in hunks {
        let gap = hunk.old_start.saturating_sub(next_old_line);
        if gap > 0 {
            rows.push(Row::Elided(gap));
        }
        let (mut old_number, mut new_number) = (hunk.old_start, hunk.new_start);
        let (mut removed, mut added) = (Vec::new(), Vec::new());
        changed.clear();
        for line in &hunk.lines {
            let text = line.text.as_str();
            match line.origin {
                Origin::Removed => {
                    removed.push(text);
                    changed.push((Side::Old, old_number, line));
                    old_number += 1;
                }
                Origin::Added => {
                    added.push(text);
                    changed.push((Side::New, new_number, line));
                    new_number += 1;
                }
                Origin::Context => {
                    rows.extend(replace_run(
                        &removed, &added, old_number, new_number, &emphasis,
                    ));
                    removed.clear();
                    added.clear();
                    rows.push(Row::context(text, old_number, new_number));
                    old_number += 1;
                    new_number += 1;
                }
            }
        }
        rows.extend(replace_run(
            &removed, &added, old_number, new_number, &emphasis,
        ));
        next_old_line = old_number;
    }
    let mut rows = mark_relined_end(rows, hunk_relined_end(&changed));
    let trailing = old_line_count.saturating_sub(next_old_line.saturating_sub(1));
    if !hunks.is_empty() && trailing > 0 {
        rows.push(Row::Elided(trailing));
    }
    rows
}

/// The last line that only gained or lost its line break, from the last
/// hunk's changed lines: one side's copy is followed by git's `\ No newline
/// at end of file`.
fn hunk_relined_end(changed: &[(Side, usize, &HunkLine)]) -> Option<RelinedEnd> {
    let &(side, number, line) = changed.iter().find(|(_, _, line)| line.no_newline)?;
    let others = changed
        .iter()
        .filter(|(other, ..)| *other != side)
        .map(|(_, number, line)| (*number, line.text.as_str()));
    RelinedEnd::between((number, &line.text), others, side == Side::Old)
}

/// `old_end` and `new_end` are the numbers of the lines after the run.
fn replace_run<'a>(
    removed: &[&'a str],
    added: &[&'a str],
    old_end: usize,
    new_end: usize,
    emphasis: &Emphasis,
) -> Vec<Row<'a>> {
    let old = Run {
        lines: removed,
        index: 0,
        number: old_end - removed.len(),
    };
    let new = Run {
        lines: added,
        index: 0,
        number: new_end - added.len(),
    };
    replace_rows(old, new, emphasis)
}

/// The rows of lines that the stage plan pairs. Staging keeps the lines that
/// both sides start with, also where the token diff pairs them with copies
/// elsewhere.
pub(super) fn staged_run_rows<'a>(
    old: Run<'a, '_>,
    new: Run<'a, '_>,
    emphasis: &Emphasis,
) -> Vec<Row<'a>> {
    let kept = old
        .lines
        .iter()
        .zip(new.lines)
        .take_while(|(old, new)| old == new)
        .count();
    let mut rows: Vec<Row<'a>> = context_rows(old.slice(0..kept), new.slice(0..kept)).collect();
    rows.extend(diff_rows(
        old.slice(kept..old.lines.len()),
        new.slice(kept..new.lines.len()),
        emphasis,
    ));
    rows
}

pub(super) fn diff_rows<'a>(
    old: Run<'a, '_>,
    new: Run<'a, '_>,
    emphasis: &Emphasis,
) -> Vec<Row<'a>> {
    let mut rows = Vec::new();
    // Aligning on the lines without their changed tokens pairs a line with
    // its edited self, instead of lumping neighbouring edits into one block.
    let keys = |run: Run<'a, '_>, side: Side| -> (Vec<_>, Vec<_>) {
        run.lines
            .iter()
            .enumerate()
            .map(|(offset, line)| line_keys(line, emphasis.spans(side, run.index + offset), side))
            .unzip()
    };
    let ((old_keys, old_trimmed), (new_keys, new_trimmed)) =
        (keys(old, Side::Old), keys(new, Side::New));
    let plain = |keys: &[(Cow<'a, str>, bool)]| -> Vec<Cow<'a, str>> {
        keys.iter().map(|(key, _)| key.clone()).collect()
    };
    let (old_plain, new_plain) = (plain(&old_keys), plain(&new_keys));
    let whole = vec![(DiffTag::Replace, 0..old.lines.len(), 0..new.lines.len())];
    let operations = if emphasis.is_tokens() {
        // Lines that kept tokens anchor the alignment first: a fully changed
        // line is told apart by its side, so it pairs with an identical one
        // only between the same anchors, and a block that moved past an
        // unchanged one is not paired across it.
        let anchors = |keys: &[(Cow<'a, str>, bool)], side: u8| -> Vec<(u8, Cow<'a, str>)> {
            keys.iter()
                .map(|(key, changed)| (if *changed { side } else { 0 }, key.clone()))
                .collect()
        };
        let anchored = align(whole, &anchors(&old_keys, 1), &anchors(&new_keys, 2));
        let plain = align(anchored, &old_plain, &new_plain);
        // Last, so that it only pairs lines nothing else did.
        let trimmed = align(plain, &old_trimmed, &new_trimmed);
        // A value swapped at the end of a line may move its `,` or `;`
        // across lines (an argument extracted into a statement), and a removed
        // span leaves its space: before a closer (`'a' [-as any-],`), or beside
        // the one after it (`f(a) [-else-] {`). A line changed whole keys only
        // with itself, as in `line_key`.
        let bare = |keys: &[(Cow<'a, str>, bool)], trimmed: &[Cow<'a, str>], side: char| {
            keys.iter()
                .zip(trimmed)
                .map(|((_, whole), key)| {
                    if *whole {
                        format!("{side}{key}")
                    } else {
                        without_loose_space(key.trim_end_matches(SEPARATORS))
                    }
                })
                .collect::<Vec<String>>()
        };
        align(
            trimmed,
            &bare(&old_keys, &old_trimmed, '-'),
            &bare(&new_keys, &new_trimmed, '+'),
        )
    } else {
        // A line whose last separator changed as its neighbours did pairs
        // with its old self (`"strict": true` and `"strict": true,`).
        let bare = |keys: &[Cow<'a, str>]| -> Vec<String> {
            keys.iter()
                .map(|key| key.trim_end().trim_end_matches(SEPARATORS).to_owned())
                .collect()
        };
        let plain = align(whole, &old_plain, &new_plain);
        align(plain, &bare(&old_plain), &bare(&new_plain))
    };
    let mut hidden_old: Vec<(usize, &str)> = operations
        .iter()
        .filter(|(tag, _, _)| matches!(tag, DiffTag::Delete | DiffTag::Replace))
        .flat_map(|(_, old_range, _)| {
            let old_run = old.slice(old_range.clone());
            old_run
                .lines
                .iter()
                .enumerate()
                .filter_map(move |(offset, &text)| {
                    is_hidden(emphasis, Side::Old, old_run.index + offset, text, false)
                        .then_some((old_run.number + offset, text.trim()))
                })
        })
        .collect();
    // Lines with no counterpart that neighbour each other read as one block,
    // removed before added; a paired line keeps its rows together.
    let (mut removed, mut added) = (Vec::new(), Vec::new());
    for (tag, old_range, new_range) in operations {
        let old_run = old.slice(old_range.clone());
        let new_run = new.slice(new_range.clone());
        match tag {
            DiffTag::Delete => removed.extend(unpaired(old_run, Side::Old, emphasis, None)),
            DiffTag::Insert => {
                added.extend(unpaired(new_run, Side::New, emphasis, None).map(|mut row| {
                    if let Row::Context { text, old, .. } = &mut row
                        && let Some(position) = hidden_old
                            .iter()
                            .position(|&(_, trimmed)| trimmed == text.trim())
                    {
                        *old = Some(hidden_old.remove(position).0);
                    }
                    row
                }));
            }
            DiffTag::Equal | DiffTag::Replace => {
                rows.append(&mut removed);
                rows.append(&mut added);
                let equal = old_plain.get(old_range) == new_plain.get(new_range);
                if equal && !emphasis.is_tokens() {
                    rows.extend(context_rows(old_run, new_run));
                } else {
                    rows.extend(replace_rows(old_run, new_run, emphasis));
                }
            }
        }
    }
    rows.append(&mut removed);
    rows.append(&mut added);
    collapse_moved_separator(&mut rows);
    rows
}

/// Collapses a removed + added pair into a gain-only `~` row when the old
/// line only lost trailing separator(s) that reappear at the end of the last
/// contiguous added line below it (a field expression wrapped across lines
/// whose separator moved to the closing line).
fn collapse_moved_separator(rows: &mut Vec<Row>) {
    let mut index = 0;
    while index + 2 < rows.len() {
        let trailing = match (rows.get(index), rows.get(index + 1)) {
            (
                Some(Row::Changed {
                    change: Change::Removed,
                    text: old_text,
                    spans: old_spans,
                    old: Some(old_number),
                    new: None,
                }),
                Some(Row::Changed {
                    change: Change::Added,
                    text: new_text,
                    spans: new_spans,
                    old: None,
                    new: Some(_),
                }),
            ) if !old_spans.is_empty() && !new_spans.is_empty() => {
                moved_trailing_separator(old_text, old_spans, new_text, new_spans)
                    .map(|separator| (separator, *old_number))
            }
            _ => None,
        };
        let Some((separator, old_number)) = trailing else {
            index += 1;
            continue;
        };
        let run_end = rows
            .get(index + 2..)
            .unwrap_or_default()
            .iter()
            .take_while(|row| {
                matches!(
                    row,
                    Row::Changed {
                        change: Change::Added,
                        ..
                    }
                )
            })
            .count();
        let last_added = rows
            .get(index + 1 + run_end)
            .filter(|_| run_end > 0)
            .and_then(|row| match row {
                Row::Changed {
                    change: Change::Added,
                    text,
                    ..
                } => Some(*text),
                _ => None,
            });
        if last_added.is_some_and(|text| text.trim_end().ends_with(separator))
            && let Some(Row::Changed { change, old, .. }) = rows.get_mut(index + 1)
        {
            *change = Change::Gained;
            *old = Some(old_number);
            rows.remove(index);
        }
        index += 1;
    }
}

fn moved_trailing_separator<'a>(
    old_text: &'a str,
    old_spans: &[Range<usize>],
    new_text: &str,
    new_spans: &[Range<usize>],
) -> Option<&'a str> {
    let [span] = old_spans else {
        return None;
    };
    if span.end != old_text.trim_end().len() {
        return None;
    }
    let separator = old_text.get(span.clone())?;
    if separator.is_empty() || !separator.trim_matches(SEPARATORS).is_empty() {
        return None;
    }
    let old_kept = old_text.get(..span.start)?.trim_end();
    let mut new_kept = String::new();
    let mut cursor = 0;
    for new_span in new_spans {
        new_kept.push_str(new_text.get(cursor..new_span.start)?);
        cursor = new_span.end;
    }
    new_kept.push_str(new_text.get(cursor..)?);
    (old_kept == new_kept.trim_end()).then_some(separator)
}

/// `operations` with each run that is not equal aligned again by `old_keys`
/// and `new_keys`.
fn align<T: Hash + Eq + Ord>(
    operations: Vec<(DiffTag, Range<usize>, Range<usize>)>,
    old_keys: &[T],
    new_keys: &[T],
) -> Vec<(DiffTag, Range<usize>, Range<usize>)> {
    let mut aligned = Vec::new();
    for (tag, old_range, new_range) in operations {
        if tag == DiffTag::Equal {
            aligned.push((tag, old_range, new_range));
            continue;
        }
        let (old_run, new_run) = (
            old_keys.get(old_range.clone()).unwrap_or_default(),
            new_keys.get(new_range.clone()).unwrap_or_default(),
        );
        aligned.extend(patience(old_run, new_run).into_iter().map(|operation| {
            let (old_inner, new_inner) = (operation.old_range(), operation.new_range());
            (
                operation.tag(),
                old_range.start + old_inner.start..old_range.start + old_inner.end,
                new_range.start + new_inner.start..new_range.start + new_inner.end,
            )
        }));
    }
    aligned
}

/// Which rows belong to a block that moved: a run of removed rows changed
/// whole (no partial edits) whose lines, without their indentation, are
/// those of such a run of added rows elsewhere, with some code in it beyond
/// brackets and blank lines. A closer may differ by its trailing `,` or `;`
/// (an argument extracted into a statement), whichever of its brackets the
/// token diff marks, and either run may go on with
/// lines of brackets the other has not. A run right before or after an equal
/// one is a reindent, not a move, unless a lone line kept its indentation.
pub(super) fn moved_rows(rows: &[Row]) -> Vec<bool> {
    // A row whose line changed in part is an edit, not a moved line, unless
    // it is a closer: it has only punctuation to change.
    let changed_whole = |row: &Row| match row {
        Row::Changed { spans, text, .. } => {
            line_key(text, spans).1 || spans.is_empty() || !has_word(text)
        }
        _ => false,
    };
    let texts: Vec<&str> = rows
        .iter()
        .map(|row| match row {
            // A lone separator is still not a blank line.
            Row::Changed { text, .. } if !has_word(text) => {
                let trimmed = text.trim();
                Some(trimmed.trim_end_matches(SEPARATORS))
                    .filter(|closer| !closer.is_empty())
                    .unwrap_or(trimmed)
            }
            Row::Changed { text, .. } => text.trim(),
            _ => "",
        })
        .collect();
    // (side, first row, end row) of each run of rows on one side.
    let mut runs: Vec<(Side, usize, usize)> = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let Some(side) = one_side(row).filter(|_| changed_whole(row)) else {
            continue;
        };
        match runs.last_mut() {
            Some((last_side, _, end)) if *last_side == side && *end == index => *end += 1,
            _ => runs.push((side, index, index + 1)),
        }
    }
    let lines_of = |start: usize, end: usize| texts.get(start..end).unwrap_or_default();
    let mut moved = vec![false; rows.len()];
    let mut taken = vec![false; runs.len()];
    for &(side, start, end) in &runs {
        if side != Side::Old {
            continue;
        }
        let lines = lines_of(start, end);
        // The rows the two runs share, when the rest of each is brackets.
        let shared = |&(other, from, to): &(Side, usize, usize)| {
            if other != Side::New {
                return None;
            }
            let other_lines = lines_of(from, to);
            let count = lines
                .iter()
                .zip(other_lines)
                .take_while(|(line, other_line)| line == other_line)
                .count();
            let any_word = |lines: &[&str]| lines.iter().any(|line| has_word(line));
            (any_word(lines.get(..count).unwrap_or_default())
                && !any_word(lines.get(count..).unwrap_or_default())
                && !any_word(other_lines.get(count..).unwrap_or_default()))
            .then_some(count)
        };
        // An equal run right beside it: the same lines reindented.
        if runs
            .iter()
            .any(|run| (run.1 == end || run.2 == start) && shared(run).is_some())
        {
            continue;
        }
        let found = runs.iter().enumerate().find_map(|(added_at, run)| {
            if taken.get(added_at).copied().unwrap_or(true) {
                return None;
            }
            shared(run).map(|count| (added_at, run.1, count))
        });
        let Some((added_at, added_start, count)) = found else {
            continue;
        };
        if let Some(slot) = taken.get_mut(added_at) {
            *slot = true;
        }
        for from in [start, added_start] {
            for row in moved.get_mut(from..from + count).unwrap_or_default() {
                *row = true;
            }
        }
    }
    // Lines that moved apart in another order (two swapped imports): a line
    // left over once on each side is a move too, unless its runs touch and
    // its indentation changed (a reindent).
    // Per text: each leftover row with the (start, end) of its run.
    type Leftover = (usize, (usize, usize));
    let mut leftovers: FastMap<&str, (Vec<Leftover>, Vec<Leftover>)> = FastMap::default();
    for &(side, start, end) in &runs {
        for index in start..end {
            let (Some(&text), Some(false)) = (texts.get(index), moved.get(index).copied()) else {
                continue;
            };
            if !has_word(text) {
                continue;
            }
            let (removed, added) = leftovers.entry(text).or_default();
            match side {
                Side::Old => removed.push((index, (start, end))),
                Side::New => added.push((index, (start, end))),
            }
        }
    }
    for (removed, added) in leftovers.values() {
        let (&[(removed, removed_run)], &[(added, added_run)]) =
            (removed.as_slice(), added.as_slice())
        else {
            continue;
        };
        let touching = removed_run.1 == added_run.0 || added_run.1 == removed_run.0;
        let full_text = |index: usize| match rows.get(index) {
            Some(Row::Changed { text, .. }) => Some(*text),
            _ => None,
        };
        if touching && full_text(removed) != full_text(added) {
            continue;
        }
        for index in [removed, added] {
            if let Some(row) = moved.get_mut(index) {
                *row = true;
            }
        }
    }
    moved
}

/// The rows of a block's runs: it splits at a `⋯` row and where its rows skip
/// lines (other entities', whitespace between them), except inside a move
/// with one end shown or a change unit. A run of context alone, with no line
/// git changes, joins the run beside it.
pub(super) fn row_parts(
    rows: &[Row],
    moved: &[bool],
    unit_of: &[Option<usize>],
    lines: Option<&FileLines>,
) -> Vec<Range<usize>> {
    let mut parts: Vec<Range<usize>> = Vec::new();
    let mut start = 0;
    // Moved lines with one end shown so far, by text.
    let mut open: FastMap<&str, isize> = FastMap::default();
    // The last new line the rows have reached since a `⋯` or member row.
    let mut reached: Option<usize> = None;
    for index in 0..=rows.len() {
        let row = rows.get(index);
        let separator = matches!(row, Some(Row::Elided(_) | Row::Member { .. }));
        // A removed line sits above the new line git removes it at; with no
        // line map it has no place in the new file.
        let (old, new) = row.and_then(Row::lines).unwrap_or_default();
        let at = match (new, old, lines) {
            (Some(new), ..) => Some(new),
            (None, Some(old), Some(lines)) => Some(lines.new_of(old).saturating_sub(1)),
            _ => None,
        };
        let skips = reached
            .zip(at)
            .is_some_and(|(reached, at)| at > reached + 1);
        let unit_around = index
            .checked_sub(1)
            .and_then(|before| unit_of.get(before).copied().flatten())
            .filter(|unit| {
                let after = if separator { index + 1 } else { index };
                unit_of.get(after) == Some(&Some(*unit))
            });
        let elided = matches!(row, Some(Row::Elided(_)));
        if row.is_none() || (elided || skips) && open.is_empty() && unit_around.is_none() {
            parts.push(start..index);
            start = if elided { index + 1 } else { index };
        }
        if let (Some(Row::Changed { text, .. }), Some(true)) = (row, moved.get(index)) {
            let count = open.entry(text.trim()).or_default();
            *count += if row.and_then(one_side) == Some(Side::Old) {
                1
            } else {
                -1
            };
            if *count == 0 {
                open.remove(text.trim());
            }
        }
        reached = if separator { None } else { reached.max(at) };
    }
    let has_change = |part: &Range<usize>| {
        rows.get(part.clone())
            .unwrap_or_default()
            .iter()
            .any(|row| match row {
                Row::Context { new, .. } => lines.is_some_and(|lines| lines.old_of(*new).is_none()),
                row => row.is_change(),
            })
    };
    // Context alone joins the run it touches, the one above first.
    let mut merged: Vec<Range<usize>> = Vec::new();
    let mut held: Option<Range<usize>> = None;
    for part in parts.into_iter().filter(|part| !part.is_empty()) {
        if has_change(&part) {
            let start = held
                .take()
                .filter(|held| held.end == part.start)
                .map_or(part.start, |held| held.start);
            merged.push(start..part.end);
        } else if let Some(last) = merged.last_mut().filter(|last| last.end == part.start) {
            last.end = part.end;
        } else {
            held = Some(part);
        }
    }
    merged
}

pub(super) fn row_run(
    range: Range<usize>,
    rows: &[PlacedRow],
    lines: Option<&FileLines>,
) -> Option<RowRun> {
    let part = rows.get(range.clone())?;
    // A moved line is where its `›` end is, and so is the blank line removed
    // along with it; another removed one is where git removes it.
    let first_change = part
        .iter()
        .filter(|placed| {
            placed.row.is_change()
                && !((placed.moved || placed.row.is_blank())
                    && one_side(&placed.row) == Some(Side::Old))
        })
        .filter_map(|placed| row_position(&placed.row, lines))
        .min()
        .or_else(|| {
            part.iter()
                .filter_map(|placed| row_position(&placed.row, lines))
                .min()
        });
    let shows_new = part.iter().any(|placed| {
        !placed.row.is_blank() && placed.row.lines().is_some_and(|(_, new)| new.is_some())
    });
    // The new lines it shows; the old ones when it only removes code.
    let side_lines = |new: bool| {
        let shown = part.iter().filter_map(|placed| {
            let (old_line, new_line) = placed.row.lines()?;
            if new { new_line } else { old_line }
        });
        shown
            .clone()
            .min()
            .zip(shown.max())
            .map(|(first, last)| first..=last)
    };
    Some(RowRun {
        rows: range,
        first_change,
        lines: side_lines(shows_new).or_else(|| side_lines(!shows_new)),
        row_lines: part
            .iter()
            .filter_map(|placed| placed.row.lines())
            .collect(),
    })
}

/// Where a row is in the new file: a removed one where git removes it.
pub(super) fn row_position(row: &Row, lines: Option<&FileLines>) -> Option<usize> {
    let (old, new) = row.lines()?;
    new.or_else(|| old.map(|old| lines.map_or(old, |lines| lines.new_of(old))))
}

/// A module's removed and added rows of a line git keeps (its old line is
/// the new one, by git's own diff) as the unchanged line it is: the token
/// diff can pair the rows around it so that it shows as removed and added
/// again. A line git changes stays as it is, and so does one a kept line
/// sits between the copies of: a line of `kept_pairs`, (old, new) lines that
/// staging keeps where git changes them, which the line moved past. One whose
/// copies are in two of `units`, or are the ends of a move in one, stays too,
/// as staging a unit changes it.
/// `moved_rows` marks a moved one.
pub(super) fn unchanged_by_git<'a>(
    mut rows: Vec<Row<'a>>,
    lines: &FileLines,
    kept_pairs: &[(usize, usize)],
    units: &[ChangeUnit],
) -> Vec<Row<'a>> {
    while let Some((removed, added, old, new)) = kept_pair(&rows, lines, kept_pairs, units) {
        let (first, last) = (removed.min(added), removed.max(added));
        let Some(Row::Changed { text, .. }) = rows.get(added) else {
            break;
        };
        let kept = Row::context(text, old, new);
        // The rows between the two copies go where git has them: above the
        // kept line or below it.
        let (mut above, below): (Vec<_>, Vec<_>) = rows
            .drain(first..=last)
            .enumerate()
            .filter(|(offset, _)| ![removed, added].contains(&(first + offset)))
            .map(|(_, row)| row)
            .partition(|row| match row {
                Row::Changed {
                    old: Some(line),
                    change: Change::Removed,
                    ..
                } => *line < old,
                Row::Changed {
                    new: Some(line), ..
                } => *line < new,
                Row::Context {
                    old: Some(line), ..
                }
                | Row::Replaced { old: line, .. } => *line < old,
                Row::Context { new: line, .. } => *line < new,
                _ => true,
            });
        above.push(kept);
        above.extend(below);
        rows.splice(first..first, above);
    }
    rows
}

/// The first removed row with an added row of the same text where git keeps
/// the line, with no line of `kept_pairs` between them and no two of `units`
/// staging them apart: (removed index, added index, old line, new line).
fn kept_pair<'a>(
    rows: &[Row<'a>],
    lines: &FileLines,
    kept_pairs: &[(usize, usize)],
    units: &[ChangeUnit],
) -> Option<(usize, usize, usize, usize)> {
    let unemphasised = |row: &Row<'a>, side: Change| match row {
        Row::Changed {
            change,
            text,
            spans,
            old,
            new,
        } if *change == side && spans.is_empty() => Some((*text, *old, *new)),
        _ => None,
    };
    // Each added row, by its new line: (index, text).
    let added: FastMap<usize, (usize, &str)> = rows
        .iter()
        .enumerate()
        .filter_map(|(index, row)| {
            let (text, _, new) = unemphasised(row, Change::Added)?;
            Some((new?, (index, text)))
        })
        .collect();
    rows.iter().enumerate().find_map(|(index, row)| {
        let (text, old, _) = unemphasised(row, Change::Removed)?;
        let old = old?;
        let new = lines.new_of(old);
        let &(partner, added_text) = added.get(&new)?;
        if added_text != text || lines.old_of(new) != Some(old) {
            return None;
        }
        // A line kept between the copies is one the line moved past.
        let moved_past = rows
            .get(index.min(partner)..index.max(partner))
            .is_some_and(|between| {
                between.iter().any(|row| {
                    matches!(row, Row::Context { old: Some(old), new, .. } if kept_pairs.contains(&(*old, *new)))
                })
            });
        let staged_apart = units.iter().any(|unit| {
            let ends = (
                unit_contains(unit, Some(old), None),
                unit_contains(unit, None, Some(new)),
            );
            ends.0 != ends.1 || unit.moved && ends.0
        });
        (!moved_past && !staged_apart).then_some((index, partner, old, new))
    })
}

/// A row with what has to follow it when it changes places.
pub(super) struct PlacedRow<'a> {
    pub(super) row: Row<'a>,
    /// The unit it is tagged with, and the one that stages it in either view.
    pub(super) unit: Option<usize>,
    pub(super) staged_by: Option<usize>,
    pub(super) moved: bool,
}

impl PlacedRow<'_> {
    fn is(&self, side: Side) -> bool {
        one_side(&self.row) == Some(side)
    }

    fn has_emphasis(&self) -> bool {
        !self.moved && matches!(&self.row, Row::Changed { spans, .. } if !spans.is_empty())
    }
}

/// Puts the sides of each block of removed and added rows in `order`, so that rewritten code reads as a whole old and a whole new
/// version. Lines that pair within it share only scraps, and their emphasis
/// means nothing apart.
pub(super) fn order_changed_rows(rows: &mut [PlacedRow], emphasis: bool, order: ChangedLines) {
    for block in changed_blocks(rows, emphasis) {
        let block = rows.get_mut(block).unwrap_or_default();
        if !block.is_sorted_by_key(|row| row.is(Side::New)) {
            block.sort_by_key(|row| row.is(Side::New));
            for placed in block.iter_mut() {
                if let Row::Changed { spans, .. } = &mut placed.row {
                    spans.clear();
                }
            }
        }
        if order == ChangedLines::AddedFirst {
            block.sort_by_key(|row| row.is(Side::Old));
        }
    }
}

/// The blocks of removed and added rows that each read as one change. An edited
/// line beside the rewritten code of its statement, with emphasis on both its
/// rows, is a block of its own where emphasis is drawn (`emphasis`) to say what
/// differs. All other rows that touch are one block, except for moved rows
/// outside a statement.
fn changed_blocks(rows: &[PlacedRow], emphasis: bool) -> Vec<Range<usize>> {
    let edited = |pair: &[PlacedRow]| {
        emphasis
            && matches!(pair, [old, new] if old.is(Side::Old) && new.is(Side::New))
            && pair.iter().all(PlacedRow::has_emphasis)
    };
    let mut blocks: Vec<Range<usize>> = Vec::new();
    // Where the last block ends, while it can still grow.
    let mut open_end = None;
    for run in statement_runs(rows) {
        let statement = rows.get(run.clone()).unwrap_or_default();
        let above = 2 * statement
            .as_chunks::<2>()
            .0
            .iter()
            .take_while(|pair| edited(pair.as_slice()))
            .count();
        let rest = statement.get(above..).unwrap_or_default();
        let below = 2 * rest
            .as_rchunks::<2>()
            .1
            .iter()
            .rev()
            .take_while(|pair| edited(pair.as_slice()))
            .count();
        let rewritten = run.start + above..run.end - below;
        let pairs = |lines: Range<usize>| lines.step_by(2).map(|start| start..start + 2);

        blocks.extend(pairs(run.start..rewritten.start));
        if !rewritten.is_empty() {
            let is_statement = statement.iter().any(|row| !row.moved);
            match blocks.last_mut() {
                Some(block) if is_statement && open_end == Some(rewritten.start) => {
                    block.end = rewritten.end;
                }
                _ => blocks.push(rewritten.clone()),
            }
            open_end = is_statement.then_some(rewritten.end);
        }
        blocks.extend(pairs(rewritten.end..run.end));
    }
    blocks
}

/// The runs of neighbouring removed and added rows, ended where no change unit
/// goes on below. A moved row is in a run only between the rows of a unit.
fn statement_runs(rows: &[PlacedRow]) -> Vec<Range<usize>> {
    let changed = |row: &PlacedRow| one_side(&row.row).is_some();
    let last_of: FastMap<usize, usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| changed(row) && !row.moved)
        .filter_map(|(index, row)| Some((row.staged_by?, index)))
        .collect();
    let mut runs = Vec::new();
    let mut start = 0;
    // The last row of the units met so far.
    let mut reached = 0;
    for (index, row) in rows.iter().enumerate() {
        if !changed(row) {
            start = index + 1;
            continue;
        }
        if let Some(last) = row
            .staged_by
            .filter(|_| !row.moved)
            .and_then(|unit| last_of.get(&unit))
        {
            reached = reached.max(*last);
        }
        let goes_on = rows.get(index + 1).is_some_and(|next| {
            let without_unit = |row: &PlacedRow| row.staged_by.is_none() && !row.moved;
            changed(next) && (reached > index || without_unit(row) && without_unit(next))
        });
        if !goes_on {
            runs.push(start..index + 1);
            start = index + 1;
        }
    }
    runs
}

/// Clears the emphasis of a run of removed or added rows with no row of the
/// other side: with no counterpart shown, the marker says what changed. A
/// row, not `moved`, whose change is only separators and brackets beside a
/// kept identifier or literal is a line a reflow carried over: it is a `~`
/// row showing that instead (`second{+,+}`).
pub(super) fn unemphasise_one_sided_runs(rows: &mut [Row], moved: &[bool]) {
    let mut next = 0;
    // A joined line is a change of both sides, which bounds a run.
    let one_sided = |row: &Row| matches!(row, Row::Changed { .. } | Row::Replaced { .. });
    for run in rows.chunk_by_mut(|one, other| one_sided(one) && one_sided(other)) {
        let start = next;
        next += run.len();
        // A `~` row shows both sides of its line.
        let Some(sides) = run.iter().map(one_side).collect::<Option<Vec<Side>>>() else {
            continue;
        };
        if sides.windows(2).any(|pair| pair.first() != pair.last()) {
            continue;
        }
        for (at, row) in run.iter_mut().enumerate() {
            let moved = moved.get(start + at).copied().unwrap_or_default();
            if let Row::Changed {
                change,
                text,
                spans,
                ..
            } = row
            {
                if !moved && only_brackets_changed(text, spans) {
                    *change = match change.side() {
                        Side::Old => Change::Lost,
                        Side::New => Change::Gained,
                    };
                } else {
                    spans.clear();
                }
            }
        }
    }
}

/// Clears the emphasis of removed and added rows that are mostly change:
/// highlights there mark most of the line, and the few characters they
/// leave read as kept when the line was in fact replaced. A removed row
/// right above an added one reads as one line changed, so the two are
/// judged together.
pub(super) fn unemphasise_mostly_changed(rows: &mut [Row]) {
    let mut rest = rows;
    loop {
        match rest {
            [
                Row::Changed {
                    change: Change::Removed,
                    text: old_text,
                    spans: old_spans,
                    ..
                },
                Row::Changed {
                    change: Change::Added,
                    text: new_text,
                    spans: new_spans,
                    ..
                },
                after @ ..,
            ] => {
                let (changed, kept) =
                    pair_changed_and_kept(old_text, old_spans, new_text, new_spans);
                if swamped(changed, kept)
                    || (starts_changed(old_text, old_spans) && starts_changed(new_text, new_spans))
                {
                    old_spans.clear();
                    new_spans.clear();
                }
                rest = after;
            }
            [
                Row::Changed {
                    change: Change::Removed | Change::Added,
                    text,
                    spans,
                    ..
                },
                after @ ..,
            ] => {
                let (changed, kept) = changed_and_kept(text, spans);
                if swamped(changed, kept) {
                    spans.clear();
                }
                rest = after;
            }
            [_, after @ ..] => rest = after,
            [] => break,
        }
    }
}

/// Clears the emphasis of one side of a run of changed rows when no row of
/// the other side has any: what it leaves unmarked reads as kept, and the
/// other side shows it nowhere.
pub(super) fn unemphasise_unmatched(rows: &mut [Row]) {
    for run in rows.chunk_by_mut(|one, other| one_side(one).is_some() && one_side(other).is_some())
    {
        let marked = |side: Side| {
            run.iter().any(|row| {
                one_side(row) == Some(side)
                    && matches!(row, Row::Changed { spans, .. } if !spans.is_empty())
            })
        };
        if marked(Side::Old) == marked(Side::New) {
            continue;
        }
        for row in run {
            if let Row::Changed { spans, .. } = row {
                spans.clear();
            }
        }
    }
}

/// Whether `spans` of `text` hold separators and brackets only, at least
/// one of them, while the rest of it holds an identifier or literal.
fn only_brackets_changed(text: &str, spans: &[Range<usize>]) -> bool {
    let mut changed_any = false;
    let mut kept_word = false;
    let mut from = 0;
    for span in spans {
        let (Some(before), Some(changed)) = (text.get(from..span.start), text.get(span.clone()))
        else {
            return false;
        };
        if !changed
            .chars()
            .all(|character| character.is_whitespace() || ",;()[]{}<>".contains(character))
        {
            return false;
        }
        changed_any |= !changed.trim().is_empty();
        kept_word |= is_word(before.trim_start());
        from = span.end;
    }
    changed_any && (kept_word || is_word(text.get(from..).unwrap_or_default().trim_start()))
}

/// The lines with an identifier or literal that no token of changed on either
/// side, of which both sides have as many. Lines of closing brackets and the
/// like say nothing about what moved. A side with more copies than the other
/// added or removed one beside a copy that stayed, which is no move. With
/// each, whether it occurs just once on each side, changed or not.
pub(super) fn moved_lines<'a>(
    old_lines: &[&'a str],
    old_spans: &[Vec<Range<usize>>],
    new_lines: &[&'a str],
    new_spans: &[Vec<Range<usize>>],
) -> FastMap<&'a str, bool> {
    // Per line text: (untouched copies, all copies).
    let count = |lines: &[&'a str], spans: &[Vec<Range<usize>>]| {
        let mut counts: FastMap<&'a str, (usize, usize)> = FastMap::default();
        for (index, line) in lines.iter().enumerate() {
            if has_word(line) {
                let (untouched, all) = counts.entry(line.trim()).or_default();
                *all += 1;
                if spans.get(index).is_none_or(Vec::is_empty) {
                    *untouched += 1;
                }
            }
        }
        counts
    };
    let new_counts = count(new_lines, new_spans);
    count(old_lines, old_spans)
        .into_iter()
        .filter_map(|(line, (old_untouched, old_all))| {
            let &(new_untouched, new_all) = new_counts.get(line)?;
            (old_untouched > 0 && old_untouched == new_untouched)
                .then_some((line, old_all == 1 && new_all == 1))
        })
        .collect()
}

/// The line without its highlighted spans; the whole line when nothing else
/// is left, so that fully changed lines never pair up with each other, and
/// whether that is so. Indentation is ignored: re-indented lines are still
/// the same line.
fn line_key<'a>(line: &'a str, spans: &[Range<usize>]) -> (Cow<'a, str>, bool) {
    if spans.is_empty() {
        return (Cow::Borrowed(line.trim_start()), false);
    }
    let mut key = String::new();
    let mut cursor = 0;
    for span in spans {
        key.push_str(line.get(cursor..span.start.max(cursor)).unwrap_or_default());
        cursor = span.end.max(cursor);
    }
    key.push_str(line.get(cursor..).unwrap_or_default());
    if key.trim().is_empty() {
        (Cow::Borrowed(line), true)
    } else {
        (Cow::Owned(key.trim_start().to_owned()), false)
    }
}

/// `line_key`, and the key of the line's last alignment, which pairs what
/// is left: without trailing whitespace, so that a new line that only gained
/// words at its end (`a` and `a {+b+}`) pairs with its old self. Earlier
/// alignments keep that space, so that `a {` still pairs with `a b`. An old
/// line that lost its last token (`a {` and `a`) keeps it here too, so that
/// it still keys apart.
fn line_keys<'a>(
    line: &'a str,
    spans: &[Range<usize>],
    side: Side,
) -> ((Cow<'a, str>, bool), Cow<'a, str>) {
    let anchor = line_key(line, spans);
    let lost_last = side == Side::Old
        && spans
            .last()
            .is_some_and(|span| span.end >= line.trim_end().len());
    let gap = if lost_last || anchor.0.trim_end() == anchor.0 {
        anchor.0.clone()
    } else {
        Cow::Owned(anchor.0.trim_end().to_owned())
    };
    (anchor, gap)
}

/// Whether highlights would hide what a line kept: its changes are at
/// least twice the rest, which is left as scraps between them.
fn swamped(changed: usize, kept: usize) -> bool {
    changed >= 2 * kept
}

/// `text` without the whitespace right before a `,`, `;` or closing bracket,
/// and with one space for any other run of it.
fn without_loose_space(text: &str) -> String {
    let mut bare = String::with_capacity(text.len());
    let mut spaced = false;
    for character in text.chars() {
        if character.is_whitespace() {
            spaced = true;
            continue;
        }
        if spaced && !CLOSERS.contains(&character) {
            bare.push(' ');
        }
        spaced = false;
        bare.push(character);
    }
    if spaced {
        bare.push(' ');
    }
    bare
}

/// The last line that gained or lost its line break as one row marking the
/// break (`⏎`), instead of a removed and an added copy of itself or (in a line
/// diff, which ignores line breaks) an unchanged line.
pub(super) fn mark_relined_end(
    mut rows: Vec<Row<'_>>,
    relined: Option<RelinedEnd>,
) -> Vec<Row<'_>> {
    let Some(RelinedEnd {
        old: old_line,
        new: new_line,
        gained,
    }) = relined
    else {
        return rows;
    };
    let relined = |text| Row::Replaced {
        before: text,
        pieces: vec![if gained {
            Piece::Added("⏎")
        } else {
            Piece::Removed("⏎")
        }],
        old: old_line,
        new: new_line,
        hidden: Vec::new(),
    };
    for row in &mut rows {
        match row {
            Row::Replaced {
                pieces,
                new,
                hidden,
                ..
            } if *new == new_line && hidden.contains(&old_line) => {
                pieces.push(if gained {
                    Piece::Added("⏎")
                } else {
                    Piece::Removed("⏎")
                });
                return rows;
            }
            Row::Context { text, old, new, .. } if (*old, *new) == (Some(old_line), new_line) => {
                *row = relined(*text);
                return rows;
            }
            _ => {}
        }
    }
    let removed = rows.iter().position(|row| {
        matches!(row, Row::Changed { change: Change::Removed, old: Some(old), .. } if *old == old_line)
    });
    let added = rows.iter().position(|row| {
        matches!(row, Row::Changed { change: Change::Added, new: Some(new), .. } if *new == new_line)
    });
    if let (Some(removed), Some(added)) = (removed, added)
        && let (Some(Row::Changed { text: old_text, .. }), Some(Row::Changed { text, .. })) =
            (rows.get(removed), rows.get(added))
        && old_text == text
    {
        let row = relined(*text);
        if let Some(slot) = rows.get_mut(removed) {
            *slot = row;
        }
        rows.remove(added);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::rows::tests::{changed, spans_of};

    #[test]
    fn loose_spaces_are_dropped() {
        assert_eq!(without_loose_space("f('a' , b )"), "f('a', b)");
        assert_eq!(without_loose_space("a b"), "a b");
        assert_eq!(without_loose_space("f(a)  {"), "f(a) {");
    }

    fn on_line(change: Change, text: &str, line: usize) -> Row<'_> {
        let (old, new) = match change.side() {
            Side::Old => (Some(line), None),
            Side::New => (None, Some(line)),
        };
        Row::Changed {
            change,
            text,
            spans: Vec::new(),
            old,
            new,
        }
    }

    fn signs(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|row| match row {
                Row::Changed { change, text, .. } => {
                    let sign = if change.side() == Side::Old { '-' } else { '+' };
                    format!("{sign}{text}")
                }
                Row::Context { text, .. } => format!(" {text}"),
                _ => String::new(),
            })
            .collect()
    }

    #[test]
    fn a_line_git_keeps_is_context_where_git_has_it() {
        let lines = FileLines::new("A\nB\n", "X\nA\n", None, &[]);
        let rows = vec![
            on_line(Change::Removed, "A", 1),
            on_line(Change::Removed, "B", 2),
            on_line(Change::Added, "X", 1),
            on_line(Change::Added, "A", 2),
        ];
        assert_eq!(
            signs(&unchanged_by_git(rows, &lines, &[], &[])),
            ["+X", " A", "-B"]
        );
    }

    #[test]
    fn a_line_git_keeps_stays_moved_past_a_kept_line() {
        let lines = FileLines::new("R\nF\nA\n", "R\nA\nF\n", None, &[]);
        assert_eq!(lines.old_of(2), Some(3), "git keeps A");
        let rows = vec![
            on_line(Change::Added, "A", 2),
            Row::context("F", 2, 3),
            on_line(Change::Removed, "A", 3),
        ];
        assert_eq!(
            signs(&unchanged_by_git(rows, &lines, &[(2, 3)], &[])),
            ["+A", " F", "-A"]
        );
    }

    #[test]
    fn a_line_git_keeps_is_context_with_its_added_copy_first() {
        let lines = FileLines::new("A\nB\n", "A\nC\n", None, &[]);
        let rows = vec![
            on_line(Change::Added, "A", 1),
            on_line(Change::Removed, "A", 1),
            on_line(Change::Removed, "B", 2),
            on_line(Change::Added, "C", 2),
        ];
        assert_eq!(
            signs(&unchanged_by_git(rows, &lines, &[], &[])),
            [" A", "-B", "+C"]
        );
    }

    #[test]
    fn removed_rows_among_added_ones_stay_in_their_run() {
        let lines = FileLines::new("x\nA\nB\ny\n", "x\nC\nD\nE\ny\n", None, &[]);
        let rows = [
            on_line(Change::Removed, "A", 2),
            on_line(Change::Added, "C", 2),
            on_line(Change::Added, "D", 3),
            on_line(Change::Removed, "B", 3),
            on_line(Change::Added, "E", 4),
        ];
        let parts = row_parts(&rows, &[false; 5], &[None; 5], Some(&lines));
        assert_eq!(parts.len(), 1);
    }

    #[test]
    fn context_alone_joins_the_run_below_it() {
        let lines = FileLines::new("a\nb\nc\nd\n", "a\nb\nc\nD\n", None, &[]);
        let rows = [
            Row::context("a", 1, 1),
            on_line(Change::Removed, "d", 4),
            on_line(Change::Added, "D", 4),
        ];
        let parts = row_parts(&rows, &[false; 3], &[None; 3], Some(&lines));
        assert_eq!(parts, vec![Range { start: 0, end: 3 }]);
    }

    #[test]
    fn a_lone_line_beside_its_old_place_moved_unless_reindented() {
        let rows = [
            on_line(Change::Removed, "import a;", 1),
            on_line(Change::Added, "", 1),
            on_line(Change::Added, "import a;", 2),
        ];
        assert_eq!(moved_rows(&rows), [true, false, true]);
        let rows = [
            on_line(Change::Removed, "    x();", 1),
            on_line(Change::Added, "  x();", 1),
        ];
        assert_eq!(moved_rows(&rows), [false, false]);
    }

    #[test]
    fn a_one_sided_row_that_only_changed_punctuation_is_a_tilde_row() {
        let mut rows = vec![
            changed(Change::Removed, "  first,", Some(7..8)),
            changed(Change::Removed, "  );", Some(2..3)),
            changed(Change::Removed, "  x = 1;", Some(2..5)),
            changed(Change::Removed, "  !ready &&", Some(2..3)),
            changed(Change::Removed, "  root, \"/\"", Some(6..11)),
            changed(Change::Removed, "  second,", Some(8..9)),
        ];
        unemphasise_one_sided_runs(&mut rows, &[false, false, false, false, false, true]);
        let markers: String = rows
            .iter()
            .map(|row| match row {
                Row::Changed { change, .. } => change.marker(),
                _ => ' ',
            })
            .collect();
        assert_eq!(markers, "~-----");
        assert_eq!(spans_of(rows.first()).first(), Some(&(7..8)));
        assert!(spans_of(rows.get(1)).is_empty());
        assert!(spans_of(rows.get(2)).is_empty());
    }

    #[test]
    fn a_tilde_row_does_not_split_a_run_of_both_sides() {
        let mut rows = vec![
            changed(Change::Removed, "foo(a)", Some(4..5)),
            changed(Change::Gained, "bar(x)", Some(4..5)),
            changed(Change::Added, "foo(b)", Some(4..5)),
        ];
        unemphasise_one_sided_runs(&mut rows, &[]);
        assert_eq!(spans_of(rows.first()).first(), Some(&(4..5)));
        assert_eq!(spans_of(rows.last()).first(), Some(&(4..5)));
    }

    /// `line_key` and the last alignment's key of a line with at most one
    /// changed span.
    fn keys(line: &str, span: Option<Range<usize>>, side: Side) -> (String, String) {
        let ((anchor, _), gap) = line_keys(line, span.as_slice(), side);
        (anchor.into_owned(), gap.into_owned())
    }

    #[test]
    fn a_line_that_gained_words_at_its_end_keys_as_itself_last() {
        let (gained_anchor, gained_gap) = keys(
            "  WHERE customer_id = $1 AND status = $2",
            Some(25..40),
            Side::New,
        );
        let (old_anchor, old_gap) = keys("  WHERE customer_id = $1", None, Side::Old);
        assert_eq!(gained_gap, old_gap);
        assert_ne!(gained_anchor, old_anchor);
        assert_eq!(
            keys("  go(a) || stop", Some(8..15), Side::New).1,
            keys("  go(a) ", None, Side::Old).1
        );
    }

    #[test]
    fn a_line_that_lost_its_last_token_keys_apart() {
        let (lost_anchor, lost_gap) = keys(
            "    if let Some(long) = arg.long {",
            Some(33..34),
            Side::Old,
        );
        let (new_anchor, new_gap) = keys("    if let Some(long) = arg.long", None, Side::New);
        assert_ne!(lost_anchor, new_anchor);
        assert_ne!(lost_gap, new_gap);
    }

    #[test]
    fn a_line_whose_last_token_was_replaced_keys_as_itself_first() {
        let (old_anchor, _) = keys("  parameters: {", Some(14..15), Side::Old);
        let (new_anchor, _) = keys("  parameters: mainDbParameters,", Some(14..31), Side::New);
        assert_eq!(old_anchor, new_anchor);
    }

    #[test]
    fn a_lone_separator_is_not_a_blank_line_of_a_move() {
        let rows = vec![
            changed(Change::Removed, "  foo();", None),
            changed(Change::Removed, "  ;", None),
            Row::context("  keep();", 3, 1),
            changed(Change::Added, "  foo();", None),
            changed(Change::Added, "", None),
        ];
        assert_eq!(moved_rows(&rows), [true, false, false, true, false]);
    }
}
