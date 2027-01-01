//! Property tests for staging TypeScript, YAML and TOML by entity and change
//! unit: generated before/after pairs go through the same checks as the
//! fixtures in `staging.rs`. `git apply` applies the patches, which must leave the
//! text that `semdiff stage` writes.
//!
//! `scripts/fuzz.py` runs them with many seeds and reduces what they find;
//! `SEMDIFF_FUZZ_CORPUS=<dir>:<dir>` adds the `.ts` files under those
//! directories to the seeds.
//!
//! `replayed_history_stages_and_renders` runs the same checks on the files of
//! real commits in every language (`scripts/replay-corpus` fetches a corpus).
// The picks come from matching on an `&Edit`.
#![allow(clippy::trivially_copy_pass_by_ref)]

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{Read as _, Write as _};
use std::ops::Not;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Context, Result, bail, ensure};
use git2::Repository;
use proptest::prelude::*;
use proptest::sample::Index;
use proptest::strategy::ValueTree;
use proptest::test_runner::TestCaseError;
use semdiff_core::StageDirection::{Stage, Unstage};
use semdiff_core::git::{FileInput, ThirdVersion};
use semdiff_core::model::EntityChange;
use semdiff_core::{
    FileChange, Languages, ParsedSide, PatchRequest, Report, StageDirection, StagingFile,
    StagingWarning, diff_contents, diff_input_reusing, parse_contents, patch_contents,
    staging_contents,
};
use semdiff_lang_api::extract::{LineIndex, is_id_inside};
use semdiff_render::{RenderOptions, render};
use semdiff_staging::line_diff::LineChanges;
use semdiff_staging::{Side, Sides, pairing};
use semdiff_test_support::{
    Applied, apply_exactly, ensure_applies, ensure_result, every_language, strip_colors,
};

/// How `stage` checks its patches with git, besides `apply_exactly`.
enum GitCheck {
    /// One `git apply` per patch, at once.
    Each,
    /// The patches of an `applied_by_git` check, applied together at its end.
    Batch(Vec<Applied>),
    /// Not with git: `apply_exactly` alone, which the other modes keep in
    /// step with git.
    Off,
}

thread_local! {
    static GIT_CHECK: RefCell<GitCheck> = const { RefCell::new(GitCheck::Each) };
}

/// Runs `check` with the patches it stages applied by git in one process at
/// the end, as one `git apply` per patch costs more than the rest of a check.
/// A patch git rejects, or applies to another text, is the first failure.
fn applied_by_git(check: impl FnOnce() -> Result<()>) -> Result<()> {
    GIT_CHECK.set(GitCheck::Batch(Vec::new()));
    let verdict = check();
    let batch = match GIT_CHECK.replace(GitCheck::Each) {
        GitCheck::Batch(batch) => batch,
        GitCheck::Each | GitCheck::Off => Vec::new(),
    };
    ensure_applies(&batch)?;
    verdict
}

/// Runs `check` with its patches applied by `apply_exactly` alone: replay
/// stages too many for git, and the fuzz properties check that the two agree.
fn without_git<T>(check: impl FnOnce() -> T) -> T {
    GIT_CHECK.set(GitCheck::Off);
    let result = check();
    GIT_CHECK.set(GitCheck::Each);
    result
}

thread_local! {
    /// The resolver the checks pick languages by: the replayed repository's,
    /// so that its `.gitattributes` choose as they do for its users.
    static LANGUAGES: RefCell<Languages> = RefCell::new(every_language());
}

fn languages() -> Languages {
    LANGUAGES.with_borrow(Clone::clone)
}

/// A text a check diffs many others against (the file's old or new
/// version), parsed when a diff first needs it.
struct FixedSide {
    path: String,
    text: String,
    parsed: std::cell::OnceCell<Option<ParsedSide>>,
}

thread_local! {
    static FIXED_SIDES: RefCell<Vec<FixedSide>> = const { RefCell::new(Vec::new()) };
}

/// Runs `check` with `texts`, the file at `path` in `HEAD` and in the working
/// tree, parsed at most once.
fn with_fixed_sides<T>(path: &str, texts: [&str; 2], check: impl FnOnce() -> T) -> T {
    FIXED_SIDES.set(
        texts
            .iter()
            .map(|text| FixedSide {
                path: path.to_owned(),
                text: (*text).to_owned(),
                parsed: std::cell::OnceCell::new(),
            })
            .collect(),
    );
    let result = check();
    FIXED_SIDES.take();
    result
}

fn file_change(path: &str, old: &str, new: &str) -> FileChange {
    FIXED_SIDES.with_borrow(|fixed| {
        let parsed: Vec<&ParsedSide> = fixed
            .iter()
            .filter(|side| side.path == path && (side.text == old || side.text == new))
            .filter_map(|side| {
                side.parsed
                    .get_or_init(|| parse_contents(&languages(), path, &side.text))
                    .as_ref()
            })
            .collect();
        // `HEAD` and the working tree, while `old` or `new` is the index.
        let third_version = match fixed.as_slice() {
            [head, _] if head.path != path => None,
            [head, worktree] if new == worktree.text && old != head.text => {
                Some(ThirdVersion::Head(head.text.clone()))
            }
            [head, worktree] if old == head.text && new != worktree.text => {
                Some(ThirdVersion::Worktree(worktree.text.clone()))
            }
            _ => None,
        };
        let side = |text: &str| Some((path.to_owned(), text.as_bytes().to_vec()));
        let mut input = FileInput::from_contents(languages(), side(old), side(new));
        input.third_version = Box::new(|| third_version);
        diff_input_reusing(input, &parsed)
    })
}

/// A report of one file.
fn report(path: &str, old: &str, new: &str) -> Report {
    Report {
        schema_version: 1,
        files: vec![file_change(path, old, new)],
        unmerged: Vec::new(),
    }
}

fn has_syntax_errors(path: &str, text: &str) -> bool {
    diff_contents(
        &languages(),
        None,
        Some((path.to_owned(), text.as_bytes().to_vec())),
    )
    .parse_errors()
}

fn request(entity: &str, units: &[usize], direction: StageDirection) -> PatchRequest {
    PatchRequest {
        entity: entity.to_owned(),
        units: units.to_vec(),
        direction,
    }
}

struct Staged {
    text: String,
    patch: String,
    syntax_warning: bool,
    /// The other entities staged along.
    also: Vec<String>,
}

/// Stages `entity` (some of its units) on the old side of `file`, or takes
/// it out of the new side to unstage it, and returns the new index text.
fn stage(
    file: &FileChange,
    entity: &str,
    units: &[usize],
    direction: StageDirection,
) -> Result<Staged> {
    let staged = patch_contents(file, &request(entity, units, direction))?;
    let index = match direction {
        Stage => &file.old_text,
        Unstage => &file.new_text,
    };
    let applied = Applied {
        path: file.path.clone(),
        base: index.clone(),
        patch: staged.text.clone(),
        result: staged.result.clone(),
    };
    let exactly = apply_exactly(applied.base.as_deref(), &applied.patch)
        .with_context(|| format!("applying\n{}", applied.patch))?;
    ensure_result(&applied, exactly)?;
    let unbatched = GIT_CHECK.with_borrow_mut(|check| match check {
        GitCheck::Each => Some(applied),
        GitCheck::Batch(batch) => {
            batch.push(applied);
            None
        }
        GitCheck::Off => None,
    });
    if let Some(applied) = unbatched {
        ensure_applies(&[applied])?;
    }
    let text = staged.result.context("the patch removes the file")?;
    Ok(Staged {
        text,
        syntax_warning: staged
            .warnings
            .iter()
            .any(|warning| matches!(warning, StagingWarning::SyntaxError { .. })),
        patch: staged.text,
        also: staged.also,
    })
}

fn stageable(file: &FileChange) -> Result<StagingFile> {
    let staging = staging_contents(file);
    ensure!(
        staging.stageable || staging.entities.is_empty(),
        "refuses to stage by entity: {:?}",
        staging.warnings
    );
    Ok(staging)
}

/// Unstages whatever `file`, the diff of HEAD and the index, lists, one entity
/// at a time, until the index is HEAD again, or until an unstage leaves a
/// syntax error its warning predicted (the entity boundaries after it are
/// unreliable).
fn unstage_everything(mut file: FileChange) -> Result<()> {
    let head = file.old_text.clone().unwrap_or_default();
    for _ in 0..40 {
        let index = file.new_text.as_deref().unwrap_or_default();
        let Some(entity) = file.entities.first() else {
            bail!("nothing left to unstage, but the index is\n{index}");
        };
        let id = &entity.id;
        let unstaged = stage(&file, id, &[], Unstage)
            .with_context(|| format!("unstaging {id} from\n{index}"))?;
        if *unstaged.text == *head {
            return Ok(());
        }
        let rest = file_change(&file.path, &head, &unstaged.text);
        if rest.parse_errors() {
            ensure!(
                unstaged.syntax_warning,
                "unstaging {id} leaves a syntax error that no warning predicted\n{}",
                unstaged.patch
            );
            return Ok(());
        }
        file = rest;
    }
    bail!("unstaging does not converge")
}

/// What the properties decide by chance besides the texts.
#[derive(Debug, Clone)]
struct Choices {
    order: Vec<Index>,
    pair: (Index, Index),
}

fn choices() -> impl Strategy<Value = Choices> {
    (
        prop::collection::vec(any::<Index>(), 0..20),
        any::<(Index, Index)>(),
    )
        .prop_map(|(order, pair)| Choices { order, pair })
}

/// Choices for a pair that is not generated, the same ones each time.
fn fixed_choices() -> impl Iterator<Item = Result<Choices>> {
    let mut runner = proptest::test_runner::TestRunner::deterministic();
    std::iter::repeat_with(move || {
        choices()
            .new_tree(&mut runner)
            .map(|tree| tree.current())
            .map_err(|reason| anyhow::anyhow!(reason))
    })
}

/// Properties named in `SEMDIFF_FUZZ_SKIP` (comma-separated) are not
/// checked, to look past a known failure for others.
fn enabled(property: &str) -> bool {
    std::env::var("SEMDIFF_FUZZ_SKIP")
        .is_ok_and(|skip| skip.split(',').any(|name| name.trim() == property))
        .not()
}

/// How poorgit renders a diff: with row records, without colour.
fn plain() -> RenderOptions {
    RenderOptions {
        osc1717: true,
        ..RenderOptions::default()
    }
}

fn check(path: &str, old: &str, new: &str, choices: &Choices, on_failure: OnFailure) -> Result<()> {
    let report = report(path, old, new);
    let file = &report.files[0];
    let rendered = render(&report, &plain());
    let staging = match stageable(file) {
        Ok(staging) => staging,
        Err(error) => return on_failure("file", error),
    };
    check_diffed(
        path, old, new, file, &rendered, &staging, choices, on_failure,
    )
}

/// Decides on a failure in a scope (the kind of the entity that fails, or the
/// property of several): `Err` ends the checks, `Ok` goes on to the next.
type OnFailure<'a> = &'a mut dyn FnMut(&str, anyhow::Error) -> Result<()>;

/// `check` on the diff of `old` and `new` that the caller has already made,
/// rendered with `plain`.
#[allow(clippy::too_many_arguments)]
fn check_diffed(
    path: &str,
    old: &str,
    new: &str,
    file: &FileChange,
    rendered: &str,
    staging: &StagingFile,
    choices: &Choices,
    on_failure: OnFailure,
) -> Result<()> {
    let joints = joints(path);
    let rows = shown_rows(rendered, old, new);
    // An entity and its only unit stage the same text.
    let mut unstaged = BTreeSet::new();

    for entity in &staging.entities {
        // A collapsed entity shows no unit rows: poorgit stages its units
        // together from the header, as the entity. The rows of a declaration
        // in one of its statements can name the unit of that statement.
        let collapsed = !rows
            .iter()
            .any(|((id, unit), shown)| *id == entity.id && !unit.is_empty() && shown.in_own_block);
        let shared = shared_lines(file, &rows, &entity.id);
        let mut selections = vec![Vec::new()];
        selections.extend(entity.units.iter().map(|unit| vec![unit.index]));
        for units in selections {
            let label = format!("{} {units:?}", entity.id);
            let staged = match stage(file, &entity.id, &units, Stage).context(label.clone()) {
                Ok(staged) => staged,
                Err(error) => {
                    on_failure(&entity.kind, error)?;
                    continue;
                }
            };
            let index = file_change(path, old, &staged.text);
            if !staged.syntax_warning && index.parse_errors() {
                let error = anyhow::anyhow!(
                    "{label}: leaves a syntax error that no warning predicted\n{}",
                    staged.patch
                );
                on_failure(&entity.kind, error)?;
            }
            let selectable = units.is_empty()
                || !collapsed
                || rows.contains_key(&(entity.id.clone(), units.clone()));
            if enabled("shown") && selectable {
                let shown = rows
                    .iter()
                    .filter(|((id, unit), _)| {
                        *id == entity.id && (units.is_empty() || unit.as_slice() == units)
                    })
                    .map(|(_, lines)| lines)
                    .collect::<Vec<_>>();
                // The entities staged along change some of what their rows
                // show.
                let along = rows
                    .iter()
                    .filter(|((id, _), _)| staged.also.contains(id))
                    .map(|(_, lines)| lines);
                // Where an entity shares its name, git may align its lines
                // with the other one's: rows with no line records are
                // accepted then.
                let aligned_elsewhere = entity.id.contains('#')
                    && shown.iter().all(|lines| {
                        Side::BOTH
                            .iter()
                            .all(|&side| lines.changed(side).is_empty())
                    });
                // A move stands on the header row, whose spans cover the
                // whole entity: it changes some of what the row shows.
                let moves = units.first().is_some_and(|&index| {
                    entity.units.iter().any(|unit| {
                        unit.index == index && unit.old_lines.is_none() && unit.new_lines.is_none()
                    })
                });
                let staged_in_old_place = !moves
                    && if units.is_empty() {
                        holder_at_other_depth(file, &entity.id)
                    } else {
                        staged.also.is_empty() && moved_to_other_depth(file, &entity.id)
                    };
                if !aligned_elsewhere {
                    check_shown(
                        joints.or(staged_in_old_place.then_some(str::trim_start)),
                        old,
                        new,
                        shown.into_iter(),
                        along,
                        &shared,
                        &staged.patch,
                        moves,
                    )
                    .with_context(|| format!("{label}: shown in poorgit\n{rendered}"))
                    .or_else(|error| on_failure(&entity.kind, error))?;
                }
            }
            if !index.parse_errors() && unstaged.insert(staged.text) {
                unstage_everything(index)
                    .with_context(|| format!("{label}: after\n{}", staged.patch))
                    .or_else(|error| on_failure(&entity.kind, error))?;
            }
        }
        // The end of the file goes with the module entity as a whole, never
        // as a unit.
        if enabled("units") && !entity.units.is_empty() && entity.kind != "module" {
            let all: Vec<usize> = entity.units.iter().map(|unit| unit.index).collect();
            units_make_the_entity(file, &entity.id, &all)
                .or_else(|error| on_failure(&entity.kind, error))?;
        }
    }

    if enabled("order") {
        stage_in_order(path, old, new, staging.entities.len(), &choices.order)
            .or_else(|error| on_failure("order", error))?;
    }
    if enabled("pair") {
        stage_pair_both_ways(file, new, staging, choices.pair)
            .or_else(|error| on_failure("pair", error))?;
    }
    Ok(())
}

/// Staging `all` the units of `entity` gives the patch of the entity.
fn units_make_the_entity(file: &FileChange, entity: &str, all: &[usize]) -> Result<()> {
    let whole = patch_contents(file, &request(entity, &[], Stage))?.text;
    let units = patch_contents(file, &request(entity, all, Stage))?.text;
    ensure!(
        whole == units,
        "{entity}: all its units are not the entity\n{whole}\n{units}"
    );
    Ok(())
}

/// Old and new line numbers that rows of the rendered diff stand for, by the
/// entity and unit of their `s` record: what poorgit stages for those rows.
#[derive(Debug, Default)]
struct Shown {
    old: BTreeSet<usize>,
    new: BTreeSet<usize>,
    /// What rows without a line record show: a line git pairs elsewhere
    /// (two entities of one name) has no identity to state.
    unidentified: Vec<String>,
    /// The change lines of rows drawn as context (old, new): a reflowed line
    /// git counts as changed in the whole diff may or may not be changed by
    /// a unit's own patch, as git aligns that diff on its own.
    context_old: BTreeSet<usize>,
    context_new: BTreeSet<usize>,
    /// The change lines of the entity's own headings, which restate those of
    /// the rows below.
    heading_old: BTreeSet<usize>,
    heading_new: BTreeSet<usize>,
    /// One of the rows is below a heading of the entity itself.
    in_own_block: bool,
}

impl Shown {
    fn changed(&self, side: Side) -> BTreeSet<usize> {
        side.pick(&self.old, &self.new) | side.pick(&self.heading_old, &self.heading_new)
    }
}

