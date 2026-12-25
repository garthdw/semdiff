//! A hash of the source that something cached was made by, for a build script
//! to give the crate it builds.

use std::env;
use std::error::Error;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

use xxhash_rust::xxh3::Xxh3;

/// A hash of the files and folders `sources` (relative to the crate being
/// built), the lock file, the crate's features and the compiler. Cargo runs
/// the build script again when one of them changes.
pub fn source_id(sources: &[PathBuf]) -> Result<String, Box<dyn Error>> {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);
    let mut files = Vec::new();
    for source in sources {
        let path = manifest.join(source);
        println!("cargo:rerun-if-changed={}", path.display());
        if path.is_dir() {
            collect(&path, &mut files)?;
        } else if path.is_file() {
            files.push(path);
        } else {
            return Err(format!("{} does not exist", path.display()).into());
        }
    }
    files.sort();

    let mut hasher = Xxh3::new();
    let mut add = |bytes: &[u8]| {
        hasher.update(&bytes.len().to_le_bytes());
        hasher.update(bytes);
    };
    for file in files {
        add(file.strip_prefix(&manifest)?.to_string_lossy().as_bytes());
        add(&fs::read(&file)?);
    }
    // Watched only when present: Cargo reruns a build script on every build
    // while a path it watches is missing.
    let lock = manifest.join("../../Cargo.lock");
    match fs::read(&lock) {
        Ok(bytes) => {
            println!("cargo:rerun-if-changed={}", lock.display());
            add(&bytes);
        }
        Err(error) if error.kind() == ErrorKind::NotFound => add(b"no lock file"),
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
    Ok(format!("{:032x}", hasher.digest128()))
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
