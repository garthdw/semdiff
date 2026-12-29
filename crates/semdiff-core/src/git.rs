pub mod open;

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::convert::Infallible;
use std::ffi::OsString;
use std::io::Read as _;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use gix::bstr::{BStr, BString};
use gix::diff::Rewrites;
use gix::diff::blob::pipeline::{Mode as Conversion, WorktreeRoots};
use gix::diff::rewrites::Tracker;
use gix::diff::rewrites::tracker::{self, ChangeKind};
use gix::filter::plumbing::pipeline::convert::ToGitOutcome;
use gix::hash::Prefix;
use gix::index::entry::{Flags, Mode, Stage};
use gix::object::tree::diff::ChangeDetached;
use gix::object::tree::{EntryKind, EntryMode};
use gix::pathspec::MagicSignature;
use gix::status::Submodule;
use gix::status::index_worktree::Item;
use gix::status::plumbing::index_as_worktree::{Change, EntryStatus};
use gix::status::tree_index::TrackRenames;
use gix::worktree::IndexPersistedOrInMemory;
use gix::worktree::stack::state::attributes::Source;
use gix::{ObjectId, Repository};

use crate::git::open::open_repository;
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
    pub third_version: ReadThirdVersion,
}

/// Reads the third version once a diff needs it, as most have no use for one.
pub type ReadThirdVersion = Box<dyn FnOnce() -> Option<ThirdVersion> + Send>;

/// The version of a partly staged file that one half of its change leaves out:
/// that of `HEAD` for the unstaged half, of the working tree for the staged one.
#[derive(Debug)]
pub enum ThirdVersion {
    Head(String),
    Worktree(String),
}

impl ThirdVersion {
    /// `None` when `old` to `new`, each a path and its blob if git told us, is not
    /// one half of a partly staged file, or its third version can't be read as
    /// text: it only settles which of several entities moved.
    pub fn read(
        repo: &Repository,
        (old_path, old_blob): (&BStr, Option<Prefix>),
        (new_path, new_blob): (&BStr, Option<Prefix>),
    ) -> Option<Self> {
        let index = repo.index_or_empty().ok()?;
        let is_blob = |blob: Option<Prefix>, id: &gix::oid| {
            blob.is_some_and(|prefix| prefix.cmp_oid(id).is_eq())
        };
        let is_in_index = |path: &BStr, blob| {
            index
                .entry_by_path(path)
                .is_some_and(|entry| is_blob(blob, &entry.id))
        };
        let is_staged_half = is_in_index(new_path, new_blob);
        if !is_staged_half && !is_in_index(old_path, old_blob) {
            return None;
        }
        let head = repo
            .find_tree(head_tree(repo).ok()?)
            .ok()?
            .lookup_entry_by_path(gix::path::from_bstr(old_path).ok()?)
            .ok()??;
        // The other half is empty when `HEAD` has what is in the index.
        if is_staged_half != is_blob(old_blob, &head.object_id()) {
            return None;
        }
        if is_staged_half {
            let bytes = read_worktree_file(repo, &gix::path::from_bstr(new_path).ok()?)?;
            String::from_utf8(bytes).ok().map(Self::Worktree)
        } else {
            let bytes = head.object().ok()?.detach().data;
            String::from_utf8(bytes).ok().map(Self::Head)
        }
    }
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
                let Ok(content) = content_of(bytes, Path::new(&path), |bytes| {
                    Ok::<_, Infallible>(ImageSource::memory(bytes.into()))
                });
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
            third_version: Box::new(|| None),
        }
    }

    /// The path the file is reported under: the old one only when it was deleted.
    pub(crate) fn path(&self) -> &str {
        self.new_path
            .as_deref()
            .or(self.old_path.as_deref())
            .unwrap_or_default()
    }

    /// The bytes of the side the file's language is read from: the new one,
    /// or the old one of a deleted file.
    pub(crate) fn head(&self) -> &[u8] {
        fn bytes(content: Option<&FileContent>) -> Option<&[u8]> {
            match content {
                Some(FileContent::Bytes(bytes)) => Some(bytes),
                _ => None,
            }
        }
        bytes(self.new.as_ref())
            .or_else(|| bytes(self.old.as_ref()))
            .unwrap_or_default()
    }
}

#[derive(Debug)]
pub enum FileContent {
    Bytes(Vec<u8>),
    /// A binary image (`images::previews` it), read again for its preview.
    Image(ImageSource),
    /// A symlink, submodule or other binary file: nothing to diff.
    Opaque,
}

