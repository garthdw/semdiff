//! The lines that git changes in a file, and the entity that stages each.

use std::cell::LazyCell;
use std::ops::{Range, RangeInclusive};

use crate::model::{ChangeKind, EntityChange, chain};
use semdiff_lang_api::extract::{Span, is_id_inside};
use semdiff_lang_api::{FastMap, FastSet};
use semdiff_staging::StagePlan;
use semdiff_staging::line_diff::{ChangedRun, LineChanges};
use semdiff_staging::{ChangeUnit, LineContent, LinePair, Side, Sides};

/// Both sides of a file and the runs of lines that git's own line diff
/// changes, as 1-based half-open ranges (old, new).
pub struct FileLines<'t> {
    plan: Option<&'t StagePlan>,
    /// The start and end byte of each line, and its text with the line break.
    texts: Sides<Vec<(usize, usize, &'t str)>>,
    changes: LineChanges,
    /// The changed lines that are blank.
    blank_changes: Sides<FastSet<usize>>,
    /// The changed lines with a non-comment code token on them.
    code_changes: Sides<FastSet<usize>>,
    /// The changed lines holding comment tokens and no code.
    comment_changes: Sides<FastSet<usize>>,
    /// What staging says about each changed line, when the file has a stage
    /// plan: either staged by an entity (and optional change unit), or
    /// changed only in git's alignment.
    provenance: Option<Sides<LineProvenanceMap>>,
    /// The changed blank lines between statements, with the
    /// entity and change unit that stage each.
    blank_line_owners: Sides<LineOwners>,
    /// The added, deleted or moved entity that takes along each blank line
    /// that git keeps: a row can show one as changed all the same.
    kept_blank_owners: Sides<FastMap<usize, String>>,
    /// The file's changed entities by id: an edit of any other entity (a
    /// member reindented with its class) has no rows of its own.
    changed: FastMap<String, ChangedEntity>,
    /// The blank changed lines each entity stages, when the file has a stage
    /// plan to say so.
    slid_owners: Option<FastMap<String, SlidLines>>,
    /// The last line of the side without a final line break, when git
    /// changes it only to add or drop that break (or to append a line).
    pub relined_end: Option<RelinedEnd>,
    /// The changed entities that a syntax error keeps from being staged: no
    /// row stages them.
    refused: FastSet<String>,
}

type LineProvenanceMap = FastMap<usize, LineProvenance>;

enum LineProvenance {
    /// Staged by an entity (whose edit takes in the line's first non-blank
    /// byte, or its start when blank), and its change unit that does.
    /// `others` have a change unit elsewhere on the line, such as at its end.
    Staged {
        owner: String,
        unit: Option<usize>,
        others: Vec<String>,
    },
    /// Changed only in git's alignment: no edit takes it in and its entity
    /// stages nothing. Holds the entity staging an identical neighbouring
    /// line, when one does.
    GitOnly { twin_owner: Option<String> },
}

struct ChangedEntity {
    breadcrumb: String,
    lines: EntityLines,
}

type EntityLines = Sides<Option<RangeInclusive<usize>>>;

fn entity_lines(entity: &EntityChange) -> EntityLines {
    Sides {
        old: entity.old_span.as_ref().map(Span::lines),
        new: entity.new_span.as_ref().map(Span::lines),
    }
}

/// Whether `inner` lies within `outer` on a side that both are on.
fn holds(side: Side, outer: &EntityLines, inner: &EntityLines) -> bool {
    outer
        .get(side)
        .as_ref()
        .zip(inner.get(side).as_ref())
        .is_some_and(|(outer, inner)| outer.start() <= inner.start() && inner.end() <= outer.end())
}

/// A line that is the same text on both sides but gained (or lost) the line
/// break after it, as the last line of the file.
#[derive(Clone, Copy)]
pub struct RelinedEnd {
    pub old: usize,
    pub new: usize,
    pub gained: bool,
}

impl RelinedEnd {
    /// `unbroken`, (number, text), is the last line of the side without a
    /// final line break (the old side when the break was `gained`); its twin
    /// is the line of the same text, but for indentation, among `others`, the
    /// other side's changed lines.
    pub fn between<'a>(
        unbroken: (usize, &str),
        mut others: impl Iterator<Item = (usize, &'a str)>,
        gained: bool,
    ) -> Option<Self> {
        let (number, text) = unbroken;
        let (twin, _) = others.find(|&(_, other)| other.trim_start() == text.trim_start())?;
        let (old, new) = if gained {
            (number, twin)
        } else {
            (twin, number)
        };
        Some(Self { old, new, gained })
    }

    /// From both sides' text and git's changed lines, (old, new) ranges.
    fn of_texts(old_text: &str, new_text: &str, changes: &[ChangedRun]) -> Option<Self> {
        fn unbroken(text: &str) -> Option<(usize, &str)> {
            (!text.is_empty() && !text.ends_with('\n'))
                .then(|| text_lines(text).enumerate().last())
                .flatten()
                .map(|(index, line)| (index + 1, line))
        }
        fn numbered<'a>(
            text: &'a str,
            range: &Range<usize>,
        ) -> impl Iterator<Item = (usize, &'a str)> {
            text_lines(text)
                .enumerate()
                .skip(range.start.saturating_sub(1))
                .take(range.len())
                .map(|(index, line)| (index + 1, line))
        }
        let gained = || {
            let last = unbroken(old_text)?;
            let (_, new) = changes.iter().find(|(old, _)| old.contains(&last.0))?;
            Self::between(last, numbered(new_text, new), true)
        };
        let lost = || {
            let last = unbroken(new_text)?;
            let (old, _) = changes.iter().find(|(_, new)| new.contains(&last.0))?;
            Self::between(last, numbered(old_text, old), false)
        };
        gained().or_else(lost)
    }
}

