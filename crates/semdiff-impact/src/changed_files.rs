//! The files `git status` lists, remembered between runs: it opens and lists
//! every directory one after the other, which is most of a small render.
//!
//! The list holds as long as nothing it was made from changed: HEAD, the
//! paths the index tracks, the ignore files, the tracked files, and the
//! directories, whose modification time changes when a file appears in them.
//! Checking their stat data needs no listing and runs in parallel. Anything
//! else (the first run, an edit, a commit) asks git again. Staging or
//! unstaging does not: poorgit renders after each one, and it cannot change
//! what differs between HEAD and the working tree, which is all the impact
//! key needs.

use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use gix::Repository;
use gix::index::entry::{Flags, Mode};
use gix::status::tree_index::TrackRenames;
use gix::status::{Submodule, UntrackedFiles};
use ignore::{WalkBuilder, WalkState};
use serde::{Deserialize, Serialize};
use xxhash_rust::xxh3::Xxh3;

use crate::cache::write_atomically;
use crate::source_tree::relative_path;
use semdiff_core::git::{self, config_home};
use semdiff_core::parallel::map_in_parallel;

const FILE: &str = "changed-files.bin";

/// The file starts with the source that made the list, as another build may
/// list other files or store them in another shape. It is not in the name:
/// only the latest list is of use, so another build's is written over.
const BUILD: &str = env!("SEMDIFF_COUNTS_ID");

/// Longer than a tick of the clock that file systems stamp files with. Two
/// changes within a tick leave the same stamp, so a list made this soon after
/// a change may miss the next one.
const CLOCK_TICK: Duration = Duration::from_millis(100);

/// Times are since the epoch.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Stamp {
    size: u64,
    modified: Duration,
    /// Unlike `modified`, no program can set it back.
    changed: Duration,
}

impl Stamp {
    /// `None` for a missing file.
    fn of(path: &Path) -> Option<Self> {
        let metadata = fs::symlink_metadata(path).ok()?;
        let modified = metadata.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
        Some(Self {
            size: metadata.len(),
            modified,
            changed: changed_at(&metadata).unwrap_or(modified),
        })
    }
}

#[cfg(unix)]
fn changed_at(metadata: &Metadata) -> Option<Duration> {
    use std::os::unix::fs::MetadataExt;

    Some(Duration::new(
        metadata.ctime().try_into().ok()?,
        metadata.ctime_nsec().try_into().ok()?,
    ))
}

#[cfg(not(unix))]
fn changed_at(_: &Metadata) -> Option<Duration> {
    None
}

/// By path, relative to the working tree or absolute outside it.
type Stamps = Vec<(String, Option<Stamp>)>;

#[derive(Serialize, Deserialize)]
struct Remembered {
    head: String,
    /// `git_files`, whose paths the configuration can change.
    git_files: Vec<String>,
    /// Everything the list was made from, `git_files` included.
    watched: Stamps,
    /// `tracked_paths` of the index the list was made from.
    tracked_paths: u64,
    changed: Vec<String>,
}

impl Remembered {
    fn decode(bytes: &[u8]) -> Option<Self> {
        postcard::from_bytes(bytes.strip_prefix(BUILD.as_bytes())?).ok()
    }

    fn encode(&self) -> Result<Vec<u8>> {
        Ok(postcard::to_extend(self, BUILD.as_bytes().to_vec())?)
    }

    fn write(&self, repo: &Repository) -> Result<()> {
        write_atomically(&file(repo), &self.encode()?)
    }

    /// The remembered list, unless something it was made from changed. A new
    /// index breaks it only when it tracks other paths: with the working tree
    /// and HEAD as they were, every path that differs between them is still
    /// on the list. Such an index is stamped into the file, so that later
    /// runs need not read it.
    fn read(repo: &Repository, head: &str, git_files: &[String], workdir: &Path) -> Option<Self> {
        let mut remembered = Self::decode(&fs::read(file(repo)).ok()?)?;
        if remembered.head != head || remembered.git_files != git_files {
            return None;
        }
        let index_file = git_files.first()?;
        let tracked = remembered.tracked_paths;
        let checked = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
        let stamps = map_in_parallel(&remembered.watched, |(path, _)| {
            Stamp::of(&workdir.join(path))
        });
        let mut new_index = None;
        for ((path, old), new) in remembered.watched.iter_mut().zip(stamps) {
            if *old == new {
                continue;
            }
            if path != index_file {
                return None;
            }
            new_index = Some((old, new));
        }
        let Some((old, new)) = new_index else {
            return Some(remembered);
        };
        let index = repo.index_or_empty().ok()?;
        if tracked_paths(&index) != tracked {
            return None;
        }
        // An index written within a tick of the clock can change again
        // under the same stamp.
        if new
            .as_ref()
            .is_some_and(|stamp| stamp.changed + CLOCK_TICK < checked)
        {
            *old = new;
            if let Err(error) = remembered.write(repo) {
                eprintln!("semdiff: cannot remember the changed files: {error}");
            }
        }
        Some(remembered)
    }
}

