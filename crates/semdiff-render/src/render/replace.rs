//! A run of lines rewritten in place: old and new words on one row where that
//! reads well, else a removed and an added row.

use std::ops::Range;

use similar::DiffTag;

use crate::render::rows::{
    Change, Emphasis, Piece, Row, Run, SEPARATORS, carriage_return, changed_and_kept, context_rows,
    has_word, is_hidden, line_words, pair_changed_and_kept, shared_prefix_length, slices,
    starts_changed, unpaired, words_in,
};
use semdiff_core::file_lines::FileLines;
use semdiff_lang_api::FastSet;
use semdiff_lang_api::tokens::occurrences;
use semdiff_staging::Side;
use semdiff_staging::token_diff::{patience, shared_ends};

/// The characters of `text` outside `spans`, whitespace aside, and where each
/// is.
fn kept_characters(text: &str, spans: &[Range<usize>]) -> impl Iterator<Item = (usize, char)> {
    text.char_indices().filter(|(at, character)| {
        !character.is_whitespace() && !spans.iter().any(|span| span.contains(at))
    })
}

/// Whether `words` are in `text`, not as part of longer words; brackets and
/// separators alone have to be all of it.
fn holds_words(text: &str, words: &str) -> bool {
    if !has_word(words) {
        return text.trim() == words;
    }
    let in_word = |character: Option<char>| {
        character.is_some_and(|character| character.is_alphanumeric() || character == '_')
    };
    text.match_indices(words).any(|(at, _)| {
        let (before, after) = (text.get(..at), text.get(at + words.len()..));
        !in_word(before.and_then(|before| before.chars().next_back()))
            && !in_word(after.and_then(|after| after.chars().next()))
    })
}

/// How many changes a line laid out anew may mark: with more, what it kept is
/// scraps between them.
const MAX_RELAID_CHANGES: usize = 4;

/// What an old line lost, in a run laid out over other lines.
struct Lost<'a> {
    text: &'a str,
    /// How many characters the run kept before it.
    at: usize,
    /// Whether whitespace or a line break was before it, and after it.
    spaced: (bool, bool),
}

/// Rows for one old line split over several, or several joined onto one: the
/// new lines, each with what it gained and lost in place. `None` where the
/// run mostly changed, or kept its code in another order.
fn relaid_rows<'a>(
    old: Run<'a, '_>,
    new: Run<'a, '_>,
    emphasis: &Emphasis,
) -> Option<Vec<Row<'a>>> {
    let (split, joined) = (old.lines.len() == 1, new.lines.len() == 1);
    if !emphasis.is_tokens()
        || split == joined
        || old
            .lines
            .iter()
            .chain(new.lines)
            .any(|line| has_markers(line))
        || (starts_changed(old.lines.first()?, emphasis.spans(Side::Old, old.index))
            && starts_changed(new.lines.first()?, emphasis.spans(Side::New, new.index)))
    {
        return None;
    }
    let (mut old_kept, mut lost) = (Vec::new(), Vec::new());
    for (offset, &line) in old.lines.iter().enumerate() {
        let spans = emphasis.spans(Side::Old, old.index + offset);
        let kept: Vec<(usize, char)> = kept_characters(line, spans).collect();
        for span in spans {
            let removed = line.get(span.clone())?;
            // A space that is content (between two HTML elements) is all there
            // is to show.
            let (start, end) = if removed.trim().is_empty() {
                (span.start, span.end)
            } else {
                (
                    span.end - removed.trim_start().len(),
                    span.start + removed.trim_end().len(),
                )
            };
            let outside = |text: &str, character: Option<char>| {
                text.is_empty() || character.is_none_or(char::is_whitespace)
            };
            let (before, after) = (line.get(..start)?, line.get(end..)?);
            lost.push(Lost {
                text: line.get(start..end)?,
                at: old_kept.len() + kept.iter().take_while(|(at, _)| *at < start).count(),
                spaced: (
                    outside(before, before.chars().next_back()),
                    outside(after, after.chars().next()),
                ),
            });
        }
        old_kept.extend(kept.into_iter().map(|(_, character)| character));
    }

    let new_lines: Vec<RelaidLine> = new
        .lines
        .iter()
        .enumerate()
        .map(|(offset, &text)| RelaidLine::new(text, emphasis.spans(Side::New, new.index + offset)))
        .collect();
    if !new_lines
        .iter()
        .flat_map(|line| line.kept.iter().map(|(_, character)| character))
        .eq(&old_kept)
    {
        return None;
    }
    // What is both lost and gained moved to another line, which the token diff
    // did not see: marking it lost would say that it is gone.
    let moved = lost.iter().any(|lost| {
        new_lines.iter().any(|line| {
            line.added
                .iter()
                .filter_map(|span| line.text.get(span.clone()))
                .any(|added| holds_words(added, lost.text))
        })
    });
    if moved {
        return None;
    }
    let visible = |text: &str| text.chars().filter(|one| !one.is_whitespace()).count();
    let gained: usize = new_lines
        .iter()
        .filter(|line| line.keeps_word)
        .map(|line| changed_and_kept(line.text, line.added).0)
        .sum();
    if gained + lost.iter().map(|lost| visible(lost.text)).sum::<usize>() >= old_kept.len() {
        return None;
    }

    let hidden: Vec<usize> = (old.number + 1..old.number + old.lines.len()).collect();
    let mut rows = Vec::with_capacity(new_lines.len());
    let mut lost = lost.as_slice();
    let mut start = 0;
    for (offset, line) in new_lines.iter().enumerate() {
        let number = new.number + offset;
        let end = start + line.kept.len();
        // What was lost at a line break shows at the end of the line before
        // it, unless the next line has new text in its place.
        let replaced_below = new_lines
            .get(offset + 1)
            .is_some_and(|next| next.keeps_word && starts_changed(next.text, next.added));
        let own = if line.keeps_word {
            lost.partition_point(|lost| lost.at < end || lost.at == end && !replaced_below)
        } else {
            0
        };
        let (own, later) = lost.split_at(own);
        lost = later;
        rows.push(if joined || !own.is_empty() {
            let (before, pieces) = line.pieces(own, start);
            // A replaced text and its replacement are one change.
            let changes = pieces
                .iter()
                .filter(|piece| !matches!(piece, Piece::Unchanged(_)))
                .count()
                - pieces
                    .windows(2)
                    .filter(|pair| matches!(pair, [Piece::Removed(_), Piece::Added(_)]))
                    .count();
            if changes > MAX_RELAID_CHANGES {
                return None;
            }
            Row::Replaced {
                before,
                pieces,
                old: old.number,
                new: number,
                hidden: hidden.clone(),
            }
        } else if line.added.is_empty() && !line.kept.is_empty() {
            Row::context(line.text, old.number, number)
        } else {
            let (change, spans, old) = if line.keeps_word {
                (Change::Gained, line.added.to_vec(), Some(old.number))
            } else {
                (Change::Added, Vec::new(), None)
            };
            Row::Changed {
                change,
                text: line.text,
                spans,
                old,
                new: Some(number),
            }
        });
        start = end;
    }
    lost.is_empty().then_some(rows)
}

