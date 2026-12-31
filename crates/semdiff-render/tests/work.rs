//! A file of many entities costs work in proportion to its size.
// Only a debug build counts the work.
#![cfg(debug_assertions)]

use semdiff_core::{FileChange, Report, diff_contents};
use semdiff_render::{RenderOptions, render};
use semdiff_staging::work::{Work, steps};
use semdiff_test_support::every_language;

const ENTRIES: usize = 300;

/// A JSON list of `ENTRIES` objects, with `line_break` between lines
/// and `suffix` after each value.
fn list(line_break: &str, suffix: &str) -> String {
    let entries: Vec<String> = (0..ENTRIES)
        .map(|index| format!("    {{ \"id\": \"{index}{suffix}\" }}"))
        .collect();
    let entries = entries.join(&format!(",{line_break}"));
    format!(
        "{{{line_break}  \"data\": [{line_break}{entries}{line_break}  ]{line_break}}}{line_break}"
    )
}

/// The list with its line breaks changed from `\r\n` to `\n`, so that
/// every entry changes.
fn diffed() -> FileChange {
    let side = |line_break| Some(("cities.json".to_owned(), list(line_break, "").into_bytes()));
    diff_contents(&every_language(), side("\r\n"), side("\n"))
}

/// The list with every entry's value changed.
fn edited() -> FileChange {
    let side = |suffix| Some(("cities.json".to_owned(), list("\n", suffix).into_bytes()));
    diff_contents(&every_language(), side("a"), side("b"))
}

/// How many steps of `work` diffing and rendering the list took.
fn rendering(work: Work) -> usize {
    rendering_of(diffed, work)
}

fn rendering_of(diff: fn() -> FileChange, work: Work) -> usize {
    steps(work, || {
        let report = Report {
            schema_version: 1,
            files: vec![diff()],
            unmerged: Vec::new(),
        };
        render(&report, &RenderOptions::default());
    })
}

fn assert_bounded(steps: usize) {
    assert!(steps > 0, "no step was counted");
    assert!(steps <= 20 * ENTRIES, "{steps} steps for {ENTRIES} entries");
}

/// Checking which units change nothing must not compose the whole file
/// once per unit: the list has a unit for the layout in front of every
/// entry.
#[test]
fn checking_units_composes_each_entry_a_bounded_number_of_times() {
    let mut file = None;
    assert_bounded(steps(Work::ComposePart, || file = Some(diffed())));
    if let Some(Err(error)) = file.as_ref().map(FileChange::plan) {
        panic!("no plan: {error}");
    }
}

#[test]
fn finding_the_entity_at_each_line_reads_each_span_a_bounded_number_of_times() {
    let new = list("\n", "");
    let line_starts = (0..new.len()).filter(|&at| at == 0 || new.get(at - 1..at) == Some("\n"));
    assert_bounded(steps(Work::ReadStagedSpan, || {
        let file = diffed();
        let plan = file.plan().expect("a plan");
        for at in line_starts {
            plan.stages_nothing_at(semdiff_staging::Side::New, at);
        }
    }));
}

#[test]
fn pairing_looks_at_each_entry_a_bounded_number_of_times() {
    assert_bounded(rendering(Work::PairCandidate));
}

#[test]
fn finding_items_looks_at_each_entry_a_bounded_number_of_times() {
    assert_bounded(rendering(Work::ItemCandidate));
}

#[test]
fn finding_members_of_whole_changes_looks_at_each_entry_a_bounded_number_of_times() {
    assert_bounded(steps(Work::WholeMember, || drop(edited())));
}

#[test]
fn finding_held_changes_looks_at_each_entry_a_bounded_number_of_times() {
    assert_bounded(rendering(Work::HoldsChanges));
}

#[test]
fn finding_the_changes_around_and_inside_looks_at_each_entry_a_bounded_number_of_times() {
    assert_bounded(rendering_of(edited, Work::ChangedCandidate));
}
