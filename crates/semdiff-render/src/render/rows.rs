//! The rows a diff is drawn as, before they are text.

use std::ops::{Range, RangeInclusive};

use semdiff_core::file_lines::FileLines;
use semdiff_lang_api::FastSet;
use semdiff_lang_api::extract::Span;
use semdiff_staging::Side;
pub(super) use semdiff_staging::token_diff::has_word;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Change {
    Removed,
    Added,
    /// A line that only gained tokens, shown once as its new text.
    Gained,
    /// A line that only lost tokens, shown once as its old text.
    Lost,
}

impl Change {
    pub(super) fn marker(self) -> char {
        match self {
            Self::Removed => '-',
            Self::Added => '+',
            Self::Gained | Self::Lost => '~',
        }
    }

    pub(super) fn side(self) -> Side {
        match self {
            Self::Removed | Self::Lost => Side::Old,
            Self::Added | Self::Gained => Side::New,
        }
    }
}

/// `old` and `new` are 1-based line numbers on each side, where the row has
/// one.
pub(crate) enum Row<'a> {
    Context {
        text: &'a str,
        /// `None` for a line that the code gained by its layout alone.
        old: Option<usize>,
        new: usize,
        /// The old lines after `old` the row stands for too, in order, where a
        /// reflow hid more old lines than it has rows for.
        hidden: Vec<usize>,
        /// The first line of an entity where it moved to, marked `›`.
        moved: bool,
    },
    Changed {
        change: Change,
        text: &'a str,
        spans: Vec<Range<usize>>,
        old: Option<usize>,
        new: Option<usize>,
    },
    /// A line that lost and gained spans, shown once with them in place: the
    /// text before the first span, then the spans and the text between and
    /// after them. `old` and `new` are the line's number on each side.
    Replaced {
        before: &'a str,
        pieces: Vec<Piece<'a>>,
        old: usize,
        new: usize,
        /// The old lines after `old` that were joined into the row's.
        hidden: Vec<usize>,
    },
    Elided(usize),
    /// In place of the lines of a member shown as an entity of its own: its
    /// name and how it changed (`area, moved to Circle` inside an entity added
    /// or deleted whole, `find, changed below` inside a changed one), and the
    /// ids of the `children` whose blocks go in its place.
    Member {
        label: &'a str,
        children: &'a [String],
    },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Piece<'a> {
    Unchanged(&'a str),
    Removed(&'a str),
    Added(&'a str),
}

impl<'a> Row<'a> {
    pub(super) fn context(text: &'a str, old: impl Into<Option<usize>>, new: usize) -> Self {
        Self::Context {
            text,
            old: old.into(),
            new,
            hidden: Vec::new(),
            moved: false,
        }
    }

    /// Whether the row shows a change, rather than unchanged or hidden lines.
    pub(super) fn is_change(&self) -> bool {
        match self {
            Self::Context { .. } | Self::Elided(_) | Self::Member { .. } => false,
            Self::Changed { .. } | Self::Replaced { .. } => true,
        }
    }

    pub(super) fn is_blank(&self) -> bool {
        match self {
            Self::Context { text, .. } | Self::Changed { text, .. } => text.trim().is_empty(),
            Self::Replaced { .. } | Self::Elided(_) | Self::Member { .. } => false,
        }
    }

    /// The (old, new) line numbers of the row; `None` for a `⋯` row.
    pub(super) fn lines(&self) -> Option<(Option<usize>, Option<usize>)> {
        match *self {
            Self::Context { old, new, .. } => Some((old, Some(new))),
            Self::Changed { old, new, .. } => Some((old, new)),
            Self::Replaced { old, new, .. } => Some((Some(old), Some(new))),
            Self::Elided(_) | Self::Member { .. } => None,
        }
    }
}

/// `␍` gained or lost between the old and new line.
pub(super) fn carriage_return(lines: &FileLines, old: usize, new: usize) -> Option<Piece<'static>> {
    let (before, after) = lines.carriage_returns(old, new);
    (before != after).then_some(if after {
        Piece::Added("␍")
    } else {
        Piece::Removed("␍")
    })
}

/// Where the emphasis on paired lines comes from.
pub(super) enum Emphasis<'e> {
    /// Changed token ranges per line, for old and new.
    Tokens {
        old: &'e [Vec<Range<usize>>],
        new: &'e [Vec<Range<usize>>],
        /// Lines (without indentation) that are unchanged on both sides, so
        /// where they are not aligned they merely moved or were re-indented.
        moved: FastSet<&'e str>,
        /// The old and new name of a renamed field.
        renamed: Option<(&'e str, &'e str)>,
    },
    /// A word diff of each pair.
    Words,
}