/// A new line of a run laid out over other lines.
struct RelaidLine<'a, 'b> {
    text: &'a str,
    added: &'b [Range<usize>],
    kept: Vec<(usize, char)>,
    /// Whether it kept an identifier or literal, not punctuation alone.
    keeps_word: bool,
}

impl<'a, 'b> RelaidLine<'a, 'b> {
    fn new(text: &'a str, added: &'b [Range<usize>]) -> Self {
        let kept: Vec<(usize, char)> = kept_characters(text, added).collect();
        let keeps_word = kept
            .iter()
            .any(|(_, character)| character.is_alphanumeric() || *character == '_');
        Self {
            text,
            added,
            kept,
            keeps_word,
        }
    }

    /// The line as a `~` row shows it, with each of `lost` in its place: the
    /// text before the first change, and the pieces from there. `start`: how
    /// many characters the run kept before the line.
    fn pieces(&self, lost: &[Lost<'a>], start: usize) -> (&'a str, Vec<Piece<'a>>) {
        let text = self.text;
        // Each change by where it goes, a lost text before what replaced it.
        let mut changes: Vec<(usize, Option<&Lost<'a>>, Range<usize>)> = self
            .added
            .iter()
            .map(|span| (span.start, None, span.clone()))
            .collect();
        for lost in lost {
            let index = lost.at.saturating_sub(start);
            let before = index
                .checked_sub(1)
                .and_then(|index| self.kept.get(index))
                .map_or(0, |(at, character)| at + character.len_utf8());
            let after = self
                .kept
                .get(index)
                .map_or(text.trim_end().len(), |(at, _)| *at);
            let at = self
                .added
                .iter()
                .find(|span| span.start >= before && span.end <= after)
                .map_or(after, |span| span.start);
            changes.push((at, Some(lost), at..at));
        }
        changes.sort_by_key(|(at, lost, _)| (*at, lost.is_none()));

        let replaced = |at: usize| self.added.iter().any(|span| span.start == at);
        let mut pieces: Vec<Piece> = Vec::new();
        let mut cursor = 0;
        for (at, lost, span) in changes {
            if at > cursor {
                pieces.push(Piece::Unchanged(text.get(cursor..at).unwrap_or_default()));
            }
            cursor = span.end.max(cursor);
            let Some(lost) = lost else {
                pieces.push(Piece::Added(text.get(span).unwrap_or_default()));
                continue;
            };
            let previous = pieces.last().and_then(|piece| match piece {
                Piece::Unchanged(text) | Piece::Removed(text) | Piece::Added(text) => {
                    text.chars().next_back()
                }
            });
            let apart = |left: Option<char>, right: Option<char>| {
                left.zip(right).is_some_and(|(left, right)| {
                    !left.is_whitespace()
                        && !right.is_whitespace()
                        && !OPENERS.contains(&left)
                        && !CLOSERS.contains(&right)
                })
            };
            if lost.spaced.0 && !replaced(at) && apart(previous, lost.text.chars().next()) {
                pieces.push(Piece::Unchanged(" "));
            }
            pieces.push(Piece::Removed(lost.text));
            let next = text.get(at..).and_then(|rest| rest.chars().next());
            if lost.spaced.1
                && !replaced(at)
                && next != Some('>')
                && apart(lost.text.chars().next_back(), next)
            {
                pieces.push(Piece::Unchanged(" "));
            }
        }
        if cursor < text.len() {
            pieces.push(Piece::Unchanged(text.get(cursor..).unwrap_or_default()));
        }
        let mut pieces = renumbered_words(only_growth(pieces));
        let before = match pieces.first() {
            Some(Piece::Unchanged(text)) => {
                let text = *text;
                pieces.remove(0);
                text
            }
            _ => "",
        };
        (before, pieces)
    }
}

/// How many lines of each run come before the first line break that both
/// have at the same place in the code they kept, between two siblings.
/// Siblings laid out anew next to each other are one run, and an old line of
/// the second belongs below the new lines of the first.
fn shared_line_break(old: Run, new: Run, emphasis: &Emphasis) -> Option<(usize, usize)> {
    if !emphasis.is_tokens() {
        return None;
    }
    // The code kept up to the end of each line.
    let kept = |side, run: Run| -> Vec<String> {
        let mut kept = String::new();
        run.lines
            .iter()
            .enumerate()
            .map(|(offset, line)| {
                let spans = emphasis.spans(side, run.index + offset);
                kept.extend(kept_characters(line, spans).map(|(_, character)| character));
                kept.clone()
            })
            .collect()
    };
    let (old_kept, new_kept) = (kept(Side::Old, old), kept(Side::New, new));
    if old_kept.last() != new_kept.last() {
        return None;
    }
    // A line indented as the first one starts a sibling of it.
    let starts_sibling = |run: Run, line: usize| {
        let indentation = |line: &str| line.len() - line.trim_start().len();
        run.lines.get(line).map(|line| indentation(line))
            == run.lines.first().map(|line| indentation(line))
    };
    (1..old.lines.len())
        .filter(|&line| starts_sibling(old, line))
        .find_map(|old_line| {
            let kept = old_kept.get(old_line - 1).filter(|kept| !kept.is_empty())?;
            let new_line = (1..new.lines.len())
                .find(|&line| starts_sibling(new, line) && new_kept.get(line - 1) == Some(kept))?;
            Some((old_line, new_line))
        })
}

/// Rows for a run of old lines replaced by new lines.
pub(super) fn replace_rows<'a>(
    old: Run<'a, '_>,
    new: Run<'a, '_>,
    emphasis: &Emphasis,
) -> Vec<Row<'a>> {
    let by_tokens = emphasis.is_tokens();
    let no_spans = |side, run: Run| {
        (0..run.lines.len()).all(|offset| emphasis.spans(side, run.index + offset).is_empty())
    };
    if by_tokens && no_spans(Side::Old, old) && no_spans(Side::New, new) {
        // Only formatting changed.
        let mut rows: Vec<Row> = context_rows(old, new).collect();
        // The last line stands for the old lines joined into it too.
        if let Some(Row::Context { hidden, .. }) = rows.last_mut() {
            hidden.extend(old.number + new.lines.len()..old.number + old.lines.len());
        }
        return rows;
    }
    // An unchanged line is not the counterpart of one that is all new.
    let mismatched =
        old.lines
            .iter()
            .zip(new.lines)
            .enumerate()
            .any(|(offset, (&old_text, &new_text))| {
                let (old_index, new_index) = (old.index + offset, new.index + offset);
                let (old_whole, new_whole) = (
                    emphasis.whole(Side::Old, old_index, old_text),
                    emphasis.whole(Side::New, new_index, new_text),
                );
                (old_whole && emphasis.untouched(Side::New, new_index, new_text))
                    || (new_whole && emphasis.untouched(Side::Old, old_index, old_text))
            });
    if old.lines.len() != new.lines.len() || mismatched {
        if let Some((old_split, new_split)) = shared_line_break(old, new, emphasis) {
            let (old_end, new_end) = (old.lines.len(), new.lines.len());
            let mut rows = replace_rows(old.slice(0..old_split), new.slice(0..new_split), emphasis);
            rows.extend(replace_rows(
                old.slice(old_split..old_end),
                new.slice(new_split..new_end),
                emphasis,
            ));
            return rows;
        }
        if let Some(rows) = relaid_rows(old, new, emphasis) {
            return rows;
        }
        let unchanged = |side, run: Run| {
            run.lines
                .iter()
                .enumerate()
                .any(|(offset, line)| emphasis.unchanged_code(side, run.index + offset, line))
        };
        let reflowed = unchanged(Side::Old, old) && unchanged(Side::New, new);
        // Where the old lines lost a word and no new line shows a change of
        // its own, context rows would call the lines they were joined into
        // unchanged right beside what those lost.
        let lost_word = old.lines.iter().enumerate().any(|(offset, line)| {
            emphasis
                .spans(Side::Old, old.index + offset)
                .iter()
                .any(|span| line.get(span.clone()).is_some_and(has_word))
        });
        let edited = new.lines.iter().enumerate().any(|(offset, line)| {
            let spans = emphasis.spans(Side::New, new.index + offset);
            !spans.is_empty() && changed_and_kept(line, spans).1 > 0
        });
        let reflowed = reflowed && (edited || !lost_word);
        fn words_of<'s>(lines: &[&'s str]) -> FastSet<&'s str> {
            lines.iter().flat_map(|line| line_words(line)).collect()
        }
        let old_words = reflowed.then(|| words_of(old.lines));
        let new_words = reflowed.then(|| words_of(new.lines));
        let has_hidden = |run: Run, side, words: Option<&FastSet<&str>>| {
            run.lines.iter().enumerate().any(|(offset, text)| {
                let reflowed = words.is_some_and(|words| words_in(text, words));
                is_hidden(emphasis, side, run.index + offset, text, reflowed)
            })
        };
        // Only hide either side as reflowed when both sides have a matching
        // line, so no old line vanishes and no new context row falls back to
        // using its own new line number as an old line.
        let paired_reflow = has_hidden(old, Side::Old, new_words.as_ref())
            && has_hidden(new, Side::New, old_words.as_ref());
        let hide_old = new_words.as_ref().filter(|_| paired_reflow);
        let hide_new = old_words.as_ref().filter(|_| paired_reflow);
        let mut new_rows: Vec<Row> = unpaired(new, Side::New, emphasis, hide_new).collect();
        // The old lines a reflow hides are the ones its context rows stand
        // for, in order, so that their records state git's change.
        let mut hidden_lines = old
            .lines
            .iter()
            .enumerate()
            .filter(|&(offset, text)| {
                let reflowed = hide_old.is_some_and(|words| words_in(text, words));
                is_hidden(emphasis, Side::Old, old.index + offset, text, reflowed)
            })
            .map(|(offset, _)| old.number + offset);
        let mut last_hidden = None;
        for row in &mut new_rows {
            if let Row::Context {
                old: old_line, new, ..
            } = row
            {
                let paired = hidden_lines.next().or(last_hidden).unwrap_or(*new);
                last_hidden = Some(paired);
                *old_line = paired;
            }
        }
        // Hidden lines past the last context row are its too.
        if let Some(Row::Context { hidden, .. }) = new_rows
            .iter_mut()
            .rev()
            .find(|row| matches!(row, Row::Context { .. }))
        {
            hidden.extend(hidden_lines);
        }
        return unpaired(old, Side::Old, emphasis, hide_old)
            .chain(new_rows)
            .collect();
    }

    let mut rows = Vec::new();
    for (offset, (&old_text, &new_text)) in old.lines.iter().zip(new.lines).enumerate() {
        let (old_spans, new_spans) = match emphasis {
            Emphasis::Tokens { .. } => (
                emphasis.spans(Side::Old, old.index + offset).to_vec(),
                emphasis.spans(Side::New, new.index + offset).to_vec(),
            ),
            Emphasis::Words => word_spans(old_text, new_text),
        };
        let (old_number, new_number) = (old.number + offset, new.number + offset);
        let lost_only = new_spans.is_empty() && !old_spans.is_empty();
        // A token diff leaves a line without spans when only its layout
        // changed; a word diff, when its text is equal.
        let gained_only = old_spans.is_empty() && (by_tokens || !new_spans.is_empty());
        let renamed = match emphasis {
            Emphasis::Tokens { renamed, .. } => *renamed,
            Emphasis::Words => None,
        };
        if let Some(row) = replaced_row(
            old_text, new_text, &old_spans, &new_spans, old_number, new_number, renamed,
        ) {
            rows.push(row);
            continue;
        }
        if old_text == new_text || lost_only || gained_only {
            rows.push(
                if old_text == new_text || (new_spans.is_empty() && old_spans.is_empty()) {
                    Row::context(new_text, old_number, new_number)
                } else if lost_only {
                    Row::Changed {
                        change: Change::Lost,
                        text: old_text,
                        spans: with_dangling_space(old_text, old_spans, new_text),
                        old: Some(old_number),
                        new: Some(new_number),
                    }
                } else {
                    Row::Changed {
                        change: Change::Gained,
                        text: new_text,
                        spans: with_dangling_space(new_text, new_spans, old_text),
                        old: Some(old_number),
                        new: Some(new_number),
                    }
                },
            );
        } else {
            // Each line's pair together, so that it reads as one line changed.
            rows.push(Row::Changed {
                change: Change::Removed,
                text: old_text,
                spans: old_spans,
                old: Some(old_number),
                new: None,
            });
            rows.push(Row::Changed {
                change: Change::Added,
                text: new_text,
                spans: new_spans,
                old: None,
                new: Some(new_number),
            });
        }
    }
    rows
}

