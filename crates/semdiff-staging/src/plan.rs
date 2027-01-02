mod builder;
mod compose;
mod side_tree;
mod warnings;

pub use warnings::ContainerNames;

use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::fmt;
use std::ops::{Range, RangeInclusive};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use anyhow::{Context, Result, bail};

use crate::line_diff::{LineChanges, reparse_tree};
use crate::model::{
    ChangeUnit, LinePair, LineRange, Segment, SegmentKind, Side, Sides, StageDirection, UnitKind,
};
use crate::pairing::Pair;
use crate::parsed::Parsed;
use crate::plan::builder::Builder;
use crate::plan::compose::{
    Bases, Checkpoint, Checkpoints, Composer, Container, EditId, Open, Part, Piece, Sites, Step,
    Unit, UnitPlace, claims, edit_spans, innermost, sites,
};
use crate::plan::side_tree::{Shape, SideTree, Spans, shapes};
use semdiff_lang_api::Language;
use semdiff_lang_api::syntax::Syntax;
use semdiff_lang_api::tokens::{LeafKind, parse_tree};
use semdiff_lang_api::{FastMap, FastSet};
use tree_sitter::Tree;

/// How the blank lines of one side of a file are staged.
#[derive(Default)]
pub struct BlankLines<'a> {
    /// The ones above changed statements that staging them adds or removes,
    /// ascending, each with the entity and unit that stage it.
    pub staged: Vec<(usize, (&'a str, Option<usize>))>,
    /// The lines of the changed statements themselves.
    pub inside: Vec<Range<usize>>,
}

/// What makes the blank lines that staging changes on a side those that git
/// changes.
#[derive(Default)]
struct BlankSlides {
    /// Each changed blank line, by the one that stands for it.
    changed: FastMap<usize, usize>,
    /// Each line that is kept instead, with the line of the other side that
    /// git keeps it as.
    kept: FastMap<usize, usize>,
}

fn lines_of(segment: &Segment, side: Side) -> Option<RangeInclusive<usize>> {
    side.pick(segment.old_lines, segment.new_lines)
        .map(LineRange::inclusive)
}

/// `segments` with each line of `slides` in a segment of its own, changed or
/// kept as git has it, with the owner and unit that stage the change.
fn with_slid_blanks<'a>(
    segments: Vec<Segment<'a>>,
    slides: &BlankSlides,
    side: Side,
) -> Vec<Segment<'a>> {
    let changed: FastMap<usize, Segment<'a>> = slides
        .changed
        .iter()
        .filter_map(|(from, &to)| {
            let segment = segments.iter().find(|segment| {
                segment.kind == SegmentKind::Blank
                    && lines_of(segment, side).is_some_and(|lines| lines.contains(from))
            })?;
            Some((to, *segment))
        })
        .collect();
    if changed.is_empty() {
        return segments;
    }
    segments
        .into_iter()
        .flat_map(|segment| {
            let Some(own) = lines_of(&segment, side)
                .filter(|_| matches!(segment.kind, SegmentKind::Kept | SegmentKind::Blank))
                .filter(|own| {
                    own.clone()
                        .any(|line| slides.kept.contains_key(&line) || changed.contains_key(&line))
                })
            else {
                return vec![segment];
            };
            let other = lines_of(&segment, side.other());
            own.enumerate()
                .map(|(offset, line)| {
                    let (like, other) = if let Some(&other) = slides.kept.get(&line) {
                        let kept = Segment {
                            kind: SegmentKind::Kept,
                            owner: None,
                            unit: None,
                            ..segment
                        };
                        (kept, Some(other))
                    } else if let Some(&changed) = changed.get(&line) {
                        (changed, None)
                    } else {
                        let other = other.clone().and_then(|mut other| other.nth(offset));
                        (segment, other)
                    };
                    let one = |line: usize| LineRange {
                        start_line: line,
                        end_line: line,
                    };
                    let (own, other) = (Some(one(line)), other.map(one));
                    let (old_lines, new_lines) = side.pick((own, other), (other, own));
                    Segment {
                        old_lines,
                        new_lines,
                        ..like
                    }
                })
                .collect()
        })
        .collect()
}

pub struct StagePlan {
    old: SideTree,
    new: SideTree,
    /// `edit_at` of each side.
    edit_spans: Sides<Spans<Option<EditId>>>,
    /// The entity that owns each edit.
    pub owners: Vec<String>,
    /// The entities that own an edit, as rendering asks for every entity.
    owning: FastSet<String>,
    /// Indices of entities on each side whose staging entity owns an edit.
    owning_entities: Sides<FastSet<usize>>,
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
    /// The declarations inside a statement, which stage with it, and its edits.
    inside_statement: FastMap<String, FastSet<EditId>>,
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
    /// git's line diff of the two sides, shared with `FileLines`.
    line_changes: OnceLock<LineChanges>,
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
    side: Side,
    entity: usize,
    container: usize,
}

/// The id an entity of a side is staged by: its pair's (the new side's),
/// else its own.
fn staging_id(builder: &Builder, side: Side, entity: usize) -> Option<String> {
    match builder.pair_of(side, entity) {
        Some(pair) => builder.pair_ids.get(pair).cloned(),
        None => builder
            .tree(side)
            .entities()
            .get(entity)
            .map(|entity| entity.id.clone()),
    }
}

