//! Where the files of the impact graph come from.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use anyhow::{Context, Result};
use gix::ObjectId;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use ignore::{WalkBuilder, WalkState};

use semdiff_core::Languages;
use semdiff_core::git::blobs_of;
use semdiff_core::parallel::map_in_parallel;
use semdiff_lang_api::{Language, ReadFile};

/// More than any `#!` line needs.
const HASHBANG_LIMIT: u64 = 256;

pub(crate) enum SourceTree {
    /// The working tree at a root.
    Worktree(PathBuf),
    Commit(CommitTree),
}

/// The tree of a commit, checked out or not.
pub(crate) struct CommitTree {
    /// The top of the working tree of `repository`.
    root: PathBuf,
    repository: Box<gix::ThreadSafeRepository>,
    /// The blob of each regular file.
    blobs: BTreeMap<String, ObjectId>,
}

impl CommitTree {
    pub(crate) fn new(repository: &gix::Repository, root: PathBuf, tree: ObjectId) -> Result<Self> {
        Ok(Self {
            root,
            blobs: blobs_of(repository, tree)?,
            repository: Box::new(repository.clone().into_sync()),
        })
    }

    fn read(&self, path: &str) -> io::Result<Option<Vec<u8>>> {
        let Some(id) = self.blobs.get(path) else {
            return Ok(None);
        };
        let repository = self.repository.to_thread_local();
        let blob = repository.find_blob(*id).map_err(io::Error::other)?;
        Ok(Some(blob.detach().data))
    }
}

/// Whether `ignored` leaves out the file at `path` or a directory it is in,
/// below which no pattern brings a file back.
fn is_ignored(ignored: &Gitignore, path: &str) -> bool {
    path.match_indices('/')
        .filter_map(|(slash, _)| path.get(..slash))
        .any(|directory| ignored.matched(directory, true).is_ignore())
        || ignored.matched(path, false).is_ignore()
}

impl ReadFile for SourceTree {
    fn read(&self, path: &str) -> io::Result<Option<Vec<u8>>> {
        match self {
            Self::Worktree(root) => read_regular_file(&root.join(path)),
            Self::Commit(commit) => commit.read(path),
        }
    }
}

impl SourceTree {
    /// The top of the working tree.
    pub(crate) fn root(&self) -> &Path {
        match self {
            Self::Worktree(root) => root,
            Self::Commit(commit) => &commit.root,
        }
    }

    /// The start of the regular file at `path`, which holds its `#!` line if
    /// it has one; empty when there is no such file.
    pub(crate) fn read_head(&self, path: &str) -> io::Result<Vec<u8>> {
        match self {
            Self::Worktree(root) => read_head(&root.join(path)),
            Self::Commit(commit) => Ok(commit.read(path)?.unwrap_or_default()),
        }
    }

    /// The language of the file at `path`, enabled or not. Its `#!` line is
    /// read only when nothing else can name the language. A file that is not
    /// there has none.
    pub(crate) fn language_of(
        &self,
        languages: &Languages,
        path: &str,
    ) -> io::Result<Option<Language>> {
        let head = if languages.needs_hashbang(path) {
            self.read_head(path)?
        } else {
            Vec::new()
        };
        Ok(languages.lookup_text(path, &head))
    }

    /// The text of the files a language takes. Files that are not UTF-8 text
    /// are skipped, and so are those that cannot be read (said on stderr):
    /// one of them must not fail every answer.
    pub(crate) fn sources(&self, languages: &Languages) -> Result<BTreeMap<String, String>> {
        let files = self.files(Some(languages))?;
        let read = map_in_parallel(&files, |file| {
            let bytes = self
                .read(file)
                .inspect_err(|error| eprintln!("semdiff: cannot read {file}: {error}"))
                .ok()
                .flatten()?;
            String::from_utf8(bytes).ok()
        });
        Ok(files
            .into_iter()
            .zip(read)
            .filter_map(|(file, source)| Some((file, source?)))
            .collect())
    }

    /// The `test-dirs = a, b` line of `.semrc`.
    pub(crate) fn test_dirs(&self) -> Vec<String> {
        let Some(text) = self
            .read(".semrc")
            .ok()
            .flatten()
            .and_then(|bytes| String::from_utf8(bytes).ok())
        else {
            return Vec::new();
        };
        text.lines()
            .filter_map(|line| line.split_once('='))
            .filter(|(key, _)| key.trim() == "test-dirs")
            .flat_map(|(_, value)| value.split(','))
            .map(|dir| dir.trim().to_owned())
            .filter(|dir| !dir.is_empty())
            .collect()
    }

