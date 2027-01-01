//! The invisible records that tell a program which lines, entity and change unit
//! a row shows (docs/contributing/row-records.md).

use std::ops::{Range, RangeInclusive};

use osc1717e::{Breadcrumb, Entity, Line, LineKind, Record};

use crate::render::Renderer;
use crate::render::paint::RowHighlights;
use crate::render::rows::{Change, Row};
use crate::render::style::{DEFAULT_FOREGROUND, DIM};
use semdiff_core::file_lines::{FileLines, contains_line, one_sided};
use semdiff_core::model::{EntityChange, chain};
use semdiff_core::report::FileChange;
use semdiff_lang_api::extract::{Span, is_id_inside};
use semdiff_staging::line_diff::ChangedRun;
use semdiff_staging::{ChangeUnit, LineRange, Side, UnitKind};

#[derive(Clone, Copy)]
pub(super) struct Tags<'a> {
    pub(super) path: &'a str,
    pub(super) lines: Option<&'a FileLines<'a>>,
    pub(super) entity: Option<EntityTag<'a>>,
    /// The same whether or not the rows are tagged with it, for what has to
    /// look alike in both views.
    pub(super) staged: Option<EntityTag<'a>>,
    /// Added or deleted whole.
    pub(super) whole: bool,
    /// Bytes of indentation to strip from the rows in place of their own
    /// deep-block rule: their block is composed with others that strip it.
    pub(super) dedent: Option<usize>,
    /// The least width of the change-unit labels, so the rows line up with
    /// those of the blocks theirs are composed with.
    pub(super) margin: usize,
}

impl Tags<'_> {
    /// The entity's change unit that stages a row. A unit can lie between the
    /// lines of another (text edited between two tags that changed), so where
    /// several contain the row, the one the plan stages its line with counts.
    pub(super) fn unit_of(&self, old: Option<usize>, new: Option<usize>) -> Option<usize> {
        let entity = self.entity?;
        let mut containing = entity
            .units
            .iter()
            .filter(|unit| unit_contains(unit, old, new))
            .map(|unit| unit.index);
        let first = containing.next()?;
        let staging = self
            .lines
            .and_then(|lines| lines.row_owner(old, new))
            .filter(|(owner, _)| *owner == entity.id)
            .and_then(|(_, unit)| unit);
        containing
            .find(|&unit| staging == Some(unit))
            .or(Some(first))
    }

    pub(super) fn units_of(&self, rows: &[Row]) -> Vec<Option<usize>> {
        rows.iter()
            .map(|row| {
                let (old, new) = row.lines()?;
                self.unit_of(old, new)
                    .or_else(|| self.lines?.blank_row_unit(self.entity?.id, old, new))
            })
            .collect()
    }
}

/// The entity whose rows are being tagged, when it can be staged.
#[derive(Clone, Copy)]
pub(super) struct EntityTag<'a> {
    pub(super) id: &'a str,
    pub(super) units: &'a [ChangeUnit],
    /// A declaration inside a statement, staged with that statement.
    pub(super) inside_statement: bool,
    /// The entity and unit that stage that statement, when it is only one.
    pub(super) statement: Option<(&'a str, Option<usize>)>,
    /// The side where the text of another entity, added or deleted whole,
    /// holds the declaration, which only its other end's statement stages.
    pub(super) apart: Option<Side>,
    /// The (old, new) lines that the heading stages besides the entity's: the
    /// members of one added or deleted whole that are staged as its text on
    /// this side, though they moved, or the statement around a declaration
    /// when the entity that has it shows no rows.
    pub(super) along: &'a [ChangedRun],
}

/// A line or unit number for a record. git counts lines in `u32` too, so it always fits.
fn record_number(number: usize) -> u32 {
    u32::try_from(number).unwrap_or(u32::MAX)
}

fn record_range(range: &Range<usize>) -> Option<RangeInclusive<u32>> {
    (!range.is_empty()).then(|| record_number(range.start)..=record_number(range.end - 1))
}

