//! Inputs from outside a repository walk: git's own plumbing
//! (`GIT_EXTERNAL_DIFF` calls, unified diffs piped to a pager) and a file's
//! two versions given as JSON.

use std::collections::VecDeque;
use std::iter::Peekable;
use std::path::Path;
use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread;

use anyhow::{Context, Result, ensure};
use gix::hash::Prefix;
use gix::{Repository, ThreadSafeRepository};
use serde::Deserialize;

use crate::render::align::{Hunk, HunkFile, HunkLine, Origin};
use crate::render::{Item, ItemWriter, RenderOptions, Renderer, render_items};
use crate::render_contents;
use semdiff_core::git::open::open_repository;
use semdiff_core::git::{FileInput, ThirdVersion, read_worktree_file};
use semdiff_core::model::FileStatus;
use semdiff_core::parallel::worker_limit;
use semdiff_core::report::FileChange;
use semdiff_core::{Languages, diff_input, reads_contents};

/// One call of `GIT_EXTERNAL_DIFF`: `path old-file old-hex old-mode new-file
/// new-hex new-mode`, plus `new-path rename-metadata` for a rename. A side
/// that does not exist is `/dev/null`, with hash `.` and mode `.`. An unmerged
/// path comes alone.
#[derive(Debug, PartialEq, Eq)]
pub enum ExternalDiff {
    Change {
        path: String,
        old_file: String,
        old_id: String,
        new_file: String,
        new_id: String,
        new_path: Option<String>,
    },
    Unmerged(String),
}

impl ExternalDiff {
    /// `None` unless `args` look like git's call: 7 or 9 arguments whose
    /// hashes are hex and whose modes are octal (both may be `.`).
    pub fn parse(args: &[String]) -> Option<Self> {
        let is_hex = |text: &str| {
            text == "."
                || ((7..=64).contains(&text.len()) && text.chars().all(|c| c.is_ascii_hexdigit()))
        };
        let is_mode = |text: &str| {
            text == "." || (text.len() == 6 && text.chars().all(|c| ('0'..='7').contains(&c)))
        };
        let [
            path,
            old_file,
            old_hex,
            old_mode,
            new_file,
            new_hex,
            new_mode,
            rest @ ..,
        ] = args
        else {
            return None;
        };
        let new_path = match rest {
            [] => None,
            [new_path, _rename_metadata] => Some(new_path.clone()),
            _ => return None,
        };
        (is_hex(old_hex) && is_hex(new_hex) && is_mode(old_mode) && is_mode(new_mode)).then(|| {
            Self::Change {
                path: path.clone(),
                old_file: old_file.clone(),
                old_id: old_hex.clone(),
                new_file: new_file.clone(),
                new_id: new_hex.clone(),
                new_path,
            }
        })
    }

    /// Renders the change, its languages by the attributes of the repository
    /// containing `directory`, which git runs an external diff in.
    pub fn render(
        &self,
        languages: &Languages,
        directory: &Path,
        options: &RenderOptions,
    ) -> Result<String> {
        let (path, old_file, old_id, new_file, new_id, new_path) = match self {
            Self::Change {
                path,
                old_file,
                old_id,
                new_file,
                new_id,
                new_path,
            } => (path, old_file, old_id, new_file, new_id, new_path),
            // What git prints for it without an external diff.
            Self::Unmerged(path) => return Ok(format!("* Unmerged path {path}\n")),
        };
        let read = |file: &str, path: &str| -> Result<Option<(String, Vec<u8>)>> {
            if file == "/dev/null" {
                return Ok(None);
            }
            let bytes = std::fs::read(file).with_context(|| format!("reading {file}"))?;
            Ok(Some((path.to_owned(), bytes)))
        };
        let new_path = new_path.as_ref().unwrap_or(path);
        let repository = open_repository(directory).ok();
        let change = diff_blobs(
            repository.as_ref().map(|(repository, _)| repository),
            &languages.in_directory(directory),
            (read(old_file, path)?, old_id),
            (read(new_file, new_path)?, new_id),
        );
        Ok(render_items([Item::File(&change)], options, false))
    }
}