/// Where a side of an image is read when it is rendered: a diff holds every
/// changed file until then, and `--json` never renders one.
#[derive(Clone)]
pub struct ImageSource(Origin);

#[derive(Clone)]
enum Origin {
    Blob {
        repository: Arc<gix::ThreadSafeRepository>,
        id: ObjectId,
    },
    /// A file of the working tree, and the id of what git would store for it.
    File { path: PathBuf, id: ObjectId },
    /// Bytes held anyway: an SVG's text, or the one file of an input that
    /// renders it as soon as it is read.
    Memory(Arc<[u8]>),
}

impl ImageSource {
    pub(crate) fn memory(bytes: Arc<[u8]>) -> Self {
        Self(Origin::Memory(bytes))
    }

    pub fn read(&self) -> Result<Cow<'_, [u8]>> {
        Ok(match &self.0 {
            Origin::Blob { repository, id } => Cow::Owned(
                repository
                    .to_thread_local()
                    .find_blob(*id)
                    .with_context(|| format!("reading blob {id}"))?
                    .take_data(),
            ),
            Origin::File { path, .. } => Cow::Owned(
                std::fs::read(path).with_context(|| format!("reading {}", path.display()))?,
            ),
            Origin::Memory(bytes) => Cow::Borrowed(bytes),
        })
    }

    /// git's id of the bytes, when they came from a repository.
    fn id(&self) -> Option<ObjectId> {
        match &self.0 {
            Origin::Blob { id, .. } | Origin::File { id, .. } => Some(*id),
            Origin::Memory(_) => None,
        }
    }
}

impl std::fmt::Debug for ImageSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            Origin::Blob { id, .. } => write!(formatter, "Blob({id})"),
            Origin::File { path, .. } => write!(formatter, "File({})", path.display()),
            Origin::Memory(bytes) => write!(formatter, "Memory({} bytes)", bytes.len()),
        }
    }
}

/// `$XDG_CONFIG_HOME` (an empty one counts as unset), else `~/.config`.
pub fn config_home(xdg_config_home: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    xdg_config_home
        .filter(|directory| !directory.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.map(|home| PathBuf::from(home).join(".config")))
}

/// Reads files of the working tree as git would store them: with the line
/// endings, encoding and clean filters that the configuration and the
/// attributes ask for.
pub struct WorktreeReader<'repo> {
    filters: gix::filter::Pipeline<'repo>,
    /// Whether git converts CRLF can depend on what the index holds.
    index: IndexPersistedOrInMemory,
}

impl<'repo> WorktreeReader<'repo> {
    pub fn new(repo: &'repo Repository) -> Result<Self> {
        let (filters, index) = repo.filter_pipeline(None)?;
        Ok(Self { filters, index })
    }

    /// `path` is relative to the top of the working tree, `file` its place on disk.
    pub fn read(&mut self, path: &Path, file: &Path) -> Result<Vec<u8>> {
        let mut read = || -> Result<Vec<u8>> {
            let mut bytes = Vec::new();
            match self
                .filters
                .convert_to_git(std::fs::File::open(file)?, path, &self.index)?
            {
                ToGitOutcome::Unchanged(mut source) => source.read_to_end(&mut bytes)?,
                ToGitOutcome::Process(mut output) => output.read_to_end(&mut bytes)?,
                ToGitOutcome::Buffer(converted) => return Ok(converted.to_vec()),
            };
            Ok(bytes)
        };
        read().with_context(|| format!("reading {}", file.display()))
    }
}

/// One file of the working tree as git would store it; `path` is relative to its
/// top.
pub fn read_worktree_file(repo: &Repository, path: &Path) -> Option<Vec<u8>> {
    let file = repo.workdir()?.join(path);
    WorktreeReader::new(repo).ok()?.read(path, &file).ok()
}

/// gix opens a repository with reftables but cannot read them. Only git can
/// tell what a revision names there.
fn has_readable_refs(repo: &Repository) -> bool {
    let storage = repo.config_snapshot().string("extensions.refStorage");
    storage.is_none_or(|storage| storage == "files")
}

/// Whether gix can compare the working tree: it reads the HEAD of the
/// repository and of each submodule to do so.
pub fn has_readable_worktree(repo: &Repository) -> Result<bool> {
    Ok(has_readable_refs(repo)
        && repo
            .submodules()?
            .into_iter()
            .flatten()
            // gix names a submodule that does not open in its own error.
            .filter_map(|module| module.open().ok().flatten())
            .all(|module| has_readable_refs(&module)))
}

