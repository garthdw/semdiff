//! Temporary repositories built from the fixtures in tests/fixtures/m1, and
//! helpers for reading what semdiff renders from them.

pub mod golden;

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
            // Windows' own copy keeps the modified time, and then git misses an
            // edit that keeps the size.
            fs::write(&target, fs::read(entry.path())?)?;
            fs::set_permissions(target, entry.metadata()?.permissions())?;
        }
    }
    Ok(())
}

/// Runs git in `repo`.
pub fn git(repo: &Path, args: &[&str]) -> Result<String> {
    git_with_input(repo, args, "")
}

/// Runs git in `repo`, feeding it `stdin`.
pub fn git_with_input(repo: &Path, args: &[&str], stdin: &str) -> Result<String> {
    let mut child = Command::new("git")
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
