//! The lines that git changes in a file, and the entity that stages each.

use std::ops::{Range, RangeInclusive};

use crate::model::{ChangeKind, EntityChange, chain};
use semdiff_lang_api::extract::Span;
use semdiff_lang_api::{FastMap, FastSet};
use semdiff_staging::StagePlan;
use semdiff_staging::line_diff::line_diff;
use semdiff_staging::{LinePair, Side, Sides};

/// Both sides of a file and the runs of lines that git's own line diff
/// changes, as 1-based half-open ranges (old, new).
pub struct FileLines {
    changes: Vec<(Range<usize>, Range<usize>)>,
    /// The changed lines that are blank.
    blank_changes: Sides<FastSet<usize>>,
    /// The changed lines with a letter or digit on them.
    code_changes: Sides<FastSet<usize>>,
    /// The entity that stages each changed line, when the file has a stage
    /// plan to say so: the one whose edit takes in the line's first
    /// non-blank byte, or its start when it is blank.
    /// With the owner's change unit that stages the line.
    line_owners: Option<Sides<LineOwners>>,
    /// The changed blank lines between statements, with the
    /// entity and change unit that stage each.
    blank_line_owners: Sides<LineOwners>,
    /// The added, deleted or moved entity that takes along each blank line
    /// that git keeps: a row can show one as changed all the same.
    kept_blank_owners: Sides<FastMap<usize, String>>,
    /// The breadcrumbs of the file's changed entities by id: an edit of any
    /// other entity (a member reindented with its class) has no rows of its
    /// own.
    changed: FastMap<String, String>,
    /// The old and new lines of each changed entity, by its id.
    changed_spans: Vec<(String, Sides<Option<RangeInclusive<usize>>>)>,
    /// The changed lines that no edit takes in and whose entity
    /// has nothing to stage: git's alignment slid them out of a neighbour.
    /// Each with the entity that stages an identical line next to it, when
    /// one does (git took one copy of a repeated line for the other).
    stray_lines: Sides<StrayLines>,
    /// The blank changed lines each entity stages, when the file has a stage
    /// plan to say so.
    slid_owners: Option<FastMap<String, SlidLines>>,
    /// The last line of the side without a final line break, when git
    /// changes it only to add or drop that break (or to append a line).
    pub relined_end: Option<RelinedEnd>,
    /// The lines that end in a carriage return: `lines()` drops
    /// it from their text.
    carriage_returns: Sides<FastSet<usize>>,
    /// The changed entities that a syntax error keeps from being staged: no
    /// row stages them.
    refused: FastSet<String>,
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
pub fn text_lines(text: &str) -> impl Iterator<Item = &str> {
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
    side: Side,
) -> LineOwners {
    let lines: Vec<&str> = text_lines(text).collect();
    let is_blank = |line: usize| {
        line.checked_sub(1)
            .and_then(|index| lines.get(index))
            .is_some_and(|text| text.trim().is_empty())
    };
    let blank_lines = plan.blank_lines(side);
    let mut owners: LineOwners = blank_lines
        .staged
        .iter()
        .filter(|(line, (owner, _))| {
            !changes
                .iter()
                .any(|(old, new)| side.pick(old, new).contains(line))
                // A refused entity is staged by git's lines, which leave
                // this one out.
                && plan.refusal(owner).is_none()
        })
        .map(|&(line, (owner, unit))| (line, (owner.to_owned(), unit)))
        .collect();
    for (old, new) in changes {
        let changed = side.pick(old, new);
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

impl FileLines {
    /// Whether the old and the new line end in a carriage return.
    pub fn carriage_returns(&self, old: usize, new: usize) -> (bool, bool) {
        (
            self.carriage_returns.old.contains(&old),
            self.carriage_returns.new.contains(&new),
        )
    }

    /// The changes are git's own (xdiff, indent heuristic), because those are
    /// the line identities poorgit's patches use.
    pub fn new(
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
        let changed_lines = |holds: fn(&str) -> bool| {
            Sides::of(|side| {
                let lines: Vec<&str> = text_lines(side.pick(old_text, new_text)).collect();
                changes
                    .iter()
                    .flat_map(|(old, new)| side.pick(old, new).clone())
                    .filter(|line| {
                        lines
                            .get(line.wrapping_sub(1))
                            .is_some_and(|text| holds(text))
                    })
                    .collect()
            })
        };
        let blank_changes: Sides<FastSet<usize>> = changed_lines(|text| text.trim().is_empty());
        let code_changes: Sides<FastSet<usize>> =
            changed_lines(|text| text.contains(char::is_alphanumeric));
        let line_owners = plan.map(|plan| {
            let owners = |text: &str, side: Side| {
                let blanks = blank_changes.get(side);
                let code = code_changes.get(side);
                let other_lines: FastSet<&str> =
                    text_lines(side.pick(new_text, old_text)).collect();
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
                            if let Some(owner) = plan.owner_at(side, byte) {
                                return Some(owner.to_owned());
                            }
                        }
                    })
                };
                let mut owned = FastMap::default();
                let mut stray = FastMap::default();
                for number in changes
                    .iter()
                    .flat_map(|(old, new)| side.pick(old, new).clone())
                {
                    let Some((byte, text)) = at(number) else {
                        continue;
                    };
                    let indentation = || {
                        let &(start, _) = starts.get(number - 1)?;
                        plan.indentation_owner_at(side, start)
                    };
                    let owner = plan.owner_and_unit_at(side, byte);
                    // A line that moves with its class is a member's change
                    // when the member's indentation changed too.
                    let reindented = indentation().filter(|(member, _)| {
                        owner.is_none_or(|(owner, _)| {
                            member
                                .strip_prefix(owner)
                                .is_some_and(|rest| rest.starts_with("::"))
                        })
                    });
                    match reindented.or(owner) {
                        Some((owner, unit)) => {
                            owned.insert(number, (owner.to_owned(), unit));
                        }
                        // Or staging keeps the line as it is on both sides.
                        None if plan.stages_nothing_at(side, byte)
                            || code.contains(&number)
                                && starts.get(number - 1).is_some_and(|(_, line)| {
                                    text_lines(line).all(|line| other_lines.contains(line))
                                }) =>
                        {
                            stray.insert(number, twin_owner(number, text));
                        }
                        None => {}
                    }
                }
                (owned, stray)
            };
            let ((old_owned, old_stray), (new_owned, new_stray)) =
                (owners(old_text, Side::Old), owners(new_text, Side::New));
            (
                Sides {
                    old: old_owned,
                    new: new_owned,
                },
                Sides {
                    old: old_stray,
                    new: new_stray,
                },
            )
        });
        let blank_line_owners = plan.map_or_default(|plan| {
            Sides::of(|side| blank_line_owners(plan, side.pick(old_text, new_text), &changes, side))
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
        let (line_owners, stray_lines) = match line_owners {
            Some((owners, stray)) => (Some(owners), stray),
            None => (None, Sides::default()),
        };
        let relined_end = RelinedEnd::of_texts(old_text, new_text, &changes);
        let carriage_returns = |text: &str| {
            text.split('\n')
                .enumerate()
                .filter(|(_, line)| line.ends_with('\r'))
                .map(|(index, _)| index + 1)
                .collect()
        };
        let carriage_returns = Sides::of(|side| carriage_returns(side.pick(old_text, new_text)));
        let mut lines = Self {
            carriage_returns,
            blank_changes,
            code_changes,
            changes,
            line_owners,
            blank_line_owners,
            kept_blank_owners,
            changed: entities
                .iter()
                .map(|entity| (entity.id.clone(), chain(entity, " → ")))
                .collect(),
            changed_spans: entities
                .iter()
                .map(|entity| {
                    let lines = |span: &Option<Span>| {
                        span.as_ref().map(|span| span.start_line..=span.end_line)
                    };
                    (
                        entity.id.clone(),
                        Sides {
                            old: lines(&entity.old_span),
                            new: lines(&entity.new_span),
                        },
                    )
                })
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

    /// Whether the line is staged by an entity that holds `entity` on a side.
    pub fn is_holders(&self, side: Side, line: usize, entity: &str) -> bool {
        let span = |id: &str| {
            let (_, spans) = self.changed_spans.iter().find(|(other, _)| other == id)?;
            spans.get(side).as_ref()
        };
        self.owner(side, line)
            .and_then(span)
            .zip(span(entity))
            .is_some_and(|(holder, held)| {
                holder != held && holder.start() <= held.start() && held.end() <= holder.end()
            })
    }

    /// Whether a changed entity is on both sides.
    fn is_paired(&self, entity: &str) -> bool {
        self.changed_spans
            .iter()
            .any(|(id, spans)| id == entity && spans.old.is_some() && spans.new.is_some())
    }

    fn owner(&self, side: Side, line: usize) -> Option<&str> {
        self.owner_and_unit(side, line).map(|(owner, _)| owner)
    }

    /// The entity that stages the line, and its change unit that does.
    fn owner_and_unit(&self, side: Side, line: usize) -> Option<(&str, Option<usize>)> {
        let owners = self.line_owners.as_ref()?.get(side);
        owners
            .get(&line)
            .map(|(owner, unit)| (owner.as_str(), *unit))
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
        let owner = if self.blank_changes.get(side).contains(&line) {
            let (owner, _) = self
                .slid_owners
                .as_ref()?
                .iter()
                .find(|(_, lines)| lines.get(side).binary_search(&line).is_ok())?;
            owner
        } else {
            self.kept_blank_owners.get(side).get(&line)?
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
        // Each changed line of one side, whether it may slide (blank, or
        // stray) and who stages it.
        let owners = |numbers: &Range<usize>, side: Side, one_sided: bool| {
            let (blanks, stray) = (self.blank_changes.get(side), self.stray_lines.get(side));
            let code = self.code_changes.get(side);
            numbers
                .clone()
                .map(|number| {
                    let slides = blanks.contains(&number)
                        || one_sided && stray.contains_key(&number) && !code.contains(&number);
                    let owner = self
                        .blank_line_owner(side, number)
                        .map(|(owner, _)| owner.as_str())
                        .or_else(|| self.owner(side, number));
                    (number, slides, owner)
                })
                .collect::<Vec<_>>()
        };
        let mut owned: FastMap<String, SlidLines> = FastMap::default();
        for (old, new) in &self.changes {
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
                let stray = self.stray_lines.get(side);
                for &(number, _, owner) in own.iter().filter(|line| slid(line)) {
                    let Some(owner) = owner
                        .or_else(|| nearest(own, number))
                        .or_else(|| other.iter().find_map(|&(.., owner)| owner))
                        .or_else(|| stray.get(&number).and_then(Option::as_deref))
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
    /// Blank lines go with the entity that stages them (see `slid_owners`).
    pub fn runs_of(
        &self,
        entity: &EntityChange,
        units: &[LinePair],
    ) -> Vec<(Range<usize>, Range<usize>)> {
        if matches!(entity.change, ChangeKind::Added | ChangeKind::Deleted) {
            let own_runs = |span: &Option<Span>, nested: &[RangeInclusive<usize>], side: Side| {
                let Some(span) = span else {
                    return Vec::new();
                };
                let mut runs: Vec<Range<usize>> = Vec::new();
                for line in self.whole_lines(&entity.id, span, side).filter(|&line| {
                    !contains_line(nested, line)
                        || self.owner(side, line) == Some(entity.id.as_str())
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
        } else if let (true, Some(old), Some(new)) =
            (entity.moved, &entity.old_span, &entity.new_span)
        {
            // git can pair a line at one end of the move with a neighbour's,
            // and so change it at the other end only.
            let ends = (
                old.start_line..old.end_line + 1,
                new.start_line..new.end_line + 1,
            );
            runs = self.without_members(vec![ends], entity);
        } else {
            let lines =
                |span: &Option<Span>| span.as_ref().map(|span| span.start_line..=span.end_line);
            runs = self.runs_in(
                lines(&entity.old_span).or_else(|| self.owned_lines(Side::Old, entity)),
                lines(&entity.new_span).or_else(|| self.owned_lines(Side::New, entity)),
            );
        }
        // Code laid out anew changes on both sides. Where git changes only
        // one, it takes the other for a copy elsewhere.
        let has_code = |side: Side| {
            let code = self.code_changes.get(side);
            runs.iter()
                .flat_map(|(old, new)| side.pick(old, new).clone())
                .any(|line| code.contains(&line))
        };
        if entity.change == ChangeKind::FormattingOnly
            && has_code(Side::Old) != has_code(Side::New)
            && let (Some(old), Some(new)) = (&entity.old_span, &entity.new_span)
        {
            runs = vec![(
                old.start_line..old.end_line + 1,
                new.start_line..new.end_line + 1,
            )];
        }
        if let Some(blank) = self
            .slid_owners
            .as_ref()
            .and_then(|owners| owners.get(&entity.id))
        {
            // (this side, other side) of a run or change.
            let sides = |(old, new): &(Range<usize>, Range<usize>), side: Side| {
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
                    let change = self
                        .changes
                        .iter()
                        .map(|change| sides(change, side))
                        .find(|(own, _)| own.contains(&line));
                    let joined = runs
                        .iter()
                        .position(|run| {
                            let (own, _) = sides(run, side);
                            !own.is_empty() && (own.end == line || own.start == line + 1)
                        })
                        .or_else(|| {
                            runs.iter().position(|run| {
                                let (own, other) = sides(run, side);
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

    /// From the first to the last line of a side that `entity` stages. One
    /// that was put around others indents them anew, so it has lines on the
    /// side that it is not on.
    fn owned_lines(&self, side: Side, entity: &EntityChange) -> Option<RangeInclusive<usize>> {
        let owners = self.line_owners.as_ref()?.get(side);
        let owned = owners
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
    pub fn whole_lines(&self, entity: &str, span: &Span, side: Side) -> RangeInclusive<usize> {
        let owner = |line: usize| {
            let owners = self.line_owners.as_ref()?.get(side);
            owners.get(&line).map(|(owner, _)| owner.as_str())
        };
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
    /// its own between lines of one of its units.
    fn without_members(
        &self,
        runs: Vec<(Range<usize>, Range<usize>)>,
        entity: &EntityChange,
    ) -> Vec<(Range<usize>, Range<usize>)> {
        let span = (&entity.old_span, &entity.new_span);
        let members: Vec<&Sides<Option<RangeInclusive<usize>>>> = self
            .changed_spans
            .iter()
            .filter(|(id, lines)| {
                *id != entity.id
                    && Side::BOTH.into_iter().any(|side| {
                        side.pick(span.0, span.1)
                            .as_ref()
                            .zip(lines.get(side).as_ref())
                            .is_some_and(|(outer, inner)| {
                                outer.start_line <= *inner.start()
                                    && *inner.end() <= outer.end_line
                                    && outer.end_line - outer.start_line
                                        > inner.end() - inner.start()
                            })
                    })
            })
            .map(|(_, lines)| lines)
            .collect();
        let holds = |side: Side, lines: &Sides<Option<RangeInclusive<usize>>>| {
            side.pick(span.0, span.1)
                .as_ref()
                .zip(lines.get(side).as_ref())
                .is_some_and(|(outer, inner)| {
                    outer.start_line <= *inner.start() && *inner.end() <= outer.end_line
                })
        };
        let changes_holder =
            |lines: &Sides<Option<RangeInclusive<usize>>>, side: Side, line: usize| {
                let covers = |side: Side| lines.get(side).as_ref();
                covers(side).is_some_and(|lines| lines.contains(&line))
                    && covers(Side::Old).is_some()
                    && covers(Side::New).is_some()
                    && holds(Side::Old, lines) != holds(Side::New, lines)
            };
        let own_line = |side: Side, line: usize| {
            // A member that leaves or joins a class that moves too names both
            // of its ends, whichever of the two stages them.
            if entity.moved
                && members
                    .iter()
                    .any(|lines| changes_holder(lines, side, line))
            {
                return false;
            }
            if let Some(owner) = self.owner(side, line) {
                return owner == entity.id
                    || !self.changed.contains_key(owner)
                    || entity.moved
                        && self.is_holders(side, line, &entity.id)
                        && self.is_paired(owner);
            }
            // Code that only git moves is of an entity that stages nothing.
            let moved_by_git_only = self.stray_lines.get(side).contains_key(&line)
                && self.code_changes.get(side).contains(&line);
            !moved_by_git_only
                && !members.iter().any(|lines| {
                    lines
                        .get(side)
                        .as_ref()
                        .is_some_and(|lines| lines.contains(&line))
                })
        };
        let own_pieces = |lines: &Range<usize>, side: Side| {
            let mut pieces: Vec<Range<usize>> = Vec::new();
            for line in lines.clone().filter(|&line| own_line(side, line)) {
                match pieces.last_mut() {
                    Some(last) if last.end == line => last.end += 1,
                    _ => pieces.push(line..line + 1),
                }
            }
            pieces
        };
        let mut kept = Vec::new();
        for (old, new) in runs {
            let (old_pieces, new_pieces) =
                (own_pieces(&old, Side::Old), own_pieces(&new, Side::New));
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

    pub fn is_changed(&self, old: Option<usize>, new: Option<usize>) -> bool {
        let in_old =
            old.is_none_or(|line| self.changes.iter().any(|(range, _)| range.contains(&line)));
        let in_new =
            new.is_none_or(|line| self.changes.iter().any(|(_, range)| range.contains(&line)));
        in_old && in_new
    }

    pub fn is_stray(&self, old: Option<usize>, new: Option<usize>) -> bool {
        old.is_some_and(|line| self.stray_lines.old.contains_key(&line))
            || new.is_some_and(|line| self.stray_lines.new.contains_key(&line))
    }

    /// The lines of the other side in the change that holds a line of `side`.
    pub fn changed_with(&self, side: Side, line: usize) -> Range<usize> {
        self.changes
            .iter()
            .map(|(old, new)| match side {
                Side::Old => (old, new),
                Side::New => (new, old),
            })
            .find(|(own, _)| own.contains(&line))
            .map_or(0..0, |(_, other)| other.clone())
    }

    /// The old line of an unchanged new line; `None` for a changed one.
    pub fn old_of(&self, new: usize) -> Option<usize> {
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
    pub fn new_of(&self, old: usize) -> usize {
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
    pub fn new_position(&self, old: usize) -> usize {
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
}
