---
name: release
description: Cut a new semdiff release. Raises the version in a pull request, then runs gh release create with notes drafted from the changes since the last tag. Use when the user asks to release, cut a release, ship a new version, or publish a new tag.
---

# Releasing semdiff

`docs/contributing/releasing.md` describes the process and its prerequisites. Publishing a GitHub release starts `.github/workflows/release.yml`, which builds the binaries, attaches them and updates `Formula/semdiff.rb` in `garthdw/homebrew-tap`. `gh release create` makes the tag, so don't run `git tag` or push a tag.

`semdiff --version` comes from `Cargo.toml`, and the workflow fails if the tag differs. `main` only takes pull requests, so a release takes two steps: merge the new version, then publish.

## 1. Choose the version and draft the notes

1. Find the last release and what merged since:

   ```sh
   git fetch --prune --tags origin
   git tag --sort=-v:refname | head -1
   git log <last-tag>..origin/main --first-parent --oneline
   ```

2. Read the pull requests (`gh pr view <n>`) and, where they leave doubt, the diffs. Don't work from the subjects alone.
3. Group what a user would notice under `### Added`, `### Changed` and `### Fixed`, without empty groups. Say what they see now, not which functions changed.
   - Leave out refactors, CI and contributor docs.
   - Leave out changes to only `plugins/claude-code`. The plugin has its own version and reaches people from `main`, not from a release.
   - Call out a setting, flag or `--json` field that changed its meaning or went away.
4. Versions are plain `vX.Y.Z`. Raise the patch for a normal release. Ask before raising the minor or major.
5. Show the user the version and the notes.

## 2. Merge the version

If `version` in the root `Cargo.toml` on `origin/main` is already the new one, skip this.

1. Branch from `origin/main`, set `version` under `[workspace.package]`, and run `cargo build` to update `Cargo.lock`. Only the workspace's own crates should change there.
2. Run `just check`.
3. Commit, push and open the pull request with the `pr` skill. Wait for it to merge.

## 3. Publish

1. Run `git fetch origin`, then check that `origin/main` has the new version and that CI passed on that commit:

   ```sh
   git show origin/main:Cargo.toml | rg '^version'
   git rev-parse origin/main
   gh run list --workflow=ci.yml --branch main --limit 3 --json headSha,status,conclusion
   ```

2. Add anything else that merged in the meantime to the notes.
3. Get a go-ahead on the final notes. Publishing is public, and people are told about it. Write the notes to a file in the scratchpad, then:

   ```sh
   gh release create vX.Y.Z --title vX.Y.Z --notes-file <notes> --target <sha>
   ```

4. Find the run:

   ```sh
   gh run list --workflow=release.yml --limit 1 --json databaseId,status,url
   ```

   Once the binaries are built it shows `waiting`, until the user approves the `release` environment. Give them the URL. Don't approve it yourself. Until then the latest release has no binaries, so don't leave it there.
5. When the run succeeds, check that `gh release view vX.Y.Z` lists three archives and `checksums.txt`. Then give the user this to run, as it changes their installed semdiff:

   ```sh
   brew update && brew upgrade garthdw/tap/semdiff && semdiff --version
   ```

## When something goes wrong

- **A job failed for a passing reason**, such as the network: `gh run rerun <id> --failed`.
- **The code or the workflow needs a fix:** a rerun uses the tagged commit, so merge the fix and release the next patch. Ask before deleting a release or moving a tag.
- **The notes are wrong:** `gh release edit vX.Y.Z --notes-file <notes>`. This doesn't start the workflow again.
- **The formula is wrong:** fix `brews` in `.goreleaser.yaml`. GoReleaser overwrites edits in the tap.