const OPENERS: [char; 2] = ['(', '['];

pub(super) const CLOSERS: [char; 5] = [',', ';', ')', ']', '}'];

/// `spans` with each taking the whitespace before it where a `,`, `;` or
/// closing bracket follows it and `other`, the line without the spans, has
/// no such whitespace left dangling (`'a'[- as any-],`).
fn with_dangling_space(text: &str, spans: Vec<Range<usize>>, other: &str) -> Vec<Range<usize>> {
    let mut previous_end = 0;
    let widened: Vec<Range<usize>> = spans
        .iter()
        .map(|span| {
            let followed = text
                .get(span.end..)
                .is_some_and(|rest| rest.starts_with(CLOSERS));
            let before = text.get(..span.start).unwrap_or_default();
            let start = before.trim_end().len().max(previous_end);
            previous_end = span.end;
            if followed && !before.trim().is_empty() {
                start..span.end
            } else {
                span.clone()
            }
        })
        .collect();
    let mut rest = String::new();
    let mut cursor = 0;
    for span in &widened {
        rest.push_str(text.get(cursor..span.start).unwrap_or_default());
        cursor = span.end;
    }
    rest.push_str(text.get(cursor..).unwrap_or_default());
    if rest.trim() == other.trim() {
        widened
    } else {
        spans
    }
}

