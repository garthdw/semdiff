//! The rows around the changes, with the rest folded, and what names a place in
//! them: the enclosing blocks and the members with a block of their own.

use std::cmp::Reverse;
use std::ops::RangeInclusive;

use crate::render::rows::{Change, Row, one_side, text_line};
use semdiff_core::file_lines::{FileLines, contains_line};
use semdiff_core::model::{ChangeKind, EntityChange, NestedMember};
use semdiff_lang_api::FastMap;
use semdiff_lang_api::extract::Span;
use semdiff_staging::line_diff::ChangedRun;
use semdiff_staging::work::{Work, did};
use semdiff_staging::{Side, Sides, StagePlan};

/// The name of the block each hunk of a line diff is in, by the index of the
/// hunk's first row, and the lines to say with it.
pub(super) type HunkBlocks = FastMap<usize, (String, Option<RangeInclusive<usize>>)>;

/// See `EntityTag::along`.
pub(super) fn held_members(
    plan: &StagePlan,
    entity: &EntityChange,
    entities: &[EntityChange],
) -> Vec<ChangedRun> {
    let side = match entity.change {
        ChangeKind::Added => Side::New,
        ChangeKind::Deleted => Side::Old,
        _ => return Vec::new(),
    };
    entity
        .members
        .iter()
        .filter_map(|member| {
            entities
                .iter()
                .filter(|other| {
                    let old_id = other.old_id.as_ref().unwrap_or(&other.id);
                    *side.pick(old_id, &other.id) == member.id
                })
                .filter_map(|other| side.pick(&other.old_span, &other.new_span).as_ref())
                .find(|span| span.start_line == member.start_line)
        })
        .filter(|span| plan.owner_at(side, span.start_byte) == Some(entity.id.as_str()))
        .map(|span| {
            let lines = span.start_line..span.end_line + 1;
            side.pick((lines.clone(), 0..0), (0..0, lines))
        })
        .collect()
}

/// Each of `members` (on `side`) as (its first line, label): its name and
/// where it went (`area, moved to Circle`) or came from.
pub(super) fn member_labels(
    members: &[NestedMember],
    entities: &[EntityChange],
    side: Side,
) -> Vec<(usize, String)> {
    let labels: Vec<(usize, String, Option<usize>)> = members
        .iter()
        .map(|member| {
            let change = entities.iter().find(|entity| {
                let (id, span) = match side {
                    Side::New => (&entity.id, entity.new_span.as_ref()),
                    Side::Old => (
                        entity.old_id.as_ref().unwrap_or(&entity.id),
                        entity.old_span.as_ref(),
                    ),
                };
                *id == member.id && span.is_some_and(|span| span.start_line == member.start_line)
            });
            let name = &member.name;
            // The line on the other side, where it went or came from.
            let other_line = change
                .and_then(|change| match side {
                    Side::New => change.old_span.as_ref(),
                    Side::Old => change.new_span.as_ref(),
                })
                .map(|span| span.start_line);
            let label = match change {
                None => format!("{name}, unchanged"),
                Some(change) => {
                    let (other, direction) = match side {
                        Side::New => (
                            change.old_breadcrumb.as_ref().unwrap_or(&change.breadcrumb),
                            "from",
                        ),
                        Side::Old => (&change.breadcrumb, "to"),
                    };
                    // Past the path; the name only when it differs.
                    let shown = other.len().saturating_sub(usize::from(!change.renamed));
                    let place = other.get(1..shown).unwrap_or_default().join(" › ");
                    if !change.moved {
                        name.clone()
                    } else if place.is_empty() {
                        format!("{name}, moved {direction} the top level")
                    } else {
                        format!("{name}, moved {direction} {place}")
                    }
                }
            };
            (member.start_line, label, other_line)
        })
        .collect();
    // Twins that went to one place say which is which.
    labels
        .iter()
        .map(|(start_line, label, other_line)| {
            let twins = labels.iter().filter(|(_, other, _)| other == label).count();
            match other_line {
                Some(line) if twins > 1 => (*start_line, format!("{label} L{line}")),
                _ => (*start_line, label.clone()),
            }
        })
        .collect()
}