/// A file's two versions as one JSON object, from a caller that has the texts
/// rather than files: `null` is a side that does not exist.
#[derive(Debug, Deserialize)]
pub struct ContentsDiff {
    path: String,
    // Without these a misspelt or forgotten side would read as an absent file.
    #[serde(deserialize_with = "Option::deserialize")]
    old: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    new: Option<String>,
}

impl ContentsDiff {
    pub fn parse(json: &str) -> Result<Self> {
        let diff: Self = serde_json::from_str(json)
            .context(r#"expected {"path": string, "old": string | null, "new": string | null}"#)?;
        ensure!(
            diff.old.is_some() || diff.new.is_some(),
            "old and new cannot both be null"
        );
        Ok(diff)
    }

    /// Renders the change, its path relative to the root of the repository
    /// containing `directory`, whose attributes choose its language.
    pub fn render(
        self,
        languages: &Languages,
        directory: &Path,
        options: &RenderOptions,
    ) -> String {
        let side = |text: Option<String>| text.map(|text| (self.path.clone(), text.into_bytes()));
        render_contents(
            &languages.in_directory(directory),
            side(self.old),
            side(self.new),
            options,
        )
    }
}

/// Renders the file diffs in a unified diff (`git diff`, `git show`) with
/// both sides read from the repository containing `directory`. Everything
/// that is not a file diff passes through unchanged, in order.
pub fn render_patch_stream(
    languages: &Languages,
    directory: &Path,
    input: &str,
    options: &RenderOptions,
) -> String {
    let (repository, repository_languages) = open_repository(directory)
        .map(|(repository, root)| {
            let languages = languages.in_repository(&repository, &root);
            (repository.into_sync(), languages)
        })
        .ok()
        .unzip();
    let languages = repository_languages.as_ref().unwrap_or(languages);
    let paths = input
        .lines()
        .filter(|line| line.starts_with("diff --git "))
        .nth(1)
        .is_some();
    let mut writer = ItemWriter::new(options, paths);
    let renderer = Renderer::new(options, paths);
    split_stream(
        repository.as_ref(),
        languages,
        &renderer,
        input,
        &mut writer,
    );
    writer.finish()
}

enum Piece {
    File(Box<FileChange>),
    Hunks(HunkFile),
}

/// A file diff in the hands of a worker, and the text that follows it.
struct Queued<'a> {
    /// `None` leaves the file diff as it is.
    lines: Receiver<Option<Vec<String>>>,
    body: &'a str,
    after: Vec<&'a str>,
}

/// Files are rendered on a few threads, a few at a time, and each is written
/// and dropped once its turn comes: a long `git log -p` has thousands, and
/// each holds both texts, its entities and a stage plan while it renders.
fn split_stream(
    repository: Option<&ThreadSafeRepository>,
    languages: &Languages,
    renderer: &Renderer,
    input: &str,
    writer: &mut ItemWriter,
) {
    let workers = worker_limit();
    // Enough waiting that a slow file at the front keeps no worker idle.
    let window = 2 * workers;
    let (jobs, job_queue) = mpsc::channel::<(&str, SyncSender<Option<Vec<String>>>)>();
    let job_queue = Mutex::new(job_queue);
    let work = || {
        let repository = repository.map(ThreadSafeRepository::to_thread_local);
        // The lock is poisoned only by a worker's panic, which `join` passes on.
        while let Ok(Ok((body, reply))) = job_queue.lock().map(|queue| queue.recv()) {
            let lines =
                render_section(repository.as_ref(), languages, body).map(|piece| match piece {
                    Piece::File(file) => renderer.file(&file),
                    Piece::Hunks(file) => renderer.hunk_file(&file),
                });
            if reply.send(lines).is_err() {
                break;
            }
        }
    };
    thread::scope(|scope| {
        let mut handles = Vec::new();
        let mut queue = VecDeque::new();
        // Left early when a worker panics.
        'write: {
            for segment in segments(input) {
                let (body, blank) = match segment {
                    Segment::Text(text) => {
                        match queue.back_mut() {
                            Some(Queued { after, .. }) => after.push(text),
                            None => writer.push_line(text),
                        }
                        continue;
                    }
                    Segment::File { body, blank } => (body, blank),
                };
                let (reply, lines) = mpsc::sync_channel(1);
                // Fails only once `job_queue` is dropped, after this scope.
                if jobs.send((body, reply)).is_err() {
                    break 'write;
                }
                if handles.len() < workers {
                    handles.push(scope.spawn(work));
                }
                let after = Some(blank).filter(|blank| !blank.is_empty());
                let after = after.into_iter().collect();
                queue.push_back(Queued { lines, body, after });
                if queue.len() > window
                    && let Some(queued) = queue.pop_front()
                    && !write_queued(writer, queued)
                {
                    break 'write;
                }
            }
            while let Some(queued) = queue.pop_front() {
                if !write_queued(writer, queued) {
                    break 'write;
                }
            }
        }
        // Workers stop once no job is left, or no one waits for their lines.
        drop(jobs);
        drop(queue);
        for handle in handles {
            handle
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        }
    });
}