/// `shapes`, their embedded children noted in `found` as those of `container`.
fn take_embedded(
    mut shapes: (Option<Shape>, Option<Shape>),
    container: usize,
    found: &mut Vec<Embedded>,
) -> (Option<Shape>, Option<Shape>) {
    for (side, shape) in [(Side::Old, &mut shapes.0), (Side::New, &mut shapes.1)] {
        if let Some(shape) = shape {
            found.extend(shape.embedded.drain(..).map(|entity| Embedded {
                side,
                entity,
                container,
            }));
        }
    }
    shapes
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

/// What kind of tokens a line holds, from already-collected leaves.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LineContent {
    /// At least one non-comment, non-delimiter token.
    Code,
    /// Comment tokens (and delimiters/whitespace), no code.
    Comment,
    /// Only whitespace or brackets/separators (`{}()[],;`).
    DelimiterOnly,
}

impl StagePlan {
    /// `Err` when the file cannot be staged entity by entity; the message is
    /// the reason. `module` is the id of the module entity, and `refused` the
    /// entities that syntax errors keep from being staged, with the reason.
    pub fn new(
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
            line_changes: OnceCell::new(),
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
                    |tree: &SideTree, pairs: &FastMap<usize, usize>, entity: usize| {
                        tree.entities()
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
                        unit.kind() == UnitKind::Header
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
                for (edit, place) in [(moves, UnitPlace::Move), (lead, UnitPlace::Header)] {
                    if let Some(edit) = edit {
                        container.units.insert(
                            0,
                            Unit {
                                place,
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
                let within = |tree: &SideTree, entity: usize, span: &Option<Range<usize>>| {
                    tree.staged_span(entity)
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
                .flat_map(|(tree, span, pair_of)| {
                    span.as_ref()
                        .map_or_default(|span| tree.starting_within(span))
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
                for (tree, span, pair_of) in [
                    (&old, &old_span, &builder.pair_of_old),
                    (&new, &new_span, &builder.pair_of_new),
                ] {
                    let members = span
                        .as_ref()
                        .map_or_default(|span| tree.starting_within(span));
                    for (member, entity) in members
                        .into_iter()
                        .filter_map(|member| Some((member, tree.entities().get(member)?)))
                    {
                        crate::work::did(crate::work::Work::WholeMember);
                        if !pair_of.contains_key(&member)
                            && entity.id != new_entity.id
                            && within(tree, member, span)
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
        let tied_at_once = if language.info().is_prose {
            containers.len()
        } else {
            1
        };
        for containers in containers.chunks(tied_at_once) {
            builder.tie_kept_statements(containers);
        }
        // A declaration that sits in one statement on the old side and in
        // another on the new side makes them one change.
        let mut holding: BTreeMap<(usize, String), (Vec<EditId>, Option<usize>)> = BTreeMap::new();
        for embedded in &embedded {
            let tree = builder.tree(embedded.side);
            let (Some(enclosing), Some(span), Some(id)) = (
                containers.get(embedded.container),
                tree.staged_span(embedded.entity),
                staging_id(&builder, embedded.side, embedded.entity),
            ) else {
                continue;
            };
            let held = holding.entry((embedded.container, id)).or_default();
            held.0
                .extend(enclosing.statement_edits(embedded.side, &span));
            held.1 = builder.pair_of(embedded.side, embedded.entity);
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
        let mut inside_statement: FastMap<String, FastSet<EditId>> = FastMap::default();
        let mut requires = Vec::new();
        let mut top_level_edits: FastSet<EditId> = FastSet::default();
        let mut top_level_spans = Vec::new();
        for Embedded {
            side,
            entity,
            container,
        } in embedded
        {
            let tree = builder.tree(side);
            let (Some(enclosing), Some(span)) =
                (containers.get(container), tree.staged_span(entity))
            else {
                continue;
            };
            let statement_edits = enclosing.statement_edits(side, &span);
            // The module gathers unrelated statements, so a top-level
            // declaration (a spec of a `var ( ... )` group) stages only the
            // statement it is in.
            let top_level = container == 0;
            let owner = enclosing.owner.clone();
            if top_level {
                top_level_edits.extend(&statement_edits);
                top_level_spans.push((side, span));
            }
            for member in tree.with_descendants(entity) {
                let Some(id) = staging_id(&builder, side, member) else {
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
                inside_statement
                    .entry(id)
                    .or_default()
                    .extend(&statement_edits);
            }
        }
        builder.requires.append(&mut requires);
        // A statement whose only change is the declarations in it shows as
        // those declarations, not as the module.
        let own_text = |side: Side, range: Option<&Range<usize>>| {
            let tree = builder.tree(side);
            let held: Vec<Range<usize>> = top_level_spans
                .iter()
                .filter(|(span_side, _)| *span_side == side)
                .map(|(_, span)| span.clone())
                .collect();
            range.map(|range| tree.text_without(range, &held))
        };
        let carriers = containers
            .first()
            .into_iter()
            .flat_map(Container::statement_pieces)
            .filter(|(old_range, new_range, edit)| {
                top_level_edits.contains(edit)
                    && own_text(Side::Old, *old_range) == own_text(Side::New, *new_range)
            })
            .map(|(_, _, edit)| edit)
            .collect();
        if let Some(root) = containers.first_mut() {
            root.units.append(&mut builder.nested_orphans);
        }
        let owning: FastSet<String> = builder.owners.iter().cloned().collect();
        let owning_entities = Sides::of(|side| {
            let tree = match side {
                Side::Old => &old,
                Side::New => &new,
            };
            (0..tree.entities().len())
                .filter(|&index| {
                    staging_id(&builder, side, index).is_some_and(|id| owning.contains(&id))
                })
                .collect()
        });
        let owners = builder.owners;
        let requires = builder.requires;
        let line_changes = builder
            .line_changes
            .into_inner()
            .map_or_else(OnceLock::new, OnceLock::from);
        let mut side_errors: FastMap<String, usize> = FastMap::default();
        for tree in [&mut old, &mut new] {
            if let Some(parsed) = &mut tree.parsed {
                parsed.syntax.release();
                for (text, count) in error_counts(parsed.syntax.source(), &parsed.errors) {
                    let most = side_errors.entry(text.to_owned()).or_default();
                    *most = (*most).max(count);
                }
            }
        }
        let texts = Sides {
            old: old.text(),
            new: new.text(),
        };
        let edit_spans = Sides::of(|side| edit_spans(&claims(&containers, side, &texts)));
        let mut plan = Self {
            old,
            new,
            edit_spans,
            owners,
            owning,
            owning_entities,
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
            line_changes,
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
            .filter(|unit| unit.kind() == UnitKind::Header && unit.old.iter().all(Range::is_empty))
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

    pub fn line_changes(&self) -> &LineChanges {
        self.line_changes
            .get_or_init(|| LineChanges::between(self.old.text(), self.new.text()))
    }

    /// The aligned segments of `entity`'s container, in rendering order. Of
    /// blank lines that are alike, the changed ones are those that git changes.
    pub fn segments<'a>(&'a self, entity: &str) -> Vec<Segment<'a>> {
        let Some(container) = self
            .container_of
            .get(entity)
            .and_then(|&index| self.containers.get(index))
        else {
            return Vec::new();
        };
        Side::BOTH
            .into_iter()
            .fold(self.segments_of(container), |segments, side| {
                let slides = self.blank_slides(&segments, side);
                with_slid_blanks(segments, &slides, side)
            })
    }

    /// The segments of `container` as staging pairs them.
    fn segments_of<'a>(&'a self, container: &'a Container) -> Vec<Segment<'a>> {
        let line_range = |side: Side, range: &Range<usize>| -> Option<LineRange> {
            (!range.is_empty())
                .then(|| self.tree(side).lines(std::slice::from_ref(range)))
                .flatten()
        };
        let is_blank = |side: Side, range: &Range<usize>| -> bool {
            self.tree(side).text_of(range).trim().is_empty()
        };
        let edit_info = |edit: EditId| -> (Option<&'a str>, Option<usize>, bool) {
            self.edit_info(edit)
                .map_or((None, None, false), |(owner, unit, moved)| {
                    (Some(owner), unit, moved)
                })
        };
        let classify_edit = |old: Option<&Range<usize>>, new: Option<&Range<usize>>| {
            let all_blank = old.is_none_or(|range| is_blank(Side::Old, range))
                && new.is_none_or(|range| is_blank(Side::New, range));
            if all_blank {
                return SegmentKind::Blank;
            }
            let mut sides = [
                old.map(|range| self.line_content(Side::Old, range.clone())),
                new.map(|range| self.line_content(Side::New, range.clone())),
            ]
            .into_iter()
            .flatten()
            .peekable();
            let all_delim = sides.peek().is_some()
                && sides.all(|content| content == Some(LineContent::DelimiterOnly));
            if all_delim {
                SegmentKind::Delimiter
            } else {
                SegmentKind::Edited
            }
        };
        let push_edge = |out: &mut Vec<Segment<'a>>,
                         old: &Range<usize>,
                         new: &Range<usize>,
                         edit: Option<EditId>| {
            let old_lines = line_range(Side::Old, old);
            let new_lines = line_range(Side::New, new);
            if old_lines.is_none() && new_lines.is_none() {
                return;
            }
            let (kind, owner, unit) = match edit {
                Some(edit) => {
                    let (owner, unit, _) = edit_info(edit);
                    let kind = classify_edit(
                        (!old.is_empty()).then_some(old),
                        (!new.is_empty()).then_some(new),
                    );
                    (kind, owner, unit)
                }
                None => (SegmentKind::Kept, None, None),
            };
            out.push(Segment {
                kind,
                old_lines,
                new_lines,
                owner,
                unit,
            });
        };

        let push_statement = |out: &mut Vec<Segment<'a>>,
                              old: Option<&Range<usize>>,
                              new: Option<&Range<usize>>,
                              edit: Option<EditId>| {
            let old_above = old.map_or(0..0, |range| self.tree(Side::Old).blank_lines_above(range));
            let new_above = new.map_or(0..0, |range| self.tree(Side::New).blank_lines_above(range));
            let kept = old_above.len().min(new_above.len());
            if kept > 0 {
                out.push(Segment {
                    kind: SegmentKind::Kept,
                    old_lines: Some(LineRange {
                        start_line: old_above.start,
                        end_line: old_above.start + kept - 1,
                    }),
                    new_lines: Some(LineRange {
                        start_line: new_above.start,
                        end_line: new_above.start + kept - 1,
                    }),
                    owner: None,
                    unit: None,
                });
            }
            let extra_range = |above: Range<usize>| -> Option<LineRange> {
                let start = above.start + kept;
                (start < above.end).then(|| LineRange {
                    start_line: start,
                    end_line: above.end - 1,
                })
            };
            let old_extra = extra_range(old_above);
            let new_extra = extra_range(new_above);
            if (old_extra.is_some() || new_extra.is_some())
                && let Some(edit) = edit
            {
                let (owner, unit, _) = edit_info(edit);
                out.push(Segment {
                    kind: SegmentKind::Blank,
                    old_lines: old_extra,
                    new_lines: new_extra,
                    owner,
                    unit,
                });
            }
            let old_lines = old.and_then(|range| line_range(Side::Old, range));
            let new_lines = new.and_then(|range| line_range(Side::New, range));
            if old_lines.is_none() && new_lines.is_none() {
                return;
            }
            let Some(edit) = edit else {
                out.push(Segment {
                    kind: SegmentKind::Kept,
                    old_lines,
                    new_lines,
                    owner: None,
                    unit: None,
                });
                return;
            };
            let (owner, unit, moved) = edit_info(edit);
            if moved {
                if old_lines.is_some() {
                    out.push(Segment {
                        kind: SegmentKind::Moved { side: Side::Old },
                        old_lines,
                        new_lines: None,
                        owner,
                        unit,
                    });
                }
                if new_lines.is_some() {
                    out.push(Segment {
                        kind: SegmentKind::Moved { side: Side::New },
                        old_lines: None,
                        new_lines,
                        owner,
                        unit,
                    });
                }
            } else {
                out.push(Segment {
                    kind: classify_edit(old, new),
                    old_lines,
                    new_lines,
                    owner,
                    unit,
                });
            }
        };

        // One edit can change both edges of a child, or only one of them.
        let edit_between = |old: &Range<usize>, new: &Range<usize>, edit: Option<EditId>| {
            edit.filter(|_| self.tree(Side::Old).text_of(old) != self.tree(Side::New).text_of(new))
        };

        let mut segments = Vec::new();
        if container.parts.is_empty() {
            push_edge(
                &mut segments,
                &container.old.span,
                &container.new.span,
                container.header.filter(|_| container.head_changed),
            );
            return segments;
        }
        push_edge(
            &mut segments,
            &container.old.head,
            &container.new.head,
            container.header.filter(|_| container.head_changed),
        );
        for part in &container.parts {
            match part {
                Part::Statement { old, new, edit } => {
                    push_statement(&mut segments, Some(old), Some(new), *edit);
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
                    let lead_edit = edit_between(old_lead, new_lead, *edit);
                    push_edge(&mut segments, old_lead, new_lead, lead_edit);
                    if let Some(child_container) = self.containers.get(*child) {
                        let child_id = child_container.owner.as_str();
                        segments.push(Segment {
                            kind: SegmentKind::Child { entity: child_id },
                            old_lines: line_range(Side::Old, &child_container.old.span),
                            new_lines: line_range(Side::New, &child_container.new.span),
                            owner: Some(child_id),
                            unit: None,
                        });
                    }
                    let trail_edit = edit_between(old_trail, new_trail, trail_edit.or(*edit));
                    push_edge(&mut segments, old_trail, new_trail, trail_edit);
                }
                Part::Region(pieces) => {
                    for piece in pieces {
                        match piece {
                            Piece::Statement { old, new, edit } => {
                                push_statement(
                                    &mut segments,
                                    old.as_ref(),
                                    new.as_ref(),
                                    Some(*edit),
                                );
                            }
                            Piece::Entity {
                                text,
                                trail,
                                child,
                                edit,
                                side,
                            } => {
                                let entity_id = child
                                    .and_then(|index| self.containers.get(index))
                                    .map(|child_container| child_container.owner.as_str())
                                    .or_else(|| self.owners.get(*edit).map(String::as_str));
                                let span = text.start..trail.end;
                                let above = self.tree(*side).blank_lines_above(&span);
                                if !above.is_empty() {
                                    let blank = Some(LineRange {
                                        start_line: above.start,
                                        end_line: above.end - 1,
                                    });
                                    let (old_lines, new_lines) = match side {
                                        Side::Old => (blank, None),
                                        Side::New => (None, blank),
                                    };
                                    segments.push(Segment {
                                        kind: SegmentKind::Blank,
                                        old_lines,
                                        new_lines,
                                        owner: entity_id,
                                        unit: None,
                                    });
                                }
                                let lines = line_range(*side, &span);
                                if let (Some(entity_id), Some(_)) = (entity_id, lines) {
                                    let (old_lines, new_lines) = match side {
                                        Side::Old => (lines, None),
                                        Side::New => (None, lines),
                                    };
                                    segments.push(Segment {
                                        kind: SegmentKind::Child { entity: entity_id },
                                        old_lines,
                                        new_lines,
                                        owner: Some(entity_id),
                                        unit: None,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
        push_edge(
            &mut segments,
            &container.old.tail,
            &container.new.tail,
            container.header.filter(|_| container.tail_changed),
        );
        segments
    }

    /// Blank lines of the same text are alike, so staging one is staging the
    /// other. In order, each that only `side` of `segments` has stands for one
    /// that git changes, so that an item has the one next to it.
    fn blank_slides(&self, segments: &[Segment], side: Side) -> BlankSlides {
        let changes = self.line_changes();
        let changed: Vec<usize> = segments
            .iter()
            .filter(|segment| {
                segment.kind == SegmentKind::Blank && lines_of(segment, side.other()).is_none()
            })
            .filter_map(|segment| lines_of(segment, side))
            .flatten()
            .collect();
        let kept_by_git = |line: usize| changes.other_of_unchanged(side, line).is_some();
        if !changed.iter().copied().any(kept_by_git) {
            return BlankSlides::default();
        }
        let text: Sides<Vec<&str>> = Sides::of(|side| self.tree(side).text().split('\n').collect());
        let blank = |side: Side, line: usize| {
            text.get(side)
                .get(line.checked_sub(1)?)
                .copied()
                .filter(|text| text.trim().is_empty())
        };
        // The line of `side` that staging keeps each blank line of the other as.
        let mut pairs: FastMap<usize, usize> = segments
            .iter()
            .filter(|segment| segment.kind == SegmentKind::Kept)
            .filter_map(|segment| lines_of(segment, side.other()).zip(lines_of(segment, side)))
            .filter(|(other, own)| other.clone().count() == own.clone().count())
            .flat_map(|(other, own)| other.zip(own))
            .filter(|&(other, own)| {
                blank(side, own).is_some() && blank(side, own) == blank(side.other(), other)
            })
            .collect();
        let mut slides = BlankSlides::default();
        let mut slid = |from: usize| {
            let mut kept = Vec::new();
            let mut to = from;
            while let Some(other) = changes.other_of_unchanged(side, to) {
                kept.push((to, other));
                to = pairs.remove(&other)?;
            }
            slides.kept.extend(kept);
            Some(to)
        };
        let by_text = |mut lines: Vec<usize>| {
            lines.sort_unstable_by_key(|&line| (blank(side, line), line));
            lines
        };
        let by_git = changed
            .iter()
            .map(|&line| slid(line).unwrap_or(line))
            .collect();
        slides.changed = by_text(changed)
            .into_iter()
            .zip(by_text(by_git))
            .filter(|(from, to)| from != to)
            .collect();
        slides
    }

    fn tree(&self, side: Side) -> &SideTree {
        side.pick(&self.old, &self.new)
    }

    pub fn compose(&self, selected: &FastSet<EditId>) -> String {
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
        rebase: Option<(&'p Bases, Side)>,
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
                Step::Trail { side, range } => {
                    if let Some(composer) = innermost(&mut open, &mut outer) {
                        composer.place(out, side, range, true);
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
                    let Some(mut container) = open.pop() else {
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

    pub fn selection(&self, entity: &str, units: &[usize]) -> Result<FastSet<EditId>> {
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

    /// `edits` with the edits they require to be staged too (or, to
    /// be unstaged too, the edits that require them).
    pub fn with_required(
        &self,
        mut edits: FastSet<EditId>,
        direction: StageDirection,
    ) -> FastSet<EditId> {
        loop {
            let missing: Vec<EditId> = self
                .requires
                .iter()
                .map(|&(edit, required)| match direction {
                    StageDirection::Stage => (edit, required),
                    StageDirection::Unstage => (required, edit),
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

    pub fn change_units(&self, entity: &str) -> Vec<ChangeUnit> {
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
                        kind: unit.kind(),
                        old_lines: self.old.lines(&unit.old).filter(|_| !unit.moves()),
                        new_lines: self.new.lines(&unit.new).filter(|_| !unit.moves()),
                        statement_kinds: self.statement_kind_names(&unit.statement_kinds),
                        moved: unit.moved,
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

    /// The syntax tree of the new side.
    pub fn new_tree(&self) -> Option<&Tree> {
        self.new.parsed.as_ref().map(|parsed| parsed.syntax.tree())
    }

    /// Each declaration that sits in one statement on the old side and in
    /// another on the new side, with the sides' parses.
    pub fn moved_across(&self) -> impl Iterator<Item = (&Parsed, usize, &Parsed, usize)> {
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

    pub fn is_inside_statement(&self, entity: &str) -> bool {
        self.inside_statement.contains_key(entity)
    }

    /// The change unit, or the entity staged whole, that stages the statement
    /// around the declaration `entity`. One that is in another statement on
    /// each side can have two, and so has none.
    pub fn statement_owner(&self, entity: &str) -> Option<(&str, Option<usize>)> {
        let mut owners = self
            .inside_statement
            .get(entity)?
            .iter()
            .map(|&edit| self.owner_and_unit_of(edit));
        let (owner, unit) = owners.next()??;
        let is_whole = || {
            self.container_of
                .get(owner)
                .and_then(|&index| self.containers.get(index))
                .is_none_or(|container| container.units.is_empty())
        };
        (owners.all(|other| other == Some((owner, unit)))
            && !self.is_inside_statement(owner)
            && (unit.is_some() || is_whole()))
        .then_some((owner, unit))
    }

    pub fn owns_edits(&self, entity: &str) -> bool {
        self.owning.contains(entity)
    }

    /// Why `entity` can't be staged as a whole: a syntax error touches it, or
    /// an entity whose edits it takes along.
    pub fn refusal(&self, entity: &str) -> Option<String> {
        if self.refused.is_empty() {
            return None;
        }
        let selected = self
            .selection(entity, &[])
            .map_or_default(|edits| self.with_required(edits, StageDirection::Stage));
        self.refusal_of(entity, &selected)
    }

    /// Why `entity` can't be staged with the `selected` edits.
    pub fn refusal_of(&self, entity: &str, selected: &FastSet<EditId>) -> Option<String> {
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
    pub fn module_changes_own_text(&self) -> bool {
        let Some(module) = self.containers.first() else {
            return false;
        };
        self.owners
            .iter()
            .enumerate()
            .any(|(edit, owner)| *owner == module.owner && !self.carriers.contains(&edit))
    }

    /// What kind of tokens the bytes in `line` hold. Returns `None` when the
    /// line overlaps a deferred (unchanged) entity or there is no parsed side.
    pub fn line_content(&self, side: Side, line: Range<usize>) -> Option<LineContent> {
        let parsed = self.tree(side).parsed.as_ref()?;
        if !parsed.deferred_within(&line).is_empty() {
            return None;
        }
        let source = parsed.syntax.source();
        let first = parsed
            .leaves
            .partition_point(|leaf| leaf.bytes.end <= line.start);
        let mut saw_comment = false;
        for leaf in parsed
            .leaves
            .get(first..)
            .unwrap_or_default()
            .iter()
            .take_while(|leaf| leaf.bytes.start < line.end)
        {
            if leaf.is_comment {
                saw_comment = true;
                continue;
            }
            if matches!(
                leaf.kind,
                LeafKind::Space | LeafKind::LineBreak | LeafKind::Separator
            ) {
                continue;
            }
            if source.get(leaf.bytes.clone()).is_some_and(|text| {
                text.chars()
                    .any(|character| !character.is_whitespace() && !"{}()[],;".contains(character))
            }) {
                return Some(LineContent::Code);
            }
        }
        Some(if saw_comment {
            LineContent::Comment
        } else {
            LineContent::DelimiterOnly
        })
    }

    /// Whether the entity whose text holds the byte at `at` of a side (the
    /// innermost one, or the module outside every entity) has nothing to
    /// stage.
    pub fn stages_nothing_at(&self, side: Side, at: usize) -> bool {
        match self.tree(side).innermost.at(at) {
            Some(index) => !self.owning_entities.get(side).contains(&index),
            None => self
                .containers
                .first()
                .is_none_or(|root| !self.owns_edits(&root.owner)),
        }
    }

    /// The whitespace changes the module entity owns.
    pub fn orphan_lines(&self) -> Vec<LinePair> {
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
    pub fn owner_at(&self, side: Side, at: usize) -> Option<&str> {
        self.owners.get(self.edit_at(side, at)?).map(String::as_str)
    }

    /// `owner_at`, with the change unit (1-based) whose lines hold the byte.
    /// A move has no lines.
    pub fn owner_and_unit_at(&self, side: Side, at: usize) -> Option<(&str, Option<usize>)> {
        self.owner_and_unit_of(self.edit_at(side, at)?)
    }

    pub fn is_edited(&self, side: Side, bytes: &Range<usize>) -> bool {
        self.edit_spans
            .get(side)
            .over(bytes)
            .flatten()
            .next()
            .is_some()
    }

    /// The entities with a change unit that edits any of `bytes`: several can
    /// meet on one line.
    pub fn unit_owners_in(&self, side: Side, bytes: &Range<usize>) -> Vec<&str> {
        let mut edits: Vec<EditId> = self.edit_spans.get(side).over(bytes).flatten().collect();
        edits.sort_unstable();
        edits.dedup();
        edits
            .into_iter()
            .filter_map(|edit| self.owner_and_unit_of(edit))
            .filter_map(|(owner, unit)| unit.map(|_| owner))
            .collect()
    }

    /// `owner_and_unit_at` for a line that starts at `at` and whose only change
    /// can be its indentation. In a data format that is part of the entry's
    /// slot, whatever of the entry changed.
    pub fn indentation_owner_at(&self, side: Side, at: usize) -> Option<(&str, Option<usize>)> {
        if self.tree(side).language.info().is_data {
            return None;
        }
        self.owner_and_unit_at(side, at)
    }

    fn owner_and_unit_of(&self, edit: EditId) -> Option<(&str, Option<usize>)> {
        self.edit_info(edit).map(|(owner, unit, _)| (owner, unit))
    }

    fn edit_info(&self, edit: EditId) -> Option<(&str, Option<usize>, bool)> {
        let owner = self.owners.get(edit)?;
        let unit_entry = self
            .container_of
            .get(owner)
            .and_then(|&index| self.containers.get(index))
            .and_then(|container| {
                container
                    .units
                    .iter()
                    .enumerate()
                    .find(|(_, unit)| unit.edit == edit && !unit.moves())
            });
        let (unit, moved) = match unit_entry {
            Some((index, unit)) => (Some(index + 1), unit.moved),
            None => (None, false),
        };
        Some((owner, unit, moved))
    }

    /// The lines (old, new) of each statement that staging keeps while the
    /// blank lines above it change, with the entity that stages those.
    pub fn kept_statement_lines(&self) -> Vec<(&str, usize, usize)> {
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
    pub fn blank_lines(&self, side: Side) -> BlankLines<'_> {
        let mut blank_lines = BlankLines::default();
        let tree = self.tree(side);
        let Some(parsed) = &tree.parsed else {
            return blank_lines;
        };
        for container in &self.containers {
            let first = blank_lines.staged.len();
            for (old, new, edit) in container.statement_pieces() {
                let (own, other) = side.pick((old, new), (new, old));
                let Some(own) = own else {
                    continue;
                };
                // A statement on both sides only brings the blank lines that
                // it has more of than on the other side.
                let kept = other.map_or(0, |other| {
                    self.tree(side.other()).blank_lines_above(other).len()
                });
                let above = tree.blank_lines_above(own);
                let mut brought = above.clone().skip(kept).peekable();
                if brought.peek().is_some()
                    && let Some(stager) = self.owner_and_unit_of(edit).map(|(owner, unit)| {
                        if unit.is_some() || !self.is_inside_statement(owner) {
                            (owner, unit)
                        } else {
                            let text = tree.text_of(own);
                            let code_start = own.start + text.len() - text.trim_start().len();
                            self.owner_and_unit_at(side, code_start)
                                .unwrap_or((owner, unit))
                        }
                    })
                {
                    blank_lines
                        .staged
                        .extend(brought.map(|line| (line, stager)));
                }
                blank_lines
                    .inside
                    .push(above.end..parsed.line_of(own.end.saturating_sub(1)) + 1);
            }
            let staged = blank_lines.staged.get_mut(first..).unwrap_or_default();
            if !staged.is_empty() {
                let slides = self.blank_slides(&self.segments_of(container), side);
                for (line, _) in staged {
                    *line = slides.changed.get(line).copied().unwrap_or(*line);
                }
            }
        }
        blank_lines.staged.sort_unstable();
        blank_lines
    }

    /// The edit that puts the byte at `at` of a side in or out of the
    /// composed text. Leading blank lines and line breaks go with the item
    /// their slot belongs to.
    fn edit_at(&self, side: Side, at: usize) -> Option<EditId> {
        self.edit_spans.get(side).at(at)
    }

    pub fn leaves_error(&self, selected: &FastSet<EditId>) -> bool {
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::pairing::pair_file;
    use crate::parsed::parse;

    fn plan_for(path: &str, old: &str, new: &str) -> (String, StagePlan) {
        let language = semdiff_languages::ALL.by_path(path).expect("language");
        let parse_side = |source: &str| {
            let tree = parse_tree(language, source).expect("tree");
            parse(path.to_owned(), Arc::from(source), language, tree).expect("parsed")
        };
        let old_parsed = parse_side(old);
        let new_parsed = parse_side(new);
        let pairs = pair_file(&old_parsed, &new_parsed, false);
        let module = format!("{path}::module");
        let plan = StagePlan::new(
            language,
            module.clone(),
            Some(old_parsed),
            Some(new_parsed),
            &pairs,
            FastMap::default(),
        )
        .expect("stage plan");
        (module, plan)
    }

    #[test]
    fn segments_emit_kept_edited_and_child_entries_in_order() {
        let old = "\
export function work() {
  const a = 1;
  const b = 2;
  return a + b;
}
";
        let new = "\
export function work() {
  const a = 1;
  const b = 3;
  return a + b;
}
";
        let (module, plan) = plan_for("a.ts", old, new);
        let module_segments = plan.segments(&module);
        assert_eq!(module_segments.len(), 2);
        assert!(matches!(
            module_segments[0].kind,
            SegmentKind::Child { entity } if entity.ends_with("work")
        ));
        assert_eq!(module_segments[1].kind, SegmentKind::Kept);

        let SegmentKind::Child { entity: work_id } = module_segments[0].kind else {
            unreachable!();
        };
        let segments = plan.segments(work_id);
        let kinds: Vec<_> = segments.iter().map(|segment| segment.kind).collect();
        assert_eq!(
            kinds,
            vec![
                SegmentKind::Kept,
                SegmentKind::Kept,
                SegmentKind::Edited,
                SegmentKind::Kept,
                SegmentKind::Kept,
            ]
        );
        let edited = &segments[2];
        assert_eq!(edited.owner, Some(work_id));
        assert_eq!(edited.unit, Some(1));
        assert_eq!(
            edited.old_lines,
            Some(LineRange {
                start_line: 3,
                end_line: 3
            })
        );
        assert_eq!(
            edited.new_lines,
            Some(LineRange {
                start_line: 3,
                end_line: 3
            })
        );
        assert!(plan.segments("missing").is_empty());
    }

    #[test]
    fn segments_emit_moved_ends_separately() {
        let old = "\
export function work() {
  const a = 1;
  const b = 2;
  const c = 3;
  return a + b + c;
}
";
        let new = "\
export function work() {
  const b = 2;
  const c = 3;
  const a = 1;
  return a + b + c;
}
";
        let (module, plan) = plan_for("a.ts", old, new);
        let SegmentKind::Child { entity: work_id } = plan.segments(&module)[0].kind else {
            panic!("expected work child segment");
        };
        let segments = plan.segments(work_id);
        let moved: Vec<_> = segments
            .iter()
            .filter(|segment| matches!(segment.kind, SegmentKind::Moved { .. }))
            .collect();
        assert_eq!(moved.len(), 2);
        assert_eq!(moved[0].kind, SegmentKind::Moved { side: Side::Old });
        assert_eq!(moved[0].old_lines.map(|range| range.start_line), Some(2));
        assert_eq!(moved[0].new_lines, None);
        assert_eq!(moved[1].kind, SegmentKind::Moved { side: Side::New });
        assert_eq!(moved[1].old_lines, None);
        assert_eq!(moved[1].new_lines.map(|range| range.start_line), Some(4));
        assert_eq!(moved[0].unit, moved[1].unit);
        assert!(moved[0].unit.is_some());
    }

    #[test]
    fn segments_classify_blank_changes() {
        let old = "\
export function first() {
  return 1;
}
export function second() {
  return 2;
}
";
        let new = "\
export function first() {
  return 1;
}

export function second() {
  return 2;
}
";
        let (module, plan) = plan_for("a.ts", old, new);
        let segments = plan.segments(&module);
        assert!(
            segments
                .iter()
                .any(|segment| segment.kind == SegmentKind::Blank),
            "expected a Blank segment, got {segments:?}"
        );
    }

    /// The (old, new) lines of the module's blank segments, and their units.
    fn blank_segments(old: &str, new: &str) -> Vec<(Option<usize>, Option<usize>, Option<usize>)> {
        let (module, plan) = plan_for("a.ts", old, new);
        let first = |lines: Option<LineRange>| lines.map(|lines| lines.start_line);
        plan.segments(&module)
            .into_iter()
            .filter(|segment| segment.kind == SegmentKind::Blank)
            .map(|segment| {
                (
                    first(segment.old_lines),
                    first(segment.new_lines),
                    segment.unit,
                )
            })
            .collect()
    }

    #[test]
    fn segments_change_the_blank_line_that_git_changes() {
        let (one, two) = ("a();\n\nc();\n", "a();\n\nb();\n\nc();\n");
        // git changes the blank line below `b()`, not the one above it.
        assert_eq!(blank_segments(one, two), [(None, Some(4), Some(1))]);
        assert_eq!(blank_segments(two, one), [(Some(4), None, Some(1))]);
    }

    #[test]
    fn segments_emit_kept_lead_around_child() {
        let old = "\
export class Repo {
  field = 1;

  find(id: string) {
    return id;
  }
}
";
        let new = "\
export class Repo {
  field = 2;

  find(id: string) {
    return id;
  }
}
";
        let (module, plan) = plan_for("a.ts", old, new);
        let SegmentKind::Child { entity: repo_id } = plan.segments(&module)[0].kind else {
            panic!("expected Repo child segment");
        };
        let segments = plan.segments(repo_id);
        let kept_blank = segments.iter().any(|segment| {
            segment.kind == SegmentKind::Kept
                && segment
                    .old_lines
                    .is_some_and(|range| range.start_line <= 3 && 3 <= range.end_line)
                && segment
                    .new_lines
                    .is_some_and(|range| range.start_line <= 3 && 3 <= range.end_line)
        });
        assert!(kept_blank, "expected kept blank line 3, got {segments:?}");
    }

    #[test]
    fn segments_state_the_edit_of_a_childs_changed_line_end() {
        let (module, plan) = plan_for("a.ts", "const a = 1;\n", "const a = 1;\r\n");
        let line = Some(LineRange {
            start_line: 1,
            end_line: 1,
        });
        assert!(
            plan.segments(&module).contains(&Segment {
                kind: SegmentKind::Blank,
                old_lines: line,
                new_lines: line,
                owner: Some(&module),
                unit: Some(1),
            }),
            "{:?}",
            plan.segments(&module)
        );
    }

    #[test]
    fn every_edit_on_a_line_names_its_owner() {
        let kept = "class A {\n  a() { return 1; }\n  b() { return 2; }\n}\n";
        let moved = "class A {\n  a() { return 1; }  \n  b() { return 2; }\n}\n";
        let others = "class B {\n}\nclass C {\n}\n";
        let new = format!("{others}{moved}");
        let (module, plan) = plan_for("a.ts", &format!("{kept}{others}"), &new);
        let line = |text: &str| {
            let start = new.find(text).expect("line");
            start..start + new[start..].find('\n').expect("line break") + 1
        };
        let owners = |text| plan.unit_owners_in(Side::New, &line(text));
        assert_eq!(owners("  a()"), [module.as_str()]);
        assert!(owners("  b()").is_empty());
    }

    #[test]
    fn a_line_end_is_no_edit_of_the_blank_line_above_its_entity() {
        let old = "run();\n\nfunction a() {\n}\nstop();\n";
        let new = "run();\n\n\nfunction a() {\n}\nstop();\n";
        let (_, plan) = plan_for("a.ts", old, new);
        let line_end = new.find("}\n").expect("closing brace") + 1;
        assert_eq!(plan.owner_at(Side::New, line_end), None);
    }

    #[test]
    fn segments_keep_the_lead_of_a_child_whose_line_end_changes() {
        let (module, plan) = plan_for(
            "a.ts",
            "run();\n\nfunction a() {\n}",
            "run();\n\nfunction a() {\n}\n",
        );
        let segments = plan.segments(&module);
        let lead = segments
            .iter()
            .find(|segment| segment.new_lines.is_some_and(|lines| lines.start_line == 2));
        assert_eq!(
            lead.map(|segment| segment.kind),
            Some(SegmentKind::Kept),
            "{segments:?}"
        );
    }
}
