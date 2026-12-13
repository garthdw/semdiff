use std::ffi::OsStr;
use std::path::Path;
use std::process::Command;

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
