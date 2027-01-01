//! The text of a file with only the selected edits applied.

use std::ops::Range;

use crate::model::{Side, Sides, UnitKind};
use crate::plan::StagePlan;
use crate::plan::side_tree::{List, ListItem, SideTree, Spans, encloses};
use semdiff_lang_api::{FastMap, FastSet};

pub(super) type EditId = usize;

pub(super) enum Part {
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

pub(super) enum Piece {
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
        side: Side,
    },
}

impl Part {
    /// The edits that place or change the part's items.
    pub(super) fn edits(&self) -> Vec<EditId> {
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
    pub(super) fn edit(&self) -> EditId {
        match self {
            Self::Statement { edit, .. } | Self::Entity { edit, .. } => *edit,
        }
    }
}

pub(super) struct Unit {
    pub(super) place: UnitPlace,
    pub(super) edit: EditId,
    pub(super) old: Vec<Range<usize>>,
    pub(super) new: Vec<Range<usize>>,
    /// Also of a header that shares its line with the body (`fn a() { b() }`).
    pub(super) statement_kinds: Vec<u16>,
    /// Holds both ends of a statement that moved.
    pub(super) moved: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum UnitPlace {
    Header,
    /// Moves the entity: no lines of its own, its header row stands for it.
    Move,
    Statements,
}

impl Unit {
    pub(super) fn header(edit: EditId, old: Range<usize>, new: Range<usize>) -> Self {
        Self {
            place: UnitPlace::Header,
            edit,
            old: vec![old],
            new: vec![new],
            statement_kinds: Vec::new(),
            moved: false,
        }
    }

    pub(super) fn statements(
        edit: EditId,
        old: Vec<Range<usize>>,
        new: Vec<Range<usize>>,
        statement_kinds: Vec<u16>,
    ) -> Self {
        Self {
            place: UnitPlace::Statements,
            edit,
            old,
            new,
            statement_kinds,
            moved: false,
        }
    }

    pub(super) fn kind(&self) -> UnitKind {
        match self.place {
            UnitPlace::Header | UnitPlace::Move => UnitKind::Header,
            UnitPlace::Statements => UnitKind::Statements,
        }
    }

    pub(super) fn moves(&self) -> bool {
        self.place == UnitPlace::Move
    }
}

/// What a container takes from one side of the file.
pub(super) struct Frame {
    pub(super) span: Range<usize>,
    pub(super) head: Range<usize>,
    /// What of the head its header edit stages: the rest of its last line
    /// goes with the child that shares it.
    pub(super) edited_head: Range<usize>,
    pub(super) tail: Range<usize>,
    /// See `Shape::list`.
    pub(super) list: List,
}

pub(super) struct Container {
    pub(super) owner: String,
    pub(super) old: Frame,
    pub(super) new: Frame,
    pub(super) header: Option<EditId>,
    /// Which of the frame's head and tail the header edit puts in or out: a
    /// relocation puts both, another edit only what it changes. The rest go
    /// with placing the container.
    pub(super) head_changed: bool,
    pub(super) tail_changed: bool,
    pub(super) parts: Vec<Part>,
    pub(super) units: Vec<Unit>,
    pub(super) bases: Option<Bases>,
}

impl Container {
    /// The edits of the statements of a side that hold `span`.
    pub(super) fn statement_edits(&self, side: Side, span: &Range<usize>) -> FastSet<EditId> {
        self.statement_pieces()
            .filter(|(old, new, _)| {
                side.pick(old, new)
                    .is_some_and(|range| encloses(range, span))
            })
            .map(|(_, _, edit)| edit)
            .collect()
    }

    fn frame(&self, side: Side) -> &Frame {
        side.pick(&self.old, &self.new)
    }

