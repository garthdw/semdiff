---
name: bump-deps
description: Upgrade semdiff's Rust toolchain, crates, tree-sitter and its grammars (including the forked Python grammar), osc1717e, GitHub Actions and the docs site's tools, report what changed upstream, verify, and open a PR. Use for /bump-deps or any request to bump, upgrade or update dependencies or the toolchain in this repo.
---

# Bump dependencies

Run these phases in order, and keep the user posted after each one.

## 1. Start

- Require a clean tree. `git fetch origin`, then branch from `origin/HEAD` as `deps/YYYY-MM-DD`.
- Record the current versions: `rust-toolchain.toml`, `[workspace.dependencies]`, the grammar pins below, and the docs site's tools.

## 2. Bump

Each bullet is its own logical change; phase 5 gives the commit order.

- **Toolchain.** Set `rust-toolchain.toml`'s `channel` to the latest stable release (`rustup check` shows it). Fix new clippy lints in their own commit.
- **Crates.** Raise each version in `[workspace.dependencies]` to its latest release (`cargo info <crate>` shows it), then `cargo update`. Read a new release's dependencies (`cargo info <crate>@<version>`) when versions must move together, and check `cargo tree -d -e normal` for new duplicates.
- **tree-sitter and the grammars.** Every grammar must work with the `tree-sitter` version: raise `tree-sitter` only as far as all of them allow, and raise each grammar to its newest release that does.
  - `tree-sitter-python` is the fork `garthdw/tree-sitter-python`, by tag (`v0.25.0-semdiff.N`), because upstream's last release parses a run of comment lines in quadratic time. Check upstream's releases first: once one includes the fix, go back to crates.io and drop the fork. Otherwise take the fork's newest tag (`git ls-remote --tags https://github.com/garthdw/tree-sitter-python`).
  - `tree-sitter-ferric-content` follows `garthdw/tree-sitter-ferric-content` with no rev, so `Cargo.lock` holds it: `cargo update -p tree-sitter-ferric-content` moves it to the latest commit.
- **osc1717e.** A git dependency on `garthdw/osc1717e`, by tag (`git ls-remote --tags https://github.com/garthdw/osc1717e`). poorgit reads the records semdiff writes, so move both to the same tag.
- **GitHub Actions.** Update every `uses:` in `.github/` to its latest release, pinned by full commit SHA with a `# vX.Y.Z` comment (`gh api repos/OWNER/REPO/releases/latest`, then `gh api repos/OWNER/REPO/commits/TAG --jq .sha`).
- **Docs site.**
  - Hugo in `.github/actions/install-hugo/action.yml`, with its SHA-256 from the release's checksums file.
  - The Hextra module: `hugo mod get -u github.com/imfing/hextra` in `docs-site/`.
  - Mermaid, in two places that must agree on the major version. `scripts/docs` checks diagrams with `@mermaid-js/mermaid-cli@X`: take its latest (`npm view @mermaid-js/mermaid-cli version`) and read which Mermaid it bundles (`npm view @mermaid-js/mermaid-cli@X dependencies.mermaid`). Set `base` under `[params.mermaid]` in `docs-site/hugo.toml` to the newest release of that major (`npm view 'mermaid@^MAJOR' version`), not Mermaid's latest.
  - Leave the `go` line in `docs-site/go.mod` at Hextra's own minimum: Hugo only uses Go to fetch the module.

Fix what breaks, following the changelogs.

## 3. Report

For each dependency that moved a minor version or more, and each grammar, read its changelog or diff its source between the two versions, then report:

1. **Breaking for us:** changed or removed APIs semdiff uses, with the call sites (`rg`, `sem find`). For a grammar, renamed or removed node kinds and fields that a language plugin matches.
2. **Behaviour changes** that can change what semdiff shows or stages while still compiling: above all a grammar that now parses a construct differently.
3. **New capabilities** semdiff could use: name the API, where it would go, and roughly how big the change is.

Ask with the question tool which new capabilities to take on. Implement them after the bump is committed, as their own commits or issues.

## 4. Verify

- The checks in `CONTRIBUTING.md`, with `-- -D warnings` after clippy, and `scripts/docs` if the docs site's tools moved.
- `cargo insta review` for snapshots that changed; explain each one from the report, and treat an unexplained one as a regression.
- After a grammar or `tree-sitter` bump, run `scripts/replay` on the base and on the branch, and compare the failures as the `pr` skill says.
- Try the result in poorgit (`docs/contributing/testing.md`), and say what couldn't be checked.

## 5. Commit and open a PR

In order, each commit focused on one change, with the old and new versions in its body:

1. Toolchain and crates, with the fixes they need.
2. tree-sitter and the grammars, with the snapshot changes they explain.
3. osc1717e.
4. GitHub Actions.
5. The docs site's tools.

Open the PR through the `pr` skill, listing the version changes (old → new) and anything that changed in output. Then ask whether any capability from phase 3 should become an issue.
