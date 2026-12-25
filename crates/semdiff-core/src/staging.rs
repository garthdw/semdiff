use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::{Range, RangeInclusive};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use anyhow::{Context, Result, anyhow, bail};
use gix::diff::blob::UnifiedDiff;
use gix::diff::blob::unified_diff::{ConsumeHunk, ContextSize, DiffLineKind, HunkHeader};
use similar::{Algorithm, DiffTag, capture_diff_slices};

use crate::extract::{Entity, trimmed};
use crate::languages::{Body, Language, identifier_kind_ids};
use crate::line_diff::line_diff;
use crate::model::{
    ChangeUnit, LinePair, LineRange, LineRun, StagingEntity, StagingFile, StagingWarning, UnitKind,
    WarningKind,
};
use crate::pairing::Pair;
use crate::parsed::Parsed;
use crate::render::FileLines;
use crate::report::FileChange;
use crate::syntax::{Syntax, SyntaxNode, is_comment};
use crate::tokens::{LeafKind, like_pairs, parse_tree, reparse_tree};
use crate::{FastMap, FastSet};

type EditId = usize;

/// A range of the old side and one of the new.
type OldAndNew = (Range<usize>, Range<usize>);

/// The identifiers of some text, each with where it first occurs.
type Names<'p> = FastMap<&'p str, usize>;

/// One side of a file: its text, entities and syntax tree. A side that does
/// not exist is empty.
struct SideTree {
    language: Language,
    parsed: Option<Parsed>,
    /// `Parsed::staged_span` of each entity, kept because `StagePlan::new`
    /// releases the syntax arena that finding one needs.
    staged_spans: Vec<Range<usize>>,
    /// The innermost entity whose staged span holds each byte.
    innermost: Spans<Option<usize>>,
    /// `(start, entity)` of each staged span, ascending.
    starts: Vec<(usize, usize)>,
    /// `Parsed::identifier_leaves`, from the whole side: `Parsed::leaves`
    /// has only those of changed entities.
    identifier_leaves: Arc<OnceLock<Vec<Range<usize>>>>,
    /// `\r\n` when the side has one anywhere, else `\n`.
    line_break: &'static str,
}

/// A piece of a container (the file, or an entity with a braced body): a
/// statement or a child entity. `slot` also covers the whitespace in front of
/// it, so removing the item takes its leading blank lines with it, and in code
/// the line break that ends its line, so an item never loses or lends the
/// line break between it and its neighbour.
struct Item {
    slot: Range<usize>,
    core: Range<usize>,
    kind: ItemKind,
}

#[derive(Clone, Copy)]
enum ItemKind {
    Statement(u16),
    Entity(usize),
}

impl ItemKind {
    /// The grammar kind of a statement.
    fn statement_name(self, language: Language) -> Option<&'static str> {
        match self {
            Self::Statement(kind) => language.grammar().node_kind_for_id(kind),
            Self::Entity(_) => None,
        }
    }

    fn is_comment(self, language: Language) -> bool {
        self.statement_name(language).is_some_and(is_comment)
    }
}

/// The text of a container is `head`, its items, then `tail`: for a function,
/// the signature up to and including `{`, the body statements, and the closing
/// `}`.
struct Shape {
    head: Range<usize>,
    items: Vec<Item>,
    tail: Range<usize>,
    /// The children that sit inside one of its statements.
    embedded: Vec<usize>,
    /// Its items as a list whose entries a separator joins; empty for other
    /// containers.
    list: List,
    /// The statements opened into a head, members and a tail.
    groups: Vec<Range<usize>>,
    /// See `Body::collection`.
    collection: Option<u16>,
}

/// See `SideTree::frame_lines`.
struct FrameLines {
    head: Option<Range<usize>>,
    tail: Option<Range<usize>>,
    /// From the end of the head to the start of the tail.
    body: Range<usize>,
}

impl SideTree {
    fn new(language: Language, parsed: Option<Parsed>) -> Self {
        let staged_spans = parsed
            .iter()
            .flat_map(|parsed| {
                parsed
                    .entities
                    .iter()
                    .map(|entity| parsed.staged_span(entity))
            })
            .collect::<Vec<_>>();
        // The shortest span is the innermost; of equal ones, the first.
        let innermost = Spans::new(
            staged_spans
                .iter()
                .enumerate()
                .map(|(index, span)| (span.clone(), (span.len(), index))),
            |covering| covering.first().map(|&(_, index)| index),
        );
        let mut starts: Vec<(usize, usize)> = staged_spans
            .iter()
            .enumerate()
            .map(|(index, span)| (span.start, index))
            .collect();
        starts.sort_unstable();
        let line_break = if parsed
            .as_ref()
            .is_some_and(|parsed| parsed.syntax.source().contains("\r\n"))
        {
            "\r\n"
        } else {
            "\n"
        };
        let identifier_leaves = parsed
            .as_ref()
            .map_or_default(|parsed| Arc::clone(&parsed.identifier_leaves));
        Self {
            language,
            parsed,
            staged_spans,
            innermost,
            starts,
            identifier_leaves,
            line_break,
        }
    }

    /// The entities whose staged span starts within `span`, ascending: all
    /// those that may lie within it.
    fn starting_within(&self, span: &Range<usize>) -> Vec<usize> {
        let first = self
            .starts
            .partition_point(|&(start, _)| start < span.start);
        let mut entities: Vec<usize> = self
            .starts
            .get(first..)
            .unwrap_or_default()
            .iter()
            .take_while(|&&(start, _)| start <= span.end)
            .map(|&(_, entity)| entity)
            .collect();
        entities.sort_unstable();
        entities
    }

    fn text(&self) -> &str {
        self.parsed
            .as_ref()
            .map_or("", |parsed| parsed.syntax.source())
    }

    fn entities(&self) -> &[Entity] {
        self.parsed
            .as_ref()
            .map_or(&[], |parsed| parsed.entities.as_slice())
    }

    fn text_of(&self, range: &Range<usize>) -> &str {
        self.text().get(range.clone()).unwrap_or_default()
    }

    /// Whether `member` is on the line that the text of `item`, which holds
    /// it, starts or ends on.
    fn shares_end_line(&self, item: &Item, member: &Item) -> bool {
        [
            item.core.start..member.core.start,
            member.core.end..item.core.end,
        ]
        .iter()
        .map(|between| self.text_of(between))
        .any(|text| !text.trim().is_empty() && !text.contains('\n'))
    }

    /// Where the line that `shape`'s head ends on starts, when its first
    /// item starts right where the head ends.
    fn shared_line_start(&self, shape: &Shape) -> Option<usize> {
        let head_end = shape.head.end;
        shape
            .items
            .first()
            .filter(|item| item.core.start == head_end)?;
        Some(
            self.text_of(&(0..head_end))
                .rfind('\n')
                .map_or(0, |at| at + 1),
        )
    }

    /// The text of `shape`'s body on the line its head ends on, and on the
    /// line its tail starts on, when its items run onto them (`{ x }`).
    fn frame_lines(&self, shape: &Shape) -> FrameLines {
        let head_text = self.text_of(&shape.head);
        let head_end = shape.head.start + head_text.trim_end().len();
        let head_line_end = self
            .text_of(&(head_end..shape.tail.end))
            .find('\n')
            .map_or(shape.tail.end, |at| head_end + at);
        let tail_text = self.text_of(&shape.tail);
        let tail_start = shape.tail.start + (tail_text.len() - tail_text.trim_start().len());
        let tail_line_start = self
            .text_of(&(shape.head.start..tail_start))
            .rfind('\n')
            .map_or(shape.head.start, |at| shape.head.start + at + 1);
        FrameLines {
            head: shape
                .items
                .first()
                .is_some_and(|item| item.core.start < head_line_end)
                .then_some(head_end..head_line_end),
            tail: shape
                .items
                .last()
                .is_some_and(|item| item.core.end > tail_line_start)
                .then_some(tail_line_start..tail_start),
            body: head_end..tail_start,
        }
    }

    /// Just past the line break after `from` when only spaces stand between,
    /// and it comes before `limit`; else `from`.
    fn line_end(&self, from: usize, limit: usize) -> usize {
        let text = self.text_of(&(from..limit));
        match text.find('\n') {
            Some(at) if text.get(..at).is_some_and(|gap| gap.trim().is_empty()) => from + at + 1,
            _ => from,
        }
    }

    /// Just past the `,` or `;` after `from` when only spaces stand between,
    /// and it comes before `limit`; else `from`.
    fn separator_end(&self, from: usize, limit: usize) -> usize {
        let text = self.text_of(&(from..limit));
        let gap = text.len() - text.trim_start_matches([' ', '\t']).len();
        match text.get(gap..gap + 1) {
            Some("," | ";") => from + gap + 1,
            _ => from,
        }
    }

    /// The blocks of statements (`LanguagePlugin::statement_block_kinds`) in
    /// `item` whose braces hold `changed`, innermost first.
    fn blocks_holding(&self, item: &Item, changed: &Range<usize>) -> Vec<SyntaxNode<'_>> {
        let kinds = self.language.statement_block_kinds();
        let Some(parsed) = self.parsed.as_ref().filter(|_| !kinds.is_empty()) else {
            return Vec::new();
        };
        std::iter::successors(
            parsed
                .syntax
                .descendant_for_byte_range(changed.start, changed.end),
            |node| node.parent(),
        )
        .take_while(|node| encloses(&item.core, &node.byte_range()))
        .filter(|node| {
            kinds.contains(&node.kind())
                && node.start_byte() < changed.start
                && changed.end < node.end_byte()
        })
        .collect()
    }

    /// Whether `entity` is a member of a list (`LanguagePlugin::lists_members`)
    /// with a body of its own to split.
    fn is_listed_with_body(&self, entity: usize) -> bool {
        let (Some(parsed), Some(entity)) = (&self.parsed, self.entities().get(entity)) else {
            return false;
        };
        let span = entity.span.start_byte..entity.span.end_byte;
        parsed
            .syntax
            .descendant_for_byte_range(span.start, span.end)
            .and_then(SyntaxNode::parent)
            .is_some_and(|parent| self.language.lists_members(parent.kind()))
            && self
                .language
                .declaration_body(&parsed.syntax, &span)
                .is_some()
    }

    /// `entity` and the entities nested in it, which come after it.
    fn with_descendants(&self, entity: usize) -> impl Iterator<Item = usize> {
        (entity..self.entities().len()).filter(move |&index| {
            std::iter::successors(Some(index), |&inner| self.entities().get(inner)?.parent)
                .any(|ancestor| ancestor == entity)
        })
    }

    /// The text of `range` without the lines that the `cuts` in it hold:
    /// a cut takes its indentation and line break with it.
    fn text_without(&self, range: &Range<usize>, cuts: &[Range<usize>]) -> String {
        let mut text = String::new();
        let mut from = range.start;
        let mut cuts: Vec<&Range<usize>> = cuts.iter().filter(|cut| encloses(range, cut)).collect();
        cuts.sort_by_key(|cut| cut.start);
        for cut in cuts {
            let before = self.text_of(&(from..cut.start));
            let line_start = before.rfind('\n').map_or(from, |at| from + at + 1);
            let start = if self.text_of(&(line_start..cut.start)).trim().is_empty() {
                line_start
            } else {
                cut.start
            };
            text.push_str(self.text_of(&(from..start.max(from))));
            from = self.line_end(cut.end, range.end).max(from);
        }
        text.push_str(self.text_of(&(from..range.end)));
        text
    }

    fn staged_span(&self, index: usize) -> Option<Range<usize>> {
        #[cfg(test)]
        crate::work::did(crate::work::Work::ReadStagedSpan);
        self.staged_spans.get(index).cloned()
    }

    /// The whole lines of `lead`, the whitespace before an item.
    fn blank_lines(&self, lead: &Range<usize>) -> Option<Range<usize>> {
        let text = self.text_of(lead);
        // The newline that ends the line before the lead is not a blank
        // line; at the start of the file there is no such line.
        let starts_line =
            lead.start == 0 || self.text().get(lead.start - 1..lead.start) == Some("\n");
        let first = if starts_line {
            Some(0)
        } else {
            text.find('\n').map(|at| at + 1)
        };
        let last = text.rfind('\n').map(|at| at + 1);
        first
            .zip(last)
            .filter(|(first, last)| first < last)
            .map(|(first, last)| lead.start + first..lead.start + last)
    }

    /// The numbers of the blank lines that an item's slot starts with; where
    /// its own lines start when there are none.
    fn blank_lines_above(&self, slot: &Range<usize>) -> Range<usize> {
        let Some(parsed) = &self.parsed else {
            return 0..0;
        };
        let text = self.text_of(slot);
        let start = slot.start + text.len() - text.trim_start().len();
        let item = parsed.line_of(start);
        self.blank_lines(&(slot.start..start))
            .map_or(item..item, |blank| parsed.line_of(blank.start)..item)
    }

    /// The lines that `ranges` span.
    fn lines(&self, ranges: &[Range<usize>]) -> Option<LineRange> {
        let parsed = self.parsed.as_ref()?;
        let start = ranges.iter().map(|range| range.start).min()?;
        let end = ranges.iter().map(|range| range.end).max()?;
        // A range can begin with the newline that ends the line before it.
        let text = self.text_of(&(start..end));
        let start = match text.len() - text.trim_start().len() {
            blank if blank < text.len() => start + blank,
            _ => start,
        };
        Some(LineRange {
            start_line: parsed.line_of(start),
            end_line: parsed.line_of(end.saturating_sub(1).max(start)),
        })
    }

    /// The identifiers within `ranges`.
    fn identifiers(&self, ranges: &[Range<usize>]) -> Names<'_> {
        let identifier_leaves = self.identifier_leaves.get_or_init(|| {
            let identifier_ids = identifier_kind_ids(self.language);
            self.parsed
                .iter()
                .flat_map(|parsed| parsed.language.leaves(&parsed.syntax, &[]).leaves)
                .filter(|leaf| {
                    matches!(leaf.kind, LeafKind::Grammar(id) if identifier_ids.contains(&id))
                })
                .map(|leaf| leaf.bytes)
                .collect()
        });
        let mut found = FastMap::default();
        for leaf in identifier_leaves {
            if ranges
                .iter()
                .any(|range| range.start <= leaf.start && leaf.end <= range.end)
                && let Some(name) = self.text().get(leaf.clone())
            {
                found.entry(name).or_insert(leaf.start);
            }
        }
        found
    }

    /// The shape of an entity (the file for `None`). `Ok(None)` when the
    /// entity has no braced body to split: it is then changed as a whole.
    /// `open`: whether a statement listing members with bodies of their own
    /// opens into its head, its members and its tail (`Shape::groups`).
    fn shape(&self, entity: Option<usize>, open: bool) -> Result<Option<Shape>> {
        let Some(parsed) = &self.parsed else {
            return Ok(Some(Shape {
                head: 0..0,
                items: Vec::new(),
                tail: 0..0,
                embedded: Vec::new(),
                list: List::default(),
                groups: Vec::new(),
                collection: None,
            }));
        };
        let (span, body, children) = match entity {
            None => {
                let roots = (0..self.entities().len())
                    .filter(|&index| {
                        self.entities()
                            .get(index)
                            .is_some_and(|e| e.parent.is_none())
                    })
                    .collect();
                (
                    0..self.text().len(),
                    self.language.file_body(&parsed.syntax),
                    roots,
                )
            }
            Some(index) => {
                let entity = self.entities().get(index).context("unknown entity")?;
                let Some(body) = self.language.declaration_body(
                    &parsed.syntax,
                    &(entity.span.start_byte..entity.span.end_byte),
                ) else {
                    return Ok(None);
                };
                let span = self.staged_span(index).context("unknown entity")?;
                let children = parsed.children.get(index).cloned().unwrap_or_default();
                (span, body, children)
            }
        };
        self.shape_of(span, body, children, entity.is_some(), open)
            .map(Some)
    }

    /// The shape of the text `span`, whose statements `body` holds, with the
    /// entities `children` in it. `is_entity`: whether `span` is an entity's,
    /// not the file's.
    fn shape_of(
        &self,
        span: Range<usize>,
        body: Body,
        children: Vec<usize>,
        is_entity: bool,
        open: bool,
    ) -> Result<Shape> {
        // A child inside a statement (a declaration in an `if`, a spec of a
        // `var ( ... )` group) is no item: the statement is. A statement that
        // lists members with bodies of their own (a struct in `type ( ... )`,
        // a method in an object literal) is opened instead, when its head,
        // members and tail each have lines of their own and its head and tail
        // are one line each: its children are items between its head and its
        // tail.
        let statements = &body.statements;
        // Statements in order of both start and end, as siblings are, can be
        // searched: those that start by a span's start are a prefix, those
        // that end by its end a suffix, and only where they meet can one
        // enclose it.
        let ordered = statements
            .windows(2)
            .all(|pair| matches!(pair, [(a, _), (b, _)] if a.start <= b.start && a.end <= b.end));
        let mut inside: Vec<(usize, Range<usize>, Option<usize>)> = Vec::new();
        let mut members_of: Vec<Vec<(usize, Range<usize>)>> = vec![Vec::new(); statements.len()];
        for child in children {
            let Some(span) = self.staged_span(child) else {
                continue;
            };
            let candidates = if ordered {
                statements.partition_point(|(range, _)| range.end < span.end)
                    ..statements.partition_point(|(range, _)| range.start <= span.start)
            } else {
                0..statements.len()
            };
            let statement = candidates.into_iter().find(|&index| {
                #[cfg(test)]
                crate::work::did(crate::work::Work::ItemCandidate);
                statements
                    .get(index)
                    .is_some_and(|(range, _)| encloses(range, &span) && *range != span)
            });
            if let Some(members) = statement.and_then(|index| members_of.get_mut(index)) {
                members.push((child, span.clone()));
            }
            inside.push((child, span, statement));
        }
        let mut groups: Vec<(usize, [Range<usize>; 2])> = Vec::new();
        for (index, ((range, _), members)) in statements.iter().zip(&members_of).enumerate() {
            if !open
                || !members
                    .iter()
                    .any(|(child, _)| self.is_listed_with_body(*child))
            {
                continue;
            }
            let (Some((_, first)), Some((_, last))) = (members.first(), members.last()) else {
                continue;
            };
            let tail = self.text_of(&(last.end..range.end));
            let head = trimmed(self.text(), range.start..first.start);
            let tail = last.end + tail.len() - tail.trim_start().len()..range.end;
            let breaks = |between: Range<usize>| self.text_of(&between).contains('\n');
            // A head or tail over several lines is a list nested deeper in
            // the statement (an object in a call's arguments), not the
            // statement's own.
            let own_lines = !breaks(head.clone())
                && !breaks(tail.clone())
                && breaks(head.end..first.start)
                && breaks(last.end..tail.start)
                && members
                    .iter()
                    .zip(members.iter().skip(1))
                    .all(|((_, before), (_, after))| breaks(before.end..after.start));
            if own_lines {
                groups.push((index, [head, tail]));
            }
        }
        let mut embedded = Vec::new();
        let mut found: Vec<(Range<usize>, ItemKind)> = Vec::new();
        for (child, span, statement) in inside {
            match statement {
                Some(statement) if !groups.iter().any(|(index, _)| *index == statement) => {
                    embedded.push(child);
                }
                _ => found.push((span, ItemKind::Entity(child))),
            }
        }
        let mut fragment_ranges = Vec::new();
        for (index, fragments) in &groups {
            let Some((_, kind)) = body.statements.get(*index) else {
                continue;
            };
            fragment_ranges.extend(fragments.iter().cloned());
            found.extend(
                fragments
                    .iter()
                    .filter(|fragment| !fragment.is_empty())
                    .map(|fragment| (fragment.clone(), ItemKind::Statement(*kind))),
            );
        }
        let groups = groups
            .iter()
            .filter_map(|(index, _)| Some(body.statements.get(*index)?.0.clone()))
            .collect();
        // The items so far by start, each with the furthest end of those up
        // to it: a statement overlaps one when the furthest end of those
        // starting before its end lies past its start.
        let mut entity_spans: Vec<Range<usize>> =
            found.iter().map(|(span, _)| span.clone()).collect();
        entity_spans.sort_by_key(|span| span.start);
        let reach: Vec<usize> = entity_spans
            .iter()
            .scan(0, |reach, span| {
                *reach = span.end.max(*reach);
                Some(*reach)
            })
            .collect();
        for (range, kind) in body.statements {
            #[cfg(test)]
            crate::work::did(crate::work::Work::ItemCandidate);
            let starting_before = entity_spans.partition_point(|span| span.start < range.end);
            let overlapped = starting_before
                .checked_sub(1)
                .and_then(|last| reach.get(last))
                .is_some_and(|&reach| reach > range.start);
            if !overlapped {
                found.push((range, ItemKind::Statement(kind)));
            }
        }
        found.sort_by_key(|(range, _)| range.start);
        let found = self.joined_on_lines(found, &fragment_ranges);

        // The file's first lines are its items' leads, not a head. Prose
        // (Markdown) keeps each line break in front of the item after it.
        let owns_line_break = !self.language.is_prose();
        let head_end = if owns_line_break && (is_entity || body.head_end > 0) {
            self.line_end(body.head_end, span.end)
        } else {
            body.head_end
        };
        let starts: Vec<usize> = found.iter().map(|(core, _)| core.start).collect();
        let entries = self
            .entry_separators(&found, span.end, body.collection)
            .or_else(|| {
                (owns_line_break && self.language.is_data())
                    .then(|| self.compact_joints(&found, head_end))
                    .flatten()
            });
        let mut previous_end = head_end;
        let mut items = Vec::new();
        let mut list = List::default();
        for (index, (core, kind)) in found.into_iter().enumerate() {
            if core.start < previous_end || core.end > span.end {
                bail!("overlapping items");
            }
            let next_start = starts.get(index + 1).copied().unwrap_or(span.end);
            // The separator after an item is its own: a `,` left behind
            // would lead the next item, and stage with it.
            let entry = entries.as_ref().and_then(|(entries, _)| entries.get(index));
            let end = match entry {
                Some(ListItem::Entry(joint)) if joint.end > core.end && !self.separates(joint) => {
                    joint.end
                }
                _ if owns_line_break => {
                    self.line_end(self.separator_end(core.end, next_start), next_start)
                }
                _ => core.end,
            };
            if let Some(entry) = entry {
                list.items.insert(previous_end, entry.clone());
            }
            items.push(Item {
                slot: previous_end..end,
                core: core.clone(),
                kind,
            });
            previous_end = end;
        }
        Ok(Shape {
            head: span.start.min(head_end)..head_end,
            items,
            tail: previous_end..span.end,
            embedded,
            list: List {
                joint: entries.map_or_default(|(_, joint)| joint),
                ..list
            },
            groups,
            collection: body.collection,
        })
    }

    /// `found` with each statement that starts on the line another ends
    /// joined to it: a slot runs to the end of its line, so the second would
    /// otherwise start mid-line and stage half of it. The join takes the kind
    /// of its first statement that isn't a comment. An opened statement's
    /// head and tail, `fragments`, take only a comment that ends their line.
    fn joined_on_lines(
        &self,
        found: Vec<(Range<usize>, ItemKind)>,
        fragments: &[Range<usize>],
    ) -> Vec<(Range<usize>, ItemKind)> {
        let mut joined: Vec<(Range<usize>, ItemKind)> = Vec::with_capacity(found.len());
        for (range, kind) in found {
            if let Some((last, last_kind)) = joined.last_mut()
                && matches!(
                    (*last_kind, kind),
                    (ItemKind::Statement(_), ItemKind::Statement(_))
                )
                && (kind.is_comment(self.language)
                    || !fragments.contains(last) && !fragments.contains(&range))
                && last.end <= range.start
                // A line comment's node can end with its line break.
                && !self.text_of(last).ends_with('\n')
                && !self.text_of(&(last.end..range.start)).contains('\n')
            {
                last.end = range.end;
                if last_kind.is_comment(self.language) {
                    *last_kind = kind;
                }
                continue;
            }
            joined.push((range, kind));
        }
        joined
    }

    /// What each of `found` is to a list whose entries a separator joins
    /// (see `LanguagePlugin::entry_separator`): staging composes the
    /// separator between whichever entries it puts together, not where the
    /// slots put it. `None` when the language has none, or a separator
    /// stands elsewhere (after a comment, on a line of its own).
    fn entry_separators(
        &self,
        found: &[(Range<usize>, ItemKind)],
        limit: usize,
        collection: Option<u16>,
    ) -> Option<(Vec<ListItem>, String)> {
        let separator = self.language.entry_separator(collection)?;
        let is_note = |kind: ItemKind| kind.is_comment(self.language);
        let last_entry = found.iter().rposition(|(_, kind)| !is_note(*kind));
        found
            .iter()
            .enumerate()
            .map(|(index, (core, kind))| {
                if is_note(*kind) {
                    return Some(ListItem::Note);
                }
                if last_entry.is_none_or(|last| index >= last) {
                    return Some(ListItem::Entry(core.end..core.end));
                }
                let next_start = found.get(index + 1).map_or(limit, |(next, _)| next.start);
                let text = self.text_of(&(core.end..next_start));
                let gap = text.len() - text.trim_start_matches([' ', '\t']).len();
                text.get(gap..)
                    .is_some_and(|rest| rest.starts_with(separator))
                    .then(|| ListItem::Entry(core.end..core.end + gap + separator.len()))
            })
            .collect::<Option<Vec<ListItem>>>()
            .map(|items| (items, separator.to_owned()))
    }

    /// Whether `joint` is a separator (`,`), which an entry's slot ends past
    /// with its line, rather than the layout between two entries of a compact
    /// collection, which the slot ends with.
    fn separates(&self, joint: &Range<usize>) -> bool {
        !self.text_of(joint).trim().is_empty()
    }

    /// The joints of a compact collection, whose first entry shares the
    /// line of its marker (`- name: a`): the line break and indentation
    /// between two entries is a joint, so that whichever entry comes first
    /// keeps none and every other one starts its own line. With the joint
    /// that puts an entry on a line of its own.
    fn compact_joints(
        &self,
        found: &[(Range<usize>, ItemKind)],
        head_end: usize,
    ) -> Option<(Vec<ListItem>, String)> {
        let head = self.text_of(&(0..head_end));
        let head_line = head.get(head.rfind('\n').map_or(0, |at| at + 1)..)?;
        if head_line.trim().is_empty() || found.first()?.0.start != head_end {
            return None;
        }
        let indentation: String = head_line
            .chars()
            .map(|character| if character == '\t' { '\t' } else { ' ' })
            .collect();
        let items = found
            .iter()
            .enumerate()
            .map(|(index, (core, _))| match found.get(index + 1) {
                Some((next, _)) => {
                    let joint = core.end..next.start;
                    let text = self.text_of(&joint);
                    (text.contains('\n') && text.trim().is_empty())
                        .then_some(ListItem::Entry(joint))
                }
                None => Some(ListItem::Entry(core.end..core.end)),
            })
            .collect::<Option<Vec<ListItem>>>()?;
        Some((items, format!("{}{indentation}", self.line_break)))
    }
}