/// git at the top of the working tree, leaving the index as it is.
pub fn git_command(repo: &Repository) -> Result<Command> {
    let mut command = Command::new("git");
    command
        .arg("--no-optional-locks")
        .current_dir(repo.workdir().context("bare repositories have no files")?);
    Ok(command)
}

pub fn output_of(mut command: Command) -> Result<Vec<u8>> {
    let output = command
        .output()
        .context("running git, which repositories with reftables need")?;
    ensure!(
        output.status.success(),
        "{command:?}: {}",
        String::from_utf8_lossy(&output.stderr).trim_end()
    );
    Ok(output.stdout)
}

/// The object that `revision` names, `None` if git knows no such revision.
fn ask_git_for(repo: &Repository, revision: &str) -> Result<Option<ObjectId>> {
    let mut command = git_command(repo)?;
    // `--revs-only` leaves out, without an error, what is not a revision.
    command
        .args(["rev-parse", "--revs-only", "--end-of-options"])
        .arg(revision);
    let output = output_of(command)?;
    Ok(match output.trim_ascii() {
        [] => None,
        id => Some(ObjectId::from_hex(id)?),
    })
}

fn resolve(repo: &Repository, revision: &str) -> Result<ObjectId> {
    let unknown = || format!("unknown revision {revision}");
    if has_readable_refs(repo) {
        Ok(repo
            .rev_parse_single(revision)
            .with_context(unknown)?
            .detach())
    } else {
        ask_git_for(repo, revision)?.with_context(unknown)
    }
}

fn object_of<'repo>(repo: &'repo Repository, revision: &str) -> Result<gix::Object<'repo>> {
    Ok(repo.find_object(resolve(repo, revision)?)?)
}

fn tree_of(repo: &Repository, revision: &str) -> Result<ObjectId> {
    Ok(object_of(repo, revision)?
        .peel_to_tree()
        .with_context(|| format!("{revision} has no tree"))?
        .id)
}

/// The tree of the commit that `source` ends at, `None` when it ends at the
/// index or the working tree.
pub fn end_tree(repo: &Repository, source: &DiffSource) -> Result<Option<ObjectId>> {
    match source {
        DiffSource::Range { to, .. } | DiffSource::MergeBase { to, .. } => {
            tree_of(repo, to).map(Some)
        }
        DiffSource::WorkingTreeVsIndex
        | DiffSource::Staged(_)
        | DiffSource::WorkingTreeVsCommit(_) => Ok(None),
    }
}

/// The blob of each regular file in `tree`, by path.
pub fn blobs_of(repo: &Repository, tree: ObjectId) -> Result<BTreeMap<String, ObjectId>> {
    Ok(repo
        .find_tree(tree)?
        .traverse()
        .breadthfirst
        .files()?
        .into_iter()
        .filter(|entry| entry.mode.is_blob())
        .map(|entry| (entry.filepath.to_string(), entry.oid))
        .collect())
}

/// The commit that is checked out, `None` before the first one.
pub fn head(repo: &Repository) -> Result<Option<ObjectId>> {
    if has_readable_refs(repo) {
        Ok(repo.head()?.id().map(gix::Id::detach))
    } else {
        ask_git_for(repo, "HEAD")
    }
}

/// The tree of `head`, empty before the first commit.
pub(crate) fn head_tree(repo: &Repository) -> Result<ObjectId> {
    Ok(match head(repo)? {
        Some(commit) => repo.find_commit(commit)?.tree_id()?.detach(),
        None => ObjectId::empty_tree(repo.object_hash()),
    })
}

/// What git has of a path on one side of a change.
#[derive(Clone, Copy)]
struct SideEntry {
    mode: EntryMode,
    /// `None` for a file that only the working tree has.
    id: Option<ObjectId>,
}

impl SideEntry {
    fn new(mode: Mode, id: Option<ObjectId>) -> Option<Self> {
        Some(Self {
            mode: mode.to_tree_entry_mode()?,
            id,
        })
    }
}

#[derive(Clone)]
struct PathChange {
    old: Option<SideEntry>,
    new: Option<SideEntry>,
}

impl PathChange {
    /// The side that `Tracker` is told of.
    fn tracked(&self) -> Option<&SideEntry> {
        self.old.as_ref().or(self.new.as_ref())
    }
}

impl tracker::Change for PathChange {
    fn id(&self) -> Option<&gix::hash::oid> {
        self.tracked()?.id.as_deref()
    }

    fn kind(&self) -> ChangeKind {
        match (&self.old, &self.new) {
            (None, _) => ChangeKind::Addition,
            (_, None) => ChangeKind::Deletion,
            _ => ChangeKind::Modification,
        }
    }