/// False when the worker panicked rather than send the file's lines.
fn write_queued(writer: &mut ItemWriter, queued: Queued) -> bool {
    match queued.lines.recv() {
        Ok(Some(lines)) => writer.push_file(lines),
        Ok(None) => writer.push_text(queued.body),
        Err(_) => return false,
    }
    for line in queued.after {
        writer.push_line(line);
    }
    true
}

enum Segment<'a> {
    /// A line outside any file diff.
    Text(&'a str),
    /// A file diff, and the blank lines that end it apart.
    File { body: &'a str, blank: &'a str },
}

/// `input` in order, cut into lines and file diffs.
fn segments(input: &str) -> impl Iterator<Item = Segment<'_>> {
    let mut rest = input;
    std::iter::from_fn(move || {
        let mut lines = rest.split_inclusive('\n');
        let first = lines.next()?;
        let is_file = first.starts_with("diff --git ");
        let length = if is_file {
            first.len()
                + lines
                    .take_while(|line| !starts_section(line))
                    .map(str::len)
                    .sum::<usize>()
        } else {
            first.len()
        };
        let (segment, after) = rest.split_at_checked(length)?;
        rest = after;
        if !is_file {
            return Some(Segment::Text(segment));
        }
        let blank_length: usize = segment
            .split_inclusive('\n')
            .rev()
            .take_while(|line| line.trim_end_matches(['\r', '\n']).is_empty())
            .map(str::len)
            .sum();
        let (body, blank) = segment.split_at_checked(segment.len() - blank_length)?;
        Some(Segment::File { body, blank })
    })
}

/// A new file diff, or the next commit of `git log -p`.
fn starts_section(line: &str) -> bool {
    line.starts_with("diff --git ")
        || line.strip_prefix("commit ").is_some_and(|hash| {
            hash.len() >= 7 && hash.chars().take(7).all(|c| c.is_ascii_hexdigit())
        })
}

/// `None` leaves the section unrendered: no blobs to diff (mode change, pure
/// rename), or not a patch that git writes.
fn render_section(
    repository: Option<&Repository>,
    languages: &Languages,
    section: &str,
) -> Option<Piece> {
    let FilePatch {
        status,
        old_path,
        new_path,
        old_id,
        new_id,
        is_binary,
        hunks,
    } = FilePatch::parse(section)?;
    let blobs = repository.and_then(|repository| {
        let old = if status == FileStatus::Added {
            Some(None)
        } else {
            read_blob(repository, old_id, None).map(Some)
        };
        let new = if status == FileStatus::Deleted {
            Some(None)
        } else {
            read_blob(repository, new_id, Some(&new_path)).map(Some)
        };
        old.zip(new)
    });
    let hunk_file = |(old_text, new_text)| HunkFile {
        path: new_path.clone(),
        old_path: (status == FileStatus::Renamed).then(|| old_path.clone()),
        status,
        hunks,
        old_text,
        new_text,
    };
    let head = blobs
        .as_ref()
        .and_then(|(old, new)| new.as_ref().or(old.as_ref()))
        .map_or_default(Vec::as_slice);
    if !is_binary && !reads_contents(languages, &new_path, head) {
        let text = |bytes: Option<Vec<u8>>| {
            String::from_utf8(bytes.unwrap_or_default())
                .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
        };
        let sides = blobs.map_or_default(|(old, new)| (text(old), text(new)));
        return Some(Piece::Hunks(hunk_file(sides)));
    }
    if let Some((old, new)) = blobs {
        let change = diff_blobs(
            repository,
            languages,
            (old.map(|bytes| (old_path, bytes)), old_id),
            (new.map(|bytes| (new_path, bytes)), new_id),
        );
        return Some(Piece::File(Box::new(change)));
    }
    Some(hunk_file(Default::default()))
        .filter(|file| !file.hunks.is_empty())
        .map(Piece::Hunks)
}