/// The items of a list (see `ListItem`), by where their slots start, and
/// the joint composing puts after an entry that was last on its side.
#[derive(Default)]
struct List {
    items: FastMap<usize, ListItem>,
    joint: String,
}

/// What an item of a list whose entries a separator joins (a JSON object or
/// array) is to it.
#[derive(Clone)]
enum ListItem {
    /// A comment, which takes no separator.
    Note,
    /// An entry, with its joint: the separator after it when another entry
    /// follows it on its side, else the empty range where its core ends.
    /// Composing leaves the joint out of the entry's slot and puts a
    /// separator there when another entry follows.
    Entry(Range<usize>),
}

/// What aligns two items: statements by their text, entities by their pairing.
/// An entity that moved, or exists on one side only, gets a key per side, so
/// it is never "equal".
#[derive(PartialEq, Eq, Hash, PartialOrd, Ord, Clone, Copy)]
enum Key<'a> {
    Statement(&'a str),
    Pair(usize),
    Moved { pair: usize, is_new: bool },
    Alone { index: usize, is_new: bool },
}

enum Part {
    Statement {
        old: Range<usize>,
        new: Range<usize>,
        /// Set when only the whitespace in front differs.
        edit: Option<EditId>,
    },
    Entity {
        old_lead: Range<usize>,
        new_lead: Range<usize>,
        /// The line break after the entity, which its own text leaves out.
        old_trail: Range<usize>,
        new_trail: Range<usize>,
        edit: Option<EditId>,
        /// The trail's own edit, when it is not `edit`'s.
        trail_edit: Option<EditId>,
        child: usize,
    },
    /// Items that differ between two matching ones, in an order that keeps
    /// each side's own order.
    Region(Vec<Piece>),
}

enum Piece {
    /// A changed statement, a unit of its own. A statement only added or only
    /// removed has just one side.
    Statement {
        old: Option<Range<usize>>,
        new: Option<Range<usize>>,
        edit: EditId,
    },
    /// An entity that is in the text of one side only when `edit` is
    /// selected (new side) or not (old side): added to the new side, deleted
    /// from the old one, or on both sides but sitting elsewhere on the other
    /// (`child`: its content is composed from its own edits wherever it is
    /// placed).
    Entity {
        text: Range<usize>,
        trail: Range<usize>,
        child: Option<usize>,
        edit: EditId,
        is_new: bool,
    },
}

impl Part {
    /// The edits that place or change the part's items.
    fn edits(&self) -> Vec<EditId> {
        match self {
            Self::Statement { edit, .. } => edit.iter().copied().collect(),
            Self::Entity {
                edit, trail_edit, ..
            } => edit.iter().chain(trail_edit).copied().collect(),
            Self::Region(pieces) => pieces.iter().map(Piece::edit).collect(),
        }
    }
}

impl Piece {
    fn edit(&self) -> EditId {
        match self {
            Self::Statement { edit, .. } | Self::Entity { edit, .. } => *edit,
        }
    }
}

/// What an unchanged item whose whitespace changed needs for an edit of its
/// own.
enum Own {
    Statement {
        old: Range<usize>,
        new: Range<usize>,
        kind: u16,
    },
    /// The whitespace in front of the entity and, unless it has an edit of
    /// its own, after it to its line break, on each side.
    Entity {
        pair: usize,
        lead: OldAndNew,
        trail: Option<OldAndNew>,
    },
}

/// The indentation a lead ends with: what follows its last line break.
fn indentation(text: Option<&str>) -> Option<&str> {
    text?.rsplit('\n').next()
}

fn set_edit(parts: &mut [Part], index: usize, to: EditId) {
    if let Some(Part::Statement { edit, .. } | Part::Entity { edit, .. }) = parts.get_mut(index) {
        *edit = Some(to);
    }
}

fn last_edit(parts: &[Part]) -> Option<EditId> {
    match parts.last()? {
        Part::Statement { edit, .. } | Part::Entity { edit, .. } => *edit,
        Part::Region(pieces) => pieces.last().map(Piece::edit),
    }
}

struct Unit {
    kind: UnitKind,
    edit: EditId,
    /// Moves the entity: no lines of its own, its header row stands for it.
    moves: bool,
    old: Vec<Range<usize>>,
    new: Vec<Range<usize>>,
    statement_kinds: Vec<u16>,
}

impl Unit {
    fn header(edit: EditId, old: Range<usize>, new: Range<usize>) -> Self {
        Self {
            kind: UnitKind::Header,
            edit,
            moves: false,
            old: vec![old],
            new: vec![new],
            statement_kinds: Vec::new(),
        }
    }

    fn statements(
        edit: EditId,
        old: Vec<Range<usize>>,
        new: Vec<Range<usize>>,
        statement_kinds: Vec<u16>,
    ) -> Self {
        Self {
            kind: UnitKind::Statements,
            edit,
            moves: false,
            old,
            new,
            statement_kinds,
        }
    }
}

/// How the blank lines of one side of a file are staged.
#[derive(Default)]
pub(crate) struct BlankLines<'a> {
    /// The ones above changed statements that staging them adds or removes,
    /// ascending, each with the entity and unit that stage it.
    pub(crate) staged: Vec<(usize, (&'a str, Option<usize>))>,
    /// The lines of the changed statements themselves.
    pub(crate) inside: Vec<Range<usize>>,
}

/// What a container takes from one side of the file.
struct Frame {
    span: Range<usize>,
    head: Range<usize>,
    /// What of the head its header edit stages: the rest of its last line
    /// goes with the child that shares it.
    edited_head: Range<usize>,
    tail: Range<usize>,
    /// See `Shape::list`.
    list: List,
}

struct Container {
    owner: String,
    old: Frame,
    new: Frame,
    header: Option<EditId>,
    /// Which of the frame's head and tail the header edit puts in or out: a
    /// relocation puts both, another edit only what it changes. The rest go
    /// with placing the container.
    head_changed: bool,
    tail_changed: bool,
    parts: Vec<Part>,
    units: Vec<Unit>,
    bases: Option<Bases>,
}

impl Container {
    /// The edits of the statements of a side that hold `span`.
    fn statement_edits(&self, is_new: bool, span: &Range<usize>) -> FastSet<EditId> {
        self.statement_pieces()
            .filter(|(old, new, _)| {
                if is_new { new } else { old }.is_some_and(|range| encloses(range, span))
            })
            .map(|(_, _, edit)| edit)
            .collect()
    }

    fn frame(&self, is_new: bool) -> &Frame {
        if is_new { &self.new } else { &self.old }
    }

    /// Each changed statement's old and new range, with its edit.
    fn statement_pieces(
        &self,
    ) -> impl Iterator<Item = (Option<&Range<usize>>, Option<&Range<usize>>, EditId)> {
        self.parts.iter().flat_map(|part| {
            let pieces: Vec<_> = match part {
                Part::Statement { old, new, edit } => edit
                    .map(|edit| (Some(old), Some(new), edit))
                    .into_iter()
                    .collect(),
                Part::Region(pieces) => pieces
                    .iter()
                    .filter_map(|piece| match piece {
                        Piece::Statement { old, new, edit } => {
                            Some((old.as_ref(), new.as_ref(), *edit))
                        }
                        Piece::Entity { .. } => None,
                    })
                    .collect(),
                Part::Entity { .. } => Vec::new(),
            };
            pieces
        })
    }
}

/// Whether `one` and `other` share a byte.
fn overlaps(one: &Range<usize>, other: &Range<usize>) -> bool {
    one.start < other.end && other.start < one.end
}

/// The pieces of the regions of `parts`.
fn region_pieces_of(parts: &[Part]) -> impl Iterator<Item = &Piece> {
    parts.iter().flat_map(|part| match part {
        Part::Region(pieces) => pieces.as_slice(),
        _ => &[],
    })
}

/// Puts `piece` in the region that `parts` end with, or in a new one.
fn push_piece(parts: &mut Vec<Part>, piece: Piece) {
    match parts.last_mut() {
        Some(Part::Region(pieces)) => pieces.push(piece),
        _ => parts.push(Part::Region(vec![piece])),
    }
}

/// Whether `inner` lies within `outer`.
fn encloses(outer: &Range<usize>, inner: &Range<usize>) -> bool {
    outer.start <= inner.start && inner.end <= outer.end
}

/// What precedes `start` on its line, when that is only indentation.
fn base(side: &SideTree, start: usize) -> Option<String> {
    let text = side.text_of(&(0..start));
    let line = text
        .get(text.rfind('\n').map_or(0, |at| at + 1)..)
        .unwrap_or_default();
    line.trim().is_empty().then(|| line.to_owned())
}

/// The indentation of the line a moved entity starts on, on each side, when
/// the move changed it: the entity's lines are compared and composed
/// relative to it, so a move takes its new indentation with it. A member
/// that did not follow its container there holds its own, which may be the
/// same on both sides.
struct Bases {
    old: String,
    new: String,
}

impl Bases {
    fn of(old: &SideTree, new: &SideTree, old_start: usize, new_start: usize) -> Option<Self> {
        let base = |side: &SideTree, start: usize| base(side, start).unwrap_or_default();
        let bases = Self {
            old: base(old, old_start),
            new: base(new, new_start),
        };
        (bases.old != bases.new).then_some(bases)
    }

    /// The indentation of the lines `old_start` and `new_start` start, even
    /// when it is the same; `None` when either starts after code on its line.
    fn at(old: &SideTree, new: &SideTree, old_start: usize, new_start: usize) -> Option<Self> {
        Some(Self {
            old: base(old, old_start)?,
            new: base(new, new_start)?,
        })
    }

    /// Text of one side as it reads indented from the other side's base.
    fn rebase(&self, text: &str, from_new: bool, at_line_start: bool) -> String {
        let (from, to) = if from_new {
            (&self.new, &self.old)
        } else {
            (&self.old, &self.new)
        };
        let mut out = String::with_capacity(text.len());
        for (index, line) in text.split_inclusive('\n').enumerate() {
            match line.strip_prefix(from.as_str()) {
                Some(rest) if index > 0 || at_line_start => {
                    out.push_str(to);
                    out.push_str(rest);
                }
                _ => out.push_str(line),
            }
        }
        out
    }
}

/// What a range of one side says about `StagePlan::edit_at`.
#[derive(Clone, Copy)]
enum Claim {
    Edit(EditId),
    /// A changed head outside the part its header edits: the edit at the
    /// head's end, when there is one; otherwise the next claim decides.
    EditAt(usize),
}

/// Every range of a side that can decide `edit_at`, in the order they are
/// tried: by container, its head, header and parts in turn, and last the
/// entities placed elsewhere, whose lines come from their own container,
/// unchanged ones with no edit, but placing them moves them.
fn claims(containers: &[Container], is_new: bool) -> Vec<(Range<usize>, Claim)> {
    fn pick<T>(is_new: bool, old: T, new: T) -> T {
        if is_new { new } else { old }
    }
    let mut claims = Vec::new();
    for container in containers {
        let frame = pick(is_new, &container.old, &container.new);
        let (head, edited) = (&frame.head, &frame.edited_head);
        if container.head_changed {
            // The head without its edited part.
            let before = head.start..edited.start.min(head.end);
            let after = edited.end.max(head.start)..head.end;
            claims.extend([before, after].map(|range| (range, Claim::EditAt(head.end))));
        }
        if let Some(header) = container.header {
            for (changed, range) in [
                (container.head_changed, head),
                (container.tail_changed, &frame.tail),
            ] {
                if changed {
                    claims.push((range.clone(), Claim::Edit(header)));
                }
            }
        }
        for part in &container.parts {
            match part {
                Part::Statement {
                    old,
                    new,
                    edit: Some(edit),
                } => claims.push((pick(is_new, old, new).clone(), Claim::Edit(*edit))),
                Part::Entity {
                    old_lead,
                    new_lead,
                    old_trail,
                    new_trail,
                    edit: Some(edit),
                    ..
                } => claims.extend(
                    [
                        pick(is_new, old_lead, new_lead),
                        pick(is_new, old_trail, new_trail),
                    ]
                    .map(|range| (range.clone(), Claim::Edit(*edit))),
                ),
                Part::Region(pieces) => {
                    for piece in pieces {
                        match piece {
                            Piece::Statement { old, new, edit } => {
                                if let Some(range) = pick(is_new, old, new) {
                                    claims.push((range.clone(), Claim::Edit(*edit)));
                                }
                            }
                            Piece::Entity {
                                text,
                                trail,
                                edit,
                                is_new: piece_is_new,
                                ..
                            } if *piece_is_new == is_new => claims.extend(
                                [text, trail].map(|range| (range.clone(), Claim::Edit(*edit))),
                            ),
                            Piece::Entity { .. } => {}
                        }
                    }
                }
                Part::Statement { edit: None, .. } | Part::Entity { edit: None, .. } => {}
            }
        }
    }
    let placed = containers
        .iter()
        .flat_map(|container| &container.parts)
        .filter_map(|part| match part {
            Part::Region(pieces) => Some(pieces),
            _ => None,
        })
        .flatten()
        .filter_map(|piece| match piece {
            Piece::Entity {
                text,
                trail,
                child: Some(_),
                edit,
                is_new: piece_is_new,
            } if *piece_is_new == is_new => Some((text.start..trail.end, Claim::Edit(*edit))),
            _ => None,
        });
    claims.extend(placed);
    claims.retain(|(range, _)| !range.is_empty());
    claims
}

/// A value for every byte of a side, worked out once for each span between
/// the bytes where one of a set of ranges starts or ends, since the same
/// ranges cover every byte of a span. Rendering asks for a value on every
/// changed line, so one lookup can't afford to try every range.
struct Spans<T> {
    /// Where each span starts, ascending.
    starts: Vec<usize>,
    values: Vec<T>,
}

impl<T: Copy + Default> Spans<T> {
    /// `value` works out a span's value from the keys of the ranges that
    /// cover it, ascending. Bytes no range covers get the default.
    fn new<K: Ord + Copy>(
        ranges: impl IntoIterator<Item = (Range<usize>, K)>,
        mut value: impl FnMut(&[K]) -> T,
    ) -> Self {
        let ranges: Vec<(Range<usize>, K)> = ranges.into_iter().collect();
        let mut bounds: Vec<usize> = ranges
            .iter()
            .flat_map(|(range, _)| [range.start, range.end])
            .collect();
        bounds.sort_unstable();
        bounds.dedup();
        // `(byte, range)` for where each range starts, and where it ends.
        let events = |bound: fn(&Range<usize>) -> usize| {
            let mut events: Vec<(usize, usize)> = ranges
                .iter()
                .enumerate()
                .map(|(index, (range, _))| (bound(range), index))
                .collect();
            events.sort_unstable();
            events.into_iter().peekable()
        };
        let (mut openings, mut closings) = (events(|range| range.start), events(|range| range.end));
        let key = |index: usize| ranges.get(index).map(|&(_, key)| key);
        // The ranges covering the current span, by key; the index tells
        // apart ranges with the same key.
        let mut active = BTreeSet::new();
        let mut covering = Vec::new();
        let mut values = Vec::with_capacity(bounds.len());
        for &at in &bounds {
            // Open before closing, so an empty range closes where it opens.
            while let Some((_, index)) = openings.next_if(|&(start, _)| start == at) {
                active.insert((key(index), index));
            }
            while let Some((_, index)) = closings.next_if(|&(end, _)| end == at) {
                active.remove(&(key(index), index));
            }
            covering.clear();
            covering.extend(active.iter().filter_map(|&(key, _)| key));
            values.push(value(&covering));
        }
        Self {
            starts: bounds,
            values,
        }
    }

    fn at(&self, at: usize) -> T {
        self.starts
            .partition_point(|&start| start <= at)
            .checked_sub(1)
            .and_then(|span| self.values.get(span).copied())
            .unwrap_or_default()
    }
}

/// `StagePlan::edit_at` of one side.
fn edit_spans(claims: &[(Range<usize>, Claim)]) -> Spans<Option<EditId>> {
    fn first_edit(claims: &[(Range<usize>, Claim)], at: usize) -> Option<EditId> {
        claims
            .iter()
            .filter(|(range, _)| range.contains(&at))
            .find_map(|&(_, claim)| match claim {
                Claim::Edit(edit) => Some(edit),
                Claim::EditAt(other) => first_edit(claims, other),
            })
    }
    let mut redirects: FastMap<usize, Option<EditId>> = FastMap::default();
    Spans::new(
        claims
            .iter()
            .enumerate()
            .map(|(index, (range, _))| (range.clone(), index)),
        |covering| {
            covering
                .iter()
                .find_map(|&index| match claims.get(index)?.1 {
                    Claim::Edit(edit) => Some(edit),
                    Claim::EditAt(other) => *redirects
                        .entry(other)
                        .or_insert_with(|| first_edit(claims, other)),
                })
        },
    )
}

pub(crate) struct StagePlan {
    old: SideTree,
    new: SideTree,
    /// `edit_at` of the old side and the new.
    edit_spans: [Spans<Option<EditId>>; 2],
    /// The entity that owns each edit.
    owners: Vec<String>,
    /// The entities that own an edit, as rendering asks for every entity.
    owning: FastSet<String>,
    /// Index 0 is the file, `1 + n` the `n`th pair of entities.
    containers: Vec<Container>,
    container_of: FastMap<String, usize>,
    /// `(a, b)`: staging edit `a` without `b` leaves broken code.
    requires: Vec<(EditId, EditId)>,
    /// The entity that a member of an entity changed whole, or a declaration
    /// inside a statement, stages with.
    stages_with: FastMap<String, String>,
    /// What a top-level declaration inside a statement stages: the module's
    /// edits of that statement.
    stages_edits: FastMap<String, FastSet<EditId>>,
    /// The declarations inside a statement, which stage with it.
    inside_statement: FastSet<String>,
    /// The pairs (old and new entity) of the declarations that sit in one
    /// statement on the old side and another on the new side.
    moved_across: Vec<(usize, usize)>,
    /// The module's edits of statements whose only change is the
    /// declarations in them.
    carriers: FastSet<EditId>,
    /// Why a syntax error keeps each entity it touches from being staged, by
    /// its id on either side.
    refused: FastMap<String, String>,
    /// The text of each syntax error of the sides, with the most times a side
    /// has it.
    side_errors: FastMap<String, usize>,
    /// `leaves_error`'s answer for each selection, sorted: warnings and
    /// staging compose the same selections again.
    checked: Mutex<FastMap<Vec<EditId>, bool>>,
}

/// How often each text in `errors`, ranges of `source`, occurs.
fn error_counts<'a>(source: &'a str, errors: &[Range<usize>]) -> FastMap<&'a str, usize> {
    let mut counts = FastMap::default();
    for error in errors {
        *counts
            .entry(source.get(error.clone()).unwrap_or_default())
            .or_default() += 1;
    }
    counts
}

/// A child that sits inside a statement of `container` on one side.
struct Embedded {
    is_new: bool,
    entity: usize,
    container: usize,
}

/// The id an entity of a side is staged by: its pair's (the new side's),
/// else its own.
fn staging_id(builder: &Builder, is_new: bool, entity: usize) -> Option<String> {
    match builder.pair_of(is_new, entity) {
        Some(pair) => builder.pair_ids.get(pair).cloned(),
        None => builder
            .side(is_new)
            .entities()
            .get(entity)
            .map(|entity| entity.id.clone()),
    }
}