/// The scope of each hunk of a line diff that starts inside one, by the
/// index of the hunk's first row: the lines above its first changed line
/// that open the blocks it is in, outermost first. Lines the hunk shows are
/// left out.
pub(super) fn hunk_scopes(rows: &[Row], old: &[&str], new: &[&str]) -> HunkBlocks {
    let mut scopes = FastMap::default();
    let mut start = 0;
    for hunk in rows.split(|row| matches!(row, Row::Elided(_))) {
        let hunk_start = start;
        start += hunk.len() + 1;
        let Some(changed) = hunk
            .iter()
            .filter(|row| matches!(row, Row::Changed { .. } | Row::Replaced { .. }))
            .find_map(Row::lines)
        else {
            continue;
        };
        // A removed line's scope is on the old side.
        let on_new = changed.1.is_some();
        let side = |(old, new): (Option<usize>, Option<usize>)| if on_new { new } else { old };
        let (Some(changed), Some(shown)) = (
            side(changed),
            hunk.iter().filter_map(Row::lines).find_map(side),
        ) else {
            continue;
        };
        let lines = if on_new { new } else { old };
        let scope: Vec<&str> = scope_of(lines, changed.saturating_sub(1))
            .into_iter()
            .filter(|&(line, _)| line + 1 < shown)
            .map(|(_, crumb)| crumb)
            .collect();
        if !scope.is_empty() {
            scopes.insert(hunk_start, (scope.join(" › "), None));
        }
    }
    scopes
}

/// The lines above `line` (0-based) that open the blocks it is in,
/// outermost first: each one less indented than every line between it and
/// `line`, that ends in an opener. A less indented line that opens nothing
/// is a scope that cannot be named, so the chain ends below it.
fn scope_of<'a>(lines: &[&'a str], line: usize) -> Vec<(usize, &'a str)> {
    let indent = |text: &str| text.len() - text.trim_start().len();
    // A blank line has no indentation of its own: it is in the block of the
    // line below it.
    let mut current = lines
        .get(line..)
        .unwrap_or_default()
        .iter()
        .find(|text| !text.trim().is_empty())
        .map_or(0, |text| indent(text));
    let mut scope = Vec::new();
    for (index, text) in lines
        .get(..line)
        .unwrap_or_default()
        .iter()
        .enumerate()
        .rev()
    {
        if current == 0 {
            break;
        }
        let trimmed = text.trim();
        if trimmed.is_empty()
            || ["//", "#", "/*", "*", "--", ";"]
                .iter()
                .any(|comment| trimmed.starts_with(comment))
            || indent(text) >= current
        {
            continue;
        }
        let Some(opened) = trimmed.strip_suffix(['{', '[', '(', ':']) else {
            break;
        };
        current = indent(text);
        let crumb = opened
            .trim_end()
            .trim_end_matches(['=', ':'])
            .trim_start_matches(['}', ')', ']'])
            .trim();
        if !crumb.is_empty() {
            scope.push((index, crumb));
        }
    }
    scope.reverse();
    scope
}

/// A data file's line diff with each hunk cut to the block it is in, and
/// those blocks by the index of the hunk's first row, with the new lines it
/// shows: a syntax error leaves no entities to head the hunks
/// (`json_syntax_error`). A hunk starts at the line that opens its
/// innermost block around all its changes, and leaves out less indented lines past its last change.
pub(super) fn enclose_in_blocks<'a>(
    rows: Vec<Row<'a>>,
    old: &[&str],
    new: &[&str],
) -> (Vec<Row<'a>>, HunkBlocks) {
    let indent = |text: &str| text.len() - text.trim_start().len();
    let mut enclosed: Vec<Row> = Vec::with_capacity(rows.len());
    let mut blocks = FastMap::default();
    let mut rows = rows.into_iter().peekable();
    // Lines cut from the hunk above a `⋯` row, which it counts.
    let mut cut = 0;
    while let Some(row) = rows.next() {
        if let Row::Elided(count) = row {
            enclosed.push(Row::Elided(count + std::mem::take(&mut cut)));
            continue;
        }
        let mut hunk = vec![row];
        while let Some(row) = rows.next_if(|row| !matches!(row, Row::Elided(_))) {
            hunk.push(row);
        }
        let first_change = hunk.iter().find(|row| row.is_change()).and_then(Row::lines);
        // A removed line's block is on the old side.
        let on_new = first_change.is_some_and(|(_, new)| new.is_some());
        let lines = if on_new { new } else { old };
        let line_of = |row: &Row| {
            let (old, new) = row.lines()?;
            if on_new { new } else { old }
        };
        // The block that holds every change.
        let scope = hunk
            .iter()
            .filter(|row| row.is_change())
            .filter_map(line_of)
            .map(|line| scope_of(lines, line.saturating_sub(1)))
            .reduce(|mut shared, scope| {
                let common = shared
                    .iter()
                    .zip(&scope)
                    .take_while(|(shared, other)| shared == other)
                    .count();
                shared.truncate(common);
                shared
            })
            .unwrap_or_default();
        if let Some(&(opener, _)) = scope.last() {
            let start = hunk
                .iter()
                .position(|row| line_of(row) == Some(opener + 1))
                .unwrap_or_default();
            hunk.drain(..start);
            if let Some(Row::Elided(count)) = enclosed.last_mut() {
                *count += start;
            }
            let opener_indent = lines.get(opener).map_or(0, |text| indent(text));
            let last_change = hunk.iter().rposition(Row::is_change).unwrap_or_default();
            let end = hunk
                .iter()
                .enumerate()
                .skip(last_change + 1)
                .find(|(_, row)| {
                    line_of(row)
                        .and_then(|line| text_line(lines, line))
                        .is_some_and(|text| !text.trim().is_empty() && indent(text) < opener_indent)
                })
                .map_or(hunk.len(), |(index, _)| index);
            cut = hunk.len() - end;
            hunk.truncate(end);
            let names: Vec<&str> = scope
                .iter()
                .map(|(_, crumb)| crumb.trim_matches('"'))
                .collect();
            let shown = || hunk.iter().filter_map(|row| row.lines()?.1);
            let span = shown().min().zip(shown().max());
            blocks.insert(
                enclosed.len(),
                (names.join(" › "), span.map(|(first, last)| first..=last)),
            );
        }
        enclosed.append(&mut hunk);
    }
    (enclosed, blocks)
}

