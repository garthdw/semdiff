//! One side of a file as staging sees it: containers, the items in them and the
//! text between.

use std::collections::BTreeSet;
use std::ops::Range;
use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result, bail};

use crate::model::LineRange;
use crate::parsed::Parsed;
use semdiff_lang_api::FastMap;
use semdiff_lang_api::extract::{Entity, past_trailing_spaces, trimmed};
use semdiff_lang_api::syntax::{SyntaxNode, is_comment};
use semdiff_lang_api::tokens::LeafKind;
use semdiff_lang_api::{Body, Language, identifier_kind_ids, same_line};

/// The identifiers of some text, each with where it first occurs.
pub(super) type Names<'p> = FastMap<&'p str, usize>;

/// One side of a file: its text, entities and syntax tree. A side that does
/// not exist is empty.
pub(super) struct SideTree {
    pub(super) language: Language,
    pub(super) parsed: Option<Parsed>,
    /// `Parsed::staged_span` of each entity, kept because `StagePlan::new`
    /// releases the syntax arena that finding one needs.
    staged_spans: Vec<Range<usize>>,
    /// The innermost entity whose staged span holds each byte.
    pub(super) innermost: Spans<Option<usize>>,
    /// `(start, entity)` of each staged span, ascending.
    starts: Vec<(usize, usize)>,
    /// `Parsed::identifier_leaves`, from the whole side: `Parsed::leaves`
    /// has only those of changed entities.
    identifier_leaves: Arc<OnceLock<Vec<Range<usize>>>>,
    /// `\r\n` when the side has one anywhere, else `\n`.
    pub(super) line_break: &'static str,
}

/// A piece of a container (the file, or an entity with a braced body): a
/// statement or a child entity. `slot` also covers the whitespace in front of
/// it, so removing the item takes its leading blank lines with it, and in code
/// the line break that ends its line, so an item never loses or lends the
/// line break between it and its neighbour.
pub(super) struct Item {
    pub(super) slot: Range<usize>,
    pub(super) core: Range<usize>,
    pub(super) kind: ItemKind,
}

#[derive(Clone, Copy)]
pub(super) enum ItemKind {
    Statement(u16),
    Entity(usize),
}

impl ItemKind {
    /// The grammar kind of a statement.
    pub(super) fn statement_name(self, language: Language) -> Option<&'static str> {
        match self {
            Self::Statement(kind) => language.grammar().node_kind_for_id(kind),
            Self::Entity(_) => None,
        }
    }

    pub(super) fn is_comment(self, language: Language) -> bool {
        self.statement_name(language).is_some_and(is_comment)
    }
}

/// The text of a container is `head`, its items, then `tail`: for a function,
/// the signature up to and including `{`, the body statements, and the closing
/// `}`.
pub(super) struct Shape {
    pub(super) head: Range<usize>,
    pub(super) items: Vec<Item>,
    pub(super) tail: Range<usize>,
    /// The children that sit inside one of its statements.
    pub(super) embedded: Vec<usize>,
    /// Its items as a list whose entries a separator joins; empty for other
    /// containers.
    pub(super) list: List,
    /// The statements opened into a head, members and a tail.
    pub(super) groups: Vec<Range<usize>>,
    /// See `Body::collection`.
    pub(super) collection: Option<u16>,
}

/// See `SideTree::frame_lines`.
pub(super) struct FrameLines {
    pub(super) head: Option<Range<usize>>,
    pub(super) tail: Option<Range<usize>>,
    /// From the end of the head to the start of the tail.
    pub(super) body: Range<usize>,
}

