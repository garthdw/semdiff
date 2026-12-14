use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use git2::{Delta, Diff, DiffFile, DiffFindOptions, DiffOptions, FileMode, Oid, Repository, Tree};

use crate::config::config_home;
use crate::images;
use crate::languages::Languages;
use crate::model::FileStatus;

/// What to compare, mirroring the `git diff` invocations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffSource {
    /// `git diff`
    WorkingTreeVsIndex,
    /// `git diff --staged [<commit>]`, defaulting to `HEAD`.
    Staged(Option<String>),
    /// `git diff <commit>`
    WorkingTreeVsCommit(String),
    /// `git diff <from>..<to>`
    Range { from: String, to: String },
    /// `git diff <from>...<to>`: from their merge base to `<to>`.
    MergeBase { from: String, to: String },
}

impl DiffSource {
    pub fn from_args(staged: bool, revision: Option<&str>) -> Result<Self> {
        match (staged, revision) {
            (false, None) => Ok(Self::WorkingTreeVsIndex),
            (true, None) => Ok(Self::Staged(None)),
            (true, Some(revision)) if !revision.contains("..") => {
                Ok(Self::Staged(Some(revision.to_owned())))
            }
            (false, Some(revision)) => {
                if let Some((from, to)) = revision.split_once("...") {
                    Ok(Self::MergeBase {
                        from: or_head(from),
                        to: or_head(to),
                    })
                } else if let Some((from, to)) = revision.split_once("..") {
                    Ok(Self::Range {
                        from: or_head(from),
                        to: or_head(to),
                    })
                } else {
                    Ok(Self::WorkingTreeVsCommit(revision.to_owned()))
                }
            }
            (true, Some(revision)) => bail!("--staged cannot be combined with a range: {revision}"),
        }
    }
}

fn or_head(revision: &str) -> String {
    if revision.is_empty() {
        "HEAD"
    } else {
        revision
    }
    .to_owned()
}

/// Both sides of one changed path. `None` means the file does not exist on
/// that side.
#[derive(Debug)]
pub struct FileInput {
    pub status: FileStatus,
    pub old_path: Option<String>,
    pub new_path: Option<String>,
    pub old: Option<FileContent>,
    pub new: Option<FileContent>,
    /// Git file modes (`0o100644`), when git told us.
    pub old_mode: Option<u32>,
    pub new_mode: Option<u32>,
    pub languages: Languages,
}

impl FileInput {
    /// A file diffed from its contents alone, each side as (path, bytes).
    pub fn from_contents(
        languages: Languages,
        old: Option<(String, Vec<u8>)>,
        new: Option<(String, Vec<u8>)>,
    ) -> Self {
        let status = match (&old, &new) {
            (None, _) => FileStatus::Added,
            (_, None) => FileStatus::Deleted,
            (Some((old_path, _)), Some((new_path, _))) if old_path != new_path => {
                FileStatus::Renamed
            }
            _ => FileStatus::Modified,
        };
        let side = |side: Option<(String, Vec<u8>)>| {
            side.map(|(path, bytes)| {
                let content = content_of(bytes, Path::new(&path));
                (path, content)
            })
            .unzip()
        };
        let (old_path, old) = side(old);
        let (new_path, new) = side(new);
        Self {
            status,
            old_path,
            new_path,
            old,
            new,
            old_mode: None,
            new_mode: None,
            languages,
        }
    }

    /// The path the file is reported under: the old one only when it was deleted.
    pub(crate) fn path(&self) -> &str {
        self.new_path
            .as_deref()
            .or(self.old_path.as_deref())
            .unwrap_or_default()
    }
}

#[derive(Debug)]
pub enum FileContent {
    Bytes(Vec<u8>),
    /// A binary image (`images::previews` it), kept for its preview.
    Image(Vec<u8>),
    /// A symlink, submodule or other binary file: nothing to diff.
    Opaque,
}

/// The repository containing `directory` and its working directory.
/// Stops libgit2 re-hashing every object it reads, for the whole process.
/// Git does not check what it reads from its own object store either, and
/// the check is most of the time spent reading blobs.
pub fn skip_hash_verification() {
    git2::opts::strict_hash_verification(false);
}

