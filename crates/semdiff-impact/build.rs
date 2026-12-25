//! Sets `SEMDIFF_ANALYSIS_ID`, a hash of everything but the languages that can
//! change what `analysis::analyse` finds in a file: the analysis cache names
//! its files by it and by `Languages::source_id`, so a rebuild that changes
//! neither keeps the cache warm.

use std::error::Error;
use std::path::PathBuf;

/// The files and folders that decide what `analyse` finds. Leaving one out
/// makes the cache give stale answers, so a module that one of these starts
/// to use belongs here too, unless it can't change the result:
/// `cache.rs` can't, nor can `git/open.rs` and `parallel.rs` of `semdiff-core`.
const ANALYSIS: &[&str] = &[
    "src/analysis.rs",
    "src/analysis_cache.rs",
    "src/completeness.rs",
    "../semdiff-core/src/languages",
    "../semdiff-core/src/languages.rs",
];

fn main() -> Result<(), Box<dyn Error>> {
    let sources: Vec<_> = ANALYSIS.iter().map(PathBuf::from).collect();
    println!(
        "cargo:rustc-env=SEMDIFF_ANALYSIS_ID={}",
        semdiff_source_id::source_id(&sources)?
    );
    Ok(())
}
