//! Sets `SEMDIFF_ANALYSIS_ID`, a hash of everything that can change what
//! `analysis::analyse` finds in a file: the analysis cache names its files by
//! it, so a rebuild that changes none of it keeps the cache warm.

use std::env;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use xxhash_rust::xxh3::Xxh3;

/// The files and folders under `src/` that decide what `analyse` finds.
/// Leaving one out makes the cache give stale answers, so a module that one of
/// these starts to use belongs here too, unless it can't change the result:
/// `git/open.rs`, `impact/cache.rs` and `parallel.rs` can't.
const ANALYSIS: &[&str] = &[
    "extract.rs",
    "impact/analysis.rs",
    "impact/analysis_cache.rs",
    "impact/completeness.rs",
    "languages",
    "languages.rs",
    "line_diff.rs",
    "model.rs",
    "semdiff_core.rs",
    "syntax.rs",
    "tokens.rs",
];

fn main() -> Result<(), Box<dyn Error>> {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);
    let source = manifest.join("src");
    let lock = manifest.join("../../Cargo.lock");
    println!("cargo:rerun-if-changed={}", source.display());

    let mut files = Vec::new();
    for name in ANALYSIS {
        let path = source.join(name);
        if path.is_dir() {
            collect(&path, &mut files)?;
        } else if path.is_file() {
            files.push(path);
        } else {
            return Err(format!("src/{name} is part of the analysis but does not exist").into());
        }
    }
    files.sort();

    let mut hasher = Xxh3::new();
    let mut add = |bytes: &[u8]| {
        hasher.update(&bytes.len().to_le_bytes());
        hasher.update(bytes);
    };
    for file in files {
        add(file.strip_prefix(&source)?.to_string_lossy().as_bytes());
        add(&fs::read(&file)?);
    }
    // Watched only when present: Cargo reruns a build script on every build
    // while a path it watches is missing.
    match fs::read(&lock) {
        Ok(bytes) => {
            println!("cargo:rerun-if-changed={}", lock.display());
            add(&bytes);
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => add(b"no lock file"),
        Err(error) => return Err(error.into()),
    }
    let mut features: Vec<String> = env::vars()
        .map(|(name, _)| name)
        .filter(|name| name.starts_with("CARGO_FEATURE_"))
        .collect();
    features.sort();
    for feature in features {
        add(feature.as_bytes());
    }
    add(&Command::new(env::var("RUSTC")?).arg("-vV").output()?.stdout);

    println!(
        "cargo:rustc-env=SEMDIFF_ANALYSIS_ID={:032x}",
        hasher.digest128()
    );
    Ok(())
}

fn collect(directory: &Path, files: &mut Vec<PathBuf>) -> Result<(), Box<dyn Error>> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        // Editor swap and backup files and `.DS_Store` come and go while
        // editing; hashing them would start the cache cold for nothing.
        if name.starts_with('.') || name.ends_with('~') {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            collect(&path, files)?;
        } else {
            files.push(path);
        }
    }
    Ok(())
}