fn flush_hidden<'a>(windowed: &mut Vec<Row<'a>>, hidden: &mut Vec<Row<'a>>, nested: &mut bool) {
    let run = std::mem::take(hidden);
    // A line of another entity is never shown, even alone.
    let nested = std::mem::take(nested);
    if matches!(run.as_slice(), [Row::Context { .. }]) && !nested {
        windowed.extend(run);
    } else if !run.is_empty() {
        windowed.push(Row::Elided(run.len()));
    }
}

/// Replaces runs of unchanged rows farther than `context` from a change by
/// an `Elided` row, and the unchanged lines of other entities (`nested`) too.
/// A run of one line is shown rather than elided. The lines of a changed
/// entity inside (`changed_inside`, its lines and the row naming it) are
/// that row instead, so that no elision calls them unchanged; a changed line
/// that the block's own entity shares with it stays, above that row, unless
/// the entity inside shows all of it.
/// `git_lines`: with records, git's changed lines; a context row git changes
/// (a reindented line) is staged by its unit, so it is never folded.
pub(super) fn window<'a>(
    rows: Vec<Row<'a>>,
    context: usize,
    (old_nested, nested): (&[RangeInclusive<usize>], &[RangeInclusive<usize>]),
    changed_inside: &'a [Inside],
    git_lines: Option<&FileLines>,
) -> Vec<Row<'a>> {
    // Lines changed inside another entity are shown with that entity; one
    // shown in a block of its own is a row naming it, once.
    let mut rows_outside = Vec::with_capacity(rows.len());
    let mut named = None;
    for row in rows {
        let (old_line, new_line) = row.lines().unwrap_or_default();
        let inside = changed_inside
            .iter()
            .enumerate()
            .find_map(|(index, inside)| {
                let line = inside.side.pick(old_line, new_line)?;
                inside
                    .lines
                    .contains(&line)
                    .then_some((index, inside, line))
            });
        if let Some((index, inside, line)) = inside {
            let nested = inside.side.pick(old_nested, nested);
            let shown_in_full = inside.whole && one_side(&row).is_some();
            if inside.keeps_shared
                && row.is_change()
                && !shown_in_full
                && !contains_line(nested, line)
            {
                rows_outside.push(row);
            }
            if named != Some(index) {
                rows_outside.push(inside.row());
            }
            named = Some(index);
            continue;
        }
        let keep = match &row {
            Row::Changed {
                change: Change::Removed,
                old: Some(line),
                ..
            } => !contains_line(old_nested, *line),
            Row::Changed {
                change: Change::Added,
                new: Some(line),
                ..
            } => !contains_line(nested, *line),
            _ => true,
        };
        if keep {
            if !matches!(
                row,
                Row::Changed {
                    change: Change::Removed,
                    ..
                }
            ) {
                named = None;
            }
            rows_outside.push(row);
        }
    }
    let rows = rows_outside;
    let is_nested: Vec<bool> = rows
        .iter()
        .map(|row| {
            !row.is_change()
                && matches!(row, Row::Context { new, .. } if contains_line(nested, *new))
        })
        .collect();
    let changed: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.is_change())
        .map(|(index, _)| index)
        .collect();
    let near_change = |index: usize| {
        let after = changed.partition_point(|&position| position < index);
        changed
            .get(after)
            .is_some_and(|&position| position - index <= context)
            || after
                .checked_sub(1)
                .and_then(|before| changed.get(before))
                .is_some_and(|&position| index - position <= context)
    };
    let mut elided: Vec<bool> = rows
        .iter()
        .zip(&is_nested)
        .enumerate()
        .map(|(index, (row, &in_other_entity))| {
            let staged = matches!(row, Row::Context { old, new, .. }
                if git_lines.is_some_and(|lines| lines.is_changed(Some(*old), Some(*new))));
            matches!(row, Row::Context { .. })
                && !row.is_change()
                && (in_other_entity || (!near_change(index) && !staged))
        })
        .collect();

    // A run of blank lines beside an elision, or partly in it, joins it
    // instead of standing alone.
    let blank = |row: &Row| matches!(row, Row::Context { text, .. } if text.trim().is_empty());
    let mut start = 0;
    while start < rows.len() {
        let length = rows.iter().skip(start).take_while(|row| blank(row)).count();
        if length == 0 {
            start += 1;
            continue;
        }
        let end = start + length;
        let is_elided = |index: usize| elided.get(index) == Some(&true);
        if (start..end).any(is_elided)
            || start.checked_sub(1).is_some_and(is_elided)
            || is_elided(end)
        {
            elided
                .iter_mut()
                .skip(start)
                .take(length)
                .for_each(|flag| *flag = true);
        }
        start = end;
    }

    let mut windowed = Vec::new();
    let mut hidden = Vec::new();
    let mut hidden_nested = false;
    for ((row, elide), nested) in rows.into_iter().zip(elided).zip(is_nested) {
        if elide {
            hidden_nested |= nested;
            hidden.push(row);
        } else {
            flush_hidden(&mut windowed, &mut hidden, &mut hidden_nested);
            windowed.push(row);
        }
    }
    flush_hidden(&mut windowed, &mut hidden, &mut hidden_nested);
    windowed
}

