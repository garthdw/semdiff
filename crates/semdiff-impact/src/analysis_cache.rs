//! What `analysis::analyse` finds in a file depends on its text, its path, its
//! language (when that is enabled) and whether the test directories make it
//! a test path. With the words of the text (`Facts`), it is kept per file,
//! keyed by a hash of those. Parse trees cannot be kept: a hit costs a decode,
//! not a parse. Each file's facts are their own byte blob, so reading the
//! store only splits it: only the hits are decoded (in parallel), and a
//! rewrite copies the other blobs as they are.
//!
//! The store is under the git common dir (never committed), shared by every
//! worktree of the repository: another language set or other test
//! directories are other keys, not a reason to drop entries. Each build has
//! its own files, named by a hash of the source that can change the analysis
//! (`build_id`), and reads only its own: a
//! rebuild that changes none of that source stays warm. A build's entries
//! are spread over `SHARDS` files by key, so an edit rewrites one of them.
//! A rewrite reads its file again and renames the result into place:
//! concurrent processes never leave a half-written file, and at worst one's
//! new entries are lost and analysed again later.
//!
//! An entry stays for `RETAIN_DAYS` after the last day a build used it (so
//! switching branches back and forth stays warm), and so does any other file
//! in the store after its last write (another format's, an earlier semdiff's
//! per-worktree file). Past `MAX_BYTES` the least recently written files
//! go, other builds' before this one's. Any problem with a file only means
//! its entries are missing: the cache must never fail or change an answer.
//! An entry has a checksum, as most damaged ones still decode.
//! The format is not self-describing: the stored types must not use serde
//! attributes that need that (`untagged`, `flatten`, `skip_serializing_if`).

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use xxhash_rust::xxh3::Xxh3;

use crate::analysis::{Analysed, Inputs, analyse};
use crate::cache::{cache_directory, create_cache_directory, write_atomically};
use crate::completeness::Words;
use semdiff_core::Languages;
use semdiff_core::git::open::open_repository;
use semdiff_core::parallel::map_in_parallel;

/// Bump when the shape of what is stored changes: it names the files. A
/// change in what `analyse` returns for the same input is covered by the
/// build in the file names.
const FORMAT: u32 = 20;

/// How long an entry no build used is kept, in days.
const RETAIN_DAYS: u32 = 14;

/// Past this size of the store, the least recently written files are removed,
/// down to four fifths of it so that the next writes do not remove again.
const MAX_BYTES: u64 = 500 * 1024 * 1024;

/// How many files a build's entries are spread over.
const SHARDS: u8 = 64;

/// Days since the epoch.
fn day(time: SystemTime) -> u32 {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    u32::try_from(seconds / 86_400).unwrap_or(u32::MAX)
}

/// What a build keeps of a file. The prefixes of dynamic lookups are not
/// kept: finding them costs under a millisecond on zed.
#[derive(Serialize, Deserialize)]
pub(crate) struct Facts {
    pub(crate) analysed: Option<Analysed>,
    pub(crate) words: Words,
}

fn facts(path: &str, source: &str, test_dirs: &[String], languages: &Languages) -> Facts {
    Facts {
        analysed: analyse(path, source, test_dirs, languages),
        words: Words::of(source),
    }
}

/// `facts` is the postcard encoding of a `Facts`; `used` is the last day
/// (since the epoch) a build used it.
#[derive(Serialize, Deserialize, Clone, Copy)]
struct Entry<'bytes> {
    key: u128,
    used: u32,
    checksum: u64,
    #[serde(serialize_with = "byte_string")]
    facts: &'bytes [u8],
}

impl<'bytes> Entry<'bytes> {
    fn new(key: u128, used: u32, facts: &'bytes [u8]) -> Self {
        Self {
            key,
            used,
            checksum: Self::checksum_of(key, used, facts),
            facts,
        }
    }

    fn checksum_of(key: u128, used: u32, facts: &[u8]) -> u64 {
        let mut hasher = Xxh3::new();
        hasher.update(&key.to_le_bytes());
        hasher.update(&used.to_le_bytes());
        hasher.update(facts);
        hasher.digest()
    }

    fn is_undamaged(&self) -> bool {
        self.checksum == Self::checksum_of(self.key, self.used, self.facts)
    }
}