/// The shapes of an entity on both sides (the file for `None`). A statement
/// opens into its members on both sides or on neither: one that comes, goes
/// or turns into its only member stages as one, with what is in it.
fn shapes(
    old: &SideTree,
    new: &SideTree,
    old_entity: Option<usize>,
    new_entity: Option<usize>,
) -> Result<(Option<Shape>, Option<Shape>)> {
    let opened = (old.shape(old_entity, true)?, new.shape(new_entity, true)?);
    let groups = |shape: &Option<Shape>| shape.as_ref().map_or(0, |shape| shape.groups.len());
    if groups(&opened.0) == groups(&opened.1) {
        return Ok(opened);
    }
    Ok((old.shape(old_entity, false)?, new.shape(new_entity, false)?))
}

/// `shapes`, their embedded children noted in `found` as those of `container`.
fn take_embedded(
    mut shapes: (Option<Shape>, Option<Shape>),
    container: usize,
    found: &mut Vec<Embedded>,
) -> (Option<Shape>, Option<Shape>) {
    for (is_new, shape) in [(false, &mut shapes.0), (true, &mut shapes.1)] {
        if let Some(shape) = shape {
            found.extend(shape.embedded.drain(..).map(|entity| Embedded {
                is_new,
                entity,
                container,
            }));
        }
    }
    shapes
}

/// The joints between the entries of a list composed from both sides (see
/// `ListItem`): an entry's own when another entry follows it, the list's
/// (`List::joint`) for one that was last on its side, and none after the
/// last.
#[derive(Clone, Default)]
struct Joiner<'a> {
    /// The joint of the entry being placed, until its text is.
    joint: Option<(bool, Range<usize>)>,
    /// The joint text the last entry placed takes if another follows (the
    /// list's when empty), and where it goes in the output.
    owed: Option<(&'a str, usize)>,
}

impl<'a> Joiner<'a> {
    /// Before placing an entry of a side, whose joint is `joint` and whose
    /// list joins entries with `list_joint`.
    fn entry(&mut self, out: &mut String, is_new: bool, joint: &Range<usize>, list_joint: &str) {
        if let Some((text, at)) = self.owed.take() {
            out.insert_str(at, if text.is_empty() { list_joint } else { text });
        }
        self.joint = Some((is_new, joint.clone()));
    }

    /// The joint of the entry being placed, when it lies in `range` of its
    /// side: the text is placed without it.
    fn take_joint(&mut self, is_new: bool, range: &Range<usize>) -> Option<Range<usize>> {
        self.joint
            .take_if(|(joint_is_new, joint)| *joint_is_new == is_new && encloses(range, joint))
            .map(|(_, joint)| joint)
    }

    /// The entry's joint, `text` (the list's when empty), goes at `at` if
    /// another entry follows.
    fn owe(&mut self, text: &'a str, at: usize) {
        self.owed = Some((text, at));
    }
}

/// The longest text a checkpoint copies. A joint left pending further back
/// than this, such as after the last entry of a long list, makes checking
/// from there compose the whole file instead.
const MAX_CHECKPOINT_TEXT: usize = 4096;

/// Where composing stood before a part: all that composing on from there
/// reads of the text before it.
struct Checkpoint<'p> {
    /// The text from where the pending joint goes, or from the last
    /// character when none is pending, with one character more before it:
    /// composing on reads only whether the text is empty and how it ends,
    /// and changes it only where the joint goes.
    text: String,
    /// Its pending joint's position counted in `text`.
    joiner: Joiner<'p>,
}

impl<'p> Checkpoint<'p> {
    fn of(joiner: &Joiner<'p>, out: &str) -> Option<Self> {
        let from = joiner.owed.map_or(out.len(), |(_, at)| at);
        let from = out
            .get(..from)?
            .char_indices()
            .next_back()
            .map_or(0, |(at, _)| at);
        let text = out.get(from..)?;
        (text.len() <= MAX_CHECKPOINT_TEXT).then(|| Self {
            text: text.to_owned(),
            joiner: Joiner {
                joint: joiner.joint.clone(),
                owed: joiner.owed.map(|(joint, at)| (joint, at - from)),
            },
        })
    }

    /// Whether two runs from one checkpoint stand where each composes the
    /// rest alike.
    fn alike((a, a_out): &(Composer<'_>, String), (b, b_out): &(Composer<'_>, String)) -> bool {
        /// The pending joint, with how far back from the end it goes.
        fn owed<'a>(composer: &Composer<'a>, out: &str) -> Option<(&'a str, usize)> {
            composer
                .joiner
                .owed
                .map(|(joint, at)| (joint, out.len() - at))
        }
        a.joiner.joint == b.joiner.joint
            && owed(a, a_out) == owed(b, b_out)
            && a_out.is_empty() == b_out.is_empty()
            && a_out.ends_with('\n') == b_out.ends_with('\n')
    }
}

/// A container's rebase and its checkpoint before each part.
struct Visit<'p> {
    rebase: Option<(&'p Bases, bool)>,
    parts: Vec<Option<Checkpoint<'p>>>,
}

/// Where composing with nothing selected stood before each part of each
/// container it composed once.
#[derive(Default)]
struct Checkpoints<'p> {
    visits: FastMap<usize, Visit<'p>>,
    /// Containers composed more than once, which have no one place to start.
    revisited: FastSet<usize>,
}

impl<'p> Checkpoints<'p> {
    fn visit(
        &mut self,
        index: usize,
        rebase: Option<(&'p Bases, bool)>,
        parts: Vec<Option<Checkpoint<'p>>>,
    ) {
        if self.revisited.contains(&index)
            || self.visits.insert(index, Visit { rebase, parts }).is_some()
        {
            self.visits.remove(&index);
            self.revisited.insert(index);
        }
    }
}

/// Which parts read an edit.
#[derive(Clone, Copy)]
enum Sites {
    /// Parts `first..=last` of one container, and nothing else.
    Parts {
        container: usize,
        first: usize,
        last: usize,
    },
    /// A container's header, or parts of more than one container.
    Elsewhere,
}

fn sites(containers: &[Container]) -> FastMap<EditId, Sites> {
    let mut sites = FastMap::default();
    for (index, container) in containers.iter().enumerate() {
        if let Some(edit) = container.header {
            sites.insert(edit, Sites::Elsewhere);
        }
        for (at, part) in container.parts.iter().enumerate() {
            for edit in part.edits() {
                let site = sites.entry(edit).or_insert(Sites::Parts {
                    container: index,
                    first: at,
                    last: at,
                });
                *site = match *site {
                    Sites::Parts {
                        container, first, ..
                    } if container == index => Sites::Parts {
                        container,
                        first,
                        last: at,
                    },
                    _ => Sites::Elsewhere,
                };
            }
        }
    }
    sites
}

/// Composes one container of a plan for a selection of edits: its head, its
/// parts in turn, then its tail.
struct Composer<'p> {
    plan: &'p StagePlan,
    selected: &'p FastSet<EditId>,
    container: &'p Container,
    /// The bases of the moved entity being composed and the side it is
    /// placed on, whose indentation the other side's text takes.
    rebase: Option<(&'p Bases, bool)>,
    /// Whether the container's header edit is selected.
    header: bool,
    joiner: Joiner<'p>,
}

impl<'p> Composer<'p> {
    fn new(
        plan: &'p StagePlan,
        index: usize,
        selected: &'p FastSet<EditId>,
        rebase: Option<(&'p Bases, bool)>,
    ) -> Option<Self> {
        let container = plan.containers.get(index)?;
        Some(Self {
            plan,
            selected,
            container,
            rebase,
            header: container
                .header
                .is_some_and(|edit| selected.contains(&edit)),
            joiner: Joiner::default(),
        })
    }

    fn on(&self, edit: Option<EditId>) -> bool {
        edit.is_some_and(|edit| self.selected.contains(&edit))
    }

    fn push(&self, out: &mut String, is_new: bool, text: &str) {
        match self.rebase {
            Some((bases, onto_new)) if is_new != onto_new => {
                let at_line_start = out.is_empty() || out.ends_with('\n');
                out.push_str(&bases.rebase(text, is_new, at_line_start));
            }
            _ => out.push_str(text),
        }
    }

    fn head(&self, out: &mut String) {
        let frame = self.container.frame(self.header);
        self.push(
            out,
            self.header,
            self.plan.side(self.header).text_of(&frame.head),
        );
    }

    fn tail(&self, out: &mut String) {
        let frame = self.container.frame(self.header);
        self.push(
            out,
            self.header,
            self.plan.side(self.header).text_of(&frame.tail),
        );
    }

    /// Before an item is placed: the separator its list puts after the
    /// entry before it, and the line break that the last item of a side may
    /// lack (the end of a file without one, a Python block): an item that
    /// starts a line on its side, the side's first one too, and is placed
    /// after it brings the line break. An empty one places nothing to break
    /// for.
    fn begin_item(&mut self, out: &mut String, is_new: bool, item: Range<usize>) {
        let side = self.plan.side(is_new);
        let start = item.start;
        let list = &self.container.frame(is_new).list;
        if let Some(ListItem::Entry(joint)) = list.items.get(&start) {
            self.joiner.entry(out, is_new, joint, &list.joint);
        }
        let starts_line = !item.is_empty()
            && start
                .checked_sub(1)
                .is_none_or(|before| side.text().get(before..start) == Some("\n"));
        if starts_line && !out.is_empty() && !out.ends_with('\n') {
            out.push_str(side.line_break);
        }
    }

    /// A trail whose line break closes the last line of its side's block
    /// closes nothing when the item placed last brought its own.
    fn push_part(&self, out: &mut String, is_new: bool, part: &Range<usize>, is_trail: bool) {
        let side = self.plan.side(is_new);
        let closes_line = is_trail
            && part
                .start
                .checked_sub(1)
                .is_some_and(|before| side.text().get(before..part.start) != Some("\n"));
        let text = side.text_of(part);
        let text = match text.strip_prefix(side.line_break) {
            Some(rest) if closes_line && out.ends_with('\n') => rest,
            _ => text,
        };
        self.push(out, is_new, text);
    }

    /// Places `range` of a side, without the joint of the entry it holds.
    fn place(&mut self, out: &mut String, is_new: bool, range: &Range<usize>, is_trail: bool) {
        match self.joiner.take_joint(is_new, range) {
            Some(joint) => {
                self.push_part(out, is_new, &(range.start..joint.start), is_trail);
                let separator = self.plan.side(is_new).text_of(&joint);
                self.joiner.owe(separator, out.len());
                self.push_part(out, is_new, &(joint.end..range.end), is_trail);
            }
            None => self.push_part(out, is_new, range, is_trail),
        }
    }

    /// Composes `part`, and the containers of the entities in it.
    fn part(
        &mut self,
        out: &mut String,
        part: &'p Part,
        checkpoints: Option<&mut Checkpoints<'p>>,
    ) {
        let (plan, selected) = (self.plan, self.selected);
        let steps = vec![Step::Part {
            part,
            checkpoint: false,
        }];
        plan.compose_steps(selected, out, Some(self), steps, checkpoints);
    }

    /// Composes `part` up to the first container in it, and pushes what is
    /// left of it onto `steps`, which compose the container first.
    fn begin_part(&mut self, out: &mut String, part: &'p Part, steps: &mut Vec<Step<'p>>) {
        #[cfg(test)]
        crate::work::did(crate::work::Work::ComposePart);
        let plan = self.plan;
        match part {
            Part::Statement { old, new, edit } => {
                let is_new = self.on(*edit);
                let range = if is_new { new } else { old };
                self.begin_item(out, is_new, range.clone());
                self.place(out, is_new, range, false);
            }
            Part::Entity {
                old_lead,
                new_lead,
                old_trail,
                new_trail,
                edit,
                trail_edit,
                child,
            } => {
                let is_new = self.on(*edit);
                let trail_is_new = trail_edit.map_or(is_new, |edit| self.on(Some(edit)));
                let (lead, trail) = (
                    if is_new { new_lead } else { old_lead },
                    if trail_is_new { new_trail } else { old_trail },
                );
                let item_end = if is_new { new_trail.end } else { old_trail.end };
                self.begin_item(out, is_new, lead.start..item_end);
                self.push(out, is_new, plan.side(is_new).text_of(lead));
                // A member placed on the side its moved container is
                // placed on sits at its own indentation there.
                let rebase = self.rebase.map(|(bases, onto_new)| {
                    let own = plan
                        .containers
                        .get(*child)
                        .and_then(|child| child.bases.as_ref())
                        .filter(|_| is_new == onto_new);
                    (own.unwrap_or(bases), onto_new)
                });
                steps.push(Step::Trail {
                    is_new: trail_is_new,
                    range: trail,
                });
                steps.push(Step::Container {
                    index: *child,
                    rebase,
                });
            }
            Part::Region(pieces) => steps.extend(pieces.iter().rev().map(Step::Piece)),
        }
    }

    /// Composes `piece` of a region up to its container, as `begin_part`.
    fn begin_piece(&mut self, out: &mut String, piece: &'p Piece, steps: &mut Vec<Step<'p>>) {
        let plan = self.plan;
        match piece {
            Piece::Statement { old, new, edit } => {
                let is_new = self.selected.contains(edit);
                if let Some(range) = if is_new { new } else { old } {
                    self.begin_item(out, is_new, range.clone());
                    self.place(out, is_new, range, false);
                }
            }
            Piece::Entity {
                text,
                trail,
                child,
                edit,
                is_new,
            } if self.selected.contains(edit) == *is_new => {
                self.begin_item(out, *is_new, text.start..trail.end);
                self.push(out, *is_new, plan.side(*is_new).text_of(text));
                steps.push(Step::Trail {
                    is_new: *is_new,
                    range: trail,
                });
                if let Some(child) = child {
                    let placed = plan
                        .containers
                        .get(*child)
                        .and_then(|child| child.bases.as_ref())
                        .map(|bases| (bases, *is_new));
                    steps.push(Step::Container {
                        index: *child,
                        rebase: placed.or(self.rebase),
                    });
                }
            }
            Piece::Entity { .. } => {}
        }
    }
}

/// A step left to compose. Containers nest as deeply as the entities of a
/// file, deeper than a thread's stack holds the frames of a recursive walk,
/// so composing keeps its steps on a stack of its own.
enum Step<'p> {
    /// A part of the innermost container; `checkpoint` records where
    /// composing stood before it.
    Part {
        part: &'p Part,
        checkpoint: bool,
    },
    Piece(&'p Piece),
    /// The trail of an entity, after its container.
    Trail {
        is_new: bool,
        range: &'p Range<usize>,
    },
    /// A container opened inside the innermost one.
    Container {
        index: usize,
        rebase: Option<(&'p Bases, bool)>,
    },
    /// The tail of the innermost container, which closes it.
    Close,
}

/// A container being composed, and the checkpoints before its parts.
struct Open<'p> {
    index: usize,
    composer: Composer<'p>,
    visit: Vec<Option<Checkpoint<'p>>>,
}

/// The composer of the innermost `open` container, or `outer` outside them.
fn innermost<'a, 'p>(
    open: &'a mut [Open<'p>],
    outer: &'a mut Option<&mut Composer<'p>>,
) -> Option<&'a mut Composer<'p>> {
    match open.last_mut() {
        Some(container) => Some(&mut container.composer),
        None => outer.as_deref_mut(),
    }
}

impl fmt::Debug for StagePlan {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StagePlan")
            .field("containers", &self.containers.len())
            .field("edits", &self.owners.len())
            .finish_non_exhaustive()
    }
}

struct Builder<'s> {
    old: &'s SideTree,
    new: &'s SideTree,
    pair_of_old: FastMap<usize, usize>,
    pair_of_new: FastMap<usize, usize>,
    moved: FastSet<usize>,
    /// The pairs in place that have an entity around them on one side only.
    rewrapped: FastSet<usize>,
    /// The id of each pair's entity (the new side's).
    pair_ids: Vec<String>,
    owners: Vec<String>,
    placements: FastMap<usize, EditId>,
    /// The edit for the layout in front of a pair's entity (data formats).
    leads: FastMap<usize, EditId>,
    module: String,
    /// Whitespace changes between entities nested in an entity, which the
    /// module entity (the file's root) owns. Those between top-level entities
    /// go straight into the root's units.
    nested_orphans: Vec<Unit>,
    /// The bases of the container being built.
    bases: Option<Bases>,
    /// The edit that moves the container being built, when it moved.
    relocation: Option<EditId>,
    requires: Vec<(EditId, EditId)>,
    /// The lines git's diff of the file leaves unchanged: the renderer's rows.
    git_lines: OnceCell<GitLines>,
}

/// The lines, 1-based, that git's diff of a file leaves unchanged.
struct GitLines {
    /// The new line each unchanged old line pairs with.
    new_of_old: FastMap<usize, usize>,
    unchanged_new: FastSet<usize>,
}

/// How far a `Builder` had got, to undo what it built since.
struct BuiltSoFar {
    owners: usize,
    units: usize,
    nested_orphans: usize,
    requires: usize,
}

