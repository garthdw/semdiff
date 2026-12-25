//! The lines that git changes in a file, and the entity that stages each.

use std::ops::{Range, RangeInclusive};

use crate::line_diff::line_diff;
use crate::model::{ChangeKind, EntityChange, LinePair, Span, chain};
use crate::staging::StagePlan;
use crate::{FastMap, FastSet};

/// Both sides of a file and the runs of lines that git's own line diff
/// changes, as 1-based half-open ranges (old, new).
pub(crate) struct FileLines {
    changes: Vec<(Range<usize>, Range<usize>)>,
    /// The changed lines that are blank, (old, new).
    blank_changes: (FastSet<usize>, FastSet<usize>),
    /// The entity that stages each changed line (old, new), when the file has
    /// a stage plan to say so: the one whose edit takes in the line's first
    /// non-blank byte, or its start when it is blank.
    /// With the owner's change unit that stages the line.
    line_owners: Option<(LineOwners, LineOwners)>,
    /// The changed blank lines (old, new) between statements, with the
    /// entity and change unit that stage each.
    blank_line_owners: (LineOwners, LineOwners),
    /// The added, deleted or moved entity that takes along each blank line
    /// (old, new) that git keeps: a row can show one as changed all the same.
    kept_blank_owners: (FastMap<usize, String>, FastMap<usize, String>),
    /// The breadcrumbs of the file's changed entities by id: an edit of any
    /// other entity (a member reindented with its class) has no rows of its
    /// own.
    changed: FastMap<String, String>,
    /// The changed lines (old, new) that no edit takes in and whose entity
    /// has nothing to stage: git's alignment slid them out of a neighbour.
    /// Each with the entity that stages an identical line next to it, when
    /// one does (git took one copy of a repeated line for the other).
    stray_lines: (StrayLines, StrayLines),
    /// The blank changed lines each entity stages, when the file has a stage
    /// plan to say so.
    slid_owners: Option<FastMap<String, SlidLines>>,
    /// The last line of the side without a final line break, when git
    /// changes it only to add or drop that break (or to append a line).
    pub(crate) relined_end: Option<RelinedEnd>,
    /// The lines that end in a carriage return, (old, new): `lines()` drops
    /// it from their text.
    carriage_returns: (FastSet<usize>, FastSet<usize>),
    /// The changed entities that a syntax error keeps from being staged: no
    /// row stages them.
    refused: FastSet<String>,
}

/// A line that is the same text on both sides but gained (or lost) the line
/// break after it, as the last line of the file.
#[derive(Clone, Copy)]
pub(crate) struct RelinedEnd {
    pub(crate) old: usize,
    pub(crate) new: usize,
    pub(crate) gained: bool,
}