fn percent_decode(text: &str) -> String {
    let mut bytes = Vec::new();
    let mut rest = text.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        let hex = tail
            .get(..2)
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        if let (b'%', Some(decoded)) = (byte, hex) {
            bytes.push(decoded);
            rest = tail.get(2..).unwrap_or_default();
        } else {
            bytes.push(byte);
            rest = tail;
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// `text` with the `keep` markers unwrapped and the `drop` spans removed.
/// Read from the left: a span's own text may hold a marker's characters
/// (`{+) {+}` is the added `) {`).
fn unmark(text: &str, keep: (&str, &str), drop: (&str, &str)) -> String {
    let mut unmarked = String::new();
    let mut rest = text;
    loop {
        let opening = [keep, drop]
            .into_iter()
            .filter_map(|markers| Some((rest.find(markers.0)?, markers)))
            .min_by_key(|(at, _)| *at);
        let Some((at, (open, close))) = opening else {
            unmarked.push_str(rest);
            return unmarked;
        };
        let (before, after) = rest.split_at(at);
        unmarked.push_str(before);
        let after = after.strip_prefix(open).unwrap_or(after);
        let Some((span, tail)) = after.split_once(close) else {
            unmarked.push_str(after);
            return unmarked;
        };
        if open == keep.0 {
            unmarked.push_str(span);
        }
        rest = tail;
    }
}

fn range_of(field: &str) -> Vec<usize> {
    match field.split_once('-') {
        Some((start, end)) => match (start.parse::<usize>(), end.parse::<usize>()) {
            (Ok(start), Ok(end)) => (start..=end).collect(),
            _ => Vec::new(),
        },
        None => field.parse().into_iter().collect(),
    }
}

/// The number of lines that a `⋯ 3 unchanged lines` row stands for.
fn elided_count(row: &str) -> Option<usize> {
    let (_, text) = row.split_once("⋯ ")?;
    let (count, _) = text.split_once(" unchanged line")?;
    count.parse().ok()
}

/// The entity and unit of an `s` record.
type RowKey = (String, Vec<usize>);

/// Where the row above is: the last line on each side that it, or a row of the
/// same entity before it, shows.
struct Above {
    key: RowKey,
    old: Option<usize>,
    new: Option<usize>,
}

impl Above {
    /// The row `key` with these records, below `self`.
    fn followed_by(
        above: Option<Self>,
        key: RowKey,
        records: &[Vec<&str>],
        is_heading: bool,
        changes: &LineChanges,
    ) -> Self {
        let (mut old, mut new) = above
            .filter(|above| above.key.0 == key.0)
            .map_or((None, None), |above| (above.old, above.new));
        for record in records.iter().filter(|_| !is_heading) {
            let line = |field: &str| range_of(field).pop();
            let (shown_old, shown_new) = match record.as_slice() {
                ["c", new, _, _] => {
                    let new = line(new);
                    let old = new.and_then(|new| changes.other_of_unchanged(Side::New, new));
                    (old, new)
                }
                ["d", _, old, _] => (line(old), None),
                ["a", new, _, _] => (None, line(new)),
                ["e", new, old, _] => (line(old), line(new)),
                _ => continue,
            };
            old = shown_old.or(old);
            new = shown_new.or(new);
        }
        Self { key, old, new }
    }

    /// Both ends of a row that stands for the same code on both sides, when its
    /// records name only one: git matches the other with a copy elsewhere. It is
    /// the line below the last one shown on its side, if that `is_same_code`.
    fn with_unnamed_end(
        &mut self,
        (old_above, new_above): (Option<usize>, Option<usize>),
        is_same_code: impl Fn(&(usize, usize)) -> bool,
    ) -> Option<(usize, usize)> {
        let ends = match (self.old == old_above, self.new == new_above) {
            (true, false) => (old_above? + 1, self.new?),
            (false, true) => (self.old?, new_above? + 1),
            _ => return None,
        };
        is_same_code(&ends).then(|| {
            (self.old, self.new) = (Some(ends.0), Some(ends.1));
            ends
        })
    }

    /// Goes past `count` hidden lines, and gives their numbers on both sides.
    fn skip(&mut self, count: usize) -> Vec<(usize, usize)> {
        let (Some(old), Some(new)) = (&mut self.old, &mut self.new) else {
            return Vec::new();
        };
        let hidden = (*old + 1..=*old + count).zip(*new + 1..).collect();
        *old += count;
        *new += count;
        hidden
    }
}

fn shown_rows(rendered: &str, old: &str, new: &str) -> BTreeMap<RowKey, Shown> {
    let mut rows: BTreeMap<RowKey, Shown> = BTreeMap::new();
    let mut heading = None;
    let changes = LineChanges::between(old, new);
    let (old_lines, new_lines): (Vec<&str>, Vec<&str>) =
        (old.lines().collect(), new.lines().collect());
    let is_indented_anew = |&(old, new): &(usize, usize)| {
        old_lines
            .get(old - 1)
            .zip(new_lines.get(new - 1))
            .is_some_and(|(old, new)| old != new && old.trim() == new.trim())
    };
    let mut above: Option<Above> = None;
    for row in rendered.lines() {
        let records: Vec<Vec<&str>> = row
            .split("\x1b]1717;1;")
            .skip(1)
            .filter_map(|record| record.split_once('\x07'))
            .map(|(record, _)| record.splitn(4, ';').collect())
            .collect();
        let Some(key) = records.iter().find_map(|record| match record.as_slice() {
            ["s", unit, id, _] => Some((percent_decode(id), unit.parse().into_iter().collect())),
            _ => None,
        }) else {
            // Code that is only indented anew is hidden as unchanged too, so
            // the row can hide the other end of a copy that is shown.
            if let Some(count) = elided_count(&strip_colors(row))
                && let Some(above) = &mut above
            {
                let hidden = above.skip(count);
                let shown = rows.entry(above.key.clone()).or_default();
                for (old, new) in hidden.into_iter().filter(is_indented_anew) {
                    shown.context_old.insert(old);
                    shown.context_new.insert(new);
                }
            }
            continue;
        };
        let text = row.rsplit('\x07').next().unwrap_or_default();
        let plain = strip_colors(text);
        let is_heading = plain.trim_start().starts_with("──");
        let row_above = above.take();
        let last_shown = row_above
            .as_ref()
            .map_or((None, None), |above| (above.old, above.new));
        let this = above.insert(Above::followed_by(
            row_above,
            key.clone(),
            &records,
            is_heading,
            &changes,
        ));
        if let Some(named) = records.iter().find_map(|record| match record.as_slice() {
            ["b", id, _, _] => Some(percent_decode(id)),
            _ => None,
        }) {
            heading = Some(named);
        }
        let in_own_block = heading.as_ref() == Some(&key.0);
        let shown = rows.entry(key).or_default();
        shown.in_own_block |= in_own_block;
        // The row's marker follows the unit column (`u1 ┌ `, `   │ `), if any.
        let body = plain
            .char_indices()
            .take(8)
            .find(|(_, character)| matches!(character, '─' | '┌' | '│' | '└'))
            .map_or(plain.as_str(), |(at, glyph)| {
                plain.get(at + glyph.len_utf8() + 1..).unwrap_or_default()
            });
        let marker = body.trim_start().chars().next();
        // A summary row stands for all of the entity's lines, also those git
        // aligns elsewhere (a doc comment that stays when its entity goes).
        let summary = text
            .rsplit_once(" … ")
            .is_some_and(|(_, count)| count.trim_end().ends_with(" lines"));
        let identified = match marker {
            Some('+') => records.iter().any(|record| record.first() == Some(&"a")),
            Some('-') => records.iter().any(|record| record.first() == Some(&"d")),
            _ => records
                .iter()
                .any(|record| matches!(record.first(), Some(&("c" | "d" | "a" | "e")))),
        };
        if summary || marker == Some('~') || !identified {
            // A change row whose own line has no record still shows that
            // line; a `~` row shows both sides beside any records it has.
            shown.unidentified.extend([
                unmark(text, ("[-", "-]"), ("{+", "+}")),
                unmark(text, ("{+", "+}"), ("[-", "-]")),
            ]);
        }
        // An inline row without a unit shares the unit column's indentation;
        // its change marker still makes it a change rather than context.
        let context = body.starts_with("  ")
            && !matches!(marker, Some('-' | '+' | '~' | '‹' | '›'))
            && !body.trim().is_empty();
        let (old_lines, new_lines) = if is_heading && in_own_block {
            (&mut shown.heading_old, &mut shown.heading_new)
        } else if context {
            (&mut shown.context_old, &mut shown.context_new)
        } else {
            (&mut shown.old, &mut shown.new)
        };
        if context
            && !is_heading
            && let Some((old, new)) = this.with_unnamed_end(last_shown, is_indented_anew)
        {
            old_lines.insert(old);
            new_lines.insert(new);
        }
        for record in &records {
            match record.as_slice() {
                ["d", _, old, _] => old_lines.extend(range_of(old)),
                ["a", new, _, _] => new_lines.extend(range_of(new)),
                ["e", new, old, _] => {
                    new_lines.extend(range_of(new));
                    old_lines.extend(range_of(old));
                }
                _ => {}
            }
        }
    }
    rows
}

/// Adds the lines of a heading to those of the rows below it, `shown`. Of two
/// lines with the same text, the heading names the one that git changes, and a
/// row can name the other. The rows then say which copies change.
fn add_heading(
    shown: &mut Sides<BTreeSet<usize>>,
    heading: &Sides<BTreeSet<usize>>,
    lines: &Sides<Vec<&str>>,
) {
    let text = |side: Side, line: usize| lines.get(side).get(line - 1).copied();
    let named_by_rows: BTreeSet<_> = Side::BOTH
        .into_iter()
        .flat_map(|side| {
            (shown.get(side) - heading.get(side))
                .into_iter()
                .map(move |line| text(side, line))
        })
        .collect();
    let added = Sides::of(|side| {
        let lines = heading.get(side).iter().copied();
        lines
            .filter(|&line| !named_by_rows.contains(&text(side, line)))
            .collect::<Vec<_>>()
    });
    shown.old.extend(added.old);
    shown.new.extend(added.new);
}

/// A line of closers alone (`}`, `})`, `],`, `</ul>`, `end)`, `fi`), which git
/// may pair with a neighbour's alike line where no entity boundary can follow
/// it.
fn closes_alone(text: &str) -> bool {
    let is_closer = |character: char| character.is_whitespace() || "})],;".contains(character);
    let text = text.trim();
    let is_end_tag = text
        .strip_prefix("</")
        .and_then(|text| text.strip_suffix('>'))
        .is_some_and(|name| !name.contains(['<', '>']));
    let is_end_keyword = ["end", "fi", "done", "esac"].contains(&text.trim_end_matches(is_closer));
    !text.is_empty() && text.chars().all(is_closer) || is_end_tag || is_end_keyword
}

/// Texts that can be compared between the lines shown and the lines a patch
/// changes: git may pair a blank line, or one that `closes_alone`, with a
/// neighbour's, and a last line that only gains or loses its newline shows as
/// removed and added.
/// Joints are left out where they move (`joints`).
fn comparable(
    mut removed: Vec<String>,
    mut added: Vec<String>,
    joints: Joints,
) -> (Vec<String>, Vec<String>) {
    for lines in [&mut removed, &mut added] {
        lines.retain(|text| text.chars().any(char::is_alphanumeric) && !closes_alone(text));
        if let Some(without) = joints {
            for text in lines.iter_mut() {
                *text = without(text).to_owned();
            }
        }
        lines.sort();
    }
    let mut remaining_added = added;
    let mut kept_removed = Vec::with_capacity(removed.len());
    for text in removed {
        if let Some(position) = remaining_added.iter().position(|other| *other == text) {
            remaining_added.remove(position);
        } else {
            kept_removed.push(text);
        }
    }
    (kept_removed, remaining_added)
}

/// Whether an entity moved to a place with another indentation. A unit of it
/// staged without the move keeps the old indentation, while its rows show the
/// new one.
fn moved_to_other_depth(file: &FileChange, id: &str) -> bool {
    has_other_depth(file, |entity| {
        entity.id == id && (entity.moved || entity.reparented)
    })
}

/// Whether an entity around an added or deleted one has another indentation,
/// which staging the inner one leaves alone.
fn holder_at_other_depth(file: &FileChange, id: &str) -> bool {
    file.entities.iter().any(|entity| {
        entity.id == id
            && matches!(
                entity.change,
                semdiff_core::ChangeKind::Added | semdiff_core::ChangeKind::Deleted
            )
    }) && has_other_depth(file, |entity| is_id_inside(id, &entity.id))
}

fn has_other_depth(file: &FileChange, chosen: impl Fn(&EntityChange) -> bool) -> bool {
    let indentation = |text: Option<&str>, start_line: usize| {
        let line = text?.lines().nth(start_line.checked_sub(1)?)?;
        Some(line.len() - line.trim_start().len())
    };
    file.entities.iter().any(|entity| {
        chosen(entity)
            && entity
                .old_span
                .as_ref()
                .zip(entity.new_span.as_ref())
                .is_some_and(|(old, new)| {
                    indentation(file.old_text.as_deref(), old.start_line)
                        != indentation(file.new_text.as_deref(), new.start_line)
                })
    })
}

/// The lines that rows of an entity other than `id` show too, as both have
/// code on them (`class Tax { rate() { return 0; } }`), or a change unit each
/// (one for the code, one for the spaces after it). Staging one of the two
/// gives a line that is on neither side.
fn shared_lines(
    file: &FileChange,
    rows: &BTreeMap<RowKey, Shown>,
    id: &str,
) -> Sides<BTreeSet<usize>> {
    Sides::of(|side| {
        let text = side
            .pick(&file.old_text, &file.new_text)
            .as_deref()
            .unwrap_or_default();
        let with_unit = |own: bool| -> BTreeSet<usize> {
            rows.iter()
                .filter(|((entity, unit), _)| (entity == id) == own && !unit.is_empty())
                .flat_map(|(_, shown)| shown.changed(side))
                .collect()
        };
        let with_two_units = &with_unit(true) & &with_unit(false);
        file.entities
            .iter()
            .filter_map(|entity| side.pick(&entity.old_span, &entity.new_span).as_ref())
            .flat_map(|span| {
                let before = text
                    .get(..span.start_byte)
                    .and_then(|text| text.rsplit('\n').next());
                let after = text
                    .get(span.end_byte..)
                    .and_then(|text| text.split('\n').next());
                [(before, span.start_line), (after, span.end_line)]
            })
            .filter(|(code, _)| code.is_some_and(|code| code.chars().any(char::is_alphanumeric)))
            .map(|(_, line)| line)
            .filter(|line| {
                rows.iter()
                    .any(|((other, _), shown)| other != id && shown.changed(side).contains(line))
            })
            .chain(with_two_units)
            .collect()
    })
}

/// Whether `line` can be the shared line `text` with the changes of only some
/// of its entities: it has the words that `text` and its other side, one of
/// `others`, have in common, and none that neither has.
fn is_mix(line: &str, text: &str, others: &[String]) -> bool {
    let words = |text| pairing::words(text).collect::<BTreeSet<&str>>();
    let (line, text) = (words(line), words(text));
    others.iter().any(|other| {
        let other = words(other);
        (&text & &other).is_subset(&line) && line.is_subset(&(&text | &other))
    })
}

/// The rows poorgit shows for a selection change the same lines as the patch
/// `semdiff patch` gives for it: staging them stages nothing else.
/// `along`: rows of the entities staged along, which may explain a change
/// but need not be changed. The patch has a mix of the two sides of a
/// `shared` line (`is_mix`).
#[allow(clippy::too_many_arguments)]
fn check_shown<'a>(
    joints: Joints,
    old: &str,
    new: &str,
    shown: impl Iterator<Item = &'a Shown>,
    along: impl Iterator<Item = &'a Shown>,
    shared: &Sides<BTreeSet<usize>>,
    patch: &str,
    subset: bool,
) -> Result<()> {
    let (old_lines, new_lines): (Vec<&str>, Vec<&str>) =
        (old.lines().collect(), new.lines().collect());
    let mut shown_lines = Sides::<BTreeSet<usize>>::default();
    let (mut along_old, mut along_new) = (BTreeSet::new(), BTreeSet::new());
    let mut unidentified = Vec::new();
    let (mut context_old, mut context_new): (BTreeSet<usize>, BTreeSet<usize>) =
        (BTreeSet::new(), BTreeSet::new());
    let mut heading = Sides::<BTreeSet<usize>>::default();
    for rows in shown {
        heading.old.extend(&rows.heading_old);
        heading.new.extend(&rows.heading_new);
        shown_lines.old.extend(&rows.old);
        shown_lines.new.extend(&rows.new);
        unidentified.extend(&rows.unidentified);
        context_old.extend(&rows.context_old);
        context_new.extend(&rows.context_new);
    }
    let lines = Sides {
        old: old_lines.clone(),
        new: new_lines.clone(),
    };
    add_heading(&mut shown_lines, &heading, &lines);
    let Sides {
        old: shown_old,
        new: shown_new,
    } = shown_lines;
    for rows in along {
        along_old.extend(rows.changed(Side::Old));
        along_new.extend(rows.changed(Side::New));
    }
    let moved_along = !along_old.is_empty() || !along_new.is_empty();
    let texts = |lines: &[&str], numbers: &BTreeSet<usize>| -> Vec<String> {
        numbers
            .iter()
            .filter_map(|line| {
                lines
                    .get(line.checked_sub(1)?)
                    .map(|text| (*text).to_owned())
            })
            .collect()
    };
    // Context rows may explain a change but need not be changed; they still
    // pair up with the other rows' lines like any shown line.
    let context_only: Vec<String> = texts(&old_lines, &(&context_old - &shown_old))
        .into_iter()
        .chain(texts(&new_lines, &(&context_new - &shown_new)))
        .collect();
    let shown = comparable(
        texts(&old_lines, &(&shown_old | &context_old)),
        texts(&new_lines, &(&shown_new | &context_new)),
        joints,
    );
    let without_joints = |lines: Vec<String>| -> Vec<String> {
        lines
            .into_iter()
            .map(|text| match joints {
                Some(without) => without(&text).to_owned(),
                None => text,
            })
            .collect()
    };
    let along = (
        without_joints(texts(&old_lines, &along_old)),
        without_joints(texts(&new_lines, &along_new)),
    );
    let shared = Sides {
        old: without_joints(texts(&old_lines, &(&shown_old & &shared.old))),
        new: without_joints(texts(&new_lines, &(&shown_new & &shared.new))),
    };
    let (mut removed, mut added) = (Vec::new(), Vec::new());
    for line in patch.lines().skip_while(|line| !line.starts_with("@@")) {
        if let Some(line) = line.strip_prefix('-') {
            removed.push(line.to_owned());
        } else if let Some(line) = line.strip_prefix('+') {
            added.push(line.to_owned());
        }
    }
    let patched = Sides {
        old: without_joints(removed.clone()),
        new: without_joints(added.clone()),
    };
    let changed = comparable(removed, added, joints);
    // A deleted or added entity's one-row summary (`first line … N lines`)
    // stands for all of its lines.
    let summary = unidentified.iter().any(|row| {
        row.rsplit_once(" … ")
            .is_some_and(|(_, count)| count.trim_end().ends_with(" lines"))
    });
    // A move takes its new indentation with it: the lines it places are its
    // old lines indented for their new place.
    let shows = |shown: &[String], text: &String| {
        shown.contains(text)
            || along.0.contains(text)
            || along.1.contains(text)
            || (subset || moved_along)
                && shown_old
                    .iter()
                    .chain(&along_old)
                    .filter_map(|line| old_lines.get(line.checked_sub(1)?))
                    .any(|line| line.trim_start() == text.trim_start())
    };
    // A line that this entity's rows take out of one place and the rows of an
    // entity staged along put in another stays in the patch's text.
    let put_back = |side: Side, text: &String| side.pick(&along.1, &along.0).contains(text);
    let unexplained = |side: Side, shown: &[String], changed: &[String]| {
        let (shared, others) = (shared.get(side), shared.get(side.other()));
        let patched = patched.get(side);
        changed.iter().any(|text| {
            !summary
                && !shows(shown, text)
                && !shared.iter().any(|line| is_mix(text, line, others))
                && !unidentified.iter().any(|row| row.contains(text.trim()))
        }) || (!subset
            && shown.iter().any(|text| {
                let mixed =
                    shared.contains(text) && patched.iter().any(|line| is_mix(line, text, others));
                !changed.contains(text)
                    && !context_only.contains(text)
                    && !mixed
                    && !put_back(side, text)
            }))
    };
    ensure!(
        !unexplained(Side::Old, &shown.0, &changed.0)
            && !unexplained(Side::New, &shown.1, &changed.1),
        "rows show -{:?} +{:?} but the patch changes -{:?} +{:?}",
        shown.0,
        shown.1,
        changed.0,
        changed.1
    );
    Ok(())
}

/// Staging the `count` entities one at a time, in an order chosen by chance,
/// ends at `new`.
fn stage_in_order(path: &str, old: &str, new: &str, count: usize, order: &[Index]) -> Result<()> {
    let mut index = old.to_owned();
    let mut syntax_warning = false;
    let mut log = String::new();
    // Each entity is staged once, a few twice (one an earlier stage split
    // off); staging more often than that is a loop.
    let rounds = 2 * count + 10;
    for round in 0..rounds {
        let file = file_change(path, &index, new);
        if file.parse_errors() && syntax_warning {
            return Ok(());
        }
        if file.entities.is_empty() {
            ensure!(
                index == new,
                "no entity is left to stage, but the index is not the worktree{log}\nindex:\n{index}"
            );
            return Ok(());
        }
        let entity = order
            .get(round)
            .and_then(|choice| file.entities.get(choice.index(file.entities.len())))
            .or(file.entities.first())
            .context("no entity")?;
        let staged = stage(&file, &entity.id, &[], Stage)
            .with_context(|| format!("staging {} after{log}", entity.id))?;
        write!(log, "\n--- staged {}\n{}", entity.id, staged.patch)?;
        syntax_warning |= staged.syntax_warning;
        index = staged.text;
    }
    bail!("staging entity by entity does not converge{log}")
}

/// Staging two entities gives the same index in either order.
fn stage_pair_both_ways(
    file: &FileChange,
    new: &str,
    staging: &StagingFile,
    (first, second): (Index, Index),
) -> Result<()> {
    let count = staging.entities.len();
    if count < 2 {
        return Ok(());
    }
    let first = first.index(count);
    let second = (first + 1 + second.index(count - 1)) % count;
    let (Some(a), Some(b)) = (staging.entities.get(first), staging.entities.get(second)) else {
        return Ok(());
    };
    let both = |one: &str, other: &str| -> Result<Option<String>> {
        let staged = stage(file, one, &[], Stage)?;
        let rest = file_change(&file.path, &staged.text, new);
        if rest.parse_errors() && staged.syntax_warning {
            return Ok(None);
        }
        if !rest.entities.iter().any(|entity| entity.id == other) {
            // Staging `one` took `other` along (or changed its id).
            return Ok(None);
        }
        Ok(Some(stage(&rest, other, &[], Stage)?.text))
    };
    if let (Some(forward), Some(backward)) = (both(&a.id, &b.id)?, both(&b.id, &a.id)?) {
        ensure!(
            forward == backward,
            "{} then {} gives\n{forward}\nbut the other order gives\n{backward}",
            a.id,
            b.id
        );
    }
    Ok(())
}

fn is_typescript(path: &str) -> bool {
    path.ends_with(".ts") || path.ends_with(".tsx")
}

fn is_config(path: &str) -> bool {
    path.ends_with(".yml") || path.ends_with(".toml")
}

/// What tells failures apart: the scope and the signature.
type FailureKind = (String, String);

fn failure_kind(scope: &str, error: &anyhow::Error) -> FailureKind {
    (scope.to_owned(), signature("staging", error))
}

/// Every failure of a pair, not only the first. Some orders of staging don't
/// show a failure, so it tries several.
fn failure_kinds(path: &str, old: &str, new: &str) -> Result<BTreeSet<FailureKind>> {
    let mut kinds = BTreeSet::new();
    with_fixed_sides(path, [old, new], || {
        for choices in fixed_choices().take(16) {
            let choices = choices?;
            without_git(|| {
                check(path, old, new, &choices, &mut |scope, error| {
                    kinds.insert(failure_kind(scope, &error));
                    Ok(())
                })
            })?;
        }
        anyhow::Ok(())
    })?;
    Ok(kinds)
}

struct KnownFailure {
    case: &'static str,
    /// How often a property has met it.
    count: usize,
}

/// The failures of the `open` cases of `replayed!`, in the languages of the
/// texts that a property makes.
///
/// A property goes on past them. It would otherwise stop at, and shrink, the
/// same few bugs in each run, and shrink new ones into them.
struct KnownFailures(RefCell<BTreeMap<FailureKind, KnownFailure>>);

impl KnownFailures {
    fn of_open_cases(is_made: fn(&str) -> bool) -> Result<Self> {
        let mut known = BTreeMap::new();
        for case in replayed::OPEN {
            let (path, old, new) = replayed_pair(case)?;
            if !is_made(&path) {
                continue;
            }
            for kind in failure_kinds(&path, &old, &new)? {
                known.entry(kind).or_insert(KnownFailure { case, count: 0 });
            }
        }
        Ok(Self(RefCell::new(known)))
    }

    /// Counts a known failure; gives back any other.
    fn pass(&self, scope: &str, error: anyhow::Error) -> Result<()> {
        let kind = failure_kind(scope, &error);
        if let Some(known) = self.0.borrow_mut().get_mut(&kind) {
            known.count += 1;
            return Ok(());
        }
        let (scope, signature) = kind;
        // `scripts/fuzz.py` reads the first line.
        Err(error.context(format!("new failure: {scope} {signature}\n")))
    }
}

impl Drop for KnownFailures {
    /// Also for a property that fails. Not with `eprintln!`, whose output the
    /// test harness hides when the property passes.
    fn drop(&mut self) {
        let mut summary = String::new();
        for ((scope, signature), KnownFailure { case, count }) in self.0.get_mut() {
            if *count > 0 {
                summary += &format!("{count:6}  {case}: {scope} {signature}\n");
            }
        }
        if summary.is_empty() {
            return;
        }
        let summary = format!("\nknown failures passed over, by open case:\n{summary}");
        if let Err(error) = std::io::stderr().write_all(summary.as_bytes()) {
            eprintln!("{error}{summary}");
        }
    }
}

#[test]
fn only_a_known_failure_is_passed_over() {
    let error = |message: &str| anyhow::anyhow!(message.to_owned()).context("a.ts::function::a");
    let known = KnownFailures(RefCell::new(BTreeMap::from([(
        failure_kind("function", &error("line 3 is \"a\"")),
        KnownFailure {
            case: "case",
            count: 0,
        },
    )])));

    assert!(known.pass("function", error("line 12 is \"b\"")).is_ok());
    assert!(known.pass("class", error("line 3 is \"a\"")).is_err());
    assert!(known.pass("function", error("line 3 is gone")).is_err());

    let counts: Vec<usize> = known
        .0
        .take()
        .into_values()
        .map(|known| known.count)
        .collect();
    assert_eq!(counts, [1]);
}

fn run(
    known: &KnownFailures,
    path: &str,
    old: &str,
    new: &str,
    choices: &Choices,
) -> Result<(), TestCaseError> {
    prop_assume!(old != new);
    with_fixed_sides(path, [old, new], || {
        applied_by_git(|| {
            check(path, old, new, choices, &mut |scope, error| {
                known.pass(scope, error)
            })
        })
    })
    .map_err(|error| {
        TestCaseError::fail(format!(
            "{error:#}\n=== {path} before\n{old}\n=== after\n{new}\n==="
        ))
    })
}

// ---------------------------------------------------------------------------
// Generated modules.

/// Few names, so that renames pair and statements match between functions;
/// `rename_duplicates` keeps declarations apart.
const NAMES: &[&str] = &["a", "b", "load", "total", "item", "Cart"];

fn name() -> impl Strategy<Value = String> {
    prop::sample::select(NAMES).prop_map(str::to_owned)
}

#[derive(Debug, Clone)]
enum Statement {
    Const(String, Expression),
    Call(String, Expression),
    Return(Expression),
    If(String, Vec<Statement>),
}

#[derive(Debug, Clone)]
enum Expression {
    Number(u8),
    Name(String),
    Sum(String, u8),
    Text(String),
    Arrow(String),
    Object(String, u8),
}

#[derive(Debug, Clone)]
enum Comment {
    Line(String),
    Doc(String),
}

#[derive(Debug, Clone)]
struct Function {
    name: String,
    parameters: Vec<String>,
    body: Vec<Statement>,
}

#[derive(Debug, Clone)]
enum Member {
    Field(String, Expression),
    Method(Function),
}

#[derive(Debug, Clone)]
enum Declaration {
    Import(String),
    Const(String, Expression),
    Type(String),
    Interface(String, Vec<String>),
    Function(Function),
    Class(String, Vec<Commented<Member>>),
    Statement(Statement),
}

#[derive(Debug, Clone)]
struct Commented<T> {
    blank_lines: u8,
    comment: Option<Comment>,
    /// A blank line between the comment and what it is above.
    detached: bool,
    item: T,
}

#[derive(Debug, Clone)]
struct Module {
    items: Vec<Commented<Declaration>>,
    final_newline: bool,
}

fn expression() -> impl Strategy<Value = Expression> {
    prop_oneof![
        any::<u8>().prop_map(|number| Expression::Number(number % 4)),
        name().prop_map(Expression::Name),
        (name(), 1..3u8).prop_map(|(name, number)| Expression::Sum(name, number)),
        name().prop_map(Expression::Text),
        name().prop_map(Expression::Arrow),
        (name(), 0..3u8).prop_map(|(name, number)| Expression::Object(name, number)),
    ]
}

fn statement() -> impl Strategy<Value = Statement> {
    let leaf = prop_oneof![
        (name(), expression()).prop_map(|(name, value)| Statement::Const(name, value)),
        (name(), expression()).prop_map(|(name, value)| Statement::Call(name, value)),
        expression().prop_map(Statement::Return),
    ];
    leaf.prop_recursive(2, 8, 3, |inner| {
        (name(), prop::collection::vec(inner, 0..3))
            .prop_map(|(name, body)| Statement::If(name, body))
    })
}

fn function() -> impl Strategy<Value = Function> {
    (
        name(),
        prop::collection::vec(name(), 0..3),
        prop::collection::vec(statement(), 0..4),
    )
        .prop_map(|(name, parameters, body)| Function {
            name,
            parameters,
            body,
        })
}

fn comment() -> impl Strategy<Value = Option<Comment>> {
    prop::option::weighted(
        0.25,
        prop_oneof![
            name().prop_map(Comment::Line),
            name().prop_map(Comment::Doc),
        ],
    )
}

fn commented<T: std::fmt::Debug + Clone>(
    item: impl Strategy<Value = T>,
) -> impl Strategy<Value = Commented<T>> {
    (0..3u8, comment(), prop::bool::weighted(0.2), item).prop_map(
        |(blank_lines, comment, detached, item)| Commented {
            blank_lines: blank_lines.saturating_sub(1),
            comment,
            detached,
            item,
        },
    )
}

fn member() -> impl Strategy<Value = Member> {
    prop_oneof![
        1 => (name(), expression()).prop_map(|(name, value)| Member::Field(name, value)),
        3 => function().prop_map(Member::Method),
    ]
}

fn declaration() -> impl Strategy<Value = Declaration> {
    prop_oneof![
        1 => name().prop_map(Declaration::Import),
        1 => (name(), expression()).prop_map(|(name, value)| Declaration::Const(name, value)),
        1 => name().prop_map(Declaration::Type),
        1 => (name(), prop::collection::vec(name(), 0..3))
            .prop_map(|(name, fields)| Declaration::Interface(name, fields)),
        3 => function().prop_map(Declaration::Function),
        2 => (name(), prop::collection::vec(commented(member()), 0..4))
            .prop_map(|(name, members)| Declaration::Class(name, members)),
        1 => statement().prop_map(Declaration::Statement),
    ]
}

fn module() -> impl Strategy<Value = Module> {
    (
        prop::collection::vec(commented(declaration()), 0..6),
        prop::bool::weighted(0.9),
    )
        .prop_map(|(items, final_newline)| {
            let mut module = Module {
                items,
                final_newline,
            };
            rename_duplicates(&mut module);
            module
        })
}

struct Printer {
    out: String,
}

impl Printer {
    fn line(&mut self, depth: usize, text: &str) {
        self.out.push_str(&"  ".repeat(depth));
        self.out.push_str(text);
        self.out.push('\n');
    }

    fn commented<T>(
        &mut self,
        depth: usize,
        commented: &Commented<T>,
        print: impl FnOnce(&mut Self, &T),
    ) {
        for _ in 0..commented.blank_lines {
            self.out.push('\n');
        }
        match &commented.comment {
            Some(Comment::Line(text)) => self.line(depth, &format!("// {text}")),
            Some(Comment::Doc(text)) => self.line(depth, &format!("/** {text} */")),
            None => {}
        }
        if commented.comment.is_some() && commented.detached {
            self.out.push('\n');
        }
        print(self, &commented.item);
    }

    fn statements(&mut self, depth: usize, statements: &[Statement]) {
        for statement in statements {
            match statement {
                Statement::Const(name, value) => {
                    self.line(depth, &format!("const {name} = {};", text(value)));
                }
                Statement::Call(name, value) => {
                    self.line(depth, &format!("{name}({});", text(value)));
                }
                Statement::Return(value) => self.line(depth, &format!("return {};", text(value))),
                Statement::If(name, body) => {
                    self.line(depth, &format!("if ({name}) {{"));
                    self.statements(depth + 1, body);
                    self.line(depth, "}");
                }
            }
        }
    }

    fn function(&mut self, depth: usize, prefix: &str, function: &Function) {
        let parameters: Vec<String> = function
            .parameters
            .iter()
            .map(|parameter| format!("{parameter}: number"))
            .collect();
        self.line(
            depth,
            &format!("{prefix}{}({}) {{", function.name, parameters.join(", ")),
        );
        self.statements(depth + 1, &function.body);
        self.line(depth, "}");
    }

    fn declaration(&mut self, declaration: &Declaration) {
        match declaration {
            Declaration::Import(name) => {
                self.line(0, &format!("import {{ {name} }} from \"./{name}\";"));
            }
            Declaration::Const(name, value) => {
                self.line(0, &format!("export const {name} = {};", text(value)));
            }
            Declaration::Type(name) => {
                self.line(0, &format!("type {name} = string | number;"));
            }
            Declaration::Interface(name, fields) => {
                self.line(0, &format!("interface {name} {{"));
                for field in fields {
                    self.line(1, &format!("{field}: number;"));
                }
                self.line(0, "}");
            }
            Declaration::Function(function) => self.function(0, "export function ", function),
            Declaration::Class(name, members) => {
                self.line(0, &format!("export class {name} {{"));
                for member in members {
                    self.commented(1, member, |printer, member| match member {
                        Member::Field(name, value) => {
                            printer.line(1, &format!("{name} = {};", text(value)));
                        }
                        Member::Method(function) => printer.function(1, "", function),
                    });
                }
                self.line(0, "}");
            }
            Declaration::Statement(statement) => {
                self.statements(0, std::slice::from_ref(statement));
            }
        }
    }
}

fn text(expression: &Expression) -> String {
    match expression {
        Expression::Number(number) => number.to_string(),
        Expression::Name(name) => name.clone(),
        Expression::Sum(name, number) => format!("{name} + {number}"),
        Expression::Text(text) => format!("\"{text}\""),
        Expression::Arrow(name) => format!("({name}: number) => {name} * 2"),
        Expression::Object(name, number) => format!("{{ {name}: {number} }}"),
    }
}

fn print(module: &Module) -> String {
    let mut printer = Printer { out: String::new() };
    for item in &module.items {
        printer.commented(0, item, Printer::declaration);
    }
    let mut out = printer.out;
    if !module.final_newline && out.ends_with('\n') {
        out.pop();
    }
    out
}

/// A change to a module; indices pick their target when applied, so they
/// stay valid while shrinking.
#[derive(Debug, Clone)]
enum Edit {
    InsertItem(Index, Commented<Declaration>),
    DeleteItem(Index),
    MoveItem(Index, Index),
    RenameItem(Index, String),
    InsertStatement(Index, Index, Statement),
    DeleteStatement(Index, Index),
    ReplaceStatement(Index, Index, Statement),
    MoveStatement(Index, Index, Index),
    MoveMember(Index, Index, Index),
    ChangeParameters(Index, Vec<String>),
    ChangeComment(Index, Option<Comment>),
    BlankLines(Index, u8),
    Reindent(Index),
    ToggleFinalNewline,
}

fn edit() -> impl Strategy<Value = Edit> {
    let index = any::<Index>;
    prop_oneof![
        1 => (index(), commented(declaration())).prop_map(|(at, item)| Edit::InsertItem(at, item)),
        1 => index().prop_map(Edit::DeleteItem),
        1 => (index(), index()).prop_map(|(from, to)| Edit::MoveItem(from, to)),
        1 => (index(), name()).prop_map(|(at, name)| Edit::RenameItem(at, name)),
        2 => (index(), index(), statement())
            .prop_map(|(body, at, statement)| Edit::InsertStatement(body, at, statement)),
        2 => (index(), index()).prop_map(|(body, at)| Edit::DeleteStatement(body, at)),
        2 => (index(), index(), statement())
            .prop_map(|(body, at, statement)| Edit::ReplaceStatement(body, at, statement)),
        1 => (index(), index(), index())
            .prop_map(|(body, from, to)| Edit::MoveStatement(body, from, to)),
        1 => (index(), index(), index())
            .prop_map(|(from, member, to)| Edit::MoveMember(from, member, to)),
        1 => (index(), prop::collection::vec(name(), 0..3))
            .prop_map(|(at, parameters)| Edit::ChangeParameters(at, parameters)),
        1 => (index(), comment()).prop_map(|(at, comment)| Edit::ChangeComment(at, comment)),
        1 => (index(), 0..3u8).prop_map(|(at, lines)| Edit::BlankLines(at, lines)),
        1 => index().prop_map(Edit::Reindent),
        1 => Just(Edit::ToggleFinalNewline),
    ]
}

fn pick<'a, T>(items: &'a mut [T], index: &Index) -> Option<&'a mut T> {
    if items.is_empty() {
        return None;
    }
    items.get_mut(index.index(items.len()))
}