/// A text's lines without their carriage returns: `str::lines` keeps the one
/// ending a last line that has no line feed.
pub fn text_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
}

/// The runs of consecutive numbers in `lines`, which ascend.
fn stretches(lines: impl Iterator<Item = usize>) -> Vec<Range<usize>> {
    let mut stretches: Vec<Range<usize>> = Vec::new();
    for line in lines {
        match stretches.last_mut() {
            Some(last) if last.end == line => last.end += 1,
            _ => stretches.push(line..line + 1),
        }
    }
    stretches
}

type LineOwners = FastMap<usize, (String, Option<usize>)>;

/// The blank lines above changed statements that `plan` stages, excluding
/// entities refused due to syntax errors. Those are staged by git's lines, so
/// a blank line in their edits, by `provenance`, is theirs.
fn blank_line_owners(
    plan: &StagePlan,
    side: Side,
    provenance: Option<&LineProvenanceMap>,
) -> LineOwners {
    let is_refused = |line: usize| {
        matches!(
            provenance.and_then(|provenance| provenance.get(&line)),
            Some(LineProvenance::Staged { owner, .. }) if plan.refusal(owner).is_some()
        )
    };
    plan.blank_lines(side)
        .staged
        .into_iter()
        .filter(|(line, (owner, _))| plan.refusal(owner).is_none() && !is_refused(*line))
        .map(|(line, (owner, unit))| (line, (owner.to_owned(), unit)))
        .collect()
}

/// The side and line of a row that shows one side only.
pub fn one_sided(old: Option<usize>, new: Option<usize>) -> Option<(Side, usize)> {
    match (old, new) {
        (Some(line), None) => Some((Side::Old, line)),
        (None, Some(line)) => Some((Side::New, line)),
        _ => None,
    }
}

/// git's changed lines of each side that one entity stages outside the lines of
/// its units, ascending: blank lines, and what they moved past.
type SlidLines = Sides<Vec<usize>>;

impl<'t> FileLines<'t> {
    /// Whether the old and the new line end in a carriage return.
    pub fn carriage_returns(&self, old: usize, new: usize) -> (bool, bool) {
        let ends_in_one = |side: Side, line: usize| {
            self.text(side, line)
                .is_some_and(|(_, text)| text.strip_suffix('\n').unwrap_or(text).ends_with('\r'))
        };
        (ends_in_one(Side::Old, old), ends_in_one(Side::New, new))
    }