impl Builder<'_> {
    fn edit(&mut self, owner: &str) -> EditId {
        self.owners.push(owner.to_owned());
        self.owners.len() - 1
    }

    fn built_so_far(&self, units: &[Unit]) -> BuiltSoFar {
        BuiltSoFar {
            owners: self.owners.len(),
            units: units.len(),
            nested_orphans: self.nested_orphans.len(),
            requires: self.requires.len(),
        }
    }

    fn roll_back(&mut self, checkpoint: BuiltSoFar, units: &mut Vec<Unit>) {
        self.owners.truncate(checkpoint.owners);
        units.truncate(checkpoint.units);
        self.nested_orphans.truncate(checkpoint.nested_orphans);
        self.requires.truncate(checkpoint.requires);
    }

    fn git_lines(&self) -> &GitLines {
        self.git_lines.get_or_init(|| {
            let (lines, diff) = line_diff(self.old.text(), self.new.text());
            let ends = (lines.before.len(), lines.after.len());
            // The unchanged lines before each hunk, and after the last, pair
            // in order.
            let hunks = diff
                .hunks()
                .map(|hunk| {
                    let range = |lines: Range<u32>| lines.start as usize..lines.end as usize;
                    (range(hunk.before), range(hunk.after))
                })
                .chain(std::iter::once((ends.0..ends.0, ends.1..ends.1)));
            let mut new_of_old = FastMap::default();
            let (mut old_line, mut new_line) = (0, 0);
            for (before, after) in hunks {
                for offset in 0..before.start.saturating_sub(old_line) {
                    new_of_old.insert(old_line + offset + 1, new_line + offset + 1);
                }
                (old_line, new_line) = (before.end, after.end);
            }
            let unchanged_new = new_of_old.values().copied().collect();
            GitLines {
                new_of_old,
                unchanged_new,
            }
        })
    }

    /// Whether git's diff of the file pairs the lines `old` spans with those
    /// `new` spans, unchanged, one by one.
    fn git_pairs(&self, old: &Range<usize>, new: &Range<usize>) -> bool {
        let new_of_old = &self.git_lines().new_of_old;
        let lines = |side: &SideTree, range: &Range<usize>| {
            side.parsed
                .as_ref()
                .filter(|_| !range.is_empty())
                .map(|parsed| parsed.line_of(range.start)..=parsed.line_of(range.end - 1))
        };
        match (lines(self.old, old), lines(self.new, new)) {
            (Some(old_lines), Some(new_lines)) => {
                old_lines.clone().count() == new_lines.clone().count()
                    && old_lines
                        .zip(new_lines)
                        .all(|(old_line, new_line)| new_of_old.get(&old_line) == Some(&new_line))
            }
            (old_lines, new_lines) => old_lines.is_none() && new_lines.is_none(),
        }
    }

    /// Whether the renderer draws `parts`, the statements of an opened
    /// block, as staging aligned them: git pairs every statement they leave
    /// unchanged with its twin, and no line they change was changed by git
    /// elsewhere on the other side as well, outside the statement `old` and
    /// `new` (the renderer pairs such lines as a move).
    fn rows_follow(&self, parts: &[Part], old: &Range<usize>, new: &Range<usize>) -> bool {
        let pieces: Vec<&Piece> = region_pieces_of(parts).collect();
        let unchanged_pair = |old: &Range<usize>, new: &Range<usize>| {
            !self.same(old, new) || self.git_pairs(old, new)
        };
        let paired = parts.iter().all(|part| match part {
            Part::Statement { old, new, .. } => unchanged_pair(old, new),
            _ => true,
        }) && pieces.iter().all(|piece| match piece {
            Piece::Statement {
                old: Some(old),
                new: Some(new),
                ..
            } => unchanged_pair(old, new),
            _ => true,
        });
        let changed = |is_new: bool| -> FastSet<&str> {
            let side = if is_new { self.new } else { self.old };
            pieces
                .iter()
                .filter_map(|piece| match piece {
                    Piece::Statement { old, new, .. } => if is_new { new } else { old }.as_ref(),
                    Piece::Entity { .. } => None,
                })
                .flat_map(|range| side.text_of(range).lines())
                .map(str::trim)
                .filter(|line| line.chars().any(char::is_alphanumeric))
                .collect()
        };
        let git_lines = self.git_lines();
        // The lines of a side outside `inside` that git changed.
        let changed_outside = |is_new: bool, inside: Range<usize>| {
            let side = if is_new { self.new } else { self.old };
            let mut start = 0;
            side.text()
                .split_inclusive('\n')
                .enumerate()
                .filter_map(move |(index, line)| {
                    let at = start;
                    start += line.len();
                    let unchanged = if is_new {
                        git_lines.unchanged_new.contains(&(index + 1))
                    } else {
                        git_lines.new_of_old.contains_key(&(index + 1))
                    };
                    (!unchanged && !inside.contains(&at)).then(|| line.trim())
                })
        };
        let (old_changed, new_changed) = (changed(false), changed(true));
        paired
            && !changed_outside(true, new.clone()).any(|line| old_changed.contains(line))
            && !changed_outside(false, old.clone()).any(|line| new_changed.contains(line))
    }

    fn same(&self, old: &Range<usize>, new: &Range<usize>) -> bool {
        self.rebased_old(old) == self.new.text_of(new)
    }

    /// The old text of `old` at the new indentation of the container being
    /// built, when that moved to one.
    fn rebased_old(&self, old: &Range<usize>) -> Cow<'_, str> {
        let old_text = self.old.text_of(old);
        match &self.bases {
            Some(bases) => {
                let at_line_start =
                    old.start == 0 || self.old.text().get(old.start - 1..old.start) == Some("\n");
                Cow::Owned(bases.rebase(old_text, false, at_line_start))
            }
            None => Cow::Borrowed(old_text),
        }
    }

    fn side(&self, is_new: bool) -> &SideTree {
        if is_new { self.new } else { self.old }
    }

    fn pair_of(&self, is_new: bool, index: usize) -> Option<usize> {
        let pairs = if is_new {
            &self.pair_of_new
        } else {
            &self.pair_of_old
        };
        pairs.get(&index).copied()
    }

    fn placement(&mut self, pair: usize) -> EditId {
        if let Some(&edit) = self.placements.get(&pair) {
            return edit;
        }
        let owner = self.pair_ids.get(pair).cloned().unwrap_or_default();
        let edit = self.edit(&owner);
        self.placements.insert(pair, edit);
        edit
    }

    /// `relocation`: the edit that moves the entity when it moved into
    /// another container or to a new indentation. Its new header goes with it
    /// then, as code that moved out of or into a class or object often has to
    /// change its signature or separator to compile.
    fn container(
        &mut self,
        owner: &str,
        shapes: (Option<Shape>, Option<Shape>),
        spans: (Range<usize>, Range<usize>),
        is_root: bool,
        bases: Option<Bases>,
        relocation: Option<EditId>,
    ) -> Result<Container> {
        let (old_span, new_span) = spans;
        self.bases = bases;
        self.relocation = relocation;
        let Some((old, new)) = shapes.0.zip(shapes.1) else {
            let changed = !self.same(&old_span, &new_span);
            let header = changed.then(|| relocation.unwrap_or_else(|| self.edit(owner)));
            let unit = header
                .filter(|_| relocation.is_none())
                .map(|edit| Unit::header(edit, old_span.clone(), new_span.clone()));
            let whole = |span: Range<usize>| Frame {
                head: span.clone(),
                edited_head: span.clone(),
                tail: span.end..span.end,
                span,
                list: List::default(),
            };
            self.relocation = None;
            return Ok(Container {
                owner: owner.to_owned(),
                old: whole(old_span),
                new: whole(new_span),
                head_changed: changed,
                tail_changed: false,
                header,
                parts: Vec::new(),
                units: unit.into_iter().collect(),
                bases: self.bases.take(),
            });
        };
        let head_changed = !self.same(&old.head, &new.head);
        let tail_changed = !self.same(&old.tail, &new.tail);
        let own_header = (!is_root && (head_changed || tail_changed))
            .then(|| relocation.unwrap_or_else(|| self.edit(owner)));
        // A head whose last line runs on into its first child (the `- ` of a
        // compact YAML item) leaves that line to the child when its own part
        // of it stayed the same.
        let edited_heads = match (
            self.old.shared_line_start(&old),
            self.new.shared_line_start(&new),
        ) {
            (Some(old_cut), Some(new_cut))
                if relocation.is_none()
                    && self.same(&(old_cut..old.head.end), &(new_cut..new.head.end)) =>
            {
                // A head all on the shared line keeps none of it: nothing
                // there, at the start of the line.
                (
                    old.head.start.min(old_cut)..old_cut,
                    new.head.start.min(new_cut)..new_cut,
                )
            }
            _ => (old.head.clone(), new.head.clone()),
        };
        let mut units: Vec<Unit> = own_header
            .filter(|_| relocation.is_none())
            .map(|edit| {
                if !head_changed {
                    return Unit::header(edit, old.tail.clone(), new.tail.clone());
                }
                // A side with none of the head left has no lines in it.
                let lines = |range: Range<usize>| {
                    (!range.is_empty()).then_some(range).into_iter().collect()
                };
                Unit {
                    old: lines(edited_heads.0.clone()),
                    new: lines(edited_heads.1.clone()),
                    ..Unit::header(edit, 0..0, 0..0)
                }
            })
            .into_iter()
            .collect();
        // Where only one side closes its body (C#'s `namespace Shop { … }` to
        // `namespace Shop;`), the last item's line break comes or goes with
        // the closing brace.
        let closing = own_header.filter(|_| old.tail.is_empty() != new.tail.is_empty());
        let mut parts = self.align(owner, &old.items, &new.items, &mut units, is_root, closing)?;
        self.tie_block_ends(&mut parts, &mut units, &old.items, &new.items);
        self.tie_groups(owner, &mut parts, &mut units, &old.groups, &new.groups);
        self.tie_tags(owner, &mut parts, &mut units, &old.items, &new.items);
        // The module's rows are drawn from one range of lines per unit and
        // side, which the two ends of a move would stretch over the entities
        // between them. Tags that move are a new nesting, not a move:
        // `tie_tags` keeps an element's tags and neighbours together.
        if !is_root && self.old.language.tag_kinds().is_none() {
            self.tie_moves(owner, &mut parts, &mut units);
        }
        if let Some(header) = own_header.filter(|_| relocation.is_none()) {
            let lines = (self.old.frame_lines(&old), self.new.frame_lines(&new));
            self.tie_reflowed_frame(owner, header, &mut parts, &mut units, lines);
        }
        // The end of a file is not a change to stage on its own: it goes with
        // the last change when that reaches the end, else with the module
        // entity as a whole.
        let header = if is_root {
            tail_changed
                .then(|| last_edit(&parts))
                .map(|edit| edit.unwrap_or_else(|| self.edit(owner)))
        } else {
            own_header
        };
        // Entries of an object do not fit an array's brackets (nor a YAML
        // mapping's a sequence's markers): when the collection changed kind,
        // its header and its entries stage together.
        if old
            .collection
            .zip(new.collection)
            .is_some_and(|(old_kind, new_kind)| old_kind != new_kind)
        {
            let mut edits: Vec<EditId> = header
                .into_iter()
                .chain(parts.iter().flat_map(Part::edits))
                .collect();
            edits.sort_unstable();
            edits.dedup();
            for pair in edits.windows(2) {
                if let [one, other] = pair {
                    self.requires.extend([(*one, *other), (*other, *one)]);
                }
            }
        }
        self.relocation = None;
        Ok(Container {
            owner: owner.to_owned(),
            old: Frame {
                span: old_span,
                edited_head: edited_heads.0,
                head: old.head,
                tail: old.tail,
                list: old.list,
            },
            new: Frame {
                span: new_span,
                edited_head: edited_heads.1,
                head: new.head,
                tail: new.tail,
                list: new.list,
            },
            header,
            head_changed: relocation.is_some() || (head_changed && !is_root),
            tail_changed: relocation.is_some() || tail_changed,
            parts,
            units,
            bases: self.bases.take(),
        })
    }

    /// An opened statement (`Shape::groups`) that comes or goes is one unit,
    /// its head and tail, and the members placed in it stage with that unit,
    /// so no stage leaves `type (` without its `)`.
    fn tie_groups(
        &mut self,
        owner: &str,
        parts: &mut [Part],
        units: &mut Vec<Unit>,
        old_groups: &[Range<usize>],
        new_groups: &[Range<usize>],
    ) {
        for (is_new, groups) in [(false, old_groups), (true, new_groups)] {
            for group in groups {
                let mut fragments = Vec::new();
                let mut members = Vec::new();
                let mut one_sided = false;
                for piece in region_pieces_of(parts) {
                    match piece {
                        Piece::Statement { old, new, edit } => {
                            let (own, other) = if is_new { (new, old) } else { (old, new) };
                            if !own.as_ref().is_some_and(|range| overlaps(range, group)) {
                                continue;
                            }
                            // The text of a member found on one side only is a
                            // statement piece of the member's own.
                            if self
                                .owners
                                .get(*edit)
                                .is_some_and(|edit_owner| edit_owner == owner)
                            {
                                fragments.push(*edit);
                                one_sided |= other.is_none();
                            } else {
                                members.push(*edit);
                            }
                        }
                        Piece::Entity {
                            text,
                            trail,
                            edit,
                            is_new: piece_is_new,
                            ..
                        } => {
                            if *piece_is_new == is_new && overlaps(&(text.start..trail.end), group)
                            {
                                members.push(*edit);
                            }
                        }
                    }
                }
                if !one_sided {
                    continue;
                }
                let Some(&into) = fragments.first() else {
                    continue;
                };
                for edit in members {
                    self.requires.extend([(edit, into), (into, edit)]);
                }
                let merged: FastSet<EditId> =
                    fragments.into_iter().filter(|&edit| edit != into).collect();
                self.merge_edits(parts, units, &merged, into);
            }
        }
    }

    /// In a language with `LanguagePlugin::tag_kinds`, makes changed
    /// neighbours one unit, and the tags of an element that comes, goes or
    /// changes its name, with the statements it only indents anew.
    fn tie_tags(
        &mut self,
        owner: &str,
        parts: &mut [Part],
        units: &mut Vec<Unit>,
        old_items: &[Item],
        new_items: &[Item],
    ) {
        let language = self.old.language;
        let Some([opening, closing]) = language.tag_kinds() else {
            return;
        };
        let mut together: Vec<(EditId, EditId)> = Vec::new();
        for part in parts.iter() {
            let Part::Region(pieces) = part else {
                continue;
            };
            together.extend(pieces.windows(2).filter_map(|pair| match pair {
                [
                    Piece::Statement { edit, .. },
                    Piece::Statement { edit: next, .. },
                ] => Some((*edit, *next)),
                _ => None,
            }));
        }
        together.extend(parts.windows(2).filter_map(|pair| match pair {
            [
                Part::Statement { edit, .. },
                Part::Statement { edit: next, .. },
            ] => edit.zip(*next),
            _ => None,
        }));
        for (is_new, items) in [(false, old_items), (true, new_items)] {
            let edit_of = |item: &Item| {
                region_pieces_of(parts).find_map(|piece| match piece {
                    Piece::Statement { old, new, edit } => {
                        let range = if is_new { new } else { old };
                        (range.as_ref() == Some(&item.slot)).then_some(*edit)
                    }
                    Piece::Entity { .. } => None,
                })
            };
            let mut open: Vec<&Item> = Vec::new();
            for item in items {
                let kind = item.kind.statement_name(language);
                if kind == Some(opening) {
                    open.push(item);
                } else if kind == Some(closing)
                    && let Some(start) = open.pop()
                    && let Some((start_edit, end_edit)) = edit_of(start).zip(edit_of(item))
                {
                    together.push((start_edit, end_edit));
                    let inside = start.slot.end..item.slot.start;
                    together.extend(parts.iter().filter_map(|part| match part {
                        Part::Statement { old, new, edit } => {
                            let range = if is_new { new } else { old };
                            let edit = edit.filter(|_| encloses(&inside, range))?;
                            Some((start_edit, edit))
                        }
                        _ => None,
                    }));
                }
            }
        }
        let owned = |edit: &EditId| self.owners.get(*edit).is_some_and(|edit| edit == owner);
        together.retain(|(one, other)| one != other && owned(one) && owned(other));
        self.join_edits(parts, units, together);
    }

    /// A statement taken out in one place and put in another with the same
    /// text moved: staging one end alone would leave it twice or not at all,
    /// so its ends are one unit. Statements that moved next to each other,
    /// and stay next to each other, are one unit too.
    fn tie_moves(&mut self, owner: &str, parts: &mut [Part], units: &mut Vec<Unit>) {
        // Where a piece is: its part, and its place in that part's region.
        type At = (usize, usize);
        let mut ends: FastMap<String, [Vec<(At, EditId)>; 2]> = FastMap::default();
        for (part_index, part) in parts.iter().enumerate() {
            let Part::Region(pieces) = part else {
                continue;
            };
            for (piece_index, piece) in pieces.iter().enumerate() {
                let (range, is_new, edit) = match piece {
                    Piece::Statement {
                        old: Some(old),
                        new: None,
                        edit,
                    } => (old, false, *edit),
                    Piece::Statement {
                        old: None,
                        new: Some(new),
                        edit,
                    } => (new, true, *edit),
                    _ => continue,
                };
                if self
                    .owners
                    .get(edit)
                    .is_none_or(|edit_owner| edit_owner != owner)
                {
                    continue;
                }
                // Indentation and blank lines aside: a move changes those.
                let text = self
                    .side(is_new)
                    .text_of(range)
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
                if text.is_empty() {
                    continue;
                }
                if let Some(at) = ends.entry(text).or_default().get_mut(usize::from(is_new)) {
                    at.push(((part_index, piece_index), edit));
                }
            }
        }
        // Each move's ends, by where its new end is.
        let mut moves: Vec<[(At, EditId); 2]> = ends
            .into_values()
            .filter_map(|[old, new]| match (old.as_slice(), new.as_slice()) {
                ([old], [new]) => Some([*old, *new]),
                _ => None,
            })
            .collect();
        moves.sort_unstable_by_key(|[_, (at, _)]| *at);
        let next = |(part, piece): At| (part, piece + 1);
        let mut together: Vec<(EditId, EditId)> = moves
            .iter()
            .map(|[(_, old), (_, new)]| (*old, *new))
            .collect();
        together.extend(moves.windows(2).filter_map(|pair| match pair {
            [
                [(old, _), (new, edit)],
                [(next_old, _), (next_new, next_edit)],
            ] if next(*old) == *next_old && next(*new) == *next_new => Some((*edit, *next_edit)),
            _ => None,
        }));
        // The unit listed first stands for the move.
        let listed = |edit: EditId| {
            units
                .iter()
                .position(|unit| unit.edit == edit)
                .unwrap_or(usize::MAX)
        };
        let together = together
            .into_iter()
            .map(|(one, other)| {
                if listed(other) < listed(one) {
                    (other, one)
                } else {
                    (one, other)
                }
            })
            .collect();
        self.join_edits(parts, units, together);
    }

    /// Makes each pair of edits in `together` one, in turn: the second joins
    /// the first, or what that has joined by then.
    fn join_edits(
        &mut self,
        parts: &mut [Part],
        units: &mut Vec<Unit>,
        together: Vec<(EditId, EditId)>,
    ) {
        let mut became: FastMap<EditId, EditId> = FastMap::default();
        for (one, other) in together {
            let current = |edit: EditId| {
                std::iter::successors(Some(edit), |edit| became.get(edit).copied())
                    .last()
                    .unwrap_or(edit)
            };
            let (one, other) = (current(one), current(other));
            if one != other {
                self.merge_edits(parts, units, &FastSet::from_iter([other]), one);
                became.insert(other, one);
            }
        }
    }

    /// A statement that has to end its block (a Rust tail expression, Lua's
    /// `return`) on either side is one unit with every statement composed
    /// after it, and an entity placed after it stages with that unit, so no
    /// stage puts code after it.
    fn tie_block_ends(
        &mut self,
        parts: &mut [Part],
        units: &mut Vec<Unit>,
        old_items: &[Item],
        new_items: &[Item],
    ) {
        let language = self.old.language;
        // Only a block's last statement, comments aside, can end it.
        let ending = |items: &[Item]| {
            items
                .iter()
                .rev()
                .find(|item| !item.kind.is_comment(language))
                .filter(|item| {
                    item.kind
                        .statement_name(language)
                        .is_some_and(|name| language.ends_block(name))
                })
                .map(|item| item.core.clone())
        };
        let (old_end, new_end) = (ending(old_items), ending(new_items));
        if old_end.is_none() && new_end.is_none() {
            return;
        }
        let holds = |range: Option<&Range<usize>>, end: &Option<Range<usize>>| {
            range
                .zip(end.as_ref())
                .is_some_and(|(range, end)| encloses(range, end))
        };
        // The edit of the first piece that holds an end, and the statement
        // edits composed after it, in its region or a later one.
        let mut end_edit = None;
        let mut merged = FastSet::default();
        let mut placed_after = Vec::new();
        for piece in region_pieces_of(parts) {
            match (end_edit, piece) {
                (None, Piece::Statement { old, new, edit })
                    if holds(old.as_ref(), &old_end) || holds(new.as_ref(), &new_end) =>
                {
                    end_edit = Some(*edit);
                }
                (None, _) => {}
                (Some(_), Piece::Statement { edit, .. }) => {
                    merged.insert(*edit);
                }
                (Some(_), Piece::Entity { edit, .. }) => placed_after.push(*edit),
            }
        }
        let Some(end_edit) = end_edit else {
            return;
        };
        merged.remove(&end_edit);
        for edit in placed_after {
            self.requires.extend([(edit, end_edit), (end_edit, edit)]);
        }
        self.merge_edits(parts, units, &merged, end_edit);
    }

    /// A body that runs onto the line of its head or tail on one side only
    /// (`{ x }` against `x` on a line of its own): the header edit breaks or
    /// joins that line, so the items on it stage with the header, or each
    /// would stage with the other side's line break around it. So do the
    /// items that stand between those and the head or tail on the other side
    /// (`{\n // y\n x\n }`), which have no place on the joined line.
    fn tie_reflowed_frame(
        &mut self,
        owner: &str,
        header: EditId,
        parts: &mut [Part],
        units: &mut Vec<Unit>,
        (old_lines, new_lines): (FrameLines, FrameLines),
    ) {
        struct Item {
            old: Option<Range<usize>>,
            new: Option<Range<usize>>,
            edits: Vec<EditId>,
        }
        let head_reflowed = old_lines.head.is_some() != new_lines.head.is_some();
        let tail_reflowed = old_lines.tail.is_some() != new_lines.tail.is_some();
        if !head_reflowed && !tail_reflowed {
            return;
        }
        let mut items = Vec::new();
        for part in parts.iter() {
            match part {
                Part::Statement { old, new, edit } => items.push(Item {
                    old: Some(old.clone()),
                    new: Some(new.clone()),
                    edits: edit.iter().copied().collect(),
                }),
                Part::Entity {
                    old_lead,
                    new_lead,
                    old_trail,
                    new_trail,
                    ..
                } => items.push(Item {
                    old: Some(old_lead.start..old_trail.end),
                    new: Some(new_lead.start..new_trail.end),
                    edits: part.edits(),
                }),
                Part::Region(pieces) => {
                    items.extend(pieces.iter().map(|piece| match piece {
                        Piece::Statement { old, new, edit } => Item {
                            old: old.clone(),
                            new: new.clone(),
                            edits: vec![*edit],
                        },
                        Piece::Entity {
                            text,
                            trail,
                            edit,
                            is_new,
                            ..
                        } => {
                            let range = Some(text.start..trail.end);
                            let (old, new) = if *is_new {
                                (None, range)
                            } else {
                                (range, None)
                            };
                            Item {
                                old,
                                new,
                                edits: vec![*edit],
                            }
                        }
                    }));
                }
            }
        }
        let on = |range: &Option<Range<usize>>, line: &Option<Range<usize>>| {
            range
                .as_ref()
                .zip(line.as_ref())
                .is_some_and(|(range, line)| overlaps(range, line))
        };
        let on_head = |item: &Item| {
            head_reflowed && (on(&item.old, &old_lines.head) || on(&item.new, &new_lines.head))
        };
        let on_tail = |item: &Item| {
            tail_reflowed && (on(&item.old, &old_lines.tail) || on(&item.new, &new_lines.tail))
        };
        // On each side, from the head to the last item on the head's line,
        // and from the first item on the tail's line to the tail.
        let reaches = |side: fn(&Item) -> &Option<Range<usize>>, lines: &FrameLines| {
            let head_reach = items
                .iter()
                .filter(|item| on_head(item))
                .filter_map(|item| side(item).as_ref())
                .map(|range| range.end)
                .max()
                .map(|end| lines.body.start..end);
            let tail_reach = items
                .iter()
                .filter(|item| on_tail(item))
                .filter_map(|item| side(item).as_ref())
                .map(|range| range.start)
                .min()
                .map(|start| start..lines.body.end);
            [head_reach, tail_reach]
        };
        let old_reaches = reaches(|item| &item.old, &old_lines);
        let new_reaches = reaches(|item| &item.new, &new_lines);
        let edits = items
            .iter()
            .filter(|item| {
                old_reaches.iter().any(|reach| on(&item.old, reach))
                    || new_reaches.iter().any(|reach| on(&item.new, reach))
            })
            .flat_map(|item| item.edits.iter().copied())
            .filter(|&edit| edit != header);
        let mut merged = FastSet::default();
        for edit in edits {
            if self
                .owners
                .get(edit)
                .is_some_and(|edit_owner| edit_owner == owner)
            {
                merged.insert(edit);
            } else {
                self.requires.extend([(edit, header), (header, edit)]);
            }
        }
        self.merge_edits(parts, units, &merged, header);
    }

    /// Makes the `merged` edits one with `into`: the parts and requirements
    /// that name them name `into`, and their units join its unit.
    fn merge_edits(
        &mut self,
        parts: &mut [Part],
        units: &mut Vec<Unit>,
        merged: &FastSet<EditId>,
        into: EditId,
    ) {
        let merge = |edit: &mut EditId| {
            if merged.contains(edit) {
                *edit = into;
            }
        };
        for part in parts.iter_mut() {
            match part {
                Part::Statement { edit, .. } => {
                    if let Some(edit) = edit {
                        merge(edit);
                    }
                }
                Part::Entity {
                    edit, trail_edit, ..
                } => {
                    for edit in [edit, trail_edit].into_iter().flatten() {
                        merge(edit);
                    }
                }
                Part::Region(pieces) => {
                    for piece in pieces {
                        if let Piece::Statement { edit, .. } = piece {
                            merge(edit);
                        }
                    }
                }
            }
        }
        for (edit, required) in &mut self.requires {
            merge(edit);
            merge(required);
        }
        let (taken, kept): (Vec<Unit>, Vec<Unit>) = std::mem::take(units)
            .into_iter()
            .partition(|unit| merged.contains(&unit.edit));
        *units = kept;
        let mut taken = taken.into_iter();
        // A statement that only its neighbours' lines moved across has no
        // unit of its own: the first one merged into it stands for it.
        let into_unit = match units.iter().position(|unit| unit.edit == into) {
            Some(at) => units.get_mut(at),
            None => taken.next().and_then(|unit| {
                units.push(Unit { edit: into, ..unit });
                units.last_mut()
            }),
        };
        if let Some(into_unit) = into_unit {
            for unit in taken {
                into_unit.old.extend(unit.old);
                into_unit.new.extend(unit.new);
                into_unit.statement_kinds.extend(unit.statement_kinds);
            }
        }
    }

    /// `core`: the item's text as it aligns (see `align`).
    fn key<'t>(&self, item: &Item, core: &'t str, is_new: bool) -> Key<'t> {
        match item.kind {
            ItemKind::Statement(_) => Key::Statement(core),
            ItemKind::Entity(index) => match self.pair_of(is_new, index) {
                Some(pair) if self.moved.contains(&pair) => Key::Moved { pair, is_new },
                Some(pair) => Key::Pair(pair),
                None => Key::Alone { index, is_new },
            },
        }
    }

    /// The parts that `old_items` and `new_items` make. `closing` is the edit
    /// of the end of what holds them, when only one side has one.
    fn align(
        &mut self,
        owner: &str,
        old_items: &[Item],
        new_items: &[Item],
        units: &mut Vec<Unit>,
        is_root: bool,
        closing: Option<EditId>,
    ) -> Result<Vec<Part>> {
        let (old_text, new_text) = (self.old.text(), self.new.text());
        // A statement only reindented is the same statement: its new
        // indentation is its own change. Not where indentation is syntax.
        let reindents = self.old.language.indented_block().is_none();
        let cores = |items: &[Item], text: &str| -> Vec<String> {
            items
                .iter()
                .map(|item| {
                    let core = text.get(item.core.clone()).unwrap_or("");
                    if reindents {
                        core.lines()
                            .map(str::trim_start)
                            .collect::<Vec<_>>()
                            .join("\n")
                    } else {
                        core.to_owned()
                    }
                })
                .collect()
        };
        let (old_cores, new_cores) = (cores(old_items, old_text), cores(new_items, new_text));
        let old_keys: Vec<Key> = old_items
            .iter()
            .zip(&old_cores)
            .map(|(item, core)| self.key(item, core, false))
            .collect();
        let new_keys: Vec<Key> = new_items
            .iter()
            .zip(&new_cores)
            .map(|(item, core)| self.key(item, core, true))
            .collect();
        let mut parts = Vec::new();
        // The change of the item directly before, which an entity whose
        // leading whitespace changed rides along with.
        let mut open_edit: Option<EditId> = None;
        // An unchanged item whose line break alone changed, waiting for the
        // change after it: an item that comes or goes behind the last
        // statement of a Python block gives that statement its line break.
        // With the last line of the item on each side, when it gained or lost
        // a separator there.
        let mut pending: Option<(usize, Own, Option<OldAndNew>)> = None;

        let mut alignment = anchored_alignment(&old_keys, &new_keys);
        if let Some(tags) = self.old.language.tag_kinds() {
            let language = self.old.language;
            let nesting = |items: &[Item]| -> Vec<isize> {
                items
                    .iter()
                    .map(|item| match item.kind.statement_name(language) {
                        Some(kind) if kind == tags[0] => 1,
                        Some(kind) if kind == tags[1] => -1,
                        _ => 0,
                    })
                    .collect()
            };
            alignment = whole_blocks(
                alignment,
                (&old_keys, &nesting(old_items)),
                (&new_keys, &nesting(new_items)),
            );
        }
        for (tag, old_range, new_range) in alignment {
            if tag == DiffTag::Equal {
                for (old_index, new_index) in old_range.zip(new_range) {
                    let (Some(old_item), Some(new_item)) =
                        (old_items.get(old_index), new_items.get(new_index))
                    else {
                        continue;
                    };
                    if let Some((index, own, _)) = pending.take() {
                        let edit = self.own_edit(own, owner, units, is_root);
                        set_edit(&mut parts, index, edit);
                    }
                    let old_lead = old_item.slot.start..old_item.core.start;
                    let new_lead = new_item.slot.start..new_item.core.start;
                    let old_trail = old_item.core.end..old_item.slot.end;
                    let new_trail = new_item.core.end..new_item.slot.end;
                    let lead_differs = !self.same(&old_lead, &new_lead);
                    let trail_differs = !self.same(&old_trail, &new_trail);
                    let separator_changed = old_text.get(old_trail.clone()).map(str::trim)
                        != new_text.get(new_trail.clone()).map(str::trim);
                    let closing = closing.filter(|_| {
                        old_index + 1 == old_items.len() && new_index + 1 == new_items.len()
                    });
                    // The end of an entity's last line, changed along with
                    // its lead, is lines away from it: a change of its own.
                    let trail_apart = matches!(old_item.kind, ItemKind::Entity(_))
                        && !self.old.language.is_data()
                        && (lead_differs || closing.is_some())
                        && trail_differs
                        && !separator_changed;
                    let (own, rides) = match (old_item.kind, new_item.kind) {
                        (ItemKind::Statement(kind), ItemKind::Statement(_)) => {
                            // Line breaks that the change before added or
                            // removed go with it; a new indentation is the
                            // statement's own change.
                            let rides = open_edit.filter(|_| {
                                indentation(old_text.get(old_lead.clone()))
                                    == indentation(new_text.get(new_lead.clone()))
                            });
                            let own = Own::Statement {
                                old: old_item.core.clone(),
                                new: new_item.core.clone(),
                                kind,
                            };
                            (own, rides)
                        }
                        (ItemKind::Entity(_), ItemKind::Entity(new_index)) => {
                            let pair = self.pair_of(true, new_index).context("unpaired")?;
                            let own = Own::Entity {
                                pair,
                                lead: (old_lead.clone(), new_lead.clone()),
                                trail: (!trail_apart)
                                    .then(|| (old_trail.clone(), new_trail.clone())),
                            };
                            // A new indentation is the entity's own change,
                            // and in config (JSON, YAML) so is all its
                            // layout, as the renderer lists the entry for it.
                            let language = self.old.language;
                            let rides = open_edit.filter(|_| {
                                (!language.is_data() || language.is_prose())
                                    && indentation(old_text.get(old_lead.clone()))
                                        == indentation(new_text.get(new_lead.clone()))
                            });
                            (own, rides)
                        }
                        _ => bail!("aligned a statement with an entity"),
                    };
                    // A statement whose own lines were reindented.
                    let core_differs = matches!(old_item.kind, ItemKind::Statement(_))
                        && !self.same(&old_item.core, &new_item.core);
                    let rides = rides.filter(|_| !core_differs);
                    let edit = if lead_differs || core_differs {
                        Some(match rides {
                            Some(edit) => edit,
                            None => self.own_edit(own, owner, units, is_root),
                        })
                    } else {
                        if trail_differs && !trail_apart {
                            let last_byte = |core: &Range<usize>| {
                                core.end.saturating_sub(1).max(core.start)..core.end
                            };
                            let lines = separator_changed
                                .then(|| (last_byte(&old_item.core), last_byte(&new_item.core)));
                            pending = Some((parts.len(), own, lines));
                        }
                        None
                    };
                    let trail_edit = trail_apart.then(|| {
                        closing.unwrap_or_else(|| {
                            self.orphan_whitespace(
                                None,
                                Some((old_trail.clone(), new_trail.clone())),
                                units,
                                is_root,
                            )
                        })
                    });
                    open_edit = None;
                    parts.push(match (old_item.kind, new_item.kind) {
                        (ItemKind::Entity(_), ItemKind::Entity(new_index)) => Part::Entity {
                            old_lead,
                            new_lead,
                            old_trail,
                            new_trail,
                            edit,
                            trail_edit,
                            child: self.pair_of(true, new_index).context("unpaired")? + 1,
                        },
                        _ => Part::Statement {
                            old: old_item.slot.clone(),
                            new: new_item.slot.clone(),
                            edit,
                        },
                    });
                }
                continue;
            }

            let region_old = old_items.get(old_range.clone()).unwrap_or_default();
            let region_new = new_items.get(new_range.clone()).unwrap_or_default();
            let region_keys = (
                old_keys.get(old_range).unwrap_or_default(),
                new_keys.get(new_range).unwrap_or_default(),
            );
            // The region's pieces, and the parts of the statements in it
            // that `open_statement` opens.
            let mut region = Vec::new();
            match self.wrap((region_old, region_new), region_keys) {
                // A block put around statements (or taken away) is one
                // change: the pieces before and after it pair as usual.
                Some((wrap_old, wrap_new)) => {
                    self.region_pieces(
                        owner,
                        (
                            region_old.get(..wrap_old.start).unwrap_or_default(),
                            region_new.get(..wrap_new.start).unwrap_or_default(),
                        ),
                        (
                            region_keys.0.get(..wrap_old.start).unwrap_or_default(),
                            region_keys.1.get(..wrap_new.start).unwrap_or_default(),
                        ),
                        &mut region,
                        units,
                        is_root,
                    )?;
                    let piece = self.wrap_piece(
                        owner,
                        region_old.get(wrap_old.clone()).unwrap_or_default(),
                        region_new.get(wrap_new.clone()).unwrap_or_default(),
                        units,
                    );
                    push_piece(&mut region, piece);
                    self.region_pieces(
                        owner,
                        (
                            region_old.get(wrap_old.end..).unwrap_or_default(),
                            region_new.get(wrap_new.end..).unwrap_or_default(),
                        ),
                        (
                            region_keys.0.get(wrap_old.end..).unwrap_or_default(),
                            region_keys.1.get(wrap_new.end..).unwrap_or_default(),
                        ),
                        &mut region,
                        units,
                        is_root,
                    )?;
                }
                None => self.region_pieces(
                    owner,
                    (region_old, region_new),
                    region_keys,
                    &mut region,
                    units,
                    is_root,
                )?,
            }
            let edits: Vec<EditId> = region.iter().flat_map(Part::edits).collect();
            if let Some((index, _, lines)) = pending.take()
                && let Some(&first) = edits.first()
            {
                set_edit(&mut parts, index, first);
                // Its line is that change's too (the `,` a field gains when
                // one is added after it).
                if let Some((old_line, new_line)) = lines
                    && let Some(unit) = units.iter_mut().rev().find(|unit| unit.edit == first)
                {
                    unit.old.push(old_line);
                    unit.new.push(new_line);
                }
            }
            open_edit = edits.last().copied();
            parts.extend(region);
        }
        if let Some((index, own, _)) = pending {
            // The line break that ends the file, gained or lost, goes with
            // the module entity as a whole, like the rest of the file's end.
            let relined = self.old.text().ends_with('\n') != self.new.text().ends_with('\n');
            let edit = if is_root && relined {
                self.edit(owner)
            } else {
                self.own_edit(own, owner, units, is_root)
            };
            set_edit(&mut parts, index, edit);
        }
        Ok(parts)
    }

    /// A block one side puts around statements of the other (or takes away):
    /// a statement whose lines between its first and last, indentation
    /// aside, keep a run of the other side's statements in order, edited or
    /// not. Its added comment right above it goes with it. The items of each
    /// side it spans.
    fn wrap(
        &self,
        (old, new): (&[Item], &[Item]),
        (old_keys, new_keys): (&[Key], &[Key]),
    ) -> Option<(Range<usize>, Range<usize>)> {
        let likes = like_statements(old_keys, new_keys);
        let lines = |side: &SideTree, item: &Item| -> Option<Vec<String>> {
            matches!(item.kind, ItemKind::Statement(_)).then(|| {
                side.text_of(&item.core)
                    .lines()
                    .map(|line| line.trim().to_owned())
                    .collect()
            })
        };
        let language = self.old.language;
        // A statement with a body of statements: `if`, a loop, `try`, a block.
        let is_block = |item: &Item| {
            item.kind.statement_name(language).is_some_and(|name| {
                matches!(name, "statement_block" | "block")
                    || ["if_", "for_", "while_", "do_", "try_", "with_"]
                        .iter()
                        .any(|prefix| name.starts_with(prefix))
                        && name.ends_with("_statement")
            })
        };
        let is_comment = |item: &Item| item.kind.is_comment(language);
        // The longest run of `inner` that one of `outer` wraps: (outer item,
        // inner run).
        let find = |outer_side: &SideTree,
                    outer: &[Item],
                    inner_side: &SideTree,
                    inner: &[Item],
                    // `like_statements` pairs, outer side first.
                    likes: &[(usize, usize)]| {
            let mut best: Option<(usize, Range<usize>)> = None;
            for (wrapper, item) in outer.iter().enumerate() {
                let Some(wrapper_lines) = lines(outer_side, item).filter(|_| is_block(item)) else {
                    continue;
                };
                // The wrapper's lines between its first and its last.
                let body = wrapper_lines
                    .get(1..wrapper_lines.len().saturating_sub(1))
                    .unwrap_or_default();
                let meaningful = |line: &&String| has_word(line);
                // The same line, or one edited: it shares most of the longer
                // one's words. Half is not enough: `return x;` and `x = y;`
                // share half.
                let alike = |one: &str, other: &str| {
                    let (one, other): (Vec<_>, Vec<_>) =
                        (words(one).collect(), words(other).collect());
                    shared_words(&one, &other) * 2 > one.len().max(other.len())
                };
                for start in 0..inner.len() {
                    // The same statement changed, not a block put around it.
                    let first_line = inner
                        .get(start)
                        .and_then(|item| lines(inner_side, item))
                        .and_then(|item_lines| item_lines.into_iter().next());
                    if first_line.as_ref() == wrapper_lines.first() {
                        continue;
                    }
                    // Each statement of the run keeps its opening line in the
                    // body, in order; at least half of the run's lines are kept.
                    let (mut cursor, mut kept, mut total, mut end) = (0, 0, 0, start);
                    while let Some(item_lines) =
                        inner.get(end).and_then(|item| lines(inner_side, item))
                    {
                        let (mut item_cursor, mut item_kept, mut item_total) = (cursor, 0, 0);
                        let mut opening_kept = false;
                        for line in item_lines.iter().filter(meaningful) {
                            item_total += 1;
                            if let Some(at) = body
                                .get(item_cursor..)
                                .and_then(|rest| rest.iter().position(|kept| alike(kept, line)))
                            {
                                item_cursor += at + 1;
                                item_kept += 1;
                                opening_kept |= item_total == 1;
                            }
                        }
                        // A statement put in a block keeps its opening line,
                        // edited or not; one whose inner lines alone recur
                        // in the block is another statement.
                        if !opening_kept {
                            break;
                        }
                        (cursor, kept, total, end) =
                            (item_cursor, kept + item_kept, total + item_total, end + 1);
                    }
                    // A block that is a statement outside the run edited
                    // is that statement, whatever words its lines share
                    // with the run.
                    let edits_another = likes.iter().any(|&(outer, statement)| {
                        outer == wrapper && !(start..end).contains(&statement)
                    });
                    // Nor is a statement of the run that another block is,
                    // edited: `if (!cart.currency) { … }` whose body changed,
                    // beside a new twin that took its old body line.
                    let run_edited_elsewhere = likes.iter().any(|&(outer, statement)| {
                        outer != wrapper && (start..end).contains(&statement)
                    });
                    if end > start
                        && !edits_another
                        && !run_edited_elsewhere
                        && kept * 2 >= total
                        && best.as_ref().is_none_or(|(_, run)| end - start > run.len())
                    {
                        best = Some((wrapper, start..end));
                    }
                }
            }
            best
        };
        // An added comment right above the wrapper, no blank line between.
        let with_comment = |side: &SideTree, items: &[Item], wrapper: usize| {
            let above = wrapper
                .checked_sub(1)
                .and_then(|index| items.get(index))
                .zip(items.get(wrapper))
                .filter(|(comment, wrapper)| {
                    is_comment(comment)
                        && side
                            .text_of(&(comment.core.end..wrapper.core.start))
                            .matches('\n')
                            .count()
                            <= 1
                });
            if above.is_some() {
                wrapper - 1..wrapper + 1
            } else {
                wrapper..wrapper + 1
            }
        };
        let new_likes: Vec<(usize, usize)> = likes.iter().map(|&(old, new)| (new, old)).collect();
        if let Some((wrapper, run)) = find(self.new, new, self.old, old, &new_likes) {
            return Some((run, with_comment(self.new, new, wrapper)));
        }
        find(self.old, old, self.new, new, &likes)
            .map(|(wrapper, run)| (with_comment(self.old, old, wrapper), run))
    }

    /// The one piece, and unit, of a wrap.
    fn wrap_piece(
        &mut self,
        owner: &str,
        old: &[Item],
        new: &[Item],
        units: &mut Vec<Unit>,
    ) -> Piece {
        let edit = self.edit(owner);
        let span = |items: &[Item]| {
            items
                .first()
                .zip(items.last())
                .map(|(first, last)| first.slot.start..last.slot.end)
        };
        units.push(Unit::statements(
            edit,
            old.iter().map(|item| item.core.clone()).collect(),
            new.iter().map(|item| item.core.clone()).collect(),
            old.iter()
                .chain(new)
                .filter_map(|item| match item.kind {
                    ItemKind::Statement(kind) => Some(kind),
                    ItemKind::Entity(_) => None,
                })
                .collect(),
        ));
        Piece::Statement {
            old: span(old),
            new: span(new),
            edit,
        }
    }

    /// Puts in `parts` the pieces of a region of items that differ:
    /// statements that are the same statement changed pair up, the ones
    /// between them by position.
    fn region_pieces(
        &mut self,
        owner: &str,
        (region_old, region_new): (&[Item], &[Item]),
        (old_keys, new_keys): (&[Key], &[Key]),
        parts: &mut Vec<Part>,
        units: &mut Vec<Unit>,
        is_root: bool,
    ) -> Result<()> {
        let mut likes = like_statements(old_keys, new_keys).into_iter().peekable();
        let (mut old_next, mut new_next) = (0, 0);
        loop {
            let (old_end, new_end) = likes
                .peek()
                .copied()
                .unwrap_or((region_old.len(), region_new.len()));
            let items = (
                region_old.get(old_next).filter(|_| old_next < old_end),
                region_new.get(new_next).filter(|_| new_next < new_end),
            );
            let (old_item, new_item) = match items {
                (None, None) => match likes.next() {
                    Some((old, new)) => (region_old.get(old), region_new.get(new)),
                    None => break,
                },
                items => items,
            };
            match (old_item, new_item) {
                (None, None) => break,
                (Some(item), _) if matches!(item.kind, ItemKind::Entity(_)) => {
                    for piece in self.entity_pieces(item, false)? {
                        push_piece(parts, piece);
                    }
                    old_next += 1;
                }
                (_, Some(item)) if matches!(item.kind, ItemKind::Entity(_)) => {
                    for piece in self.entity_pieces(item, true)? {
                        push_piece(parts, piece);
                    }
                    new_next += 1;
                }
                // Module rows take one range of lines per unit and side,
                // which the units of an opened statement could interleave.
                (Some(old), Some(new))
                    if !is_root
                        && !self.same(&old.slot, &new.slot)
                        && let Some(opened) = self.open_statement(owner, old, new, units)? =>
                {
                    parts.extend(opened);
                    old_next += 1;
                    new_next += 1;
                }
                _ => {
                    let edit = self.edit(owner);
                    // A statement that lines of its neighbours moved
                    // across is in the region but did not change: it
                    // stays whichever side the edit picks.
                    let unchanged = old_item
                        .zip(new_item)
                        .is_some_and(|(old, new)| self.same(&old.slot, &new.slot));
                    if !unchanged {
                        units.push(Unit::statements(
                            edit,
                            old_item.iter().map(|item| item.core.clone()).collect(),
                            new_item.iter().map(|item| item.core.clone()).collect(),
                            old_item
                                .iter()
                                .chain(&new_item)
                                .filter_map(|item| match item.kind {
                                    ItemKind::Statement(kind) => Some(kind),
                                    ItemKind::Entity(_) => None,
                                })
                                .collect(),
                        ));
                    }
                    push_piece(
                        parts,
                        Piece::Statement {
                            old: old_item.map(|item| item.slot.clone()),
                            new: new_item.map(|item| item.slot.clone()),
                            edit,
                        },
                    );
                    old_next += usize::from(old_item.is_some());
                    new_next += usize::from(new_item.is_some());
                }
            }
        }
        Ok(())
    }

    /// When `old` and `new`, one statement changed, differ only inside one
    /// of their blocks of statements, the parts of that block between the
    /// statement's head and tail, which stay as they are: the block's
    /// statements are units of their own. A block put in or taken away
    /// changes the head, so it stays one unit with what it holds. So does a
    /// statement that holds an entity, or one in a moved entity.
    fn open_statement(
        &mut self,
        owner: &str,
        old: &Item,
        new: &Item,
        units: &mut Vec<Unit>,
    ) -> Result<Option<Vec<Part>>> {
        let (old_side, new_side) = (self.old, self.new);
        let holds_entity = |side: &SideTree, item: &Item| {
            side.starting_within(&item.slot).into_iter().any(|entity| {
                side.staged_span(entity)
                    .is_some_and(|span| encloses(&item.slot, &span))
            })
        };
        if self.bases.is_some()
            || !matches!(
                (old.kind, new.kind),
                (ItemKind::Statement(_), ItemKind::Statement(_))
            )
            || holds_entity(old_side, old)
            || holds_entity(new_side, new)
        {
            return Ok(None);
        }
        let (old_text, new_text) = (old_side.text_of(&old.slot), new_side.text_of(&new.slot));
        let mut prefix = old_text
            .bytes()
            .zip(new_text.bytes())
            .take_while(|(one, other)| one == other)
            .count();
        while !old_text.is_char_boundary(prefix) {
            prefix -= 1;
        }
        let room = old_text.len().min(new_text.len()) - prefix;
        let mut suffix = old_text
            .bytes()
            .rev()
            .zip(new_text.bytes().rev())
            .take(room)
            .take_while(|(one, other)| one == other)
            .count();
        while !old_text.is_char_boundary(old_text.len() - suffix) {
            suffix -= 1;
        }
        let changed = |item: &Item| item.slot.start + prefix..item.slot.end - suffix;
        let new_blocks = new_side.blocks_holding(new, &changed(new));
        // The innermost block that holds the change on both sides, at the
        // same place in the statement.
        let blocks = old_side
            .blocks_holding(old, &changed(old))
            .into_iter()
            .find_map(|old_block| {
                let new_block = new_blocks.iter().find(|new_block| {
                    new_block.kind() == old_block.kind()
                        && new_block.start_byte() - new.slot.start
                            == old_block.start_byte() - old.slot.start
                        && new.slot.end - new_block.end_byte()
                            == old.slot.end - old_block.end_byte()
                })?;
                Some((old_block, *new_block))
            });
        // A block whose statements don't make items stays whole.
        let shape = |side: &SideTree, item: &Item, block| {
            let body = side.language.declaration_parts(block)?;
            side.shape_of(item.slot.clone(), body, Vec::new(), true, false)
                .ok()
        };
        let Some((old_shape, new_shape)) = blocks.and_then(|(old_block, new_block)| {
            shape(old_side, old, old_block).zip(shape(new_side, new, new_block))
        }) else {
            return Ok(None);
        };
        let unchanged = |old_range: &Range<usize>, new_range: &Range<usize>| {
            old_side.text_of(old_range) == new_side.text_of(new_range)
        };
        // A row is one unit's, so statements that share a line keep the
        // statement whole.
        let own_lines = |side: &SideTree, shape: &Shape| {
            shape
                .items
                .iter()
                .all(|item| side.text_of(&item.slot).ends_with('\n'))
        };
        // Rows that git shows changed belong to a unit: a head or tail line
        // that git doesn't pair with its own keeps the statement whole.
        if !own_lines(old_side, &old_shape)
            || !own_lines(new_side, &new_shape)
            || !unchanged(&old_shape.head, &new_shape.head)
            || !unchanged(&old_shape.tail, &new_shape.tail)
            || !self.git_pairs(&old_shape.head, &new_shape.head)
            || !self.git_pairs(&old_shape.tail, &new_shape.tail)
        {
            return Ok(None);
        }
        let checkpoint = self.built_so_far(units);
        let mut inner = self.align(
            owner,
            &old_shape.items,
            &new_shape.items,
            units,
            false,
            None,
        )?;
        self.tie_block_ends(&mut inner, units, &old_shape.items, &new_shape.items);
        if !self.rows_follow(&inner, &old.slot, &new.slot) {
            self.roll_back(checkpoint, units);
            return Ok(None);
        }
        let mut parts = vec![Part::Statement {
            old: old_shape.head,
            new: new_shape.head,
            edit: None,
        }];
        parts.extend(inner);
        parts.push(Part::Statement {
            old: old_shape.tail,
            new: new_shape.tail,
            edit: None,
        });
        Ok(Some(parts))
    }

    /// The edit of an unchanged item whose whitespace changed when no
    /// neighbouring change explains it.
    fn own_edit(&mut self, own: Own, owner: &str, units: &mut Vec<Unit>, is_root: bool) -> EditId {
        match own {
            Own::Statement { old, new, kind } => {
                let edit = self.edit(owner);
                units.push(Unit::statements(edit, vec![old], vec![new], vec![kind]));
                edit
            }
            Own::Entity { pair, lead, trail } => {
                let (old_lead, new_lead) = &lead;
                let new_indentation = indentation(self.new.text().get(new_lead.clone()));
                // The layout of a key or heading, or a new indentation, is the
                // entity's own change, not the file's.
                if self.old.language.is_data()
                    || indentation(self.old.text().get(old_lead.clone())) != new_indentation
                {
                    let edit = self.placement(pair);
                    self.leads.insert(pair, edit);
                    return edit;
                }
                // A member that kept its indentation while its container
                // moved to a new one changed its place in the container: the
                // move takes that with it.
                match self
                    .relocation
                    .filter(|_| indentation(Some(&self.rebased_old(old_lead))) != new_indentation)
                {
                    Some(relocation) => relocation,
                    None => self.orphan_whitespace(Some(lead), trail, units, is_root),
                }
            }
        }
    }

    fn entity_pieces(&mut self, item: &Item, is_new: bool) -> Result<Vec<Piece>> {
        let ItemKind::Entity(index) = item.kind else {
            bail!("not an entity");
        };
        if let Some(pair) = self.pair_of(is_new, index) {
            return Ok(vec![self.placed_piece(item, pair, is_new)]);
        }
        let id = self
            .side(is_new)
            .entities()
            .get(index)
            .context("entity")?
            .id
            .clone();
        let edit = self.edit(&id);
        let members = self.moved_members(index, is_new)?;
        // The members that moved out of (or into) an entity found on one side
        // only go where their own move puts them; the entity keeps the rest.
        let mut pieces = Vec::new();
        let mut text_from = item.slot.start;
        let own_text = |pieces: &mut Vec<Piece>, range: Range<usize>| {
            if !range.is_empty() {
                pieces.push(Piece::Statement {
                    old: (!is_new).then(|| range.clone()),
                    new: is_new.then_some(range),
                    edit,
                });
            }
        };
        for (member, pair) in members {
            own_text(&mut pieces, text_from..member.slot.start);
            text_from = member.slot.end;
            let piece = self.placed_piece(&member, pair, is_new);
            // One that the entity was only put around, or taken away from
            // around, did not move: it goes where the entity's change puts it.
            if self.rewrapped.contains(&pair) {
                self.requires.push((edit, piece.edit()));
                self.requires.push((piece.edit(), edit));
                if let Some(owner) = self.owners.get_mut(piece.edit()) {
                    owner.clone_from(&id);
                }
                pieces.push(piece);
                continue;
            }
            // Without a member on its first or last line, that line of the
            // entity is on neither side (`class Tax { }`).
            if self.side(is_new).shares_end_line(item, &member) {
                self.requires
                    .extend([(edit, piece.edit()), (piece.edit(), edit)]);
                pieces.push(piece);
                continue;
            }
            // A member left without the entity that encloses it is code out
            // of place (a method outside its class): the entity is deleted
            // only after the member left, the member placed in it only once
            // it is added.
            self.requires.push(if is_new {
                (piece.edit(), edit)
            } else {
                (edit, piece.edit())
            });
            pieces.push(piece);
        }
        own_text(&mut pieces, text_from..item.slot.end);
        Ok(pieces)
    }

    /// An entity of a pair, which a move takes out of or puts into place.
    fn placed_piece(&mut self, item: &Item, pair: usize, is_new: bool) -> Piece {
        Piece::Entity {
            text: item.slot.start..item.core.start,
            trail: item.core.end..item.slot.end,
            child: Some(pair + 1),
            edit: self.placement(pair),
            is_new,
        }
    }

    /// The members of an entity found on one side only that have a pair
    /// elsewhere, in order, looking into members that are on one side too.
    /// A loop with a stack of its own, not recursion: entities can nest
    /// deeper than a thread's stack holds frames.
    fn moved_members(&self, index: usize, is_new: bool) -> Result<Vec<(Item, usize)>> {
        let items_of = |index| -> Result<Option<_>> {
            let shape = self.side(is_new).shape(Some(index), false)?;
            Ok(shape.map(|shape| shape.items.into_iter()))
        };
        let mut members = Vec::new();
        let mut open: Vec<_> = items_of(index)?.into_iter().collect();
        while let Some(items) = open.last_mut() {
            let Some(item) = items.next() else {
                open.pop();
                continue;
            };
            let ItemKind::Entity(child) = item.kind else {
                continue;
            };
            match self.pair_of(is_new, child) {
                Some(pair) => members.push((item, pair)),
                None => open.extend(items_of(child)?),
            }
        }
        Ok(members)
    }

    /// A whitespace change around an entity that nothing else explains
    /// belongs to the module entity, as a unit of its own: the blank lines of
    /// its `lead` that changed, and the entity's last line when the end of
    /// it (`trail`: a carriage return, trailing spaces) changed.
    fn orphan_whitespace(
        &mut self,
        lead: Option<OldAndNew>,
        trail: Option<OldAndNew>,
        units: &mut Vec<Unit>,
        is_root: bool,
    ) -> EditId {
        let module = self.module.clone();
        let edit = self.edit(&module);
        let lead = lead.filter(|(old, new)| !self.same(old, new));
        let line_end = |side: &SideTree, trail: &Range<usize>| {
            side.text_of(trail).split('\n').next().map(str::to_owned)
        };
        let trail = trail.filter(|(old, new)| line_end(self.old, old) != line_end(self.new, new));
        let lines = |side: &SideTree, is_new: bool| -> Vec<_> {
            let pick = |(old, new): &OldAndNew| if is_new { new.clone() } else { old.clone() };
            let lead = lead.as_ref().and_then(|lead| side.blank_lines(&pick(lead)));
            lead.into_iter().chain(trail.as_ref().map(pick)).collect()
        };
        let unit = Unit::statements(
            edit,
            lines(self.old, false),
            lines(self.new, true),
            Vec::new(),
        );
        if is_root {
            units.push(unit);
        } else {
            self.nested_orphans.push(unit);
        }
        edit
    }
}