/// serde writes a `[u8]` as a sequence, a call per byte. postcard writes a
/// byte string the same way, a length and the bytes, but as one copy.
fn byte_string<S: serde::Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_bytes(bytes)
}

/// The entries of a store file, damaged ones included; none when it is
/// missing or can't be split into them.
fn entries(bytes: &[u8]) -> Vec<Entry<'_>> {
    postcard::from_bytes(bytes).unwrap_or_default()
}

fn shard_of(key: u128) -> u8 {
    let [low, ..] = key.to_le_bytes();
    low % SHARDS
}

fn read(file: &Path) -> Vec<u8> {
    match fs::read(file) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => Vec::new(),
        Err(error) => {
            eprintln!("semdiff: cannot read {}: {error}", file.display());
            Vec::new()
        }
    }
}

pub(crate) struct AnalysisCache {
    directory: PathBuf,
    /// Where a semdiff before the shared store kept a file per worktree.
    earlier_directories: [PathBuf; 2],
    /// The running build's `build_id`, in its file names.
    build: String,
    today: u32,
    max_bytes: u64,
}

/// Names the source that decides what `facts` finds: this crate's, by
/// `build.rs`, and the languages'.
fn build_id(languages: &Languages) -> String {
    let mut hasher = Xxh3::new();
    for id in [env!("SEMDIFF_ANALYSIS_ID"), languages.source_id()] {
        hasher.update(id.as_bytes());
    }
    format!("{:032x}", hasher.digest128())
}

impl AnalysisCache {
    /// None outside a git repository.
    pub(crate) fn open(root: &Path, languages: &Languages) -> Option<Self> {
        Self::open_as(root, build_id(languages), day(SystemTime::now()), MAX_BYTES)
    }

    fn open_as(root: &Path, build: String, today: u32, max_bytes: u64) -> Option<Self> {
        let (repo, _) = open_repository(root).ok()?;
        let common = cache_directory(&repo);
        Some(Self {
            directory: common.join("analysis"),
            earlier_directories: [common, repo.path().join("semdiff")],
            build,
            today,
            max_bytes,
        })
    }

    /// A hash of everything `facts` reads.
    fn key(path: &str, source: &str, test_dirs: &[String], languages: &Languages) -> u128 {
        let inputs = Inputs::of(path, source, test_dirs, languages);
        let mut hasher = Xxh3::new();
        let language = inputs.language.map_or("", |language| language.info().name);
        for text in [language, path] {
            hasher.update(&text.len().to_le_bytes());
            hasher.update(text.as_bytes());
        }
        hasher.update(&[u8::from(inputs.in_test_file)]);
        hasher.update(source.as_bytes());
        hasher.digest128()
    }

    fn file(&self, shard: u8) -> PathBuf {
        self.directory
            .join(format!("{FORMAT}-{}-{shard:02x}.bin", self.build))
    }

    fn expired(&self, written_or_used: u32) -> bool {
        written_or_used.saturating_add(RETAIN_DAYS) < self.today
    }

    /// Writes `file` with `fresh` in it, and without what expired. The file
    /// is read again first, to keep what other processes wrote to it since.
    fn rewrite(&self, file: &Path, fresh: &[Entry]) -> Result<()> {
        let bytes = read(file);
        let mut kept: BTreeMap<u128, Entry> = entries(&bytes)
            .into_iter()
            .filter(|entry| !self.expired(entry.used) && entry.is_undamaged())
            .map(|entry| (entry.key, entry))
            .collect();
        kept.extend(fresh.iter().map(|entry| (entry.key, *entry)));
        if let Some(parent) = self.directory.parent() {
            create_cache_directory(parent)?;
        }
        let kept: Vec<_> = kept.into_values().collect();
        write_atomically(file, &postcard::to_stdvec(&kept)?)
    }

