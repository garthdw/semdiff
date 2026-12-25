//! The consumer counts that entity headers carry, on tests/fixtures/m4.

use std::collections::HashMap;

use anyhow::Result;
use semdiff_core::{DiffSource, ImpactSummary, diff};
use semdiff_impact::impact_diff;
use semdiff_impact::repository::Repository;
use semdiff_render::{RenderOptions, render};
use semdiff_test_support::{TestRepo, every_language};

/// The unstaged changes of a fixture, with the counts `impact` has for them.
fn rendered(case: &TestRepo, impact: HashMap<String, ImpactSummary>) -> Result<String> {
    let source = DiffSource::WorkingTreeVsIndex;
    let report = diff(&every_language(), case.path(), &source, &[])?;
    let options = RenderOptions {
        impact,
        ..RenderOptions::default()
    };
    Ok(render(&report, &options))
}

/// The entity headers of a fixture whose counts are all known.
fn headers(case: &str) -> Result<Vec<String>> {
    let case = TestRepo::unstaged(case)?;
    let repository = Repository::discover(&every_language(), case.path())?;
    let impact = impact_diff(&repository, case.path(), &DiffSource::WorkingTreeVsIndex, 1)?
        .reports
        .into_iter()
        .map(|report| (report.entity.id.clone(), report.summary()))
        .collect();
    Ok(rendered(&case, impact)?
        .lines()
        .filter(|line| line.starts_with("── "))
        .map(str::to_owned)
        .collect())
}

#[test]
fn headers_carry_the_badge_of_a_warm_summary() -> Result<()> {
    assert_eq!(
        headers("consumers")?,
        [
            "── L1–3  ↳ 3 consumers · 1 test · 1 possible",
            "── L5–7 deleted  ↳ ~1 consumer still references it",
            "── Cart L8–10  ↳ 1 consumer",
        ]
    );
    Ok(())
}

#[test]
fn go_headers_carry_test_and_possible_badges() -> Result<()> {
    assert_eq!(
        headers("go_consumers")?,
        [
            "── L13–15  ↳ 2 consumers · 3 tests",
            "── Cart L21–27  ↳ 3 consumers",
            "── L33 deleted",
        ]
    );
    Ok(())
}

#[test]
fn python_headers_carry_test_and_possible_badges() -> Result<()> {
    assert_eq!(
        headers("py_consumers")?,
        [
            "── L8–9  ↳ 3 consumers · 3 tests",
            "── Cart L19–20  ↳ 2 consumers · 1 test · 1 possible",
            "── L26–27 deleted",
        ]
    );
    Ok(())
}

#[test]
fn lua_headers_carry_possible_badges() -> Result<()> {
    assert_eq!(
        headers("lua_consumers")?,
        [
            "── M L7–9  ↳ 1 consumer · 2 tests · 1 possible",
            "── M › total L11–17  ↳ 1 consumer · 2 possible",
            "── M L19–21 deleted",
        ]
    );
    Ok(())
}

#[test]
fn headers_without_counts_carry_no_badge() -> Result<()> {
    let case = TestRepo::unstaged("consumers")?;
    assert!(!rendered(&case, HashMap::new())?.contains('↳'));
    Ok(())
}