/// `spans` with the `,` and `;` that end the line changed too, those past
/// the ones `other` ends with: a span that reaches them takes them, or they
/// are a span of their own.
fn with_trailing_separators(text: &str, spans: &[Range<usize>], other: &str) -> Vec<Range<usize>> {
    let ending = |line: &'_ str| -> (usize, String) {
        let trimmed = line.trim_end();
        let kept = trimmed.trim_end_matches(SEPARATORS).len();
        (kept, trimmed.get(kept..).unwrap_or_default().to_owned())
    };
    let ((kept, separators), (_, other_separators)) = (ending(text), ending(other));
    let shared = separators
        .chars()
        .zip(other_separators.chars())
        .take_while(|(left, right)| left == right)
        .count();
    let changed = kept + shared..kept + separators.len();
    if changed.is_empty() {
        return spans.to_vec();
    }
    let mut spans = spans.to_vec();
    match spans.iter().position(|span| span.end >= changed.start) {
        Some(index) => match spans.get_mut(index) {
            Some(span) if span.start <= changed.start => span.end = span.end.max(changed.end),
            _ => spans.insert(index, changed),
        },
        None => spans.push(changed),
    }
    spans
}

/// The row for a pair of lines that lost and gained spans and are otherwise
/// the same text: one span replaced by another, or more changes that the
/// unchanged text outweighs, so that the line still reads as itself.
fn replaced_row<'a>(
    old_text: &'a str,
    new_text: &'a str,
    old_spans: &[Range<usize>],
    new_spans: &[Range<usize>],
    old: usize,
    new: usize,
    renamed: Option<(&str, &str)>,
) -> Option<Row<'a>> {
    // The rows can align a line the token diff moved with its copy; it is
    // context there, not replaced by itself.
    if old_text == new_text
        || old_spans.is_empty()
        || new_spans.is_empty()
        || has_markers(old_text)
        || has_markers(new_text)
    {
        return None;
    }
    // The token diff can match a line's last `,` or `;` elsewhere when the
    // value before it was swapped (`context: {+eventContext,+}`).
    let (pieces, old_spans, new_spans) =
        if let Some(pieces) = interleaved(old_text, new_text, old_spans, new_spans) {
            (pieces, old_spans.to_vec(), new_spans.to_vec())
        } else {
            let old_spans = with_trailing_separators(old_text, old_spans, new_text);
            let new_spans = with_trailing_separators(new_text, new_spans, old_text);
            let pieces = interleaved(old_text, new_text, &old_spans, &new_spans)?;
            (pieces, old_spans, new_spans)
        };
    let (old_spans, new_spans) = (&old_spans[..], &new_spans[..]);
    // A `,` or `;` that changed at the end of the line goes with its one
    // replaced span.
    let significant = |text: &str, spans: &[Range<usize>]| {
        let end = text.trim_end().len();
        spans
            .iter()
            .filter(|span| {
                let trailing_separators = span.end >= end
                    && text.get((*span).clone()).is_some_and(|spanned| {
                        !spanned.is_empty() && spanned.trim_matches(SEPARATORS).is_empty()
                    });
                !trailing_separators
            })
            .count()
    };
    let one_replaced_span = significant(old_text, old_spans) == 1
        && significant(new_text, new_spans) == 1
        && pieces
            .windows(2)
            .any(|pair| matches!(pair, [Piece::Removed(_), Piece::Added(_)]));
    let (changed, kept) = pair_changed_and_kept(old_text, old_spans, new_text, new_spans);
    if !one_replaced_span && !names_replaced(&pieces) && changed >= kept {
        return None;
    }
    // The key of a renamed field may be the only word on its line.
    let renames_key = renamed.is_some_and(|(old_name, new_name)| {
        pieces.windows(2).any(|pair| {
            matches!(pair, [Piece::Removed(old), Piece::Added(new)]
                if *old == old_name && *new == new_name)
        })
    });
    let pieces = only_growth(pieces);
    // A line that kept no word was replaced whole, not changed inside.
    let keeps_text = pieces.iter().any(|piece| {
        matches!(piece, Piece::Unchanged(text)
            if text.chars().any(|character| character.is_alphanumeric() || character == '_'))
    });
    if !keeps_text && !renames_key {
        return None;
    }
    let mut pieces = renumbered_words(pieces);
    let before = match pieces.first() {
        Some(Piece::Unchanged(text)) => {
            let text = *text;
            pieces.remove(0);
            text
        }
        _ => "",
    };
    Some(Row::Replaced {
        before,
        pieces,
        old,
        new,
        hidden: Vec::new(),
    })
}