/// How a row that names a child says it changed: `added`, `deleted`, or
/// `changed` for the rest, whose own headers say how.
fn change_word(change: ChangeKind) -> &'static str {
    match change {
        ChangeKind::Added => "added",
        ChangeKind::Deleted => "deleted",
        _ => "changed",
    }
}

/// Children of an entity with blocks of their own, on one side, that changed
/// alike with no other line between them: their lines, and the row naming them.
pub(super) struct Inside {
    pub(super) side: Side,
    pub(super) lines: RangeInclusive<usize>,
    /// Whether the entity shows a line that it has code on too. Not in a line
    /// diff, which would show the child's change as the entity's.
    keeps_shared: bool,
    /// Added or deleted whole, so that their blocks show all of each line.
    whole: bool,
    label: String,
    ids: Vec<String>,
}

impl Inside {
    pub(super) fn row(&self) -> Row<'_> {
        Row::Member {
            label: &self.label,
            children: &self.ids,
        }
    }
}

/// Whether `inner` lies within `outer` and is not the same span. Told by bytes,
/// as an entity and its member can be on one line.
pub(super) fn encloses(outer: &Span, inner: &Span) -> bool {
    (outer.start_byte, outer.end_byte) != (inner.start_byte, inner.end_byte)
        && outer.start_byte <= inner.start_byte
        && inner.end_byte <= outer.end_byte
}

type SpannedEntity<'a> = (&'a Span, &'a EntityChange);

/// The changed entities of a file, to find those around and inside another.
pub(super) struct ChangedEntities<'a> {
    pub(super) entities: &'a [EntityChange],
    /// Those with a place on the new side, and the deleted ones on the old
    /// side, by where they start and the longest first.
    placed: Sides<Vec<SpannedEntity<'a>>>,
    /// Those that a syntax error touches, on the new side.
    broken: Vec<SpannedEntity<'a>>,
}

impl<'a> ChangedEntities<'a> {
    pub(super) fn new(entities: &'a [EntityChange]) -> Self {
        let placed = Sides::of(|side| {
            let mut placed: Vec<SpannedEntity> = entities
                .iter()
                .filter_map(|entity| {
                    let span = match side {
                        Side::New => entity.new_span.as_ref(),
                        Side::Old => entity
                            .old_span
                            .as_ref()
                            .filter(|_| entity.new_span.is_none()),
                    };
                    Some((span?, entity))
                })
                .collect();
            placed.sort_by_key(|(span, _)| (span.start_byte, Reverse(span.end_byte)));
            placed
        });
        let broken = entities
            .iter()
            .filter(|entity| entity.parse_error)
            .filter_map(|entity| Some((entity.new_span.as_ref()?, entity)))
            .collect();
        Self {
            entities,
            placed,
            broken,
        }
    }

