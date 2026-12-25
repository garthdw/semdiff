use gix::diff::blob::{Algorithm, Diff, InternedInput, diff_with_slider_heuristics};

/// The lines of both sides, and what `git diff` changes by default: the line
/// identities that poorgit's patches use.
pub(crate) fn line_diff<'a>(old: &'a str, new: &'a str) -> (InternedInput<&'a [u8]>, Diff) {
    let lines = InternedInput::new(old.as_bytes(), new.as_bytes());
    let diff = diff_with_slider_heuristics(Algorithm::Myers, &lines);
    (lines, diff)
}
