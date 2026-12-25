//! Impact badges must never make a render wait on the graph, so they come from
//! a cache under the git common dir (shared by worktrees, never committed).
//! A cold cache renders without badges and starts a detached `semdiff impact
//! --warm`; the next render finds the badges.
//!
//! The key is HEAD, the disabled languages, and the path, size and mtime of
//! every file `ChangedFiles` lists (modified, staged or untracked) and of
//! `.semrc` and `.semignore` (ignored or not): the graph is
//! the working tree's, so any edit to a source file changes what impact says,
//! as does turning a language off. A file git ignores that the graph read
//! anyway (a generated config a `tsconfig.json` extends) is not in the key:
//! the cache file records its hash and is stale once it changes.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::ErrorKind;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use anyhow::{Result, bail};
use gix::Repository;
use serde::{Deserialize, Serialize};
use xxhash_rust::xxh3::xxh3_64;

use crate::changed_files::ChangedFiles;
use crate::git::{DiffSource, open_repository};
use crate::impact::{ImpactSummary, changed_entity_ids_building, report_in};
use crate::languages::{self, Registry};
use crate::parallel::map_in_parallel;
use crate::repository::Repository as ImpactRepository;
use crate::source_tree::read_regular_file;

const KEYS_KEPT: usize = 3;
const STALE_LOCK: Duration = Duration::from_secs(600);
const FORMAT: u32 = 36;

/// One entry per changed entity; one that failed keeps its message and only
/// loses its own badge.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CacheFile {
    entities: HashMap<String, Result<ImpactSummary, String>>,
    /// `Graph::tree_reads`: files the key need not cover (git ignores
    /// them), so the file is stale when one of them changed.
    worktree_reads: BTreeMap<String, Option<u64>>,
}

/// The cache file at `path` for the worktree at `root`, unless it is missing
/// or stale.
fn fresh_cache_file(path: &Path, root: &Path) -> Option<CacheFile> {
    let file: CacheFile = serde_json::from_str(&fs::read_to_string(path).ok()?).ok()?;
    file.worktree_reads
        .iter()
        .all(|(read, hash)| {
            let bytes = read_regular_file(&root.join(read)).ok().flatten();
            bytes.as_deref().map(xxh3_64) == *hash
        })
        .then_some(file)
}

pub(crate) fn cache_directory(repo: &Repository) -> PathBuf {
    repo.common_dir().join("semdiff")
}

fn state_key(repo: &Repository, workdir: &Path, changed: &ChangedFiles) -> Result<String> {
    let mut paths = changed.paths.clone();
    // They decide what the graph reads even when git ignores them.
    paths.extend([".semrc".to_owned(), ".semignore".to_owned()]);
    // They choose languages, from outside the working tree.
    paths.extend(
        languages::attribute_files(repo)?
            .iter()
            .map(|file| file.to_string_lossy().into_owned()),
    );
    paths.sort();
    paths.dedup();
    let mut state = format!(
        "{FORMAT}\n{}\n{}\n",
        changed.head,
        Registry::disabled().join(",")
    );
    for path in paths {
        // Stat data instead of content: rendering must stay cheap. An edit
        // that keeps both size and mtime goes unnoticed. A deleted (or
        // unreadable) file is "-".
        let stat = fs::metadata(workdir.join(&path))
            .ok()
            .and_then(|metadata| {
                let modified = metadata.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
                Some(format!("{}\t{}", metadata.len(), modified.as_nanos()))
            })
            .unwrap_or_else(|| "-".to_owned());
        state.push_str(&format!("{path}\t{stat}\n"));
    }
    let hash =
        gix::objs::compute_hash(repo.object_hash(), gix::objs::Kind::Blob, state.as_bytes())?;
    Ok(hash.to_string())
}

fn cache_path(directory: &Path, key: &str) -> PathBuf {
    directory.join(format!("impact-{key}.json"))
}