/// What of the index decides which paths `git status` can list, as a hash:
/// the paths, their modes and stages, and the flags that make git skip a
/// path or treat it as new. Not object ids or stat data, which staging and
/// refreshing change.
fn tracked_paths(index: &gix::index::State) -> u64 {
    let flags =
        Flags::STAGE_MASK | Flags::ASSUME_VALID | Flags::INTENT_TO_ADD | Flags::SKIP_WORKTREE;
    let mut hasher = Xxh3::new();
    for entry in index.entries() {
        hasher.update(entry.path(index));
        hasher.update(&[0]);
        hasher.update(&entry.mode.bits().to_le_bytes());
        hasher.update(&(entry.flags & flags).bits().to_le_bytes());
    }
    hasher.digest()
}

/// The paths `git status` lists: those that differ between HEAD, the index
/// and the working tree, and the untracked ones. A remembered list may be
/// from an earlier index, so it can hold more, but never misses a path that
/// differs between HEAD and the working tree. A path that is not UTF-8 is
/// left out: the graph cannot read it either.
pub(crate) struct ChangedFiles {
    /// The commit, empty before the first one.
    pub(crate) head: String,
    pub(crate) paths: Vec<String>,
    git_files: Vec<String>,
    /// When git was asked, since the epoch. `None` for a remembered list.
    listed: Option<Duration>,
}

impl ChangedFiles {
    pub(crate) fn of(repo: &Repository, workdir: &Path) -> Result<Self> {
        let head = git::head(repo)?.map_or_default(|id| id.to_string());
        let git_files = git_files(repo);
        if let Some(remembered) = Remembered::read(repo, &head, &git_files, workdir) {
            return Ok(Self {
                head,
                paths: remembered.changed,
                git_files,
                listed: None,
            });
        }
        let listed = SystemTime::now().duration_since(UNIX_EPOCH)?;
        Ok(Self {
            head,
            paths: list(repo)?,
            git_files,
            listed: Some(listed),
        })
    }

    /// Keeps the list for the next run. This costs about as much as listing
    /// it, so it is for a state that will be asked for again.
    pub(crate) fn remember(self, repo: &Repository, workdir: &Path) -> Result<()> {
        let Some(listed) = self.listed else {
            return Ok(());
        };
        let index = repo.index_or_empty()?;
        let Some(watched) = watched(&index, workdir, &self.git_files) else {
            return Ok(());
        };
        // The stamps are newer than the list, so they must show no change
        // since it was made.
        let settled = watched
            .iter()
            .filter_map(|(_, stamp)| stamp.as_ref())
            .all(|stamp| stamp.changed + CLOCK_TICK < listed);
        if !settled {
            return Ok(());
        }
        Remembered {
            head: self.head,
            git_files: self.git_files,
            watched,
            tracked_paths: tracked_paths(&index),
            changed: self.paths,
        }
        .write(repo)
    }
}

fn list(repo: &Repository) -> Result<Vec<String>> {
    use gix::status::Item;

    if !git::has_readable_worktree(repo)? {
        return ask_git_for_list(repo);
    }
    let mut paths = Vec::new();
    for item in repo
        .status(gix::progress::Discard)?
        .untracked_files(UntrackedFiles::Files)
        .index_worktree_submodules(Submodule::AsConfigured { check_dirty: true })
        .index_worktree_rewrites(None)
        .tree_index_track_renames(TrackRenames::Disabled)
        .into_iter(None)?
    {
        let item = item?;
        // Without a summary, only its stat data in the index is out of date.
        if !matches!(&item, Item::IndexWorktree(item) if item.summary().is_none()) {
            paths.extend(String::from_utf8(item.location().to_vec()));
        }
    }
    // One path can differ on both sides of the index.
    paths.sort();
    paths.dedup();
    Ok(paths)
}