/// Consecutive lines of one side.
#[derive(Clone, Copy)]
pub(super) struct Run<'a, 'b> {
    pub(super) lines: &'b [&'a str],
    /// Index of the first line among the lines that `Emphasis` covers.
    pub(super) index: usize,
    /// 1-based line number of the first line.
    pub(super) number: usize,
}

impl Run<'_, '_> {
    pub(super) fn slice(self, range: Range<usize>) -> Self {
        Self {
            lines: self.lines.get(range.clone()).unwrap_or_default(),
            index: self.index + range.start,
            number: self.number + range.start,
        }
    }
}

pub(super) fn text_line<'a>(text: &[&'a str], line: usize) -> Option<&'a str> {
    text.get(line.wrapping_sub(1)).copied()
}

impl Emphasis<'_> {
    pub(super) fn is_tokens(&self) -> bool {
        matches!(self, Self::Tokens { .. })
    }

    pub(super) fn spans(&self, side: Side, index: usize) -> &[Range<usize>] {
        let lines = match (self, side) {
            (Self::Tokens { old, .. }, Side::Old) => old,
            (Self::Tokens { new, .. }, Side::New) => new,
            (Self::Words, _) => return &[],
        };
        lines.get(index).map_or(&[], Vec::as_slice)
    }

    /// A line with code on it, none of it changed.
    pub(super) fn untouched(&self, side: Side, index: usize, line: &str) -> bool {
        self.is_tokens() && !line.trim().is_empty() && self.spans(side, index).is_empty()
    }

    /// A line with a word or number on it, none of it changed.
    pub(super) fn unchanged_code(&self, side: Side, index: usize, line: &str) -> bool {
        self.untouched(side, index, line) && has_word(line)
    }

    /// An unchanged line that also sits, unchanged, on the other side.
    fn moved(&self, side: Side, index: usize, line: &str) -> bool {
        matches!(self, Self::Tokens { moved, .. } if moved.contains(line.trim()))
            && self.untouched(side, index, line)
    }

    /// A line changed through and through.
    pub(super) fn whole(&self, side: Side, index: usize, line: &str) -> bool {
        !self.spans(side, index).is_empty() && self.unpaired_spans(side, index, line).is_empty()
    }

    /// Spans for a line with no counterpart: a line that is changed through
    /// and through needs no emphasis.
    fn unpaired_spans(&self, side: Side, index: usize, line: &str) -> Vec<Range<usize>> {
        let spans = self.spans(side, index);
        let mut cursor = 0;
        let whole_line = line
            .char_indices()
            .filter(|(_, character)| !character.is_whitespace())
            .all(|(position, _)| {
                while spans.get(cursor).is_some_and(|span| span.end <= position) {
                    cursor += 1;
                }
                spans
                    .get(cursor)
                    .is_some_and(|span| span.contains(&position))
            });
        if whole_line {
            Vec::new()
        } else {
            spans.to_vec()
        }
    }
}

/// Below this many columns of indentation shared by all of a block's rows,
/// the rows keep it: code at ordinary depth keeps its look.
const DEEP_INDENT: usize = 16;

