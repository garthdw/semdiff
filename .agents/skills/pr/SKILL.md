---
name: pr
description: Open, update or stack pull requests in semdiff. Covers what the description says, poorgit screenshots from before and after for a visible change, checking a stacked base still exists, and updating pushed branches without rewriting them. Use before any `gh pr create`, and when adding commits to an open PR.
---

# Pull requests

## Before opening it

1. Run the checks in `CONTRIBUTING.md`, with `-- -D warnings` after the clippy command as CI does, and `scripts/docs` if the docs changed.
2. Read `git diff <base>...HEAD`. Look for:
   - a doc page that is now wrong, above all `docs/contributing/rendering.md` after a change to a rule
   - a snapshot that changed for a reason you can't name
   - names or code from a private project
3. For a change to rendering or staging, try it in poorgit (`docs/contributing/testing.md`). For any change to what semdiff shows or stages, run `scripts/screenshot` and inspect both PNGs before calling `gh pr create` (see **Screenshots** below). Do not skip them or defer them to **What is still open**.
4. For a change to pairing, staging or rendering, run `scripts/replay`, which replays real history on the base and on the branch and compares the failures (same page). Set `SEMDIFF_REPLAY_LANGUAGES` for a change to one language.

## Description

Write for someone who knows semdiff but hasn't seen the bug. Leave out what doesn't apply.

- **Title:** what is different now, such as "Name a moved entity in its header".
- **What changes, and why**, first. Say what the user saw before and what they see now, not which functions changed. Where a few rows of output explain it faster, show them in a code block.
- `Closes #N`, `Follows #N` or `Stacked on #N`.
- **Fixtures and snapshots:** each new fixture, and each existing snapshot that changes, with the reason. For many, give the rule that explains them all. Say so if none change.
- **What else it reaches**, when it does:
  - a field or name in `--json`, and whether entity ids stay the same
  - the records that poorgit reads
  - the impact caches: `build.rs` of `semdiff-impact` lists the source that names them, so add a file or crate that starts to change what they store
- **Checks:** what you ran and what you tried live. For a replay, compare with the base: "the same 82 kinds of failure as `main`". For a refactor, say how you know that the output is the same.
- **What is still open:** what you couldn't check, and cases that this doesn't fix (not required screenshots or `scripts/replay`).
- **In poorgit:** the screenshots, for a visible change. Attach them with `scripts/screenshot publish` right after `gh pr create` before ending your turn.

For a change made for speed, give the numbers before and after, and the repository they come from.

## Screenshots

A change to what semdiff shows or stages needs a picture of poorgit from before and one from after. Text in the description doesn't replace them.

1. Write a small, generic example that shows the change, such as a cart, in `before/cart.ts` and `after/cart.ts` outside the repository. Don't use the code from a bug report.
2. Take both pictures:

   ```sh
   scripts/screenshot before/cart.ts after/cart.ts --out <scratch>/shots
   ```

   - `--base <branch>` for a stacked PR. The default is `origin/main`.
   - `--keys 's Tab'` for a staging change: it stages the entity under the cursor and shows the staged pane.
   - `--config <file>` to turn on a setting that the base doesn't have.
3. Look at both PNGs. If "before" doesn't show the problem, change the example.
4. Immediately after `gh pr create` (don't stop and wait to be asked), attach them with a sentence on what the example shows:

   ```sh
   scripts/screenshot publish <pr> <scratch>/shots 'A method that moved within its class.'
   ```

   This replaces the `## In poorgit` section, so write the rest of the description first. Take and publish them again after a push that changes the output.

## Stacked PRs

- Before `gh pr create`, run `git fetch --prune` and `git ls-remote --exit-code --heads origin <base>`. If the base is gone it was merged, so merge `origin/main` into your branch and target `main`.
- To fix a lower PR, commit on its branch, then merge it into each branch above, in order. Never force push.
- Give each PR one change. If a refactor makes the change clearer, put it in a commit of its own first, and say so.

## Adding commits

Check `gh pr view <pr> --json state` first: pushing to a merged PR's branch makes commits that no PR will merge. If it has merged, branch from `origin/main` and open a new one.

`main` only takes pull requests that pass CI, so never push to it.