    /// The changes are git's own (xdiff, indent heuristic), because those are
    /// the line identities poorgit's patches use.
    pub fn new(
        old_text: &'t str,
        new_text: &'t str,
        plan: Option<&'t StagePlan>,
        entities: &[EntityChange],
    ) -> Self {
        let changes = match plan {
            Some(plan) => plan.line_changes().clone(),
            None => LineChanges::between(old_text, new_text),
        };
        let line_starts = Sides::of(|side| {
            let mut offset = 0;
            side.pick(old_text, new_text)
                .split_inclusive('\n')
                .map(|line| {
                    let start = offset;
                    offset += line.len();
                    (start, offset, line)
                })
                .collect::<Vec<(usize, usize, &str)>>()
        });
        let changed_lines = |side: Side| {
            changes
                .changes()
                .iter()
                .flat_map(move |(old, new)| side.pick(old, new).clone())
        };
        let blank_changes: Sides<FastSet<usize>> = Sides::of(|side| {
            let lines = line_starts.get(side);
            changed_lines(side)
                .filter(|line| {
                    lines
                        .get(line.wrapping_sub(1))
                        .is_some_and(|&(_, _, text)| text.trim().is_empty())
                })
                .collect()
        });
        let classify_content = |side: Side| {
            let lines = line_starts.get(side);
            let mut code = FastSet::default();
            let mut comments = FastSet::default();
            for line in changed_lines(side) {
                let Some(&(start, end, text)) = lines.get(line.wrapping_sub(1)) else {
                    continue;
                };
                match plan.and_then(|plan| plan.line_content(side, start..end)) {
                    Some(LineContent::Code) => {
                        code.insert(line);
                    }
                    Some(LineContent::Comment) => {
                        comments.insert(line);
                    }
                    Some(LineContent::DelimiterOnly) => {}
                    None if text.contains(char::is_alphanumeric) => {
                        code.insert(line);
                    }
                    None => {}
                }
            }
            (code, comments)
        };
        let (old_code, old_comments) = classify_content(Side::Old);
        let (new_code, new_comments) = classify_content(Side::New);
        let code_changes = Sides {
            old: old_code,
            new: new_code,
        };
        let comment_changes = Sides {
            old: old_comments,
            new: new_comments,
        };
        let provenance = plan.map(|plan| {
            let classify = |side: Side| {
                let blanks = blank_changes.get(side);
                let code = code_changes.get(side);
                let comments = comment_changes.get(side);
                let other_lines = LazyCell::new(|| {
                    text_lines(side.pick(new_text, old_text)).collect::<FastSet<&str>>()
                });
                let starts = line_starts.get(side);
                let line_at = |number: usize| {
                    starts
                        .get(number.checked_sub(1)?)
                        .map(|&(start, _, line)| (start, line))
                };
                let at = |number: usize| {
                    let (start, line) = line_at(number)?;
                    let indent = if blanks.contains(&number) {
                        0
                    } else {
                        line.len() - line.trim_start().len()
                    };
                    Some((start + indent, line.trim()))
                };
                // The entity staging the nearest identical line next to
                // `number`, either way.
                let twin_owner = |number: usize, text: &str| {
                    [1, -1].into_iter().find_map(|step: isize| {
                        let mut other = number;
                        loop {
                            other = other.checked_add_signed(step)?;
                            let (byte, other_text) = at(other)?;
                            if other_text != text || text.is_empty() {
                                return None;
                            }
                            if let Some(owner) = plan.owner_at(side, byte) {
                                return Some(owner.to_owned());
                            }
                        }
                    })
                };
                let mut map = LineProvenanceMap::default();
                for number in changes
                    .changes()
                    .iter()
                    .flat_map(move |(old, new)| side.pick(old, new).clone())
                {
                    let Some(((byte, text), (start, line))) = at(number).zip(line_at(number))
                    else {
                        continue;
                    };
                    let owner = plan.owner_and_unit_at(side, byte);
                    // A line that moves with its class is a member's change
                    // when the member's indentation changed too.
                    let reindented =
                        plan.indentation_owner_at(side, start)
                            .filter(|(member, _)| {
                                owner.is_none_or(|(owner, _)| is_id_inside(member, owner))
                            });
                    let kept_on_both_sides = || {
                        (code.contains(&number) || comments.contains(&number))
                            && text_lines(line).all(|line| other_lines.contains(line))
                    };
                    match reindented.or(owner) {
                        Some((owner, unit)) => {
                            map.insert(
                                number,
                                LineProvenance::Staged {
                                    owner: owner.to_owned(),
                                    unit,
                                    others: plan
                                        .unit_owners_in(side, &(start..start + line.len()))
                                        .into_iter()
                                        .filter(|&other| other != owner)
                                        .map(str::to_owned)
                                        .collect(),
                                },
                            );
                        }
                        None if plan.stages_nothing_at(side, byte) || kept_on_both_sides() => {
                            map.insert(
                                number,
                                LineProvenance::GitOnly {
                                    twin_owner: twin_owner(number, text),
                                },
                            );
                        }
                        None => {}
                    }
                }
                map
            };
            Sides {
                old: classify(Side::Old),
                new: classify(Side::New),
            }
        });
        let blank_line_owners = plan.map_or_default(|plan| {
            Sides::of(|side| {
                blank_line_owners(
                    plan,
                    side,
                    provenance
                        .as_ref()
                        .map(|lines: &Sides<LineProvenanceMap>| lines.get(side)),
                )
            })
        });
        let kept_blank_owners = plan.map_or_default(|plan| {
            // Placing or removing an entity takes along the blank lines above
            // it. Changing one in place does not.
            let placed: FastSet<&str> = entities
                .iter()
                .filter(|entity| {
                    entity.moved || matches!(entity.change, ChangeKind::Added | ChangeKind::Deleted)
                })
                .map(|entity| entity.id.as_str())
                .collect();
            let owners = |side: Side| {
                let (text, changed) = (side.pick(old_text, new_text), blank_changes.get(side));
                let mut start = 0;
                (1..)
                    .zip(text.split_inclusive('\n'))
                    .filter_map(|(number, line)| {
                        let at = start;
                        start += line.len();
                        if !line.trim().is_empty() || changed.contains(&number) {
                            return None;
                        }
                        let owner = plan.owner_at(side, at)?;
                        placed.contains(owner).then(|| (number, owner.to_owned()))
                    })
                    .collect()
            };
            Sides::of(owners)
        });
        let relined_end = RelinedEnd::of_texts(old_text, new_text, changes.changes());
        let mut lines = Self {
            plan,
            texts: line_starts,
            blank_changes,
            code_changes,
            comment_changes,
            changes,
            provenance,
            blank_line_owners,
            kept_blank_owners,
            changed: entities
                .iter()
                .map(|entity| {
                    let changed = ChangedEntity {
                        breadcrumb: chain(entity, " → "),
                        lines: entity_lines(entity),
                    };
                    (entity.id.clone(), changed)
                })
                .collect(),
            slid_owners: None,
            relined_end,
            refused: plan.map_or_default(|plan| {
                entities
                    .iter()
                    .filter(|entity| plan.refusal(&entity.id).is_some())
                    .map(|entity| entity.id.clone())
                    .collect()
            }),
        };
        lines.slid_owners = plan.map(|plan| {
            let mut owned = lines.slid_owners();
            // A statement that only a blank line moved past is in no unit's
            // lines, though git can change it and keep the blank line.
            for (owner, old, new) in plan.kept_statement_lines() {
                if lines.is_changed(Some(old), Some(new)) {
                    let slid = owned.entry(owner.to_owned()).or_default();
                    slid.old.push(old);
                    slid.new.push(new);
                }
            }
            for slid in owned.values_mut() {
                for lines in [&mut slid.old, &mut slid.new] {
                    lines.sort_unstable();
                    lines.dedup();
                }
            }
            owned
        });
        lines
    }

    pub fn refuses(&self, entity: &str) -> bool {
        self.refused.contains(entity)
    }

    /// The entity that stages a row's line, its new one first.
    pub fn row_owner(
        &self,
        old: Option<usize>,
        new: Option<usize>,
    ) -> Option<(&str, Option<usize>)> {
        new.and_then(|line| self.owner_and_unit(Side::New, line))
            .or_else(|| old.and_then(|line| self.owner_and_unit(Side::Old, line)))
    }

    /// Whether the line is staged by an entity that holds `entity` on a side,
    /// and not by a change unit of `entity`.
    pub fn is_holders(&self, side: Side, line: usize, entity: &str) -> bool {
        let lines = |id: &str| Some(&self.changed.get(id)?.lines);
        let edits = || {
            self.others_on(side, line)
                .iter()
                .any(|other| other == entity)
        };
        self.owner(side, line)
            .filter(|&owner| owner != entity && !edits())
            .and_then(lines)
            .zip(lines(entity))
            .is_some_and(|(holder, held)| {
                holder.get(side) != held.get(side) && holds(side, holder, held)
            })
    }