/// The alignment of two sides' items. Entities that pairing keeps in place
/// anchor it, so a statement that moved past one is the statement's change,
/// as pairing sees it, not the entity's; statements align between anchors.
fn anchored_alignment<'a>(
    old_keys: &[Key<'a>],
    new_keys: &[Key<'a>],
) -> Vec<(DiffTag, Range<usize>, Range<usize>)> {
    let pairs = |keys: &[Key]| -> Vec<usize> {
        (0..keys.len())
            .filter(|&index| matches!(keys.get(index), Some(Key::Pair(_))))
            .collect()
    };
    let (old_pairs, new_pairs) = (pairs(old_keys), pairs(new_keys));
    let keys_of = |indices: &[usize], keys: &[Key<'a>]| -> Vec<Key<'a>> {
        indices
            .iter()
            .filter_map(|&index| keys.get(index).copied())
            .collect()
    };
    let (old_pair_keys, new_pair_keys) =
        (keys_of(&old_pairs, old_keys), keys_of(&new_pairs, new_keys));
    let mut anchors: Vec<(usize, usize)> = Vec::new();
    for operation in capture_diff_slices(Algorithm::Patience, &old_pair_keys, &new_pair_keys) {
        let (tag, old_range, new_range) = operation.as_tag_tuple();
        if tag == DiffTag::Equal {
            anchors.extend(
                old_range
                    .zip(new_range)
                    .filter_map(|(old, new)| Some((*old_pairs.get(old)?, *new_pairs.get(new)?))),
            );
        }
    }
    let mut alignment = Vec::new();
    let (mut old_from, mut new_from) = (0, 0);
    for anchor in anchors.into_iter().map(Some).chain([None]) {
        let (old_end, new_end) = anchor.unwrap_or((old_keys.len(), new_keys.len()));
        let (Some(old_segment), Some(new_segment)) = (
            old_keys.get(old_from..old_end),
            new_keys.get(new_from..new_end),
        ) else {
            break;
        };
        for (tag, old_range, new_range) in line_alignment(old_segment, new_segment) {
            alignment.push((
                tag,
                old_range.start + old_from..old_range.end + old_from,
                new_range.start + new_from..new_range.end + new_from,
            ));
        }
        if let Some((old, new)) = anchor {
            alignment.push((DiffTag::Equal, old..old + 1, new..new + 1));
            (old_from, new_from) = (old + 1, new + 1);
        }
    }
    alignment
}

/// The alignment of two sides' items by their lines, as git aligns them, so a
/// long statement that stays outweighs a short one that moves past it.
fn line_alignment<'a>(
    old_keys: &[Key<'a>],
    new_keys: &[Key<'a>],
) -> Vec<(DiffTag, Range<usize>, Range<usize>)> {
    let ((old_lines, old_items), (new_lines, new_items)) =
        (item_lines(old_keys), item_lines(new_keys));
    let mut matches = Vec::new();
    for operation in capture_diff_slices(Algorithm::Patience, &old_lines, &new_lines) {
        let (tag, old_range, new_range) = operation.as_tag_tuple();
        if tag != DiffTag::Equal {
            continue;
        }
        for (old, new) in old_range.clone().zip(new_range) {
            // An item is equal only when all of its lines are.
            if let (Some(&(old_item, 0)), Some(&(new_item, 0))) =
                (old_items.get(old), new_items.get(new))
                && let (Some(old_key), Some(new_key)) =
                    (old_keys.get(old_item), new_keys.get(new_item))
                && old_key == new_key
                && old + line_count(old_key) <= old_range.end
            {
                matches.push((old_item, new_item));
            }
        }
    }
    // A statement that stays as it is while some of its lines align with
    // another one's is still equal.
    let mut all_matches = Vec::new();
    let (mut old_from, mut new_from) = (0, 0);
    for matched in matches.into_iter().map(Some).chain([None]) {
        let (old_end, new_end) = matched.unwrap_or((old_keys.len(), new_keys.len()));
        if let (Some(old_gap), Some(new_gap)) = (
            old_keys.get(old_from..old_end),
            new_keys.get(new_from..new_end),
        ) {
            all_matches.extend(
                like_statements(old_gap, new_gap)
                    .into_iter()
                    .filter(|&(old, new)| old_gap.get(old) == new_gap.get(new))
                    .map(|(old, new)| (old + old_from, new + new_from)),
            );
        }
        if let Some((old, new)) = matched {
            all_matches.push((old, new));
            (old_from, new_from) = (old + 1, new + 1);
        }
    }
    let mut alignment = Vec::new();
    let (mut old_from, mut new_from) = (0, 0);
    for matched in all_matches.into_iter().map(Some).chain([None]) {
        let (old_end, new_end) = matched.unwrap_or((old_keys.len(), new_keys.len()));
        let tag = match (old_from < old_end, new_from < new_end) {
            (true, true) => Some(DiffTag::Replace),
            (true, false) => Some(DiffTag::Delete),
            (false, true) => Some(DiffTag::Insert),
            (false, false) => None,
        };
        if let Some(tag) = tag {
            alignment.push((tag, old_from..old_end, new_from..new_end));
        }
        if let Some((old, new)) = matched {
            alignment.push((DiffTag::Equal, old..old + 1, new..new + 1));
            (old_from, new_from) = (old + 1, new + 1);
        }
    }
    alignment
}

/// `alignment` with each run of added or removed items slid, over equal items
/// next to it, to where it opens and closes whole blocks: of two `<div>` in a
/// row the one that was added. `nesting` is 1 for an item that opens a block,
/// -1 for one that closes it.
fn whole_blocks(
    alignment: Vec<(DiffTag, Range<usize>, Range<usize>)>,
    old: (&[Key], &[isize]),
    new: (&[Key], &[isize]),
) -> Vec<(DiffTag, Range<usize>, Range<usize>)> {
    let is_whole = |nesting: &[isize], run: &Range<usize>| {
        let depths: Vec<isize> = nesting
            .get(run.clone())
            .unwrap_or_default()
            .iter()
            .scan(0, |depth, step| {
                *depth += step;
                Some(*depth)
            })
            .collect();
        depths.iter().all(|depth| *depth >= 0) && depths.last().is_none_or(|depth| *depth == 0)
    };
    let mut slid: Vec<(DiffTag, Range<usize>, Range<usize>)> = Vec::new();
    for (tag, old_range, new_range) in alignment {
        let (keys, nesting, run) = match tag {
            DiffTag::Insert => (new.0, new.1, &new_range),
            DiffTag::Delete => (old.0, old.1, &old_range),
            DiffTag::Equal => {
                slid.extend(
                    old_range
                        .zip(new_range)
                        .map(|(old, new)| (DiffTag::Equal, old..old + 1, new..new + 1)),
                );
                continue;
            }
            DiffTag::Replace => {
                slid.push((tag, old_range, new_range));
                continue;
            }
        };
        let equal_before = slid
            .iter()
            .rev()
            .take_while(|(tag, ..)| *tag == DiffTag::Equal)
            .count();
        let by = (0..=equal_before)
            .take_while(|&by| by == 0 || keys.get(run.start - by) == keys.get(run.end - by))
            .find(|by| is_whole(nesting, &(run.start - by..run.end - by)))
            .unwrap_or(0);
        slid.truncate(slid.len() - by);
        slid.push((
            tag,
            old_range.start - by..old_range.end - by,
            new_range.start - by..new_range.end - by,
        ));
        slid.extend((0..by).rev().map(|back| {
            let (old, new) = (old_range.end - back, new_range.end - back);
            (DiffTag::Equal, old - 1..old, new - 1..new)
        }));
    }
    slid
}

fn line_count(key: &Key) -> usize {
    match key {
        Key::Statement(text) => text.lines().count().max(1),
        _ => 1,
    }
}

/// Each item's lines, keyed by their own text so that the lines a changed
/// statement keeps still align, with the item and line each one is of.
fn item_lines<'a>(keys: &[Key<'a>]) -> (Vec<Key<'a>>, Vec<(usize, usize)>) {
    keys.iter()
        .enumerate()
        .flat_map(|(item, &key)| {
            let lines: Vec<Key<'a>> = match key {
                Key::Statement(text) if text.contains('\n') => {
                    text.lines().map(Key::Statement).collect()
                }
                key => vec![key],
            };
            lines
                .into_iter()
                .enumerate()
                .map(move |(line, line_key)| (line_key, (item, line)))
        })
        .unzip()
}