impl RelinedEnd {
    /// `unbroken`, (number, text), is the last line of the side without a
    /// final line break (the old side when the break was `gained`); its twin
    /// is the line of the same text, but for indentation, among `others`, the
    /// other side's changed lines.
    pub(crate) fn between<'a>(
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
    fn of_texts(
        old_text: &str,
        new_text: &str,
        changes: &[(Range<usize>, Range<usize>)],
    ) -> Option<Self> {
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

type StrayLines = FastMap<usize, Option<String>>;

/// A text's lines without their carriage returns: `str::lines` keeps the one
/// ending a last line that has no line feed.
pub(crate) fn text_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
}

type LineOwners = FastMap<usize, (String, Option<usize>)>;

/// The blank lines between statements that `changes` has on a side, with what
/// stages each. A statement is staged with the blank lines above it, but git
/// slides an added or removed block as far down as it goes, so that the blank
/// line above it counts as unchanged and the one below it as changed. Their
/// order stays, so git's blank lines pair up with the ones staging changes.
/// One that git keeps, since it moved past a line that git changes instead,
/// has a changed row all the same.
fn blank_line_owners(
    plan: &StagePlan,
    text: &str,
    changes: &[(Range<usize>, Range<usize>)],
    is_new: bool,
) -> LineOwners {
    let lines: Vec<&str> = text_lines(text).collect();
    let is_blank = |line: usize| {
        line.checked_sub(1)
            .and_then(|index| lines.get(index))
            .is_some_and(|text| text.trim().is_empty())
    };
    let blank_lines = plan.blank_lines(is_new);
    let mut owners: LineOwners = blank_lines
        .staged
        .iter()
        .filter(|(line, (owner, _))| {
            !changes
                .iter()
                .any(|(old, new)| (if is_new { new } else { old }).contains(line))
                // A refused entity is staged by git's lines, which leave
                // this one out.
                && plan.refusal(owner).is_none()
        })
        .map(|&(line, (owner, unit))| (line, (owner.to_owned(), unit)))
        .collect();
    for (old, new) in changes {
        let changed = if is_new { new } else { old };
        let shown: Vec<usize> = changed
            .clone()
            .filter(|&line| {
                is_blank(line) && !blank_lines.inside.iter().any(|range| range.contains(&line))
            })
            .collect();
        let mut start = changed.start;
        while is_blank(start - 1) {
            start -= 1;
        }
        let staged: Vec<_> = blank_lines
            .staged
            .iter()
            .filter(|(line, _)| (start..changed.end).contains(line))
            .collect();
        // Otherwise git pairs the lines of the change in another way.
        if shown.len() == staged.len() {
            owners.extend(
                shown
                    .into_iter()
                    .zip(staged)
                    .map(|(line, (_, (owner, unit)))| (line, ((*owner).to_owned(), *unit))),
            );
        }
    }
    owners
}

/// The side (new or not) and line of a row that shows one side only.
pub(crate) fn one_sided(old: Option<usize>, new: Option<usize>) -> Option<(bool, usize)> {
    match (old, new) {
        (Some(line), None) => Some((false, line)),
        (None, Some(line)) => Some((true, line)),
        _ => None,
    }
}

/// git's changed lines of each side that one entity stages outside the lines of
/// its units, ascending: blank lines, and what they moved past.
#[derive(Default)]
struct SlidLines {
    old: Vec<usize>,
    new: Vec<usize>,
}

impl FileLines {
    /// Whether the old and the new line end in a carriage return.
    pub(crate) fn carriage_returns(&self, old: usize, new: usize) -> (bool, bool) {
        (
            self.carriage_returns.0.contains(&old),
            self.carriage_returns.1.contains(&new),
        )
    }