/// Strips the indentation all non-blank rows of a deep block share, so its
/// changes do not start far to the right (nested config); their relative
/// indentation stays. `forced`: the bytes to strip instead, for a block
/// composed with others. The shared indentation, `None` with no text.
pub(super) fn dedent_deep_rows(rows: &mut [Row<'_>], forced: Option<usize>) -> Option<String> {
    let shared = rows
        .iter()
        .filter_map(|row| match row {
            Row::Context { text, .. } | Row::Changed { text, .. } => {
                Some(*text).filter(|text| !text.trim().is_empty())
            }
            // Only indentation when the line's first token changed.
            Row::Replaced { before, .. } => Some(*before),
            Row::Elided(_) | Row::Member { .. } => None,
        })
        .map(indentation_of)
        .reduce(|shared, indentation| {
            shared
                .get(..shared_prefix_length(shared, indentation))
                .unwrap_or_default()
        });
    let strip = forced.unwrap_or_else(|| shared.map_or(0, deep_length));
    if strip > 0 {
        strip_indentation(rows, strip);
    }
    shared.map(str::to_owned)
}

/// The length of `indentation` when it is deep enough to strip, else 0.
pub(super) fn deep_length(indentation: &str) -> usize {
    let columns = indentation
        .chars()
        .fold(0, |column, character| match character {
            '\t' => (column / TAB_WIDTH + 1) * TAB_WIDTH,
            _ => column + 1,
        });
    if columns < DEEP_INDENT {
        0
    } else {
        indentation.len()
    }
}

/// Strips up to `strip` bytes of each row's indentation.
fn strip_indentation(rows: &mut [Row<'_>], strip: usize) {
    let cut = |text: &mut &str| {
        let removed = indentation_of(text).len().min(strip);
        *text = text.get(removed..).unwrap_or(text);
        removed
    };
    for row in rows.iter_mut() {
        match row {
            Row::Context { text, .. } | Row::Replaced { before: text, .. } => {
                cut(text);
            }
            Row::Changed { text, spans, .. } => {
                let removed = cut(text);
                for span in spans.iter_mut() {
                    *span = span.start.saturating_sub(removed)..span.end.saturating_sub(removed);
                }
            }
            Row::Elided(_) | Row::Member { .. } => {}
        }
    }
}

const TAB_WIDTH: usize = 8;

fn indentation_of(text: &str) -> &str {
    let length = text.len() - text.trim_start_matches([' ', '\t']).len();
    text.get(..length).unwrap_or_default()
}

/// Compared byte by byte so a tab never stands in for spaces.
pub(super) fn shared_prefix_length(left: &str, right: &str) -> usize {
    left.bytes()
        .zip(right.bytes())
        .take_while(|(left, right)| left == right)
        .count()
}

/// The new lines of an unchanged run.
pub(super) fn context_rows<'a>(
    old: Run<'a, '_>,
    new: Run<'a, '_>,
) -> impl Iterator<Item = Row<'a>> {
    new.lines
        .iter()
        .enumerate()
        .map(move |(offset, &text)| Row::Context {
            text,
            old: (offset < old.lines.len()).then_some(old.number + offset),
            new: new.number + offset,
            hidden: Vec::new(),
            moved: false,
        })
}

/// A line of a run that is no change of its own: moved, or only reflowed.
/// Its removed side is hidden, its added side shown as context. A line of
/// brackets alone counts here, though it cannot by itself make a region a
/// reflow (`replace_rows`).
pub(super) fn is_hidden(
    emphasis: &Emphasis,
    side: Side,
    index: usize,
    text: &str,
    reflowed: bool,
) -> bool {
    emphasis.moved(side, index, text) || (reflowed && emphasis.untouched(side, index, text))
}

pub(super) fn line_words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|character: char| !character.is_alphanumeric() && character != '_')
        .filter(|word| !word.is_empty())
}

pub(super) fn words_in(text: &str, other: &FastSet<&str>) -> bool {
    line_words(text).all(|word| other.contains(word))
}