fn ask_git_for_list(repo: &Repository) -> Result<Vec<String>> {
    let mut command = git::git_command(repo)?;
    command.args(["status", "--porcelain", "-z", "--no-renames"]);
    command.arg("--untracked-files=all");
    let mut paths: Vec<String> = git::output_of(command)?
        .split(|&byte| byte == 0)
        // After two letters of status and a space.
        .filter_map(|line| String::from_utf8(line.get(3..)?.to_vec()).ok())
        .collect();
    paths.sort();
    Ok(paths)
}

/// In the worktree's own git dir: each has its own index and files.
fn file(repo: &Repository) -> PathBuf {
    repo.path().join("semdiff").join(FILE)
}

/// The index, first, and the ignore files outside the working tree, symlinks
/// (as dotfiles often are) resolved.
fn git_files(repo: &Repository) -> Vec<String> {
    [
        repo.index_path(),
        repo.common_dir().join("info").join("exclude"),
    ]
    .into_iter()
    .chain(user_ignore_file(repo))
    .map(|file| {
        fs::canonicalize(&file)
            .unwrap_or(file)
            .to_string_lossy()
            .into_owned()
    })
    .collect()
}

/// The file that `core.excludesFile` names, by default
/// `$XDG_CONFIG_HOME/git/ignore`.
fn user_ignore_file(repo: &Repository) -> Option<PathBuf> {
    repo.config_snapshot()
        .trusted_path("core.excludesFile")
        .ok()
        .flatten()
        .or_else(|| {
            config_home(
                std::env::var_os("XDG_CONFIG_HOME"),
                std::env::var_os("HOME"),
            )
            .map(|directory| directory.join("git").join("ignore"))
        })
}

/// The stamps of what the list is made from. `None` when a directory cannot
/// be read, or with a submodule: its state is in its own git dir.
fn watched(index: &gix::index::State, workdir: &Path, git_files: &[String]) -> Option<Stamps> {
    if index
        .entries()
        .iter()
        .any(|entry| entry.mode == Mode::COMMIT)
    {
        return None;
    }
    let listed = directories_and_ignore_files(workdir)?;
    let paths: Vec<String> = listed
        .iter()
        .map(|path| relative_path(workdir, path))
        .chain(
            index
                .entries()
                .iter()
                .filter_map(|entry| String::from_utf8(entry.path(index).to_vec()).ok()),
        )
        .chain(git_files.iter().cloned())
        .collect();
    let stamps = map_in_parallel(&paths, |path| Stamp::of(&workdir.join(path)));
    Some(paths.into_iter().zip(stamps).collect())
}

/// Every directory git does not ignore, and its `.gitignore`, which can be
/// ignored itself.
fn directories_and_ignore_files(workdir: &Path) -> Option<Vec<PathBuf>> {
    let (sender, receiver) = mpsc::channel();
    WalkBuilder::new(workdir)
        .hidden(false)
        .ignore(false)
        .parents(false)
        .filter_entry(|entry| entry.file_name() != ".git")
        .build_parallel()
        .run(|| {
            let sender = sender.clone();
            Box::new(move |entry| {
                let found = match entry {
                    Ok(entry) if entry.file_type().is_some_and(|kind| kind.is_dir()) => {
                        Some(entry.into_path())
                    }
                    Ok(_) => return WalkState::Continue,
                    Err(_) => None,
                };
                match sender.send(found) {
                    Ok(()) => WalkState::Continue,
                    Err(_) => WalkState::Quit,
                }
            })
        });
    drop(sender);
    let mut paths: Vec<PathBuf> = receiver.into_iter().collect::<Option<_>>()?;
    let ignore_files: Vec<PathBuf> = paths
        .iter()
        .map(|directory| directory.join(".gitignore"))
        .filter(|file| file.exists())
        .collect();
    paths.extend(ignore_files);
    Some(paths)
}

#[cfg(test)]
mod tests {
    use std::thread;
    use std::time::Instant;

    use anyhow::Context;

    use super::*;
    use semdiff_core::git::open::open_repository;

    struct Tree {
        directory: tempfile::TempDir,
        repo: git2::Repository,
    }