impl SideTree {
    pub(super) fn new(language: Language, parsed: Option<Parsed>) -> Self {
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

    /// The entities whose staged span lies within `span`, ascending.
    pub(super) fn held_by(&self, span: &Range<usize>) -> impl Iterator<Item = usize> {
        self.starting_within(span).into_iter().filter(|&entity| {
            self.staged_span(entity)
                .is_some_and(|staged| encloses(span, &staged))
        })
    }

    /// The entities whose staged span starts within `span`, ascending: all
    /// those that may lie within it.
    pub(super) fn starting_within(&self, span: &Range<usize>) -> Vec<usize> {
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

    pub(super) fn text(&self) -> &str {
        self.parsed
            .as_ref()
            .map_or("", |parsed| parsed.syntax.source())
    }

    pub(super) fn entities(&self) -> &[Entity] {
        self.parsed
            .as_ref()
            .map_or(&[], |parsed| parsed.entities.as_slice())
    }

    pub(super) fn text_of(&self, range: &Range<usize>) -> &str {
        self.text().get(range.clone()).unwrap_or_default()
    }

    /// The code of `item` around `members`, which it holds in this order.
    pub(super) fn code_outside<'a>(
        &self,
        item: &Item,
        members: impl Iterator<Item = &'a Item>,
    ) -> Vec<Range<usize>> {
        let mut outside = Vec::new();
        let mut start = item.slot.start;
        let end = item.slot.end..item.slot.end;
        for next in members.map(|member| member.slot.clone()).chain([end]) {
            let code = self.text_of(&(start..next.start)).trim_start();
            let range = trimmed(self.text(), next.start - code.len()..next.start);
            if !range.is_empty() {
                outside.push(range);
            }
            start = next.end;
        }
        outside
    }

    /// Whether `member` starts or ends on a line with some of `own_code`,
    /// sorted ranges outside it.
    pub(super) fn shares_line(&self, member: &Item, own_code: &[Range<usize>]) -> bool {
        let (before, after) =
            own_code.split_at(own_code.partition_point(|range| range.end <= member.core.start));
        let same_line = |from, to| same_line(self.text(), from, to);
        before
            .last()
            .is_some_and(|range| same_line(range.end, member.core.start))
            || after
                .first()
                .is_some_and(|range| same_line(member.core.end, range.start))
    }

    /// Where the line that `shape`'s head ends on starts, when its first
    /// item starts on that line too.
    pub(super) fn shared_line_start(&self, shape: &Shape) -> Option<usize> {
        let head_end = shape.head.end;
        shape
            .items
            .first()
            .filter(|item| same_line(self.text(), head_end, item.core.start))?;
        Some(
            self.text_of(&(0..head_end))
                .rfind('\n')
                .map_or(0, |at| at + 1),
        )
    }

    /// The text of `shape`'s body on the line its head ends on, and on the
    /// line its tail starts on, when its items run onto them (`{ x }`).
    pub(super) fn frame_lines(&self, shape: &Shape) -> FrameLines {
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

    /// The kind and non-comment leaf tokens of a block statement's header
    /// before its body, such as `(if_statement, ["if", "(", "ready", ")"])`.
    pub(super) fn block_header(&self, item: &Item) -> Option<crate::pairing::BlockHeader<'_>> {
        if !matches!(item.kind, ItemKind::Statement(_)) {
            return None;
        }
        let parsed = self.parsed.as_ref()?;
        let node = parsed
            .syntax
            .descendant_for_byte_range(item.core.start, item.core.end)?;
        if !self.language.is_block_statement(node.kind()) {
            return None;
        }
        let block_kinds = self.language.info().statement_block_kinds;
        let body = self.language.own_body(node).or_else(|| {
            node.children().find(|child| {
                block_kinds.contains(&child.kind()) || self.language.is_delimited(*child)
            })
        })?;
        let header = crate::pairing::header_leaves(node, body.start_byte());
        (!header.is_empty()).then_some((node.kind_id(), header))
    }

    /// The blocks of statements (`LanguageInfo::statement_block_kinds`) in
    /// `item` whose braces hold `changed`, innermost first.
    pub(super) fn blocks_holding(
        &self,
        item: &Item,
        changed: &Range<usize>,
    ) -> Vec<SyntaxNode<'_>> {
        let kinds = self.language.info().statement_block_kinds;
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
    pub(super) fn with_descendants(&self, entity: usize) -> impl Iterator<Item = usize> {
        (entity..self.entities().len()).filter(move |&index| {
            std::iter::successors(Some(index), |&inner| self.entities().get(inner)?.parent)
                .any(|ancestor| ancestor == entity)
        })
    }

    /// The text of `range` without the lines that the `cuts` in it hold:
    /// a cut takes its indentation and line break with it.
    pub(super) fn text_without(&self, range: &Range<usize>, cuts: &[Range<usize>]) -> String {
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

    pub(super) fn staged_span(&self, index: usize) -> Option<Range<usize>> {
        crate::work::did(crate::work::Work::ReadStagedSpan);
        self.staged_spans.get(index).cloned()
    }

    /// The whole lines of `lead`, the whitespace before an item.
    pub(super) fn blank_lines(&self, lead: &Range<usize>) -> Option<Range<usize>> {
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
    pub(super) fn blank_lines_above(&self, slot: &Range<usize>) -> Range<usize> {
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
    pub(super) fn lines(&self, ranges: &[Range<usize>]) -> Option<LineRange> {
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
    pub(super) fn identifiers(&self, ranges: &[Range<usize>]) -> Names<'_> {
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
    pub(super) fn shape(&self, entity: Option<usize>, open: bool) -> Result<Option<Shape>> {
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
    pub(super) fn shape_of(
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
        let owns_line_break = !self.language.info().is_prose;
        let head_end = if !is_entity && body.head_end == 0 {
            0
        } else if owns_line_break {
            self.line_end(body.head_end, span.end)
        } else {
            past_trailing_spaces(self.text(), body.head_end)
        };
        let starts: Vec<usize> = found.iter().map(|(core, _)| core.start).collect();
        let entries = self
            .entry_separators(&found, span.end, body.collection)
            .or_else(|| {
                (owns_line_break && self.language.info().is_data)
                    .then(|| self.compact_joints(&found, head_end))
                    .flatten()
            });
        let mut previous_end = head_end;
        let mut items = Vec::new();
        let mut list = List::default();
        let last_entry = entries.as_ref().and_then(|(entries, _)| {
            entries
                .iter()
                .rposition(|entry| matches!(entry, ListItem::Entry(_)))
        });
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
                _ => past_trailing_spaces(self.text(), core.end),
            };
            if let Some(entry) = entry {
                if let ListItem::Entry(joint) = entry
                    && last_entry == Some(index)
                    && !joint.is_empty()
                {
                    list.closed_by = Some(previous_end);
                }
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
                let next_start = found.get(index + 1).map_or(limit, |(next, _)| next.start);
                let text = self.text_of(&(core.end..next_start));
                let gap = text.len() - text.trim_start_matches([' ', '\t']).len();
                if text
                    .get(gap..)
                    .is_some_and(|rest| rest.starts_with(separator))
                {
                    Some(ListItem::Entry(core.end..core.end + gap + separator.len()))
                } else {
                    (last_entry == Some(index)).then_some(ListItem::Entry(core.end..core.end))
                }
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
pub(super) struct List {
    pub(super) items: FastMap<usize, ListItem>,
    pub(super) joint: String,
    /// Where the slot of the last entry starts, when a separator follows that
    /// entry too (`[a, b,]`).
    pub(super) closed_by: Option<usize>,
}

/// What an item of a list whose entries a separator joins (a JSON object or
/// array) is to it.
#[derive(Clone)]
pub(super) enum ListItem {
    /// A comment, which takes no separator.
    Note,
    /// An entry, with its joint: the separator after it, or the empty range
    /// where its core ends when it is the last on its side and has none.
    /// Composing leaves the joint out of the entry's slot and puts a
    /// separator there when another entry follows, or when its side's list
    /// has one after the last entry (`List::closed_by`).
    Entry(Range<usize>),
}

/// The indentation a lead ends with: what follows its last line break.
pub(super) fn indentation(text: Option<&str>) -> Option<&str> {
    text?.rsplit('\n').next()
}

/// Whether `inner` lies within `outer`.
pub(super) fn encloses(outer: &Range<usize>, inner: &Range<usize>) -> bool {
    outer.start <= inner.start && inner.end <= outer.end
}

/// A value for every byte of a side, worked out once for each span between
/// the bytes where one of a set of ranges starts or ends, since the same
/// ranges cover every byte of a span. Rendering asks for a value on every
/// changed line, so one lookup can't afford to try every range.
pub(super) struct Spans<T> {
    /// Where each span starts, ascending.
    starts: Vec<usize>,
    values: Vec<T>,
}

impl<T: Copy + Default> Spans<T> {
    /// `value` works out a span's value from the keys of the ranges that
    /// cover it, ascending. Bytes no range covers get the default.
    pub(super) fn new<K: Ord + Copy>(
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

    pub(super) fn at(&self, at: usize) -> T {
        self.starts
            .partition_point(|&start| start <= at)
            .checked_sub(1)
            .and_then(|span| self.values.get(span).copied())
            .unwrap_or_default()
    }

    /// The value of each span that `range` touches.
    pub(super) fn over(&self, range: &Range<usize>) -> impl Iterator<Item = T> {
        let first = self.starts.partition_point(|&start| start <= range.start);
        let end = self.starts.partition_point(|&start| start < range.end);
        self.values
            .get(first.saturating_sub(1)..end)
            .unwrap_or_default()
            .iter()
            .copied()
    }
}

/// The shapes of an entity on both sides (the file for `None`). A statement
/// opens into its members on both sides or on neither: one that comes, goes
/// or turns into its only member stages as one, with what is in it.
pub(super) fn shapes(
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
