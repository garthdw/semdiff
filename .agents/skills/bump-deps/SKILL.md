---
name: bump-deps
description: Upgrade semdiff's Rust toolchain, crates, tree-sitter and its grammars (including the forked Python grammar), osc1717e, GitHub Actions and docs-kit, report what changed upstream, verify, and open a PR. Use for /bump-deps or any request to bump, upgrade or update dependencies or the toolchain in this repo.
---

# Bump dependencies

Run these phases in order, and keep the user posted after each one.

## 1. Start

- Require a clean tree. `git fetch origin`, then branch from `origin/HEAD` as `deps/YYYY-MM-DD`.
- Record the current versions: `rust-toolchain.toml`, `[workspace.dependencies]`, the grammar pins below, and docs-kit.

## 2. Bump

Each bullet is its own logical change; phase 5 gives the commit order.

- **Toolchain.** Set `rust-toolchain.toml`'s `channel` to the latest stable release (`rustup check` shows it). Fix new clippy lints in their own commit.
- **Crates.** Raise each version in `[workspace.dependencies]` to its latest release (`cargo info <crate>` shows it), then `cargo update`. Read a new release's dependencies (`cargo info <crate>@<version>`) when versions must move together, and check `cargo tree -d -e normal` for new duplicates.
- **tree-sitter and the grammars.** The runtime is the fork in `crates/tree-sitter`: moving it to a newer upstream release is a re-import, as its `README.md` says, so raise it only as far as every grammar allows. Raise each grammar to its newest release that works with the fork's upstream version.
  - `tree-sitter-python` is the fork `garthdw/tree-sitter-python`, by tag (`v0.25.0-semdiff.N`), because upstream's last release parses a run of comment lines in quadratic time. Check upstream's releases first: once one includes the fix, go back to crates.io and drop the fork. Otherwise take the fork's newest tag (`git ls-remote --tags https://github.com/garthdw/tree-sitter-python`).
  - `tree-sitter-wesl` is the fork `garthdw/tree-sitter-wesl`, by tag (`v0.1.0-semdiff.N`), because upstream takes the rest of a file after `**/` as a comment, aborts on a long unclosed template and rejects `_ = x;`. Its commits are on the branch `semdiff-fixes`. Go back to crates.io once a release has them.
  - `arborium-just` repackages `casey/tree-sitter-just`, whose own crate depends on a tree-sitter runtime that can't be linked beside the fork. Once a release drops that dependency, go back to it.
  - `tree-sitter-ferric-content` follows `garthdw/tree-sitter-ferric-content` with no rev, so `Cargo.lock` holds it: `cargo update -p tree-sitter-ferric-content` moves it to the latest commit.
- **osc1717e.** A git dependency on `garthdw/osc1717e`, by tag (`git ls-remote --tags https://github.com/garthdw/osc1717e`). poorgit reads the records semdiff writes, so move both to the same tag.
- **GitHub Actions.** Update every `uses:` in `.github/` to its latest release, pinned by full commit SHA with a `# vX.Y.Z` comment (`gh api repos/OWNER/REPO/releases/latest`, then `gh api repos/OWNER/REPO/commits/TAG --jq .sha`). Leave the docs workflow's `garthdw/docs-kit` pin to the next bullet.
- **docs-kit.** It pins Hugo, Vale, Hextra and Mermaid for the docs site. Take its latest tag (`git ls-remote --tags https://github.com/garthdw/docs-kit`), run `hugo mod get github.com/garthdw/docs-kit@TAG` in `docs-site/`, and pin `uses:` in `.github/workflows/docs.yml` to that tag's commit. The docs workflow fails when the two differ.

Fix what breaks, following the changelogs.

## 3. Report

For each dependency that moved a minor version or more, and each grammar, read its changelog or diff its source between the two versions, then report:

1. **Breaking for us:** changed or removed APIs semdiff uses, with the call sites (`rg`, `sem find`). For a grammar, renamed or removed node kinds and fields that a language plugin matches.
2. **Behaviour changes** that can change what semdiff shows or stages while still compiling: above all a grammar that now parses a construct differently.
3. **New capabilities** semdiff could use: name the API, where it would go, and roughly how big the change is.

Ask with the question tool which new capabilities to take on. Implement them after the bump is committed, as their own commits or issues.

## 4. Verify

- The checks in `CONTRIBUTING.md`, with `-- -D warnings` after clippy, and `scripts/docs` if docs-kit moved.
- `cargo insta review` for snapshots that changed; explain each one from the report, and treat an unexplained one as a regression.
- After a grammar or `tree-sitter` bump, run `scripts/replay` on the base and on the branch, and compare the failures as the `pr` skill says.
- Try the result in poorgit (`docs/contributing/testing.md`), and say what couldn't be checked.

## 5. Commit and open a PR

In order, each commit focused on one change, with the old and new versions in its body:

1. Toolchain and crates, with the fixes they need.
2. tree-sitter and the grammars, with the snapshot changes they explain.
3. osc1717e.
4. GitHub Actions.
5. docs-kit.

Open the PR through the `pr` skill, listing the version changes (old → new) and anything that changed in output. Then ask whether any capability from phase 3 should become an issue.