/// Whether each change of the line is a name replaced by a name, around
/// the same punctuation: one statement with renamed parts
/// (`{+s+}[-c-].{+Side+}[-Radius-] *= factor`), not another statement. It
/// renames at most one name more than it keeps, or it reads as rewritten.
fn names_replaced(pieces: &[Piece]) -> bool {
    let is_name = |text: &str| {
        !text.is_empty()
            && text
                .chars()
                .all(|character| character.is_alphanumeric() || character == '_')
    };
    let kept_words: usize = pieces
        .iter()
        .map(|piece| match piece {
            Piece::Unchanged(text) => text
                .split(|character: char| !character.is_alphanumeric() && character != '_')
                .filter(|word| !word.is_empty())
                .count(),
            _ => 0,
        })
        .sum();
    // A changed first word followed by a space is a keyword or a statement's
    // head (`if` to `while`), whose change makes another statement.
    let indentation = match pieces.first() {
        Some(Piece::Unchanged(text)) if text.trim().is_empty() => 1,
        _ => 0,
    };
    if let Some([Piece::Removed(_), Piece::Added(_), Piece::Unchanged(after)]) =
        pieces.get(indentation..indentation + 3)
        && after.starts_with(char::is_whitespace)
    {
        return false;
    }
    let mut renamed = 0;
    let mut rest = pieces;
    loop {
        match rest {
            [Piece::Removed(old), Piece::Added(new), after @ ..]
                if is_name(old) && is_name(new) =>
            {
                renamed += 1;
                rest = after;
            }
            [Piece::Unchanged(_), after @ ..] => rest = after,
            [] => return renamed <= kept_words + 1,
            _ => return false,
        }
    }
}

/// The pieces as shown: each replaced span's new text before its old text,
/// so the line reads as it is now.
pub(super) fn added_first<'p, 'a>(pieces: &'p [Piece<'a>]) -> Vec<&'p Piece<'a>> {
    let mut ordered = Vec::with_capacity(pieces.len());
    let mut index = 0;
    while let Some(piece) = pieces.get(index) {
        if let (Piece::Removed(_), Some(added @ Piece::Added(_))) = (piece, pieces.get(index + 1)) {
            ordered.extend([added, piece]);
            index += 2;
        } else {
            ordered.push(piece);
            index += 1;
        }
    }
    ordered
}