    /// Each changed statement's old and new range, with its edit.
    pub(super) fn statement_pieces(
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

/// What precedes `start` on its line, when that is only indentation.
fn base(tree: &SideTree, start: usize) -> Option<String> {
    let text = tree.text_of(&(0..start));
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
pub(super) struct Bases {
    pub(super) old: String,
    pub(super) new: String,
}

impl Bases {
    pub(super) fn of(
        old: &SideTree,
        new: &SideTree,
        old_start: usize,
        new_start: usize,
    ) -> Option<Self> {
        let base = |tree: &SideTree, start: usize| base(tree, start).unwrap_or_default();
        let bases = Self {
            old: base(old, old_start),
            new: base(new, new_start),
        };
        (bases.old != bases.new).then_some(bases)
    }

    /// The indentation of the lines `old_start` and `new_start` start, even
    /// when it is the same; `None` when either starts after code on its line.
    pub(super) fn at(
        old: &SideTree,
        new: &SideTree,
        old_start: usize,
        new_start: usize,
    ) -> Option<Self> {
        Some(Self {
            old: base(old, old_start)?,
            new: base(new, new_start)?,
        })
    }

    /// Text of one side as it reads indented from the other side's base.
    pub(super) fn rebase(&self, text: &str, side: Side, at_line_start: bool) -> String {
        let (from, to) = side.pick((&self.old, &self.new), (&self.new, &self.old));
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
pub(super) enum Claim {
    Edit(EditId),
    /// A changed head outside the part its header edits: the edit at the
    /// head's end, when there is one; otherwise the next claim decides.
    EditAt(usize),
}

/// The parts of a side's range that an edit claims: one of the space around
/// code that stays as it is, indentation included, leaves the lines of that
/// code alone.
fn around_kept(
    old: &Range<usize>,
    new: &Range<usize>,
    side: Side,
    texts: &Sides<&str>,
) -> [Range<usize>; 2] {
    // Where the first line of the code starts, with its indentation.
    let kept = |side: Side, range: &Range<usize>| {
        let text = texts.get(side).get(range.clone()).unwrap_or_default();
        let (space, code) = text.split_at(text.len() - text.trim_start().len());
        let line = space.rfind('\n').map_or(0, |at| at + 1);
        let end = space.len() + code.trim_end().len();
        (line, text.get(line..end).unwrap_or_default())
    };
    let ((old_line, old_code), (new_line, new_code)) = (kept(Side::Old, old), kept(Side::New, new));
    let (range, line) = side.pick((old, old_line), (new, new_line));
    if old_code == new_code {
        let start = range.start + line;
        [range.start..start, start + old_code.len()..range.end]
    } else {
        [range.clone(), range.end..range.end]
    }
}

/// A changed head without the first lines that are the same on both sides,
/// such as the comment above a renamed function.
fn changed_head(container: &Container, side: Side, texts: &Sides<&str>) -> Range<usize> {
    let head = |side: Side| {
        let frame = side.pick(&container.old, &container.new);
        texts.get(side).get(frame.head.clone()).unwrap_or_default()
    };
    let kept: usize = head(Side::Old)
        .split_inclusive('\n')
        .zip(head(Side::New).split_inclusive('\n'))
        .take_while(|(old, new)| old == new)
        .map(|(line, _)| line.len())
        .sum();
    let head = &side.pick(&container.old, &container.new).head;
    head.start + kept..head.end
}

/// Every range of a side that can decide `edit_at`, in the order they are
/// tried: by container, its head, header and parts in turn, and last the
/// entities placed elsewhere, whose lines come from their own container,
/// unchanged ones with no edit, but placing them moves them.
pub(super) fn claims(
    containers: &[Container],
    side: Side,
    texts: &Sides<&str>,
) -> Vec<(Range<usize>, Claim)> {
    let mut claims = Vec::new();
    for container in containers {
        let frame = side.pick(&container.old, &container.new);
        if container.head_changed {
            let (head, edited) = (changed_head(container, side, texts), &frame.edited_head);
            // The head without its edited part.
            let before = head.start..edited.start.min(head.end);
            let after = edited.end.max(head.start)..head.end;
            claims.extend([before, after].map(|range| (range, Claim::EditAt(head.end))));
            claims.extend(container.header.map(|header| (head, Claim::Edit(header))));
        }
        if let Some(header) = container.header.filter(|_| container.tail_changed) {
            claims.push((frame.tail.clone(), Claim::Edit(header)));
        }
        for part in &container.parts {
            match part {
                Part::Statement {
                    old,
                    new,
                    edit: Some(edit),
                } => {
                    claims.extend(
                        around_kept(old, new, side, texts).map(|range| (range, Claim::Edit(*edit))),
                    );
                }
                Part::Entity {
                    old_lead,
                    new_lead,
                    old_trail,
                    new_trail,
                    edit,
                    trail_edit,
                    ..
                } => {
                    if let Some(edit) = *edit {
                        claims.extend(
                            around_kept(old_lead, new_lead, side, texts)
                                .map(|range| (range, Claim::Edit(edit))),
                        );
                    }
                    let trail_changed = texts.get(Side::Old).get(old_trail.clone())
                        != texts.get(Side::New).get(new_trail.clone());
                    if let Some(edit) = trail_edit.or(*edit).filter(|_| trail_changed) {
                        claims.push((side.pick(old_trail, new_trail).clone(), Claim::Edit(edit)));
                    }
                }
                Part::Region(pieces) => {
                    for piece in pieces {
                        match piece {
                            Piece::Statement { old, new, edit } => {
                                if let Some(range) = side.pick(old, new) {
                                    claims.push((range.clone(), Claim::Edit(*edit)));
                                }
                            }
                            Piece::Entity {
                                text,
                                trail,
                                edit,
                                side: piece_side,
                                ..
                            } if *piece_side == side => claims.extend(
                                [text, trail].map(|range| (range.clone(), Claim::Edit(*edit))),
                            ),
                            Piece::Entity { .. } => {}
                        }
                    }
                }
                Part::Statement { edit: None, .. } => {}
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
                side: piece_side,
            } if *piece_side == side => Some((text.start..trail.end, Claim::Edit(*edit))),
            _ => None,
        });
    claims.extend(placed);
    claims.retain(|(range, _)| !range.is_empty());
    claims
}

/// `StagePlan::edit_at` of one side.
pub(super) fn edit_spans(claims: &[(Range<usize>, Claim)]) -> Spans<Option<EditId>> {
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

/// The joints between the entries of a list composed from both sides (see
/// `ListItem`): an entry's own when another entry follows it, the list's
/// (`List::joint`) for one that was last on its side, and after the last only
/// where that one's side has one (`List::closed_by`).
#[derive(Clone, Default)]
pub(super) struct Joiner<'a> {
    /// The joint of the entry being placed, until its text is.
    joint: Option<(Side, Range<usize>)>,
    owed: Option<Owed<'a>>,
}

/// The joint of the last entry placed, until another follows or the list ends.
#[derive(Clone, Copy, PartialEq)]
struct Owed<'a> {
    /// The list's when empty.
    text: &'a str,
    /// Where it goes in the output.
    at: usize,
    /// Whether it goes there at the end of the list too.
    closes: bool,
    /// Whether the entry brought the line break that the joint starts with:
    /// its last item placed was not the last on its side.
    line_closed: bool,
}

impl Joiner<'_> {
    /// Before placing an entry of a side, whose joint is `joint` and whose
    /// list joins entries with `list_joint`.
    fn entry(&mut self, out: &mut String, side: Side, joint: &Range<usize>, list_joint: &str) {
        if let Some(owed) = self.owed.take() {
            let text = if owed.text.is_empty() {
                list_joint
            } else {
                owed.text
            };
            let text = match text.trim_start_matches('\r').strip_prefix('\n') {
                Some(rest) if owed.line_closed => rest,
                _ => text,
            };
            out.insert_str(owed.at, text);
        }
        self.joint = Some((side, joint.clone()));
    }

    /// The joint of the entry being placed, when it lies in `range` of its
    /// side: the text is placed without it.
    fn take_joint(&mut self, side: Side, range: &Range<usize>) -> Option<Range<usize>> {
        self.joint
            .take_if(|(joint_side, joint)| *joint_side == side && encloses(range, joint))
            .map(|(_, joint)| joint)
    }

    /// After the last entry of the list.
    fn close(&mut self, out: &mut String) {
        if let Some(Owed { text, at, .. }) = self.owed.take().filter(|owed| owed.closes) {
            out.insert_str(at, text);
        }
    }
}

/// The longest text a checkpoint copies. A joint left pending further back
/// than this, such as after the last entry of a long list, makes checking
/// from there compose the whole file instead.
const MAX_CHECKPOINT_TEXT: usize = 4096;

/// Where composing stood before a part: all that composing on from there
/// reads of the text before it.
pub(super) struct Checkpoint<'p> {
    /// The text from where the pending joint goes, or from the last
    /// character when none is pending, with one character more before it:
    /// composing on reads only whether the text is empty and how it ends,
    /// and changes it only where the joint goes.
    pub(super) text: String,
    /// Its pending joint's position counted in `text`.
    pub(super) joiner: Joiner<'p>,
}

impl<'p> Checkpoint<'p> {
    pub(super) fn of(joiner: &Joiner<'p>, out: &str) -> Option<Self> {
        let from = joiner.owed.map_or(out.len(), |owed| owed.at);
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
                owed: joiner.owed.map(|owed| Owed {
                    at: owed.at - from,
                    ..owed
                }),
            },
        })
    }

