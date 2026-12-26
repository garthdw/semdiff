//! Sets `SEMDIFF_ANALYSIS_ID`, a hash of everything but the languages that can
//! change what `analysis::analyse` finds in a file: the analysis cache names
//! its files by it and by `Languages::source_id`, so a rebuild that changes
//! neither keeps the cache warm. `SEMDIFF_COUNTS_ID` is the same for the
//! counts that `impact_cache` keeps, which more of the source can change, and
//! for the list of `changed_files`.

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

/// Whole crates, though not all of their source can change a count: one cold
/// start costs a warm-up, but a file left out gives stale counts.
const COUNTS: &[&str] = &["src", "../semdiff-core/src", "../semdiff-staging/src"];

fn main() -> Result<(), Box<dyn Error>> {
    for (name, sources) in [
        ("SEMDIFF_ANALYSIS_ID", ANALYSIS),
        ("SEMDIFF_COUNTS_ID", COUNTS),
    ] {
        let sources: Vec<_> = sources.iter().map(PathBuf::from).collect();
        println!(
            "cargo:rustc-env={name}={}",
            semdiff_source_id::source_id(&sources)?
        );
    }
    Ok(())
}