fn lock_is_fresh(directory: &Path) -> bool {
    fs::metadata(directory.join("warm.lock"))
        .and_then(|metadata| metadata.modified())
        .is_ok_and(|modified| modified.elapsed().unwrap_or_default() < STALE_LOCK)
}

struct WarmLock(PathBuf);

impl WarmLock {
    /// `None` when another warm-up is running.
    fn acquire(directory: &Path) -> Result<Option<Self>> {
        let path = directory.join("warm.lock");
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => Ok(Some(Self(path))),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                if lock_is_fresh(directory) {
                    return Ok(None);
                }
                // A crashed warm-up left it. Warming is idempotent, so two
                // racing takeovers only duplicate work.
                fs::write(&path, "")?;
                Ok(Some(Self(path)))
            }
            Err(error) => Err(error.into()),
        }
    }
}

impl Drop for WarmLock {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_file(&self.0) {
            eprintln!("semdiff: cannot remove {}: {error}", self.0.display());
        }
    }
}

/// Summaries for the current repository state; empty when the cache is cold,
/// in which case `warm_program impact --warm` is started in the background
/// (unless there is no program to start), reading the render's `config`. Best effort: a repository we cannot
/// key just gets no badges.
pub fn cached_summaries(
    directory: &Path,
    warm_program: Option<&Path>,
    config: Option<&Path>,
) -> HashMap<String, ImpactSummary> {
    let Ok((repo, workdir)) = open_repository(directory) else {
        return HashMap::new();
    };
    let cache = cache_directory(&repo);
    // Without a cache file there is nothing to look up, and listing the changed
    // files for the key can be the slowest part of a render. The warm-up
    // always keys the state itself: a key from here could be stale by the
    // time it runs.
    if fs::read_dir(&cache).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().starts_with("impact-"))
    }) {
        let Ok((changed, key)) = ChangedFiles::of(&repo, &workdir).and_then(|changed| {
            let key = state_key(&repo, &workdir, &changed)?;
            Ok((changed, key))
        }) else {
            return HashMap::new();
        };
        if let Some(file) = fresh_cache_file(&cache_path(&cache, &key), &workdir) {
            // Only here: a state without counts is likely still being edited.
            if let Err(error) = changed.remember(&repo, &workdir) {
                eprintln!("semdiff: cannot remember the changed files: {error}");
            }
            return file
                .entities
                .into_iter()
                .filter_map(|(id, summary)| Some((id, summary.ok()?)))
                .collect();
        }
    }
    if let Some(program) = warm_program.filter(|_| !lock_is_fresh(&cache)) {
        let mut command = Command::new(program);
        command
            .args(["impact", "--warm"])
            .current_dir(directory)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(config) = config {
            command.env("SEMDIFF_CONFIG", config);
        }
        // Own process group, so poorgit killing the pager does not kill the warm-up.
        #[cfg(unix)]
        command.process_group(0);
        if let Err(error) = command.spawn() {
            eprintln!("semdiff: cannot start the impact warm-up: {error}");
        }
    }
    HashMap::new()
}

/// Fills the cache for the current repository state: the direct consumers and
/// tests of every entity changed between HEAD and the working tree. Returns
/// quietly when another warm-up is running or the state is already cached.
pub fn warm(directory: &Path) -> Result<()> {
    let (repo, root) = open_repository(directory)?;
    let cache = cache_directory(&repo);
    create_cache_directory(&cache)?;
    let changed = ChangedFiles::of(&repo, &root)?;
    let path = cache_path(&cache, &state_key(&repo, &root, &changed)?);
    let Some(_lock) = WarmLock::acquire(&cache)? else {
        return Ok(());
    };
    if fresh_cache_file(&path, &root).is_some() {
        return Ok(());
    }

    let source = if changed.head.is_empty() {
        DiffSource::Staged(None)
    } else {
        DiffSource::WorkingTreeVsCommit("HEAD".to_owned())
    };
    let repository = ImpactRepository::of_git(&repo, root);
    let ids = changed_entity_ids_building(&repository, directory, &source);
    let listed = ids.as_deref().unwrap_or_default();
    let summaries = map_in_parallel(listed, |id| {
        report_in(&repository, id, 1)
            .map(|report| report.summary())
            .map_err(|error| format!("{error:#}"))
    });
    let entities: HashMap<_, _> = listed.iter().cloned().zip(summaries).collect();
    let failures: Vec<_> = entities
        .iter()
        .filter_map(|(id, summary)| Some((id, summary.as_ref().err()?)))
        .collect();
    for (id, message) in &failures {
        eprintln!("semdiff: {id}: {message}");
    }
    let everything_failed = !entities.is_empty() && failures.len() == entities.len();
    write_atomically(
        &path,
        &serde_json::to_vec(&CacheFile {
            entities,
            // A graph that failed to build read nothing, and every entity
            // keeps its error.
            worktree_reads: repository
                .tree_reads()
                .map_or_else(|_| BTreeMap::new(), Clone::clone),
        })?,
    )?;
    prune(&cache)?;
    ids?;
    if everything_failed {
        bail!("impact failed for every changed entity");
    }
    Ok(())
}