    impl Tree {
        /// Two tracked files, one of them in an ignored directory, and an
        /// empty directory.
        fn new() -> Result<Self> {
            let directory = tempfile::tempdir()?;
            let repo = git2::Repository::init(directory.path())?;
            let tree = Self { directory, repo };
            // The user's own must not decide what the tests see.
            let excludes = tree.repo.path().join("excludes");
            tree.repo
                .config()?
                .set_str("core.excludesFile", &excludes.to_string_lossy())?;
            tree.write(".gitignore", "ignored/\n")?;
            tree.write("src/a.txt", "a\n")?;
            tree.write("ignored/kept.txt", "kept\n")?;
            fs::create_dir(tree.path("empty"))?;
            let mut index = tree.repo.index()?;
            for path in [".gitignore", "src/a.txt", "ignored/kept.txt"] {
                index.add_path(Path::new(path))?;
            }
            index.write()?;
            let written = index.write_tree()?;
            let author = git2::Signature::now("test", "test@example.com")?;
            tree.repo.commit(
                Some("HEAD"),
                &author,
                &author,
                "base",
                &tree.repo.find_tree(written)?,
                &[],
            )?;
            Ok(tree)
        }

        fn path(&self, path: &str) -> PathBuf {
            self.directory.path().join(path)
        }

        fn write(&self, path: &str, text: &str) -> Result<()> {
            let path = self.path(path);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            Ok(fs::write(path, text)?)
        }

        fn changed(&self) -> Result<Vec<String>> {
            let (repo, workdir) = open_repository(self.directory.path())?;
            Ok(ChangedFiles::of(&repo, &workdir)?.paths)
        }

        fn list_and_remember(&self) -> Result<Vec<String>> {
            let (repo, workdir) = open_repository(self.directory.path())?;
            let files = ChangedFiles::of(&repo, &workdir)?;
            let paths = files.paths.clone();
            files.remember(&repo, &workdir)?;
            Ok(paths)
        }

        fn remembered_file(&self) -> PathBuf {
            self.repo.path().join("semdiff").join(FILE)
        }

        fn remembered(&self) -> Result<Remembered> {
            Remembered::decode(&fs::read(self.remembered_file())?).context("a remembered list")
        }

        /// Lists the files once the last change is old enough to remember.
        fn remember(&self) -> Result<Vec<String>> {
            thread::sleep(CLOCK_TICK * 2);
            let changed = self.list_and_remember()?;
            assert!(self.remembered_file().is_file());
            Ok(changed)
        }

        /// Replaces the remembered list with one git would never list, so a
        /// test can tell whether the next run asked git again.
        fn mark_remembered_list(&self) -> Result<()> {
            let mut remembered = self.remembered()?;
            remembered.changed = vec!["from the file".to_owned()];
            Ok(fs::write(self.remembered_file(), remembered.encode()?)?)
        }

        fn git(&self, arguments: &[&str]) -> Result<()> {
            let mut command = std::process::Command::new("git");
            command
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env(
                    "GIT_CONFIG_GLOBAL",
                    if cfg!(windows) { "NUL" } else { "/dev/null" },
                )
                .args(arguments)
                .current_dir(self.directory.path());
            git::output_of(command)?;
            Ok(())
        }
    }

    #[test]
    fn an_unchanged_tree_is_not_listed_again() -> Result<()> {
        let tree = Tree::new()?;
        tree.write("new.txt", "")?;
        assert_eq!(tree.remember()?, ["new.txt"]);
        tree.mark_remembered_list()?;
        assert_eq!(tree.changed()?, ["from the file"]);
        Ok(())
    }

    #[test]
    fn staging_or_unstaging_is_not_listed_again() -> Result<()> {
        let tree = Tree::new()?;
        tree.write("src/a.txt", "b\n")?;
        assert_eq!(tree.remember()?, ["src/a.txt"]);
        tree.mark_remembered_list()?;
        tree.git(&["add", "src/a.txt"])?;
        assert_eq!(tree.changed()?, ["from the file"], "staged");
        tree.git(&["reset", "--quiet", "--", "src/a.txt"])?;
        assert_eq!(tree.changed()?, ["from the file"], "unstaged");
        Ok(())
    }

    #[test]
    fn a_settled_new_index_is_remembered() -> Result<()> {
        let tree = Tree::new()?;
        tree.write("src/a.txt", "b\n")?;
        tree.remember()?;
        let index = fs::canonicalize(tree.repo.path().join("index"))?;
        let index_stamp = || -> Result<Option<Option<Stamp>>> {
            Ok(tree
                .remembered()?
                .watched
                .into_iter()
                .find(|(path, _)| Path::new(path) == index)
                .map(|(_, stamp)| stamp))
        };
        tree.git(&["add", "src/a.txt"])?;
        thread::sleep(CLOCK_TICK * 2);
        assert_ne!(index_stamp()?, Some(Stamp::of(&index)));
        tree.changed()?;
        assert_eq!(index_stamp()?, Some(Stamp::of(&index)));
        Ok(())
    }