    fn entry_mode(&self) -> EntryMode {
        self.tracked()
            .map_or(EntryKind::Blob.into(), |side| side.mode)
    }
}

type Changes = BTreeMap<BString, PathChange>;

/// What `git diff --raw` lists, for a working tree that gix cannot compare.
fn ask_git_for_changes(repo: &Repository, tree: Option<ObjectId>) -> Result<Changes> {
    let mut command = git_command(repo)?;
    command.args(["diff", "--raw", "-z", "--no-abbrev", "--no-renames"]);
    command.args(tree.map(|tree| tree.to_string())).arg("--");
    let output = output_of(command)?;
    // `:<old mode> <new mode> <old id> <new id> <status>`, then the path.
    let mut fields = output.split(|&byte| byte == 0);
    let mut changes = Changes::new();
    while let (Some(header), Some(path)) = (fields.next(), fields.next()) {
        let header = std::str::from_utf8(header)?;
        let mut columns = header.trim_start_matches(':').split(' ');
        let mut column = || {
            columns
                .next()
                .context("a line of git diff --raw is too short")
        };
        let mut mode = || anyhow::Ok(Mode::from_bits_retain(u32::from_str_radix(column()?, 8)?));
        let (old_mode, new_mode) = (mode()?, mode()?);
        let old_id = ObjectId::from_hex(column()?.as_bytes())?;
        // An unmerged path has no modes: the index names those.
        changes.insert(
            path.into(),
            PathChange {
                old: SideEntry::new(old_mode, Some(old_id)),
                new: SideEntry::new(new_mode, None),
            },
        );
    }
    Ok(changes)
}

/// A changed path, or two for a rename.
struct Delta {
    old: Option<(BString, SideEntry)>,
    new: Option<(BString, SideEntry)>,
}

/// `pathspecs`, relative to `directory`, as ones relative to the top of the
/// working tree: gix takes them as relative to the current directory.
fn rooted(
    repo: &Repository,
    directory: &Path,
    workdir: &Path,
    pathspecs: &[String],
) -> Result<Vec<BString>> {
    let directory = directory.canonicalize()?;
    let root = workdir.canonicalize()?;
    let prefix = directory.strip_prefix(&root).unwrap_or(Path::new(""));
    let defaults = repo.pathspec_defaults()?;
    pathspecs
        .iter()
        .map(|pathspec| {
            let mut pattern = gix::pathspec::parse(pathspec.as_bytes(), defaults)
                .and_then(|mut pattern| pattern.normalize(prefix, &root).cloned())
                .with_context(|| format!("pathspec {pathspec}"))?;
            pattern.signature |= MagicSignature::TOP;
            Ok(pattern.to_bstring())
        })
        .collect()
}

fn tree_changes(repo: &Repository, old: ObjectId, new: ObjectId) -> Result<Changes> {
    let mut options = gix::diff::Options::default();
    options.track_path().track_rewrites(None);
    let (old, new) = (repo.find_tree(old)?, repo.find_tree(new)?);
    let side = |mode, id| Some(SideEntry { mode, id: Some(id) });
    Ok(repo
        .diff_tree_to_tree(&old, &new, options)?
        .into_iter()
        .filter(|change| !change.entry_mode().is_tree())
        .filter_map(|change| {
            Some(match change {
                ChangeDetached::Addition {
                    location,
                    entry_mode,
                    id,
                    ..
                } => (
                    location,
                    PathChange {
                        old: None,
                        new: side(entry_mode, id),
                    },
                ),
                ChangeDetached::Deletion {
                    location,
                    entry_mode,
                    id,
                    ..
                } => (
                    location,
                    PathChange {
                        old: side(entry_mode, id),
                        new: None,
                    },
                ),
                ChangeDetached::Modification {
                    location,
                    previous_entry_mode,
                    previous_id,
                    entry_mode,
                    id,
                } => (
                    location,
                    PathChange {
                        old: side(previous_entry_mode, previous_id),
                        new: side(entry_mode, id),
                    },
                ),
                ChangeDetached::Rewrite { .. } => return None,
            })
        })
        .collect())
}

fn staged_change(change: &gix::diff::index::ChangeRef) -> (BString, PathChange) {
    let side = |(_, _, mode, id): (&BStr, usize, Mode, &gix::hash::oid)| {
        SideEntry::new(mode, Some(id.to_owned()))
    };
    (
        change.location().to_owned(),
        PathChange {
            old: change.lhs_fields().and_then(side),
            new: change.rhs_fields().and_then(side),
        },
    )
}