    /// Whether a changed entity is on both sides.
    fn is_paired(&self, entity: &str) -> bool {
        self.changed
            .get(entity)
            .is_some_and(|changed| changed.lines.old.is_some() && changed.lines.new.is_some())
    }

    fn provenance_at(&self, side: Side, line: usize) -> Option<&LineProvenance> {
        self.provenance.as_ref()?.get(side).get(&line)
    }

    fn owner(&self, side: Side, line: usize) -> Option<&str> {
        self.owner_and_unit(side, line).map(|(owner, _)| owner)
    }

    /// The entity that stages the line, and its change unit that does.
    fn owner_and_unit(&self, side: Side, line: usize) -> Option<(&str, Option<usize>)> {
        match self.provenance_at(side, line)? {
            LineProvenance::Staged { owner, unit, .. } => Some((owner.as_str(), *unit)),
            LineProvenance::GitOnly { .. } => None,
        }
    }

    /// The entities that have a change unit on the line without being its
    /// owner.
    fn others_on(&self, side: Side, line: usize) -> &[String] {
        match self.provenance_at(side, line) {
            Some(LineProvenance::Staged { others, .. }) => others,
            _ => &[],
        }
    }

    fn stray_twin(&self, side: Side, line: usize) -> Option<&str> {
        match self.provenance_at(side, line)? {
            LineProvenance::GitOnly { twin_owner } => twin_owner.as_deref(),
            LineProvenance::Staged { .. } => None,
        }
    }

    /// The bytes and the text of a line.
    fn text(&self, side: Side, line: usize) -> Option<(Range<usize>, &'t str)> {
        let &(start, end, text) = self.texts.get(side).get(line.checked_sub(1)?)?;
        Some((start..end, text))
    }

    /// Whether the line has a word on it. Blank lines and closing brackets are
    /// all alike, so that git pairs one with another says nothing.
    fn has_code(&self, side: Side, line: usize) -> bool {
        self.text(side, line)
            .is_some_and(|(_, text)| text.contains(char::is_alphanumeric))
    }

    /// Whether staging leaves the line alone: no edit touches it, and none of
    /// the lines it changed with, `opposite`, is the same one with text added,
    /// which is an edit of that line only.
    fn is_kept(&self, side: Side, line: usize, opposite: &Range<usize>) -> bool {
        // The line break, and so all of a blank line, can go with the line
        // below.
        let Some((bytes, text)) = self
            .text(side, line)
            .map(|(bytes, text)| (bytes, text.trim_end()))
            .filter(|(_, text)| !text.is_empty())
        else {
            return false;
        };
        let gained_text = || {
            opposite.clone().any(|longer| {
                self.text(side.other(), longer).is_some_and(|(_, longer)| {
                    let mut longer = longer.chars();
                    text.trim_start()
                        .chars()
                        .all(|character| longer.any(|other| other == character))
                })
            })
        };
        self.plan
            .is_some_and(|plan| !plan.is_edited(side, &(bytes.start..bytes.start + text.len())))
            && !gained_text()
    }

    fn has_content(&self, side: Side, line: usize) -> bool {
        self.code_changes.get(side).contains(&line)
            || self.comment_changes.get(side).contains(&line)
    }

    fn is_stray_line(&self, side: Side, line: usize) -> bool {
        matches!(
            self.provenance_at(side, line),
            Some(LineProvenance::GitOnly { .. })
        )
    }

    /// The change unit of `entity` that stages a row of one blank line.
    pub fn blank_row_unit(
        &self,
        entity: &str,
        old: Option<usize>,
        new: Option<usize>,
    ) -> Option<usize> {
        let (side, line) = one_sided(old, new)?;
        let (owner, unit) = self.blank_line_owner(side, line)?;
        unit.filter(|_| owner == entity)
    }

    pub fn blank_line_owner(&self, side: Side, line: usize) -> Option<&(String, Option<usize>)> {
        self.blank_line_owners.get(side).get(&line)
    }

    /// The changed entity that stages a row of one blank line, with its
    /// breadcrumb.
    pub fn blank_row_owner(&self, old: Option<usize>, new: Option<usize>) -> Option<(&str, &str)> {
        let (side, line) = one_sided(old, new)?;
        let owner = self
            .blank_line_owner(side, line)
            .map(|(owner, _)| owner.as_str())
            .or_else(|| {
                if self.blank_changes.get(side).contains(&line) {
                    self.slid_owners
                        .as_ref()?
                        .iter()
                        .find_map(|(owner, lines)| {
                            lines
                                .get(side)
                                .binary_search(&line)
                                .is_ok()
                                .then_some(owner.as_str())
                        })
                } else {
                    self.kept_blank_owners
                        .get(side)
                        .get(&line)
                        .map(String::as_str)
                }
            })?;
        Some((owner, &self.changed.get(owner)?.breadcrumb))
    }

