//! Temporary repositories built from the fixtures in tests/fixtures/m1, and
//! helpers for reading what semdiff renders from them.

pub mod golden;

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, ensure};
use git2::{IndexAddOption, Repository, Signature, Time};
use semdiff_core::Languages;
use tempfile::TempDir;

/// Every language of the build, on.
pub fn every_language() -> Languages {
    Languages::new(semdiff_languages::ALL)
}

/// The `side` (`before` or `after`) of a fixture in `m1` or `m4`.
///
/// # Panics
///
/// When neither has a fixture called `case`.
pub fn fixture(case: &str, side: &str) -> PathBuf {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    let Some(directory) = ["m1", "m4"]
        .iter()
        .map(|suite| fixtures.join(suite).join(case))
        .find(|directory| directory.exists())
    else {
        panic!("unknown fixture `{case}`");
    };
    directory.join(side)
}

pub fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            fs::create_dir_all(&target)?;
            copy_tree(&entry.path(), &target)?;
        } else {
            #[cfg(windows)]
            {
                // Windows' own copy keeps the modified time, and then git misses an
                // edit that keeps the size.
                fs::write(&target, fs::read(entry.path())?)?;
                fs::set_permissions(target, entry.metadata()?.permissions())?;
            }
            #[cfg(not(windows))]
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// Runs git in `repo`.
pub fn git(repo: &Path, args: &[&str]) -> Result<String> {
    git_with_input(repo, args, "")
}

const DEV_NULL: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

/// Runs git in `repo`, feeding it `stdin`.
pub fn git_with_input(repo: &Path, args: &[&str], stdin: &str) -> Result<String> {
    let mut child = Command::new("git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", DEV_NULL)
        .args(args)
        .current_dir(repo)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .context("stdin")?
        .write_all(stdin.as_bytes())?;
    let output = child.wait_with_output()?;
    ensure!(
        output.status.success(),
        "git {args:?} failed: {}\n{stdin}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

/// A temporary repository whose worktree can be replaced by a fixture tree.
pub struct TestRepo {
    directory: TempDir,
    pub repo: Repository,
}

impl TestRepo {
    pub fn new() -> Result<Self> {
        let directory = TempDir::new()?;
        let repo = Repository::init(directory.path())?;
        // Git for Windows turns it on for the whole system.
        repo.config()?.set_str("core.autocrlf", "false")?;
        Ok(Self { directory, repo })
    }

    pub fn path(&self) -> &Path {
        self.directory.path()
    }

    pub fn set_worktree(&self, tree: &Path) -> Result<()> {
        for entry in fs::read_dir(self.path())? {
            let path = entry?.path();
            if path.file_name().is_some_and(|name| name == ".git") {
                continue;
            }
            if path.is_dir() {
                fs::remove_dir_all(path)?;
            } else {
                fs::remove_file(path)?;
            }
        }
        copy_tree(tree, self.path())
    }

    pub fn stage_all(&self) -> Result<()> {
        let mut index = self.repo.index()?;
        index.clear()?;
        index.add_all(["*"], IndexAddOption::DEFAULT, None)?;
        index.write()?;
        Ok(())
    }

    pub fn commit(&self, message: &str) -> Result<()> {
        self.stage_all()?;
        let tree = self.repo.find_tree(self.repo.index()?.write_tree()?)?;
        let signature = Signature::new("test", "test@example.com", &Time::new(0, 0))?;
        let parent = self
            .repo
            .head()
            .ok()
            .map(|head| head.peel_to_commit())
            .transpose()?;
        self.repo.commit(
            Some("HEAD"),
            &signature,
            &signature,
            message,
            &tree,
            parent.as_slice().iter().collect::<Vec<_>>().as_slice(),
        )?;
        Ok(())
    }

    /// `before` committed, then `after` in the worktree (and index, if `staged`).
    pub fn with_changes(case: &str, staged: bool) -> Result<Self> {
        let test_repo = Self::new()?;
        test_repo.set_worktree(&fixture(case, "before"))?;
        test_repo.commit("before")?;
        test_repo.set_worktree(&fixture(case, "after"))?;
        if staged {
            test_repo.stage_all()?;
        }
        Ok(test_repo)
    }

    /// `before` committed, `after` in the worktree (new files as
    /// intent-to-add), index still `before`.
    pub fn unstaged(case: &str) -> Result<Self> {
        let test_repo = Self::with_changes(case, false)?;
        // Intent-to-add for new files only: `git add -N .` would also stage deletions.
        for path in git(
            test_repo.path(),
            &["ls-files", "--others", "--exclude-standard"],
        )?
        .lines()
        {
            git(test_repo.path(), &["add", "-N", "--", path])?;
        }
        Ok(test_repo)
    }
}

/// A file whose bytes differ between a fixture's `before` and `after` trees.
pub struct FixtureFile {
    pub path: String,
    pub old: Vec<u8>,
    pub new: Vec<u8>,
}

fn read_fixture_tree(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            read_fixture_tree(root, &path, out)?;
        } else {
            let rel = path
                .strip_prefix(root)?
                .components()
                .map(|component| component.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            out.insert(rel, fs::read(&path)?);
        }
    }
    Ok(())
}

/// Changed files of a fixture when both sides share the same paths and have no
/// `.gitattributes`; otherwise `None` so git handles renames and attributes.
pub fn fixture_files(case: &str) -> Result<Option<Vec<FixtureFile>>> {
    let before_root = fixture(case, "before");
    let after_root = fixture(case, "after");
    let mut before = BTreeMap::new();
    let mut after = BTreeMap::new();
    read_fixture_tree(&before_root, &before_root, &mut before)?;
    read_fixture_tree(&after_root, &after_root, &mut after)?;
    let has_attributes = before.keys().any(|path| path.ends_with(".gitattributes"))
        || after.keys().any(|path| path.ends_with(".gitattributes"));
    if has_attributes
        || before.len() != after.len()
        || !before.keys().all(|k| after.contains_key(k))
    {
        return Ok(None);
    }
    let mut files = Vec::new();
    for (path, old) in before {
        let new = after.remove(&path).context("missing matching file")?;
        if old != new {
            files.push(FixtureFile { path, old, new });
        }
    }
    Ok(Some(files))
}

/// `text` without its SGR colour sequences.
pub fn strip_colors(text: &str) -> String {
    let mut plain = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("\x1b[") {
        plain.push_str(&rest[..start]);
        let tail = &rest[start + 2..];
        rest = tail
            .find(|character: char| character.is_ascii_alphabetic())
            .map_or("", |end| &tail[end + 1..]);
    }
    plain.push_str(rest);
    plain
}

/// A patch to check with `git apply`: applied to `base`, it must leave
/// `result`.
pub struct Applied {
    pub path: String,
    pub base: Option<std::sync::Arc<str>>,
    pub patch: String,
    pub result: Option<String>,
}

/// Applies a patch as semdiff writes them to `base`: each hunk exactly where
/// its header says, its context and removed lines as they are there, with no
/// offset or fuzz. `None` when it deletes the file.
pub fn apply_exactly(base: Option<&str>, patch: &str) -> Result<Option<String>> {
    let base_lines: Vec<&str> = base.unwrap_or_default().split_inclusive('\n').collect();
    let mut lines = patch.split_inclusive('\n').peekable();
    let mut deletes = false;
    while let Some(line) = lines.next_if(|line| !line.starts_with("@@ ")) {
        deletes |= line.trim_end() == "+++ /dev/null";
    }
    let mut out = String::new();
    let mut next = 0;
    while let Some(header) = lines.next() {
        let (old, new) = header
            .strip_prefix("@@ -")
            .and_then(|rest| rest.split(" @@").next())
            .and_then(|ranges| ranges.split_once(" +"))
            .with_context(|| format!("not a hunk header: {header:?}"))?;
        let range = |range: &str| -> Result<(usize, usize)> {
            let (start, count) = range.split_once(',').unwrap_or((range, "1"));
            Ok((start.parse()?, count.parse()?))
        };
        let ((old_start, old_count), (_, new_count)) = (range(old)?, range(new)?);
        // git numbers a side without lines by the line before it.
        let at = if old_count == 0 {
            old_start
        } else {
            old_start - 1
        };
        ensure!(
            at >= next,
            "hunk at line {old_start} overlaps the one before"
        );
        out.extend(
            base_lines
                .get(next..at)
                .context("hunk past the end")?
                .iter()
                .copied(),
        );
        next = at;
        let mut body: Vec<(char, String)> = Vec::new();
        while let Some(line) = lines.next_if(|line| !line.starts_with("@@ ")) {
            if line.starts_with('\\') {
                let (_, last) = body
                    .last_mut()
                    .context("no line before a no-newline mark")?;
                last.pop();
                continue;
            }
            let mut chars = line.chars();
            let kind = chars.next().context("empty patch line")?;
            body.push((kind, chars.as_str().to_owned()));
        }
        let (mut old_seen, mut new_seen) = (0, 0);
        for (kind, text) in body {
            if kind != '+' {
                let found = base_lines.get(next).copied();
                ensure!(
                    found == Some(text.as_str()),
                    "line {} is {found:?}, the patch expects {text:?}",
                    next + 1
                );
                next += 1;
                old_seen += 1;
            }
            if kind != '-' {
                out += &text;
                new_seen += 1;
            }
            ensure!(
                matches!(kind, ' ' | '-' | '+'),
                "unknown patch line {kind:?}"
            );
        }
        ensure!(
            (old_seen, new_seen) == (old_count, new_count),
            "hunk {header:?} has {old_seen} old and {new_seen} new lines"
        );
    }
    out.extend(base_lines.get(next..).unwrap_or_default().iter().copied());
    if deletes {
        ensure!(
            out.is_empty(),
            "a patch that deletes the file leaves {out:?}"
        );
        return Ok(None);
    }
    Ok(Some(out))
}

/// Applies each patch to its base with `git apply`, each under a directory of
/// its own so that one process applies them all.
pub fn ensure_applies(batch: &[Applied]) -> Result<()> {
    if batch.is_empty() {
        return Ok(());
    }
    let directory = TempDir::new()?;
    let mut patches = String::new();
    let (mut together, mut alone) = (Vec::new(), Vec::new());
    for (number, applied) in batch.iter().enumerate() {
        let header_end = applied.patch.find("\n@@").unwrap_or(applied.patch.len());
        let (header, hunks) = applied.patch.split_at(header_end);
        // Only an unquoted name moves by a plain replacement.
        if header.contains('"') {
            alone.push(applied);
            continue;
        }
        let path = format!("{number}/{}", applied.path);
        write_base(directory.path(), &path, applied)?;
        patches += &header
            .replace(&format!("a/{}", applied.path), &format!("a/{path}"))
            .replace(&format!("b/{}", applied.path), &format!("b/{path}"));
        patches += hunks;
        together.push((path, applied));
    }
    if together.is_empty() || git_apply(directory.path(), &patches).is_ok() {
        for (path, applied) in together {
            ensure_result(applied, file_in(directory.path(), &path)?)?;
        }
    } else {
        // git applies all or nothing: find the patch it rejects.
        alone = batch.iter().collect();
    }
    for applied in alone {
        let directory = TempDir::new()?;
        write_base(directory.path(), &applied.path, applied)?;
        git_apply(directory.path(), &applied.patch)
            .with_context(|| format!("applying\n{}", applied.patch))?;
        ensure_result(applied, file_in(directory.path(), &applied.path)?)?;
    }
    Ok(())
}

fn file_in(directory: &Path, path: &str) -> Result<Option<String>> {
    match fs::read_to_string(directory.join(path)) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn write_base(directory: &Path, path: &str, applied: &Applied) -> Result<()> {
    if let Some(base) = &applied.base {
        let file = directory.join(path);
        fs::create_dir_all(file.parent().context("a path without a parent")?)?;
        fs::write(&file, base.as_bytes())?;
    }
    Ok(())
}

fn git_apply(directory: &Path, patch: &str) -> Result<()> {
    git_with_input(
        directory,
        &[
            "-c",
            "apply.whitespace=nowarn",
            "-c",
            "core.autocrlf=false",
            "apply",
        ],
        patch,
    )
    .context("git rejects the patch")?;
    Ok(())
}

pub fn ensure_result(applied: &Applied, by_git: Option<String>) -> Result<()> {
    ensure!(
        by_git == applied.result,
        "git applies the patch as\n{by_git:?}\nbut stage writes\n{:?}\n{}",
        applied.result,
        applied.patch
    );
    Ok(())
}