/// `None` for what git does not list: an unmerged path (the index names
/// those) or a file that only looked changed.
fn unstaged_change(item: Item) -> Option<(BString, PathChange)> {
    let Item::Modification {
        entry,
        rela_path,
        status,
        ..
    } = item
    else {
        return None;
    };
    let mut old = SideEntry::new(entry.mode, Some(entry.id));
    let new_mode = match status {
        EntryStatus::Change(Change::Removed) => None,
        EntryStatus::Change(Change::Type { worktree_mode }) => Some(worktree_mode),
        EntryStatus::Change(Change::Modification {
            executable_bit_changed: true,
            ..
        }) if entry.mode == Mode::FILE => Some(Mode::FILE_EXECUTABLE),
        EntryStatus::Change(Change::Modification {
            executable_bit_changed: true,
            ..
        }) => Some(Mode::FILE),
        EntryStatus::Change(Change::Modification { .. }) => Some(entry.mode),
        EntryStatus::Change(Change::SubmoduleModification(status)) => {
            let untracked = |item: &gix::status::Item| {
                matches!(
                    item,
                    gix::status::Item::IndexWorktree(Item::DirectoryContents { .. })
                )
            };
            // Unlike `git status`, `git diff` ignores untracked files in one.
            if status.checked_out_head_id == status.index_id
                && status.changes.iter().flatten().all(untracked)
            {
                return None;
            }
            Some(entry.mode)
        }
        EntryStatus::IntentToAdd => {
            old = None;
            Some(entry.mode)
        }
        EntryStatus::Conflict { .. } | EntryStatus::NeedsUpdate(_) => return None,
    };
    let new = new_mode.and_then(|mode| SideEntry::new(mode, None));
    Some((rela_path, PathChange { old, new }))
}

/// The changes from `tree` (by default the index) to the working tree, of
/// the files that the index has.
fn worktree_changes(
    repo: &Repository,
    tree: Option<ObjectId>,
    pathspecs: Vec<BString>,
) -> Result<Changes> {
    if !has_readable_worktree(repo)? {
        return ask_git_for_changes(repo, tree);
    }
    let status = repo
        .status(gix::progress::Discard)?
        .index_worktree_submodules(Submodule::AsConfigured { check_dirty: false })
        .index_worktree_rewrites(None)
        .index_worktree_options_mut(|options| options.dirwalk_options = None)
        .tree_index_track_renames(TrackRenames::Disabled);
    let mut changes = Changes::new();
    let mut unstaged = Vec::new();
    if let Some(tree) = tree {
        for item in status.head_tree(tree).into_iter(pathspecs)? {
            match item? {
                gix::status::Item::TreeIndex(change) => changes.extend([staged_change(&change)]),
                gix::status::Item::IndexWorktree(item) => {
                    unstaged.extend(unstaged_change(item));
                }
            }
        }
    } else {
        for item in status.into_index_worktree_iter(pathspecs)? {
            unstaged.extend(unstaged_change(item?));
        }
    }
    for (path, change) in unstaged {
        match changes.entry(path) {
            Entry::Occupied(mut staged) => staged.get_mut().new = change.new,
            Entry::Vacant(entry) => {
                entry.insert(change);
            }
        }
    }
    Ok(changes)
}

/// Pairs deleted files with new ones like them, in the order of the paths.
fn with_renames(
    repo: &Repository,
    worktree: Option<&Path>,
    changes: Changes,
) -> Result<Vec<Delta>> {
    let delta = |path: &BStr, change: PathChange| Delta {
        old: change.old.map(|side| (path.to_owned(), side)),
        new: change.new.map(|side| (path.to_owned(), side)),
    };
    let has = |kind| {
        changes
            .values()
            .any(|change| tracker::Change::kind(change) == kind)
    };
    if !(has(ChangeKind::Addition) && has(ChangeKind::Deletion)) {
        return Ok(changes
            .into_iter()
            .map(|(path, change)| delta(path.as_ref(), change))
            .collect());
    }
    let mut deltas = Vec::new();
    let mut tracker = Tracker::new(Rewrites {
        track_empty: true,
        ..Rewrites::default()
    });
    for (path, change) in changes {
        if let Some(change) = tracker.try_push_change(change, path.as_ref()) {
            deltas.push(delta(path.as_ref(), change));
        }
    }
    let mut contents = repo.diff_resource_cache(
        Conversion::ToGit,
        WorktreeRoots {
            old_root: None,
            new_root: worktree.map(Path::to_owned),
        },
    )?;
    tracker.emit(
        |destination, source| {
            let mut delta = delta(destination.location, destination.change);
            if let Some(source) = source {
                delta.old = source
                    .change
                    .old
                    .map(|side| (source.location.to_owned(), side));
            }
            deltas.push(delta);
            ControlFlow::Continue(())
        },
        &mut contents,
        &repo.objects,
        |_| Ok::<_, Infallible>(()),
        tracker::Context::default(),
    )?;
    deltas.sort_by(|left, right| {
        let path = |delta: &Delta| {
            let side = delta.new.as_ref().or(delta.old.as_ref());
            side.map(|(path, _)| path.clone())
        };
        path(left).cmp(&path(right))
    });
    Ok(deltas)
}