    /// The blank changed lines, and the stray lines of a change that only
    /// adds or only removes, by the entity `semdiff patch` stages
    /// them with: the one whose edit takes in the line. git slides lines
    /// within such a change (the blank line after an added function, where
    /// the function's own is the one before it; an unchanged function's `}`
    /// that git pairs with the added one's at the end of a file without a
    /// final line break), so a line no edit takes in goes with the nearest
    /// line of its change that one does, the one above on a tie, else with
    /// the entity staging an identical line next to it.
    fn slid_owners(&self) -> FastMap<String, SlidLines> {
        // Each changed line of one side, whether it may slide (blank, or
        // stray) and who stages it.
        let owners = |numbers: &Range<usize>, side: Side, one_sided: bool| {
            let blanks = self.blank_changes.get(side);
            numbers
                .clone()
                .map(|number| {
                    let slides = blanks.contains(&number)
                        || one_sided
                            && self.is_stray_line(side, number)
                            && !self.has_content(side, number);
                    let owner = self
                        .blank_line_owner(side, number)
                        .map(|(owner, _)| owner.as_str())
                        .or_else(|| self.owner(side, number));
                    (number, slides, owner)
                })
                .collect::<Vec<_>>()
        };
        let mut owned: FastMap<String, SlidLines> = FastMap::default();
        for (old, new) in self.changes.changes() {
            let one_sided = old.is_empty() || new.is_empty();
            let (old_side, new_side) = (
                owners(old, Side::Old, one_sided),
                owners(new, Side::New, one_sided),
            );
            let slid = |&(_, slides, _): &(usize, bool, Option<&str>)| slides;
            if !old_side.iter().chain(&new_side).any(slid) {
                continue;
            }
            fn nearest<'o>(
                lines: &[(usize, bool, Option<&'o str>)],
                number: usize,
            ) -> Option<&'o str> {
                lines
                    .iter()
                    .filter_map(|&(other, _, owner)| Some((other.abs_diff(number), owner?)))
                    .min_by_key(|&(distance, _)| distance)
                    .map(|(_, owner)| owner)
            }
            for side in Side::BOTH {
                let (own, other) = side.pick((&old_side, &new_side), (&new_side, &old_side));
                for &(number, _, owner) in own.iter().filter(|line| slid(line)) {
                    let Some(owner) = owner
                        .or_else(|| nearest(own, number))
                        .or_else(|| other.iter().find_map(|&(.., owner)| owner))
                        .or_else(|| self.stray_twin(side, number))
                    else {
                        continue;
                    };
                    owned
                        .entry(owner.to_owned())
                        .or_default()
                        .get_mut(side)
                        .push(number);
                }
            }
        }
        owned
    }

    /// The runs of git's changed lines that belong to the entity, clipped to
    /// them (1-based, half-open); hidden lines included. An entity added or
    /// deleted whole uses its own span (minus separately shown members) and
    /// the lines it stages next to it (`whole_lines`), since git can pair its
    /// closing line with a neighbour's. So does a moved one, on both sides.
    /// An entity with change units owns only their lines, as `semdiff patch
    /// --entity` changes only those (not its children's or other entities').
    /// Where git takes one end of a change for a copy elsewhere, the two ends
    /// are compared with each other (`changed_past_copies`).
    /// Blank lines go with the entity that stages them (see `slid_owners`).
    pub fn runs_of(&self, entity: &EntityChange, units: &[ChangeUnit]) -> Vec<ChangedRun> {
        if matches!(entity.change, ChangeKind::Added | ChangeKind::Deleted) {
            let own_runs = |span: &Option<Span>, nested: &[RangeInclusive<usize>], side: Side| {
                let Some(span) = span else {
                    return Vec::new();
                };
                stretches(self.whole_lines(&entity.id, span, side).filter(|&line| {
                    !contains_line(nested, line)
                        || self.owner(side, line) == Some(entity.id.as_str())
                }))
            };
            let runs = match entity.change {
                ChangeKind::Added => {
                    let mut runs = self.runs_in(self.owned_lines(Side::Old, entity), None);
                    runs.extend(
                        own_runs(&entity.new_span, &entity.nested_lines, Side::New)
                            .into_iter()
                            .map(|new| (0..0, new)),
                    );
                    runs
                }
                ChangeKind::Deleted => {
                    let mut runs = self.runs_in(None, self.owned_lines(Side::New, entity));
                    runs.extend(
                        own_runs(&entity.old_span, &entity.old_nested_lines, Side::Old)
                            .into_iter()
                            .map(|old| (old, 0..0)),
                    );
                    runs
                }
                _ => Vec::new(),
            };
            return self.without_members(runs, entity, &[]);
        }
        let mut runs = if !units.is_empty() && !entity.moved {
            self.runs_of_units(entity, units)
        } else if entity.moved
            && let Some((old, new)) = entity.old_span.as_ref().zip(entity.new_span.as_ref())
        {
            // git can pair a line at one end of the move with a neighbour's,
            // and so change it at the other end only.
            let ends = (
                old.start_line..old.end_line + 1,
                new.start_line..new.end_line + 1,
            );
            self.without_members(vec![ends], entity, &[])
        } else {
            let Sides { old, new } = entity_lines(entity);
            let ends = (
                old.or_else(|| self.owned_lines(Side::Old, entity)),
                new.or_else(|| self.owned_lines(Side::New, entity)),
            );
            match self.changed_past_copies(ends.clone(), std::slice::from_ref(&ends)) {
                // The statement around a declaration stages its lines.
                Some(compared)
                    if self
                        .plan
                        .is_some_and(|plan| plan.is_inside_statement(&entity.id)) =>
                {
                    compared
                }
                Some(compared) => self.without_members(compared.clone(), entity, &compared),
                None => self.runs_in(ends.0, ends.1),
            }
        };
        if let Some(blank) = self
            .slid_owners
            .as_ref()
            .and_then(|owners| owners.get(&entity.id))
        {
            // (this side, other side) of a run.
            let sides = |(old, new): &ChangedRun, side: Side| {
                let (own, other) = side.pick((old, new), (new, old));
                (own.clone(), other.clone())
            };
            for side in Side::BOTH {
                for &line in blank.get(side) {
                    if runs.iter().any(|run| sides(run, side).0.contains(&line)) {
                        continue;
                    }
                    // A line next to a run's joins it; else it pairs with a
                    // run of its change that has no lines on its side.
                    let changed_with = self.changed_with(side, line);
                    let joined = runs
                        .iter()
                        .position(|run| {
                            let (own, _) = sides(run, side);
                            !own.is_empty() && (own.end == line || own.start == line + 1)
                        })
                        .or_else(|| {
                            runs.iter().position(|run| {
                                let (own, other) = sides(run, side);
                                own.is_empty() && changed_with.contains(&other.start)
                            })
                        });
                    let index = joined.unwrap_or_else(|| {
                        runs.push((0..0, 0..0));
                        runs.len() - 1
                    });
                    let Some(run) = runs.get_mut(index) else {
                        continue;
                    };
                    let own = side.pick(&mut run.0, &mut run.1);
                    *own = if Range::is_empty(own) {
                        line..line + 1
                    } else {
                        own.start.min(line)..own.end.max(line + 1)
                    };
                }
            }
        }
        runs
    }