fn functions(module: &mut Module) -> Vec<&mut Function> {
    let mut found = Vec::new();
    for item in &mut module.items {
        match &mut item.item {
            Declaration::Function(function) => found.push(function),
            Declaration::Class(_, members) => {
                for member in members {
                    if let Member::Method(function) = &mut member.item {
                        found.push(function);
                    }
                }
            }
            _ => {}
        }
    }
    found
}

fn body_count(statements: &[Statement]) -> usize {
    1 + statements
        .iter()
        .map(|statement| match statement {
            Statement::If(_, body) => body_count(body),
            _ => 0,
        })
        .sum::<usize>()
}

/// The `n`th statement list in document order: `statements` itself, then the
/// bodies of its `if`s.
fn nth_body<'a>(
    statements: &'a mut Vec<Statement>,
    n: &mut usize,
) -> Option<&'a mut Vec<Statement>> {
    if *n == 0 {
        return Some(statements);
    }
    *n -= 1;
    for statement in statements.iter_mut() {
        if let Statement::If(_, body) = statement
            && let Some(found) = nth_body(body, n)
        {
            return Some(found);
        }
    }
    None
}

fn statement_list<'a>(module: &'a mut Module, index: &Index) -> Option<&'a mut Vec<Statement>> {
    let mut functions = functions(module);
    let total: usize = functions
        .iter()
        .map(|function| body_count(&function.body))
        .sum();
    if total == 0 {
        return None;
    }
    let mut n = index.index(total);
    for function in functions.drain(..) {
        let count = body_count(&function.body);
        if n < count {
            return nth_body(&mut function.body, &mut n);
        }
        n -= count;
    }
    None
}

fn names_of(item: &mut Declaration) -> Option<&mut String> {
    match item {
        Declaration::Import(name)
        | Declaration::Const(name, _)
        | Declaration::Type(name)
        | Declaration::Interface(name, _)
        | Declaration::Class(name, _) => Some(name),
        Declaration::Function(function) => Some(&mut function.name),
        Declaration::Statement(_) => None,
    }
}

/// Adds the items, and their members, back one at a time, giving any that
/// `has_duplicate_declarations` rejects a numbered name. Merges TypeScript
/// allows, such as two `interface a`, keep their names.
fn rename_duplicates(module: &mut Module) {
    for mut item in std::mem::take(&mut module.items) {
        let (members, fields) = match &mut item.item {
            Declaration::Class(_, members) => (std::mem::take(members), Vec::new()),
            Declaration::Interface(_, fields) => (Vec::new(), std::mem::take(fields)),
            _ => (Vec::new(), Vec::new()),
        };
        module.items.push(item);
        rename_until_valid(module, |module| match &mut module.items.last_mut()?.item {
            Declaration::Statement(Statement::Const(name, _)) => Some(name),
            declaration => names_of(declaration),
        });
        for member in members {
            if let Some(Declaration::Class(_, members)) =
                module.items.last_mut().map(|item| &mut item.item)
            {
                members.push(member);
            }
            rename_until_valid(module, |module| match &mut module.items.last_mut()?.item {
                Declaration::Class(_, members) => match &mut members.last_mut()?.item {
                    Member::Field(name, _) => Some(name),
                    Member::Method(function) => Some(&mut function.name),
                },
                _ => None,
            });
        }
        for field in fields {
            if let Some(Declaration::Interface(_, fields)) =
                module.items.last_mut().map(|item| &mut item.item)
            {
                fields.push(field);
            }
            rename_until_valid(module, |module| match &mut module.items.last_mut()?.item {
                Declaration::Interface(_, fields) => fields.last_mut(),
                _ => None,
            });
        }
    }
}

/// Numbers the name `name` picks out until the module declares nothing
/// twice; a few tries suffice, since only that name can collide.
fn rename_until_valid(module: &mut Module, name: impl Fn(&mut Module) -> Option<&mut String>) {
    let Some(base) = name(module).cloned() else {
        return;
    };
    for number in 2..32 {
        if !has_duplicate_declarations("fuzz.ts", &print(module)) {
            return;
        }
        if let Some(name) = name(module) {
            *name = format!("{base}{number}");
        }
    }
}