/// The changed files, and apart from them the unmerged paths, which have no
/// two sides to compare. Their languages come from `languages`, by default
/// the repository's own.
pub fn read_changes(
    languages: &Languages,
    directory: &Path,
    source: &DiffSource,
    pathspecs: &[String],
) -> Result<(Vec<FileInput>, Vec<String>)> {
    let (repo, workdir) = open_repository(directory)?;
    read_changes_in(&repo, &workdir, languages, directory, source, pathspecs)
}

pub(crate) fn read_changes_in(
    repo: &Repository,
    workdir: &Path,
    languages: &Languages,
    directory: &Path,
    source: &DiffSource,
    pathspecs: &[String],
) -> Result<(Vec<FileInput>, Vec<String>)> {
    let pathspecs = rooted(repo, directory, workdir, pathspecs)?;
    let index = repo.index_or_empty()?;
    let mut selected = repo.pathspec(false, &pathspecs, false, &index, Source::IdMapping)?;

    let worktree = matches!(
        source,
        DiffSource::WorkingTreeVsIndex | DiffSource::WorkingTreeVsCommit(_)
    )
    .then_some(workdir);
    let mut changes = match source {
        DiffSource::WorkingTreeVsIndex => worktree_changes(repo, None, pathspecs)?,
        DiffSource::WorkingTreeVsCommit(revision) => {
            worktree_changes(repo, Some(tree_of(repo, revision)?), pathspecs)?
        }
        DiffSource::Staged(revision) => {
            let tree = match revision {
                Some(revision) => tree_of(repo, revision)?,
                // Unborn HEAD: everything in the index is new.
                None => head_tree(repo)?,
            };
            let mut changes = Changes::new();
            repo.tree_index_status(
                &tree,
                &index,
                Some(&mut selected),
                TrackRenames::Disabled,
                |change, _, _| {
                    changes.extend([staged_change(&change)]);
                    Ok(ControlFlow::Continue(()))
                },
            )?;
            changes
        }
        DiffSource::Range { from, to } => {
            tree_changes(repo, tree_of(repo, from)?, tree_of(repo, to)?)?
        }
        DiffSource::MergeBase { from, to } => {
            let commit_of = |revision: &str| -> Result<ObjectId> {
                Ok(object_of(repo, revision)?.peel_to_commit()?.id)
            };
            let base = repo
                .merge_base(commit_of(from)?, commit_of(to)?)?
                .with_context(|| format!("{from} and {to} have no merge base"))?;
            let base = repo.find_commit(base)?.tree_id()?.detach();
            tree_changes(repo, base, tree_of(repo, to)?)?
        }
    };
    changes.retain(|path, change| {
        // Neither side has a file staged as new, then deleted.
        change.tracked().is_some() && selected.is_included(path.as_ref() as &BStr, Some(false))
    });

    let mut unmerged = Vec::new();
    if !matches!(
        source,
        DiffSource::Range { .. } | DiffSource::MergeBase { .. }
    ) {
        for entry in index.entries() {
            let path = entry.path(&index);
            if entry.stage() != Stage::Unconflicted && selected.is_included(path, Some(false)) {
                changes.remove(path);
                unmerged.push(path.to_string());
            }
        }
        unmerged.dedup();
    }

    let languages = languages.in_repository(repo, workdir);
    let shared = Arc::new(repo.clone().into_sync());
    let mut worktree_files = worktree
        .map(|root| anyhow::Ok((root, WorktreeReader::new(repo)?)))
        .transpose()?;
    let mut inputs: Vec<FileInput> = with_renames(repo, worktree, changes)?
        .into_iter()
        .map(|Delta { old, new }| {
            let status = match (&old, &new) {
                (None, _) => FileStatus::Added,
                (_, None) => FileStatus::Deleted,
                (Some((old, _)), Some((new, _))) if old != new => FileStatus::Renamed,
                _ => FileStatus::Modified,
            };
            let mode_of =
                |side: &Option<(BString, SideEntry)>| Some(side.as_ref()?.1.mode.value().into());
            let path_of = |side: &Option<(BString, SideEntry)>| Some(side.as_ref()?.0.to_string());
            let sides = old.clone().zip(new.clone());
            let repository = Arc::clone(&shared);
            let read_third_version = move || {
                let ((old_path, old), (new_path, new)) = sides?;
                ThirdVersion::read(
                    &repository.to_thread_local(),
                    (old_path.as_ref(), old.id.map(Prefix::from)),
                    (new_path.as_ref(), new.id.map(Prefix::from)),
                )
            };
            Ok(FileInput {
                status,
                old_path: path_of(&old),
                new_path: path_of(&new),
                old_mode: mode_of(&old),
                new_mode: mode_of(&new),
                old: old
                    .map(|(path, side)| read_blob(repo, &shared, path.as_ref(), &side))
                    .transpose()?,
                new: new
                    .map(|(path, side)| match &mut worktree_files {
                        Some((root, reader)) => {
                            read_disk(repo, reader, root, &gix::path::from_bstr(path)?)
                        }
                        None => read_blob(repo, &shared, path.as_ref(), &side),
                    })
                    .transpose()?,
                languages: languages.clone(),
                third_version: Box::new(read_third_version),
            })
        })
        .collect::<Result<_>>()?;
    // A change staged, then undone in the working tree, is none against HEAD.
    inputs.retain(|input| {
        use FileContent::{Bytes, Image};

        let same_content = match (&input.old, &input.new) {
            (Some(Bytes(old)), Some(Bytes(new))) => old == new,
            (Some(Image(old)), Some(Image(new))) => old.id().is_some() && old.id() == new.id(),
            _ => false,
        };
        !same_content || input.old_path != input.new_path || input.old_mode != input.new_mode
    });
    Ok((inputs, unmerged))
}