    #[test]
    fn a_change_to_what_the_index_tracks_is_listed_again() -> Result<()> {
        let changes: &[(&str, &[&str])] = &[
            ("addition", &["add", "new.txt"]),
            ("intent to add", &["add", "--intent-to-add", "new.txt"]),
            ("removal", &["rm", "--cached", "--quiet", "src/a.txt"]),
            (
                "skip-worktree",
                &["update-index", "--skip-worktree", "src/a.txt"],
            ),
            (
                "assume-unchanged",
                &["update-index", "--assume-unchanged", "src/a.txt"],
            ),
        ];
        for (name, arguments) in changes {
            let tree = Tree::new()?;
            tree.write("new.txt", "")?;
            tree.remember()?;
            tree.mark_remembered_list()?;
            tree.git(arguments)?;
            assert_ne!(tree.changed()?, ["from the file"], "{name}");
        }
        Ok(())
    }

    #[test]
    fn a_list_made_right_after_a_change_is_not_remembered() -> Result<()> {
        let tree = Tree::new()?;
        let before = Instant::now();
        tree.write("new.txt", "")?;
        assert_eq!(tree.list_and_remember()?, ["new.txt"]);
        let remembered = tree.remembered_file().exists();
        // A busy machine can take longer than the tick.
        assert!(!remembered || before.elapsed() > CLOCK_TICK);
        Ok(())
    }

    #[test]
    fn every_change_git_status_sees_is_noticed() -> Result<()> {
        type Change = fn(&Tree) -> Result<()>;
        let changes: &[(&str, Change, &[&str])] = &[
            (
                "edit",
                |tree| tree.write("src/a.txt", "b\n"),
                &["src/a.txt"],
            ),
            (
                "edit that keeps the size and modification time",
                |tree| {
                    let path = tree.path("src/a.txt");
                    let modified = fs::metadata(&path)?.modified()?;
                    fs::write(&path, "b\n")?;
                    Ok(fs::File::options()
                        .write(true)
                        .open(path)?
                        .set_modified(modified)?)
                },
                if cfg!(unix) { &["src/a.txt"] } else { &[] },
            ),
            (
                "edit in an ignored directory",
                |tree| tree.write("ignored/kept.txt", "changed\n"),
                &["ignored/kept.txt"],
            ),
            (
                "deletion",
                |tree| Ok(fs::remove_file(tree.path("src/a.txt"))?),
                &["src/a.txt"],
            ),
            (
                "new file",
                |tree| tree.write("src/new.txt", ""),
                &["src/new.txt"],
            ),
            (
                "new file in an empty directory",
                |tree| tree.write("empty/new.txt", ""),
                &["empty/new.txt"],
            ),
            (
                "new file in a new directory",
                |tree| tree.write("one/two/new.txt", ""),
                &["one/two/new.txt"],
            ),
            (
                "ignored file no longer ignored",
                |tree| {
                    tree.write("ignored/other.txt", "")?;
                    tree.write(".gitignore", "\n")
                },
                &[".gitignore", "ignored/other.txt"],
            ),
            (
                "removal from the index",
                |tree| {
                    let mut index = tree.repo.index()?;
                    index.remove_path(Path::new("ignored/kept.txt"))?;
                    Ok(index.write()?)
                },
                &["ignored/kept.txt"],
            ),
        ];
        for (name, change, expected) in changes {
            let tree = Tree::new()?;
            assert!(tree.remember()?.is_empty(), "{name}");
            change(&tree)?;
            assert_eq!(tree.changed()?, *expected, "{name}");
            assert_eq!(tree.remember()?, *expected, "{name}, remembered");
        }
        Ok(())
    }

    #[test]
    fn a_change_to_an_ignore_file_outside_the_tree_is_noticed() -> Result<()> {
        for name in ["info/exclude", "excludes"] {
            let tree = Tree::new()?;
            let file = tree.repo.path().join(name);
            fs::write(&file, "new.txt\n")?;
            tree.write("new.txt", "")?;
            assert!(tree.remember()?.is_empty(), "{name}");
            fs::write(&file, "")?;
            assert_eq!(tree.changed()?, ["new.txt"], "{name}");
        }
        Ok(())
    }