/// Whether `text` holds the plain notation's markers, which more of them
/// would make ambiguous.
pub(super) fn has_markers(text: &str) -> bool {
    ["[-", "-]", "{+", "+}"]
        .iter()
        .any(|marker| text.contains(marker))
}

/// A replaced span whose new text starts or ends with its old text (`3` to
/// `33`), or the reverse, as the text it gained or lost beside what it kept.
fn only_growth(pieces: Vec<Piece<'_>>) -> Vec<Piece<'_>> {
    let mut grown = Vec::with_capacity(pieces.len());
    let mut pieces = pieces.into_iter().peekable();
    while let Some(piece) = pieces.next() {
        let (Piece::Removed(old), Some(Piece::Added(new))) = (&piece, pieces.peek()) else {
            grown.push(piece);
            continue;
        };
        let (old, new) = (*old, *new);
        let split = if let Some(gained) = new.strip_prefix(old) {
            [Piece::Unchanged(old), Piece::Added(gained)]
        } else if let Some(gained) = new.strip_suffix(old) {
            [Piece::Added(gained), Piece::Unchanged(old)]
        } else if let Some(lost) = old.strip_prefix(new) {
            [Piece::Unchanged(new), Piece::Removed(lost)]
        } else if let Some(lost) = old.strip_suffix(new) {
            [Piece::Removed(lost), Piece::Unchanged(new)]
        } else {
            grown.push(piece);
            continue;
        };
        pieces.next();
        grown.extend(split);
    }
    grown
}

/// Each word replaced by itself with another number at its end (`es2020` to
/// `es2022`) as the word and the digits they share, then the digits that
/// changed.
fn renumbered_words(pieces: Vec<Piece<'_>>) -> Vec<Piece<'_>> {
    let mut split = Vec::with_capacity(pieces.len());
    let mut pieces = pieces.into_iter().peekable();
    while let Some(piece) = pieces.next() {
        if let (Piece::Removed(old), Some(Piece::Added(new))) = (&piece, pieces.peek())
            && let Some(kept) = renumbered(old, new)
        {
            let (old, new) = (*old, *new);
            pieces.next();
            split.extend([
                Piece::Unchanged(&new[..kept]),
                Piece::Removed(&old[kept..]),
                Piece::Added(&new[kept..]),
            ]);
        } else {
            split.push(piece);
        }
    }
    split
}

/// Of a word whose number at its end changed, how many bytes the two keep
/// at their start: the word and the digits they share. `None` for a number
/// (`1.5`, `0x10`), which reads as a whole.
fn renumbered(old: &str, new: &str) -> Option<usize> {
    let stem = |word: &str| {
        word.trim_end_matches(|character: char| character.is_ascii_digit())
            .len()
    };
    let length = stem(old);
    let word = old.get(..length)?;
    if !word.starts_with(|character: char| character.is_alphabetic() || character == '_')
        || length != stem(new)
        || new.get(..length) != Some(word)
    {
        return None;
    }
    let shared_digits = old
        .bytes()
        .zip(new.bytes())
        .skip(length)
        .take_while(|(left, right)| left == right)
        .count();
    let kept = length + shared_digits;
    (kept < old.len() && kept < new.len()).then_some(kept)
}

/// Shows a line in a line diff, which ignores whitespace, whose only change
/// git sees is its carriage return or its indentation as a `~` row marking
/// it (`␍`, or the indentation gained or lost after what both keep), not as
/// an unchanged line; a row marking a relined end (`⏎`) gets these marks
/// too.
pub(super) fn mark_whitespace<'a>(
    rows: Vec<Row<'a>>,
    old_text: &[&'a str],
    new_text: &[&'a str],
    lines: Option<&FileLines>,
    marked: impl Fn(usize) -> bool,
) -> Vec<Row<'a>> {
    let Some(lines) = lines else {
        return rows;
    };
    let return_piece = |old: usize, new: usize| carriage_return(lines, old, new);
    rows.into_iter()
        .map(|row| match row {
            Row::Replaced {
                ref pieces,
                old,
                new,
                ..
            } if matches!(pieces[..], [Piece::Added("⏎") | Piece::Removed("⏎")]) => {
                let end = return_piece(old, new)
                    .into_iter()
                    .chain(pieces.clone())
                    .collect();
                whitespace_row(old_text, new_text, old, new, end).unwrap_or(row)
            }
            Row::Context {
                old,
                new,
                ref hidden,
                ..
            } if hidden.is_empty()
                && marked(new)
                && (lines.is_changed(Some(old), None) || lines.is_changed(None, Some(new))) =>
            {
                let end = return_piece(old, new).into_iter().collect();
                whitespace_row(old_text, new_text, old, new, end).unwrap_or(row)
            }
            row => row,
        })
        .collect()
}

/// The `~` row of the whitespace gained or lost at the end of a line, and of
/// its carriage return; `None` for neither.
pub(super) fn line_end_row<'a>(
    old_line: &'a str,
    new_line: &'a str,
    old: usize,
    new: usize,
    carriage_return: Option<Piece<'a>>,
) -> Option<Row<'a>> {
    let (old_end, new_end) = (
        old_line.get(old_line.trim_end().len()..)?,
        new_line.get(new_line.trim_end().len()..)?,
    );
    let mut pieces: Vec<Piece> = if old_end == new_end {
        Vec::new()
    } else {
        [Piece::Removed(old_end), Piece::Added(new_end)]
            .into_iter()
            .filter(|piece| !matches!(piece, Piece::Removed("") | Piece::Added("")))
            .collect()
    };
    pieces.extend(carriage_return);
    (!pieces.is_empty()).then_some(Row::Replaced {
        before: new_line.trim_end(),
        pieces,
        old,
        new,
        hidden: Vec::new(),
    })
}

