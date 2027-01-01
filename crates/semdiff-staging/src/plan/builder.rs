//! Which items of the two sides go together, and the edits that turn one into
//! the other.

use std::borrow::Cow;
use std::cell::OnceCell;
use std::ops::Range;

use anyhow::{Context, Result, bail};
use similar::{Algorithm, DiffTag, capture_diff_slices};

use crate::line_diff::LineChanges;
use crate::model::{LineRange, Side, Sides};
use crate::pairing::BlockHeader;
use crate::plan::compose::{Bases, Container, EditId, Frame, Part, Piece, Unit};
use crate::plan::side_tree::{
    FrameLines, Item, ItemKind, List, Shape, SideTree, encloses, indentation,
};
use crate::token_diff::{has_word, like_pairs, shared_ends};
use semdiff_lang_api::extract::indent_before;
use semdiff_lang_api::{FastMap, FastSet};

/// A range of the old side and one of the new.
type OldAndNew = (Range<usize>, Range<usize>);

/// What aligns two items: statements by their text, entities by their pairing.
/// An entity that moved, or exists on one side only, gets a key per side, so
/// it is never "equal".
#[derive(PartialEq, Eq, Hash, PartialOrd, Ord, Clone, Copy)]
enum Key<'a> {
    Statement(&'a str),
    Pair(usize),
    Moved { pair: usize, side: Side },
    Alone { index: usize, side: Side },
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
    /// The line break after an entity whose lead has an edit already.
    LineBreak(OldAndNew),
}

/// Gives the part at `index` its edit, or its trail one when it has that.
fn set_edit(parts: &mut [Part], index: usize, to: EditId) {
    match parts.get_mut(index) {
        Some(Part::Entity {
            edit: Some(_),
            trail_edit,
            ..
        }) => *trail_edit = Some(to),
        Some(Part::Statement { edit, .. } | Part::Entity { edit, .. }) => *edit = Some(to),
        _ => {}
    }
}