/// One side of a file, as the index holds it or is to hold it.
#[derive(Clone, Copy)]
pub(crate) struct FileSide<'a> {
    pub path: &'a str,
    pub text: Option<&'a str>,
    pub mode: Option<u32>,
}

/// Puts `result` in the index in place of `base`: what `git apply --cached`
/// does with the patch from one to the other. gix can't write a V4 index or
/// resolve-undo data, so those go to `git apply --cached` with `patch`.
pub(crate) fn write_index(
    repo: &Repository,
    base: FileSide,
    result: FileSide,
    patch: impl FnOnce() -> Result<String>,
) -> Result<()> {
    let config = repo.config_snapshot();
    // `core.sharedRepository`, read as gix reads it for the files it writes
    // itself: it doesn't expose it.
    let shared_repository = config
        .plumbing()
        .sections_by_name_and_filter("core", gix::config::section::is_trusted)
        .and_then(|sections| {
            sections
                .filter(|section| section.header().subsection_name().is_none())
                .filter_map(|section| section.value_implicit("sharedRepository"))
                .last()
        })
        .map(|value| gix::config::tree::Core::SHARED_REPOSITORY.try_into_shared_repository(value))
        .transpose()?
        .unwrap_or_default();
    // Like git, lock before reading, so the check below still holds when
    // the index is written.
    let lock = gix::lock::File::acquire_to_update_resource(
        repo.index_path(),
        gix::lock::acquire::Fail::Immediately,
        None,
        shared_repository,
    )
    .with_context(|| format!("locking {}", repo.index_path().display()))?;
    let mut index = repo.open_index()?;
    if index.version() == gix::index::Version::V4 || index.resolve_undo().is_some() {
        drop(lock);
        return apply_cached(repo, &patch()?);
    }
    let blob_id = |text: &str| {
        gix::objs::compute_hash(repo.object_hash(), gix::objs::Kind::Blob, text.as_bytes())
    };
    // An intent-to-add entry stands for a file the index doesn't hold yet.
    let held = |path: &str| {
        index
            .entry_by_path_and_stage(BStr::new(path), Stage::Unconflicted)
            .filter(|entry| !entry.flags.contains(Flags::INTENT_TO_ADD))
            .map(|entry| entry.id)
    };
    // `git apply --cached` refuses when its context no longer matches.
    ensure!(
        held(base.path) == base.text.map(blob_id).transpose()?,
        "{} changed in the index since semdiff read it",
        base.path
    );
    ensure!(
        result.path == base.path || held(result.path).is_none(),
        "{} already exists in the index",
        result.path
    );
    index.remove_entries(|_, path, _| path == base.path || path == result.path);
    if let Some(text) = result.text {
        let id = repo.write_blob(text.as_bytes())?.detach();
        index.dangerously_push_entry(
            gix::index::entry::Stat::default(),
            id,
            Flags::empty(),
            Mode::from_bits_retain(result.mode.unwrap_or(0o100644)),
            BStr::new(result.path),
        );
        index.sort_entries();
    }
    let options = gix::index::write::Options {
        // git's `feature.manyFiles` implies `index.skipHash`; gix's doesn't.
        skip_hash: config
            .boolean("index.skipHash")
            .or_else(|| config.boolean("feature.manyFiles"))
            .unwrap_or_default(),
        ..Default::default()
    };
    let mut out = std::io::BufWriter::new(lock);
    index.write_to(&mut out, options)?;
    out.into_inner()
        .map_err(std::io::IntoInnerError::into_error)?
        .commit()
        .map_err(|error| error.error)?;
    Ok(())
}