    /// Removes every file of the store, and every per-worktree file of an
    /// earlier semdiff, that nothing wrote for `RETAIN_DAYS`: a rewrite keeps
    /// no expired entry, so such a store file holds only expired ones. Of
    /// this format's files, keeps only this build's and those of the other
    /// build written last, so that switching between two builds (an
    /// installed one and a development one) keeps both warm. Then, while
    /// those are over `max_bytes`, removes the other build's files, least
    /// recently written first, then this build's the same way: a whole file
    /// goes, so nothing has to be read. A failure is reported per file and
    /// the rest goes on.
    fn sweep(&self) {
        let mut candidates = Vec::new();
        for directory in &self.earlier_directories {
            let Ok(listing) = fs::read_dir(directory) else {
                continue;
            };
            candidates.extend(
                listing
                    .filter_map(Result::ok)
                    .filter(|entry| entry.file_name().to_string_lossy().starts_with("analysis-")),
            );
        }
        match fs::read_dir(&self.directory) {
            Ok(listing) => candidates.extend(listing.filter_map(Result::ok)),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => eprintln!("semdiff: cannot list {}: {error}", self.directory.display()),
        }
        let format = format!("{FORMAT}-");
        let mut files = Vec::new();
        for candidate in candidates {
            let path = candidate.path();
            let Ok((written, size)) = candidate
                .metadata()
                .and_then(|metadata| Ok((metadata.modified()?, metadata.len())))
            else {
                continue;
            };
            if self.expired(day(written)) {
                remove(&path);
            } else if path.parent() == Some(&self.directory)
                && let Some((build, _shard)) = candidate
                    .file_name()
                    .to_string_lossy()
                    .strip_prefix(&format)
                    .and_then(|name| name.strip_suffix(".bin"))
                    .and_then(|name| name.rsplit_once('-'))
            {
                files.push(StoreFile {
                    written,
                    size,
                    path,
                    build: build.to_owned(),
                });
            }
        }
        let newest_other = files
            .iter()
            .filter(|file| file.build != self.build)
            .max_by_key(|file| file.written)
            .map(|file| file.build.clone());
        let (mut kept, older): (Vec<_>, Vec<_>) = files.into_iter().partition(|file| {
            file.build == self.build || Some(&file.build) == newest_other.as_ref()
        });
        for file in older {
            remove(&file.path);
        }
        let total: u64 = kept.iter().map(|file| file.size).sum();
        if total <= self.max_bytes {
            return;
        }
        let mut left = total - self.max_bytes / 5 * 4;
        kept.sort_unstable_by_key(|file| (file.build == self.build, file.written));
        for file in kept {
            if left == 0 {
                break;
            }
            remove(&file.path);
            left = left.saturating_sub(file.size);
        }
    }
}

/// A file of the store in this format, as `sweep` finds it.
struct StoreFile {
    written: SystemTime,
    size: u64,
    path: PathBuf,
    /// The build that wrote it, as its file name holds it.
    build: String,
}

fn remove(file: &Path) {
    match fs::remove_file(file) {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            eprintln!("semdiff: cannot remove {}: {error}", file.display());
        }
        _ => {}
    }
}

/// `analyse_all` with the cache of the repository whose working tree is at
/// `root`.
pub(crate) fn analyse_cached(
    root: &Path,
    sources: &BTreeMap<String, String>,
    test_dirs: &[String],
    languages: &Languages,
) -> Vec<Facts> {
    analyse_all(
        AnalysisCache::open(root, languages).as_ref(),
        sources,
        test_dirs,
        languages,
    )
}

