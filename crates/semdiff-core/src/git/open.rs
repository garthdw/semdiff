use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use gix::Repository;

/// The repository containing `directory` and its working directory, both by
/// their real paths.
pub(crate) fn open_repository(directory: &Path) -> Result<(Repository, PathBuf)> {
    let repo = gix::discover_opts(
        directory.canonicalize()?,
        gix::discover::upwards::Options::default(),
        open_options(),
    )
    .context("not in a git repository")?;
    let workdir = repo
        .workdir()
        .context("bare repositories are not supported")?
        .to_owned();
    Ok((repo, workdir))
}

/// Like git, refuses another user's repository unless `safe.directory` has it.
pub(crate) fn open_options() -> gix::open::Options {
    gix::open::Options::default()
        .bail_if_untrusted(true)
        // It makes `git add` refuse a file, but `git diff` only warns.
        .config_overrides(["core.safecrlf=false"])
}
