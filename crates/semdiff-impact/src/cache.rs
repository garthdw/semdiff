//! The directory and files that the impact caches share.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::Result;
use gix::Repository;

pub(crate) fn cache_directory(repo: &Repository) -> PathBuf {
    repo.common_dir().join("semdiff")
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
