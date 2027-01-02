---
title: Testing
description: Add fixtures, review snapshots, run the long-running tests and try a change by hand.
page_type: guide
weight: 40
---

# Testing

Fix a bug test-first: write a test that fails, then make the smallest change that passes it. For most bugs, the test is a fixture.

## Run the checks

```sh
cargo fmt --check
cargo clippy --workspace --all-targets
cargo test --workspace
```

While you work on one crate, run only its tests:

| Command | Runs |
|---------|------|
| `cargo test -p semdiff-lang-<name>` | The unit tests of one language. |
| `cargo test -p semdiff-staging` | The unit tests of pairing, the token diff and the stage plan. |
| `cargo test -p semdiff-core` | The report, pairing whole files, git, and what extraction finds in every fixture. |
| `cargo test -p semdiff-render` | The snapshots, and staging on every fixture. |
| `cargo test -p semdiff-impact` | The graph of consumers and its caches. |
| `cargo test -p semdiff` | The command line and the config file. |

A change to a language, pairing or staging usually shows in the tests of `semdiff-render` too.

## Add a fixture

A fixture is a pair of folders that hold the files before and after a change. The difference between them expresses new, deleted and renamed files.

1. Create `tests/fixtures/m1/<case>/before/` and `tests/fixtures/m1/<case>/after/`. Start the name with the language, such as `rust_`, `go_`, `py_`, `lua_` or `css_`. Cases without a prefix are TypeScript.
2. Add `snapshot_case!(<case>)` to `crates/semdiff-render/tests/snapshots.rs`. The test `every_fixture_has_its_tests` fails until you do.
3. Run the tests. New or changed output lands in `*.snap.new` files.
4. Read every difference against the [rendering rules](rendering.md), then accept it with `cargo insta review`.

Use small, generic examples, such as a shopping cart. Don't copy code from other projects.

Put a test in the highest crate that it uses: one that renders goes in `semdiff-render`, even when it is about pairing or staging, and one that finds consumers in `semdiff-impact`. `semdiff-test-support` makes temporary repositories from the fixtures for all of them.

The tests of the libraries always have every language. In `crates/semdiff`, a test that parses a language sits behind that language's `lang-*` feature, so that every feature builds alone.

| Folder in `tests/fixtures` | Holds |
|--------|-------|
| `m0` | One pair of files for the extraction snapshots. |
| `m1` | Cases for rendering and staging. |
| `m4` | Small projects with callers and tests, for consumers. |
| `replay` | Single files reduced from failures of the long-running tests. |

## What the staging tests prove

`crates/semdiff-render/tests/staging.rs` runs on every fixture. For each entity and change unit, it checks that the patch applies with `git apply --cached`, that `semdiff stage` leaves the same index as that patch does, and that unstaging restores the index exactly. Its `stage_*` tests run `semdiff stage` on indexes with each feature git can write: version 4, a split index, the untracked cache, `index.skipHash`, resolve-undo data, a sparse index and `core.sharedRepository`.

## Try a change

`scripts/example` builds semdiff and runs it on a temporary repository made from a fixture. The repository has `before` committed and `after` staged.

| Command | Shows |
|---------|-------|
| `scripts/example --list` | The names of the fixtures. |
| `scripts/example cart` | The diff of the `cart` fixture. Extra arguments go to semdiff. |
| `scripts/example all` | Every fixture in turn. |
| `scripts/example --pager cart` | The same diff through `git diff` and `semdiff --pager`. |
| `scripts/example --external cart` | The same diff with semdiff as git's external diff. |
| `scripts/example --stage cart` | The entities and units, as JSON. |
| `scripts/example --stage cart <id> --unit 2` | The patch for a unit, and the index after applying it. |
| `scripts/example --impact consumers` | A diff with the counts of consumers. |
| `scripts/example --consumers consumers` | The impact report, as JSON. |

To keep the temporary repository, set `KEEP=1`.

## Try a change in poorgit

Passing tests don't prove that a change to rendering or staging works in practice. Check it in [poorgit](../poorgit.md):

```sh
scripts/example --poorgit cart
```

This starts poorgit on the temporary repository with a configuration of its own. To use your own build, set `POORGIT` to its path.

For a pull request that changes what semdiff shows, `scripts/screenshot` captures poorgit before and after the change. The comment at the top of the script describes its options.

## Run the long-running tests