/// The facts of each file, in the order of `sources`, reusing what `cache`
/// holds for files that have not changed.
fn analyse_all(
    cache: Option<&AnalysisCache>,
    sources: &BTreeMap<String, String>,
    test_dirs: &[String],
    languages: &Languages,
) -> Vec<Facts> {
    let items: Vec<_> = sources.iter().collect();
    let Some(cache) = cache else {
        return map_in_parallel(&items, |(path, source)| {
            facts(path, source, test_dirs, languages)
        });
    };
    let keys = map_in_parallel(&items, |(path, source)| {
        AnalysisCache::key(path, source, test_dirs, languages)
    });
    let shards: Vec<u8> = keys
        .iter()
        .map(|key| shard_of(*key))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let files = map_in_parallel(&shards, |shard| read(&cache.file(*shard)));
    let stored: HashMap<u128, Entry> = files
        .iter()
        .flat_map(|bytes| entries(bytes))
        .map(|entry| (entry.key, entry))
        .collect();
    let jobs: Vec<_> = items.iter().zip(&keys).collect();
    let results = map_in_parallel(&jobs, |((path, source), key)| {
        let reused = stored
            .get(*key)
            .filter(|entry| entry.is_undamaged())
            .and_then(|entry| {
                let facts = postcard::from_bytes(entry.facts).ok()?;
                Some((facts, entry))
            });
        if let Some((facts, entry)) = reused {
            // A hit is written again only to say it was used today.
            let stale = entry.used < cache.today;
            (facts, stale.then_some(Cow::Borrowed(entry.facts)))
        } else {
            let facts = facts(path, source, test_dirs, languages);
            let blob = postcard::to_stdvec(&facts)
                .inspect_err(|error| eprintln!("semdiff: cannot encode {path}: {error}"))
                .ok();
            (facts, blob.map(Cow::Owned))
        }
    });
    let (found, blobs): (Vec<_>, Vec<_>) = results.into_iter().unzip();
    let mut fresh: BTreeMap<u8, Vec<Entry>> = BTreeMap::new();
    for (key, blob) in keys.iter().zip(&blobs) {
        if let Some(blob) = blob {
            fresh
                .entry(shard_of(*key))
                .or_default()
                .push(Entry::new(*key, cache.today, blob));
        }
    }
    if !fresh.is_empty() {
        let fresh: Vec<_> = fresh.into_iter().collect();
        let written = map_in_parallel(&fresh, |(shard, entries)| {
            cache.rewrite(&cache.file(*shard), entries)
        });
        // Every shard fails alike, so one report says it all.
        if let Some(error) = written.into_iter().find_map(Result::err) {
            eprintln!("semdiff: cannot write the analysis cache: {error:#}");
        }
        cache.sweep();
    }
    found
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use semdiff_lang_api::LanguageSet;

    use super::*;
    use semdiff_test_support::every_language;

    const BUILD: &str = "build";

    fn today() -> u32 {
        day(SystemTime::now())
    }

    fn key_of(path: &str, text: &str) -> u128 {
        AnalysisCache::key(path, text, &[], &every_language())
    }

    fn analyse_by_extension(
        cache: &AnalysisCache,
        sources: &BTreeMap<String, String>,
    ) -> Vec<Facts> {
        analyse_all(Some(cache), sources, &[], &every_language())
    }

    #[test]
    fn another_source_of_the_languages_is_another_build() {
        let of = |source_id| build_id(&Languages::new(LanguageSet::new(&[], source_id)));
        assert_eq!(of("one"), of("one"));
        assert_ne!(of("one"), of("two"));
    }

    fn cache_on(directory: &tempfile::TempDir, build: &'static str, today: u32) -> AnalysisCache {
        cache_capped(directory, build, today, MAX_BYTES)
    }

    fn cache_capped(
        directory: &tempfile::TempDir,
        build: &'static str,
        today: u32,
        max_bytes: u64,
    ) -> AnalysisCache {
        if git2::Repository::open(directory.path()).is_err() {
            git2::Repository::init(directory.path()).expect("repository");
        }
        AnalysisCache::open_as(directory.path(), build.to_owned(), today, max_bytes).expect("cache")
    }

    fn cache_in(directory: &tempfile::TempDir) -> AnalysisCache {
        cache_on(directory, BUILD, today())
    }

    fn sources(files: &[(&str, &str)]) -> BTreeMap<String, String> {
        files
            .iter()
            .map(|(path, text)| ((*path).to_owned(), (*text).to_owned()))
            .collect()
    }

    /// Stores `blob` as the facts of `path` with `text`, last used on `used`.
    fn put(cache: &AnalysisCache, path: &str, text: &str, used: u32, blob: &[u8]) -> Result<()> {
        let key = key_of(path, text);
        cache.rewrite(&cache.file(shard_of(key)), &[Entry::new(key, used, blob)])
    }

    /// Every entry in the store, by key: its day and blob.
    fn stored(cache: &AnalysisCache) -> BTreeMap<u128, (u32, Vec<u8>)> {
        (0..SHARDS)
            .flat_map(|shard| {
                entries(&read(&cache.file(shard)))
                    .into_iter()
                    .map(|entry| (entry.key, (entry.used, entry.facts.to_vec())))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    fn files(cache: &AnalysisCache) -> Vec<Vec<u8>> {
        (0..SHARDS).map(|shard| read(&cache.file(shard))).collect()
    }

    /// Dates `file` as written at noon of `day`.
    fn set_written(file: &Path, day: u32) -> Result<()> {
        let noon = UNIX_EPOCH + Duration::from_secs(u64::from(day) * 86_400 + 43_200);
        fs::File::options()
            .write(true)
            .open(file)?
            .set_modified(noon)?;
        Ok(())
    }

    /// Dates the store files written since `since` as if `cache` wrote
    /// them on its day.
    fn backdate(cache: &AnalysisCache, since: SystemTime) -> Result<()> {
        for entry in fs::read_dir(&cache.directory)? {
            let path = entry?.path();
            if fs::metadata(&path)?.modified()? >= since {
                set_written(&path, cache.today)?;
            }
        }
        Ok(())
    }

    /// Stores a 64-byte blob for `path` in `cache` and dates its file as
    /// written `days_ago`; returns the file.
    fn aged_file(cache: &AnalysisCache, path: &str, days_ago: u32) -> Result<PathBuf> {
        put(cache, path, "f = 1\n", cache.today, &[0; 64])?;
        let file = cache.file(shard_of(key_of(path, "f = 1\n")));
        set_written(&file, today() - days_ago)?;
        Ok(file)
    }

    /// A path whose key, for `text`, is in another shard than each of `others`.
    fn path_beside(text: &str, others: &[u128]) -> String {
        (0..10_000)
            .map(|index| format!("other-{index}.txt"))
            .find(|path| {
                let shard = shard_of(key_of(path, text));
                others.iter().all(|other| shard_of(*other) != shard)
            })
            .unwrap_or_default()
    }

    #[test]
    fn entries_of_another_build_are_kept_beside_them() -> Result<()> {
        let directory = tempfile::TempDir::new()?;
        let sources = sources(&[("a.txt", "f = 1\n")]);
        let cache = cache_in(&directory);
        analyse_by_extension(&cache, &sources);
        let before = files(&cache);
        let other = cache_on(&directory, "other", today());
        assert!(stored(&other).is_empty());
        analyse_by_extension(&other, &sources);
        assert_eq!(stored(&other).len(), 1);
        assert_eq!(files(&cache), before);
        analyse_by_extension(&cache, &sources);
        assert_eq!(files(&cache), before, "a hit leaves the store as it was");
        Ok(())
    }

    #[test]
    fn of_other_builds_only_the_newest_ones_files_stay() -> Result<()> {
        let directory = tempfile::TempDir::new()?;
        let others = [("third", 3), ("first", 1), ("second", 2)]
            .into_iter()
            .map(|(build, days_ago)| {
                aged_file(&cache_on(&directory, build, today()), "a.txt", days_ago)
            })
            .collect::<Result<Vec<_>>>()?;
        cache_in(&directory).sweep();
        let kept: Vec<bool> = others.iter().map(|file| file.exists()).collect();
        assert_eq!(kept, [false, true, false]);
        Ok(())
    }

    #[test]
    fn switching_back_to_earlier_contents_is_a_hit() -> Result<()> {
        let directory = tempfile::TempDir::new()?;
        let cache = cache_in(&directory);
        let first = sources(&[("a.txt", "f = 1\n")]);
        analyse_by_extension(&cache, &first);
        analyse_by_extension(&cache, &sources(&[("a.txt", "g = 1\n")]));
        let both = files(&cache);
        analyse_by_extension(&cache, &first);
        assert_eq!(files(&cache), both, "a hit leaves the store as it was");
        Ok(())
    }

    #[test]
    fn an_unused_entry_expires_and_a_used_one_stays() -> Result<()> {
        let directory = tempfile::TempDir::new()?;
        let since = SystemTime::now();
        let start = today() - 20;
        let current = sources(&[("a.txt", "f = 1\n"), ("b.txt", "h = 1\n")]);
        let earlier = sources(&[("a.txt", "f = 1\n"), ("b.txt", "g = 1\n")]);
        for build in [&earlier, &current] {
            let cache = cache_on(&directory, BUILD, start);
            analyse_by_extension(&cache, build);
            backdate(&cache, since)?;
        }
        let last_kept = cache_on(&directory, BUILD, start + RETAIN_DAYS);
        analyse_by_extension(&last_kept, &current);
        backdate(&last_kept, since)?;
        assert_eq!(stored(&last_kept).len(), 3);
        let expired = cache_on(&directory, BUILD, start + RETAIN_DAYS + 1);
        analyse_by_extension(&expired, &current);
        let used: Vec<u32> = stored(&expired).values().map(|(used, _)| *used).collect();
        assert_eq!(used, [start + RETAIN_DAYS + 1; 2]);
        Ok(())
    }

    #[test]
    fn a_file_whose_entries_all_expired_is_removed_unread() -> Result<()> {
        let directory = tempfile::TempDir::new()?;
        let since = SystemTime::now();
        let old = cache_on(&directory, BUILD, today() - RETAIN_DAYS - 1);
        put(&old, "gone.txt", "f = 1\n", old.today, &[0xff; 8])?;
        backdate(&old, since)?;
        let gone = old.file(shard_of(key_of("gone.txt", "f = 1\n")));
        assert!(gone.exists());
        let cache = cache_in(&directory);
        let path = path_beside("g = 1\n", &[key_of("gone.txt", "f = 1\n")]);
        analyse_by_extension(&cache, &sources(&[(&path, "g = 1\n")]));
        assert!(!gone.exists());
        assert_eq!(stored(&cache).len(), 1);
        Ok(())
    }

    #[test]
    fn past_the_size_cap_another_builds_files_go_first() -> Result<()> {
        let directory = tempfile::TempDir::new()?;
        let own = aged_file(&cache_in(&directory), "a.txt", 2)?;
        let other = aged_file(&cache_on(&directory, "other", today()), "a.txt", 1)?;
        let total = fs::metadata(&own)?.len() + fs::metadata(&other)?.len();
        cache_capped(&directory, BUILD, today(), total - 1).sweep();
        assert!(own.exists(), "the running build's files go last");
        assert!(!other.exists());
        Ok(())
    }

    #[test]
    fn past_the_size_cap_the_running_builds_oldest_files_go_too() -> Result<()> {
        let directory = tempfile::TempDir::new()?;
        let cache = cache_in(&directory);
        let mut keys = Vec::new();
        let mut written = Vec::new();
        for days_ago in [3, 2, 1] {
            let path = path_beside("f = 1\n", &keys);
            keys.push(key_of(&path, "f = 1\n"));
            written.push(aged_file(&cache, &path, days_ago)?);
        }
        let total: u64 = written
            .iter()
            .map(|file| Ok(fs::metadata(file)?.len()))
            .sum::<Result<u64>>()?;
        cache_capped(&directory, BUILD, today(), total - 1).sweep();
        let [oldest, newer @ ..] = written.as_slice() else {
            anyhow::bail!("three files");
        };
        assert!(!oldest.exists());
        assert!(newer.iter().all(|file| file.exists()));
        Ok(())
    }

    #[test]
    fn files_of_other_versions_stay_until_nothing_wrote_them_for_the_retention() -> Result<()> {
        let directory = tempfile::TempDir::new()?;
        let cache = cache_in(&directory);
        analyse_by_extension(&cache, &sources(&[("a.txt", "f = 1\n")]));
        let [earlier, _] = &cache.earlier_directories;
        let kept = [
            (earlier.join("analysis-0123.bin"), 2),
            (
                cache.directory.join(format!("{}-other.bin", FORMAT + 1)),
                RETAIN_DAYS,
            ),
        ];
        let removed = [
            (
                cache.directory.join(format!("{}-other.bin", FORMAT - 1)),
                RETAIN_DAYS + 1,
            ),
            (earlier.join("analysis-4567.bin.99.tmp"), RETAIN_DAYS + 1),
        ];
        for (file, days_ago) in kept.iter().chain(&removed) {
            fs::write(file, b"x")?;
            set_written(file, today() - days_ago)?;
        }
        cache.sweep();
        assert!(kept.iter().all(|(file, _)| file.exists()));
        assert!(!removed.iter().any(|(file, _)| file.exists()));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_removed_does_not_stop_the_size_cap() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::TempDir::new()?;
        let since = SystemTime::now();
        let old = cache_on(&directory, "other", today() - 1);
        analyse_by_extension(&old, &sources(&[("a.txt", "f = 1\n")]));
        backdate(&old, since)?;
        let [earlier, _] = &old.earlier_directories;
        let stuck = earlier.join("analysis-0123.bin");
        fs::write(&stuck, b"x")?;
        set_written(&stuck, today() - RETAIN_DAYS - 1)?;
        fs::set_permissions(earlier, fs::Permissions::from_mode(0o555))?;
        let cache = cache_capped(&directory, BUILD, today(), 1);
        cache.sweep();
        fs::set_permissions(earlier, fs::Permissions::from_mode(0o755))?;
        assert!(stuck.exists(), "the test needs a file sweep cannot remove");
        assert!(stored(&old).is_empty());
        Ok(())
    }

    #[test]
    fn concurrent_writers_leave_every_file_whole() -> Result<()> {
        let directory = tempfile::TempDir::new()?;
        cache_in(&directory);
        let shared: Vec<_> = (0..10)
            .map(|index| (format!("shared-{index}.txt"), format!("s{index} = 1\n")))
            .collect();
        std::thread::scope(|scope| {
            for writer in 0..8 {
                let directory = &directory;
                let shared = &shared;
                scope.spawn(move || {
                    let cache = cache_in(directory);
                    for round in 0..5 {
                        let mut files: BTreeMap<String, String> = shared.iter().cloned().collect();
                        files.extend((0..40).map(|index| {
                            (
                                format!("w{writer}-{index}.txt"),
                                format!("w{writer}r{round}i{index} = 1\n"),
                            )
                        }));
                        analyse_by_extension(&cache, &files);
                    }
                });
            }
        });
        let cache = cache_in(&directory);
        for shard in 0..SHARDS {
            let bytes = read(&cache.file(shard));
            if !bytes.is_empty() {
                postcard::from_bytes::<Vec<Entry>>(&bytes)?;
            }
        }
        Ok(())
    }

    #[test]
    fn a_corrupt_blob_re_analyses_only_its_file() -> Result<()> {
        let directory = tempfile::TempDir::new()?;
        let cache = cache_in(&directory);
        let sources = sources(&[("a.txt", "f = 1\n"), ("b.txt", "g = 1\n")]);
        analyse_by_extension(&cache, &sources);
        let good = stored(&cache);
        put(&cache, "a.txt", "f = 1\n", cache.today, &[0xff; 8])?;
        let b = cache.file(shard_of(key_of("b.txt", "g = 1\n")));
        let untouched = fs::metadata(&b)?.modified()?;
        let found = analyse_by_extension(&cache, &sources);
        assert!(
            found
                .first()
                .expect("a.txt")
                .words
                .contains(Words::hash("f"))
        );
        assert_eq!(stored(&cache), good);
        if shard_of(key_of("a.txt", "f = 1\n")) != shard_of(key_of("b.txt", "g = 1\n")) {
            assert_eq!(fs::metadata(&b)?.modified()?, untouched);
        }
        Ok(())
    }

    #[test]
    fn a_changed_byte_anywhere_in_the_store_changes_no_answer() -> Result<()> {
        let directory = tempfile::TempDir::new()?;
        let cache = cache_in(&directory);
        let sources = sources(&[("a.txt", "f = 1\n")]);
        let encoded = |found: Vec<Facts>| postcard::to_stdvec(&found);
        let whole = encoded(analyse_by_extension(&cache, &sources))?;
        let file = cache.file(shard_of(key_of("a.txt", "f = 1\n")));
        let bytes = fs::read(&file)?;
        for at in 0..bytes.len() {
            for flipped in [0x01, 0x80] {
                let mut damaged = bytes.clone();
                if let Some(byte) = damaged.get_mut(at) {
                    *byte ^= flipped;
                }
                fs::write(&file, damaged)?;
                let found = encoded(analyse_by_extension(&cache, &sources))?;
                assert_eq!(found, whole, "byte {at} of {}", bytes.len());
                assert_eq!(fs::read(&file)?, bytes, "byte {at} stays damaged");
            }
        }
        Ok(())
    }

    #[test]
    fn a_truncated_file_is_analysed_again_and_rewritten_whole() -> Result<()> {
        let directory = tempfile::TempDir::new()?;
        let cache = cache_in(&directory);
        let sources = sources(&[("a.txt", "f = 1\n")]);
        analyse_by_extension(&cache, &sources);
        let whole = files(&cache);
        let file = cache.file(shard_of(key_of("a.txt", "f = 1\n")));
        let bytes = fs::read(&file)?;
        fs::write(&file, bytes.get(..bytes.len() / 2).unwrap_or_default())?;
        let found = analyse_by_extension(&cache, &sources);
        assert!(
            found
                .first()
                .expect("a.txt")
                .words
                .contains(Words::hash("f"))
        );
        assert_eq!(files(&cache), whole);
        Ok(())
    }

    #[test]
    fn a_hit_takes_its_words_from_the_cache() -> Result<()> {
        let directory = tempfile::TempDir::new()?;
        let cache = cache_in(&directory);
        let other = postcard::to_stdvec(&facts("a.txt", "other = 1\n", &[], &every_language()))?;
        put(&cache, "a.txt", "f = 1\n", cache.today, &other)?;
        let found = analyse_by_extension(&cache, &sources(&[("a.txt", "f = 1\n")]));
        let words = &found.first().expect("one file").words;
        assert!(words.contains(Words::hash("other")));
        assert!(!words.contains(Words::hash("f")));
        Ok(())
    }

    #[test]
    fn a_miss_finds_the_words_of_its_text() {
        let directory = tempfile::TempDir::new().expect("directory");
        let cache = cache_in(&directory);
        for cache in [None, Some(&cache)] {
            let found = analyse_all(
                cache,
                &sources(&[("a.txt", "price_2 = $é1\n")]),
                &[],
                &every_language(),
            );
            let words = &found.first().expect("one file").words;
            assert!(words.contains(Words::hash("price_2")));
            assert!(words.contains(Words::hash("$")));
            assert!(words.contains(Words::hash("1")));
            assert!(!words.contains(Words::hash("price")));
        }
    }

    #[test]
    fn words_that_are_not_sorted_hashes_are_a_corrupt_entry() -> Result<()> {
        let directory = tempfile::TempDir::new()?;
        let cache = cache_in(&directory);
        let source = "b = a\n";
        let mut descending = [Words::hash("a"), Words::hash("b")];
        descending.sort_unstable_by(|left, right| right.cmp(left));
        let descending: Vec<u8> = descending
            .iter()
            .flat_map(|hash| hash.to_le_bytes())
            .collect();
        let unsorted = postcard::to_stdvec(&(None::<Analysed>, descending))?;
        let truncated = postcard::to_stdvec(&(None::<Analysed>, vec![1_u8, 2, 3]))?;
        for blob in [unsorted, truncated] {
            put(&cache, "a.txt", source, cache.today, &blob)?;
            let found = analyse_by_extension(&cache, &sources(&[("a.txt", source)]));
            let words = &found.first().expect("one file").words;
            assert!(words.contains(Words::hash("a")) && words.contains(Words::hash("b")));
        }
        Ok(())
    }

    #[test]
    fn a_blob_is_stored_as_a_sequence_of_bytes_would_be() -> Result<()> {
        let entry = Entry::new(1, 2, &[3, 4, 0xff]);
        let as_sequence =
            postcard::to_stdvec(&(1_u128, 2_u32, entry.checksum, vec![3_u8, 4, 0xff]))?;
        assert_eq!(postcard::to_stdvec(&entry)?, as_sequence);
        Ok(())
    }

    #[test]
    fn what_analyse_finds_survives_the_format() -> Result<()> {
        let source = "import os\n\nclass Cart:\n    def total(self):\n        return price(os.sep)\n\ndef price(item):\n    return item\n";
        let analysed = analyse("cart.py", source, &[], &every_language());
        assert!(analysed.is_some());
        let encoded = postcard::to_stdvec(&analysed)?;
        let decoded: Option<Analysed> = postcard::from_bytes(&encoded)?;
        assert_eq!(postcard::to_stdvec(&decoded)?, encoded);
        Ok(())
    }
}