pub(crate) fn open_repository(directory: &Path) -> Result<(Repository, PathBuf)> {
    let repo = Repository::discover(directory).context("not in a git repository")?;
    let workdir = repo
        .workdir()
        .context("bare repositories are not supported")?
        .to_owned();
    Ok((repo, workdir))
}

/// The user's file that the setting `key` names, by default `name` in
/// `$XDG_CONFIG_HOME/git`.
pub(crate) fn user_file(repository: &Repository, key: &str, name: &str) -> Option<PathBuf> {
    repository
        .config()
        .and_then(|config| config.get_path(key))
        .ok()
        .or_else(|| {
            config_home(
                std::env::var_os("XDG_CONFIG_HOME"),
                std::env::var_os("HOME"),
            )
            .map(|directory| directory.join("git").join(name))
        })
}

/// The changed files, and apart from them the unmerged paths: libgit2 has no
/// combined diff to read them by. Their languages come from `languages`, by
/// default the repository's own.
pub fn read_changes(
    directory: &Path,
    source: &DiffSource,
    pathspecs: &[String],
    languages: Option<&Languages>,
) -> Result<(Vec<FileInput>, Vec<String>)> {
    let (repo, workdir) = open_repository(directory)?;
    // Pathspecs are relative to the current directory, libgit2 wants them
    // relative to the repository root.
    let prefix = directory
        .canonicalize()?
        .strip_prefix(workdir.canonicalize()?)
        .map_or_default(Path::to_path_buf);

    let mut options = DiffOptions::new();
    for pathspec in pathspecs {
        options.pathspec(prefix.join(pathspec).to_string_lossy().as_ref());
    }
    let tree_of = |revision: &str| -> Result<Tree<'_>> {
        repo.revparse_single(revision)
            .with_context(|| format!("unknown revision {revision}"))?
            .peel_to_tree()
            .with_context(|| format!("{revision} has no tree"))
    };
    let mut diff: Diff = match source {
        DiffSource::WorkingTreeVsIndex => repo.diff_index_to_workdir(None, Some(&mut options))?,
        DiffSource::Staged(revision) => {
            let tree = match revision {
                Some(revision) => Some(tree_of(revision)?),
                // Unborn HEAD: everything in the index is new.
                None => repo
                    .head()
                    .ok()
                    .map(|head| head.peel_to_tree())
                    .transpose()?,
            };
            repo.diff_tree_to_index(tree.as_ref(), None, Some(&mut options))?
        }
        DiffSource::WorkingTreeVsCommit(revision) => {
            repo.diff_tree_to_workdir_with_index(Some(&tree_of(revision)?), Some(&mut options))?
        }
        DiffSource::Range { from, to } => repo.diff_tree_to_tree(
            Some(&tree_of(from)?),
            Some(&tree_of(to)?),
            Some(&mut options),
        )?,
        DiffSource::MergeBase { from, to } => {
            let commit_of = |revision: &str| -> Result<Oid> {
                Ok(repo
                    .revparse_single(revision)
                    .with_context(|| format!("unknown revision {revision}"))?
                    .peel_to_commit()?
                    .id())
            };
            let base = repo
                .merge_base(commit_of(from)?, commit_of(to)?)
                .with_context(|| format!("{from} and {to} have no merge base"))?;
            repo.diff_tree_to_tree(
                Some(&repo.find_commit(base)?.tree()?),
                Some(&tree_of(to)?),
                Some(&mut options),
            )?
        }
    };
    diff.find_similar(Some(DiffFindOptions::new().renames(true)))?;
    let languages = match languages {
        Some(languages) => languages.clone(),
        None => Languages::of_repository(&repo, workdir.clone()),
    };
    let path_of = |file: &DiffFile| file.path().map(|path| path.to_string_lossy().into_owned());

    let mut inputs = Vec::new();
    let mut unmerged = Vec::new();
    for delta in diff.deltas() {
        let status = match delta.status() {
            Delta::Conflicted => {
                unmerged.extend(path_of(&delta.new_file()).or_else(|| path_of(&delta.old_file())));
                continue;
            }
            Delta::Added => FileStatus::Added,
            Delta::Deleted => FileStatus::Deleted,
            Delta::Renamed => FileStatus::Renamed,
            Delta::Modified | Delta::Typechange => FileStatus::Modified,
            _ => continue,
        };
        let (old_file, new_file) = (delta.old_file(), delta.new_file());
        let old = (status != FileStatus::Added)
            .then(|| read_blob(&repo, &old_file))
            .transpose()?;
        let new = if status == FileStatus::Deleted {
            None
        } else if matches!(
            source,
            DiffSource::WorkingTreeVsIndex | DiffSource::WorkingTreeVsCommit(_)
        ) {
            let path = workdir.join(new_file.path().context("delta without path")?);
            Some(read_disk(&path)?)
        } else {
            Some(read_blob(&repo, &new_file)?)
        };
        inputs.push(FileInput {
            status,
            old_path: old.is_some().then(|| path_of(&old_file)).flatten(),
            new_path: new.is_some().then(|| path_of(&new_file)).flatten(),
            old,
            new,
            old_mode: mode_of(&old_file),
            new_mode: mode_of(&new_file),
            languages: languages.clone(),
        });
    }
    Ok((inputs, unmerged))
}

