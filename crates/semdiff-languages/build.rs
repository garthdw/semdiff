//! Sets `SEMDIFF_LANGUAGES_ID`, a hash of everything that can change what a
//! language finds in a file.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

fn main() -> Result<(), Box<dyn Error>> {
    let mut sources = vec![
        PathBuf::from("Cargo.toml"),
        PathBuf::from("src"),
        PathBuf::from("../tree-sitter"),
    ];
    for entry in fs::read_dir("..")? {
        let name = entry?.file_name();
        if name.to_string_lossy().starts_with("semdiff-lang-") {
            sources.push(Path::new("..").join(name).join("src"));
        }
    }
    println!(
        "cargo:rustc-env=SEMDIFF_LANGUAGES_ID={}",
        semdiff_source_id::source_id(&sources)?
    );
    Ok(())
}