/// The words of some text: its runs of letters and digits.
fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
}

/// Whether a line says something, unlike a lone `{` or `)`.
fn has_word(text: &str) -> bool {
    words(text).next().is_some()
}

/// How many words two lists have in common, each word counted as often as
/// both have it.
fn shared_words(one: &[&str], other: &[&str]) -> usize {
    let mut unmatched: FastMap<&str, usize> = FastMap::default();
    for word in other {
        *unmatched.entry(word).or_default() += 1;
    }
    one.iter()
        .filter(|word| {
            unmatched
                .get_mut(**word)
                .and_then(|count| count.checked_sub(1).map(|left| *count = left))
                .is_some()
        })
        .count()
}

/// How alike two edited one-line statements are, by the words they share,
/// below 1 so that it never outranks a line two statements share: lines
/// keep their own tokens, so `log(x)` that became `log(x, y)` while
/// `connect(a)` moved past it is still `log`.
fn like_lines(old: &Key, new: &Key) -> Option<f64> {
    let (Key::Statement(old), Key::Statement(new)) = (old, new) else {
        return None;
    };
    let (old_words, new_words): (Vec<&str>, Vec<&str>) =
        (words(old).collect(), words(new).collect());
    let shared = shared_words(&old_words, &new_words);
    let most = old_words.len().max(new_words.len());
    (shared > 0).then(|| shared as f64 / (most + 1) as f64)
}

/// Which statements of a region are the same statement changed, in order: the
/// ones that keep more than half of their lines, or their opening line and
/// another line that says something. A statement whose inner lines went to
/// another (an argument extracted into a variable) is still the statement
/// that opens the same way, which outranks the one that took the lines. A
/// `try {` that keeps nothing else is another block, which may wrap the
/// statements around it.
fn like_statements<'t>(old_keys: &[Key<'t>], new_keys: &[Key<'t>]) -> Vec<(usize, usize)> {
    let ((old_lines, old_items), (new_lines, new_items)) =
        (item_lines(old_keys), item_lines(new_keys));
    // Per pair: (lines shared, of which past the opening and with a word).
    let mut shared: FastMap<(usize, usize), (usize, usize)> = FastMap::default();
    for operation in capture_diff_slices(Algorithm::Patience, &old_lines, &new_lines) {
        let (tag, old_range, new_range) = operation.as_tag_tuple();
        if tag != DiffTag::Equal {
            continue;
        }
        for (old, new) in old_range.zip(new_range) {
            if let (Some(&(old_item, old_line)), Some(&(new_item, new_line))) =
                (old_items.get(old), new_items.get(new))
            {
                let (all, inner) = shared.entry((old_item, new_item)).or_default();
                *all += 1;
                if old_line > 0
                    && new_line > 0
                    && matches!(old_lines.get(old), Some(Key::Statement(text)) if has_word(text))
                {
                    *inner += 1;
                }
            }
        }
    }
    let shape = |key: &Key<'t>| match *key {
        Key::Statement(text) => {
            let opening = text
                .lines()
                .next()
                .filter(|line| text.contains('\n') && has_word(line));
            Some((line_count(key), opening))
        }
        _ => None,
    };
    let old_shapes: Vec<_> = old_keys.iter().map(shape).collect();
    let new_shapes: Vec<_> = new_keys.iter().map(shape).collect();
    let inner_lines = |key: &Key<'t>| -> Vec<&'t str> {
        match *key {
            Key::Statement(text) => text.lines().skip(1).filter(|line| has_word(line)).collect(),
            _ => Vec::new(),
        }
    };
    let old_inner: Vec<_> = old_keys.iter().map(inner_lines).collect();
    let new_inner: Vec<_> = new_keys.iter().map(inner_lines).collect();
    let inner_words = |lines: &Vec<&'t str>| -> Vec<&'t str> {
        lines.iter().flat_map(|line| words(line)).collect()
    };
    let old_inner_words: Vec<_> = old_inner.iter().map(inner_words).collect();
    let new_inner_words: Vec<_> = new_inner.iter().map(inner_words).collect();
    // More than any pair can share, so that opening alike outranks sharing
    // lines, and statements that open alike rank by the lines they share.
    let opening_bonus = old_lines.len() + new_lines.len();
    let score = |old: usize, new: usize| {
        let (Some(&Some((old_count, old_opening))), Some(&Some((new_count, new_opening)))) =
            (old_shapes.get(old), new_shapes.get(new))
        else {
            return None;
        };
        let (shared, inner) = shared.get(&(old, new)).copied().unwrap_or_default();
        if old_opening.is_some() && old_opening == new_opening {
            if inner > 0 {
                return Some((2 * opening_bonus + shared) as f64);
            }
            // The lines that went to another statement can outweigh, and so
            // hide, the ones it kept in the region's alignment (an extracted
            // last argument). Kept lines found apart from it rank below the
            // ones it aligns, so a twin that opens alike does not take them.
            let kept = shared_words(
                old_inner.get(old).map_or(&[][..], Vec::as_slice),
                new_inner.get(new).map_or(&[][..], Vec::as_slice),
            );
            if kept > 0 {
                return Some((opening_bonus + kept) as f64);
            }
            // Its inner lines all edited (`cmd = "python3"` became `cmd =
            // "python3.10"`), it still outranks a twin that took one of them
            // whole, when they keep most of their words. Below any kept line.
            let (old_words, new_words) = (
                old_inner_words.get(old).map_or(&[][..], Vec::as_slice),
                new_inner_words.get(new).map_or(&[][..], Vec::as_slice),
            );
            let kept_words = shared_words(old_words, new_words);
            let most = old_words.len().max(new_words.len());
            if 2 * kept_words > most {
                return Some(opening_bonus as f64 + kept_words as f64 / (most + 1) as f64);
            }
        }
        if old_count == 1 && new_count == 1 {
            return like_lines(old_keys.get(old)?, new_keys.get(new)?);
        }
        (4 * shared > old_count + new_count).then_some(shared as f64)
    };
    like_pairs(old_keys.len(), new_keys.len(), score)
}

/// Where an identifier of a unit may be found, for a dependency check.
struct Use<'a, 'p> {
    container: usize,
    unit: usize,
    names: &'a Names<'p>,
}

struct Dependency<'p> {
    name: &'p str,
    /// The unit of `Use::container` taken to declare `name`.
    declaring: usize,
    container: usize,
    user: usize,
}

/// The identifiers of every container's units, and of its whole spans.
pub(crate) struct ContainerNames<'p> {
    old_whole: Names<'p>,
    new_whole: Names<'p>,
    old_units: Vec<Names<'p>>,
    new_units: Vec<Names<'p>>,
}

fn uses<'a, 'p>(units: &'a [Names<'p>], container: usize) -> Vec<Use<'a, 'p>> {
    units
        .iter()
        .enumerate()
        .map(|(unit, names)| Use {
            container,
            unit,
            names,
        })
        .collect()
}

/// The names that `declarers` (units of `container`) hold and `elsewhere`
/// lacks, each with the unit where it first occurs, which is taken to declare
/// it, and every other unit of `users` that holds it.
fn dependencies<'p>(
    container: usize,
    declarers: &[Names<'p>],
    elsewhere: &Names,
    users: &[Use],
) -> Vec<Dependency<'p>> {
    let mut names: Vec<&str> = declarers.iter().flat_map(FastMap::keys).copied().collect();
    names.sort_unstable();
    names.dedup();
    let mut found = Vec::new();
    for name in names {
        if elsewhere.contains_key(name) {
            continue;
        }
        let Some((_, declaring)) = declarers
            .iter()
            .enumerate()
            .filter_map(|(index, names)| Some((*names.get(name)?, index)))
            .min()
        else {
            continue;
        };
        for user in users {
            if user.names.contains_key(name)
                && (user.container, user.unit) != (container, declaring)
            {
                found.push(Dependency {
                    name,
                    declaring,
                    container: user.container,
                    user: user.unit,
                });
            }
        }
    }
    found
}