/// Whether the first of the row's records is an entity record of its own.
pub(super) fn starts_with_entity(row: &str) -> bool {
    matches!(osc1717e::records(row).next(), Some(Record::Entity(_)))
}

impl Renderer<'_> {
    /// Says so when a file cannot be staged by entity, rather than leave rows
    /// that silently cannot.
    pub(super) fn stage_note(&self, file: &FileChange) -> String {
        match file.plan() {
            Err(reason) if self.options.osc1717 => format!(" · no entity records: {reason}"),
            _ => String::new(),
        }
    }

    fn record(&self, record: &Record) -> String {
        if self.options.osc1717 {
            record.escape_sequence()
        } else {
            String::new()
        }
    }

    pub(super) fn diff_line(
        &self,
        kind: LineKind,
        new: Option<usize>,
        old: Option<usize>,
        path: &str,
    ) -> String {
        self.record(&Record::Line(Line {
            kind,
            new_line: new.map(record_number),
            old_line: old.map(record_number),
            path: path.to_owned(),
        }))
    }

    fn span(&self, new: &Range<usize>, old: &Range<usize>, path: &str) -> String {
        self.record(&Record::Span(osc1717e::Span {
            new_lines: record_range(new),
            old_lines: record_range(old),
            path: path.to_owned(),
        }))
    }

    /// The header's records, and the line records an inline first row keeps.
    /// `members`: the declarations inside its statements, with rows of their own.
    pub(super) fn entity_records<'e>(
        &self,
        tags: &Tags,
        entity: &EntityChange,
        collapsed: bool,
        members: impl Iterator<Item = &'e EntityChange> + Clone,
    ) -> (String, String) {
        // A unit with no lines (a move), or the only unit of an entity shown
        // without rows, is staged from the header row; the units of a
        // collapsed entity with several are staged together, as the entity.
        let units = tags.entity.map_or(&[][..], |entity| entity.units);
        let header_unit = if collapsed {
            let mut unshown = units.iter().filter(|unit| {
                let first = |span: &Option<Span>| span.as_ref().map(|span| span.start_line);
                !members.clone().any(|member| {
                    unit_contains(unit, first(&member.old_span), first(&member.new_span))
                })
            });
            unshown.next().filter(|_| unshown.next().is_none())
        } else {
            units.iter().find(|unit| {
                unit.kind == UnitKind::Header
                    && unit.old_lines.is_none()
                    && unit.new_lines.is_none()
            })
        };
        let tags = &Tags {
            entity: tags.entity.map(|tag| EntityTag {
                units: header_unit
                    .filter(|_| collapsed)
                    .map_or(tag.units, std::slice::from_ref),
                ..tag
            }),
            ..*tags
        };
        let line_records = self.line_records(tags, entity);
        let header =
            self.heading_stage_record(tags, header_unit.map(|unit| unit.index)) + &line_records;
        (header, line_records)
    }

    /// The `s` record of an entity's heading, or of the row that stands for
    /// all of it: a declaration inside a statement is staged with that one.
    pub(super) fn heading_stage_record(&self, tags: &Tags, unit: Option<usize>) -> String {
        tags.entity
            .and_then(|entity| entity.statement)
            .filter(|(owner, _)| tags.lines.is_none_or(|lines| !lines.refuses(owner)))
            .map_or_else(
                || self.stage_record(tags, unit),
                |(owner, unit)| self.stage_record_of(owner, unit, tags.path),
            )
    }

    /// The breadcrumb record and one `e` record per run of git's changed
    /// lines that falls inside the entity's spans, hidden lines included.
    pub(super) fn line_records(&self, tags: &Tags, entity: &EntityChange) -> String {
        if !self.options.osc1717 {
            return String::new();
        }
        let units = tags.entity.map_or(&[][..], |entity| entity.units);
        let spans = tags
            .lines
            .into_iter()
            .flat_map(|lines| lines.runs_of(entity, units))
            .map(
                |(old, new)| match tags.entity.and_then(|entity| entity.apart) {
                    Some(Side::Old) => (0..0, new),
                    Some(Side::New) => (old, 0..0),
                    None => (old, new),
                },
            )
            .chain(
                tags.entity
                    .into_iter()
                    .flat_map(|entity| entity.along)
                    .cloned(),
            );
        self.breadcrumb_record(tags, entity)
            + &spans
                .map(|(old, new)| self.span(&new, &old, tags.path))
                .collect::<String>()
    }

    /// Which entity (and change unit) a row belongs to, for staging it with
    /// `semdiff patch`.
    pub(super) fn stage_record(&self, tags: &Tags, unit: Option<usize>) -> String {
        let Some(entity) = tags
            .entity
            .filter(|entity| tags.lines.is_none_or(|lines| !lines.refuses(entity.id)))
        else {
            return String::new();
        };
        self.stage_record_of(entity.id, unit, tags.path)
    }

    /// The header's name chain, so a viewer can name the entity of its rows
    /// without splitting the id, whose names may themselves contain `::`.
    pub(super) fn breadcrumb_record(&self, tags: &Tags, entity: &EntityChange) -> String {
        let Some(tag) = tags.entity else {
            return String::new();
        };
        self.breadcrumb_record_of(tag.id, &chain(entity, " → "), tags.path)
    }

    fn breadcrumb_record_of(&self, id: &str, breadcrumb: &str, path: &str) -> String {
        self.record(&Record::Breadcrumb(Breadcrumb {
            id: id.to_owned(),
            breadcrumb: breadcrumb.to_owned(),
            path: path.to_owned(),
        }))
    }

    fn stage_record_of(&self, id: &str, unit: Option<usize>, path: &str) -> String {
        self.record(&Record::Entity(Entity {
            unit: unit.map(record_number),
            id: id.to_owned(),
            path: path.to_owned(),
        }))
    }

    pub(super) fn tagged_row(
        &self,
        tags: &Tags,
        row: &Row,
        margin: &str,
        unit: Option<usize>,
        moved: bool,
        highlights: Option<RowHighlights<'_>>,
    ) -> String {
        let tints_changes = self.options.syntax.tints_changes();
        let rendered = match (highlights, row) {
            (
                Some(RowHighlights {
                    new: Some(file),
                    whole_added: true,
                    ..
                }),
                Row::Changed {
                    change: Change::Added,
                    text,
                    spans,
                    new: Some(line_number),
                    ..
                },
            ) if spans.is_empty() && !moved => {
                let marker_fg = &self.palette.added.foreground;
                let prefix = format!("\x1b[{marker_fg}m+\x1b[{DEFAULT_FOREGROUND}m ");
                self.highlighted_line(&prefix, text, *line_number, file, false)
            }
            (
                Some(RowHighlights { new, .. }),
                Row::Changed {
                    change,
                    text,
                    spans,
                    new: new_line,
                    ..
                },
            ) if tints_changes && !moved => {
                let syntax = match change.side() {
                    Side::Old => None,
                    Side::New => new.zip(*new_line),
                };
                self.highlighted_changed(*change, text, spans, syntax)
            }
            (
                Some(RowHighlights {
                    new: Some(file), ..
                }),
                Row::Replaced {
                    before,
                    pieces,
                    new,
                    ..
                },
            ) if tints_changes => self.highlighted_replaced(before, pieces, *new, file),
            (
                Some(RowHighlights {
                    new: Some(file), ..
                }),
                Row::Context {
                    text,
                    new,
                    moved: false,
                    ..
                },
            ) => self.highlighted_line(&format!("\x1b[{DIM}m  "), text, *new, file, true),
            _ => self.row(row, moved),
        };
        let shown = format!("{margin}{rendered}");
        match row {
            Row::Elided(_) => return shown,
            // Keeps the entity's selection in a viewer unbroken across the row.
            Row::Member { .. } => return self.stage_record(tags, unit) + &shown,
            _ => {}
        }
        // The line that stays without an entity is its holder's, and the change
        // in it the entity's.
        let is_kept_line = tags.whole && matches!(row, Row::Replaced { .. });
        let stage = row
            .lines()
            .filter(|_| !is_kept_line)
            .and_then(|(old, new)| {
                self.stage_record_elsewhere(tags, old, new).or_else(|| {
                    unit.is_none()
                        .then(|| self.blank_row_records(tags, old, new))
                        .flatten()
                })
            })
            .unwrap_or_else(|| self.stage_record(tags, unit));
        stage + &self.line_record(tags, row, unit) + &shown
    }

    /// The `s` record of a line that another entity stages: a member that
    /// moved out of or into an entity staged whole is staged on its own, also
    /// from the entity's rows; a declaration inside a statement, with the
    /// unit of that statement.
    pub(super) fn stage_record_elsewhere(
        &self,
        tags: &Tags,
        old: Option<usize>,
        new: Option<usize>,
    ) -> Option<String> {
        let entity = tags
            .entity
            .filter(|entity| tags.whole || entity.inside_statement)?;
        let lines = tags.lines?;
        let (owner, unit) = lines
            .row_owner(old, new)
            .or_else(|| {
                let (side, line) = one_sided(old, new)?;
                let (owner, unit) = lines.blank_line_owner(side, line)?;
                Some((owner.as_str(), *unit))
            })
            // git can count another copy of the line as the changed one.
            .or(entity.statement)
            .filter(|(owner, _)| !lines.refuses(owner))?;
        let unit = unit.filter(|_| entity.inside_statement);
        (owner != entity.id).then(|| self.stage_record_of(owner, unit, tags.path))
    }

    /// The records of a blank line beside a nested entity that is staged with
    /// it. Its breadcrumb too, as the row can come before the entity's header.
    fn blank_row_records(
        &self,
        tags: &Tags,
        old: Option<usize>,
        new: Option<usize>,
    ) -> Option<String> {
        let entity = tags.entity?;
        let lines = tags.lines?;
        let (owner, breadcrumb) = lines
            .blank_row_owner(old, new)
            .filter(|(owner, _)| *owner != entity.id && !lines.refuses(owner))?;
        Some(
            self.stage_record_of(owner, None, tags.path)
                + &self.breadcrumb_record_of(owner, breadcrumb, tags.path),
        )
    }

    /// The records of the new line `new` and of the old lines `old` and
    /// `hidden` it stands for, one for each run of them.
    fn joined_span(&self, old: usize, hidden: &[usize], new: usize, path: &str) -> String {
        let mut runs: Vec<(usize, usize)> = vec![(old, old)];
        for &line in hidden {
            match runs.last_mut() {
                Some((_, last)) if *last + 1 == line => *last = line,
                _ => runs.push((line, line)),
            }
        }
        let mut shown = new..new + 1;
        runs.into_iter()
            .map(|(first, last)| {
                let new = std::mem::take(&mut shown);
                self.span(&new, &(first..last + 1), path)
            })
            .collect()
    }

    /// The record naming the line of git's diff that the row stands for.
    fn line_record(&self, tags: &Tags, row: &Row, unit: Option<usize>) -> String {
        let path = tags.path;
        let in_unit =
            unit.is_some() || tags.entity.is_some_and(|entity| entity.statement.is_some());
        let (change, old, new) = match *row {
            // A line drawn as context because only its layout changed (code
            // re-indented inside a new block, a list reflowed onto several
            // lines) is still a change to git; a stray line that git aligned
            // with a neighbour's brace stays context.
            Row::Context {
                old,
                new,
                ref hidden,
                moved,
                ..
            } => {
                // A line the entity shares with a child (the first line of a
                // compact YAML item) is the child's to stage.
                let childs = tags.lines.zip(tags.entity).is_some_and(|(lines, entity)| {
                    lines
                        .row_owner(old, Some(new))
                        .is_some_and(|(owner, _)| is_id_inside(owner, entity.id))
                });
                let outside_units = tags
                    .entity
                    .is_some_and(|entity| !entity.units.is_empty() && unit.is_none());
                // A line that a moved member shares with the class it left or
                // went to has a row of its own there.
                let has_own_row = |old, new| {
                    moved
                        && tags.lines.zip(tags.entity).is_some_and(|(lines, entity)| {
                            lines
                                .row_owner(old, new)
                                .is_some_and(|(owner, _)| owner != entity.id)
                        })
                };
                // git takes one of the two for a copy elsewhere. What can't be
                // staged by entity is staged by git's lines.
                let is_kept = !moved
                    && hidden.is_empty()
                    && tags.lines.zip(tags.entity).is_some_and(|(lines, entity)| {
                        !lines.refuses(entity.id)
                            && old.is_some_and(|old| lines.is_same_text(old, new))
                    });
                let changed = |old, new| {
                    !childs
                        && !is_kept
                        && !has_own_row(old, new)
                        && !outside_units
                        && tags.lines.is_some_and(|lines| {
                            lines.is_changed(old, new) && !lines.is_stray(old, new)
                        })
                };
                let changes_old = old.is_some() && changed(old, None);
                match (old, changed(None, Some(new))) {
                    (None, true) => return self.span(&(new..new + 1), &(0..0), path),
                    (Some(old), true) if changes_old || in_unit => {
                        return self.joined_span(old, hidden, new, path);
                    }
                    (Some(_), true) => (Change::Added, None, Some(new)),
                    // The old line may be one a reflow hid, not the row's text.
                    (Some(old), false) if changes_old => {
                        return self.span(&(0..0), &(old..old + 1), path);
                    }
                    (_, false) => {
                        return self.diff_line(LineKind::Context, Some(new), None, path);
                    }
                }
            }
            Row::Elided(_) | Row::Member { .. } => return String::new(),
            Row::Replaced {
                old,
                new,
                ref hidden,
                ..
            } if !hidden.is_empty() => return self.joined_span(old, hidden, new, path),
            Row::Replaced { old, new, .. } => (Change::Gained, Some(old), Some(new)),
            Row::Changed {
                change, old, new, ..
            } => (change, old, new),
        };
        // The old line of an entity that left one deleted around it goes with
        // that one. A declaration inside a statement is staged by an entity
        // around it too, and has only the lines that the same one stages.
        let own = |side: Side, line: usize| {
            tags.lines.zip(tags.entity).is_none_or(|(lines, entity)| {
                let owner = |old, new| lines.row_owner(old, new).map(|(owner, _)| owner);
                !lines.is_holders(side, line, entity.id)
                    || entity.inside_statement
                        && owner(old, new)
                            == owner(side.pick(Some(line), None), side.pick(None, Some(line)))
            })
        };
        // A line that semdiff's own line diff makes a change but git's does not
        // (the line-diff fallback of a broken entity) has no identity to state;
        // a whole-added/deleted entity or a change unit states every one of its lines.
        let changed = |side: Side, line: usize| {
            in_unit
                || tags.lines.is_none_or(|lines| {
                    lines.is_changed(side.pick(Some(line), None), side.pick(None, Some(line)))
                })
        };
        let stated = |side: Side, line: Option<usize>| {
            line.filter(|&line| tags.whole || own(side, line) && changed(side, line))
        };
        let (old, new) = (stated(Side::Old, old), stated(Side::New, new));
        match (change, old, new) {
            (Change::Removed, Some(old), _) => {
                let position = tags.lines.map_or(old, |lines| lines.new_position(old));
                self.diff_line(LineKind::Deleted, Some(position), Some(old), path)
            }
            (Change::Added, _, Some(new)) => self.diff_line(LineKind::Added, Some(new), None, path),
            (Change::Gained | Change::Lost, old, new) if old.or(new).is_some() => {
                let range = |line: Option<usize>| line.map_or(0..0, |line| line..line + 1);
                self.span(&range(new), &range(old), path)
            }
            _ => String::new(),
        }
    }
}

pub(super) fn unit_contains(unit: &ChangeUnit, old: Option<usize>, new: Option<usize>) -> bool {
    let has = |lines: Option<LineRange>, line: Option<usize>| {
        lines
            .zip(line)
            .is_some_and(|(lines, line)| contains_line(&[lines.inclusive()], line))
    };
    has(unit.old_lines, old) || has(unit.new_lines, new)
}