/// The one stretch of `line` that holds `name` and without which the line is
/// `other`, whitespace aside; `None` when `other` keeps no word of the line.
pub(super) fn only_stretch(line: &str, other: &str, name: &str) -> Option<Range<usize>> {
    let (mut start, suffix) = shared_ends(line, other);
    let mut end = line.len() - suffix;
    let replaced = other.get(start..other.len() - suffix)?;
    if !replaced.trim().is_empty() || !has_word(other) {
        return None;
    }
    // Text that repeats on both sides of the stretch leaves a choice of where
    // it starts: after a space or closing delimiter where it can.
    while let Some(last) = line.get(..start)?.chars().next_back()
        && !last.is_whitespace()
        && !">})]".contains(last)
        && line.get(start..end)?.ends_with(last)
    {
        start -= last.len_utf8();
        end -= last.len_utf8();
    }
    let stretch = start..end;
    (!occurrences(line.get(stretch.clone())?.as_bytes(), name).is_empty()).then_some(stretch)
}

/// The `~` row of a line whose only change is its indentation or what `end`
/// marks after its text (its carriage return or line break); `None` for
/// another change or none.
fn whitespace_row<'a>(
    old_text: &[&'a str],
    new_text: &[&'a str],
    old: usize,
    new: usize,
    end: Vec<Piece<'a>>,
) -> Option<Row<'a>> {
    let old_line = *old_text.get(old.checked_sub(1)?)?;
    let new_line = *new_text.get(new.checked_sub(1)?)?;
    let reindented = old_line != new_line && old_line.trim_start() == new_line.trim_start();
    if !reindented {
        return (!end.is_empty()).then_some(Row::Replaced {
            before: new_line,
            pieces: end,
            old,
            new,
            hidden: Vec::new(),
        });
    }
    let indentation = |line: &str| line.len() - line.trim_start().len();
    let (old_indentation, new_indentation) = (indentation(old_line), indentation(new_line));
    let mut shared =
        shared_prefix_length(old_line, new_line).min(old_indentation.min(new_indentation));
    while !new_line.is_char_boundary(shared) {
        shared -= 1;
    }
    let mut pieces = vec![
        Piece::Removed(old_line.get(shared..old_indentation)?),
        Piece::Added(new_line.get(shared..new_indentation)?),
        Piece::Unchanged(new_line.get(new_indentation..)?),
    ];
    pieces.extend(end);
    pieces.retain(|piece| match piece {
        Piece::Unchanged(text) | Piece::Removed(text) | Piece::Added(text) => !text.is_empty(),
    });
    Some(Row::Replaced {
        before: new_line.get(..shared)?,
        pieces,
        old,
        new,
        hidden: Vec::new(),
    })
}

/// The two lines as one sequence of unchanged text and the spans each side
/// has in place, removed before added where both start at the same place.
/// `None` when the text outside the spans differs other than in whitespace.
///
/// Whitespace is not a token: whitespace one side has against one of its
/// spans is part of that change (`[-(_, -]pixels`); any other difference in
/// whitespace is formatting, shown as the new line has it, unmarked.
fn interleaved<'a>(
    old_text: &'a str,
    new_text: &'a str,
    old_spans: &[Range<usize>],
    new_spans: &[Range<usize>],
) -> Option<Vec<Piece<'a>>> {
    #[derive(Clone, Copy, PartialEq)]
    enum Kind {
        /// In the old line.
        Unchanged,
        Removed,
        Added,
        /// Whitespace in the new line only, as formatting.
        Spacing,
    }
    let mut ranges: Vec<(Kind, Range<usize>)> = Vec::new();
    let mut push = |kind, range: Range<usize>| match ranges.last_mut() {
        Some((last, last_range)) if *last == kind && last_range.end == range.start => {
            last_range.end = range.end;
        }
        _ => ranges.push((kind, range)),
    };
    // Whether the whitespace at `cursor` belongs to the side's change: it
    // follows the side's last span or runs up to its next one.
    let against_span =
        |text: &str, cursor: usize, last_end: Option<usize>, next: Option<&&Range<usize>>| {
            last_end == Some(cursor)
                || next.is_some_and(|span| {
                    text.get(cursor..span.start)
                        .is_some_and(|gap| gap.chars().all(char::is_whitespace))
                })
        };
    let (mut old_spans, mut new_spans) = (old_spans.iter().peekable(), new_spans.iter().peekable());
    let (mut old_cursor, mut new_cursor) = (0, 0);
    let (mut removed_end, mut added_end) = (None, None);
    loop {
        if let Some(span) = old_spans.next_if(|span| span.start == old_cursor) {
            push(Kind::Removed, span.clone());
            old_cursor = span.end;
            removed_end = Some(old_cursor);
            continue;
        }
        if let Some(span) = new_spans.next_if(|span| span.start == new_cursor) {
            push(Kind::Added, span.clone());
            new_cursor = span.end;
            added_end = Some(new_cursor);
            continue;
        }
        let old_character = old_text.get(old_cursor..)?.chars().next();
        let new_character = new_text.get(new_cursor..)?.chars().next();
        match (old_character, new_character) {
            (None, None) if old_spans.peek().is_none() && new_spans.peek().is_none() => break,
            (Some(old_character), Some(new_character)) if old_character == new_character => {
                let end = old_cursor + old_character.len_utf8();
                push(Kind::Unchanged, old_cursor..end);
                old_cursor = end;
                new_cursor += new_character.len_utf8();
            }
            (Some(old_character), _) if old_character.is_whitespace() => {
                let end = old_cursor + old_character.len_utf8();
                if against_span(old_text, old_cursor, removed_end, old_spans.peek()) {
                    push(Kind::Removed, old_cursor..end);
                    removed_end = Some(end);
                }
                old_cursor = end;
            }
            (_, Some(new_character)) if new_character.is_whitespace() => {
                let end = new_cursor + new_character.len_utf8();
                if against_span(new_text, new_cursor, added_end, new_spans.peek()) {
                    push(Kind::Added, new_cursor..end);
                    added_end = Some(end);
                } else {
                    push(Kind::Spacing, new_cursor..end);
                }
                new_cursor = end;
            }
            _ => return None,
        }
    }
    ranges
        .into_iter()
        .map(|(kind, range)| {
            Some(match kind {
                Kind::Unchanged => Piece::Unchanged(old_text.get(range)?),
                Kind::Removed => Piece::Removed(old_text.get(range)?),
                Kind::Added => Piece::Added(new_text.get(range)?),
                Kind::Spacing => Piece::Unchanged(new_text.get(range)?),
            })
        })
        .collect()
}