    /// Whether two runs from one checkpoint stand where each composes the
    /// rest alike.
    pub(super) fn alike(
        (a, a_out): &(Composer<'_>, String),
        (b, b_out): &(Composer<'_>, String),
    ) -> bool {
        /// The pending joint, with how far back from the end it goes.
        fn owed<'a>(composer: &Composer<'a>, out: &str) -> Option<Owed<'a>> {
            composer.joiner.owed.map(|owed| Owed {
                at: out.len() - owed.at,
                ..owed
            })
        }
        a.joiner.joint == b.joiner.joint
            && owed(a, a_out) == owed(b, b_out)
            && a_out.is_empty() == b_out.is_empty()
            && a_out.ends_with('\n') == b_out.ends_with('\n')
    }
}

/// A container's rebase and its checkpoint before each part.
pub(super) struct Visit<'p> {
    pub(super) rebase: Option<(&'p Bases, Side)>,
    pub(super) parts: Vec<Option<Checkpoint<'p>>>,
}

/// Where composing with nothing selected stood before each part of each
/// container it composed once.
#[derive(Default)]
pub(super) struct Checkpoints<'p> {
    pub(super) visits: FastMap<usize, Visit<'p>>,
    /// Containers composed more than once, which have no one place to start.
    revisited: FastSet<usize>,
}