    /// The changes are git's own (xdiff, indent heuristic), because those are
    /// the line identities poorgit's patches use.
    pub(crate) fn new(
        old_text: &str,
        new_text: &str,
        plan: Option<&StagePlan>,
        entities: &[EntityChange],
    ) -> Self {
        let one_based = |lines: Range<u32>| lines.start as usize + 1..lines.end as usize + 1;
        let changes: Vec<_> = line_diff(old_text, new_text)
            .1
            .hunks()
            .map(|hunk| (one_based(hunk.before), one_based(hunk.after)))
            .collect();
        let blank_changes = |text: &str, is_old: bool| {
            let lines: Vec<&str> = text_lines(text).collect();
            changes
                .iter()
                .flat_map(|(old, new)| if is_old { old.clone() } else { new.clone() })
                .filter(|line| {
                    lines
                        .get(line.wrapping_sub(1))
                        .is_some_and(|text| text.trim().is_empty())
                })
                .collect()
        };
        let blank_changes = (
            blank_changes(old_text, true),
            blank_changes(new_text, false),
        );
        let line_owners = plan.map(|plan| {
            let owners = |text: &str, is_new: bool| {
                let blanks: &FastSet<usize> = if is_new {
                    &blank_changes.1
                } else {
                    &blank_changes.0
                };
                let mut start = 0;
                let starts: Vec<(usize, &str)> = text
                    .split_inclusive('\n')
                    .map(|line| {
                        start += line.len();
                        (start - line.len(), line)
                    })
                    .collect();
                let at = |number: usize| {
                    let &(start, line) =
                        number.checked_sub(1).and_then(|index| starts.get(index))?;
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
                            if let Some(owner) = plan.owner_at(is_new, byte) {
                                return Some(owner.to_owned());
                            }
                        }
                    })
                };
                let mut owned = FastMap::default();
                let mut stray = FastMap::default();
                for number in changes
                    .iter()
                    .flat_map(|(old, new)| if is_new { new.clone() } else { old.clone() })
                {
                    let Some((byte, text)) = at(number) else {
                        continue;
                    };
                    let indentation = || {
                        let &(start, _) = starts.get(number - 1)?;
                        plan.indentation_owner_at(is_new, start)
                    };
                    match plan.owner_and_unit_at(is_new, byte).or_else(indentation) {
                        Some((owner, unit)) => {
                            owned.insert(number, (owner.to_owned(), unit));
                        }
                        None if plan.stages_nothing_at(is_new, byte) => {
                            stray.insert(number, twin_owner(number, text));
                        }
                        None => {}
                    }
                }
                (owned, stray)
            };
            let ((old_owned, old_stray), (new_owned, new_stray)) =
                (owners(old_text, false), owners(new_text, true));
            ((old_owned, new_owned), (old_stray, new_stray))
        });
        let blank_line_owners = plan.map_or_default(|plan| {
            (
                blank_line_owners(plan, old_text, &changes, false),
                blank_line_owners(plan, new_text, &changes, true),
            )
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
            let owners = |text: &str, is_new: bool, changed: &FastSet<usize>| {
                let mut start = 0;
                (1..)
                    .zip(text.split_inclusive('\n'))
                    .filter_map(|(number, line)| {
                        let at = start;
                        start += line.len();
                        if !line.trim().is_empty() || changed.contains(&number) {
                            return None;
                        }
                        let owner = plan.owner_at(is_new, at)?;
                        placed.contains(owner).then(|| (number, owner.to_owned()))
                    })
                    .collect()
            };
            (
                owners(old_text, false, &blank_changes.0),
                owners(new_text, true, &blank_changes.1),
            )
        });
        let (line_owners, stray_lines) = match line_owners {
            Some((owners, stray)) => (Some(owners), stray),
            None => (None, (FastMap::default(), FastMap::default())),
        };
        let relined_end = RelinedEnd::of_texts(old_text, new_text, &changes);
        let carriage_returns = |text: &str| {
            text.split('\n')
                .enumerate()
                .filter(|(_, line)| line.ends_with('\r'))
                .map(|(index, _)| index + 1)
                .collect()
        };
        let carriage_returns = (carriage_returns(old_text), carriage_returns(new_text));
        let mut lines = Self {
            carriage_returns,
            blank_changes,
            changes,
            line_owners,
            blank_line_owners,
            kept_blank_owners,
            changed: entities
                .iter()
                .map(|entity| (entity.id.clone(), chain(entity, " → ")))
                .collect(),
            stray_lines,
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
                for side in [&mut slid.old, &mut slid.new] {
                    side.sort_unstable();
                    side.dedup();
                }
            }
            owned
        });
        lines
    }

    pub(crate) fn refuses(&self, entity: &str) -> bool {
        self.refused.contains(entity)
    }

    /// The entity that stages a row's line, its new one first.
    pub(crate) fn row_owner(
        &self,
        old: Option<usize>,
        new: Option<usize>,
    ) -> Option<(&str, Option<usize>)> {
        new.and_then(|line| self.owner_and_unit(true, line))
            .or_else(|| old.and_then(|line| self.owner_and_unit(false, line)))
    }

    fn owner(&self, is_new: bool, line: usize) -> Option<&str> {
        self.owner_and_unit(is_new, line).map(|(owner, _)| owner)
    }

    /// The entity that stages the line, and its change unit that does.
    fn owner_and_unit(&self, is_new: bool, line: usize) -> Option<(&str, Option<usize>)> {
        let (old, new) = self.line_owners.as_ref()?;
        (if is_new { new } else { old })
            .get(&line)
            .map(|(owner, unit)| (owner.as_str(), *unit))
    }

    /// The change unit of `entity` that stages a row of one blank line.
    pub(crate) fn blank_row_unit(
        &self,
        entity: &str,
        old: Option<usize>,
        new: Option<usize>,
    ) -> Option<usize> {
        let (is_new, line) = one_sided(old, new)?;
        let (owner, unit) = self.blank_line_owner(is_new, line)?;
        unit.filter(|_| owner == entity)
    }

    pub(crate) fn blank_line_owner(
        &self,
        is_new: bool,
        line: usize,
    ) -> Option<&(String, Option<usize>)> {
        let (old, new) = &self.blank_line_owners;
        (if is_new { new } else { old }).get(&line)
    }

    /// The changed entity that stages a row of one blank line, with its
    /// breadcrumb.
    pub(crate) fn blank_row_owner(
        &self,
        old: Option<usize>,
        new: Option<usize>,
    ) -> Option<(&str, &str)> {
        let (is_new, line) = one_sided(old, new)?;
        let (old_blanks, new_blanks) = &self.blank_changes;
        let owner = if (if is_new { new_blanks } else { old_blanks }).contains(&line) {
            let (owner, _) = self.slid_owners.as_ref()?.iter().find(|(_, lines)| {
                (if is_new { &lines.new } else { &lines.old })
                    .binary_search(&line)
                    .is_ok()
            })?;
            owner
        } else {
            let (old, new) = &self.kept_blank_owners;
            (if is_new { new } else { old }).get(&line)?
        };
        let breadcrumb = self.changed.get(owner)?;
        Some((owner, breadcrumb))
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
        let (old_blanks, new_blanks) = &self.blank_changes;
        // Each changed line of one side, whether it may slide (blank, or
        // stray) and who stages it.
        let owners = |numbers: &Range<usize>, is_new: bool, one_sided: bool| {
            let (blanks, stray) = if is_new {
                (new_blanks, &self.stray_lines.1)
            } else {
                (old_blanks, &self.stray_lines.0)
            };
            numbers
                .clone()
                .map(|number| {
                    let slides =
                        blanks.contains(&number) || one_sided && stray.contains_key(&number);
                    let owner = self
                        .blank_line_owner(is_new, number)
                        .map(|(owner, _)| owner.as_str())
                        .or_else(|| self.owner(is_new, number));
                    (number, slides, owner)
                })
                .collect::<Vec<_>>()
        };
        let mut owned: FastMap<String, SlidLines> = FastMap::default();
        for (old, new) in &self.changes {
            let one_sided = old.is_empty() || new.is_empty();
            let (old_side, new_side) =
                (owners(old, false, one_sided), owners(new, true, one_sided));
            let slid = |&(_, slides, _): &(usize, bool, Option<&str>)| slides;
            if !old_side.iter().chain(&new_side).any(slid) {
                continue;
            }
            fn nearest<'o>(
                side: &[(usize, bool, Option<&'o str>)],
                number: usize,
            ) -> Option<&'o str> {
                side.iter()
                    .filter_map(|&(other, _, owner)| Some((other.abs_diff(number), owner?)))
                    .min_by_key(|&(distance, _)| distance)
                    .map(|(_, owner)| owner)
            }
            for (side, other, is_new) in
                [(&old_side, &new_side, false), (&new_side, &old_side, true)]
            {
                let stray = if is_new {
                    &self.stray_lines.1
                } else {
                    &self.stray_lines.0
                };
                for &(number, _, owner) in side.iter().filter(|line| slid(line)) {
                    let Some(owner) = owner
                        .or_else(|| nearest(side, number))
                        .or_else(|| other.iter().find_map(|&(.., owner)| owner))
                        .or_else(|| stray.get(&number).and_then(Option::as_deref))
                    else {
                        continue;
                    };
                    let lines = owned.entry(owner.to_owned()).or_default();
                    if is_new {
                        lines.new.push(number);
                    } else {
                        lines.old.push(number);
                    }
                }
            }
        }
        owned
    }

    /// The runs of git's changed lines that belong to the entity, clipped to
    /// them (1-based, half-open); hidden lines included. An entity added or
    /// deleted whole uses its own span (minus separately shown members) and
    /// the lines it stages next to it (`whole_lines`), since git can pair its
    /// closing line with a neighbour's. An entity with change
    /// units owns only their lines, as `semdiff patch --entity` changes only
    /// those (not its children's or other entities'). Blank lines go with
    /// the entity that stages them (see `slid_owners`).
    pub(crate) fn runs_of(
        &self,
        entity: &EntityChange,
        units: &[LinePair],
    ) -> Vec<(Range<usize>, Range<usize>)> {
        if matches!(entity.change, ChangeKind::Added | ChangeKind::Deleted) {
            let own_runs = |span: &Option<Span>, nested: &[RangeInclusive<usize>], is_new: bool| {
                let Some(span) = span else {
                    return Vec::new();
                };
                let mut runs: Vec<Range<usize>> = Vec::new();
                for line in self.whole_lines(&entity.id, span, is_new).filter(|&line| {
                    !contains_line(nested, line)
                        || self.owner(is_new, line) == Some(entity.id.as_str())
                }) {
                    match runs.last_mut() {
                        Some(last) if last.end == line => last.end += 1,
                        _ => runs.push(line..line + 1),
                    }
                }
                runs
            };
            let runs = match entity.change {
                ChangeKind::Added => {
                    let mut runs = self.runs_in(self.owned_lines(false, entity), None);
                    runs.extend(
                        own_runs(&entity.new_span, &entity.nested_lines, true)
                            .into_iter()
                            .map(|new| (0..0, new)),
                    );
                    runs
                }
                ChangeKind::Deleted => {
                    let mut runs = self.runs_in(None, self.owned_lines(true, entity));
                    runs.extend(
                        own_runs(&entity.old_span, &entity.old_nested_lines, false)
                            .into_iter()
                            .map(|old| (old, 0..0)),
                    );
                    runs
                }
                _ => Vec::new(),
            };
            return self.without_members(runs, entity);
        }
        let mut runs: Vec<(Range<usize>, Range<usize>)> = Vec::new();
        if !units.is_empty() && !entity.moved {
            for (old, new) in units
                .iter()
                .flat_map(|(old, new)| self.runs_in(old.clone(), new.clone()))
            {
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
            runs = self.without_members(runs, entity);
        } else {
            let lines =
                |span: &Option<Span>| span.as_ref().map(|span| span.start_line..=span.end_line);
            runs = self.runs_in(
                lines(&entity.old_span).or_else(|| self.owned_lines(false, entity)),
                lines(&entity.new_span).or_else(|| self.owned_lines(true, entity)),
            );
            if entity.moved {
                runs = self.without_members(runs, entity);
            }
        }
        if let Some(blank) = self
            .slid_owners
            .as_ref()
            .and_then(|owners| owners.get(&entity.id))
        {
            // (this side, other side) of a run or change.
            let sides = |(old, new): &(Range<usize>, Range<usize>), is_new: bool| {
                if is_new {
                    (new.clone(), old.clone())
                } else {
                    (old.clone(), new.clone())
                }
            };
            for (lines, is_new) in [(&blank.old, false), (&blank.new, true)] {
                for &line in lines {
                    if runs.iter().any(|run| sides(run, is_new).0.contains(&line)) {
                        continue;
                    }
                    // A line next to a run's joins it; else it pairs with a
                    // run of its change that has no lines on its side.
                    let change = self
                        .changes
                        .iter()
                        .map(|change| sides(change, is_new))
                        .find(|(own, _)| own.contains(&line));
                    let joined = runs
                        .iter()
                        .position(|run| {
                            let (own, _) = sides(run, is_new);
                            !own.is_empty() && (own.end == line || own.start == line + 1)
                        })
                        .or_else(|| {
                            runs.iter().position(|run| {
                                let (own, other) = sides(run, is_new);
                                own.is_empty()
                                    && change.as_ref().is_some_and(|(_, change_other)| {
                                        change_other.contains(&other.start)
                                    })
                            })
                        });
                    let index = joined.unwrap_or_else(|| {
                        runs.push((0..0, 0..0));
                        runs.len() - 1
                    });
                    let Some(run) = runs.get_mut(index) else {
                        continue;
                    };
                    let own = if is_new { &mut run.1 } else { &mut run.0 };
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

    /// From the first to the last line of a side that `entity` stages. One
    /// that was put around others indents them anew, so it has lines on the
    /// side that it is not on.
    fn owned_lines(&self, is_new: bool, entity: &EntityChange) -> Option<RangeInclusive<usize>> {
        let (old, new) = self.line_owners.as_ref()?;
        let owned = (if is_new { new } else { old })
            .iter()
            .filter(|(_, (owner, _))| *owner == entity.id)
            .map(|(line, _)| *line);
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
    pub(crate) fn whole_lines(
        &self,
        entity: &str,
        span: &Span,
        is_new: bool,
    ) -> RangeInclusive<usize> {
        let owner = |line: usize| {
            let (old, new) = self.line_owners.as_ref()?;
            (if is_new { new } else { old })
                .get(&line)
                .map(|(owner, _)| owner.as_str())
        };
        let (old_blanks, new_blanks) = &self.blank_changes;
        let blanks = if is_new { new_blanks } else { old_blanks };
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
    /// its own between lines of one of its units.
    fn without_members(
        &self,
        runs: Vec<(Range<usize>, Range<usize>)>,
        entity: &EntityChange,
    ) -> Vec<(Range<usize>, Range<usize>)> {
        let own_line = |is_new: bool, line: usize| {
            self.owner(is_new, line)
                .is_none_or(|owner| owner == entity.id || !self.changed.contains_key(owner))
        };
        let own_pieces = |lines: &Range<usize>, is_new: bool| {
            let mut pieces: Vec<Range<usize>> = Vec::new();
            for line in lines.clone().filter(|&line| own_line(is_new, line)) {
                match pieces.last_mut() {
                    Some(last) if last.end == line => last.end += 1,
                    _ => pieces.push(line..line + 1),
                }
            }
            pieces
        };
        let mut kept = Vec::new();
        for (old, new) in runs {
            let (old_pieces, new_pieces) = (own_pieces(&old, false), own_pieces(&new, true));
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
    pub(crate) fn blanks_moved_along<'e>(
        &'e self,
        entities: &'e [EntityChange],
    ) -> impl Iterator<Item = (usize, usize)> + 'e {
        let (old_blanks, new_blanks) = &self.blank_changes;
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
    pub(crate) fn outside(&self, entities: &[EntityChange], module: &str) -> Vec<LinePair> {
        // The stretches of `range` that no other entity's span covers.
        let keep = |range: &Range<usize>, span: fn(&EntityChange) -> Option<&Span>| {
            let mut kept: Vec<RangeInclusive<usize>> = Vec::new();
            for line in range.clone().filter(|line| {
                !entities
                    .iter()
                    .filter(|entity| entity.id != module)
                    .filter_map(span)
                    .any(|span| (span.start_line..=span.end_line).contains(line))
            }) {
                match kept.last_mut() {
                    Some(last) if *last.end() + 1 == line => *last = *last.start()..=line,
                    _ => kept.push(line..=line),
                }
            }
            kept
        };
        self.changes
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

    fn runs_in(
        &self,
        old_lines: Option<RangeInclusive<usize>>,
        new_lines: Option<RangeInclusive<usize>>,
    ) -> Vec<(Range<usize>, Range<usize>)> {
        let clip = |range: &Range<usize>, lines: &Option<RangeInclusive<usize>>| {
            lines.as_ref().map_or(0..0, |lines| {
                let start = range.start.max(*lines.start());
                start..range.end.min(lines.end() + 1).max(start)
            })
        };
        self.changes
            .iter()
            .map(|(old, new)| (clip(old, &old_lines), clip(new, &new_lines)))
            .filter(|(old, new)| !old.is_empty() || !new.is_empty())
            .collect()
    }

    pub(crate) fn is_changed(&self, old: Option<usize>, new: Option<usize>) -> bool {
        let in_old =
            old.is_none_or(|line| self.changes.iter().any(|(range, _)| range.contains(&line)));
        let in_new =
            new.is_none_or(|line| self.changes.iter().any(|(_, range)| range.contains(&line)));
        in_old && in_new
    }

    pub(crate) fn is_stray(&self, old: Option<usize>, new: Option<usize>) -> bool {
        old.is_some_and(|line| self.stray_lines.0.contains_key(&line))
            || new.is_some_and(|line| self.stray_lines.1.contains_key(&line))
    }

    /// The old line of an unchanged new line; `None` for a changed one.
    pub(crate) fn old_of(&self, new: usize) -> Option<usize> {
        let mut shift: isize = 0;
        for (old_lines, new_lines) in &self.changes {
            if new_lines.contains(&new) {
                return None;
            }
            if new_lines.start > new {
                break;
            }
            shift += old_lines.len().cast_signed() - new_lines.len().cast_signed();
        }
        new.checked_add_signed(shift)
    }

    /// Where an old line sits among the new lines: its change's first new
    /// line, or the new line it is unchanged as.
    pub(crate) fn new_of(&self, old: usize) -> usize {
        let mut shift: isize = 0;
        for (old_lines, new_lines) in &self.changes {
            if old_lines.contains(&old) {
                return new_lines.start;
            }
            if old_lines.start > old {
                break;
            }
            shift += new_lines.len().cast_signed() - old_lines.len().cast_signed();
        }
        old.checked_add_signed(shift).unwrap_or(old)
    }

    /// Where a deleted line sits among the new lines, as git's hunk header
    /// states it: the hunk's first new line, or for a pure deletion the line
    /// before it (what poorgit's own parser reads from a raw diff).
    pub(crate) fn new_position(&self, old: usize) -> usize {
        self.changes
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

pub(crate) fn contains_line(ranges: &[RangeInclusive<usize>], line: usize) -> bool {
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
}