/// Creates a cache directory inside a git dir. Not recursively: a warm-up that
/// outlives its repository must not bring its git dir back.
pub(crate) fn create_cache_directory(directory: &Path) -> Result<()> {
    match fs::create_dir(directory) {
        Err(error) if error.kind() != ErrorKind::AlreadyExists => Err(error.into()),
        _ => Ok(()),
    }
}

/// Renamed into place so that a reader never sees half a file. The temporary
/// file is this write's own, so concurrent writers of one path, in this
/// process or another, never write into each other's.
pub(crate) fn write_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    static WRITES: AtomicU64 = AtomicU64::new(0);
    if let Some(directory) = path.parent() {
        create_cache_directory(directory)?;
    }
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(format!(
        ".{}-{}.tmp",
        std::process::id(),
        WRITES.fetch_add(1, Ordering::Relaxed)
    ));
    let temporary = PathBuf::from(temporary);
    fs::write(&temporary, bytes)?;
    fs::rename(&temporary, path)?;
    Ok(())
}

fn prune(directory: &Path) -> Result<()> {
    let mut files = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("impact-") && name.ends_with(".json") {
            files.push((entry.metadata()?.modified()?, entry.path()));
        }
    }
    files.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    for (_, path) in files.into_iter().skip(KEYS_KEPT) {
        fs::remove_file(path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg_attr(
        not(any(feature = "lang-typescript", feature = "lang-rust")),
        allow(dead_code)
    )]
    fn commit_all(repo: &git2::Repository) -> Result<()> {
        let mut index = repo.index()?;
        index.add_all(["*"], git2::IndexAddOption::DEFAULT, None)?;
        index.write()?;
        let tree = repo.find_tree(index.write_tree()?)?;
        let author = git2::Signature::now("test", "test@example.com")?;
        repo.commit(Some("HEAD"), &author, &author, "base", &tree, &[])?;
        Ok(())
    }

    #[test]
    fn keeps_the_latest_keys() -> Result<()> {
        let directory = tempfile::tempdir()?;
        for index in 0..5 {
            fs::write(directory.path().join(format!("impact-{index}.json")), "{}")?;
            std::thread::sleep(Duration::from_millis(15));
        }
        fs::write(directory.path().join("warm.lock"), "")?;
        prune(directory.path())?;
        let mut kept: Vec<String> = fs::read_dir(directory.path())?
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect::<Result<_>>()?;
        kept.sort();
        assert_eq!(
            kept,
            [
                "impact-2.json",
                "impact-3.json",
                "impact-4.json",
                "warm.lock"
            ]
        );
        Ok(())
    }

    #[cfg(unix)]
    fn warm_up_arguments(directory: &Path, cached: bool, config: Option<&Path>) -> Result<String> {
        use std::os::unix::fs::PermissionsExt;

        git2::Repository::init(directory)?;
        let (repo, workdir) = open_repository(directory)?;
        let cache = cache_directory(&repo);
        fs::create_dir_all(&cache)?;
        if cached {
            fs::write(cache.join("impact-other.json"), "{}")?;
        }
        let output = directory.join("seen");
        let program = directory.join("warm.sh");
        // Renamed into place so a reader never sees the file half written.
        fs::write(
            &program,
            format!(
                "#!/bin/sh\necho \"$* ${{SEMDIFF_CONFIG:-}}\" > {0}.tmp && mv {0}.tmp {0}\n",
                output.display()
            ),
        )?;
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755))?;
        assert!(cached_summaries(&workdir, Some(&program), config).is_empty());
        for _ in 0..100 {
            if let Ok(seen) = fs::read_to_string(&output) {
                return Ok(seen.trim().to_owned());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        bail!("the warm-up never ran")
    }

    #[cfg(unix)]
    #[test]
    fn a_render_starts_the_warm_up_with_or_without_cache_files() -> Result<()> {
        for cached in [false, true] {
            let directory = tempfile::tempdir()?;
            assert_eq!(
                warm_up_arguments(directory.path(), cached, None)?,
                "impact --warm"
            );
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn the_warm_up_reads_the_render_s_config() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let config = directory.path().join("custom.toml");
        assert_eq!(
            warm_up_arguments(directory.path(), false, Some(&config))?,
            format!("impact --warm {}", config.display())
        );
        Ok(())
    }

    #[test]
    fn a_write_never_recreates_a_deleted_git_dir() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let git_dir = directory.path().join(".git");
        assert!(write_atomically(&git_dir.join("semdiff").join("impact-key.json"), b"{}").is_err());
        assert!(!git_dir.exists());
        Ok(())
    }

    /// `git status` does not see an ignored file, but the graph reads one
    /// that a `tsconfig.json` extends.
    #[cfg(feature = "lang-typescript")]
    #[test]
    fn an_edit_to_an_ignored_extended_config_is_no_cache_hit() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        let repo = git2::Repository::init(root)?;
        fs::create_dir_all(root.join(".generated"))?;
        fs::create_dir_all(root.join("src"))?;
        fs::write(root.join(".gitignore"), ".generated/\n")?;
        let base = root.join(".generated/base.json");
        fs::write(
            &base,
            "{\"compilerOptions\": {\"paths\": {\"@/*\": [\"../src/*\"]}}}",
        )?;
        fs::write(
            root.join("tsconfig.json"),
            "{\"extends\": \"./.generated/base.json\"}",
        )?;
        fs::write(root.join("src/a.ts"), "export function a() {}\n")?;
        fs::write(
            root.join("use.ts"),
            "import { a } from '@/a';\nexport function u() { a() }\n",
        )?;
        commit_all(&repo)?;
        fs::write(root.join("src/a.ts"), "export function a() { return 1; }\n")?;
        let consumers = || {
            cached_summaries(root, None, None)
                .get("src/a.ts::function::a")
                .map(|summary| summary.consumers)
        };
        warm(root)?;
        assert_eq!(consumers(), Some(1));
        fs::write(&base, "{\"compilerOptions\": {\"paths\": {}}}")?;
        assert_eq!(consumers(), None);
        warm(root)?;
        assert_eq!(consumers(), Some(0));
        Ok(())
    }

    /// Two crates, where `app` calls `helper` in `core`, which is edited
    /// after the commit.
    #[cfg(feature = "lang-rust")]
    fn edited_helper_with_one_consumer(root: &Path) -> Result<git2::Repository> {
        let repo = git2::Repository::init(root)?;
        fs::create_dir_all(root.join("core/src"))?;
        fs::create_dir_all(root.join("app/src"))?;
        fs::write(
            root.join("core/Cargo.toml"),
            "[package]\nname = \"core-lib\"\n",
        )?;
        fs::write(root.join("core/src/lib.rs"), "pub fn helper() {}\n")?;
        fs::write(root.join("app/Cargo.toml"), "[package]\nname = \"app\"\n")?;
        fs::write(
            root.join("app/src/lib.rs"),
            "use core_lib::helper;\npub fn f() { helper(); }\n",
        )?;
        commit_all(&repo)?;
        fs::write(
            root.join("core/src/lib.rs"),
            "pub fn helper() -> u8 { 1 }\n",
        )?;
        Ok(repo)
    }

    #[cfg(feature = "lang-rust")]
    fn helper_consumers(root: &Path) -> Option<usize> {
        cached_summaries(root, None, None)
            .get("core/src/lib.rs::function::helper")
            .map(|summary| summary.consumers)
    }

    #[cfg(feature = "lang-rust")]
    #[test]
    fn an_edit_to_a_cargo_manifest_is_no_cache_hit() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        edited_helper_with_one_consumer(root)?;
        warm(root)?;
        assert_eq!(helper_consumers(root), Some(1));
        fs::write(
            root.join("core/Cargo.toml"),
            "[package]\nname = \"core-renamed\"\n",
        )?;
        assert_eq!(helper_consumers(root), None);
        warm(root)?;
        assert_eq!(helper_consumers(root), Some(0));
        Ok(())
    }

    /// Staging keeps the remembered list of changed files, which must still
    /// notice an edit to a file that was not on it.
    #[cfg(feature = "lang-rust")]
    #[test]
    fn staging_keeps_the_badges_and_a_later_edit_drops_them() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        let repo = edited_helper_with_one_consumer(root)?;
        warm(root)?;
        // Old enough for the hit to remember the list.
        std::thread::sleep(Duration::from_millis(250));
        assert_eq!(helper_consumers(root), Some(1));
        let mut index = repo.index()?;
        index.add_path(Path::new("core/src/lib.rs"))?;
        index.write()?;
        assert_eq!(helper_consumers(root), Some(1), "staged");
        fs::write(
            root.join("app/src/lib.rs"),
            "use core_lib::helper;\npub fn f() { helper(); }\npub fn g() { helper(); }\n",
        )?;
        assert_eq!(helper_consumers(root), None, "edited");
        warm(root)?;
        assert_eq!(helper_consumers(root), Some(2));
        Ok(())
    }

    fn key_of(repo: &Repository, workdir: &Path) -> Result<String> {
        state_key(repo, workdir, &ChangedFiles::of(repo, workdir)?)
    }

    #[test]
    fn the_key_covers_ignored_graph_settings() -> Result<()> {
        for name in [".semrc", ".semignore"] {
            let directory = tempfile::tempdir()?;
            git2::Repository::init(directory.path())?;
            let (repo, workdir) = open_repository(directory.path())?;
            fs::write(workdir.join(".gitignore"), format!("{name}\n"))?;
            fs::write(workdir.join(name), "")?;
            let before = key_of(&repo, &workdir)?;
            fs::write(workdir.join(name), "test-dirs = checks\n")?;
            assert_ne!(key_of(&repo, &workdir)?, before, "{name}");
        }
        Ok(())
    }

    #[test]
    fn the_key_covers_attribute_files_outside_the_tree() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let created = git2::Repository::init(directory.path())?;
        // Outside the working tree, where `git status` would not list it.
        let elsewhere = tempfile::tempdir()?;
        let global = elsewhere.path().join("attributes");
        created
            .config()?
            .set_str("core.attributesFile", &global.to_string_lossy())?;
        let (repo, workdir) = open_repository(directory.path())?;
        for file in [repo.common_dir().join("info/attributes"), global] {
            if let Some(parent) = file.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&file, "")?;
            let before = key_of(&repo, &workdir)?;
            fs::write(&file, "*.cfg semdiff=json\n")?;
            assert_ne!(key_of(&repo, &workdir)?, before, "{}", file.display());
        }
        Ok(())
    }

    #[test]
    fn a_held_lock_blocks_a_second_warm_up() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let first = WarmLock::acquire(directory.path())?;
        assert!(first.is_some());
        assert!(WarmLock::acquire(directory.path())?.is_none());
        drop(first);
        assert!(WarmLock::acquire(directory.path())?.is_some());
        Ok(())
    }
}