/// Rows for lines with no counterpart on the other side. A line whose tokens
/// all matched ones on the other side only moved or was reflowed: it is
/// context where it is now, and gone from where it was.
/// `reflow_words`: the words of the other side of the region when it has
/// unchanged lines too, so an untouched line whose words appear there is
/// hidden as reflowed (and not one that matched in a different segment).
pub(super) fn unpaired<'a>(
    run: Run<'a, '_>,
    side: Side,
    emphasis: &Emphasis,
    reflow_words: Option<&FastSet<&str>>,
) -> impl Iterator<Item = Row<'a>> {
    run.lines
        .iter()
        .enumerate()
        .filter_map(move |(offset, &text)| {
            let number = run.number + offset;
            let index = run.index + offset;
            let reflowed = reflow_words.is_some_and(|words| words_in(text, words));
            if is_hidden(emphasis, side, index, text, reflowed) {
                return match side {
                    Side::Old => None,
                    Side::New => Some(Row::context(text, None, number)),
                };
            }
            let spans = emphasis.unpaired_spans(side, run.index + offset, text);
            Some(match side {
                Side::Old => Row::Changed {
                    change: Change::Removed,
                    text,
                    spans,
                    old: Some(number),
                    new: None,
                },
                Side::New => Row::Changed {
                    change: Change::Added,
                    text,
                    spans,
                    old: None,
                    new: Some(number),
                },
            })
        })
}

/// The side of a removed or added row; none for context, `~` and the like.
pub(super) fn one_side(row: &Row) -> Option<Side> {
    match row {
        Row::Changed {
            change: change @ (Change::Removed | Change::Added),
            ..
        } => Some(change.side()),
        _ => None,
    }
}

/// What a closer may gain or lose and still be the same line of a move.
pub(super) const SEPARATORS: [char; 2] = [',', ';'];

/// How many characters, whitespace aside, a pair of lines changes on both
/// sides and how many the old line keeps.
pub(super) fn pair_changed_and_kept(
    old_text: &str,
    old_spans: &[Range<usize>],
    new_text: &str,
    new_spans: &[Range<usize>],
) -> (usize, usize) {
    let (removed, kept) = changed_and_kept(old_text, old_spans);
    let (added, _) = changed_and_kept(new_text, new_spans);
    (removed + added, kept)
}

/// Whether the line's first visible character is in a span: a pair whose
/// heads both changed (`log(id);`, `if (id) {`) is one statement replaced by
/// another, whatever tokens they share.
pub(super) fn starts_changed(text: &str, spans: &[Range<usize>]) -> bool {
    let start = text.len() - text.trim_start().len();
    spans.iter().any(|span| span.contains(&start))
}

/// How many characters of `text`, whitespace aside, `spans` cover and how
/// many they leave.
pub(super) fn changed_and_kept(text: &str, spans: &[Range<usize>]) -> (usize, usize) {
    let visible = |text: &str| {
        text.chars()
            .filter(|character| !character.is_whitespace())
            .count()
    };
    let changed = spans
        .iter()
        .map(|span| visible(text.get(span.clone()).unwrap_or_default()))
        .sum::<usize>();
    (changed, visible(text).saturating_sub(changed))
}

pub(super) fn slices<'a>(line: &'a str, ranges: &[Range<usize>]) -> Vec<&'a str> {
    ranges
        .iter()
        .map(|range| line.get(range.clone()).unwrap_or_default())
        .collect()
}

pub(super) fn span_lines<'a, 'b>(lines: &'b [&'a str], span: Option<&Span>) -> &'b [&'a str] {
    range_lines(lines, span.map(Span::lines).as_ref())
}