fn apply_edit(module: &mut Module, edit: &Edit) {
    let length = module.items.len();
    match edit {
        Edit::InsertItem(at, item) => {
            module.items.insert(at.index(length + 1), item.clone());
        }
        Edit::DeleteItem(at) if length > 0 => {
            module.items.remove(at.index(length));
        }
        Edit::MoveItem(from, to) if length > 0 => {
            let item = module.items.remove(from.index(length));
            module.items.insert(to.index(length), item);
        }
        Edit::RenameItem(at, name) => {
            if let Some(item) = pick(&mut module.items, at)
                && let Some(old) = names_of(&mut item.item)
            {
                *old = name.clone();
            }
        }
        Edit::InsertStatement(body, at, statement) => {
            if let Some(body) = statement_list(module, body) {
                let at = at.index(body.len() + 1);
                body.insert(at, statement.clone());
            }
        }
        Edit::DeleteStatement(body, at) => {
            if let Some(body) = statement_list(module, body)
                && !body.is_empty()
            {
                let at = at.index(body.len());
                body.remove(at);
            }
        }
        Edit::ReplaceStatement(body, at, statement) => {
            if let Some(body) = statement_list(module, body)
                && let Some(old) = pick(body, at)
            {
                *old = statement.clone();
            }
        }
        Edit::MoveStatement(body, from, to) => {
            if let Some(body) = statement_list(module, body)
                && !body.is_empty()
            {
                let length = body.len();
                let statement = body.remove(from.index(length));
                body.insert(to.index(length), statement);
            }
        }
        Edit::MoveMember(from, member, to) => {
            let classes: Vec<usize> = (0..length)
                .filter(|&index| {
                    matches!(
                        module.items.get(index).map(|item| &item.item),
                        Some(Declaration::Class(..))
                    )
                })
                .collect();
            if classes.is_empty() {
                return;
            }
            let (from, to) = (
                classes.get(from.index(classes.len())).copied(),
                classes.get(to.index(classes.len())).copied(),
            );
            let taken = match from.and_then(|from| module.items.get_mut(from)) {
                Some(Commented {
                    item: Declaration::Class(_, members),
                    ..
                }) if !members.is_empty() => {
                    let at = member.index(members.len());
                    Some(members.remove(at))
                }
                _ => None,
            };
            if let (
                Some(taken),
                Some(Commented {
                    item: Declaration::Class(_, members),
                    ..
                }),
            ) = (taken, to.and_then(|to| module.items.get_mut(to)))
            {
                let at = member.index(members.len() + 1);
                members.insert(at, taken);
            }
        }
        Edit::ChangeParameters(at, parameters) => {
            if let Some(function) = pick(&mut functions(module), at) {
                function.parameters = parameters.clone();
            }
        }
        Edit::ChangeComment(at, comment) => {
            if let Some(item) = pick(&mut module.items, at) {
                item.comment = comment.clone();
            }
        }
        Edit::BlankLines(at, lines) => {
            if let Some(item) = pick(&mut module.items, at) {
                item.blank_lines = *lines;
            }
        }
        Edit::Reindent(at) => {
            if let Some(body) = statement_list(module, at) {
                let wrapped = std::mem::take(body);
                body.push(Statement::If("item".to_owned(), wrapped));
            }
        }
        Edit::ToggleFinalNewline => module.final_newline = !module.final_newline,
        Edit::DeleteItem(_) | Edit::MoveItem(..) => {}
    }
}

fn generated_pair() -> impl Strategy<Value = (String, String)> {
    (module(), prop::collection::vec(edit(), 1..5)).prop_map(|(module, edits)| {
        let mut after = module.clone();
        for edit in &edits {
            let mut edited = after.clone();
            apply_edit(&mut edited, edit);
            // An edit that would declare a name twice is a no-op, like one
            // with nothing to apply to.
            if !has_duplicate_declarations("fuzz.ts", &print(&edited)) {
                after = edited;
            }
        }
        (print(&module), print(&after))
    })
}

// ---------------------------------------------------------------------------
// Generated configuration files.

#[derive(Debug, Clone)]
enum Value {
    Number(u8),
    Names(Vec<String>),
    Mapping(Vec<Field>),
    /// A list of mappings: compact items in YAML, an array of tables in TOML.
    Mappings(Vec<Vec<Field>>),
}

#[derive(Debug, Clone)]
struct Field {
    key: String,
    value: Value,
    has_comment: bool,
    has_blank_line: bool,
}

#[derive(Debug, Clone)]
struct Config {
    fields: Vec<Field>,
    has_trailing_commas: bool,
}

fn field_with(value: impl Strategy<Value = Value>) -> impl Strategy<Value = Field> {
    (
        name(),
        value,
        prop::bool::weighted(0.15),
        prop::bool::weighted(0.15),
    )
        .prop_map(|(key, value, has_comment, has_blank_line)| Field {
            key,
            value,
            has_comment,
            has_blank_line,
        })
}

fn config_field() -> impl Strategy<Value = Field> {
    let plain = prop_oneof![
        3 => (0u8..4).prop_map(Value::Number),
        1 => prop::collection::vec(name(), 1..4).prop_map(Value::Names),
    ];
    let value = plain.prop_recursive(3, 16, 3, |value| {
        let fields = prop::collection::vec(field_with(value), 1..4).boxed();
        prop_oneof![
            fields.clone().prop_map(Value::Mapping),
            prop::collection::vec(fields, 1..3).prop_map(Value::Mappings),
        ]
    });
    field_with(value)
}

fn config() -> impl Strategy<Value = Config> {
    (prop::collection::vec(config_field(), 1..5), any::<bool>()).prop_map(
        |(fields, has_trailing_commas)| Config {
            fields,
            has_trailing_commas,
        },
    )
}

/// The fields with each key once: a repeated one takes a number.
fn with_own_keys(fields: &[Field]) -> Vec<(String, &Field)> {
    let mut seen = BTreeSet::new();
    fields
        .iter()
        .map(|field| {
            let key = std::iter::once(field.key.clone())
                .chain((2..=fields.len()).map(|number| format!("{}{number}", field.key)))
                .find(|key| seen.insert(key.clone()))
                .unwrap_or_default();
            (key, field)
        })
        .collect()
}

impl Config {
    fn yaml(&self) -> String {
        let mut out = String::new();
        yaml_fields(&mut out, 0, &self.fields, false);
        out
    }

    fn toml(&self) -> String {
        let mut out = String::new();
        self.toml_fields(&mut out, "", &self.fields);
        out
    }

    /// The fields of the table `path`, those that are tables of their own
    /// after the others.
    fn toml_fields(&self, out: &mut String, path: &str, fields: &[Field]) {
        let (tables, plain): (Vec<_>, Vec<_>) = with_own_keys(fields)
            .into_iter()
            .partition(|(_, field)| matches!(field.value, Value::Mapping(_) | Value::Mappings(_)));
        for (key, field) in plain.into_iter().chain(tables) {
            let path = if path.is_empty() {
                key.clone()
            } else {
                format!("{path}.{key}")
            };
            lead(out, "", field);
            match &field.value {
                Value::Number(number) => out.push_str(&format!("{key} = {number}\n")),
                Value::Names(names) => {
                    out.push_str(&format!("{key} = [\n"));
                    for (index, name) in names.iter().enumerate() {
                        let is_last = index + 1 == names.len();
                        let comma = if is_last && !self.has_trailing_commas {
                            ""
                        } else {
                            ","
                        };
                        out.push_str(&format!("  \"{name}\"{comma}\n"));
                    }
                    out.push_str("]\n");
                }
                Value::Mapping(fields) => {
                    out.push_str(&format!("[{path}]\n"));
                    self.toml_fields(out, &path, fields);
                }
                Value::Mappings(items) => {
                    for fields in items {
                        out.push_str(&format!("[[{path}]]\n"));
                        self.toml_fields(out, &path, fields);
                    }
                }
            }
        }
    }
}

/// The blank line and the comment above a field.
fn lead(out: &mut String, indentation: &str, field: &Field) {
    if field.has_blank_line && !out.is_empty() {
        out.push('\n');
    }
    if field.has_comment {
        out.push_str(&format!("{indentation}# {}\n", field.key));
    }
}

/// `is_item`: the first field goes on the line of the item's `- `.
fn yaml_fields(out: &mut String, depth: usize, fields: &[Field], is_item: bool) {
    let indentation = "  ".repeat(depth);
    for (index, (key, field)) in with_own_keys(fields).into_iter().enumerate() {
        if !is_item || index > 0 {
            lead(out, &indentation, field);
            out.push_str(&indentation);
        }
        match &field.value {
            Value::Number(number) => out.push_str(&format!("{key}: {number}\n")),
            Value::Names(names) if names.is_empty() => out.push_str(&format!("{key}: []\n")),
            Value::Names(names) => {
                out.push_str(&format!("{key}:\n"));
                for name in names {
                    out.push_str(&format!("{indentation}  - {name}\n"));
                }
            }
            Value::Mapping(fields) if fields.is_empty() => {
                out.push_str(&format!("{key}: {{}}\n"));
            }
            Value::Mapping(fields) => {
                out.push_str(&format!("{key}:\n"));
                yaml_fields(out, depth + 1, fields, false);
            }
            Value::Mappings(items) => {
                out.push_str(&format!("{key}:\n"));
                for fields in items {
                    if fields.is_empty() {
                        out.push_str(&format!("{indentation}  - {{}}\n"));
                    } else {
                        out.push_str(&format!("{indentation}  - "));
                        yaml_fields(out, depth + 2, fields, true);
                    }
                }
            }
        }
    }
}

/// `at` chooses among the mappings, or the lists of names, of the whole file.
#[derive(Debug, Clone)]
enum ConfigEdit {
    Insert(Index, Index, Field),
    Delete(Index, Index),
    Replace(Index, Index, Field),
    Swap(Index, Index, Index),
    InsertName(Index, Index, String),
    DeleteName(Index, Index),
    ToggleTrailingCommas,
}

fn config_edit() -> impl Strategy<Value = ConfigEdit> {
    let index = any::<Index>;
    prop_oneof![
        4 => (index(), index(), config_field()).prop_map(|(at, place, field)| ConfigEdit::Insert(at, place, field)),
        3 => (index(), index()).prop_map(|(at, place)| ConfigEdit::Delete(at, place)),
        2 => (index(), index(), config_field()).prop_map(|(at, place, field)| ConfigEdit::Replace(at, place, field)),
        1 => (index(), index(), index()).prop_map(|(at, one, other)| ConfigEdit::Swap(at, one, other)),
        3 => (index(), index(), name()).prop_map(|(at, place, name)| ConfigEdit::InsertName(at, place, name)),
        2 => (index(), index()).prop_map(|(at, place)| ConfigEdit::DeleteName(at, place)),
        1 => Just(ConfigEdit::ToggleTrailingCommas),
    ]
}

/// Calls `visit` with each mapping from the top down, until it is done.
fn visit_mappings(fields: &mut Vec<Field>, visit: &mut impl FnMut(&mut Vec<Field>)) {
    visit(fields);
    for field in fields {
        match &mut field.value {
            Value::Mapping(fields) => visit_mappings(fields, visit),
            Value::Mappings(items) => {
                for fields in items {
                    visit_mappings(fields, visit);
                }
            }
            Value::Number(_) | Value::Names(_) => {}
        }
    }
}

fn edit_mapping(config: &mut Config, at: &Index, edit: impl FnOnce(&mut Vec<Field>)) {
    let mut count = 0;
    visit_mappings(&mut config.fields, &mut |_| count += 1);
    let (chosen, mut position, mut edit) = (at.index(count), 0, Some(edit));
    visit_mappings(&mut config.fields, &mut |fields| {
        if position == chosen
            && let Some(edit) = edit.take()
        {
            edit(fields);
        }
        position += 1;
    });
}

fn edit_names(config: &mut Config, at: &Index, edit: impl FnOnce(&mut Vec<String>)) {
    let mut lists = Vec::new();
    visit_mappings(&mut config.fields, &mut |fields| {
        for field in fields {
            if let Value::Names(names) = &mut field.value {
                lists.push(std::mem::take(names));
            }
        }
    });
    if let Some(names) = pick(&mut lists, at) {
        edit(names);
    }
    let mut lists = lists.into_iter();
    visit_mappings(&mut config.fields, &mut |fields| {
        for field in fields {
            if let Value::Names(names) = &mut field.value {
                *names = lists.next().unwrap_or_default();
            }
        }
    });
}

fn apply_config_edit(config: &mut Config, edit: &ConfigEdit) {
    fn remove<T>(items: &mut Vec<T>, place: &Index) {
        if !items.is_empty() {
            items.remove(place.index(items.len()));
        }
    }
    match edit {
        ConfigEdit::Insert(at, place, field) => edit_mapping(config, at, |fields| {
            fields.insert(place.index(fields.len() + 1), field.clone());
        }),
        ConfigEdit::Delete(at, place) => {
            edit_mapping(config, at, |fields| remove(fields, place));
        }
        ConfigEdit::Replace(at, place, field) => edit_mapping(config, at, |fields| {
            if let Some(replaced) = pick(fields, place) {
                replaced.value = field.value.clone();
            }
        }),
        ConfigEdit::Swap(at, one, other) => edit_mapping(config, at, |fields| {
            let count = fields.len();
            if count > 0 {
                fields.swap(one.index(count), other.index(count));
            }
        }),
        ConfigEdit::InsertName(at, place, name) => edit_names(config, at, |names| {
            names.insert(place.index(names.len() + 1), name.clone());
        }),
        ConfigEdit::DeleteName(at, place) => {
            edit_names(config, at, |names| remove(names, place));
        }
        ConfigEdit::ToggleTrailingCommas => {
            config.has_trailing_commas = !config.has_trailing_commas;
        }
    }
}

/// The file name, and its text on both sides.
fn config_pair() -> impl Strategy<Value = (&'static str, String, String)> {
    (
        any::<bool>(),
        config(),
        prop::collection::vec(config_edit(), 1..4),
    )
        .prop_map(|(is_yaml, config, edits)| {
            let mut edited = config.clone();
            for edit in &edits {
                apply_config_edit(&mut edited, edit);
            }
            if is_yaml {
                ("fuzz.yml", config.yaml(), edited.yaml())
            } else {
                ("fuzz.toml", config.toml(), edited.toml())
            }
        })
}

// ---------------------------------------------------------------------------
// Mutated seed files.

fn seed_files(root: &Path, found: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if name.starts_with('.') || name == "node_modules" {
            continue;
        }
        if path.is_dir() {
            seed_files(&path, found)?;
        } else if path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| matches!(extension, "ts" | "tsx"))
            && !name.ends_with(".d.ts")
            && fs::metadata(&path)?.len() < 32 * 1024
        {
            found.push(path);
        }
    }
    Ok(())
}

/// (file name, text) of every seed that parses and declares no name twice,
/// the fixtures' first.
static SEEDS: LazyLock<Vec<(String, String)>> = LazyLock::new(|| {
    let mut paths = Vec::new();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/m1");
    let mut roots = vec![fixtures];
    if let Ok(corpus) = std::env::var("SEMDIFF_FUZZ_CORPUS") {
        roots.extend(std::env::split_paths(&corpus));
    }
    for root in roots {
        if let Err(error) = seed_files(&root, &mut paths) {
            eprintln!("skipping seeds under {}: {error:#}", root.display());
        }
    }
    paths
        .into_iter()
        .filter_map(|path| {
            let text = fs::read_to_string(&path).ok()?;
            let name = if path.extension().is_some_and(|extension| extension == "tsx") {
                "fuzz.tsx"
            } else {
                "fuzz.ts"
            };
            (!has_syntax_errors(name, &text) && !has_duplicate_declarations(name, &text))
                .then(|| (name.to_owned(), text))
        })
        .collect()
});

#[derive(Debug, Clone)]
enum Mutation {
    Delete(Index),
    Duplicate(Index),
    Swap(Index, Index),
    Rename(Index),
    BlankLine(Index),
    Reindent(Index),
    Literal(Index, u8),
}

fn mutation() -> impl Strategy<Value = Mutation> {
    let index = any::<Index>;
    prop_oneof![
        2 => index().prop_map(Mutation::Delete),
        1 => index().prop_map(Mutation::Duplicate),
        2 => (index(), index()).prop_map(|(node, other)| Mutation::Swap(node, other)),
        1 => index().prop_map(Mutation::Rename),
        1 => index().prop_map(Mutation::BlankLine),
        1 => index().prop_map(Mutation::Reindent),
        2 => (index(), any::<u8>()).prop_map(|(node, value)| Mutation::Literal(node, value)),
    ]
}

fn parse(name: &str, text: &str) -> Option<tree_sitter::Tree> {
    let language = semdiff_languages::ALL.by_path(name)?;
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(language.grammar()).ok()?;
    parser.parse(text, None)
}

/// What a declaration binds its name to, for telling a TypeScript merge from
/// a duplicate.
#[derive(Debug, Clone, Copy)]
enum Binding {
    Value,
    Type,
    Interface,
    Class,
    Enum,
    Import,
    Member,
    Getter,
    Setter,
}

/// The first child in `name`'s field, as the cursor reports it.
fn field<'t>(node: tree_sitter::Node<'t>, name: &str) -> Option<tree_sitter::Node<'t>> {
    node.children_by_field_name(name, &mut node.walk()).next()
}

/// The names a module item, class member or interface field declares.
/// Overload signatures and ambient declarations bind nothing.
fn bindings(text: &str, node: tree_sitter::Node) -> Vec<(String, Binding)> {
    let name_of = |node: tree_sitter::Node| text.get(node.byte_range()).map(str::to_owned);
    let named = |prefix: &str, binding| {
        field(node, "name")
            .and_then(name_of)
            .map(|name| (format!("{prefix}{name}"), binding))
            .into_iter()
            .collect()
    };
    match node.kind() {
        "export_statement" => {
            field(node, "declaration").map_or_default(|declaration| bindings(text, declaration))
        }
        "function_declaration" | "generator_function_declaration" => named("", Binding::Value),
        "class_declaration" | "abstract_class_declaration" => named("", Binding::Class),
        "interface_declaration" => named("", Binding::Interface),
        "type_alias_declaration" => named("", Binding::Type),
        "enum_declaration" => named("", Binding::Enum),
        "lexical_declaration" | "variable_declaration" | "using_declaration" => node
            .named_children(&mut node.walk())
            .filter_map(|declarator| field(declarator, "name"))
            .filter(|name| name.kind() == "identifier")
            .filter_map(name_of)
            .map(|name| (name, Binding::Value))
            .collect(),
        "import_statement" => {
            let mut names = Vec::new();
            let mut stack = vec![node];
            while let Some(node) = stack.pop() {
                let name = match node.kind() {
                    "import_specifier" => field(node, "alias").or_else(|| field(node, "name")),
                    "identifier"
                        if node.parent().is_some_and(|parent| {
                            matches!(parent.kind(), "import_clause" | "namespace_import")
                        }) =>
                    {
                        Some(node)
                    }
                    _ => {
                        stack.extend(node.named_children(&mut node.walk()));
                        None
                    }
                };
                names.extend(name.and_then(name_of).map(|name| (name, Binding::Import)));
            }
            names
        }
        "property_signature" => named("", Binding::Member),
        "method_definition" | "public_field_definition" => {
            let keywords: Vec<&str> = node
                .children(&mut node.walk())
                .map(|child| child.kind())
                .collect();
            let binding = if keywords.contains(&"get") {
                Binding::Getter
            } else if keywords.contains(&"set") {
                Binding::Setter
            } else {
                Binding::Member
            };
            named(
                if keywords.contains(&"static") {
                    "static "
                } else {
                    ""
                },
                binding,
            )
        }
        _ => Vec::new(),
    }
}