fn last_edit(parts: &[Part]) -> Option<EditId> {
    match parts.last()? {
        Part::Statement { edit, .. } | Part::Entity { edit, .. } => *edit,
        Part::Region(pieces) => pieces.last().map(Piece::edit),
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

pub(super) struct Builder<'s> {
    pub(super) old: &'s SideTree,
    pub(super) new: &'s SideTree,
    pub(super) pair_of_old: FastMap<usize, usize>,
    pub(super) pair_of_new: FastMap<usize, usize>,
    pub(super) moved: FastSet<usize>,
    /// The pairs in place that have an entity around them on one side only.
    pub(super) rewrapped: FastSet<usize>,
    /// The id of each pair's entity (the new side's).
    pub(super) pair_ids: Vec<String>,
    pub(super) owners: Vec<String>,
    pub(super) placements: FastMap<usize, EditId>,
    /// The edit for the layout in front of a pair's entity (data formats).
    pub(super) leads: FastMap<usize, EditId>,
    pub(super) module: String,
    /// Whitespace changes between entities nested in an entity, which the
    /// module entity (the file's root) owns. Those between top-level entities
    /// go straight into the root's units.
    pub(super) nested_orphans: Vec<Unit>,
    /// The bases of the container being built.
    pub(super) bases: Option<Bases>,
    /// The edit that moves the container being built, when it moved.
    pub(super) relocation: Option<EditId>,
    pub(super) requires: Vec<(EditId, EditId)>,
    /// The lines git's diff of the file changes, computed on demand and
    /// handed to `StagePlan` so `FileLines` can reuse it.
    pub(super) line_changes: OnceCell<LineChanges>,
}

impl Builder<'_> {
    fn edit(&mut self, owner: &str) -> EditId {
        self.owners.push(owner.to_owned());
        self.owners.len() - 1
    }

    fn line_changes(&self) -> &LineChanges {
        self.line_changes
            .get_or_init(|| LineChanges::between(self.old.text(), self.new.text()))
    }

    /// Whether git's diff of the file pairs the lines `old` spans with those
    /// `new` spans, unchanged, one by one.
    fn git_pairs(&self, old: &Range<usize>, new: &Range<usize>) -> bool {
        let line_changes = self.line_changes();
        let lines = |tree: &SideTree, range: &Range<usize>| {
            tree.parsed
                .as_ref()
                .filter(|_| !range.is_empty())
                .map(|parsed| parsed.line_of(range.start)..=parsed.line_of(range.end - 1))
        };
        match (lines(self.old, old), lines(self.new, new)) {
            (Some(old_lines), Some(new_lines)) => {
                old_lines.clone().count() == new_lines.clone().count()
                    && old_lines.zip(new_lines).all(|(old_line, new_line)| {
                        line_changes.other_of_unchanged(Side::Old, old_line) == Some(new_line)
                    })
            }
            (old_lines, new_lines) => old_lines.is_none() && new_lines.is_none(),
        }
    }

    fn same(&self, old: &Range<usize>, new: &Range<usize>) -> bool {
        self.rebased_old(old) == self.new.text_of(new)
    }

    /// Whether the trails `old` and `new` differ only in the line break that
    /// one of them lacks, as the last item of its side.
    fn only_line_break_differs(&self, old: &Range<usize>, new: &Range<usize>) -> bool {
        let (old_text, new_text) = (self.old.text_of(old), self.new.text_of(new));
        match (
            old_text.strip_suffix(self.old.line_break),
            new_text.strip_suffix(self.new.line_break),
        ) {
            (Some(old_line), None) => old_line == new_text,
            (None, Some(new_line)) => old_text == new_line,
            _ => false,
        }
    }

    /// The old text of `old` at the new indentation of the container being
    /// built, when that moved to one.
    fn rebased_old(&self, old: &Range<usize>) -> Cow<'_, str> {
        let old_text = self.old.text_of(old);
        match &self.bases {
            Some(bases) => {
                let at_line_start =
                    old.start == 0 || self.old.text().get(old.start - 1..old.start) == Some("\n");
                Cow::Owned(bases.rebase(old_text, Side::Old, at_line_start))
            }
            None => Cow::Borrowed(old_text),
        }
    }

    pub(super) fn tree(&self, side: Side) -> &SideTree {
        side.pick(self.old, self.new)
    }

    pub(super) fn pair_of(&self, side: Side, index: usize) -> Option<usize> {
        side.pick(&self.pair_of_old, &self.pair_of_new)
            .get(&index)
            .copied()
    }

    pub(super) fn placement(&mut self, pair: usize) -> EditId {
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
    pub(super) fn container(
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
        let mut parts = self.align(owner, &old, &new, &mut units, is_root, closing)?;
        self.tie_block_ends(&mut parts, &mut units, &old.items, &new.items);
        self.tie_joining_comments(&parts, &old.items);
        self.tie_groups(owner, &mut parts, &mut units, &old.groups, &new.groups);
        self.tie_tags(owner, &mut parts, &mut units, &old.items, &new.items);
        // Tags that move are a new nesting, not a move: `tie_tags` keeps an
        // element's tags and neighbours together.
        if self.old.language.info().tag_kinds.is_none() {
            self.tie_moves(owner, &mut parts, &mut units);
        }
        if let Some(header) = own_header {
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

    /// An entity that is deleted or moves away leaves the comments above it
    /// right above the entity below it. In the index they would then be that
    /// entity's, with nothing to tell them from its own, so those that change
    /// too stage with it. `tie_moves` makes both ends of a comment that moved
    /// one edit, so it moves whole.
    fn tie_joining_comments(&mut self, parts: &[Part], old_items: &[Item]) {
        // By where the item's slot starts: its edit, and whether it goes.
        let changed: FastMap<usize, (EditId, bool)> = region_pieces_of(parts)
            .filter_map(|piece| match piece {
                Piece::Statement {
                    old: Some(old),
                    new,
                    edit,
                } => Some((old.start, (*edit, new.is_none()))),
                Piece::Entity {
                    text,
                    edit,
                    side: Side::Old,
                    ..
                } => Some((text.start, (*edit, true))),
                _ => None,
            })
            .collect();
        let new_leads: FastMap<usize, &Range<usize>> = parts
            .iter()
            .filter_map(|part| match part {
                Part::Entity {
                    old_lead, new_lead, ..
                } => Some((old_lead.start, new_lead)),
                _ => None,
            })
            .collect();
        let tree = self.old;
        let has_blank_line = |item: &Item| {
            tree.blank_lines(&(item.slot.start..item.core.start))
                .is_some()
        };
        for (index, pair) in old_items.windows(2).enumerate() {
            let [gone, below] = pair else {
                continue;
            };
            let entities = [gone, below]
                .iter()
                .all(|item| matches!(item.kind, ItemKind::Entity(_)));
            let Some(&(edit, true)) = changed.get(&gone.slot.start).filter(|_| entities) else {
                continue;
            };
            // The blank line can go with a change of the entity below.
            let stays_apart = has_blank_line(below)
                && new_leads
                    .get(&below.slot.start)
                    .is_none_or(|lead| self.new.blank_lines(lead).is_some());
            if stays_apart {
                continue;
            }
            let comments = old_items
                .get(..index)
                .unwrap_or_default()
                .iter()
                .rev()
                .take_while(|item| {
                    item.kind.is_comment(tree.language)
                        && indent_before(tree.text(), item.core.start).is_some()
                });
            for comment in comments {
                let change = changed.get(&comment.slot.start);
                if let Some(&(comment_edit, _)) = change {
                    self.requires.push((edit, comment_edit));
                }
                // One that goes takes the blank line above it along.
                let goes = change.is_some_and(|&(_, goes)| goes);
                if !goes && has_blank_line(comment) {
                    break;
                }
            }
        }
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
        for (side, groups) in [(Side::Old, old_groups), (Side::New, new_groups)] {
            for group in groups {
                let mut fragments = Vec::new();
                let mut members = Vec::new();
                let mut one_sided = false;
                for piece in region_pieces_of(parts) {
                    match piece {
                        Piece::Statement { old, new, edit } => {
                            let (own, other) = side.pick((old, new), (new, old));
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
                            side: piece_side,
                            ..
                        } => {
                            if *piece_side == side && overlaps(&(text.start..trail.end), group) {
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

    /// In a language with `LanguageInfo::tag_kinds`, makes changed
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
        let Some([opening, closing]) = language.info().tag_kinds else {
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
        for (side, items) in [(Side::Old, old_items), (Side::New, new_items)] {
            let edit_of = |item: &Item| {
                region_pieces_of(parts).find_map(|piece| match piece {
                    Piece::Statement { old, new, edit } => {
                        let range = side.pick(old, new);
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
                            let range = side.pick(old, new);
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
        let mut ends: FastMap<String, Sides<Vec<(At, EditId)>>> = FastMap::default();
        for (part_index, part) in parts.iter().enumerate() {
            let Part::Region(pieces) = part else {
                continue;
            };
            for (piece_index, piece) in pieces.iter().enumerate() {
                let (range, side, edit) = match piece {
                    Piece::Statement {
                        old: Some(old),
                        new: None,
                        edit,
                    } => (old, Side::Old, *edit),
                    Piece::Statement {
                        old: None,
                        new: Some(new),
                        edit,
                    } => (new, Side::New, *edit),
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
                    .tree(side)
                    .text_of(range)
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
                if text.is_empty() {
                    continue;
                }
                ends.entry(text)
                    .or_default()
                    .get_mut(side)
                    .push(((part_index, piece_index), edit));
            }
        }
        // Each move's ends, by where its new end is.
        let mut moves: Vec<[(At, EditId); 2]> = ends
            .into_values()
            .filter_map(|ends| match (ends.old.as_slice(), ends.new.as_slice()) {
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
        for unit in units {
            unit.moved |= moves
                .iter()
                .any(|[(_, old), (_, new)]| [*old, *new].contains(&unit.edit));
        }
    }

    /// A statement that git's diff keeps, in the text of an entity that is on
    /// one side only (a paragraph that got a heading above it): one of the
    /// two changes alone would leave the statement twice or not at all.
    ///
    /// A section of prose has no end of its own, so a new or moved heading
    /// takes the paragraphs below it from whichever section they were in:
    /// `containers` are all of the file's then, else one.
    pub(super) fn tie_kept_statements(&mut self, containers: &[Container]) {
        let mut pieces = Vec::new();
        let mut sections = Vec::new();
        for (container, piece) in containers
            .iter()
            .enumerate()
            .flat_map(|(index, container)| {
                region_pieces_of(&container.parts).map(move |piece| (index, piece))
            })
        {
            let (side, range, edit) = match piece {
                Piece::Statement {
                    old: Some(range),
                    new: None,
                    edit,
                } => (Side::Old, range.clone(), *edit),
                Piece::Statement {
                    old: None,
                    new: Some(range),
                    edit,
                } => (Side::New, range.clone(), *edit),
                Piece::Entity {
                    text,
                    trail,
                    edit,
                    side,
                    ..
                } => (*side, text.start..trail.end, *edit),
                Piece::Statement { .. } => continue,
            };
            let Some(lines) = self.tree(side).lines(std::slice::from_ref(&range)) else {
                continue;
            };
            let owner = containers.get(container).map(|container| &container.owner);
            let is_own = self.owners.get(edit) == owner;
            if !is_own && self.starts_section(side, lines.start_line) {
                sections.push((side, lines.start_line, edit));
            }
            if matches!(piece, Piece::Statement { .. }) {
                pieces.push((side, lines, edit, is_own.then_some(container)));
            }
        }
        let mut ties = Vec::new();
        for (own_side, lines, statement, container) in &pieces {
            let Some(kept) = container.and_then(|_| self.kept_lines(*own_side, *lines)) else {
                continue;
            };
            let side = own_side.other();
            for (_, holder_lines, holder, within) in
                pieces.iter().filter(|(other, lines, _, within)| {
                    *other == side
                        && within != container
                        && lines.start_line <= kept.start_line
                        && kept.end_line <= lines.end_line
                })
            {
                ties.extend([(*statement, *holder), (*holder, *statement)]);
                // A section that moved takes the statement where it goes. The
                // container of a pair comes after the root's.
                let moved = within
                    .and_then(|container| container.checked_sub(1))
                    .and_then(|pair| self.placements.get(&pair));
                ties.extend(
                    moved
                        .into_iter()
                        .flat_map(|&moved| [(*holder, moved), (moved, *holder)]),
                );
                // Without the holder's heading, the statement is part of the
                // section above that comes or goes with it.
                let changed_from = self.changed_from(side, holder_lines.start_line);
                ties.extend(
                    sections
                        .iter()
                        .filter(|(other, line, edit)| {
                            *other == side
                                && edit != holder
                                && (changed_from..holder_lines.start_line).contains(line)
                        })
                        .map(|&(_, _, above)| side.pick((*holder, above), (above, *holder))),
                );
            }
        }
        self.requires.extend(ties);
    }

    /// The first of the lines right above `line` that git's diff changes,
    /// blank ones aside; `line` when there are none.
    fn changed_from(&self, side: Side, line: usize) -> usize {
        let line_changes = self.line_changes();
        let lines: Vec<&str> = self
            .tree(side)
            .text()
            .lines()
            .take(line.saturating_sub(1))
            .collect();
        (1..line)
            .rev()
            .zip(lines.iter().rev())
            .take_while(|(line, text)| {
                text.trim().is_empty() || line_changes.other_of_unchanged(side, *line).is_none()
            })
            .last()
            .map_or(line, |(line, _)| line)
    }

    /// The lines of the other side that `lines` are, when git's diff keeps
    /// them all.
    fn kept_lines(&self, side: Side, lines: LineRange) -> Option<LineRange> {
        let line_changes = self.line_changes();
        let mut kept = lines
            .inclusive()
            .map(|line| line_changes.other_of_unchanged(side, line));
        let start_line = kept.next()??;
        let end_line = kept.try_fold(start_line, |_, line| line)?;
        Some(LineRange {
            start_line,
            end_line,
        })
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
    /// (`{\n // y\n x\n }`), which have no place on the joined line. When
    /// `header` moves the entity, they are part of the move, which has no
    /// lines of its own.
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
                            side,
                            ..
                        } => {
                            let range = Some(text.start..trail.end);
                            let (old, new) = match side {
                                Side::Old => (range, None),
                                Side::New => (None, range),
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
        let reaches = |lines_of: fn(&Item) -> &Option<Range<usize>>, lines: &FrameLines| {
            let head_reach = items
                .iter()
                .filter(|item| on_head(item))
                .filter_map(|item| lines_of(item).as_ref())
                .map(|range| range.end)
                .max()
                .map(|end| lines.body.start..end);
            let tail_reach = items
                .iter()
                .filter(|item| on_tail(item))
                .filter_map(|item| lines_of(item).as_ref())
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
            self.take_orphan(edit, owner);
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
        if self.relocation == Some(header) {
            units.retain(|unit| unit.edit != header);
        }
    }

    /// Gives `edit` to `owner` when it is whitespace of the module entity with
    /// no line to show it on, which staging the module could not explain.
    fn take_orphan(&mut self, edit: EditId, owner: &str) {
        let orphan = self
            .nested_orphans
            .iter()
            .position(|unit| unit.edit == edit && unit.old.is_empty() && unit.new.is_empty());
        if let Some(orphan) = orphan
            && let Some(edit_owner) = self.owners.get_mut(edit)
        {
            self.nested_orphans.remove(orphan);
            owner.clone_into(edit_owner);
        }
    }

    /// Makes the `merged` edits one with `into`: the parts and requirements
    /// that name them name `into`, and their units join its unit.
    pub(super) fn merge_edits(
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
    fn key<'t>(&self, item: &Item, core: &'t str, side: Side) -> Key<'t> {
        match item.kind {
            ItemKind::Statement(_) => Key::Statement(core),
            ItemKind::Entity(index) => match self.pair_of(side, index) {
                Some(pair) if self.moved.contains(&pair) => Key::Moved { pair, side },
                Some(pair) => Key::Pair(pair),
                None => Key::Alone { index, side },
            },
        }
    }

    /// The parts that the items of `old` and `new` make. `closing` is the edit
    /// of the end of what holds them, when only one side has one.
    fn align(
        &mut self,
        owner: &str,
        old: &Shape,
        new: &Shape,
        units: &mut Vec<Unit>,
        is_root: bool,
        closing: Option<EditId>,
    ) -> Result<Vec<Part>> {
        let (old_items, new_items) = (old.items.as_slice(), new.items.as_slice());
        let (old_text, new_text) = (self.old.text(), self.new.text());
        // A statement only reindented is the same statement: its new
        // indentation is its own change. Not where indentation is syntax.
        let reindents = self.old.language.info().indented_block.is_none();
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
            .map(|(item, core)| self.key(item, core, Side::Old))
            .collect();
        let new_keys: Vec<Key> = new_items
            .iter()
            .zip(&new_cores)
            .map(|(item, core)| self.key(item, core, Side::New))
            .collect();
        let mut parts = Vec::new();
        // The change of the item directly before, which an entity whose
        // leading whitespace changed rides along with.
        let mut open_edit: Option<EditId> = None;
        // An unchanged item whose line break has no edit yet, waiting for the
        // change after it: an item that comes or goes behind the last
        // statement of a Python block gives that statement its line break.
        // With the last line of the item on each side, when it gained or lost
        // a separator there.
        let mut pending: Option<(usize, Own, Option<OldAndNew>)> = None;

        // The entity pairing keeps in place that an item is or holds.
        let staying = |items: &[Item], tree: &SideTree, side: Side| -> Vec<Option<usize>> {
            items
                .iter()
                .map(|item| match item.kind {
                    ItemKind::Entity(index) => Some(index),
                    ItemKind::Statement(_) => tree.held_by(&item.slot).next(),
                })
                .map(|index| {
                    self.pair_of(side, index?)
                        .filter(|pair| !self.moved.contains(pair))
                })
                .collect()
        };
        let mut alignment = anchored_alignment(
            (&old_keys, &staying(old_items, self.old, Side::Old)),
            (&new_keys, &staying(new_items, self.new, Side::New)),
        );
        if let Some(tags) = self.old.language.info().tag_kinds {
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
                    // Only the start of the file needs no line break in front
                    // of what is there, and prose has it in the lead.
                    let opens_file_once = self.old.language.info().is_prose
                        && (old_lead.start == 0) != (new_lead.start == 0);
                    let lead_differs = opens_file_once || !self.same(&old_lead, &new_lead);
                    // The separator that follows a list's last entry comes or
                    // goes with the change after the entry that gets it.
                    let closes =
                        |shape: &Shape, item: &Item| shape.list.closed_by == Some(item.slot.start);
                    let closing_separator_changed = old.list.closed_by.is_some()
                        != new.list.closed_by.is_some()
                        && closes(old, old_item) != closes(new, new_item);
                    let trail_differs =
                        closing_separator_changed || !self.same(&old_trail, &new_trail);
                    let separator_changed = old_text.get(old_trail.clone()).map(str::trim)
                        != new_text.get(new_trail.clone()).map(str::trim);
                    let closing = closing.filter(|_| {
                        old_index + 1 == old_items.len() && new_index + 1 == new_items.len()
                    });
                    // The end of an entity's last line, changed along with
                    // its lead, is lines away from it: a change of its own.
                    let trail_apart = matches!(old_item.kind, ItemKind::Entity(_))
                        && !self.old.language.info().is_data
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
                            let pair = self.pair_of(Side::New, new_index).context("unpaired")?;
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
                                (!language.info().is_data || language.info().is_prose)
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
                    let trail_edit = if !trail_apart {
                        None
                    } else if closing.is_some() {
                        closing
                    } else {
                        let trail = (old_trail.clone(), new_trail.clone());
                        if self.only_line_break_differs(&old_trail, &new_trail) {
                            pending = Some((parts.len(), Own::LineBreak(trail), None));
                            None
                        } else {
                            Some(self.orphan_whitespace(None, Some(trail), units, is_root))
                        }
                    };
                    open_edit = None;
                    parts.push(match (old_item.kind, new_item.kind) {
                        (ItemKind::Entity(_), ItemKind::Entity(new_index)) => Part::Entity {
                            old_lead,
                            new_lead,
                            old_trail,
                            new_trail,
                            edit,
                            trail_edit,
                            child: self.pair_of(Side::New, new_index).context("unpaired")? + 1,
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
        let likes = like_statements(old_keys, new_keys, (&[], &[]));
        let lines = |tree: &SideTree, item: &Item| -> Option<Vec<String>> {
            matches!(item.kind, ItemKind::Statement(_)).then(|| {
                tree.text_of(&item.core)
                    .lines()
                    .map(|line| line.trim().to_owned())
                    .collect()
            })
        };
        let language = self.old.language;
        // A statement with a body of statements: `if`, a loop, `try`, a block.
        let is_block = |item: &Item| {
            item.kind
                .statement_name(language)
                .is_some_and(|name| language.is_block_statement(name))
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
        let with_comment = |tree: &SideTree, items: &[Item], wrapper: usize| {
            let above = wrapper
                .checked_sub(1)
                .and_then(|index| items.get(index))
                .zip(items.get(wrapper))
                .filter(|(comment, wrapper)| {
                    is_comment(comment)
                        && tree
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
        let old_headers: Vec<_> = region_old
            .iter()
            .map(|item| self.old.block_header(item))
            .collect();
        let new_headers: Vec<_> = region_new
            .iter()
            .map(|item| self.new.block_header(item))
            .collect();
        let mut likes = like_statements(old_keys, new_keys, (&old_headers, &new_headers))
            .into_iter()
            .peekable();
        let is_statement = |item: &Item| matches!(item.kind, ItemKind::Statement(_));
        let sections = Sides::of(|side| {
            side.pick(region_old, region_new)
                .iter()
                .map(|item| matches!(item.kind, ItemKind::Entity(entity) if self.is_section(side, entity)))
                .collect::<Vec<_>>()
        });
        let starts_section =
            |side: Side, index: usize| sections.get(side).get(index).is_some_and(|&is| is);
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
                (Some(old), Some(_))
                    if mismatched_block_headers(
                        old_headers.get(old_next).and_then(Option::as_ref),
                        new_headers.get(new_next).and_then(Option::as_ref),
                    ) =>
                {
                    (Some(old), None)
                }
                // The paragraphs of a section come before the sections in it
                // on either side: one below a section of the other side
                // would become part of that.
                (Some(_), Some(new))
                    if starts_section(Side::Old, old_next) && is_statement(new) =>
                {
                    (None, Some(new))
                }
                (Some(old), Some(_))
                    if is_statement(old) && starts_section(Side::New, new_next) =>
                {
                    (Some(old), None)
                }
                items => items,
            };
            match (old_item, new_item) {
                (None, None) => break,
                (Some(item), _) if matches!(item.kind, ItemKind::Entity(_)) => {
                    for piece in self.entity_pieces(item, Side::Old)? {
                        push_piece(parts, piece);
                    }
                    old_next += 1;
                }
                (_, Some(item)) if matches!(item.kind, ItemKind::Entity(_)) => {
                    for piece in self.entity_pieces(item, Side::New)? {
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

    /// Whether an entity is a part of a prose document under a heading, which
    /// takes in the paragraphs below it. Front matter is not.
    fn is_section(&self, side: Side, entity: usize) -> bool {
        let tree = self.tree(side);
        tree.language.info().is_prose && matches!(tree.shape(Some(entity), false), Ok(Some(_)))
    }

    fn starts_section(&self, side: Side, line: usize) -> bool {
        self.tree(side)
            .entities()
            .binary_search_by_key(&line, |entity| entity.span.start_line)
            .is_ok_and(|entity| self.is_section(side, entity))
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
        let holds_entity = |tree: &SideTree, item: &Item| tree.held_by(&item.slot).next().is_some();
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
        let (prefix, suffix) = shared_ends(old_text, new_text);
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
        let shape = |tree: &SideTree, item: &Item, block| {
            let body = tree.language.declaration_parts(block)?;
            tree.shape_of(item.slot.clone(), body, Vec::new(), true, false)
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
        let own_lines = |tree: &SideTree, shape: &Shape| {
            shape
                .items
                .iter()
                .all(|item| tree.text_of(&item.slot).ends_with('\n'))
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
        let mut inner = self.align(owner, &old_shape, &new_shape, units, false, None)?;
        self.tie_block_ends(&mut inner, units, &old_shape.items, &new_shape.items);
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
                if self.old.language.info().is_data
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
            Own::LineBreak(trail) => self.orphan_whitespace(None, Some(trail), units, is_root),
        }
    }

    fn entity_pieces(&mut self, item: &Item, side: Side) -> Result<Vec<Piece>> {
        let ItemKind::Entity(index) = item.kind else {
            bail!("not an entity");
        };
        if let Some(pair) = self.pair_of(side, index) {
            return Ok(vec![self.placed_piece(item, pair, side)]);
        }
        let id = self
            .tree(side)
            .entities()
            .get(index)
            .context("entity")?
            .id
            .clone();
        let edit = self.edit(&id);
        let members = self.moved_members(index, side)?;
        let own_code = self
            .tree(side)
            .code_outside(item, members.iter().map(|(member, _)| member));
        // The members that moved out of (or into) an entity found on one side
        // only go where their own move puts them; the entity keeps the rest.
        let mut pieces = Vec::new();
        let mut text_from = item.slot.start;
        let own_text = |pieces: &mut Vec<Piece>, range: Range<usize>| {
            if !range.is_empty() {
                pieces.push(Piece::Statement {
                    old: (side == Side::Old).then(|| range.clone()),
                    new: (side == Side::New).then_some(range),
                    edit,
                });
            }
        };
        for (member, pair) in members {
            own_text(&mut pieces, text_from..member.slot.start);
            text_from = member.slot.end;
            let piece = self.placed_piece(&member, pair, side);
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
            // Without the member, a line that it shares with the entity is on
            // neither side (`class Tax { }`).
            if self.tree(side).shares_line(&member, &own_code) {
                self.requires
                    .extend([(edit, piece.edit()), (piece.edit(), edit)]);
                pieces.push(piece);
                continue;
            }
            // A member left without the entity that encloses it is code out
            // of place (a method outside its class): the entity is deleted
            // only after the member left, the member placed in it only once
            // it is added.
            self.requires
                .push(side.pick((edit, piece.edit()), (piece.edit(), edit)));
            pieces.push(piece);
        }
        own_text(&mut pieces, text_from..item.slot.end);
        Ok(pieces)
    }

    /// An entity of a pair, which a move takes out of or puts into place.
    fn placed_piece(&mut self, item: &Item, pair: usize, side: Side) -> Piece {
        Piece::Entity {
            text: item.slot.start..item.core.start,
            trail: item.core.end..item.slot.end,
            child: Some(pair + 1),
            edit: self.placement(pair),
            side,
        }
    }

    /// The members of an entity found on one side only that have a pair
    /// elsewhere, in order, looking into members that are on one side too.
    /// A loop with a stack of its own, not recursion: entities can nest
    /// deeper than a thread's stack holds frames.
    fn moved_members(&self, index: usize, side: Side) -> Result<Vec<(Item, usize)>> {
        let items_of = |index| -> Result<Option<_>> {
            let shape = self.tree(side).shape(Some(index), false)?;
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
            match self.pair_of(side, child) {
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
        let line_end = |tree: &SideTree, trail: &Range<usize>| {
            tree.text_of(trail).split('\n').next().map(str::to_owned)
        };
        let trail = trail.filter(|(old, new)| line_end(self.old, old) != line_end(self.new, new));
        let lines = |tree: &SideTree, side: Side| -> Vec<_> {
            let pick = |(old, new): &OldAndNew| side.pick(old, new).clone();
            let lead = lead.as_ref().and_then(|lead| tree.blank_lines(&pick(lead)));
            lead.into_iter().chain(trail.as_ref().map(pick)).collect()
        };
        let unit = Unit::statements(
            edit,
            lines(self.old, Side::Old),
            lines(self.new, Side::New),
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

/// The alignment of two sides' items. Those that are or hold an entity that
/// pairing keeps in place (`staying`) anchor it, so a statement that moved past
/// one is the statement's change, as pairing sees it, not the entity's;
/// statements align between anchors.
fn anchored_alignment<'a>(
    (old_keys, old_staying): (&[Key<'a>], &[Option<usize>]),
    (new_keys, new_staying): (&[Key<'a>], &[Option<usize>]),
) -> Vec<(DiffTag, Range<usize>, Range<usize>)> {
    // The places of the items that can anchor, and what has to match there.
    type Candidates<'a> = (Vec<usize>, Vec<(Key<'a>, usize)>);
    let candidates = |keys: &[Key<'a>], staying: &[Option<usize>]| -> Candidates<'a> {
        keys.iter()
            .zip(staying)
            .enumerate()
            .filter_map(|(index, (&key, &pair))| Some((index, (key, pair?))))
            .unzip()
    };
    let (old_pairs, old_pair_keys) = candidates(old_keys, old_staying);
    let (new_pairs, new_pair_keys) = candidates(new_keys, new_staying);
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
                like_statements(old_gap, new_gap, (&[], &[]))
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

type BlockHeaders<'t> = [Option<BlockHeader<'t>>];

/// Whether two block statements of the same kind have disjoint non-bare
/// headers (such as `if (sale)` vs `if (member)` — sharing no condition words
/// after the leading keyword), so positional pairing should not merge them
/// into a single replacement.
fn mismatched_block_headers(old: Option<&BlockHeader<'_>>, new: Option<&BlockHeader<'_>>) -> bool {
    fn words_of<'a>(leaves: &[&'a str]) -> Vec<&'a str> {
        leaves
            .iter()
            .copied()
            .filter(|leaf| has_word(leaf))
            .collect()
    }
    old.zip(new).is_some_and(|(old, new)| {
        if old.0 != new.0 {
            return false;
        }
        let (old_words, new_words) = (words_of(&old.1), words_of(&new.1));
        if old_words.len() <= 1 || new_words.len() <= 1 {
            return false;
        }
        shared_words(
            old_words.get(1..).unwrap_or_default(),
            new_words.get(1..).unwrap_or_default(),
        ) == 0
    })
}

/// Which statements of a region are the same statement changed, in order: the
/// ones that keep more than half of their lines, or their opening line and
/// another line that says something. A statement whose inner lines went to
/// another (an argument extracted into a variable) is still the statement
/// that opens the same way, which outranks the one that took the lines. A
/// `try {` that keeps nothing else is another block, which may wrap the
/// statements around it.
fn like_statements<'t>(
    old_keys: &[Key<'t>],
    new_keys: &[Key<'t>],
    (old_headers, new_headers): (&BlockHeaders<'t>, &BlockHeaders<'t>),
) -> Vec<(usize, usize)> {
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
        let (old_header, new_header) = (
            old_headers.get(old).and_then(Option::as_ref),
            new_headers.get(new).and_then(Option::as_ref),
        );
        let same_header = match (old_header, new_header) {
            (Some(old_header), Some(new_header)) => old_header == new_header,
            (None, None) => old_opening.is_some() && old_opening == new_opening,
            _ => false,
        };
        let non_bare_header = match old_header {
            Some((_, leaves)) => leaves.iter().filter(|leaf| has_word(leaf)).count() > 1,
            None => old_opening.is_some_and(|opening| words(opening).count() > 1),
        };
        let (shared, inner) = shared.get(&(old, new)).copied().unwrap_or_default();
        if same_header {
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
            // A block whose body was emptied or filled keeps the same header
            // and closing line; a bare keyword like `try {` may be a wrapper.
            let one_empty = old_inner.get(old).is_some_and(Vec::is_empty)
                || new_inner.get(new).is_some_and(Vec::is_empty);
            if one_empty && shared >= 2 && non_bare_header {
                return Some(opening_bonus as f64);
            }
        }
        if old_count == 1 && new_count == 1 {
            return like_lines(old_keys.get(old)?, new_keys.get(new)?);
        }
        (4 * shared > old_count + new_count).then_some(shared as f64)
    };
    like_pairs(old_keys.len(), new_keys.len(), score)
}
