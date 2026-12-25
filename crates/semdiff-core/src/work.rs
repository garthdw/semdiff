//! Counts of the steps that run once per entity or more, so that tests can
//! tell a file of many entities costs work in proportion to its size without
//! timing it.

use std::cell::Cell;

#[derive(Clone, Copy)]
pub(crate) enum Work {
    /// Building a plan placed a part of a container.
    ComposePart,
    /// An entity's staged span was read.
    ReadStagedSpan,
    /// Pairing looked at an old sibling for a new one.
    PairCandidate,
    /// Finding a container's items looked at a statement for a child, or
    /// at whether a statement overlaps an item.
    ItemCandidate,
    /// Rendering asked whether an entity holds another changed one.
    HoldsChanges,
    /// Building a plan looked at an entity for whether it lies within one
    /// changed whole.
    WholeMember,
}

const KINDS: usize = 6;

thread_local! {
    static DONE: Cell<[usize; KINDS]> = const { Cell::new([0; KINDS]) };
}

/// Records one step of `work` on this thread.
pub(crate) fn did(work: Work) {
    let mut done = DONE.get();
    if let Some(count) = done.get_mut(work as usize) {
        *count += 1;
    }
    DONE.set(done);
}

#[cfg(feature = "lang-json")]
mod tests {
    use super::{DONE, KINDS, Work};
    use crate::languages::every_language;
    use crate::{FileChange, RenderOptions, Report, diff_contents, render};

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

    /// How many steps of `work` `run` did.
    fn steps(work: Work, run: impl FnOnce()) -> usize {
        DONE.set([0; KINDS]);
        run();
        DONE.get()[work as usize]
    }

    /// How many steps of `work` diffing and rendering the list took.
    fn rendering(work: Work) -> usize {
        steps(work, || {
            let report = Report {
                schema_version: 1,
                files: vec![diffed()],
                unmerged: Vec::new(),
            };
            render(&report, &RenderOptions::default());
        })
    }

    fn assert_bounded(steps: usize) {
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
        let file = diffed();
        let plan = file.plan().expect("a plan");
        let new = list("\n", "");
        let line_starts = (0..new.len()).filter(|&at| at == 0 || new.get(at - 1..at) == Some("\n"));
        assert_bounded(steps(Work::ReadStagedSpan, || {
            for at in line_starts {
                plan.stages_nothing_at(crate::model::Side::New, at);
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
}
