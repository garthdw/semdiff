//! Inputs from outside a repository walk: git's own plumbing
//! (`GIT_EXTERNAL_DIFF` calls, unified diffs piped to a pager) and a file's
//! two versions given as JSON.

use std::path::Path;

use anyhow::{Context, Result, ensure};
use git2::{Delta, Diff, DiffLineType, ObjectType, Oid, Patch, Repository};
use serde::Deserialize;

use crate::diff;
use crate::languages::Languages;
use crate::model::{FileChange, FileStatus};
use crate::render::{Hunk, HunkFile, HunkLine, Item, ItemWriter, Origin, RenderOptions};
use crate::{diff_contents, render_contents};

/// One call of `GIT_EXTERNAL_DIFF`: `path old-file old-hex old-mode new-file
/// new-hex new-mode`, plus `new-path rename-metadata` for a rename. A side
/// that does not exist is `/dev/null`, with hash `.` and mode `.`. An unmerged
/// path comes alone.
#[derive(Debug, PartialEq, Eq)]
pub enum ExternalDiff {
    Change {
        path: String,
        old_file: String,
        new_file: String,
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
                new_file: new_file.clone(),
                new_path,
            }
        })
    }

    /// Renders the change, its languages by the attributes of the repository
    /// containing `directory`, which git runs an external diff in.
    pub fn render(&self, directory: &Path, options: &RenderOptions) -> Result<String> {
        let (path, old_file, new_file, new_path) = match self {
            Self::Change {
                path,
                old_file,
                new_file,
                new_path,
            } => (path, old_file, new_file, new_path),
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
        Ok(render_contents(
            &Languages::of_directory(directory),
            read(old_file, path)?,
            read(new_file, new_path)?,
            options,
        ))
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
    pub fn render(self, directory: &Path, options: &RenderOptions) -> String {
        let side = |text: Option<String>| text.map(|text| (self.path.clone(), text.into_bytes()));
        render_contents(
            &Languages::of_directory(directory),
            side(self.old),
            side(self.new),
            options,
        )
    }
}

/// Renders the file diffs in a unified diff (`git diff`, `git show`) with
/// both sides read from the repository containing `directory`. Everything
/// that is not a file diff passes through unchanged, in order.
pub fn render_patch_stream(directory: &Path, input: &str, options: &RenderOptions) -> String {
    let repository = Repository::discover(directory).ok();
    let languages = repository
        .as_ref()
        .and_then(|repository| {
            let root = repository.workdir()?.to_path_buf();
            Some(Languages::of_repository(repository, root))
        })
        .unwrap_or_default();
    let paths = input
        .lines()
        .filter(|line| line.starts_with("diff --git "))
        .nth(1)
        .is_some();
    let mut writer = ItemWriter::new(options, paths);
    split_stream(repository.as_ref(), &languages, input, &mut writer);
    writer.finish()
}

enum Piece {
    File(Box<FileChange>),
    Hunks(HunkFile),
}

/// Each file is rendered and dropped once read: a long `git log -p` has
/// thousands, and each holds both texts, its entities and a stage plan.
fn split_stream(
    repository: Option<&Repository>,
    languages: &Languages,
    input: &str,
    writer: &mut ItemWriter,
) {
    let lines: Vec<&str> = input.split_inclusive('\n').collect();
    let mut index = 0;
    while let Some(&line) = lines.get(index) {
        if !line.starts_with("diff --git ") {
            writer.push(Item::Text(line));
            index += 1;
            continue;
        }
        let end = (index + 1..lines.len())
            .find(|&next| lines.get(next).is_some_and(|line| starts_section(line)))
            .unwrap_or(lines.len());
        let section = lines.get(index..end).unwrap_or_default();
        let trailing_blank = section
            .iter()
            .rev()
            .take_while(|line| line.trim_end_matches(['\r', '\n']).is_empty())
            .count();
        let (body, blank) = section.split_at(section.len() - trailing_blank);
        let text = body.concat();
        match render_section(repository, languages, &text) {
            Some(Piece::File(file)) => writer.push(Item::File(&file)),
            Some(Piece::Hunks(file)) => writer.push(Item::Hunks(&file)),
            None => writer.push(Item::Text(&text)),
        }
        if !blank.is_empty() {
            writer.push(Item::Text(&blank.concat()));
        }
        index = end;
    }
}

/// A new file diff, or the next commit of `git log -p`.
fn starts_section(line: &str) -> bool {
    line.starts_with("diff --git ")
        || line.strip_prefix("commit ").is_some_and(|hash| {
            hash.len() >= 7 && hash.chars().take(7).all(|c| c.is_ascii_hexdigit())
        })
}

/// `None` leaves the section unrendered: no blobs to diff (mode change, pure
/// rename), or a section libgit2 cannot parse.
fn render_section(
    repository: Option<&Repository>,
    languages: &Languages,
    section: &str,
) -> Option<Piece> {
    let diff = Diff::from_buffer(section.as_bytes()).ok()?;
    let delta = diff.get_delta(0)?;
    let (old_file, new_file) = (delta.old_file(), delta.new_file());
    // Without an `index` line there is nothing to diff.
    if old_file.id().is_zero() && new_file.id().is_zero() {
        return None;
    }
    let status = match delta.status() {
        Delta::Added => FileStatus::Added,
        Delta::Deleted => FileStatus::Deleted,
        Delta::Renamed => FileStatus::Renamed,
        _ => FileStatus::Modified,
    };
    let path_of =
        |file: &git2::DiffFile| file.path().map(|path| path.to_string_lossy().into_owned());
    let new_path = path_of(&new_file).or_else(|| path_of(&old_file))?;
    let old_path = path_of(&old_file).unwrap_or_else(|| new_path.clone());
    let hunk_file = |(old_text, new_text)| {
        Some(HunkFile {
            path: new_path.clone(),
            old_path: (status == FileStatus::Renamed).then(|| old_path.clone()),
            status,
            hunks: hunks_of(&diff).ok()?,
            old_text,
            new_text,
        })
    };

    let blobs = repository.and_then(|repository| {
        let old = if status == FileStatus::Added {
            Some(None)
        } else {
            read_blob(repository, old_file.id(), None).map(Some)
        };
        let new = if status == FileStatus::Deleted {
            Some(None)
        } else {
            read_blob(repository, new_file.id(), Some(&new_path)).map(Some)
        };
        old.zip(new)
    });
    if !delta.flags().is_binary() && !diff::reads_contents(languages, &new_path) {
        let text = |bytes: Option<Vec<u8>>| {
            String::from_utf8(bytes.unwrap_or_default())
                .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
        };
        let sides = blobs.map_or_default(|(old, new)| (text(old), text(new)));
        return hunk_file(sides).map(Piece::Hunks);
    }
    if let Some((old, new)) = blobs {
        let change = diff_contents(
            languages,
            old.map(|bytes| (old_path.clone(), bytes)),
            new.map(|bytes| (new_path.clone(), bytes)),
        );
        return Some(Piece::File(Box::new(change)));
    }
    hunk_file(Default::default())
        .filter(|file| !file.hunks.is_empty())
        .map(Piece::Hunks)
}

fn hunks_of(diff: &Diff) -> Result<Vec<Hunk>, git2::Error> {
    let Some(patch) = Patch::from_diff(diff, 0)? else {
        return Ok(Vec::new());
    };
    let mut hunks = Vec::new();
    for hunk_index in 0..patch.num_hunks() {
        let (header, line_count) = patch.hunk(hunk_index)?;
        let mut lines: Vec<HunkLine> = Vec::new();
        for line_index in 0..line_count {
            let line = patch.line_in_hunk(hunk_index, line_index)?;
            let origin = match line.origin_value() {
                DiffLineType::Context => Origin::Context,
                DiffLineType::Addition => Origin::Added,
                DiffLineType::Deletion => Origin::Removed,
                DiffLineType::ContextEOFNL | DiffLineType::AddEOFNL | DiffLineType::DeleteEOFNL => {
                    if let Some(last) = lines.last_mut() {
                        last.no_newline = true;
                    }
                    continue;
                }
                _ => continue,
            };
            let text = String::from_utf8_lossy(line.content());
            // Like `str::lines`, which splits the blobs' text.
            let text = text
                .strip_suffix('\n')
                .map_or(&*text, |line| line.strip_suffix('\r').unwrap_or(line));
            lines.push(HunkLine {
                origin,
                text: text.to_owned(),
                no_newline: false,
            });
        }
        // A side with no lines in the hunk names the line before it.
        let start = |start: u32, count: u32| start as usize + usize::from(count == 0);
        hunks.push(Hunk {
            old_start: start(header.old_start(), header.old_lines()),
            new_start: start(header.new_start(), header.new_lines()),
            lines,
        });
    }
    Ok(hunks)
}

/// Blob content for the abbreviated id `id`: libgit2 pads what a patch gives
/// with zeros. A new side that is not in the object database is the worktree
/// file, if its hash matches (an all-zero id is how git marks a worktree file
/// whose hash it did not compute).
fn read_blob(repository: &Repository, id: Oid, worktree_path: Option<&str>) -> Option<Vec<u8>> {
    let worktree = || {
        let path = repository.workdir()?.join(worktree_path?);
        std::fs::read(path).ok()
    };
    let hex = id.to_string();
    let abbreviation = hex.trim_end_matches('0');
    if abbreviation.is_empty() {
        return worktree();
    }
    let stored = repository
        .revparse_single(abbreviation)
        .ok()
        .and_then(|object| object.peel_to_blob().ok())
        .map(|blob| blob.content().to_vec());
    stored.or_else(|| {
        let bytes = worktree()?;
        let oid = Oid::hash_object(ObjectType::Blob, &bytes).ok()?;
        oid.to_string().starts_with(abbreviation).then_some(bytes)
    })
}