/// Diffs two versions of a file that git names by blob id, abbreviated or in
/// full: no blob has the id of a side that git didn't hash.
fn diff_blobs(
    repository: Option<&Repository>,
    languages: &Languages,
    (old, old_id): (Option<(String, Vec<u8>)>, &str),
    (new, new_id): (Option<(String, Vec<u8>)>, &str),
) -> FileChange {
    let mut input = FileInput::from_contents(languages.clone(), old, new);
    let paths = input.old_path.clone().zip(input.new_path.clone());
    let blob = |id| Prefix::from_hex(id).ok();
    let (old_blob, new_blob) = (blob(old_id), blob(new_id));
    let repository = repository.map(|repository| repository.clone().into_sync());
    input.third_version = Box::new(move || {
        let (old_path, new_path) = paths?;
        ThirdVersion::read(
            &repository?.to_thread_local(),
            (old_path.as_str().into(), old_blob),
            (new_path.as_str().into(), new_blob),
        )
    });
    diff_input(input)
}

/// One file's section of a patch that git wrote.
struct FilePatch<'a> {
    status: FileStatus,
    old_path: String,
    new_path: String,
    /// Blob ids, usually abbreviated, all zeros for a side git has no blob of.
    old_id: &'a str,
    new_id: &'a str,
    is_binary: bool,
    hunks: Vec<Hunk>,
}

impl<'a> FilePatch<'a> {
    fn parse(section: &'a str) -> Option<Self> {
        let mut lines = section.split_inclusive('\n').peekable();
        let names = trim_line_end(lines.next()?).strip_prefix("diff --git ")?;
        let mut status = FileStatus::Modified;
        let (mut old_path, mut new_path, mut ids) = (None, None, None);
        let mut is_binary = false;
        while let Some(line) = lines.next_if(|line| !line.starts_with("@@ ")) {
            let line = trim_line_end(line);
            if let Some(rest) = line.strip_prefix("index ") {
                ids = rest.split(' ').next()?.split_once("..");
            } else if line.starts_with("new file mode ") {
                status = FileStatus::Added;
            } else if line.starts_with("deleted file mode ") {
                status = FileStatus::Deleted;
            } else if let Some(path) = line.strip_prefix("rename from ") {
                status = FileStatus::Renamed;
                old_path = Some(unquote(path)?.0);
            } else if let Some(path) = line.strip_prefix("copy from ") {
                old_path = Some(unquote(path)?.0);
            } else if let Some(path) = line
                .strip_prefix("rename to ")
                .or_else(|| line.strip_prefix("copy to "))
            {
                new_path = Some(unquote(path)?.0);
            } else if line.starts_with("Binary files ") || line == "GIT binary patch" {
                is_binary = true;
            }
        }
        // Without an `index` line there is nothing to diff.
        let (old_id, new_id) = ids.filter(|(old, new)| {
            [old, new]
                .iter()
                .all(|id| id.bytes().all(|byte| byte.is_ascii_hexdigit()))
                && !(is_zero(old) && is_zero(new))
        })?;
        let (old_path, new_path) = if let Some(paths) = old_path.zip(new_path) {
            paths
        } else {
            let path = path_of(names)?;
            (path.clone(), path)
        };
        let mut hunks = Vec::new();
        while let Some(header) = lines.next_if(|line| line.starts_with("@@ ")) {
            hunks.push(parse_hunk(header, &mut lines)?);
        }
        Some(Self {
            status,
            old_path,
            new_path,
            old_id,
            new_id,
            is_binary,
            hunks,
        })
    }
}

