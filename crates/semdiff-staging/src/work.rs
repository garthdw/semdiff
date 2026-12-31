//! Counts of the steps that run once per entity or more, so that tests can
//! tell a file of many entities costs work in proportion to its size without
//! timing it.

use std::cell::Cell;

#[derive(Clone, Copy)]
pub enum Work {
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
    /// Rendering looked at a changed entity for whether it lies within, or
    /// around, another one.
    ChangedCandidate,
}

const KINDS: usize = 7;

thread_local! {
    static DONE: Cell<[usize; KINDS]> = const { Cell::new([0; KINDS]) };
}

/// Records one step of `work` on this thread, in a debug build.
pub fn did(work: Work) {
    if !cfg!(debug_assertions) {
        return;
    }
    let mut done = DONE.get();
    if let Some(count) = done.get_mut(work as usize) {
        *count += 1;
    }
    DONE.set(done);
}

/// How many steps of `work` `run` did.
pub fn steps(work: Work, run: impl FnOnce()) -> usize {
    DONE.set([0; KINDS]);
    run();
    DONE.get()[work as usize]
}