    /// The runs of changed lines that the change units of `entity` stage, apart
    /// from a move of it.
    pub fn runs_of_units(&self, entity: &EntityChange, units: &[ChangeUnit]) -> Vec<ChangedRun> {
        let mut runs: Vec<ChangedRun> = Vec::new();
        let mut compared: Vec<ChangedRun> = Vec::new();
        let lines: Vec<LinePair> = units.iter().map(ChangeUnit::lines).collect();
        for (unit, ends) in units.iter().zip(&lines) {
            // The ends of a statement that moved have the same text.
            let own = (!unit.moved)
                .then(|| self.changed_past_copies(ends.clone(), &lines))
                .flatten();
            compared.extend(own.iter().flatten().cloned());
            for (old, new) in own.unwrap_or_else(|| self.runs_in(ends.0.clone(), ends.1.clone())) {
                match runs.last_mut() {
                    Some((last_old, last_new))
                        if last_old.end == old.start && last_new.end == new.start =>
                    {
                        last_old.end = old.end;
                        last_new.end = new.end;
                    }
                    _ => runs.push((old, new)),
                }
            }
        }
        self.without_members(runs, entity, &compared)
    }

    /// From the first to the last line of a side that `entity` stages. One
    /// that was put around others indents them anew, so it has lines on the
    /// side that it is not on.
    fn owned_lines(&self, side: Side, entity: &EntityChange) -> Option<RangeInclusive<usize>> {
        let provenance = self.provenance.as_ref()?.get(side);
        let owned = provenance.iter().filter_map(|(&line, state)| match state {
            LineProvenance::Staged { owner, .. } if *owner == entity.id => Some(line),
            _ => None,
        });
        let (first, last) = owned.fold(None, |range: Option<(usize, usize)>, line| {
            Some(range.map_or((line, line), |(first, last)| {
                (first.min(line), last.max(line))
            }))
        })?;
        Some(first..=last)
    }

    /// The lines that an entity added or deleted whole shows on its side: its
    /// span, and past either end each changed line with code that it
    /// stages, with the changed blank lines between.
    pub fn whole_lines(&self, entity: &str, span: &Span, side: Side) -> RangeInclusive<usize> {
        let owner = |line: usize| self.owner(side, line);
        let blanks = self.blank_changes.get(side);
        let blank =
            |line: usize| blanks.contains(&line) && owner(line).is_none_or(|owner| owner == entity);
        let staged = |line: usize| !blanks.contains(&line) && owner(line) == Some(entity);
        // The furthest line with code that `entity` stages, stepping from
        // `from` over blank lines.
        let reach = |from: usize, step: isize| {
            let mut reached = from;
            let mut line = from;
            while let Some(next) = line.checked_add_signed(step).filter(|&next| next > 0) {
                if staged(next) {
                    reached = next;
                } else if !blank(next) {
                    break;
                }
                line = next;
            }
            reached
        };
        reach(span.start_line, -1)..=reach(span.end_line, 1)
    }