/// Whether a module, class or interface declares one name twice in a way
/// TypeScript rejects (two `class a`, `import { a }` beside `const a`, a
/// field beside a method of its name). Merges such as two `interface a`, a
/// getter beside its setter, or a block's `const` shadowing a module's,
/// pass. Function bodies and parameters are not checked: they declare no
/// entities.
fn has_duplicate_declarations(path: &str, text: &str) -> bool {
    let Some(tree) = parse(path, text) else {
        return false;
    };
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        let children: Vec<_> = node.named_children(&mut node.walk()).collect();
        if matches!(node.kind(), "program" | "class_body" | "interface_body") {
            let declared: Vec<_> = children
                .iter()
                .flat_map(|child| bindings(text, *child))
                .collect();
            use Binding::{Class, Enum, Getter, Interface, Setter, Type, Value};
            if declared.iter().enumerate().any(|(at, (name, binding))| {
                declared.iter().skip(at + 1).any(|(other, other_binding)| {
                    name == other
                        && !matches!(
                            (binding, other_binding),
                            (Interface, Interface | Class)
                                | (Class, Interface)
                                | (Enum, Enum)
                                | (Value, Type | Interface)
                                | (Type | Interface, Value)
                                | (Getter, Setter)
                                | (Setter, Getter)
                        )
                })
            }) {
                return true;
            }
        }
        stack.extend(children);
    }
    false
}

/// Named nodes whose parent is a list of statements or members, and the
/// leaves of `kinds`, in document order.
fn nodes<'t>(
    tree: &'t tree_sitter::Tree,
    kinds: &[&str],
) -> (Vec<tree_sitter::Node<'t>>, Vec<tree_sitter::Node<'t>>) {
    let (mut items, mut leaves) = (Vec::new(), Vec::new());
    let mut cursor = tree.walk();
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        if kinds.contains(&node.kind()) {
            leaves.push(node);
        }
        let children: Vec<_> = node.named_children(&mut cursor).collect();
        if matches!(
            node.kind(),
            "program" | "statement_block" | "class_body" | "interface_body" | "object_type"
        ) {
            items.extend(
                children
                    .iter()
                    .copied()
                    .filter(|child| child.kind() != "comment"),
            );
        }
        stack.extend(children.into_iter().rev());
    }
    items.sort_by_key(tree_sitter::Node::start_byte);
    (items, leaves)
}

fn line_start(text: &str, byte: usize) -> usize {
    text.get(..byte)
        .and_then(|before| before.rfind('\n'))
        .map_or(0, |newline| newline + 1)
}

fn mutate(name: &str, text: &str, mutation: &Mutation) -> Option<String> {
    let tree = parse(name, text)?;
    let (items, leaves) = nodes(
        &tree,
        &["identifier", "property_identifier", "number", "string"],
    );
    let item = |index: &Index| {
        (!items.is_empty())
            .then(|| items.get(index.index(items.len())))
            .flatten()
    };
    let leaf = |index: &Index| {
        (!leaves.is_empty())
            .then(|| leaves.get(index.index(leaves.len())))
            .flatten()
    };
    let mut out = text.to_owned();
    match mutation {
        Mutation::Delete(at) => {
            let node = item(at)?;
            out.replace_range(node.byte_range(), "");
        }
        Mutation::Duplicate(at) => {
            let node = item(at)?;
            let start = line_start(text, node.start_byte());
            let indentation = text.get(start..node.start_byte())?;
            let copy = format!("\n{indentation}{}", text.get(node.byte_range())?);
            out.insert_str(node.end_byte(), &copy);
        }
        Mutation::Swap(at, other) => {
            let node = item(at)?;
            let siblings: Vec<_> = items
                .iter()
                .filter(|sibling| sibling.parent() == node.parent() && sibling.id() != node.id())
                .collect();
            let sibling = siblings.get(other.index(siblings.len().max(1)))?;
            let (first, second) = if node.start_byte() < sibling.start_byte() {
                (node, *sibling)
            } else {
                (*sibling, node)
            };
            let (first_text, second_text) = (
                text.get(first.byte_range())?,
                text.get(second.byte_range())?,
            );
            out.replace_range(second.byte_range(), first_text);
            out.replace_range(first.byte_range(), second_text);
        }
        Mutation::Rename(at) => {
            let target = leaf(at)?;
            let old_name = text.get(target.byte_range())?;
            let mut renamed: Vec<_> = leaves
                .iter()
                .filter(|node| {
                    node.kind() == target.kind() && text.get(node.byte_range()) == Some(old_name)
                })
                .collect();
            renamed.sort_by_key(|node| std::cmp::Reverse(node.start_byte()));
            let new_name = if target.kind() == "string" || target.kind() == "number" {
                return None;
            } else {
                format!("{old_name}2")
            };
            for node in renamed {
                out.replace_range(node.byte_range(), &new_name);
            }
        }
        Mutation::BlankLine(at) => {
            let node = item(at)?;
            out.insert(line_start(text, node.start_byte()), '\n');
        }
        Mutation::Reindent(at) => {
            let node = item(at)?;
            let start = line_start(text, node.start_byte());
            let indented = text.get(start..node.end_byte())?.replace('\n', "\n  ");
            out.replace_range(start..node.end_byte(), &format!("  {indented}"));
        }
        Mutation::Literal(at, value) => {
            let literals: Vec<_> = leaves
                .iter()
                .filter(|node| matches!(node.kind(), "number" | "string"))
                .collect();
            let node = literals.get(at.index(literals.len().max(1)))?;
            let replacement = if node.kind() == "number" {
                value.to_string()
            } else {
                format!("\"{}\"", NAMES.get(usize::from(*value) % NAMES.len())?)
            };
            out.replace_range(node.byte_range(), &replacement);
        }
    }
    Some(out)
}

fn mutated_pair() -> impl Strategy<Value = (String, String, String)> {
    (any::<Index>(), prop::collection::vec(mutation(), 1..4)).prop_filter_map(
        "no seed, a mutant that does not parse, or a duplicate declaration",
        |(seed, mutations)| {
            let (name, old) = SEEDS.get(seed.index(SEEDS.len().max(1)))?;
            let mut new = old.clone();
            for mutation in &mutations {
                new = mutate(name, &new, mutation).unwrap_or(new);
            }
            (!has_syntax_errors(name, &new) && !has_duplicate_declarations(name, &new))
                .then(|| (name.clone(), old.clone(), new))
        },
    )
}

fn property_config() -> ProptestConfig {
    ProptestConfig {
        cases: 64,
        ..ProptestConfig::default()
    }
}

#[test]
#[ignore = "finds staging bugs not fixed yet; run with --ignored"]
fn generated_modules_stage_and_unstage() -> Result<()> {
    let known = KnownFailures::of_open_cases(is_typescript)?;
    proptest!(property_config(), |((old, new) in generated_pair(), choices in choices())| {
        prop_assert!(!has_syntax_errors("fuzz.ts", &old), "generated a syntax error:\n{old}");
        prop_assert!(!has_syntax_errors("fuzz.ts", &new), "generated a syntax error:\n{new}");
        prop_assert!(!has_duplicate_declarations("fuzz.ts", &old), "generated a duplicate:\n{old}");
        prop_assert!(!has_duplicate_declarations("fuzz.ts", &new), "generated a duplicate:\n{new}");
        run(&known, "fuzz.ts", &old, &new, &choices)?;
    });
    Ok(())
}

#[test]
#[ignore = "finds staging bugs not fixed yet; run with --ignored"]
fn mutated_seeds_stage_and_unstage() -> Result<()> {
    let known = KnownFailures::of_open_cases(is_typescript)?;
    proptest!(property_config(), |((path, old, new) in mutated_pair(), choices in choices())| {
        run(&known, &path, &old, &new, &choices)?;
    });
    Ok(())
}

#[test]
#[ignore = "finds staging bugs not fixed yet; run with --ignored"]
fn generated_configs_stage_and_unstage() -> Result<()> {
    let known = KnownFailures::of_open_cases(is_config)?;
    proptest!(property_config(), |((path, old, new) in config_pair(), choices in choices())| {
        prop_assert!(!has_syntax_errors(path, &old), "generated a syntax error:\n{old}");
        prop_assert!(!has_syntax_errors(path, &new), "generated a syntax error:\n{new}");
        run(&known, path, &old, &new, &choices)?;
    });
    Ok(())
}

#[test]
fn duplicate_declarations_are_told_from_merges() {
    let duplicates = [
        "export class a {\n}\nexport class a {\n}\n",
        "export function a() {\n}\nexport class a {\n}\n",
        "import { a } from \"./a\";\nexport const a = 0;\n",
        "import { b as a } from \"./a\";\ntype a = number;\n",
        "interface a {\n  b: number;\n  b: number;\n}\n",
        "var a = 0;\nexport function a() {\n}\n",
        "export class a {\n  a = 0;\n  a = 1;\n}\n",
        "export class a {\n  a() {\n  }\n  a = 0;\n}\n",
    ];
    let merges = [
        "interface a {\n}\ninterface a {\n}\n",
        "interface a {\n}\nexport class a {\n}\n",
        "type a = number;\nexport const a = 0;\n",
        "export enum a {\n}\nexport enum a {\n}\n",
        "export function a(x: number): void;\nexport function a(x: number) {\n}\n",
        "export class a {\n  get a() {\n    return 0;\n  }\n  set a(v) {\n  }\n  static a = 0;\n}\n",
        "export function a() {\n  const b = 0;\n  if (b) {\n    const b = 1;\n  }\n}\n",
        "export const a = 0;\nif (a) {\n  const a = 1;\n}\n",
    ];
    for text in duplicates {
        assert!(has_duplicate_declarations("fuzz.ts", text), "{text}");
    }
    for text in merges {
        assert!(!has_duplicate_declarations("fuzz.ts", text), "{text}");
    }
}

// ---------------------------------------------------------------------------
// Replayed history: every TypeScript file a commit modifies, parent -> commit.

/// Old and new line numbers git's own diff (Myers, indent heuristic) changes:
/// the identities poorgit stages a row by.
fn git_changes(old: &str, new: &str) -> Result<(BTreeSet<usize>, BTreeSet<usize>)> {
    let mut options = git2::DiffOptions::new();
    options.indent_heuristic(true).context_lines(0);
    let patch = git2::Patch::from_buffers(
        old.as_bytes(),
        None,
        new.as_bytes(),
        None,
        Some(&mut options),
    )?;
    let (mut removed, mut added) = (BTreeSet::new(), BTreeSet::new());
    for hunk in 0..patch.num_hunks() {
        for line in 0..patch.num_lines_in_hunk(hunk)? {
            let line = patch.line_in_hunk(hunk, line)?;
            match line.origin() {
                '-' => removed.extend(line.old_lineno().map(|number| number as usize)),
                '+' => added.extend(line.new_lineno().map(|number| number as usize)),
                _ => {}
            }
        }
    }
    Ok((removed, added))
}

fn squash_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The language that takes `path`, by name.
fn language_of(languages: &Languages, path: &str) -> Option<&'static str> {
    diff_contents(languages, None, Some((path.to_owned(), Vec::new()))).language_name()
}

/// A line without the joints that move onto a neighbour's line when an
/// entry of a list comes or goes (see `ListItem` in `side_tree.rs`): the comma
/// after an entry in JSON or a TOML array, and the indentation and `- ` marker of an entry of a
/// compact YAML collection (`- name: a`). semdiff shows no joint as a
/// change, so git's change of that line is no row's. `None` where no
/// joints move.
type Joints = Option<fn(&str) -> &str>;

fn joints(path: &str) -> Joints {
    match language_of(&languages(), path) {
        Some("json" | "toml") => Some(without_trailing_comma),
        Some("yaml") => Some(without_sequence_marker),
        _ => None,
    }
}

fn without_trailing_comma(line: &str) -> &str {
    line.trim_end().trim_end_matches(',')
}

fn without_sequence_marker(line: &str) -> &str {
    line.trim().trim_start_matches("- ").trim_start()
}