/// The lines after `header`, as many as it counts.
fn parse_hunk<'a>(
    header: &str,
    lines: &mut Peekable<impl Iterator<Item = &'a str>>,
) -> Option<Hunk> {
    let (old, rest) = header.strip_prefix("@@ -")?.split_once(" +")?;
    let (new, _) = rest.split_once(" @@")?;
    let range = |text: &str| -> Option<(usize, usize)> {
        let (start, count) = text.split_once(',').unwrap_or((text, "1"));
        Some((start.parse().ok()?, count.parse().ok()?))
    };
    let ((old_start, mut old_left), (new_start, mut new_left)) = (range(old)?, range(new)?);
    // A side with no lines in the hunk names the line before it.
    let start = |start: usize, count: usize| start + usize::from(count == 0);
    let (old_start, new_start) = (start(old_start, old_left), start(new_start, new_left));
    let mut parsed = Vec::new();
    while old_left > 0 || new_left > 0 {
        let line = trim_line_end(lines.next()?);
        let (origin, text) = match line.split_at_checked(1) {
            Some(("+", text)) => (Origin::Added, text),
            Some(("-", text)) => (Origin::Removed, text),
            Some((" ", text)) => (Origin::Context, text),
            // Some mailers take the space off an empty line.
            None => (Origin::Context, ""),
            _ => return None,
        };
        if !matches!(origin, Origin::Added) {
            old_left = old_left.checked_sub(1)?;
        }
        if !matches!(origin, Origin::Removed) {
            new_left = new_left.checked_sub(1)?;
        }
        parsed.push(HunkLine {
            origin,
            text: text.to_owned(),
            no_newline: lines.next_if(|line| line.starts_with('\\')).is_some(),
        });
    }
    Some(Hunk {
        old_start,
        new_start,
        lines: parsed,
    })
}

/// Like `str::lines`, which splits the blobs' text.
fn trim_line_end(line: &str) -> &str {
    line.strip_suffix('\n')
        .map_or(line, |line| line.strip_suffix('\r').unwrap_or(line))
}

/// The path in `a/<path> b/<path>`, or `<path> <path>` where the user turned
/// the prefixes off. The two differ only for a rename or copy, which has
/// lines of its own for them.
fn path_of(names: &str) -> Option<String> {
    let (old, new) = if names.starts_with('"') {
        let (old, length) = unquote(names)?;
        (old, unquote(names.get(length..)?.strip_prefix(' ')?)?.0)
    } else {
        names
            .match_indices(' ')
            .filter_map(|(middle, _)| Some((names.get(..middle)?, names.get(middle + 1..)?)))
            .find(|(old, new)| old == new || without_prefix(old) == without_prefix(new))
            .map(|(old, new)| (old.to_owned(), new.to_owned()))?
    };
    Some(if old == new {
        new
    } else {
        without_prefix(&new).to_owned()
    })
}

/// A path without the `a/` or `b/` before it.
fn without_prefix(name: &str) -> &str {
    name.split_once('/').map_or(name, |(_, path)| path)
}

/// A path that git may have quoted, and its length as written.
fn unquote(name: &str) -> Option<(String, usize)> {
    let (path, length) = gix::quote::ansi_c::undo(name.into()).ok()?;
    Some((path.to_string(), length))
}

fn is_zero(id: &str) -> bool {
    id.bytes().all(|byte| byte == b'0')
}

/// The blob whose id starts with `id`. A new side that is not in the object
/// database is the worktree file as git would store it, if its hash matches
/// (an all-zero id is how git marks a worktree file whose hash it did not
/// compute).
fn read_blob(repository: &Repository, id: &str, worktree_path: Option<&str>) -> Option<Vec<u8>> {
    let worktree = || read_worktree_file(repository, Path::new(worktree_path?));
    if is_zero(id) {
        return worktree();
    }
    let prefix = Prefix::from_hex(id).ok()?;
    let stored = repository
        .objects
        .lookup_prefix(prefix, None)
        .ok()
        .flatten()
        .and_then(Result::ok)
        .and_then(|id| repository.find_blob(id).ok())
        .map(|mut blob| blob.take_data());
    stored.or_else(|| {
        let bytes = worktree()?;
        let hash = gix::objs::compute_hash(repository.object_hash(), gix::objs::Kind::Blob, &bytes)
            .ok()?;
        prefix.cmp_oid(&hash).is_eq().then_some(bytes)
    })
}