/// git's own diff of `path` (relative to the repository root) for `source`.
pub(crate) fn git_display(
    directory: &Path,
    source: &DiffSource,
    path: &str,
    color: bool,
) -> Result<String> {
    let (_, workdir) = open_repository(directory)?;
    let mut command = Command::new("git");
    command.args([
        "--no-pager",
        "diff",
        "--no-ext-diff",
        if color {
            "--color=always"
        } else {
            "--color=never"
        },
    ]);
    match source {
        DiffSource::WorkingTreeVsIndex => {}
        DiffSource::Staged(revision) => {
            command.arg("--cached").args(revision);
        }
        DiffSource::WorkingTreeVsCommit(revision) => {
            command.arg(revision);
        }
        DiffSource::Range { from, to } => {
            command.args([from, to]);
        }
        DiffSource::MergeBase { from, to } => {
            command.arg(format!("{from}...{to}"));
        }
    }
    let output = command
        .arg("--")
        .arg(format!(":(literal){path}"))
        .current_dir(workdir)
        .output()
        .context("running git diff")?;
    ensure!(
        output.status.success(),
        "git diff -- {path}: {}",
        String::from_utf8_lossy(&output.stderr).trim_end()
    );
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn mode_of(file: &DiffFile) -> Option<u32> {
    u32::try_from(i32::from(file.mode()))
        .ok()
        .filter(|&mode| mode != 0)
}

fn read_blob(repo: &Repository, file: &DiffFile) -> Result<FileContent> {
    if matches!(file.mode(), FileMode::Link | FileMode::Commit) {
        return Ok(FileContent::Opaque);
    }
    let blob = repo
        .find_blob(file.id())
        .with_context(|| format!("reading blob {}", file.id()))?;
    Ok(content_of(
        blob.content().to_vec(),
        file.path().unwrap_or(Path::new("")),
    ))
}

fn read_disk(path: &Path) -> Result<FileContent> {
    if !std::fs::symlink_metadata(path)?.is_file() {
        return Ok(FileContent::Opaque);
    }
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(content_of(bytes, path))
}

// Same heuristic as git's diff: a NUL in the first 8000 bytes. Both sides
// must agree, so libgit2's looser `Blob::is_binary` isn't used.
fn content_of(bytes: Vec<u8>, path: &Path) -> FileContent {
    if !bytes.iter().take(8000).any(|&byte| byte == 0) {
        FileContent::Bytes(bytes)
    } else if path
        .to_str()
        .is_some_and(|path| images::previews(path, &bytes))
    {
        FileContent::Image(bytes)
    } else {
        FileContent::Opaque
    }
}