/// The text of the 1-based `range` of `lines`.
pub(super) fn range_lines<'a, 'b>(
    lines: &'b [&'a str],
    range: Option<&RangeInclusive<usize>>,
) -> &'b [&'a str] {
    let Some(range) = range else {
        return &[];
    };
    let rest = lines
        .get(range.start().saturating_sub(1)..)
        .unwrap_or_default();
    let count = (range.end() + 1).saturating_sub(*range.start());
    rest.get(..count).unwrap_or(rest)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(in crate::render) fn changed(
        change: Change,
        text: &str,
        span: Option<Range<usize>>,
    ) -> Row<'_> {
        let (old, new) = match change.side() {
            Side::Old => (Some(1), None),
            Side::New => (None, Some(1)),
        };
        Row::Changed {
            change,
            text,
            spans: span.into_iter().collect(),
            old,
            new,
        }
    }

    fn texts<'a>(rows: &[Row<'a>]) -> Vec<&'a str> {
        rows.iter()
            .filter_map(|row| match row {
                Row::Context { text, .. }
                | Row::Changed { text, .. }
                | Row::Replaced { before: text, .. } => Some(*text),
                Row::Elided(_) | Row::Member { .. } => None,
            })
            .collect()
    }

    #[test]
    fn a_deep_block_loses_the_indentation_its_rows_share() {
        let indent = " ".repeat(20);
        let (open, field) = (format!("{indent}Books {{"), format!("{indent}    gap: 4;"));
        let mut rows = vec![
            Row::context(&open, 1, 1),
            changed(Change::Added, &field, Some(24 + 5..24 + 6)),
        ];
        dedent_deep_rows(&mut rows, None);
        assert_eq!(texts(&rows), ["Books {", "    gap: 4;"]);
        assert_eq!(spans_of(rows.get(1)), vec![Range { start: 9, end: 10 }]);
    }

    #[test]
    fn a_shallow_block_keeps_its_indentation() {
        let mut rows = vec![changed(Change::Added, "        gap: 4;", None)];
        dedent_deep_rows(&mut rows, None);
        assert_eq!(texts(&rows), ["        gap: 4;"]);
    }

    #[test]
    fn a_line_whose_first_token_changed_counts_towards_the_shared_indentation() {
        let indent = " ".repeat(20);
        let (key, field) = (format!("{indent}    "), format!("{indent}gap: 4;"));
        let mut rows = vec![
            Row::context(&field, 1, 1),
            Row::Replaced {
                before: &key,
                pieces: vec![
                    Piece::Removed("type"),
                    Piece::Added("kind"),
                    Piece::Unchanged(": 1;"),
                ],
                old: 2,
                new: 2,
                hidden: Vec::new(),
            },
        ];
        dedent_deep_rows(&mut rows, None);
        assert_eq!(texts(&rows), ["gap: 4;", "    "]);
    }

    #[test]
    fn tabs_count_to_the_next_tab_stop() {
        let mut rows = vec![changed(Change::Added, "\t\tgap: 4;", None)];
        dedent_deep_rows(&mut rows, None);
        assert_eq!(texts(&rows), ["gap: 4;"]);
    }

    #[test]
    fn only_indentation_every_row_starts_with_is_removed() {
        let spaces = " ".repeat(17);
        let (tabbed, spaced) = (format!("\t{}x", " ".repeat(16)), format!("{spaces}x"));
        let mut rows = vec![
            changed(Change::Removed, &tabbed, None),
            changed(Change::Added, &spaced, None),
        ];
        dedent_deep_rows(&mut rows, None);
        assert_eq!(texts(&rows), [tabbed.as_str(), spaced.as_str()]);
    }

    #[test]
    fn a_blank_row_loses_what_indentation_it_has() {
        let indent = " ".repeat(20);
        let field = format!("{indent}gap: 4;");
        let mut rows = vec![
            Row::context("  ", 1, 1),
            changed(Change::Added, &field, None),
        ];
        dedent_deep_rows(&mut rows, None);
        assert_eq!(texts(&rows), ["", "gap: 4;"]);
    }

    pub(in crate::render) fn spans_of(row: Option<&Row>) -> Vec<Range<usize>> {
        match row {
            Some(Row::Changed { spans, .. }) => spans.clone(),
            _ => Vec::new(),
        }
    }
}