    /// Not `WalkBuilder::add_ignore`, which matches a pattern with a slash
    /// from the current directory instead of the top of the tree.
    fn semignore(&self) -> Result<Gitignore> {
        let mut builder = GitignoreBuilder::new("");
        let text = self.read(".semignore").context("cannot read .semignore")?;
        for line in String::from_utf8_lossy(&text.unwrap_or_default()).lines() {
            builder
                .add_line(None, line)
                .context("cannot read .semignore")?;
        }
        Ok(builder.build()?)
    }

    /// The files that git and `.semignore` do not ignore, minus hidden and
    /// generated paths, sorted. Git ignores no file that a commit has. With
    /// `languages`: the files one of those languages or a manifest takes (not
    /// config and prose). Without: every text file.
    pub(crate) fn files(&self, languages: Option<&Languages>) -> Result<Vec<String>> {
        let semignore = self.semignore()?;
        let mut files = match self {
            Self::Worktree(root) => self.walk(root, semignore, languages)?,
            Self::Commit(commit) => commit
                .blobs
                .keys()
                .filter(|path| !path.split('/').any(|name| name.starts_with('.')))
                .filter(|path| !is_ignored(&semignore, path) && self.is_wanted(path, languages))
                .cloned()
                .collect(),
        };
        files.sort();
        Ok(files)
    }

    /// `files` of the working tree at `root`. Symlinks are followed with
    /// `languages`, and left out without.
    fn walk(
        &self,
        root: &Path,
        semignore: Gitignore,
        languages: Option<&Languages>,
    ) -> Result<Vec<String>> {
        let mut builder = WalkBuilder::new(root);
        builder
            .hidden(true)
            .git_ignore(true)
            // Source snapshots may not include .git.
            .require_git(false)
            .git_global(true)
            .git_exclude(true);
        let filter_root = root.to_path_buf();
        builder.filter_entry(move |entry| {
            let relative = relative_path(&filter_root, entry.path());
            let is_directory = entry.file_type().is_some_and(|kind| kind.is_dir());
            let ignored = semignore.matched(&relative, is_directory).is_ignore();
            !(ignored || is_directory && is_excluded(&relative))
        });
        let files = Mutex::new(Vec::new());
        let failure = Mutex::new(None);
        builder.build_parallel().run(|| {
            Box::new(|entry| match entry {
                Ok(entry) => {
                    let is_file = if languages.is_some() {
                        entry.path().is_file()
                    } else {
                        entry.file_type().is_some_and(|kind| kind.is_file())
                    };
                    let relative = relative_path(root, entry.path());
                    if is_file && self.is_wanted(&relative, languages) {
                        files
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push(relative);
                    }
                    WalkState::Continue
                }
                Err(error) => {
                    failure
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .get_or_insert(error);
                    WalkState::Quit
                }
            })
        });
        if let Some(error) = failure.into_inner().unwrap_or_else(PoisonError::into_inner) {
            return Err(error).with_context(|| format!("cannot walk {}", root.display()));
        }
        Ok(files.into_inner().unwrap_or_else(PoisonError::into_inner))
    }

    /// Whether `files` lists the file at `path`, if nothing ignores it.
    fn is_wanted(&self, path: &str, languages: Option<&Languages>) -> bool {
        if is_excluded(path) {
            return false;
        }
        let Some(languages) = languages else {
            let lower = path.to_ascii_lowercase();
            return !BINARY_FILE_SUFFIXES
                .iter()
                .any(|suffix| lower.ends_with(suffix));
        };
        self.language_of(languages, path)
            .inspect_err(|error| eprintln!("semdiff: cannot read {path}: {error}"))
            .ok()
            .flatten()
            .filter(|language| languages.is_enabled(*language))
            // Config can name code.
            .is_some_and(|language| {
                language.graph().is_some() || language.info().is_data && !language.info().is_prose
            })
            || languages.is_manifest(path)
    }
}