    /// Whether an entity with a syntax error has code of its own on `line`
    /// around `span`.
    pub(super) fn has_broken_parent(&self, span: &Span, line: usize) -> bool {
        self.broken.iter().any(|(outer, parent)| {
            did(Work::ChangedCandidate);
            !contains_line(&parent.nested_lines, line) && encloses(outer, span)
        })
    }

    /// The outermost entities within `entity`, whose spans are `old` and `new`.
    pub(super) fn inside(
        &self,
        entity: &EntityChange,
        old: Option<&Span>,
        new: Option<&Span>,
    ) -> Vec<Inside> {
        Self::inside_rows(entity, |side| {
            let placed = self.placed.get(side);
            let outer = side.pick(old, new);
            let starting_inside = outer.map_or_default(|outer| {
                let from = placed.partition_point(|(span, _)| span.start_byte < outer.start_byte);
                let to = placed.partition_point(|(span, _)| span.start_byte <= outer.end_byte);
                placed.get(from..to).unwrap_or_default()
            });
            starting_inside
                .iter()
                .copied()
                .inspect(|_| did(Work::ChangedCandidate))
                .filter(move |(span, _)| outer.is_some_and(|outer| encloses(outer, span)))
        })
    }

    /// The outermost entities other than `entity` whose span on a side
    /// `contains` takes as `entity`'s own.
    pub(super) fn inside_where(
        &self,
        entity: &EntityChange,
        contains: impl Fn(Side, &EntityChange, &Span) -> bool,
    ) -> Vec<Inside> {
        let contains = &contains;
        Self::inside_rows(entity, |side| {
            self.placed
                .get(side)
                .iter()
                .copied()
                .inspect(|_| did(Work::ChangedCandidate))
                .filter(move |(span, other)| contains(side, other, span))
        })
    }

    /// The lines of the outermost of the entities that `candidates` gives for
    /// a side, in the order of `placed`, without `entity`, and the row that
    /// names them there: new lines, or old lines (`Side::Old`) for a child
    /// deleted.
    fn inside_rows<Candidates: Iterator<Item = SpannedEntity<'a>>>(
        entity: &EntityChange,
        candidates: impl Fn(Side) -> Candidates,
    ) -> Vec<Inside> {
        let mut rows = Vec::new();
        for side in Side::BOTH {
            let mut last: Option<&Span> = None;
            let outermost = candidates(side).filter(|(span, other)| {
                // None starts later than the ones after it, so only the last one
                // kept can be around the next.
                let kept = other.id != entity.id && last.is_none_or(|last| !encloses(last, span));
                if kept {
                    last = Some(span);
                }
                kept
            });
            // Children with no line between them, or on one line, that changed
            // alike share a row.
            let mut groups: Vec<(RangeInclusive<usize>, Vec<&EntityChange>, &str)> = Vec::new();
            for (span, other) in outermost {
                let word = change_word(other.change);
                match groups.last_mut() {
                    Some((group, members, group_word))
                        if span.start_line <= group.end() + 1 && *group_word == word =>
                    {
                        *group = *group.start()..=span.end_line;
                        members.push(other);
                    }
                    _ => groups.push((span.lines(), vec![other], word)),
                }
            }
            rows.extend(groups.into_iter().map(|(lines, members, word)| {
                let names: Vec<&str> = members
                    .iter()
                    .map(|member| member.breadcrumb.last().map_or("", String::as_str))
                    .collect();
                Inside {
                    side,
                    keeps_shared: !entity.parse_error,
                    whole: members.iter().all(|member| {
                        matches!(member.change, ChangeKind::Added | ChangeKind::Deleted)
                    }),
                    lines,
                    label: format!("{}, {word} below", names.join(", ")),
                    ids: members.iter().map(|member| member.id.clone()).collect(),
                }
            }));
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blank_changed_line_takes_the_scope_of_the_line_below() {
        let lines = ["menu {", "    quit {", "", "        key: 1;", "    }", "}"];
        assert_eq!(scope_of(&lines, 2), [(0, "menu"), (1, "quit")]);
    }

    #[test]
    fn a_scope_that_cannot_be_named_ends_the_chain() {
        let lines = [
            "menu {",
            "    main { // primary",
            "        items {",
            "            x: 1;",
        ];
        assert_eq!(scope_of(&lines, 3), [(2, "items")]);
    }

    #[test]
    fn a_crumb_drops_the_assignment_or_key_marker_before_its_opener() {
        let lines = ["const config = {", "    \"items\": [", "        1,"];
        assert_eq!(scope_of(&lines, 2), [(0, "const config"), (1, "\"items\"")]);
    }
}
