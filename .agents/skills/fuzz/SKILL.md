---
name: fuzz
description: Find, record and fix staging and rendering oddities with the fuzz tests. Covers searching for new kinds of failure with scripts/fuzz.py, telling a harness gap from a bug, recording findings as open cases, and closing them after a fix. Use when asked to fuzz, look for more failure cases, or work through the open cases of staging_fuzz.
---

# Fuzzing staging

`docs/contributing/testing.md` ("Run the long-running tests") describes the commands. This is how to work with what they find.

The `open` list of `replayed!` in `crates/semdiff-render/tests/staging_fuzz.rs` is the record of what is known. The fuzz tests pass over failures like those, so each search finds only new kinds.

## Finding more

Repeat these steps as often as asked, or until a round finds nothing new:

1. Run `scripts/fuzz.py find`. It takes about a minute.
2. Read each pair in the output, and decide which side is wrong. Fix the check, in a commit of its own, when the check is: for example, it reports a syntax error that a warning had predicted.
3. Find the issue for each bug: `gh issue list --state open --label bug`. Match on the failure and its cause, not only on the kind of entity. Without a match, ask before opening one.
4. Run `scripts/fuzz.py add <number> <case> --issue <issue>` for each. Name the case after the change it makes, such as `const_swapped_with_call`, and leave `--issue` out when no issue fits.
5. Compare with the round before: fewer new kinds and more runs that pass all their cases mean that the search is running dry.

Several cases can share a cause, such as "unstaging does not converge" for a type, a class and a function. Say so, and fix them together.

## Fixing one

1. Pick a case that the search meets often (the counts at the end of `find`), or the smallest of a group that shares a cause.
2. See it fail: `cargo test --profile profiling -p semdiff-render --test staging_fuzz -- --ignored replayed::<case>`. The fixture is the failing test.
3. Fix the cause.
4. Run all the open cases with `--ignored replayed::`. Move each one that passes now to `fixed`, in order, without its issue comment.
5. Run `scripts/fuzz.py find` again. The kinds that those cases hid are checked once more, so it can find another bug that failed the same way.
6. Run `scripts/replay` and follow the `pr` skill.