/// Changed byte ranges of a pair of lines, by word.
pub(super) fn word_spans(old: &str, new: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    let (old_words, new_words) = (words(old), words(new));
    let (mut old_spans, mut new_spans) = (Vec::new(), Vec::new());
    for operation in patience(&slices(old, &old_words), &slices(new, &new_words)) {
        if operation.tag() == DiffTag::Equal {
            continue;
        }
        push_merged(&mut old_spans, bounds(&old_words, operation.old_range()));
        push_merged(&mut new_spans, bounds(&new_words, operation.new_range()));
    }
    (old_spans, new_spans)
}

fn bounds(words: &[Range<usize>], indices: Range<usize>) -> Option<Range<usize>> {
    if indices.is_empty() {
        return None;
    }
    let first = words.get(indices.start)?;
    let last = words.get(indices.end - 1)?;
    Some(first.start..last.end)
}

fn push_merged(spans: &mut Vec<Range<usize>>, range: Option<Range<usize>>) {
    let Some(range) = range else {
        return;
    };
    match spans.last_mut() {
        Some(last) if last.end >= range.start => last.end = range.end,
        _ => spans.push(range),
    }
}

/// Runs of word characters and of whitespace; any other character alone.
fn words(text: &str) -> Vec<Range<usize>> {
    #[derive(Clone, Copy, PartialEq)]
    enum Class {
        Word,
        Space,
        Punctuation,
    }
    let mut words: Vec<Range<usize>> = Vec::new();
    let mut previous = None;
    for (start, character) in text.char_indices() {
        let class = if character.is_alphanumeric() || character == '_' {
            Class::Word
        } else if character.is_whitespace() {
            Class::Space
        } else {
            Class::Punctuation
        };
        let end = start + character.len_utf8();
        match words.last_mut() {
            Some(last) if previous == Some(class) && class != Class::Punctuation => last.end = end,
            _ => words.push(start..end),
        }
        previous = Some(class);
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A single span, which clippy reads as a mistyped range in a literal.
    fn one(span: Range<usize>) -> Vec<Range<usize>> {
        vec![span]
    }

    #[test]
    fn a_span_before_a_closer_takes_the_space_it_leaves() {
        let text = "f('a' as any, b)";
        assert_eq!(
            with_dangling_space(text, one(6..12), "f('a', b)"),
            one(5..12)
        );
        let kept = "f(a, b )";
        assert_eq!(with_dangling_space("f(a, b c)", one(7..8), kept), one(7..8));
    }

    #[test]
    fn a_member_is_the_one_stretch_its_line_lost() {
        let stretch = |line: &'static str, other, name| {
            only_stretch(line, other, name).and_then(|range| line.get(range))
        };
        assert_eq!(
            stretch("{ rate() {} run() {} }", "{ run() {} }", "rate"),
            Some("rate() {} ")
        );
        assert_eq!(
            stretch(r#""a": 1, "c": 5, "b": 2"#, r#""a": 1, "b": 2"#, "c"),
            Some(r#""c": 5, "#)
        );
        assert_eq!(
            stretch("class A { b() {} }", "class A {  }", "b"),
            Some("b() {}")
        );
        assert_eq!(stretch("class A { b() {} }", "class C {  }", "b"), None);
        assert_eq!(stretch("let ab = 1;", "let b = 1;", "ab"), None);
        assert_eq!(stretch("a() {}", "}", "a"), None);
    }

    #[test]
    fn widened_spans_do_not_overlap() {
        assert_eq!(
            with_dangling_space("x = a b;", vec![4..6, 6..7], "x = ;"),
            [4..6, 6..7]
        );
    }

    #[test]
    fn a_trailing_separator_joins_the_span_only_where_the_other_line_lacks_it() {
        let other = "context: new A({";
        assert_eq!(
            with_trailing_separators("context: value,", &one(9..14), other),
            one(9..15)
        );
        assert_eq!(
            with_trailing_separators("key: d,", &one(5..6), "key: a.b(c),"),
            one(5..6)
        );
        assert_eq!(
            with_trailing_separators("\"v\" ,", &one(1..2), "\"w\""),
            [1..2, 4..5]
        );
        assert_eq!(with_trailing_separators("a,,", &one(0..2), "b"), one(0..3));
        assert_eq!(
            with_trailing_separators("a,  ", &one(2..4), "b"),
            [1..2, 2..4]
        );
        assert_eq!(
            with_trailing_separators("foo(a);,", &one(4..5), "foo(b);"),
            [4..5, 7..8]
        );
    }
}