impl StagePlan {
    /// `Err` when the file cannot be staged entity by entity; the message is
    /// the reason. `module` is the id of the module entity, and `refused` the
    /// entities that syntax errors keep from being staged, with the reason.
    pub(crate) fn new(
        language: Language,
        module: String,
        old: Option<Parsed>,
        new: Option<Parsed>,
        pairs: &[Pair],
        refused: FastMap<String, String>,
    ) -> Result<Self> {
        let (mut old, mut new) = (SideTree::new(language, old), SideTree::new(language, new));
        let mut builder = Builder {
            old: &old,
            new: &new,
            pair_of_old: pairs
                .iter()
                .enumerate()
                .map(|(index, pair)| (pair.old, index))
                .collect(),
            pair_of_new: pairs
                .iter()
                .enumerate()
                .map(|(index, pair)| (pair.new, index))
                .collect(),
            moved: pairs
                .iter()
                .enumerate()
                .filter(|(_, pair)| pair.moved)
                .map(|(index, _)| index)
                .collect(),
            rewrapped: pairs
                .iter()
                .enumerate()
                .filter(|(_, pair)| !pair.moved && pair.rewrapped == Some((pair.old, pair.new)))
                .map(|(index, _)| index)
                .collect(),
            pair_ids: pairs
                .iter()
                .map(|pair| {
                    new.entities()
                        .get(pair.new)
                        .map_or_default(|entity| entity.id.clone())
                })
                .collect(),
            owners: Vec::new(),
            placements: FastMap::default(),
            leads: FastMap::default(),
            module: module.clone(),
            nested_orphans: Vec::new(),
            bases: None,
            relocation: None,
            requires: Vec::new(),
            git_lines: OnceCell::new(),
        };
        let mut embedded = Vec::new();
        let mut containers = vec![builder.container(
            &module,
            take_embedded(shapes(&old, &new, None, None)?, 0, &mut embedded),
            (0..old.text().len(), 0..new.text().len()),
            true,
            None,
            None,
        )?];
        let mut container_of = FastMap::from_iter([(module, 0)]);
        let mut nested_in_whole: Vec<(usize, String)> = Vec::new();
        let mut stages_with: FastMap<String, String> = FastMap::default();
        for (index, pair) in pairs.iter().enumerate() {
            let (Some(old_entity), Some(new_entity)) =
                (old.entities().get(pair.old), new.entities().get(pair.new))
            else {
                continue;
            };
            // A member that sits in another container on the other side (one
            // on one side only, or another pair) moves, whatever pairing
            // says; separators and keywords can change with it.
            let crosses = |pair: &Pair| {
                let parent_pair =
                    |side: &SideTree, pairs: &FastMap<usize, usize>, entity: usize| {
                        side.entities()
                            .get(entity)
                            .and_then(|entity| entity.parent)
                            .map(|parent| pairs.get(&parent).copied())
                    };
                match (
                    parent_pair(&old, &builder.pair_of_old, pair.old),
                    parent_pair(&new, &builder.pair_of_new, pair.new),
                ) {
                    (Some(Some(old_parent)), Some(Some(new_parent))) => old_parent != new_parent,
                    (None, None) => false,
                    _ => true,
                }
            };
            let moved =
                std::iter::successors(Some(pair.new), |&entity| new.entities().get(entity)?.parent)
                    .filter_map(|entity| pairs.get(*builder.pair_of_new.get(&entity)?))
                    .find(|ancestor| ancestor.moved || crosses(ancestor));
            let (old_span, new_span) = (
                old.staged_span(pair.old).context("unknown entity")?,
                new.staged_span(pair.new).context("unknown entity")?,
            );
            let bases = moved.and_then(|moved| {
                let moved_bases = Bases::of(
                    &old,
                    &new,
                    old.staged_span(moved.old)?.start,
                    new.staged_span(moved.new)?.start,
                )?;
                // A member that did not follow its container to the new
                // indentation keeps its own, even an unchanged one.
                let own = Bases::at(&old, &new, old_span.start, new_span.start).filter(|own| {
                    own.old
                        .strip_prefix(moved_bases.old.as_str())
                        .is_none_or(|rest| format!("{}{rest}", moved_bases.new) != own.new)
                });
                Some(own.unwrap_or(moved_bases))
            });
            let relocation =
                (crosses(pair) || pair.moved && bases.is_some()).then(|| builder.placement(index));
            containers.push(builder.container(
                &new_entity.id,
                take_embedded(
                    shapes(&old, &new, Some(pair.old), Some(pair.new))?,
                    index + 1,
                    &mut embedded,
                ),
                (old_span, new_span),
                false,
                bases,
                relocation,
            )?);
            // The layout in front of the entity, or a move of an entity that
            // also changed, is a unit of its own, so that its units add up to
            // the entity; a move alone is staged as the whole entity.
            let (old_start, new_start) = (old_entity.span.start_byte, new_entity.span.start_byte);
            let lead = builder.leads.get(&index).copied();
            let moves = builder
                .placements
                .get(&index)
                .copied()
                .filter(|&edit| lead != Some(edit) && !builder.rewrapped.contains(&index))
                .filter(|_| containers.last().is_some_and(|last| !last.units.is_empty()));
            // A new indentation of the line the entity's own header changes
            // is part of that change: one line is one unit.
            let header_on_first_line = containers.last().and_then(|container| {
                container
                    .units
                    .iter()
                    .find(|unit| {
                        unit.kind == UnitKind::Header
                            && (unit.old.iter().any(|range| range.contains(&old_start))
                                || unit.new.iter().any(|range| range.contains(&new_start)))
                    })
                    .map(|unit| unit.edit)
            });
            let lead = match lead.zip(header_on_first_line) {
                Some((edit, header)) => {
                    builder.requires.push((edit, header));
                    builder.requires.push((header, edit));
                    None
                }
                None => lead,
            };
            if let Some(container) = containers.last_mut() {
                for (edit, moves) in [(moves, true), (lead, false)] {
                    if let Some(edit) = edit {
                        container.units.insert(
                            0,
                            Unit {
                                moves,
                                ..Unit::header(edit, old_start..old_start, new_start..new_start)
                            },
                        );
                    }
                }
            }
            // An entity changed whole holds its members' text on both sides:
            // a member that moved out of or into it goes with it.
            if let Some(whole) = containers
                .last()
                .filter(|container| container.parts.is_empty())
                .and_then(|container| container.header)
            {
                let (old_span, new_span) = (old.staged_span(pair.old), new.staged_span(pair.new));
                let within = |side: &SideTree, entity: usize, span: &Option<Range<usize>>| {
                    side.staged_span(entity)
                        .zip(span.as_ref())
                        .is_some_and(|(inner, outer)| {
                            outer.start <= inner.start && inner.end <= outer.end
                        })
                };
                let mut others: Vec<usize> = [
                    (&old, &old_span, &builder.pair_of_old),
                    (&new, &new_span, &builder.pair_of_new),
                ]
                .into_iter()
                .flat_map(|(side, span, pair_of)| {
                    span.as_ref()
                        .map_or_default(|span| side.starting_within(span))
                        .into_iter()
                        .filter_map(|member| pair_of.get(&member).copied())
                })
                .collect();
                others.sort_unstable();
                others.dedup();
                for (other, member) in others
                    .into_iter()
                    .filter_map(|other| Some((other, pairs.get(other)?)))
                {
                    #[cfg(test)]
                    crate::work::did(crate::work::Work::WholeMember);
                    let inside = (
                        within(&old, member.old, &old_span),
                        within(&new, member.new, &new_span),
                    );
                    if other == index || inside == (false, false) {
                        continue;
                    }
                    if inside == (true, true) {
                        // A member of an entity it cannot be split out of
                        // has no units; staging it stages that entity.
                        nested_in_whole.push((other, new_entity.id.clone()));
                    } else {
                        let placement = builder.placement(other);
                        builder.requires.push((whole, placement));
                        builder.requires.push((placement, whole));
                    }
                }
                // A member on one side only (the only key of a mapping that
                // became empty) is text of the entity too.
                for (side, span, pair_of) in [
                    (&old, &old_span, &builder.pair_of_old),
                    (&new, &new_span, &builder.pair_of_new),
                ] {
                    let members = span
                        .as_ref()
                        .map_or_default(|span| side.starting_within(span));
                    for (member, entity) in members
                        .into_iter()
                        .filter_map(|member| Some((member, side.entities().get(member)?)))
                    {
                        #[cfg(test)]
                        crate::work::did(crate::work::Work::WholeMember);
                        if !pair_of.contains_key(&member)
                            && entity.id != new_entity.id
                            && within(side, member, span)
                        {
                            stages_with.insert(entity.id.clone(), new_entity.id.clone());
                        }
                    }
                }
            }
            container_of.insert(new_entity.id.clone(), index + 1);
        }
        for (member, whole) in nested_in_whole {
            if let Some(container) = containers.get_mut(member + 1) {
                container.units.clear();
                stages_with.insert(container.owner.clone(), whole);
            }
        }
        // A declaration that sits in one statement on the old side and in
        // another on the new side makes them one change.
        let mut holding: BTreeMap<(usize, String), (Vec<EditId>, Option<usize>)> = BTreeMap::new();
        for embedded in &embedded {
            let side = builder.side(embedded.is_new);
            let (Some(enclosing), Some(span), Some(id)) = (
                containers.get(embedded.container),
                side.staged_span(embedded.entity),
                staging_id(&builder, embedded.is_new, embedded.entity),
            ) else {
                continue;
            };
            let held = holding.entry((embedded.container, id)).or_default();
            held.0
                .extend(enclosing.statement_edits(embedded.is_new, &span));
            held.1 = builder.pair_of(embedded.is_new, embedded.entity);
        }
        // Each edit merged away, with the edit it became.
        let mut became: FastMap<EditId, EditId> = FastMap::default();
        let mut moved_across = Vec::new();
        for ((container, _), (edits, pair)) in holding {
            let current = |edit: EditId| {
                std::iter::successors(Some(edit), |edit| became.get(edit).copied())
                    .last()
                    .unwrap_or(edit)
            };
            let edits: FastSet<EditId> = edits.into_iter().map(current).collect();
            let Some(&into) = edits.iter().min() else {
                continue;
            };
            let merged: FastSet<EditId> = edits.into_iter().filter(|&edit| edit != into).collect();
            if merged.is_empty() {
                continue;
            }
            if let Some(container) = containers.get_mut(container) {
                builder.merge_edits(&mut container.parts, &mut container.units, &merged, into);
            }
            became.extend(merged.into_iter().map(|edit| (edit, into)));
            moved_across.extend(
                pair.and_then(|pair| pairs.get(pair))
                    .map(|pair| (pair.old, pair.new)),
            );
        }
        // A declaration inside a statement is staged with the statement: its
        // edits are tied to the statement's, and it has no units.
        let mut edits_of: FastMap<&str, Vec<EditId>> = FastMap::default();
        for (edit, owner) in builder.owners.iter().enumerate() {
            edits_of.entry(owner).or_default().push(edit);
        }
        let mut stages_edits: FastMap<String, FastSet<EditId>> = FastMap::default();
        let mut inside_statement = FastSet::default();
        let mut requires = Vec::new();
        let mut top_level_edits: FastSet<EditId> = FastSet::default();
        let mut top_level_spans = Vec::new();
        for Embedded {
            is_new,
            entity,
            container,
        } in embedded
        {
            let side = builder.side(is_new);
            let (Some(enclosing), Some(span)) =
                (containers.get(container), side.staged_span(entity))
            else {
                continue;
            };
            let statement_edits = enclosing.statement_edits(is_new, &span);
            // The module gathers unrelated statements, so a top-level
            // declaration (a spec of a `var ( ... )` group) stages only the
            // statement it is in.
            let top_level = container == 0;
            let owner = enclosing.owner.clone();
            if top_level {
                top_level_edits.extend(&statement_edits);
                top_level_spans.push((is_new, span));
            }
            for member in side.with_descendants(entity) {
                let Some(id) = staging_id(&builder, is_new, member) else {
                    continue;
                };
                for &edit in edits_of.get(id.as_str()).into_iter().flatten() {
                    for &statement in &statement_edits {
                        requires.extend([(edit, statement), (statement, edit)]);
                    }
                }
                if let Some(container) = container_of
                    .get(&id)
                    .and_then(|&index| containers.get_mut(index))
                {
                    container.units.clear();
                }
                if top_level {
                    stages_edits
                        .entry(id.clone())
                        .or_default()
                        .extend(&statement_edits);
                } else {
                    stages_with.insert(id.clone(), owner.clone());
                }
                inside_statement.insert(id);
            }
        }
        builder.requires.append(&mut requires);
        // A statement whose only change is the declarations in it shows as
        // those declarations, not as the module.
        let own_text = |is_new: bool, range: Option<&Range<usize>>| {
            let side = builder.side(is_new);
            let held: Vec<Range<usize>> = top_level_spans
                .iter()
                .filter(|(span_is_new, _)| *span_is_new == is_new)
                .map(|(_, span)| span.clone())
                .collect();
            range.map(|range| side.text_without(range, &held))
        };
        let carriers = containers
            .first()
            .into_iter()
            .flat_map(Container::statement_pieces)
            .filter(|(old_range, new_range, edit)| {
                top_level_edits.contains(edit)
                    && own_text(false, *old_range) == own_text(true, *new_range)
            })
            .map(|(_, _, edit)| edit)
            .collect();
        if let Some(root) = containers.first_mut() {
            root.units.append(&mut builder.nested_orphans);
        }
        let owners = builder.owners;
        let owning = owners.iter().cloned().collect();
        let requires = builder.requires;
        let mut side_errors: FastMap<String, usize> = FastMap::default();
        for side in [&mut old, &mut new] {
            if let Some(parsed) = &mut side.parsed {
                parsed.syntax.release();
                for (text, count) in error_counts(parsed.syntax.source(), &parsed.errors) {
                    let most = side_errors.entry(text.to_owned()).or_default();
                    *most = (*most).max(count);
                }
            }
        }
        let edit_spans = [false, true].map(|is_new| edit_spans(&claims(&containers, is_new)));
        let mut plan = Self {
            old,
            new,
            edit_spans,
            owners,
            owning,
            containers,
            container_of,
            requires,
            stages_with,
            stages_edits,
            inside_statement,
            moved_across,
            carriers,
            refused,
            side_errors,
            checked: Mutex::default(),
        };
        let nothing = FastSet::default();
        let mut checkpoints = Checkpoints::default();
        let mut unselected = String::new();
        plan.compose_container(0, &nothing, &mut unselected, None, Some(&mut checkpoints));
        let sites = sites(&plan.containers);
        // A unit with no lines that changes nothing on its own, such as a
        // move that does not change where the entity sits (a Go method whose
        // receiver changed), is no unit.
        let unmoved: FastSet<EditId> = plan
            .containers
            .iter()
            .flat_map(|container| &container.units)
            .filter(|unit| unit.kind == UnitKind::Header && unit.old.iter().all(Range::is_empty))
            .map(|unit| unit.edit)
            .filter(|&edit| plan.changes_nothing(edit, &unselected, &sites, &checkpoints))
            .collect();
        for container in &mut plan.containers {
            container.units.retain(|unit| !unmoved.contains(&unit.edit));
        }
        let everything: FastSet<EditId> = (0..plan.owners.len()).collect();
        if unselected != plan.old.text() || plan.compose(&everything) != plan.new.text() {
            bail!("semdiff's alignment does not reproduce the file, refusing to stage by entity");
        }
        Ok(plan)
    }

    fn side(&self, is_new: bool) -> &SideTree {
        if is_new { &self.new } else { &self.old }
    }

    fn compose(&self, selected: &FastSet<EditId>) -> String {
        let mut out = String::new();
        self.compose_container(0, selected, &mut out, None, None);
        out
    }

    /// `rebase`: see `Composer::rebase`. `checkpoints` records where
    /// composing stood before each part.
    fn compose_container<'p>(
        &'p self,
        index: usize,
        selected: &'p FastSet<EditId>,
        out: &mut String,
        rebase: Option<(&'p Bases, bool)>,
        checkpoints: Option<&mut Checkpoints<'p>>,
    ) {
        let steps = vec![Step::Container { index, rebase }];
        self.compose_steps(selected, out, None, steps, checkpoints);
    }