/// The bytes of `file` when it is a regular file, `None` when there is none:
/// a pipe or a device could block or never end.
pub(crate) fn read_regular_file(file: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::metadata(file) {
        Ok(metadata) if metadata.is_file() => fs::read(file).map(Some),
        Ok(_) => Ok(None),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Empty for anything but a regular file: another kind could block or never
/// end.
fn read_head(file: &Path) -> io::Result<Vec<u8>> {
    let mut head = Vec::new();
    match fs::metadata(file) {
        Ok(metadata) if metadata.is_file() => {
            fs::File::open(file)?
                .take(HASHBANG_LIMIT)
                .read_to_end(&mut head)?;
        }
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    Ok(head)
}

// File selection, adapted from sem-core (Ataraxy Labs, MIT OR Apache-2.0,
// licences in `third-party/`).

const EXCLUDED_FILES: &[&str] = &[
    "cargo.lock",
    "package-lock.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "gemfile.lock",
    "pipfile.lock",
    "poetry.lock",
    "composer.lock",
    "go.sum",
    "flake.lock",
];

const EXCLUDED_DIRECTORIES: &[&str] = &[
    "__generated__",
    "_generated",
    "generated",
    "fixtures",
    "fixture",
    "benchmarks",
    "vendor",
    "node_modules",
    "test-harness",
    ".next",
    ".turbo",
    ".cache",
    "coverage",
];

const EXCLUDED_ROOT_DIRECTORIES: &[&str] = &["out", "dist", "build", "target"];

const EXCLUDED_SUFFIXES: &[&str] = &[
    ".min.js",
    ".min.css",
    ".generated.ts",
    ".generated.tsx",
    ".generated.js",
    ".generated.jsx",
    ".generated.mts",
    ".generated.cts",
    ".generated.mjs",
    ".generated.cjs",
    ".generated.d.ts",
    ".gen.ts",
    ".gen.tsx",
    ".gen.js",
    ".gen.jsx",
    ".gen.mts",
    ".gen.cts",
    ".gen.mjs",
    ".gen.cjs",
    ".gen.d.ts",
    ".module.css.d.ts",
    ".module.scss.d.ts",
    ".module.sass.d.ts",
    ".module.less.d.ts",
    ".svg.d.ts",
    ".png.d.ts",
    ".jpg.d.ts",
    ".jpeg.d.ts",
    ".webp.d.ts",
    ".gif.d.ts",
    ".avif.d.ts",
    ".ico.d.ts",
];

/// Files that are not text.
const BINARY_FILE_SUFFIXES: &[&str] = &[
    ".png",
    ".jpg",
    ".jpeg",
    ".gif",
    ".webp",
    ".ico",
    ".tiff",
    ".tif",
    ".bmp",
    ".heic",
    ".heif",
    ".avif",
    ".woff",
    ".woff2",
    ".ttf",
    ".otf",
    ".eot",
    ".mp3",
    ".mp4",
    ".mov",
    ".avi",
    ".webm",
    ".ogg",
    ".wav",
    ".flac",
    ".m4a",
    ".m4v",
    ".mkv",
    ".zip",
    ".tar",
    ".tar.gz",
    ".tgz",
    ".bz2",
    ".gz",
    ".xz",
    ".7z",
    ".rar",
    ".so",
    ".dylib",
    ".dll",
    ".a",
    ".lib",
    ".o",
    ".obj",
    ".class",
    ".jar",
    ".pyc",
    ".pyo",
    ".pdb",
    ".exe",
    ".app",
    ".apk",
    ".ipa",
    ".aar",
    ".swiftmodule",
    ".swiftdoc",
    ".swiftsourceinfo",
    ".wasm",
    ".car",
    ".icns",
    ".riv",
    ".pdf",
    ".nib",
    ".storyboardc",
    ".db",
    ".sqlite",
    ".sqlite3",
    ".realm",
    ".profdata",
];

/// Compiled bundles: a directory with such a name holds no source.
const BINARY_DIRECTORY_SUFFIXES: &[&str] = &[".framework", ".xcframework", ".dsym", ".app"];

pub(crate) fn is_excluded(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let components: Vec<&str> = lower.split('/').collect();
    components
        .last()
        .is_some_and(|name| EXCLUDED_FILES.contains(name))
        || EXCLUDED_SUFFIXES
            .iter()
            .any(|suffix| lower.ends_with(suffix))
        || components
            .iter()
            .any(|component| EXCLUDED_DIRECTORIES.contains(component))
        || components
            .first()
            .is_some_and(|component| EXCLUDED_ROOT_DIRECTORIES.contains(component))
        || components
            .windows(3)
            .any(|window| window == ["_next", "static", "chunks"])
        || components.iter().any(|component| {
            BINARY_DIRECTORY_SUFFIXES
                .iter()
                .any(|suffix| component.ends_with(suffix))
        })
}

pub(crate) fn relative_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .ok()
        .filter(|relative| !relative.as_os_str().is_empty())
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use anyhow::ensure;
    use tempfile::TempDir;

    use super::*;
    use semdiff_core::git::open::open_repository;
    use semdiff_test_support::every_language;

    fn git(directory: &Path, arguments: &[&str]) -> Result<()> {
        let status = Command::new("git")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
            .args(arguments)
            .current_dir(directory)
            .status()?;
        ensure!(status.success(), "git {arguments:?}");
        Ok(())
    }

    #[test]
    fn semignore_patterns_match_from_the_top_of_the_tree() -> Result<()> {
        let directory = TempDir::new()?;
        for (path, text) in [
            (".semignore", "/skipped/\nsrc/generated/\n*.skip.txt\n"),
            ("a.skip.txt", ""),
            ("notes.txt", ""),
            ("skipped/a.txt", ""),
            ("src/generated/a.txt", ""),
            ("src/skipped/a.txt", ""),
        ] {
            let file = directory.path().join(path);
            fs::create_dir_all(file.parent().context("a parent")?)?;
            fs::write(file, text)?;
        }
        let tree = SourceTree::Worktree(directory.path().to_owned());
        assert_eq!(tree.files(None)?, ["notes.txt", "src/skipped/a.txt"]);
        Ok(())
    }

    #[test]
    fn a_commit_has_the_files_of_its_checkout() -> Result<()> {
        let directory = TempDir::new()?;
        let root = directory.path();
        git(root, &["init", "--quiet"])?;
        for (path, text) in [
            (".config/hidden.ts", "export const hidden = 1;\n"),
            (
                ".semignore",
                "# generated\n/skipped/\n!skipped/kept.ts\n*.skip.ts\n",
            ),
            (".semrc", "test-dirs = checks, acceptance\n"),
            ("deploy", "#!/bin/sh\nrun() { :; }\n"),
            ("node_modules/lib.ts", "export const lib = 1;\n"),
            ("notes", "not a script\n"),
            ("notes.txt", "text\n"),
            ("skipped/deep/a.ts", "export const a = 1;\n"),
            ("skipped/kept.ts", "export const kept = 1;\n"),
            ("src/b.skip.ts", "export const b = 1;\n"),
            ("src/cart.ts", "export const cart = 1;\n"),
            ("src/logo.png", "png"),
        ] {
            let file = root.join(path);
            fs::create_dir_all(file.parent().context("a parent")?)?;
            fs::write(file, text)?;
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink("notes.txt", root.join("link.txt"))?;
        git(root, &["add", "--all", "--force"])?;
        git(root, &["commit", "--quiet", "--message", "base"])?;

        let (repository, root) = open_repository(root)?;
        let languages = every_language().in_repository(&repository, &root);
        let head = repository.head_tree_id()?.detach();
        let commit = SourceTree::Commit(CommitTree::new(&repository, root.clone(), head)?);
        let worktree = SourceTree::Worktree(root.clone());

        let sources = worktree.sources(&languages)?;
        let texts = worktree.files(None)?;
        assert_eq!(
            sources.keys().collect::<Vec<_>>(),
            ["deploy", "src/cart.ts"]
        );
        assert_eq!(texts, ["deploy", "notes", "notes.txt", "src/cart.ts"]);

        for path in ["deploy", "src/cart.ts", ".semrc", ".semignore"] {
            fs::remove_file(root.join(path))?;
        }
        assert_eq!(commit.sources(&languages)?, sources);
        assert_eq!(commit.files(None)?, texts);
        assert_eq!(commit.test_dirs(), ["checks", "acceptance"]);
        assert_eq!(
            commit.read(".config/hidden.ts")?,
            Some(b"export const hidden = 1;\n".to_vec())
        );
        assert_eq!(commit.read("gone.ts")?, None);
        Ok(())
    }
}