    /// The runs of an entity without the lines that another changed entity
    /// stages: a member that moved out of or into it, or one that changed on
    /// its own between lines of one of its units. `compared`: the runs that
    /// are not git's (`changed_past_copies`).
    fn without_members(
        &self,
        runs: Vec<ChangedRun>,
        entity: &EntityChange,
        compared: &[ChangedRun],
    ) -> Vec<ChangedRun> {
        let own = entity_lines(entity);
        let members: Vec<&EntityLines> = self
            .changed
            .iter()
            .filter(|(id, _)| **id != entity.id)
            .map(|(_, changed)| &changed.lines)
            .filter(|lines| {
                Side::BOTH
                    .into_iter()
                    .any(|side| own.get(side) != lines.get(side) && holds(side, &own, lines))
            })
            .collect();
        // A member that leaves or joins a class that moves too names both of
        // its ends, whichever of the two stages them.
        let changing_holder: Vec<&EntityLines> = members
            .iter()
            .copied()
            .filter(|lines| {
                entity.moved
                    && lines.old.is_some()
                    && lines.new.is_some()
                    && holds(Side::Old, &own, lines) != holds(Side::New, &own, lines)
            })
            .collect();
        let on_any = |members: &[&EntityLines], side: Side, line: usize| {
            members.iter().any(|lines| {
                lines
                    .get(side)
                    .as_ref()
                    .is_some_and(|lines| lines.contains(&line))
            })
        };
        let is_compared = |side: Side, line: usize| {
            compared
                .iter()
                .any(|(old, new)| side.pick(old, new).contains(&line))
        };
        let inside_statement = self
            .plan
            .is_some_and(|plan| plan.is_inside_statement(&entity.id));
        let own_line = |side: Side, line: usize| {
            if on_any(&changing_holder, side, line) {
                return false;
            }
            // A move leaves the text of its lines alone: one that changes is
            // named by the unit that changes it.
            if entity.moved
                && !inside_statement
                && self
                    .others_on(side, line)
                    .iter()
                    .any(|other| *other != entity.id && self.changed.contains_key(other))
            {
                return false;
            }
            if let Some((owner, unit)) = self.owner_and_unit(side, line) {
                return owner == entity.id
                    // The statement around it stages this end.
                    || entity.moved && inside_statement && unit.is_some()
                    || self.others_on(side, line).contains(&entity.id)
                    || !self.changed.contains_key(owner)
                    || entity.moved
                        && self.is_holders(side, line, &entity.id)
                        && self.is_paired(owner);
            }
            // Content (code or comments) that only git moves is of an entity
            // that stages nothing.
            let moved_by_git_only = self.is_stray_line(side, line)
                && self.has_content(side, line)
                && !is_compared(side, line);
            !moved_by_git_only && !on_any(&members, side, line)
        };
        let own_pieces = |side: Side, lines: &Range<usize>, opposite: &Range<usize>| {
            stretches(lines.clone().filter(|&line| {
                own_line(side, line)
                    && !(is_compared(side, line) && self.is_kept(side, line, opposite))
            }))
        };
        let mut kept = Vec::new();
        for (old, new) in runs {
            let (old_pieces, new_pieces) = (
                own_pieces(Side::Old, &old, &new),
                own_pieces(Side::New, &new, &old),
            );
            let whole = |pieces: &[Range<usize>], lines: &Range<usize>| {
                lines.is_empty() || pieces == std::slice::from_ref(lines)
            };
            if whole(&old_pieces, &old) && whole(&new_pieces, &new) {
                kept.push((old, new));
                continue;
            }
            kept.extend(
                old_pieces
                    .into_iter()
                    .map(|piece| (piece, new.start..new.start)),
            );
            kept.extend(
                new_pieces
                    .into_iter()
                    .map(|piece| (old.start..old.start, piece)),
            );
        }
        kept
    }

    /// The blank lines (old, new) that moved along above a moved entity:
    /// removed above its old place, added above its new one, and staged with
    /// it.
    pub fn blanks_moved_along<'e>(
        &'e self,
        entities: &'e [EntityChange],
    ) -> impl Iterator<Item = (usize, usize)> + 'e {
        let Sides {
            old: old_blanks,
            new: new_blanks,
        } = &self.blank_changes;
        entities
            .iter()
            .filter(|entity| entity.moved)
            .filter_map(|entity| entity.old_span.as_ref().zip(entity.new_span.as_ref()))
            .flat_map(move |(old, new)| {
                (1..old.start_line)
                    .rev()
                    .zip((1..new.start_line).rev())
                    .take_while(|(old, new)| old_blanks.contains(old) && new_blanks.contains(new))
            })
    }

    /// git's changed lines outside the spans of every entity but `module`:
    /// what a module entity whose own tokens did not change (a final
    /// newline) stands for.
    pub fn outside(&self, entities: &[EntityChange], module: &str) -> Vec<LinePair> {
        // The stretches of `range` that no other entity's span covers.
        let keep = |range: &Range<usize>, span: fn(&EntityChange) -> Option<&Span>| {
            let mut kept: Vec<RangeInclusive<usize>> = Vec::new();
            for line in range.clone().filter(|line| {
                !entities
                    .iter()
                    .filter(|entity| entity.id != module)
                    .filter_map(span)
                    .any(|span| span.lines().contains(line))
            }) {
                match kept.last_mut() {
                    Some(last) if *last.end() + 1 == line => *last = *last.start()..=line,
                    _ => kept.push(line..=line),
                }
            }
            kept
        };
        self.changes
            .changes()
            .iter()
            .flat_map(|(old, new)| {
                let removed = keep(old, |entity| entity.old_span.as_ref())
                    .into_iter()
                    .map(|lines| (Some(lines), None));
                let added = keep(new, |entity| entity.new_span.as_ref())
                    .into_iter()
                    .map(|lines| (None, Some(lines)));
                removed.chain(added).collect::<Vec<LinePair>>()
            })
            .collect()
    }

    /// The runs of changed lines between the two ends of a change, where git
    /// pairs code of one end with a copy outside `units`, all the changes that
    /// stage together (a new class took the name of a renamed one). `None`
    /// where git's runs are right.
    fn changed_past_copies(
        &self,
        (old_lines, new_lines): LinePair,
        units: &[LinePair],
    ) -> Option<Vec<ChangedRun>> {
        let ends = Sides {
            old: old_lines?,
            new: new_lines?,
        };
        let is_taken_elsewhere = |side: Side| {
            let is_staged_too = |other: usize| {
                // Most lines have their other end in the same unit.
                ends.get(side.other()).contains(&other)
                    || units.iter().any(|(old, new)| {
                        side.pick(new, old)
                            .as_ref()
                            .is_some_and(|lines| lines.contains(&other))
                    })
            };
            ends.get(side).clone().any(|line| {
                self.has_code(side, line)
                    && self.changes.other_of_unchanged(side, line).map_or_else(
                        || self.is_stray_line(side, line),
                        |other| !is_staged_too(other),
                    )
            })
        };
        if !Side::BOTH.into_iter().any(is_taken_elsewhere) {
            return None;
        }
        let before = Sides::of(|side| ends.get(side).start().saturating_sub(1));
        let text = |side: Side| {
            // The end of a span can be past the last line.
            self.texts
                .get(side)
                .iter()
                .take(*ends.get(side).end())
                .skip(*before.get(side))
                .map(|&(_, _, text)| text)
                .collect::<String>()
        };
        let own = LineChanges::between(&text(Side::Old), &text(Side::New))
            .changes()
            .iter()
            .map(|(old, new)| {
                (
                    old.start + before.old..old.end + before.old,
                    new.start + before.new..new.end + before.new,
                )
            })
            .collect();
        Some(own)
    }

    fn runs_in(
        &self,
        old_lines: Option<RangeInclusive<usize>>,
        new_lines: Option<RangeInclusive<usize>>,
    ) -> Vec<ChangedRun> {
        let clip = |range: &Range<usize>, lines: &Option<RangeInclusive<usize>>| {
            lines.as_ref().map_or(0..0, |lines| {
                let start = range.start.max(*lines.start());
                start..range.end.min(lines.end() + 1).max(start)
            })
        };
        self.changes
            .changes()
            .iter()
            .map(|(old, new)| (clip(old, &old_lines), clip(new, &new_lines)))
            .filter(|(old, new)| !old.is_empty() || !new.is_empty())
            .collect()
    }

    /// Whether the lines have the same text. Blank ones say nothing: they go
    /// with the statement below them.
    pub fn is_same_text(&self, old: usize, new: usize) -> bool {
        self.text(Side::Old, old)
            .zip(self.text(Side::New, new))
            .is_some_and(|((_, old), (_, new))| old == new && !old.trim().is_empty())
    }

    pub fn is_changed(&self, old: Option<usize>, new: Option<usize>) -> bool {
        old.is_none_or(|line| self.changes.is_changed(Side::Old, line))
            && new.is_none_or(|line| self.changes.is_changed(Side::New, line))
    }

    pub fn is_stray(&self, old: Option<usize>, new: Option<usize>) -> bool {
        old.is_some_and(|line| self.is_stray_line(Side::Old, line))
            || new.is_some_and(|line| self.is_stray_line(Side::New, line))
    }

    /// The lines of the other side in the change that holds a line of `side`.
    pub fn changed_with(&self, side: Side, line: usize) -> Range<usize> {
        self.changes
            .changes()
            .iter()
            .map(|(old, new)| side.pick((old, new), (new, old)))
            .find(|(own, _)| own.contains(&line))
            .map_or(0..0, |(_, other)| other.clone())
    }

    /// The old line of an unchanged new line; `None` for a changed one.
    pub fn old_of(&self, new: usize) -> Option<usize> {
        self.changes.other_of_unchanged(Side::New, new)
    }

    /// Where an old line sits among the new lines: its change's first new
    /// line, or the new line it is unchanged as.
    pub fn new_of(&self, old: usize) -> usize {
        self.changes
            .other_of_unchanged(Side::Old, old)
            .unwrap_or_else(|| self.changed_with(Side::Old, old).start)
    }

    /// Where a deleted line sits among the new lines, as git's hunk header
    /// states it: the hunk's first new line, or for a pure deletion the line
    /// before it (what poorgit's own parser reads from a raw diff).
    pub fn new_position(&self, old: usize) -> usize {
        self.changes
            .changes()
            .iter()
            .find(|(range, _)| range.contains(&old))
            .map_or_else(
                || self.new_of(old),
                |(_, new)| {
                    if new.is_empty() {
                        new.start.saturating_sub(1)
                    } else {
                        new.start
                    }
                },
            )
    }
}