    #[test]
    fn a_self_ignoring_gitignore_is_watched() -> Result<()> {
        let tree = Tree::new()?;
        tree.write("local/.gitignore", "*\n")?;
        tree.write("local/new.txt", "")?;
        assert!(tree.remember()?.is_empty());
        tree.write("local/.gitignore", ".gitignore\n")?;
        assert_eq!(tree.changed()?, ["local/new.txt"]);
        Ok(())
    }

    #[test]
    fn a_change_after_the_listing_is_not_remembered_over() -> Result<()> {
        let tree = Tree::new()?;
        thread::sleep(CLOCK_TICK * 2);
        let (repo, workdir) = open_repository(tree.directory.path())?;
        let files = ChangedFiles::of(&repo, &workdir)?;
        tree.write("src/a.txt", "b\n")?;
        files.remember(&repo, &workdir)?;
        assert_eq!(tree.changed()?, ["src/a.txt"]);
        Ok(())
    }

    #[test]
    fn the_list_is_the_same_with_reftables() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        let git = |arguments: &[&str]| {
            let mut command = std::process::Command::new("git");
            command
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env(
                    "GIT_CONFIG_GLOBAL",
                    if cfg!(windows) { "NUL" } else { "/dev/null" },
                )
                .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
                .args(arguments)
                .current_dir(root);
            git::output_of(command)
        };
        git(&["init", "--quiet", "--ref-format=reftable"])?;
        let (repo, workdir) = open_repository(root)?;
        assert_eq!(ChangedFiles::of(&repo, &workdir)?.head, "");
        for name in ["edited", "moved", "same", "staged"] {
            fs::write(root.join(name), name)?;
        }
        git(&["add", "."])?;
        git(&["commit", "--quiet", "--message=base"])?;
        fs::write(root.join("edited"), "changed")?;
        fs::write(root.join("staged"), "changed")?;
        git(&["mv", "moved", "moved to"])?;
        git(&["add", "staged"])?;
        fs::create_dir(root.join("new"))?;
        fs::write(root.join("new/é.txt"), "")?;

        thread::sleep(CLOCK_TICK * 2);
        let files = ChangedFiles::of(&repo, &workdir)?;
        assert_eq!(
            files.head.as_bytes(),
            git(&["rev-parse", "HEAD"])?.trim_ascii()
        );
        let expected = ["edited", "moved", "moved to", "new/é.txt", "staged"];
        assert_eq!(files.paths, expected);
        files.remember(&repo, &workdir)?;
        let remembered = ChangedFiles::of(&repo, &workdir)?;
        assert!(remembered.listed.is_none());
        assert_eq!(remembered.paths, expected);
        Ok(())
    }

    #[test]
    fn a_damaged_file_counts_as_missing() -> Result<()> {
        let tree = Tree::new()?;
        tree.write("new.txt", "")?;
        tree.remember()?;
        for bytes in [&b""[..], b"damaged"] {
            fs::write(tree.remembered_file(), bytes)?;
            assert_eq!(tree.changed()?, ["new.txt"]);
        }
        Ok(())
    }

    #[test]
    fn a_list_of_another_build_is_listed_again_and_written_over() -> Result<()> {
        let tree = Tree::new()?;
        tree.write("new.txt", "")?;
        tree.remember()?;
        tree.mark_remembered_list()?;
        let mut bytes = fs::read(tree.remembered_file())?;
        bytes.get_mut(..BUILD.len()).context("a build")?.fill(b'x');
        fs::write(tree.remembered_file(), bytes)?;
        assert_eq!(tree.remember()?, ["new.txt"]);
        assert_eq!(tree.remembered()?.changed, ["new.txt"]);
        Ok(())
    }

    #[test]
    fn a_tree_with_a_submodule_is_always_listed() -> Result<()> {
        let tree = Tree::new()?;
        let mut index = tree.repo.index()?;
        let mut entry = index
            .get_path(Path::new("src/a.txt"), 0)
            .ok_or_else(|| anyhow::anyhow!("not in the index"))?;
        entry.path = b"module".to_vec();
        entry.mode = git2::FileMode::Commit.into();
        entry.id = tree
            .repo
            .head()?
            .target()
            .ok_or_else(|| anyhow::anyhow!("no commit"))?;
        index.add(&entry)?;
        index.write()?;
        thread::sleep(CLOCK_TICK * 2);
        assert_eq!(tree.list_and_remember()?, ["module"]);
        assert!(!tree.remembered_file().exists());
        Ok(())
    }
}