    /// Composes `steps`, the last first, with `outer` for those outside the
    /// containers they open.
    fn compose_steps<'p>(
        &'p self,
        selected: &'p FastSet<EditId>,
        out: &mut String,
        mut outer: Option<&mut Composer<'p>>,
        mut steps: Vec<Step<'p>>,
        mut checkpoints: Option<&mut Checkpoints<'p>>,
    ) {
        let mut open: Vec<Open<'p>> = Vec::new();
        while let Some(step) = steps.pop() {
            match step {
                Step::Part { part, checkpoint } => {
                    if let Some(container) = open.last_mut().filter(|_| checkpoint)
                        && checkpoints.is_some()
                    {
                        let before = Checkpoint::of(&container.composer.joiner, out);
                        container.visit.push(before);
                    }
                    if let Some(composer) = innermost(&mut open, &mut outer) {
                        composer.begin_part(out, part, &mut steps);
                    }
                }
                Step::Piece(piece) => {
                    if let Some(composer) = innermost(&mut open, &mut outer) {
                        composer.begin_piece(out, piece, &mut steps);
                    }
                }
                Step::Trail { is_new, range } => {
                    if let Some(composer) = innermost(&mut open, &mut outer) {
                        composer.place(out, is_new, range, true);
                    }
                }
                Step::Container { index, rebase } => {
                    let Some(composer) = Composer::new(self, index, selected, rebase) else {
                        continue;
                    };
                    composer.head(out);
                    steps.push(Step::Close);
                    steps.extend(
                        composer
                            .container
                            .parts
                            .iter()
                            .rev()
                            .map(|part| Step::Part {
                                part,
                                checkpoint: true,
                            }),
                    );
                    open.push(Open {
                        index,
                        composer,
                        visit: Vec::new(),
                    });
                }
                Step::Close => {
                    let Some(container) = open.pop() else {
                        continue;
                    };
                    container.composer.tail(out);
                    if let Some(checkpoints) = checkpoints.as_deref_mut() {
                        let rebase = container.composer.rebase;
                        checkpoints.visit(container.index, rebase, container.visit);
                    }
                }
            }
        }
    }

    /// Whether selecting `edit` alone composes the same text as selecting
    /// nothing, which composed `unselected`.
    fn changes_nothing(
        &self,
        edit: EditId,
        unselected: &str,
        sites: &FastMap<EditId, Sites>,
        checkpoints: &Checkpoints<'_>,
    ) -> bool {
        let selected = FastSet::from_iter([edit]);
        let local = match sites.get(&edit) {
            Some(&Sites::Parts {
                container,
                first,
                last,
            }) => self.composes_alike(container, first..=last, &selected, checkpoints),
            _ => None,
        };
        local.unwrap_or_else(|| self.compose(&selected) == unselected)
    }

    /// Whether `selected`, which only `parts` of container `index` read,
    /// composes the same text as selecting nothing. Both are composed from
    /// the first of those parts until they stand alike again, from where on
    /// they compose alike; `None` when they don't by the container's end.
    fn composes_alike(
        &self,
        index: usize,
        parts: RangeInclusive<usize>,
        selected: &FastSet<EditId>,
        checkpoints: &Checkpoints<'_>,
    ) -> Option<bool> {
        let visit = checkpoints.visits.get(&index)?;
        let start = visit.parts.get(*parts.start())?.as_ref()?;
        let unselected = FastSet::default();
        let run = |selected| {
            let mut composer = Composer::new(self, index, selected, visit.rebase)?;
            composer.joiner = start.joiner.clone();
            Some((composer, start.text.clone()))
        };
        let (mut a, mut b) = (run(&unselected)?, run(selected)?);
        let container = a.0.container;
        for (at, part) in container.parts.iter().enumerate().skip(*parts.start()) {
            a.0.part(&mut a.1, part, None);
            b.0.part(&mut b.1, part, None);
            if at >= *parts.end() && Checkpoint::alike(&a, &b) {
                return Some(a.1 == b.1);
            }
        }
        a.0.tail(&mut a.1);
        b.0.tail(&mut b.1);
        // After the tail, only how the text ends matters to what follows.
        let ends = |out: &str| (out.is_empty(), out.ends_with('\n'));
        (ends(&a.1) == ends(&b.1)).then(|| a.1 == b.1)
    }

    fn selection(&self, entity: &str, units: &[usize]) -> Result<FastSet<EditId>> {
        if let Some(edits) = self.stages_edits.get(entity) {
            if edits.is_empty() || !units.is_empty() {
                bail!("{entity} has no change units and nothing to stage of its own");
            }
            return Ok(edits.clone());
        }
        let mut entity = entity;
        while let Some(whole) = self.stages_with.get(entity) {
            entity = whole;
        }
        if units.is_empty() {
            let edits: FastSet<EditId> = self
                .owners
                .iter()
                .enumerate()
                .filter(|(_, owner)| owner.as_str() == entity)
                .map(|(edit, _)| edit)
                .collect();
            if edits.is_empty() {
                bail!("{entity} has nothing to stage");
            }
            return Ok(edits);
        }
        let container = self
            .container_of
            .get(entity)
            .and_then(|&index| self.containers.get(index))
            .with_context(|| format!("{entity} has no change units"))?;
        units
            .iter()
            .map(|&number| {
                number
                    .checked_sub(1)
                    .and_then(|index| container.units.get(index))
                    .map(|unit| unit.edit)
                    .with_context(|| {
                        format!(
                            "{entity} has {} change units, no unit {number}",
                            container.units.len()
                        )
                    })
            })
            .collect()
    }

    /// `edits` with the edits they require to be staged too (when
    /// `reverse`, to be unstaged too: the edits that require them).
    fn with_required(&self, mut edits: FastSet<EditId>, reverse: bool) -> FastSet<EditId> {
        loop {
            let missing: Vec<EditId> = self
                .requires
                .iter()
                .map(|&(edit, required)| {
                    if reverse {
                        (required, edit)
                    } else {
                        (edit, required)
                    }
                })
                .filter(|(edit, required)| edits.contains(edit) && !edits.contains(required))
                .map(|(_, required)| required)
                .collect();
            if missing.is_empty() {
                return edits;
            }
            edits.extend(missing);
        }
    }

    pub(crate) fn change_units(&self, entity: &str) -> Vec<ChangeUnit> {
        self.container_of
            .get(entity)
            .and_then(|&index| self.containers.get(index))
            .map_or_default(|container| {
                container
                    .units
                    .iter()
                    .enumerate()
                    .map(|(index, unit)| ChangeUnit {
                        index: index + 1,
                        kind: unit.kind,
                        old_lines: self.old.lines(&unit.old).filter(|_| !unit.moves),
                        new_lines: self.new.lines(&unit.new).filter(|_| !unit.moves),
                        statement_kinds: self.statement_kind_names(&unit.statement_kinds),
                    })
                    .collect()
            })
    }

    /// The distinct names of the grammar kinds `kinds`, in order. A kind the
    /// grammar does not know is shown by its id.
    fn statement_kind_names(&self, kinds: &[u16]) -> Vec<String> {
        let grammar = self.new.language.grammar();
        let mut names: Vec<String> = Vec::new();
        for &kind in kinds {
            let name = grammar
                .node_kind_for_id(kind)
                .map_or_else(|| kind.to_string(), str::to_owned);
            if !names.contains(&name) {
                names.push(name);
            }
        }
        names
    }

    /// Each declaration that sits in one statement on the old side and in
    /// another on the new side, with the sides' parses.
    pub(crate) fn moved_across(&self) -> impl Iterator<Item = (&Parsed, usize, &Parsed, usize)> {
        self.old
            .parsed
            .as_ref()
            .zip(self.new.parsed.as_ref())
            .into_iter()
            .flat_map(|(old, new)| {
                self.moved_across
                    .iter()
                    .map(move |&(old_index, new_index)| (old, old_index, new, new_index))
            })
    }

    pub(crate) fn is_inside_statement(&self, entity: &str) -> bool {
        self.inside_statement.contains(entity)
    }

    pub(crate) fn owns_edits(&self, entity: &str) -> bool {
        self.owning.contains(entity)
    }

    /// Why `entity` can't be staged as a whole: a syntax error touches it, or
    /// an entity whose edits it takes along.
    pub(crate) fn refusal(&self, entity: &str) -> Option<String> {
        if self.refused.is_empty() {
            return None;
        }
        let selected = self
            .selection(entity, &[])
            .map_or_default(|edits| self.with_required(edits, false));
        self.refusal_of(entity, &selected)
    }

    /// Why `entity` can't be staged with the `selected` edits.
    fn refusal_of(&self, entity: &str, selected: &FastSet<EditId>) -> Option<String> {
        if let Some(reason) = self.refused.get(entity) {
            return Some(reason.clone());
        }
        let (owner, reason) = selected
            .iter()
            .filter_map(|&edit| self.owners.get(edit))
            .filter_map(|owner| Some((owner, self.refused.get(owner)?)))
            .min()?;
        Some(format!(
            "staging it takes along {owner}, which can't be staged: {reason}"
        ))
    }

    /// Whether the module entity stages a change of its own: whitespace, the
    /// file's end, or a statement, not only declarations inside a statement
    /// (a spec of a `var ( ... )` group), which show as their own entities.
    pub(crate) fn module_changes_own_text(&self) -> bool {
        let Some(module) = self.containers.first() else {
            return false;
        };
        self.owners
            .iter()
            .enumerate()
            .any(|(edit, owner)| *owner == module.owner && !self.carriers.contains(&edit))
    }

    /// Whether the entity whose text holds the byte at `at` of a side (the
    /// innermost one, or the module outside every entity) has nothing to
    /// stage.
    pub(crate) fn stages_nothing_at(&self, is_new: bool, at: usize) -> bool {
        let side = self.side(is_new);
        let innermost = side
            .innermost
            .at(at)
            .and_then(|index| side.entities().get(index))
            .map(|entity| entity.id.as_str());
        innermost
            .or_else(|| self.containers.first().map(|root| root.owner.as_str()))
            .is_none_or(|entity| !self.owns_edits(entity))
    }

    /// The whitespace changes the module entity owns.
    pub(crate) fn orphan_lines(&self) -> Vec<LinePair> {
        self.containers
            .first()
            .map_or_default(|module| self.change_units(&module.owner))
            .iter()
            .filter(|unit| unit.kind == UnitKind::Statements && unit.statement_kinds.is_empty())
            .map(ChangeUnit::lines)
            .collect()
    }

    /// The entity whose edit puts the byte at `at` of a side in or out of the
    /// composed text: the one `semdiff patch` stages that byte with.
    pub(crate) fn owner_at(&self, is_new: bool, at: usize) -> Option<&str> {
        self.owners
            .get(self.edit_at(is_new, at)?)
            .map(String::as_str)
    }

    /// `owner_at`, with the change unit (1-based) whose lines hold the byte.
    /// A move has no lines.
    pub(crate) fn owner_and_unit_at(
        &self,
        is_new: bool,
        at: usize,
    ) -> Option<(&str, Option<usize>)> {
        self.owner_and_unit_of(self.edit_at(is_new, at)?)
    }

    /// `owner_and_unit_at` for a line that starts at `at` and whose only change
    /// can be its indentation. In a data format that is part of the entry's
    /// slot, whatever of the entry changed.
    pub(crate) fn indentation_owner_at(
        &self,
        is_new: bool,
        at: usize,
    ) -> Option<(&str, Option<usize>)> {
        if self.side(is_new).language.is_data() {
            return None;
        }
        self.owner_and_unit_at(is_new, at)
    }

    fn owner_and_unit_of(&self, edit: EditId) -> Option<(&str, Option<usize>)> {
        let owner = self.owners.get(edit)?;
        let unit = self
            .container_of
            .get(owner)
            .and_then(|&index| self.containers.get(index))
            .and_then(|container| {
                container
                    .units
                    .iter()
                    .position(|unit| unit.edit == edit && !unit.moves)
            })
            .map(|index| index + 1);
        Some((owner, unit))
    }

    /// The lines (old, new) of each statement that staging keeps while the
    /// blank lines above it change, with the entity that stages those.
    pub(crate) fn kept_statement_lines(&self) -> Vec<(&str, usize, usize)> {
        let Some((old_parsed, new_parsed)) = self.old.parsed.as_ref().zip(self.new.parsed.as_ref())
        else {
            return Vec::new();
        };
        self.containers
            .iter()
            .flat_map(Container::statement_pieces)
            .filter_map(|(old, new, edit)| {
                let (old, new) = (old?, new?);
                let (old_text, new_text) = (self.old.text_of(old), self.new.text_of(new));
                let statement = old_text.trim();
                (statement == new_text.trim()).then_some(())?;
                let lines = statement.lines().count();
                let first_line = |parsed: &Parsed, range: &Range<usize>, text: &str| {
                    parsed.line_of(range.start + text.len() - text.trim_start().len())
                };
                let old = first_line(old_parsed, old, old_text);
                let new = first_line(new_parsed, new, new_text);
                let owner = self.owners.get(edit)?.as_str();
                Some((0..lines).map(move |line| (owner, old + line, new + line)))
            })
            .flatten()
            .collect()
    }

    /// How a side's blank lines are staged.
    pub(crate) fn blank_lines(&self, is_new: bool) -> BlankLines<'_> {
        let mut blank_lines = BlankLines::default();
        let side = self.side(is_new);
        let Some(parsed) = &side.parsed else {
            return blank_lines;
        };
        for container in &self.containers {
            for (old, new, edit) in container.statement_pieces() {
                let (own, other) = if is_new { (new, old) } else { (old, new) };
                let Some(own) = own else {
                    continue;
                };
                // A statement on both sides only brings the blank lines that
                // it has more of than on the other side.
                let kept =
                    other.map_or(0, |other| self.side(!is_new).blank_lines_above(other).len());
                let above = side.blank_lines_above(own);
                let mut brought = above.clone().skip(kept).peekable();
                if brought.peek().is_some()
                    && let Some(stager) = self.owner_and_unit_of(edit)
                {
                    blank_lines
                        .staged
                        .extend(brought.map(|line| (line, stager)));
                }
                blank_lines
                    .inside
                    .push(above.end..parsed.line_of(own.end.saturating_sub(1)) + 1);
            }
        }
        blank_lines.staged.sort_unstable();
        blank_lines
    }

    /// The edit that puts the byte at `at` of a side in or out of the
    /// composed text. Leading blank lines and line breaks go with the item
    /// their slot belongs to.
    fn edit_at(&self, is_new: bool, at: usize) -> Option<EditId> {
        self.edit_spans[usize::from(is_new)].at(at)
    }

    /// The identifiers of every container, computed once for `warnings`.
    pub(crate) fn names(&self) -> Vec<ContainerNames<'_>> {
        fn unit_names<'s>(side: &'s SideTree, units: &[Unit], is_new: bool) -> Vec<Names<'s>> {
            units
                .iter()
                .map(|unit| side.identifiers(if is_new { &unit.new } else { &unit.old }))
                .collect()
        }
        self.containers
            .iter()
            .map(|container| ContainerNames {
                old_whole: self
                    .old
                    .identifiers(std::slice::from_ref(&container.old.span)),
                new_whole: self
                    .new
                    .identifiers(std::slice::from_ref(&container.new.span)),
                old_units: unit_names(&self.old, &container.units, false),
                new_units: unit_names(&self.new, &container.units, true),
            })
            .collect()
    }

    /// The hazards of staging `entity`: units that depend on each other, and
    /// units that leave a syntax error.
    pub(crate) fn warnings(&self, entity: &str, names: &[ContainerNames]) -> Vec<StagingWarning> {
        let mut warnings = self.dependency_warnings(entity, names);
        let Some(container) = self
            .container_of
            .get(entity)
            .and_then(|&index| self.containers.get(index))
        else {
            return warnings;
        };
        for (position, unit) in container.units.iter().enumerate() {
            if self.leaves_error(&self.with_required(FastSet::from_iter([unit.edit]), false)) {
                warnings.push(StagingWarning::syntax_error(Some(position + 1)));
            }
        }
        if let Ok(edits) = self.selection(entity, &[])
            && self.leaves_error(&self.with_required(edits, false))
        {
            warnings.push(StagingWarning::syntax_error(None));
        }
        warnings
    }

    /// Dependencies are judged by identifier tokens alone (no scopes, no
    /// types).
    fn dependency_warnings(&self, entity: &str, names: &[ContainerNames]) -> Vec<StagingWarning> {
        let Some(&index) = self.container_of.get(entity) else {
            return Vec::new();
        };
        let Some(own) = names.get(index) else {
            return Vec::new();
        };
        let new_uses = uses(&own.new_units, index);
        let old_uses = uses(&own.old_units, index);
        let mut warnings: Vec<StagingWarning> =
            dependencies(index, &own.new_units, &own.old_whole, &new_uses)
                .iter()
                .map(|found| {
                    StagingWarning::uses_introduced(
                        found.user + 1,
                        found.declaring + 1,
                        found.name,
                        None,
                    )
                })
                .collect();
        warnings.extend(
            dependencies(index, &own.old_units, &own.new_whole, &old_uses)
                .iter()
                .map(|found| {
                    StagingWarning::removes_still_used(
                        found.declaring + 1,
                        found.user + 1,
                        found.name,
                        None,
                    )
                }),
        );
        if let (Some(module), Some(module_names)) = (self.containers.first(), names.first()) {
            if index == 0 {
                // A module unit removing a name that a unit of another entity
                // still uses.
                let users: Vec<Use> = names
                    .iter()
                    .enumerate()
                    .skip(1)
                    .flat_map(|(other, other_names)| uses(&other_names.old_units, other))
                    .collect();
                warnings.extend(
                    dependencies(0, &module_names.old_units, &module_names.new_whole, &users)
                        .iter()
                        .map(|found| {
                            StagingWarning::removes_still_used(
                                found.declaring + 1,
                                found.user + 1,
                                found.name,
                                self.containers
                                    .get(found.container)
                                    .map(|other| other.owner.as_str()),
                            )
                        }),
                );
            } else {
                // A unit using a name that a module unit introduces.
                warnings.extend(
                    dependencies(
                        0,
                        &module_names.new_units,
                        &module_names.old_whole,
                        &new_uses,
                    )
                    .iter()
                    .map(|found| {
                        StagingWarning::uses_introduced(
                            found.user + 1,
                            found.declaring + 1,
                            found.name,
                            Some((&module.owner, self.old.language.module_name())),
                        )
                    }),
                );
            }
        }
        warnings
    }

    /// The dependency warnings that staging (or, with `reverse`, unstaging)
    /// `units` of `entity` runs into. A dependency across entities counts
    /// only when staging: whether the other entity's unit is staged is not
    /// known here.
    fn applicable_warnings(
        &self,
        entity: &str,
        units: &[usize],
        reverse: bool,
    ) -> Vec<StagingWarning> {
        let count = self
            .container_of
            .get(entity)
            .and_then(|&index| self.containers.get(index))
            .map_or(0, |container| container.units.len());
        let selected = |unit: Option<usize>| {
            unit.is_some_and(|unit| units.contains(&unit) || (units.is_empty() && unit <= count))
        };
        self.dependency_warnings(entity, &self.names())
            .into_iter()
            .filter(|warning| {
                let across = warning.related_entity.is_some();
                match (warning.kind, reverse) {
                    (WarningKind::UsesIntroduced, false) => {
                        selected(warning.unit) && (across || !selected(warning.related_unit))
                    }
                    (WarningKind::UsesIntroduced, true) => {
                        !across && !selected(warning.unit) && selected(warning.related_unit)
                    }
                    (WarningKind::RemovesStillUsed, false) => {
                        selected(warning.unit) && (across || !selected(warning.related_unit))
                    }
                    (WarningKind::RemovesStillUsed, true) => {
                        !across && !selected(warning.unit) && selected(warning.related_unit)
                    }
                    _ => false,
                }
            })
            .collect()
    }

    fn leaves_error(&self, selected: &FastSet<EditId>) -> bool {
        let mut key: Vec<EditId> = selected.iter().copied().collect();
        key.sort_unstable();
        if let Some(&checked) = self.checked().get(&key) {
            return checked;
        }
        let leaves_error = self.has_error(&self.compose(selected));
        self.checked().insert(key, leaves_error);
        leaves_error
    }

    fn checked(&self) -> MutexGuard<'_, FastMap<Vec<EditId>, bool>> {
        self.checked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether `text` has a syntax error that neither side has as often.
    /// Composed texts differ from the old side in few places, so they are
    /// parsed incrementally from its tree: one parse per change unit adds up.
    fn has_error(&self, text: &str) -> bool {
        let language = self.old.language;
        let Some(tree) = (match &self.old.parsed {
            Some(old) => reparse_tree(language, old.syntax.tree(), old.syntax.source(), text),
            None => parse_tree(language, text),
        }) else {
            return true;
        };
        if !language.has_syntax_error(&tree, text) {
            return false;
        }
        if self.side_errors.is_empty() {
            return true;
        }
        let errors = language
            .leaves(&Syntax::of_errors(tree, text, language.grammar()), &[])
            .errors;
        // An error that the grammar does not report as a node is the
        // language's own (uneven Python indentation).
        errors.is_empty()
            || error_counts(text, &errors)
                .into_iter()
                .any(|(error, count)| self.side_errors.get(error).is_none_or(|&most| count > most))
    }
}

/// The entities of a file that can be staged, and how.
pub(crate) fn staging_file(file: &FileChange) -> StagingFile {
    let plan = file.plan.as_ref().ok();
    let lines = FileLines::new(
        file.old_text.as_deref().unwrap_or_default(),
        file.new_text.as_deref().unwrap_or_default(),
        plan,
        &file.entities,
    );
    let names = plan.map_or_default(StagePlan::names);
    let entities = file
        .entities
        .iter()
        .map(|entity| {
            let units = plan.map_or_default(|plan| plan.change_units(&entity.id));
            let unit_lines: Vec<LinePair> = units.iter().map(ChangeUnit::lines).collect();
            StagingEntity {
                id: entity.id.clone(),
                kind: entity.kind.clone(),
                change: entity.change,
                breadcrumb: entity.breadcrumb.clone(),
                old_span: entity.old_span.clone(),
                new_span: entity.new_span.clone(),
                lines: lines
                    .runs_of(entity, &unit_lines)
                    .into_iter()
                    .map(|(old, new)| LineRun {
                        old: line_range(&old),
                        new: line_range(&new),
                    })
                    .collect(),
                units,
                warnings: plan.map_or_default(|plan| match plan.refusal(&entity.id) {
                    Some(reason) => vec![StagingWarning::unstageable(reason)],
                    None => plan.warnings(&entity.id, &names),
                }),
            }
        })
        .collect();
    let warning = match &file.plan {
        Err(reason) => Some(reason.clone()),
        Ok(_) if file.parse_errors => {
            Some("a side has syntax errors, so the entities they touch can't be staged".to_owned())
        }
        Ok(_) => None,
    };
    StagingFile {
        path: file.path.clone(),
        old_path: file.old_path.clone(),
        status: file.status,
        stageable: plan.is_some(),
        warnings: warning
            .map(StagingWarning::unstageable)
            .into_iter()
            .collect(),
        entities,
    }
}

fn line_range(range: &Range<usize>) -> Option<LineRange> {
    (!range.is_empty()).then(|| LineRange {
        start_line: range.start,
        end_line: range.end - 1,
    })
}

/// What to put in the index (or take out of it).
pub struct PatchRequest {
    pub entity: String,
    /// 1-based change units; empty for the whole entity.
    pub units: Vec<usize>,
    /// Remove the change from the side it is on, instead of adding it to the
    /// other.
    pub reverse: bool,
}

pub struct StagedPatch {
    pub text: String,
    /// The hazards of the change this patch makes to the index.
    pub warnings: Vec<StagingWarning>,
    /// The other entities whose changes it stages (or unstages) too, as the
    /// file would break without them.
    pub also: Vec<String>,
    /// The file's text after the patch, `None` if it removes the file: what
    /// `stage` writes to the index.
    pub result: Option<String>,
}

/// A patch for `git apply` (`--cached` to stage or unstage): the text the
/// file has now (the old side, or the new one when reversing) against that
/// text with the chosen changes applied or removed.
pub(crate) fn patch(file: &FileChange, request: &PatchRequest) -> Result<StagedPatch> {
    let staged = staged(file, request)?;
    Ok(StagedPatch {
        text: staged.patch_text()?,
        warnings: staged.warnings,
        also: staged.also,
        result: staged.text,
    })
}

/// The file as the index has it now (`base`), and as the request leaves it.
pub(crate) struct Staged<'a> {
    pub base: FileSide<'a>,
    pub path: &'a str,
    pub text: Option<String>,
    pub mode: Option<u32>,
    pub warnings: Vec<StagingWarning>,
    pub also: Vec<String>,
}

impl Staged<'_> {
    pub fn result(&self) -> FileSide<'_> {
        FileSide {
            path: self.path,
            text: self.text.as_deref(),
            mode: self.mode,
        }
    }

    pub fn patch_text(&self) -> Result<String> {
        unified_diff(&self.base, &self.result())
    }
}

pub(crate) fn staged<'a>(file: &'a FileChange, request: &PatchRequest) -> Result<Staged<'a>> {
    let plan = file
        .plan
        .as_ref()
        .map_err(|reason| anyhow!(reason.clone()))?;
    let selected = plan.with_required(
        plan.selection(&request.entity, &request.units)?,
        request.reverse,
    );
    if let Some(reason) = plan.refusal_of(&request.entity, &selected) {
        bail!("{}: {reason}", request.entity);
    }
    let mut also: Vec<String> = selected
        .iter()
        .filter_map(|&edit| plan.owners.get(edit))
        .filter(|owner| **owner != request.entity)
        .cloned()
        .collect();
    also.sort();
    also.dedup();
    let composed = if request.reverse {
        (0..plan.owners.len())
            .filter(|edit| !selected.contains(edit))
            .collect()
    } else {
        selected
    };
    let result = plan.compose(&composed);

    let mut warnings = plan.applicable_warnings(&request.entity, &request.units, request.reverse);
    if plan.leaves_error(&composed) {
        warnings.push(StagingWarning::syntax_error(
            (!request.reverse && request.units.len() == 1)
                .then(|| request.units.first().copied())
                .flatten(),
        ));
    }

    let old = FileSide {
        path: file.old_path.as_deref().unwrap_or(&file.path),
        text: file.old_text.as_deref(),
        mode: file.old_mode,
    };
    let new = FileSide {
        path: &file.path,
        text: file.new_text.as_deref(),
        mode: file.new_mode,
    };
    let (base, target) = if request.reverse {
        (new, old)
    } else {
        (old, new)
    };
    // Reaching the other side entirely also reaches its path (a rename), its
    // mode, or its absence (a deleted file).
    let finished = result == target.text.unwrap_or_default();
    let exists = target.text.is_some() || !finished;
    let staged = Staged {
        path: if finished { target.path } else { base.path },
        mode: if finished || base.text.is_none() {
            target.mode
        } else {
            base.mode
        },
        text: exists.then_some(result),
        base,
        warnings,
        also,
    };
    let result = staged.result();
    if base.text.is_some() == result.text.is_some()
        && base.path == result.path
        && base.mode == result.mode
        && base.text.unwrap_or_default() == result.text.unwrap_or_default()
    {
        bail!("{} changes nothing", request.entity);
    }
    Ok(staged)
}

#[derive(Clone, Copy)]
pub(crate) struct FileSide<'a> {
    pub path: &'a str,
    pub text: Option<&'a str>,
    pub mode: Option<u32>,
}

/// Hunks as git writes them.
struct HunkText(String);

impl ConsumeHunk for HunkText {
    type Out = String;

    fn consume_hunk(
        &mut self,
        header: HunkHeader,
        lines: &[(DiffLineKind, &[u8])],
    ) -> std::io::Result<()> {
        // git has a side without lines start at the line before it.
        let range = |start: u32, count: u32| format!("{},{count}", start - u32::from(count == 0));
        self.0 += &format!(
            "@@ -{} +{} @@\n",
            range(header.before_hunk_start, header.before_hunk_len),
            range(header.after_hunk_start, header.after_hunk_len)
        );
        for (kind, line) in lines {
            self.0.push(kind.to_prefix());
            self.0 += &String::from_utf8_lossy(line);
            if !line.ends_with(b"\n") {
                self.0 += "\n\\ No newline at end of file\n";
            }
        }
        Ok(())
    }

    fn finish(self) -> String {
        self.0
    }
}

fn unified_diff(base: &FileSide, result: &FileSide) -> Result<String> {
    let (lines, diff) = line_diff(
        base.text.unwrap_or_default(),
        result.text.unwrap_or_default(),
    );
    let hunks = UnifiedDiff::new(
        &diff,
        &lines,
        HunkText(String::new()),
        ContextSize::symmetrical(3),
    )
    .consume()?;

    let mode = |side: &FileSide| format!("{:o}", side.mode.unwrap_or(0o100644));
    let mut out = format!(
        "diff --git {} {}\n",
        quote(&format!("a/{}", base.path)),
        quote(&format!("b/{}", result.path))
    );
    // git ends a name containing a space with a tab, so `git apply` can tell
    // where the name stops.
    let name = |prefix: &str, path: &str| {
        let quoted = quote(&format!("{prefix}/{path}"));
        if quoted.contains(' ') && !quoted.starts_with('"') {
            format!("{quoted}\t")
        } else {
            quoted
        }
    };
    let (from, to) = match (base.text.is_some(), result.text.is_some()) {
        (false, _) => {
            out += &format!("new file mode {}\n", mode(result));
            ("/dev/null".to_owned(), name("b", result.path))
        }
        (true, false) => {
            out += &format!("deleted file mode {}\n", mode(base));
            (name("a", base.path), "/dev/null".to_owned())
        }
        (true, true) => {
            if base.mode != result.mode {
                out += &format!("old mode {}\nnew mode {}\n", mode(base), mode(result));
            }
            if base.path != result.path {
                out += &format!(
                    "rename from {}\nrename to {}\n",
                    quote(base.path),
                    quote(result.path)
                );
            }
            (name("a", base.path), name("b", result.path))
        }
    };
    if !hunks.is_empty() {
        out += &format!("--- {from}\n+++ {to}\n{hunks}");
    }
    Ok(out)
}

/// git's C-style quoting of a path with bytes it does not print as they are.
fn quote(path: &str) -> String {
    if path
        .bytes()
        .all(|byte| (0x20..0x7f).contains(&byte) && byte != b'"' && byte != b'\\')
    {
        return path.to_owned();
    }
    let mut out = String::from("\"");
    for byte in path.bytes() {
        match byte {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\t' => out.push_str("\\t"),
            0x20..0x7f => out.push(char::from(byte)),
            _ => out.push_str(&format!("\\{byte:03o}")),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edits_at(claims: &[(Range<usize>, Claim)], bytes: &[usize]) -> Vec<Option<EditId>> {
        let spans = edit_spans(claims);
        bytes.iter().map(|&at| spans.at(at)).collect()
    }

    #[test]
    fn edit_spans_take_the_first_claim_covering_a_byte() {
        let claims = [(0..10, Claim::Edit(1)), (5..20, Claim::Edit(2))];
        assert_eq!(
            edits_at(&claims, &[0, 7, 9, 10, 19, 20, 25]),
            [Some(1), Some(1), Some(1), Some(2), Some(2), None, None]
        );
    }

    #[test]
    fn edit_spans_follow_a_head_to_the_edit_at_its_end() {
        let claims = [
            (0..10, Claim::EditAt(20)),
            (5..15, Claim::Edit(1)),
            (20..30, Claim::Edit(2)),
        ];
        assert_eq!(
            edits_at(&claims, &[3, 7, 12, 25]),
            [Some(2), Some(2), Some(1), Some(2)]
        );
    }

    #[test]
    fn edit_spans_pass_over_a_head_whose_end_has_no_edit() {
        let claims = [(0..10, Claim::EditAt(50)), (0..10, Claim::Edit(3))];
        assert_eq!(edits_at(&claims, &[4, 10]), [Some(3), None]);
    }

    #[test]
    fn edit_spans_give_an_empty_claim_no_bytes() {
        let claims = [(5..5, Claim::Edit(1)), (10..20, Claim::Edit(2))];
        assert_eq!(edits_at(&claims, &[5, 7, 12]), [None, None, Some(2)]);
    }
}