fn apply_cached(repo: &Repository, patch: &str) -> Result<()> {
    use std::io::Write as _;
    use std::process::Stdio;

    let mut child = git_command(repo)?
        .args(["apply", "--cached"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running git apply --cached")?;
    child
        .stdin
        .take()
        .context("git apply --cached has no stdin")?
        .write_all(patch.as_bytes())?;
    let output = child.wait_with_output()?;
    ensure!(
        output.status.success(),
        "git apply --cached: {}",
        String::from_utf8_lossy(&output.stderr).trim_end()
    );
    Ok(())
}

/// git's own diff of `path` (relative to the repository root) for `source`.
pub fn git_display(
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

fn read_blob(
    repo: &Repository,
    shared: &Arc<gix::ThreadSafeRepository>,
    path: &BStr,
    side: &SideEntry,
) -> Result<FileContent> {
    if !side.mode.is_blob() {
        return Ok(FileContent::Opaque);
    }
    let id = side.id.context("a file that git has no blob of")?;
    let blob = repo
        .find_blob(id)
        .with_context(|| format!("reading blob {id}"))?
        .take_data();
    content_of(blob, &gix::path::from_bstr(path)?, |_| {
        Ok(ImageSource(Origin::Blob {
            repository: Arc::clone(shared),
            id,
        }))
    })
}

fn read_disk(
    repo: &Repository,
    reader: &mut WorktreeReader,
    root: &Path,
    path: &Path,
) -> Result<FileContent> {
    let file = root.join(path);
    if !std::fs::symlink_metadata(&file)?.is_file() {
        return Ok(FileContent::Opaque);
    }
    content_of(reader.read(path, &file)?, path, |bytes| {
        let id = gix::objs::compute_hash(repo.object_hash(), gix::objs::Kind::Blob, &bytes)?;
        Ok(ImageSource(Origin::File { path: file, id }))
    })
}

/// Text unless a NUL is in the first 8000 bytes, as git's diff decides. An
/// image keeps only the `image` its bytes are read from again.
fn content_of<E>(
    bytes: Vec<u8>,
    path: &Path,
    image: impl FnOnce(Vec<u8>) -> Result<ImageSource, E>,
) -> Result<FileContent, E> {
    Ok(if !bytes.iter().take(8000).any(|&byte| byte == 0) {
        FileContent::Bytes(bytes)
    } else if path
        .to_str()
        .is_some_and(|path| images::previews(path, &bytes))
    {
        FileContent::Image(image(bytes)?)
    } else {
        FileContent::Opaque
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(directory: &Path, args: &[&str]) -> Result<()> {
        let status = Command::new("git")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .args(args)
            .current_dir(directory)
            .status()?;
        ensure!(status.success(), "git {args:?}");
        Ok(())
    }

    /// As `git apply --cached` refuses a patch whose context no longer
    /// matches the index.
    #[test]
    fn write_index_refuses_an_index_that_moved() -> Result<()> {
        let directory = tempfile::TempDir::new()?;
        let directory = directory.path();
        git(directory, &["init", "-q"])?;
        std::fs::write(directory.join("file.txt"), "now\n")?;
        git(directory, &["add", "file.txt"])?;
        let side = |text| FileSide {
            path: "file.txt",
            text: Some(text),
            mode: Some(0o100644),
        };
        let (repo, _) = open_repository(directory)?;
        let error = write_index(&repo, side("then\n"), side("next\n"), || {
            bail!("no fallback")
        })
        .err()
        .context("wrote over an index that moved")?;
        ensure!(
            error.to_string().contains("changed in the index"),
            "{error:#}"
        );
        Ok(())
    }
}