These tests look for bugs in generated edits of TypeScript, YAML and TOML, and in the history of real repositories. Run them after a change to pairing, staging or rendering.

They stage and unstage each entity and unit of every file. Each patch must apply and leave the text that `semdiff stage` writes. Replay applies patches in-process, strictly: each hunk where its header says, with no offset. The generated edits apply them that way and with `git apply` too, one process per file, so the two stay in step.

Search generated edits for failures:

```sh
scripts/fuzz.py find                                   # reduces new failures to target/fuzz/<number>
scripts/fuzz.py add <number> <case> --issue <issue>    # keeps one as an open case
```

`find` reports each kind of failure once, with the fewest cases that show them all. It passes over the kinds that an `open` case of `replayed!` in `staging_fuzz.rs` already has, and counts them at the end. A kind is the entity's kind and the message without its names and numbers. A new bug that fails like an open case therefore stays hidden until you fix that case.

After a fix, run the open cases:

```sh
cargo test --profile profiling -p semdiff-render --test staging_fuzz -- --ignored replayed::
```

Move each case that passes from `open` to `fixed`. The search then reports failures of its kind again.

Replay real commits on your branch and on the commit of `main` that it left, and see which failures are new:

```sh
scripts/replay-corpus            # once: clones popular repositories in each language
scripts/replay                   # all of them
scripts/replay <repo> <repo>     # or only these
scripts/replay --base <branch>   # compare with the parent of a stacked branch
```

The script keeps the results in `~/.cache/semdiff/replay-results`. All worktrees share one replay of `main`, and a stopped replay picks up where it was. A replay deletes the results that nothing has used for two weeks, but keeps those of the latest release for the next one to compare with. The failures of your branch go to `target/replay/branch`.

To replay only your checkout, without the cache:

```sh
SEMDIFF_REPLAY=<repo>:<repo> cargo test --profile profiling -p semdiff-render --test staging_fuzz \
  replayed_history_stages_and_renders -- --ignored --nocapture
```

A replay covers every language and uses half of the cores. These variables change that, for `scripts/replay` too:

| Variable | Effect |
|----------|--------|
| `SEMDIFF_REPLAY_LANGUAGES=json,yaml` | Replays only these languages. `.tsx` files are `tsx`, not `typescript`. |
| `SEMDIFF_REPLAY_COMMITS=50` | Replays the newest 50 commits of each repository. `scripts/replay` defaults to 20. |
| `SEMDIFF_REPLAY_LIMIT=200` | Replays at most 200 files of each repository. |
| `SEMDIFF_REPLAY_JOBS=4` | Replays four files at a time. |

Failures go to `target/replay`. Reduce a failure to a small, generic `tests/fixtures/replay/<case>/{old,new}.<ext>`, and add a `replayed!` test for it in `staging_fuzz.rs`. `scripts/reduce.py` does the first part:

```sh
scripts/reduce.py target/replay/branch/cases/<case>                  # a failure of any kind
scripts/reduce.py target/replay/branch/cases/<case> --base origin/main # one that is new on the branch
```

It deletes lines while the failure keeps its kind and each side parses as before, and writes the result to `target/reduce/<case>`. `--base` also keeps the pair passing on `main`, so that a regression doesn't shrink into an older failure. A parser accepts some code that its language doesn't, such as a lone `fi` in shell, so `--valid 'bash -n'` also requires that command to accept each side. Rename what the result keeps before you add it as a fixture.

After a change to the graph of consumers, list the uses that your branch finds and its base doesn't, and the other way round:

```sh
scripts/graph-diff                    # in all the repositories of scripts/replay-corpus
scripts/graph-diff <repo> <repo>      # or only in these
scripts/graph-diff --base <branch>    # compare with the parent of a stacked branch
```

A refactor should change none. For any other change, read the lists in `target/graph-diff` and check that you can explain each kind of use that your branch loses.

Record what extraction and the graph find in a set of projects, to compare before and after a change:

```sh
SEMDIFF_GOLDEN_CORPUS=<dir>:<dir> cargo test --profile profiling -p semdiff-core -p semdiff-impact -- --ignored golden_
```

## Profile a slow diff

Collect a profile before you look for the cause. [samply](https://github.com/mstange/samply) opens one in the Firefox Profiler:

```sh
cargo build --profile profiling
samply record target/profiling/semdiff
```
