//! Fixture trees and snapshot settings shared by the golden tests.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// Fixture trees by snapshot name: `m0`, `m1__<case>__<side>` and
/// `m4__<case>__<side>`.
pub fn fixture_trees() -> Result<Vec<(String, PathBuf)>> {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    let mut trees = vec![("m0".to_owned(), fixtures.join("m0"))];
    for suite in ["m1", "m4"] {
        let mut cases = fs::read_dir(fixtures.join(suite))?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<Vec<_>, _>>()?;
        cases.sort();
        for case in cases {
            let name = case.file_name().context("case name")?.to_string_lossy();
            for side in ["before", "after"] {
                if case.join(side).is_dir() {
                    trees.push((format!("{suite}__{name}__{side}"), case.join(side)));
                }
            }
        }
    }
    Ok(trees)
}

pub fn corpus_roots() -> Result<Vec<PathBuf>> {
    let roots = env::var("SEMDIFF_GOLDEN_CORPUS").context("SEMDIFF_GOLDEN_CORPUS")?;
    Ok(env::split_paths(&roots).collect())
}

/// `<root basename>__<relative path>`, one snapshot name per corpus file.
pub fn corpus_name(root: &Path, file: &str) -> String {
    let base = root.file_name().map_or_else(
        || "root".to_owned(),
        |base| base.to_string_lossy().into_owned(),
    );
    format!("{base}__{}", file.replace('/', "__"))
}

fn settings_at(directory: &Path) -> insta::Settings {
    let mut settings = insta::Settings::new();
    settings.set_snapshot_path(directory);
    settings.set_prepend_module_to_snapshot(false);
    settings.set_omit_expression(true);
    settings
}

/// Checked in next to the test, under `snapshots/golden`.
pub fn fixture_settings() -> insta::Settings {
    settings_at(Path::new("snapshots/golden"))
}

/// Outside the repository: `$SEMDIFF_GOLDEN_DIR` or `~/.cache/semdiff/golden`,
/// then `kind`.
pub fn corpus_settings(kind: &str) -> Result<insta::Settings> {
    let directory = match env::var_os("SEMDIFF_GOLDEN_DIR") {
        Some(directory) => PathBuf::from(directory),
        None => PathBuf::from(env::var_os("HOME").context("HOME")?).join(".cache/semdiff/golden"),
    };
    Ok(settings_at(&directory.join(kind)))
}