/// Every rendered row says which lines it shows: the text of a `c`/`d`/`a`
/// row is that line's, its change records are change lines of git's diff (or
/// lines of a whole-added/deleted entity), and every change line of git's diff
/// is on some row (or a span), but for the lines that no entity stages.
fn check_records<'a>(
    path: &str,
    old: &'a str,
    new: &'a str,
    rendered: &str,
    file: &FileChange,
) -> Result<Vec<String>> {
    let (old_lines, new_lines): (Vec<&str>, Vec<&str>) =
        (old.lines().collect(), new.lines().collect());
    let (removed, added) = git_changes(old, new)?;
    let (mut whole_deleted, mut whole_added) = (BTreeSet::new(), BTreeSet::new());
    for entity in &file.entities {
        match entity.change {
            semdiff_core::ChangeKind::Deleted => {
                if let Some(span) = &entity.old_span {
                    whole_deleted.extend(span.start_line..=span.end_line);
                }
            }
            semdiff_core::ChangeKind::Added => {
                if let Some(span) = &entity.new_span {
                    whole_added.extend(span.start_line..=span.end_line);
                }
            }
            _ => {}
        }
    }
    let whole_ids: BTreeSet<&str> = file
        .entities
        .iter()
        .filter(|entity| {
            matches!(
                entity.change,
                semdiff_core::ChangeKind::Added | semdiff_core::ChangeKind::Deleted
            )
        })
        .map(|entity| entity.id.as_str())
        .collect();
    // A whole entity's block also shows the lines it stages next to it (a
    // stray `/**`), so blank lines beside those are separators too.
    let (mut shown_deleted, mut shown_added) = (BTreeSet::new(), BTreeSet::new());
    let (mut covered_old, mut covered_new) = (BTreeSet::new(), BTreeSet::new());
    let mut problems = Vec::new();
    for row in rendered.lines() {
        let records: Vec<Vec<&str>> = row
            .split("\x1b]1717;1;")
            .skip(1)
            .filter_map(|record| record.split_once('\x07'))
            .map(|(record, _)| record.splitn(4, ';').collect())
            .filter(|record: &Vec<&str>| record.get(3) == Some(&path))
            .collect();
        let text = squash_whitespace(&strip_colors(row.rsplit('\x07').next().unwrap_or_default()));
        let expect = |side: &str, lines: &[&str], number: usize, shown: &str| match lines
            .get(number.wrapping_sub(1))
        {
            None => Some(format!("{side}{number} is past the end: {text}")),
            Some(line) => {
                let line = squash_whitespace(line);
                (!line.is_empty() && !shown.contains(&line))
                    .then(|| format!("{side}{number} is `{line}` but the row shows `{text}`"))
            }
        };
        let has_unit = records
            .iter()
            .any(|record| matches!(record.as_slice(), ["s", unit, _, _] if !unit.is_empty()));
        let whole_row = records.iter().any(|record| {
            matches!(record.as_slice(), ["s", _, id, _] if whole_ids.contains(percent_decode(id).as_str()))
        });
        let staged_by_row = records
            .iter()
            // A `b` record names the other entity that stages a blank line.
            .any(|record| matches!(record.first(), Some(&("a" | "d" | "e" | "b"))));
        if !records.is_empty()
            && !has_unit
            && !whole_row
            && !staged_by_row
            && matches!(text.as_str(), "+" | "-")
        {
            problems.push(format!("a blank `{text}` row that nothing stages"));
        }
        for record in &records {
            match record.as_slice() {
                ["d", _, line, _] => {
                    let number = line.parse().unwrap_or(0);
                    problems.extend(expect("-", &old_lines, number, &text));
                    covered_old.insert(number);
                    if whole_row {
                        shown_deleted.insert(number);
                    }
                    if !removed.contains(&number) && !whole_deleted.contains(&number) && !has_unit {
                        problems.push(format!("-{number} is no deletion of git's diff: {text}"));
                    }
                }
                ["a", line, _, _] => {
                    let number = line.parse().unwrap_or(0);
                    problems.extend(expect("+", &new_lines, number, &text));
                    covered_new.insert(number);
                    if whole_row {
                        shown_added.insert(number);
                    }
                    if !added.contains(&number) && !whole_added.contains(&number) && !has_unit {
                        problems.push(format!("+{number} is no addition of git's diff: {text}"));
                    }
                }
                ["c", line, _, _] => {
                    problems.extend(expect(" ", &new_lines, line.parse().unwrap_or(0), &text));
                }
                ["e", new_range, old_range, _] => {
                    covered_new.extend(range_of(new_range));
                    covered_old.extend(range_of(old_range));
                }
                _ => {}
            }
        }
    }
    whole_deleted.extend(shown_deleted);
    whole_added.extend(shown_added);
    let line = |lines: &[&'a str], number: &usize| lines.get(number.wrapping_sub(1)).copied();
    let blank = |lines: &[&'a str], number: &usize| {
        line(lines, number).is_some_and(|text| text.trim().is_empty())
    };
    let uncovered = |changed: &BTreeSet<usize>,
                     covered: &BTreeSet<usize>,
                     lines: &[&'a str]|
     -> BTreeSet<&'a str> {
        changed
            .difference(covered)
            .filter_map(|number| line(lines, number))
            .map(str::trim_end)
            .collect()
    };
    let (uncovered_old, uncovered_new) = (
        uncovered(&removed, &covered_old, &old_lines),
        uncovered(&added, &covered_new, &new_lines),
    );
    // A line whose only change is a trailing comma git removes on one side
    // and adds on the other.
    let comma_moved = |text: &str, other: &BTreeSet<&str>| {
        joints(path).is_some_and(|without| {
            other.iter().any(|counterpart| {
                *counterpart != text.trim_end() && without(counterpart) == without(text)
            })
        })
    };
    // git can move an entity past the one that semdiff moves, or change the
    // other copy of a repeated line. Staging leaves such a line alone.
    let line_indexes = Sides::of(|side| LineIndex::new(side.pick(old, new)));
    let kept = kept_in_units(file, &old_lines, &new_lines);
    let staged_by_none = |side: Side, number: usize, text: &str| {
        if kept.get(side).contains(&number) {
            return true;
        }
        let start = line_indexes.get(side).start_of(number);
        let at = start + text.len() - text.trim_start().len();
        file.plan()
            .is_ok_and(|plan| plan.owner_at(side, at).is_none())
    };
    let explained = |side: Side,
                     number: &usize,
                     other: &BTreeSet<&str>,
                     whole: &BTreeSet<usize>,
                     changed: &BTreeSet<usize>| {
        let lines: &[&'a str] = side.pick(&old_lines, &new_lines);
        line(lines, number).is_some_and(|text| {
            closes_alone(text)
                || staged_by_none(side, *number, text)
                || comma_moved(text, other)
                || whole
                    .difference(changed)
                    .any(|twin| line(lines, twin) == Some(text))
        })
    };
    // Whole-added/deleted entities emit only their own line range, not
    // adjacent blank separator lines.
    let beside_whole = |lines: &[&'a str], number: usize, whole: &BTreeSet<usize>| {
        let mut cursor = number;
        while cursor > 1 && blank(lines, &(cursor - 1)) {
            cursor -= 1;
        }
        if whole.contains(&(cursor.wrapping_sub(1))) {
            return true;
        }
        let mut cursor = number;
        while blank(lines, &(cursor + 1)) {
            cursor += 1;
        }
        whole.contains(&(cursor + 1))
    };
    let (blank_old, code_old): (Vec<usize>, Vec<usize>) = removed
        .difference(&covered_old)
        .filter(|number| !explained(Side::Old, number, &uncovered_new, &whole_deleted, &removed))
        .partition(|number| blank(&old_lines, number));
    let (blank_new, code_new): (Vec<usize>, Vec<usize>) = added
        .difference(&covered_new)
        .filter(|number| !explained(Side::New, number, &uncovered_old, &whole_added, &added))
        .partition(|number| blank(&new_lines, number));
    let blank_old: Vec<usize> = blank_old
        .into_iter()
        .filter(|&number| !beside_whole(&old_lines, number, &whole_deleted))
        .collect();
    let blank_new: Vec<usize> = blank_new
        .into_iter()
        .filter(|&number| !beside_whole(&new_lines, number, &whole_added))
        .collect();
    if !code_old.is_empty() || !code_new.is_empty() {
        problems.push(format!(
            "git's change lines on no row: -{code_old:?} +{code_new:?}"
        ));
    }
    if !blank_old.is_empty() || !blank_new.is_empty() {
        problems.push(format!(
            "git's blank change lines on no row: -{blank_old:?} +{blank_new:?}"
        ));
    }
    Ok(problems)
}

/// The lines that a change unit has on both of its ends, so staging it leaves
/// them alone, though git can match them with a copy elsewhere.
fn kept_in_units(file: &FileChange, old: &[&str], new: &[&str]) -> Sides<BTreeSet<usize>> {
    let mut kept = Sides::of(|_| BTreeSet::new());
    let Ok(plan) = file.plan() else {
        return kept;
    };
    for unit in file
        .entities
        .iter()
        .flat_map(|entity| plan.change_units(&entity.id))
    {
        let (Some(old_lines), Some(new_lines)) = unit.lines() else {
            continue;
        };
        let text = |lines: &[&str], range: &std::ops::RangeInclusive<usize>| -> String {
            range
                .clone()
                .filter_map(|line| lines.get(line.checked_sub(1)?))
                .flat_map(|line| [*line, "\n"])
                .collect()
        };
        let changes = LineChanges::between(&text(old, &old_lines), &text(new, &new_lines));
        for (side, lines) in [(Side::Old, old_lines), (Side::New, new_lines)] {
            kept.get_mut(side).extend(
                (1..)
                    .zip(lines)
                    .filter(|(at, _)| !changes.is_changed(side, *at))
                    .map(|(_, line)| line),
            );
        }
    }
    kept
}

/// The entity and change unit of each `s` record: what a viewer stages from
/// that row.
fn named_by_rows(rendered: &str) -> BTreeSet<(String, Option<usize>)> {
    rendered
        .split("\x1b]1717;1;s;")
        .skip(1)
        .filter_map(|record| {
            let mut fields = record.splitn(3, ';');
            let unit = fields.next()?.parse().ok();
            Some((percent_decode(fields.next()?), unit))
        })
        .collect()
}

/// The checks of one replayed file, by name, each with its own verdict.
fn replay_checks(path: &str, old: &str, new: &str) -> Vec<(&'static str, Result<()>)> {
    with_fixed_sides(path, [old, new], || replay_checks_of(path, old, new))
}

fn replay_checks_of(path: &str, old: &str, new: &str) -> Vec<(&'static str, Result<()>)> {
    let report = report(path, old, new);
    let file = &report.files[0];
    let rendered = render(&report, &plain());
    let colored = render(
        &report,
        &RenderOptions {
            osc1717: true,
            color: true,
            ..RenderOptions::default()
        },
    );
    let mut verdicts: Vec<(&'static str, Result<()>)> =
        match check_records(path, old, new, &colored, file) {
            Ok(problems) => problems
                .into_iter()
                .map(|problem| ("records", Err(anyhow::anyhow!(problem))))
                .collect(),
            Err(error) => vec![("records", Err(error))],
        };
    // Neither has entities to stage.
    if file.minified() || file.parse_errors() {
        return verdicts;
    }
    let staging = (|| {
        if let Some(line) = rendered
            .lines()
            .find(|line| line.contains("no entity records"))
        {
            bail!(
                "rendered without entity records: {}",
                line.rsplit('\x07').next().unwrap_or(line)
            );
        }
        let staging = stageable(file)?;
        for entity in &staging.entities {
            let patch = patch_contents(file, &request(&entity.id, &[], Stage))
                .with_context(|| format!("staging {}", entity.id))?;
            ensure!(
                patch
                    .text
                    .lines()
                    .any(|line| line.starts_with('+') || line.starts_with('-')),
                "{} gives an empty patch",
                entity.id
            );
        }
        for (entity, unit) in named_by_rows(&colored) {
            let units: Vec<usize> = unit.into_iter().collect();
            patch_contents(file, &request(&entity, &units, Stage))
                .with_context(|| format!("staging {entity} {units:?}, which a row names"))?;
        }
        Ok(staging)
    })();
    let staging = match staging {
        Ok(staging) => staging,
        Err(error) => {
            verdicts.push(("refusal", Err(error)));
            return verdicts;
        }
    };
    if old.lines().count() < 1500 {
        let verdict = fixed_choices().take(1).try_for_each(|choices| {
            without_git(|| {
                check_diffed(
                    path,
                    old,
                    new,
                    file,
                    &rendered,
                    &staging,
                    &choices?,
                    &mut |_, error| Err(error),
                )
            })
        });
        verdicts.push(("staging", verdict));
    }
    verdicts
}

/// A failure's message with names, numbers and quoted code taken out, to
/// group failures of one cause.
fn signature(check: &str, error: &anyhow::Error) -> String {
    let root = error.root_cause().to_string();
    let first = root.lines().next().unwrap_or_default();
    let mut signature = String::new();
    let mut quoted = None;
    let mut escaped = false;
    for character in first.chars() {
        if std::mem::take(&mut escaped) {
            continue;
        }
        match (quoted, character) {
            (Some(_), '\\') => escaped = true,
            (None, '`' | '"') => {
                quoted = Some(character);
                signature.push('…');
            }
            (Some(open), _) if open == character => quoted = None,
            (Some(_), _) => {}
            (None, '0'..='9') => {
                if !signature.ends_with('N') {
                    signature.push('N');
                }
            }
            (None, _) => signature.push(character),
        }
    }
    let mut signature = signature.replace("N, ", "");
    while signature.contains("…, …") {
        signature = signature.replace("…, …", "…");
    }
    let signature: String = signature
        .split_whitespace()
        .map(|word| if word.contains("::") { "<id>" } else { word })
        .collect::<Vec<_>>()
        .join(" ");
    format!("{check}: {signature}")
}

struct ReplayCase {
    repo: String,
    languages: Languages,
    language: &'static str,
    commit: String,
    path: String,
    old: String,
    new: String,
}

/// The changed files of the newest `commits` first-parent commits of `root`
/// that a language takes (one of `only`, by name, unless it is empty), at
/// most `limit` of them. A merge is diffed against its first parent, like the
/// pull request it merges.
fn replay_cases(
    root: &Path,
    only: &[&str],
    commits: usize,
    limit: usize,
    cases: &mut Vec<ReplayCase>,
) -> Result<()> {
    let languages = every_language().in_directory(root);
    let repo = Repository::open(root)?;
    let mut walk = repo.revwalk()?;
    walk.push_head()?;
    walk.simplify_first_parent()?;
    let mut seen = BTreeSet::new();
    let name = root
        .file_name()
        .map_or_default(|name| name.to_string_lossy().into_owned());
    let start = cases.len();
    for commit in walk.take(commits) {
        let commit = repo.find_commit(commit?)?;
        if cases.len() - start >= limit {
            break;
        }
        // A root commit, or the last one a shallow clone has.
        if commit.parent_count() == 0 {
            continue;
        }
        let tree = commit.tree()?;
        let parent = commit.parent(0)?.tree()?;
        let diff = repo.diff_tree_to_tree(Some(&parent), Some(&tree), None)?;
        for delta in diff.deltas() {
            if cases.len() - start >= limit {
                break;
            }
            if delta.status() != git2::Delta::Modified {
                continue;
            }
            let Some(path) = delta.new_file().path().and_then(|path| path.to_str()) else {
                continue;
            };
            let (old_id, new_id) = (delta.old_file().id(), delta.new_file().id());
            if path.ends_with(".d.ts") || !seen.insert((old_id, new_id)) {
                continue;
            }
            let Some(language) = language_of(&languages, path)
                .filter(|language| only.is_empty() || only.contains(language))
            else {
                continue;
            };
            let (old_blob, new_blob) = (repo.find_blob(old_id)?, repo.find_blob(new_id)?);
            if old_blob.size() > 256 * 1024 || new_blob.size() > 256 * 1024 {
                continue;
            }
            let (Ok(old), Ok(new)) = (
                std::str::from_utf8(old_blob.content()),
                std::str::from_utf8(new_blob.content()),
            ) else {
                continue;
            };
            cases.push(ReplayCase {
                repo: name.clone(),
                languages: languages.clone(),
                language,
                commit: commit.id().to_string().chars().take(10).collect(),
                path: path.to_owned(),
                old: old.to_owned(),
                new: new.to_owned(),
            });
        }
    }
    Ok(())
}

/// The failures of `case`: the signature and the message of each.
fn replay_verdicts(case: &ReplayCase) -> Verdicts {
    let started = std::time::Instant::now();
    let name = Path::new(&case.path)
        .file_name()
        .map_or_default(|name| name.to_string_lossy().into_owned());
    let verdicts = checked_pair(&case.languages, &name, &case.old, &case.new);
    let elapsed = started.elapsed();
    if elapsed.as_secs() >= 20 {
        eprintln!(
            "slow ({elapsed:?}): {} {} {}",
            case.repo, case.commit, case.path
        );
    }
    verdicts
}

/// The failures of the file `name` from `old` to `new`, a panic among them:
/// the signature and the message of each.
fn checked_pair(languages: &Languages, name: &str, old: &str, new: &str) -> Verdicts {
    std::panic::catch_unwind(AssertUnwindSafe(|| {
        let earlier = LANGUAGES.replace(languages.clone());
        let checks = replay_checks(name, old, new);
        LANGUAGES.set(earlier);
        checks
            .into_iter()
            .filter_map(|(check, verdict)| {
                verdict
                    .err()
                    .map(|error| (signature(check, &error), format!("{error:#}")))
            })
            .collect::<BTreeMap<_, _>>()
            .into_iter()
            .collect::<Vec<_>>()
    }))
    .unwrap_or_else(|panic| {
        let message = panic
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| panic.downcast_ref::<&str>().map(|text| (*text).to_owned()))
            .unwrap_or_default();
        vec![(
            format!("panic: {}", message.lines().next().unwrap_or("")),
            message,
        )]
    })
}

type Verdicts = Vec<(String, String)>;

/// The verdicts of one version of semdiff on the files it has replayed, a line
/// of JSON each, added as each file finishes so that a stopped replay resumes.
struct ReplayCache {
    file: File,
    verdicts: BTreeMap<String, Verdicts>,
}

impl ReplayCache {
    /// Waits for another replay that uses the cache to finish.
    fn open(path: &Path) -> Result<Self> {
        let mut file = File::options()
            .read(true)
            .append(true)
            .create(true)
            .open(path)
            .with_context(|| format!("opening {}", path.display()))?;
        file.lock()?;
        let mut text = String::new();
        file.read_to_string(&mut text)?;
        if !text.is_empty() && !text.ends_with('\n') {
            file.write_all(b"\n")?;
        }
        // A line cut short by a stopped replay does not parse.
        let verdicts = text
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        Ok(Self { file, verdicts })
    }

    fn key(case: &ReplayCase) -> Result<String> {
        let parts = [&case.repo, &case.path, case.language, &case.old, &case.new];
        let oid = git2::Oid::hash_object(git2::ObjectType::Blob, parts.join("\0").as_bytes())?;
        Ok(oid.to_string())
    }

    fn get_or_run(&self, case: &ReplayCase) -> Result<Verdicts> {
        let key = Self::key(case)?;
        if let Some(verdicts) = self.verdicts.get(&key) {
            return Ok(verdicts.clone());
        }
        let verdicts = replay_verdicts(case);
        let line = serde_json::to_string(&(key, &verdicts))? + "\n";
        (&self.file).write_all(line.as_bytes())?;
        Ok(verdicts)
    }
}

/// `SEMDIFF_REPLAY=<repo>:<repo>` replays each repository's first-parent
/// history in every language (`SEMDIFF_REPLAY_COMMITS` commits and at most
/// `SEMDIFF_REPLAY_LIMIT` files per repository, newest first) and
/// writes every failure to `SEMDIFF_REPLAY_OUT` (default `target/replay`):
/// `summary.tsv` and the texts of each case under `cases/`.
/// `SEMDIFF_REPLAY_LANGUAGES=json,yaml` replays only those languages, and
/// `SEMDIFF_REPLAY_JOBS` files at a time (default half the cores, so that the
/// machine stays usable and cool). `SEMDIFF_REPLAY_CACHE=<file>` keeps the
/// verdicts of this build there and reads them back; `scripts/replay` sets it.
#[test]
#[ignore = "needs SEMDIFF_REPLAY; finds staging bugs not fixed yet"]
fn replayed_history_stages_and_renders() -> Result<()> {
    let repos = std::env::var("SEMDIFF_REPLAY").context("set SEMDIFF_REPLAY=<repo>:<repo>")?;
    let number_from_env =
        |variable| -> Option<usize> { std::env::var(variable).ok()?.parse().ok() };
    let commits = number_from_env("SEMDIFF_REPLAY_COMMITS").unwrap_or(usize::MAX);
    let limit = number_from_env("SEMDIFF_REPLAY_LIMIT").unwrap_or(usize::MAX);
    let jobs = number_from_env("SEMDIFF_REPLAY_JOBS")
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(4, usize::from) / 2)
        .max(1);
    let only = std::env::var("SEMDIFF_REPLAY_LANGUAGES").unwrap_or_default();
    let only: Vec<&str> = only
        .split(',')
        .map(str::trim)
        .filter(|language| !language.is_empty())
        .collect();
    let out = std::env::var("SEMDIFF_REPLAY_OUT").map_or_else(
        |_| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/replay"),
        PathBuf::from,
    );
    fs::create_dir_all(out.join("cases"))?;
    let mut cases = Vec::new();
    for root in std::env::split_paths(&repos) {
        if let Err(error) = replay_cases(&root, &only, commits, limit, &mut cases) {
            eprintln!("skipping {}: {error:#}", root.display());
        }
    }
    ensure!(!cases.is_empty(), "no files to replay, languages: {only:?}");
    eprintln!("replaying {} files, {jobs} at a time", cases.len());
    let cache = std::env::var_os("SEMDIFF_REPLAY_CACHE")
        .map(|path| ReplayCache::open(Path::new(&path)))
        .transpose()?;
    if let Some(cache) = &cache {
        eprintln!("{} files are in the cache", cache.verdicts.len());
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results = std::sync::Mutex::new(Vec::new());
    std::panic::set_hook(Box::new(|_| {}));
    std::thread::scope(|scope| {
        for _ in 0..jobs {
            scope.spawn(|| {
                loop {
                    let number = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(case) = cases.get(number) else { break };
                    let verdicts = cache
                        .as_ref()
                        .map_or_else(|| Ok(replay_verdicts(case)), |cache| cache.get_or_run(case));
                    if number.is_multiple_of(200) {
                        eprintln!("{number}/{}", cases.len());
                    }
                    if let Ok(mut results) = results.lock() {
                        results.push((number, verdicts));
                    }
                }
            });
        }
    });
    drop(std::panic::take_hook());
    let mut results = results
        .into_inner()
        .map_err(|_| anyhow::anyhow!("poisoned"))?;
    results.sort_by_key(|(number, _)| *number);
    let mut summary = String::from("repo\tcommit\tlanguage\tpath\tcase\tsignature\n");
    let mut groups: BTreeMap<String, usize> = BTreeMap::new();
    for (number, verdicts) in results {
        let verdicts = verdicts?;
        let Some(case) = cases.get(number) else {
            continue;
        };
        for (signature, message) in verdicts {
            let signature = format!("{} {signature}", case.language);
            *groups.entry(signature.clone()).or_default() += 1;
            let directory = out.join("cases").join(number.to_string());
            fs::create_dir_all(&directory)?;
            let extension = Path::new(&case.path)
                .extension()
                .map_or_default(|extension| extension.to_string_lossy());
            fs::write(directory.join(format!("old.{extension}")), &case.old)?;
            fs::write(directory.join(format!("new.{extension}")), &case.new)?;
            let mut log = fs::read_to_string(directory.join("errors.txt")).unwrap_or_default();
            writeln!(
                log,
                "{} {} {}\n# {signature}\n{message}\n",
                case.repo, case.commit, case.path
            )?;
            fs::write(directory.join("errors.txt"), log)?;
            writeln!(
                summary,
                "{}\t{}\t{}\t{}\t{number}\t{signature}",
                case.repo, case.commit, case.language, case.path
            )?;
        }
    }
    fs::write(out.join("summary.tsv"), summary)?;
    let mut groups: Vec<_> = groups.into_iter().collect();
    groups.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    for (signature, count) in &groups {
        eprintln!("{count:6}  {signature}");
    }
    ensure!(
        groups.is_empty(),
        "{} kinds of failure, see {}",
        groups.len(),
        out.display()
    );
    Ok(())
}

/// The extension, old text and new text of the pair in `directory`
/// (`old.<ext>` and `new.<ext>`).
fn read_pair(directory: &Path) -> Result<(String, String, String)> {
    let mut extensions = Vec::new();
    for entry in fs::read_dir(directory)? {
        let name = entry?.file_name();
        if let Some(extension) = name.to_str().and_then(|name| name.strip_prefix("old.")) {
            extensions.push(extension.to_owned());
        }
    }
    let [extension] = <[String; 1]>::try_from(extensions).map_err(|found| {
        anyhow::anyhow!(
            "expected one old.<ext> in {}, found {found:?}",
            directory.display()
        )
    })?;
    let old = fs::read_to_string(directory.join(format!("old.{extension}")))?;
    let new = fs::read_to_string(directory.join(format!("new.{extension}")))?;
    Ok((extension, old, new))
}

fn replay_fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/replay")
}

/// The path (named after the case), old text and new text of a minimised
/// pair from a replayed history, `tests/fixtures/replay/<case>/` holding
/// `old.<ext>` and `new.<ext>`.
fn replayed_pair(case: &str) -> Result<(String, String, String)> {
    let (extension, old, new) = read_pair(&replay_fixtures().join(case))?;
    Ok((format!("{case}.{extension}"), old, new))
}

/// A replayed pair through the checks of the replay.
fn replayed_case(case: &str) -> Result<()> {
    let (path, old, new) = replayed_pair(case)?;
    let failures: Vec<String> = replay_checks(&path, &old, &new)
        .into_iter()
        .filter_map(|(check, verdict)| verdict.err().map(|error| format!("{check}: {error:#}")))
        .collect();
    ensure!(failures.is_empty(), "{}", failures.join("\n\n"));
    Ok(())
}

/// `replayed_case`, which passes only when the properties have nothing left
/// to pass over for the case either.
fn open_case(case: &str) -> Result<()> {
    replayed_case(case)?;
    let (path, old, new) = replayed_pair(case)?;
    if is_typescript(&path) {
        let kinds = failure_kinds(&path, &old, &new)?;
        ensure!(kinds.is_empty(), "{kinds:#?}");
    }
    Ok(())
}

/// The failures of the pair in `SEMDIFF_CASE`, a directory holding `old.<ext>`
/// and `new.<ext>`, a `signature: ` line each, for `scripts/reduce.py`, after
/// a `parses: ` line that says which sides parse. The file is named
/// `SEMDIFF_CASE_NAME`, as a name can decide its tests.
#[test]
#[ignore = "run by scripts/reduce.py"]
fn case_signatures() -> Result<()> {
    let directory = PathBuf::from(std::env::var("SEMDIFF_CASE").context("SEMDIFF_CASE")?);
    let (extension, old, new) = read_pair(&directory)?;
    let name = std::env::var("SEMDIFF_CASE_NAME").unwrap_or(format!("case.{extension}"));
    println!(
        "parses: old {} new {}",
        !has_syntax_errors(&name, &old),
        !has_syntax_errors(&name, &new)
    );
    for (signature, _) in checked_pair(&every_language(), &name, &old, &new) {
        println!("signature: {signature}");
    }
    Ok(())
}

/// `case_signatures` with the checks of the fuzz properties, for
/// `scripts/fuzz.py`: every failure, as `KnownFailures` tells them apart.
#[test]
#[ignore = "run by scripts/fuzz.py"]
fn case_failures() -> Result<()> {
    let (extension, old, new) = read_pair(Path::new(&std::env::var("SEMDIFF_CASE")?))?;
    let name = format!("case.{extension}");
    let accepted =
        |text: &str| !has_syntax_errors(&name, text) && !has_duplicate_declarations(&name, text);
    println!("parses: old {} new {}", accepted(&old), accepted(&new));
    for (scope, signature) in failure_kinds(&name, &old, &new)? {
        println!("signature: {scope} {signature}");
    }
    Ok(())
}

/// Staging any one entity or change unit of a replayed pair leaves code that
/// parses, not only code a `syntaxError` warning predicted.
fn stages_without_syntax_errors(case: &str) -> Result<()> {
    let (path, old, new) = replayed_pair(case)?;
    let file = file_change(&path, &old, &new);
    for entity in stageable(&file)?.entities {
        let selections =
            std::iter::once(Vec::new()).chain(entity.units.iter().map(|unit| vec![unit.index]));
        for units in selections {
            let staged = stage(&file, &entity.id, &units, Stage)?;
            ensure!(
                !has_syntax_errors(&path, &staged.text),
                "staging {} {units:?} leaves a syntax error\n{}",
                entity.id,
                staged.patch
            );
        }
    }
    Ok(())
}

#[test]
fn a_statement_after_a_tail_expression_stages_with_it() -> Result<()> {
    stages_without_syntax_errors("rust_statement_after_tail_expression")
}

#[test]
fn a_statement_after_a_return_stages_with_it() -> Result<()> {
    stages_without_syntax_errors("lua_statement_after_return")
}

#[test]
fn a_return_moved_past_a_comment_stages_with_the_old_one() -> Result<()> {
    stages_without_syntax_errors("lua_return_moved_past_comment")
}

/// The attributes and comments right above a field are one change unit with
/// it: an attribute staged alone would apply to the next field.
#[test]
fn a_fields_attributes_stage_with_it() -> Result<()> {
    let (path, old, new) = replayed_pair("rust_attributed_field_added")?;
    let staging = stageable(&file_change(&path, &old, &new))?;
    let units: Vec<usize> = staging
        .entities
        .iter()
        .map(|entity| entity.units.len())
        .collect();
    ensure!(units == [1], "units per entity: {units:?}");
    Ok(())
}

#[test]
fn a_key_added_after_the_last_one_stages_with_a_comma() -> Result<()> {
    stages_without_syntax_errors("json_property_replaced_by_new_key")
}

#[test]
fn an_object_that_became_an_array_stages_its_items_with_it() -> Result<()> {
    stages_without_syntax_errors("json_object_became_array")
}

#[test]
fn an_object_below_a_kept_comment_that_became_a_value_stages_as_shown() -> Result<()> {
    replayed_case("json_object_became_value_below_kept_comment")
}

#[test]
fn a_compact_items_last_key_stages_without_its_line_break() -> Result<()> {
    the_only_entity_stages_to_the_new_text("yaml_last_compact_key_deleted")
}

/// A file that had no collection is no collection that changed kind: each
/// key added to it stages on its own.
#[test]
fn keys_added_to_an_empty_file_stage_one_by_one() -> Result<()> {
    let (path, old, new) = replayed_pair("yaml_keys_added_to_empty_file")?;
    let file = file_change(&path, &old, &new);
    let staging = stageable(&file)?;
    let entity = staging
        .entities
        .iter()
        .find(|entity| entity.id.ends_with("::a"))
        .context("entity a")?;
    let staged = stage(&file, &entity.id, &[], Stage)?;
    ensure!(
        staged.text == "# config\na: 1\n",
        "staged {:?}",
        staged.text
    );
    Ok(())
}

/// A comment that was there before is not part of the item added below it,
/// though it would be had both come together.
#[test]
fn an_item_added_below_a_kept_comment_stages_without_it() -> Result<()> {
    let (path, old, new) = replayed_pair("rust_items_below_kept_comment")?;
    let file = file_change(&path, &old, &new);
    let staging = stageable(&file)?;
    let entity = staging
        .entities
        .iter()
        .find(|entity| entity.id.ends_with("::a"))
        .context("entity a")?;
    let staged = stage(&file, &entity.id, &[], Stage)?;
    ensure!(
        staged.text == "// config\nfn a() {}\n",
        "staged {:?}",
        staged.text
    );
    Ok(())
}

/// tree-sitter-yaml puts a comment above an item in the item before.
#[test]
fn a_comment_above_a_nested_item_stages_with_it() -> Result<()> {
    replayed_case("yaml_comment_above_next_item")
}

#[test]
fn an_entry_whose_node_ends_in_a_comment_below_it_stages() -> Result<()> {
    replayed_case("yaml_entry_ending_in_comment_below")
}

/// The item's `- ` and its first key's change share a line: the line's
/// change is the key's.
#[test]
fn an_item_added_where_a_comment_changed_stages_with_its_comment() -> Result<()> {
    replayed_case("yaml_item_added_where_a_comment_changed")
}

#[test]
fn a_comment_added_above_an_item_whose_key_changed_stages_apart() -> Result<()> {
    replayed_case("yaml_comment_added_above_item_with_key_changed")
}

#[test]
fn a_doc_comment_of_a_one_line_function_stages_with_it() -> Result<()> {
    replayed_case("rust_doc_comment_of_one_line_function")
}

#[test]
fn a_mapping_that_became_a_sequence_stages_its_items_with_it() -> Result<()> {
    stages_without_syntax_errors("yaml_mapping_became_sequence")
}

/// Staging the one entity a replayed pair changes reaches its new text
/// exactly: nothing around the entity (a `---`, an anchor, a line ending)
/// goes with it, even when what is left still parses.
fn the_only_entity_stages_to_the_new_text(case: &str) -> Result<()> {
    let (path, old, new) = replayed_pair(case)?;
    let file = file_change(&path, &old, &new);
    let staging = stageable(&file)?;
    let [entity] = staging.entities.as_slice() else {
        bail!("expected one entity, found {}", staging.entities.len());
    };
    let staged = stage(&file, &entity.id, &[], Stage)?;
    ensure!(
        staged.text == new,
        "staging {} gives {:?}\n{}",
        entity.id,
        staged.text,
        staged.patch
    );
    Ok(())
}

#[test]
fn a_first_key_stages_without_the_document_start() -> Result<()> {
    the_only_entity_stages_to_the_new_text("yaml_first_key_deleted_after_document_start")
}

#[test]
fn a_first_nested_key_stages_without_the_anchor_above_it() -> Result<()> {
    the_only_entity_stages_to_the_new_text("yaml_first_nested_key_deleted_below_anchor")
}

#[test]
fn a_first_nested_key_stages_with_its_crlf() -> Result<()> {
    the_only_entity_stages_to_the_new_text("yaml_first_nested_key_deleted_crlf")
}

#[test]
fn a_toml_item_stages_without_breaking_its_array() -> Result<()> {
    for case in [
        "toml_item_added_before_trailing_comma",
        "toml_items_and_trailing_comma_added",
        "toml_last_item_and_trailing_comma_deleted",
        "toml_last_item_deleted_and_trailing_comma_added",
        "toml_last_item_deleted_before_trailing_comma",
        "toml_last_item_replaced_without_trailing_comma",
    ] {
        stages_without_syntax_errors(case).context(case)?;
    }
    Ok(())
}

#[test]
fn a_first_toml_key_stages_without_breaking_its_header() -> Result<()> {
    stages_without_syntax_errors("toml_key_added_first_in_table")?;
    stages_without_syntax_errors("toml_first_key_of_array_table_replaced")
}

/// The number of change units of the entity of a replayed pair whose id
/// ends with `id_end`.
fn unit_count(case: &str, id_end: &str) -> Result<usize> {
    let (path, old, new) = replayed_pair(case)?;
    stageable(&file_change(&path, &old, &new))?
        .entities
        .into_iter()
        .find(|entity| entity.id.ends_with(id_end))
        .map(|entity| entity.units.len())
        .with_context(|| format!("no entity {id_end}"))
}

#[test]
fn a_struct_in_a_type_group_keeps_its_field_units() -> Result<()> {
    assert_eq!(
        unit_count("go_struct_in_type_group_fields_edited", "::type::Cart")?,
        2
    );
    Ok(())
}

#[test]
fn an_exported_object_method_keeps_its_statement_units() -> Result<()> {
    assert_eq!(unit_count("commonjs_methods_edited", "::total")?, 2);
    Ok(())
}

#[test]
fn a_function_in_an_if_is_an_entity_that_stages_with_its_function() -> Result<()> {
    assert_eq!(unit_count("function_in_if_edited", "::setup::helper")?, 0);
    let (path, old, new) = replayed_pair("function_in_if_edited")?;
    let staged = stage(
        &file_change(&path, &old, &new),
        &format!("{path}::function::setup::helper"),
        &[],
        Stage,
    )?;
    assert_eq!(staged.also, [format!("{path}::function::setup")]);
    Ok(())
}

#[test]
fn a_function_moved_between_blocks_makes_them_one_unit() -> Result<()> {
    let (path, old, new) = replayed_pair("function_moved_between_blocks")?;
    let staging = stageable(&file_change(&path, &old, &new))?;
    let setup = staging
        .entities
        .iter()
        .find(|entity| entity.id.ends_with("::function::setup"))
        .context("no setup")?;
    // The old `if` (line 2) held `helper`, the new `while` (line 4) holds it.
    ensure!(
        setup.units.iter().any(|unit| {
            unit.old_lines
                .is_some_and(|range| (range.start_line..=range.end_line).contains(&2))
                && unit
                    .new_lines
                    .is_some_and(|range| (range.start_line..=range.end_line).contains(&4))
        }),
        "{:?}",
        setup.units
    );
    Ok(())
}

#[test]
fn a_swapped_edited_statement_is_a_unit_with_its_counterpart() -> Result<()> {
    let (path, old, new) = replayed_pair("swapped_statements_edited")?;
    let staging = stageable(&file_change(&path, &old, &new))?;
    let start = staging
        .entities
        .iter()
        .find(|entity| entity.id.ends_with("::function::start"))
        .context("no start")?;
    let pairs: Vec<_> = start
        .units
        .iter()
        .map(|unit| {
            (
                unit.old_lines.map(|range| range.start_line),
                unit.new_lines.map(|range| range.start_line),
            )
        })
        .collect();
    // `log(x)` (old line 3) is `log(x, y)` (new line 2); `connect` goes and
    // comes.
    assert_eq!(
        pairs,
        [(Some(2), None), (Some(3), Some(2)), (None, Some(3))]
    );
    Ok(())
}

#[test]
fn one_of_several_declarators_stays_whole() -> Result<()> {
    assert_eq!(unit_count("declarators_edited_together", "::total")?, 0);
    Ok(())
}

/// Levels of nesting that a walk recursing once per level cannot hold in
/// `SMALL_STACK`, in a debug build or an optimised one. Deeper data only
/// makes the tests slower: each entity's id and breadcrumb name every level
/// above it.
const DEEP: usize = 2_000;

const SMALL_STACK: usize = 256 * 1024;

/// `source` with `{nest}` standing for `value` inside `DEEP` levels, each
/// opened by `open` and closed by `close`.
fn deeply_nested(source: &str, open: &str, value: &str, close: &str) -> String {
    let nest = format!("{}{value}{}", open.repeat(DEEP), close.repeat(DEEP));
    source.replace("{nest}", &nest)
}

/// On a thread with a small stack: lists the entities of the change from
/// `old` to `new` and writes them as JSON, renders the change with `rows`,
/// and stages and unstages its one entity.
fn a_deep_change_is_listed_rendered_and_staged(
    path: &str,
    old: &str,
    new: &str,
    rows: &[&str],
) -> Result<()> {
    let check = || -> Result<()> {
        let file = file_change(path, old, new);
        let staging = stageable(&file)?;
        serde_json::to_string(&staging)?;
        let [entity] = staging.entities.as_slice() else {
            bail!("expected one entity, found {}", staging.entities.len());
        };
        let staged = stage(&file, &entity.id, &[], Stage)?;
        ensure!(staged.text == new, "staging gives\n{}", staged.patch);
        let unstaged = stage(&file, &entity.id, &[], Unstage)?;
        ensure!(unstaged.text == old, "unstaging gives\n{}", unstaged.patch);
        let report = Report {
            schema_version: 1,
            files: vec![file],
            unmerged: Vec::new(),
        };
        serde_json::to_string(&report)?;
        let rendered = strip_colors(&render(&report, &RenderOptions::default()));
        for row in rows {
            ensure!(
                rendered.lines().any(|line| line == *row),
                "no `{row}` in\n{rendered}"
            );
        }
        Ok(())
    };
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(SMALL_STACK)
            .spawn_scoped(scope, check)?
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

fn deep_json_arrays() -> String {
    deeply_nested("{\n\"a\": 1,\n\"deep\": {nest}\n}\n", "[\n", "true", "\n]")
}

#[test]
fn an_edit_deep_in_json_arrays_is_listed_rendered_and_staged() -> Result<()> {
    let old = deep_json_arrays();
    let new = old.replacen("true", "false", 1);
    a_deep_change_is_listed_rendered_and_staged("a.json", &old, &new, &["- true", "+ false"])
}

#[test]
fn an_edit_beside_deep_json_arrays_is_listed_rendered_and_staged() -> Result<()> {
    let old = deep_json_arrays();
    let new = old.replacen("\"a\": 1", "\"a\": 2", 1);
    let rows = ["~ \"a\": {+2+}[-1-],"];
    a_deep_change_is_listed_rendered_and_staged("a.json", &old, &new, &rows)
}

#[test]
fn deep_json_arrays_added_are_listed_rendered_and_staged() -> Result<()> {
    let new = deep_json_arrays();
    let old = "{\n\"a\": 1\n}\n";
    a_deep_change_is_listed_rendered_and_staged("a.json", old, &new, &["+ true"])
}

#[test]
fn deep_json_arrays_deleted_are_listed_rendered_and_staged() -> Result<()> {
    let old = deep_json_arrays();
    let new = "{\n\"a\": 1\n}\n";
    a_deep_change_is_listed_rendered_and_staged("a.json", &old, new, &["- true"])
}

#[test]
fn an_edit_deep_in_json_objects_is_listed_rendered_and_staged() -> Result<()> {
    let old = deeply_nested(
        "{\n\"a\": 1,\n\"deep\": {nest}\n}\n",
        "{\n\"k\":\n",
        "true",
        "\n}",
    );
    let new = old.replacen("true", "false", 1);
    a_deep_change_is_listed_rendered_and_staged("a.json", &old, &new, &["- true", "+ false"])
}

fn deep_toml_arrays() -> String {
    deeply_nested("a = 1\ndeep = {nest}\n", "[\n", "true", "\n]")
}

#[test]
fn an_edit_deep_in_toml_arrays_is_listed_rendered_and_staged() -> Result<()> {
    let old = deep_toml_arrays();
    let new = old.replacen("true", "false", 1);
    a_deep_change_is_listed_rendered_and_staged("a.toml", &old, &new, &["- true", "+ false"])
}

#[test]
fn an_edit_beside_deep_toml_arrays_is_listed_rendered_and_staged() -> Result<()> {
    let old = deep_toml_arrays();
    let new = old.replacen("a = 1", "a = 2", 1);
    a_deep_change_is_listed_rendered_and_staged("a.toml", &old, &new, &["~ a = {+2+}[-1-]"])
}

#[test]
fn deep_toml_arrays_added_are_listed_rendered_and_staged() -> Result<()> {
    let new = deep_toml_arrays();
    a_deep_change_is_listed_rendered_and_staged("a.toml", "a = 1\n", &new, &["+ true"])
}

#[test]
fn deep_toml_arrays_deleted_are_listed_rendered_and_staged() -> Result<()> {
    let old = deep_toml_arrays();
    a_deep_change_is_listed_rendered_and_staged("a.toml", &old, "a = 1\n", &["- true"])
}

/// tree-sitter-toml nests a dotted key one node per dot.
#[test]
fn an_edit_to_a_long_dotted_toml_key_is_listed_rendered_and_staged() -> Result<()> {
    let old = deeply_nested("a = 1\n{nest} = true\n", "k.", "k", "");
    let new = old.replacen("true", "false", 1);
    let row = format!("~ {}k = {{+false+}}[-true-]", "k.".repeat(DEEP));
    a_deep_change_is_listed_rendered_and_staged("a.toml", &old, &new, &[&row])
}

/// Prints the failure signatures of the pair in `SEMDIFF_REPLAY_PAIR`
/// (a directory holding `old.<ext>`/`new.<ext>`), for a reducer to test.
#[test]
#[ignore = "needs SEMDIFF_REPLAY_PAIR"]
fn replay_pair() -> Result<()> {
    let (extension, old, new) = read_pair(Path::new(&std::env::var("SEMDIFF_REPLAY_PAIR")?))?;
    for (check, verdict) in replay_checks(&format!("pair.{extension}"), &old, &new) {
        if let Err(error) = verdict {
            println!("SIGNATURE\t{}", signature(check, &error));
            println!("DETAIL\t{}", format!("{error:#}").replace('\n', "⏎"));
        }
    }
    Ok(())
}

/// `fixed:` cases pass; `open:` cases still fail and are ignored, and the
/// properties pass over failures like theirs (`KnownFailures`). Fixing a
/// case moves it from `open` to `fixed`. A case in another language than
/// TypeScript carries its `#[cfg(feature = ...)]`. A comment beside an open
/// case names its issue.
macro_rules! replayed {
    (
        fixed: [$($(#[$fixed_attribute:meta])* $fixed:ident),* $(,)?],
        open: [$($(#[$open_attribute:meta])* $open:ident),* $(,)?] $(,)?
    ) => {
        mod replayed {
            pub const OPEN: &[&str] = &[$(stringify!($open)),*];

            #[test]
            fn every_fixture_is_listed() -> anyhow::Result<()> {
                let mut listed = vec![$(stringify!($fixed),)* $(stringify!($open)),*];
                let mut found = Vec::new();
                for entry in std::fs::read_dir(super::replay_fixtures())? {
                    found.push(entry?.file_name().to_string_lossy().into_owned());
                }
                listed.sort_unstable();
                found.sort();
                anyhow::ensure!(listed == found, "fixtures differ from the list: {found:?}");
                Ok(())
            }

            $(
                $(#[$fixed_attribute])*
                #[test]
                fn $fixed() -> anyhow::Result<()> {
                    super::replayed_case(stringify!($fixed))
                }
            )*
            $(
                $(#[$open_attribute])*
                #[test]
                #[ignore = "not fixed yet"]
                fn $open() -> anyhow::Result<()> {
                    super::open_case(stringify!($open))
                }
            )*
        }
    };
}

replayed!(
    fixed: [
        append_after_last_line_without_newline,
        arrow_moved_out_of_function_and_renamed,
        arrow_param_inlined_interface,
        arrow_param_type_literal,
        arrow_return_type_literal,
        await_it_added,
        blank_line_swaps_with_comment,
        blank_line_after_added_function,
        blank_line_and_line_end_of_method,
        blank_line_after_deleted_function,
        blank_line_whitespace,
        block_removed_around_statements_with_blank_line,
        block_replaced_by_arrow_return,
        body_wrapped_in_if,
        branch_turned_into_else_if_context,
        call_deleted_below_reindented_const,
        class_added_with_moved_method_beside_code,
        class_deleted_and_inner_const_moved,
        class_deleted_and_method_beside_code_moved,
        class_deleted_and_methods_around_code_moved,
        class_deleted_and_methods_swapped,
        class_members_reversed,
        class_moved_and_member_reindented,
        class_moved_below_added_comment,
        class_moved_below_import_and_function,
        class_moved_up_and_import_deleted,
        class_reindented_method_deleted,
        class_renamed_and_new_one_takes_its_name,
        classes_swapped_and_indented_field_added,
        classes_swapped_and_one_body_indented,
        classes_swapped_below_blank_line,
        comment_and_blank_deleted_with_const,
        comment_deleted_above_blank_line_and_function,
        comment_deleted_above_deleted_method,
        comment_edited_above_deleted_function,
        comment_gets_added_neighbour_below,
        commented_class_deleted_above_comment,
        commented_class_moved_above_const,
        commented_class_swapped_with_const,
        commented_const_deleted_above_twin_comment,
        commented_enum_duplicated_and_indented,
        commented_function_deleted_above_comment,
        commented_function_moved_above_type_and_const,
        commented_interface_moved_below_class,
        commented_type_deleted_above_twin_comment,
        comments_apart_deleted_with_function,
        commonjs_arrow_param_type_literal,
        commonjs_export_with_semicolon_added,
        commonjs_methods_edited,
        comment_beside_const_edited,
        commonjs_object_added,
        const_added_to_function_swapped_with_namesake,
        const_deleted_from_function_swapped_with_namesake,
        const_deleted_from_nested_if_and_twin_if_moved,
        const_duplicated_and_condition_edited,
        const_edited_in_if_above_added_blank_line,
        const_indented_and_twin_deleted,
        const_moved_above_function_at_file_end,
        const_moved_above_if_and_its_twin_edited,
        const_moved_below_new_import,
        const_moved_between_added_functions,
        const_moved_from_deleted_ifs_into_next_if,
        const_moved_into_empty_twin_if,
        const_moved_into_if_beside_twin,
        const_reindented_and_twin_added,
        const_replaced_by_twin_below,
        const_swapped_with_call,
        const_swapped_with_if_holding_twin,
        const_swapped_with_if_holding_two_twins,
        const_twin_function_renamed_above,
        const_twins_swapped_with_block,
        consts_moved_above_interface,
        consts_reversed_below_function,
        cpp_comment_after_added_namespace,
        cpp_comment_after_added_struct,
        csharp_comment_after_added_struct,
        csharp_directives_added_around_field,
        csharp_directives_deleted_around_file,
        csharp_directives_deleted_around_method,
        csharp_method_added_above_directive,
        csharp_method_added_with_directives,
        csharp_property_with_value_renamed,
        css_rule_wrapped_in_one_line_media,
        declarators_edited_together,
        declare_function_added,
        declare_global_added,
        declare_global_body_modified,
        declare_module_added,
        declare_module_appended,
        deleted_class_member_moved_and_member_deleted,
        deleted_object_method_moved_into_class,
        deleted_object_method_pairs_added_interface,
        describe_callee_changed_below_deleted_import,
        doc_comment_moved_onto_reindented_enum,
        doc_comment_opener_deleted_after_function,
        doc_comment_opener_deleted_with_functions,
        documented_method_moved_out_of_deleted_class,
        duplicate_line_added,
        edited_const_in_if_swapped_with_twin,
        edited_const_swapped_with_if_twin,
        edited_if_moved_above_if_with_twin_const,
        edited_loop_beside_block_is_no_wrap,
        else_unwrapped_above_blank_line,
        empty_ifs_swapped_beside_twin,
        enum_duplicated_below_edited_import,
        enum_reindented_below_added_twin,
        field_moved_between_classes_around_consts,
        field_object_literal_method,
        field_semicolon_dropped_and_twin_added,
        field_separator_on_own_line,
        final_newline_after_indented_type,
        final_newline_after_kept_statement,
        function_and_interface_swapped_names,
        function_and_statement_added_between_blank_lines,
        function_and_statement_deleted_between_blank_lines,
        function_appended_after_last_line_without_newline,
        function_became_method,
        function_became_method_and_parameter_renamed,
        function_became_method_below_added_one,
        function_became_method_with_wrapped_call,
        function_body_added_beside_swapped_functions,
        function_deleted_below_shifted_one,
        function_in_if_edited,
        function_moved_below_commented_import,
        function_moved_below_last_and_blank_line,
        function_moved_between_blocks,
        function_moved_between_blocks_only,
        function_moved_into_added_class,
        function_reindented_and_const_added_in_if,
        function_renamed_and_inner_const_deleted,
        function_renamed_to_namesake_of_inner_const,
        function_replaced_by_namesake_of_inner_const,
        function_rewritten_under_kept_comment_without_final_newline,
        function_swapped_with_if_holding_namesake,
        functions_reversed_and_one_filled,
        functions_swapped_and_one_filled,
        go_const_with_edited_value_moved_to_function,
        go_edited_const_moved_to_function,
        go_item_added_on_shared_line,
        go_local_var_in_block_added,
        go_one_line_body_expanded,
        go_single_spec_group_grows,
        go_spec_deleted_from_local_group,
        go_struct_in_type_group_fields_edited,
        go_struct_type_group_added,
        go_trailing_comment_own_unit,
        go_trailing_comment_removed,
        go_type_group_unwrapped,
        go_type_group_wrapped,
        go_var_group_added,
        html_columns_swapped,
        if_added_above_its_twin_and_const_deleted,
        if_deleted_above_emptied_if,
        if_deleted_beside_swapped_functions,
        if_duplicated_and_inner_ifs_swapped,
        if_duplicated_empty_and_reindented,
        if_edited_and_reindented,
        if_edited_beside_added_twin,
        if_edited_beside_added_twin_sharing_words,
        if_holding_twin_moved_below_const,
        if_moved_above_function_and_import_deleted,
        if_moved_below_type_and_import,
        if_moved_into_block_below,
        if_moved_into_emptied_class,
        if_moved_into_sibling_if,
        if_moved_to_added_function,
        if_twin_deleted_and_parameter_added,
        if_with_const_moved_below_twin_ifs,
        ifs_swapped_above_twin_in_function,
        import_and_call_swapped_around_const,
        import_and_const_added_around_unterminated_line,
        import_deleted_and_const_moved_below,
        import_joined_onto_one_line,
        import_replaces_function_without_final_newline,
        import_swapped_with_empty_interface,
        inline_if_to_block,
        inline_type_argument_in_function,
        interface_and_import_deleted,
        interface_method_pairs_object_method,
        interface_moved_above_const_and_import,
        interface_moved_below_added_comment,
        interface_moved_below_const_and_blank_line,
        interface_moved_past_twin,
        interface_twin_put_where_other_was,
        interface_twin_renamed_below_other,
        interface_twins_swapped_above_deleted_one,
        interface_twins_swapped_around_function,
        interface_twins_swapped_below_import,
        interfaces_reversed_with_twin,
        js_blank_line_added_above_crlf_one,
        js_comment_swaps_with_statement,
        js_if_moved_up_to_its_twin_else,
        js_module_statement_block_changed,
        js_test_call_added_around_kept_line,
        json_array_emptied_beside_twin,
        json_blank_line_lead_after_added_property,
        json_closer_slid_by_git,
        json_key_inserted_on_shared_line,
        json_object_became_array,
        json_object_became_value_below_kept_comment,
        json_property_added_last,
        json_property_replaced_by_new_key,
        jsx_line_moved_across_units,
        last_call_deleted_from_constructor,
        line_end_and_blank_line_in_moved_class,
        line_end_in_moved_class,
        line_end_of_edited_method,
        line_end_of_edited_method_in_moved_class,
        line_joined_beside_edit,
        lua_function_in_if_added,
        lua_if_edited_beside_added_twin,
        lua_return_moved_past_comment,
        lua_statement_after_return,
        md_blank_line_above_added_section,
        md_blank_line_paired_below_quote,
        md_blank_line_slid_past_item,
        md_front_matter_added_above_edited_intro,
        md_heading_added_above_first,
        md_heading_added_above_paragraph,
        md_headings_of_two_levels_added_above_paragraph,
        md_indented_item_added_below_heading,
        md_item_added_below_blank_line,
        md_list_item_added_before_first,
        md_paragraph_deleted_above_grown_list,
        md_paragraph_replaced_by_heading,
        md_subheading_added_above_deleted_paragraph,
        md_subheading_added_above_divider,
        md_subheading_added_below_two_blank_lines,
        md_subheading_moved_above_paragraph,
        md_subheading_splits_section,
        md_subheadings_added_above_last_paragraph,
        md_subheadings_swapped_above_paragraph,
        md_table_cell_deleted_above_its_twin,
        member_moved_into_one_line_class,
        member_moved_out_of_one_line_class,
        method_became_function,
        method_deleted_above_edited_one,
        method_indented_in_swapped_classes,
        method_moved_out_of_deleted_class,
        method_moved_out_of_emptied_object,
        method_moved_to_class_below,
        method_replaced_by_one_above_sibling,
        methods_moved_to_next_class,
        moved_call_arguments_interleave_units,
        moved_statement_reindented_beside_duplicate,
        multiline_string_edit,
        namespace_added,
        nested_if_deleted_in_renamed_class,
        object_literal_arrow_property,
        object_literal_members_reordered,
        object_literal_method,
        object_literal_without_trailing_comma,
        object_method_deleted_without_trailing_comma,
        object_methods_on_one_line_reflowed,
        object_property_moved_context,
        one_line_class_and_member_edited,
        one_line_class_indented_and_edited,
        one_line_class_moved_and_edited,
        one_line_class_moved_and_indented,
        one_line_class_moved_and_members_edited,
        one_line_class_moved_and_method_renamed,
        one_line_class_reindented_and_method_deleted,
        one_line_function_moved_into_class,
        go_var_deleted_beside_added_function,
        name_added_to_shared_export_line,
        one_line_method_deleted,
        overloads_do_not_converge,
        py_twin_if_moved_out_of_else,
        python_nested_def_wrapped_in_if,
        reexport_added,
        reexport_tail_taken_by_deleted_function,
        reflow_call_arguments,
        reflow_import,
        py_blank_line_added_after_method,
        reflow_row_other_unit,
        reflowed_line_split_across_units,
        reindented_if_unchanged_twin,
        rust_comment_added_above_edited_one_line_function,
        rust_comment_after_added_module,
        rust_attribute_above_doc_comment,
        rust_attributed_field_added,
        rust_brace_moved_off_condition,
        rust_comment_before_added_variant,
        rust_comment_ending_in_wide_character,
        rust_doc_comment_above_inner_attribute,
        rust_doc_comment_of_one_line_function,
        rust_doc_commented_field_added,
        rust_field_added_after_last_without_comma,
        rust_item_in_nested_block_added,
        rust_items_below_kept_comment,
        rust_only_field_deleted,
        rust_statement_after_tail_expression,
        shell_if_edited_beside_added_twin,
        shell_statements_sharing_a_line_added,
        statement_added_between_blank_lines,
        statement_added_right_below_added_function,
        statement_deleted_between_blank_lines,
        statement_deleted_right_below_deleted_function,
        statement_put_above_kept_one,
        statements_unwrapped_from_if_with_comments,
        statements_wrapped_in_if_and_edited,
        statements_wrapped_in_if_and_one_added,
        statements_wrapped_in_if_with_comments,
        swapped_statements_edited,
        template_const_moved_below_function,
        test_call_in_if_added,
        test_deleted_above_broken_statement,
        test_duplicated_above_import,
        test_duplicated_with_blank_lines,
        test_inserted_inside_test,
        test_renamed_and_twin_statement_added,
        test_with_semicolon_added,
        top_level_if_indented,
        top_level_ifs_swapped,
        toml_first_key_of_array_table_replaced,
        toml_item_added_before_trailing_comma,
        toml_items_and_trailing_comma_added,
        toml_key_added_first_in_table,
        toml_last_item_and_trailing_comma_deleted,
        toml_last_item_deleted_and_trailing_comma_added,
        toml_last_item_deleted_before_trailing_comma,
        toml_last_item_replaced_without_trailing_comma,
        toml_trailing_comma_added,
        top_level_test_with_semicolon_added,
        trailing_comment_added_to_statement,
        trailing_comment_own_unit,
        try_line_drawn_in_other_unit,
        ts_line_moved_out_of_block,
        ts_statements_share_a_line,
        twin_function_renamed_beside_import,
        twin_functions_reindented,
        twin_if_added_and_first_filled,
        twin_if_and_parameter_added,
        twin_if_deleted_and_parameter_added,
        type_moved_above_interface_twins,
        type_moved_below_const_and_blank_line,
        type_renamed_and_comment_duplicated,
        type_renamed_to_its_twin,
        unindented_twin_deleted,
        void_test_added,
        yaml_anchor_only_scalar_lines,
        yaml_blank_line_lead_after_added_key,
        yaml_block_scalar_item_deleted,
        yaml_comment_above_next_item,
        yaml_comment_added_above_first_nested_key,
        yaml_comment_added_above_item_with_key_changed,
        yaml_comment_edited_at_top,
        yaml_entry_ending_in_comment_below,
        yaml_first_key_deleted_after_document_start,
        yaml_first_key_of_compact_item_deleted,
        yaml_first_nested_item_deleted,
        yaml_first_nested_key_deleted_below_anchor,
        yaml_first_nested_key_deleted_crlf,
        yaml_item_added_where_a_comment_changed,
        yaml_items_added_last_in_list_of_compact_item,
        yaml_key_added_before_first_top_level_key,
        yaml_key_added_first_in_nested_mapping,
        yaml_keys_added_in_and_below_mapping_of_compact_item,
        yaml_keys_added_last_in_mapping_of_compact_item,
        yaml_keys_added_to_empty_file,
        yaml_keys_deleted_last_in_mapping_of_compact_item_crlf,
        yaml_last_compact_key_deleted,
        yaml_last_key_deleted_below_comment,
        yaml_lines_added_beside_syntax_error,
        yaml_mapping_became_sequence,
        yaml_only_key_of_item_replaced,
        yaml_trailing_spaces_after_key,
    ],
    open: [
        blank_line_added_above_swapped_statements, // #306
        bom_added,
        call_duplicated_above_const,
        call_duplicated_and_reindented, // #1
        class_moved_above_const_and_if_added,
        classes_swapped_and_method_deleted_and_filled,
        const_moved_out_of_if_below_blank_line,
        crlf_became_lf,
        dockerfile_instruction_added_below_comment_of_stage,
        dockerfile_stage_moved_and_line_joined,
        empty_if_added_above_twin_holding_const,
        field_moved_beside_its_twin,
        function_became_class_with_namesake_method, // #249
        function_replaced_by_namesake_const_in_added_class,
        function_replaced_by_one_above_statement,
        if_deleted_below_swapped_statements, // #306
        if_duplicated_above_at_other_depth,
        ifs_swapped_and_const_in_one_edited,
        indented_class_swapped_and_method_deleted, // #247
        interface_moved_above_function_and_documented,
        interface_renamed_and_twin_moved, // #308
        last_statement_beside_closing_brace_deleted,
        make_assignment_twins_in_moved_conditionals, // #305
        make_conditionals_deleted_around_twins, // #207
        method_between_code_on_its_lines_moved, // #254
        method_moved_to_renamed_class,
        methods_sharing_a_line_moved, // #253
        object_tail_row_without_unit,
        statement_added_beside_closing_brace,
        statement_added_beside_variable_on_its_line,
        swift_struct_became_class_with_member_added,
        test_duplicated_with_added_blank, // #309
        toml_array_table_made_table_below_comment,
        toml_empty_table_deleted_above_comment,
        toml_first_key_added_below_comment,
        toml_first_key_replaced_with_array_table,
        toml_header_added_above_first_comment,
        toml_header_added_in_place_of_comment,
        toml_header_deleted_above_comment,
        toml_item_added_to_array_renamed_as_deleted_key,
        toml_key_deleted_from_twin_table,
        toml_keys_deleted_from_twin_tables,
        toml_last_item_of_array_deleted_beside_emptied_twin_table,
        toml_only_key_deleted_from_twin_table,
        toml_repeated_array_item_replaced,
        toml_table_added_below_header_with_comment_moved_up,
        toml_table_made_array_table_below_comment,
        toml_table_moved_below_comment_of_the_next,
        toml_tables_added_below_comment,
        yaml_empty_key_renamed_below_comment,
        yaml_first_key_deleted_above_blank_line,
        yaml_first_key_deleted_and_its_list_moved_to_new_key,
        yaml_first_key_deleted_and_last_made_mapping,
        yaml_first_key_deleted_and_last_renamed_below_comment,
        yaml_first_key_deleted_from_item_with_its_twin,
        yaml_item_paired_past_deleted_sibling,
        yaml_item_with_list_emptied,
        yaml_key_replaced_with_list_above_its_comment,
        yaml_keys_of_compact_item_swapped,
        yaml_keys_of_compact_item_swapped_across_blank_line,
        yaml_list_added_to_first_item_and_name_to_next,
        yaml_list_added_to_first_item_beside_twin_keys,
        yaml_list_in_item_emptied,
        yaml_list_in_item_moved_up_to_new_key,
        yaml_list_of_mappings_moved_up_to_twin_key,
        yaml_mapping_in_item_replaced_with_number,
        yaml_mapping_item_moved_up_over_name_item,
        yaml_mapping_item_replaced_with_name,
        yaml_mapping_moved_up_to_twin_key,
        yaml_name_item_replaced_with_mapping,
        yaml_name_item_wrapped_in_list,
        yaml_nested_list_moved_to_added_key,
        yaml_twin_key_added_below_changed_item,
        yaml_two_keys_moved_up_an_item,
    ],
);

/// `diff_input_reusing` gives what `diff_contents` gives: the report, its
/// rendering, the staging entities and every entity's patch, also when the
/// parsed side is reused.
fn ensure_same_as_full_diff(languages: &Languages, path: &str, old: &str, new: &str) -> Result<()> {
    let side = |text: &str| Some((path.to_owned(), text.as_bytes().to_vec()));
    let Some(parsed) = parse_contents(languages, path, old) else {
        return Ok(());
    };
    let outputs = |file: FileChange| -> Result<String> {
        let staging = staging_contents(&file);
        let mut out = serde_json::to_string(&file)?;
        out += &serde_json::to_string(&staging)?;
        for entity in &staging.entities {
            match patch_contents(&file, &request(&entity.id, &[], Stage)) {
                Ok(patch) => out += &format!("{}{:?}", patch.text, patch.result),
                Err(error) => out += &format!("{error:#}"),
            }
        }
        out += &render(
            &Report {
                schema_version: 1,
                files: vec![file],
                unmerged: Vec::new(),
            },
            &plain(),
        );
        Ok(out)
    };
    let full = outputs(diff_contents(languages, side(old), side(new)))?;
    let new_parsed = parse_contents(languages, path, new);
    let reuses = [
        vec![&parsed],
        new_parsed.iter().collect(),
        new_parsed.iter().chain([&parsed]).collect(),
    ];
    for (round, reused) in reuses.iter().chain(reuses.iter()).enumerate() {
        let input = FileInput::from_contents(languages.clone(), side(old), side(new));
        let against = outputs(diff_input_reusing(input, reused))?;
        ensure!(
            full == against,
            "{path}: diff_input_reusing differs (round {round})\n--- full\n{full}\n--- reusing\n{against}"
        );
    }
    Ok(())
}

#[test]
fn a_parsed_side_diffs_as_a_full_diff_does() -> Result<()> {
    let languages = every_language();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    let mut pairs = Vec::new();
    for suite in ["m1", "m4"] {
        for case in fs::read_dir(fixtures.join(suite))? {
            let case = case?.path();
            let mut befores = Vec::new();
            files_under(&case.join("before"), &mut befores)?;
            for before in befores {
                let relative = before.strip_prefix(case.join("before"))?;
                let Ok(new) = fs::read_to_string(case.join("after").join(relative)) else {
                    continue;
                };
                let Ok(old) = fs::read_to_string(&before) else {
                    continue;
                };
                pairs.push((relative.to_string_lossy().into_owned(), old, new));
            }
        }
    }
    ensure!(pairs.len() > 200, "only {} fixture files", pairs.len());
    semdiff_core::parallel::map_in_parallel(&pairs, |(path, old, new)| -> Result<()> {
        ensure_same_as_full_diff(&languages, path, old, new)?;
        ensure_same_as_full_diff(&languages, path, new, old)?;
        Ok(())
    })
    .into_iter()
    .collect::<Result<Vec<_>>>()?;
    Ok(())
}

/// Every file under `directory`.
fn files_under(directory: &Path, found: &mut Vec<PathBuf>) -> Result<()> {
    let Ok(entries) = fs::read_dir(directory) else {
        return Ok(());
    };
    for entry in entries {
        let path = entry?.path();
        if path.is_dir() {
            files_under(&path, found)?;
        } else {
            found.push(path);
        }
    }
    Ok(())
}
