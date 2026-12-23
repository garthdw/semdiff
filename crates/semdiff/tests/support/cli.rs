use std::ffi::OsStr;
use std::path::Path;
use std::process::{Command, Output};

use anyhow::{Result, ensure};

/// `program` run in `directory`, so that it and any semdiff it starts read
/// neither the developer's config nor start a detached warm-up that would
/// still be writing to `directory` as the test deletes it.
pub fn isolated(program: impl AsRef<OsStr>, directory: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .current_dir(directory)
        .env_remove("SEMDIFF_CONFIG")
        .env("SEMDIFF_NO_WARM", "1")
        .env("XDG_CONFIG_HOME", directory);
    command
}

/// What the program printed, or what it said as it failed.
pub fn stdout_of(output: Output) -> Result<String> {
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}
