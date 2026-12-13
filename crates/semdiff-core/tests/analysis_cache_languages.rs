//! Toggling a language and the analysis cache. `Registry` state is
//! process-wide, so this binary holds one test.
#![cfg(all(feature = "lang-python", feature = "lang-typescript"))]

use std::fs;

use anyhow::Result;
use semdiff_core::Registry;
use semdiff_core::graph::Graph;

#[path = "support/harness.rs"]
mod harness;
use harness::TestRepo;

#[path = "support/analysis_cache.rs"]
mod analysis_cache;
use analysis_cache::{names, tamper};

#[test]
fn toggling_a_language_keeps_the_entries_of_the_others_and_its_own() -> Result<()> {
    let case = TestRepo::new()?;
    fs::write(case.path().join("a.py"), "def pyprice():\n    pass\n")?;
    fs::write(case.path().join("b.ts"), "export function tsprice() {}\n")?;
    Graph::build(case.path())?;
    tamper(&case, "pyprice")?;
    tamper(&case, "tsprice")?;

    Registry::disable("python")?;
    let without_python = Graph::build(case.path())?;
    assert!(names(&without_python, "a.py").is_empty());
    assert_eq!(names(&without_python, "b.ts"), ["xxxxxxx"]);

    Registry::enable("python")?;
    let with_python = Graph::build(case.path())?;
    assert_eq!(names(&with_python, "a.py"), ["xxxxxxx"]);
    assert_eq!(names(&with_python, "b.ts"), ["xxxxxxx"]);
    Ok(())
}