pub fn contains_line(ranges: &[RangeInclusive<usize>], line: usize) -> bool {
    let after = ranges.partition_point(|range| *range.end() < line);
    ranges
        .get(after)
        .is_some_and(|range| *range.start() <= line)
}

#[cfg(test)]
mod tests {
    use super::FileLines;

    #[test]
    fn the_line_after_a_deletion_is_the_old_line_after_it() {
        let lines = FileLines::new("A\nB\nC\n", "A\nC\n", None, &[]);
        assert_eq!((lines.old_of(1), lines.old_of(2)), (Some(1), Some(3)));
    }

    #[test]
    fn line_content_classifies_code_comments_delimiters_and_deferred() {
        let old = "\
export function keep() {
  return 1;
}
export function edit() {
  // old note
  const x = 1;
}
";
        let new = "\
export function keep() {
  return 1;
}
export function edit() {
  /**
   * new note
   */
  const x = 2;
  const f = () =>
    x;
}
";
        let side = |text: &str| Some(("a.ts".to_owned(), text.as_bytes().to_vec()));
        let file = crate::diff_contents(&crate::languages::every_language(), side(old), side(new));
        let plan = file.plan().expect("plan");
        let line_range = |text: &str, needle: &str| {
            let start = text.find(needle).expect("needle");
            start..start + needle.len()
        };
        use semdiff_staging::{LineContent, Side};
        assert_eq!(
            plan.line_content(Side::Old, line_range(old, "return 1;")),
            None
        );
        assert_eq!(
            plan.line_content(Side::Old, line_range(old, "// old note")),
            Some(LineContent::Comment)
        );
        assert_eq!(
            plan.line_content(Side::Old, line_range(old, "const x = 1;")),
            Some(LineContent::Code)
        );
        assert_eq!(
            plan.line_content(Side::New, line_range(new, "/**")),
            Some(LineContent::Comment)
        );
        assert_eq!(
            plan.line_content(Side::New, line_range(new, "*/")),
            Some(LineContent::Comment)
        );
        assert_eq!(
            plan.line_content(Side::New, line_range(new, "() =>")),
            Some(LineContent::Code)
        );
        let closing = old.rfind('}').expect("closing brace");
        assert_eq!(
            plan.line_content(Side::Old, closing..closing + 1),
            Some(LineContent::DelimiterOnly)
        );
    }
}