impl<'p> Checkpoints<'p> {
    pub(super) fn visit(
        &mut self,
        index: usize,
        rebase: Option<(&'p Bases, Side)>,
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
pub(super) enum Sites {
    /// Parts `first..=last` of one container, and nothing else.
    Parts {
        container: usize,
        first: usize,
        last: usize,
    },
    /// A container's header, or parts of more than one container.
    Elsewhere,
}

pub(super) fn sites(containers: &[Container]) -> FastMap<EditId, Sites> {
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
pub(super) struct Composer<'p> {
    plan: &'p StagePlan,
    selected: &'p FastSet<EditId>,
    pub(super) container: &'p Container,
    /// The bases of the moved entity being composed and the side it is
    /// placed on, whose indentation the other side's text takes.
    pub(super) rebase: Option<(&'p Bases, Side)>,
    /// The side that the container's head and tail come from.
    header: Side,
    pub(super) joiner: Joiner<'p>,
}

fn side_with(selected: &FastSet<EditId>, edit: Option<EditId>) -> Side {
    match edit {
        Some(edit) if selected.contains(&edit) => Side::New,
        _ => Side::Old,
    }
}

impl<'p> Composer<'p> {
    pub(super) fn new(
        plan: &'p StagePlan,
        index: usize,
        selected: &'p FastSet<EditId>,
        rebase: Option<(&'p Bases, Side)>,
    ) -> Option<Self> {
        let container = plan.containers.get(index)?;
        Some(Self {
            plan,
            selected,
            container,
            rebase,
            header: side_with(selected, container.header),
            joiner: Joiner::default(),
        })
    }

    /// The side that what `edit` changes comes from.
    fn side_of(&self, edit: Option<EditId>) -> Side {
        side_with(self.selected, edit)
    }

    fn push(&self, out: &mut String, side: Side, text: &str) {
        match self.rebase {
            Some((bases, onto)) if side != onto => {
                let at_line_start = out.is_empty() || out.ends_with('\n');
                out.push_str(&bases.rebase(text, side, at_line_start));
            }
            _ => out.push_str(text),
        }
    }

    pub(super) fn head(&self, out: &mut String) {
        let frame = self.container.frame(self.header);
        self.push(
            out,
            self.header,
            self.plan.tree(self.header).text_of(&frame.head),
        );
    }

    pub(super) fn tail(&mut self, out: &mut String) {
        self.joiner.close(out);
        let frame = self.container.frame(self.header);
        self.push(
            out,
            self.header,
            self.plan.tree(self.header).text_of(&frame.tail),
        );
    }

    /// Before an item is placed: the separator its list puts after the
    /// entry before it, and the line break that the last item of a side may
    /// lack (the end of a file without one, a Python block): an item that
    /// starts a line on its side, the side's first one too, and is placed
    /// after it brings the line break. An empty one places nothing to break
    /// for.
    fn begin_item(&mut self, out: &mut String, side: Side, item: Range<usize>) {
        let tree = self.plan.tree(side);
        let start = item.start;
        let list = &self.container.frame(side).list;
        if let Some(ListItem::Entry(joint)) = list.items.get(&start) {
            self.joiner.entry(out, side, joint, &list.joint);
        }
        let starts_line = !item.is_empty()
            && start
                .checked_sub(1)
                .is_none_or(|before| tree.text().get(before..start) == Some("\n"));
        if starts_line && !out.is_empty() && !out.ends_with('\n') {
            out.push_str(tree.line_break);
        }
    }

    /// Whether the item placed last brought the line break that closes the last
    /// line of a side's block, which the trail at `start` has on its side.
    fn line_closed(&self, out: &str, side: Side, start: usize) -> bool {
        out.ends_with('\n')
            && start
                .checked_sub(1)
                .is_some_and(|before| self.plan.tree(side).text().get(before..start) != Some("\n"))
    }

    /// A trail whose line break closes the last line of its side's block
    /// closes nothing when the item placed last brought its own.
    fn push_part(&self, out: &mut String, side: Side, part: &Range<usize>, is_trail: bool) {
        let tree = self.plan.tree(side);
        let text = tree.text_of(part);
        let text = match text.strip_prefix(tree.line_break) {
            Some(rest) if is_trail && self.line_closed(out, side, part.start) => rest,
            _ => text,
        };
        self.push(out, side, text);
    }

    /// Places `range` of a side, without the joint of the entry it holds.
    pub(super) fn place(
        &mut self,
        out: &mut String,
        side: Side,
        range: &Range<usize>,
        is_trail: bool,
    ) {
        match self.joiner.take_joint(side, range) {
            Some(joint) => {
                self.push_part(out, side, &(range.start..joint.start), is_trail);
                self.joiner.owed = Some(Owed {
                    text: self.plan.tree(side).text_of(&joint),
                    at: out.len(),
                    closes: self.container.frame(side).list.closed_by.is_some(),
                    line_closed: is_trail && self.line_closed(out, side, joint.start),
                });
                self.push_part(out, side, &(joint.end..range.end), is_trail);
            }
            None => self.push_part(out, side, range, is_trail),
        }
    }

    /// Composes `part`, and the containers of the entities in it.
    pub(super) fn part(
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
    pub(super) fn begin_part(
        &mut self,
        out: &mut String,
        part: &'p Part,
        steps: &mut Vec<Step<'p>>,
    ) {
        crate::work::did(crate::work::Work::ComposePart);
        let plan = self.plan;
        match part {
            Part::Statement { old, new, edit } => {
                let side = self.side_of(*edit);
                let range = side.pick(old, new);
                self.begin_item(out, side, range.clone());
                self.place(out, side, range, false);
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
                let side = self.side_of(*edit);
                let trail_side = trail_edit.map_or(side, |edit| self.side_of(Some(edit)));
                let (lead, trail) = (
                    side.pick(old_lead, new_lead),
                    trail_side.pick(old_trail, new_trail),
                );
                let item_end = side.pick(old_trail.end, new_trail.end);
                self.begin_item(out, side, lead.start..item_end);
                self.push(out, side, plan.tree(side).text_of(lead));
                // A member placed on the side its moved container is
                // placed on sits at its own indentation there.
                let rebase = self.rebase.map(|(bases, onto)| {
                    let own = plan
                        .containers
                        .get(*child)
                        .and_then(|child| child.bases.as_ref())
                        .filter(|_| side == onto);
                    (own.unwrap_or(bases), onto)
                });
                steps.push(Step::Trail {
                    side: trail_side,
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
    pub(super) fn begin_piece(
        &mut self,
        out: &mut String,
        piece: &'p Piece,
        steps: &mut Vec<Step<'p>>,
    ) {
        let plan = self.plan;
        match piece {
            Piece::Statement { old, new, edit } => {
                let side = self.side_of(Some(*edit));
                if let Some(range) = side.pick(old, new) {
                    self.begin_item(out, side, range.clone());
                    self.place(out, side, range, false);
                }
            }
            Piece::Entity {
                text,
                trail,
                child,
                edit,
                side,
            } if self.side_of(Some(*edit)) == *side => {
                self.begin_item(out, *side, text.start..trail.end);
                self.push(out, *side, plan.tree(*side).text_of(text));
                steps.push(Step::Trail {
                    side: *side,
                    range: trail,
                });
                if let Some(child) = child {
                    let placed = plan
                        .containers
                        .get(*child)
                        .and_then(|child| child.bases.as_ref())
                        .map(|bases| (bases, *side));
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
pub(super) enum Step<'p> {
    /// A part of the innermost container; `checkpoint` records where
    /// composing stood before it.
    Part {
        part: &'p Part,
        checkpoint: bool,
    },
    Piece(&'p Piece),
    /// The trail of an entity, after its container.
    Trail {
        side: Side,
        range: &'p Range<usize>,
    },
    /// A container opened inside the innermost one.
    Container {
        index: usize,
        rebase: Option<(&'p Bases, Side)>,
    },
    /// The tail of the innermost container, which closes it.
    Close,
}

/// A container being composed, and the checkpoints before its parts.
pub(super) struct Open<'p> {
    pub(super) index: usize,
    pub(super) composer: Composer<'p>,
    pub(super) visit: Vec<Option<Checkpoint<'p>>>,
}

/// The composer of the innermost `open` container, or `outer` outside them.
pub(super) fn innermost<'a, 'p>(
    open: &'a mut [Open<'p>],
    outer: &'a mut Option<&mut Composer<'p>>,
) -> Option<&'a mut Composer<'p>> {
    match open.last_mut() {
        Some(container) => Some(&mut container.composer),
        None => outer.as_deref_mut(),
    }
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
