//! The per-file analysis cache under the git common dir, on tests/fixtures/m4.
#![cfg_attr(not(feature = "lang-typescript"), allow(dead_code, unused_imports))]

use std::fs;

use anyhow::{Context, Result};
use semdiff_core::graph::Graph;

#[path = "support/harness.rs"]
mod harness;
use harness::{TestRepo, git};

#[path = "support/analysis_cache.rs"]
mod analysis_cache;
use analysis_cache::{cache_files, names, tamper};

const FORMAT_PRICE: &str = "src/cart.ts::function::formatPrice";

#[cfg(feature = "lang-typescript")]
#[test]
fn a_warm_build_answers_as_the_cold_one_did() -> Result<()> {
    let case = TestRepo::unstaged("consumers")?;
    let cold = Graph::build(case.path())?;
    cache_files(&case)?;
    let warm = Graph::build(case.path())?;
    assert_eq!(cold.entities(), warm.entities());
    assert!(!warm.dependents(FORMAT_PRICE).is_empty());
    assert_eq!(cold.dependents(FORMAT_PRICE), warm.dependents(FORMAT_PRICE));
    Ok(())
}

#[cfg(feature = "lang-typescript")]
#[test]
fn an_edit_misses_only_its_file() -> Result<()> {
    let case = TestRepo::unstaged("consumers")?;
    Graph::build(case.path())?;
    tamper(&case, "formatPrice")?;
    tamper(&case, "lazyFormat")?;
    let events = case.path().join("src/events.ts");
    fs::write(
        &events,
        format!(
            "{}\nexport function added() {{}}\n",
            fs::read_to_string(&events)?
        ),
    )?;
    let graph = Graph::build(case.path())?;
    assert!(names(&graph, "src/cart.ts").contains(&"xxxxxxxxxxx".to_owned()));
    assert!(names(&graph, "src/events.ts").contains(&"lazyFormat".to_owned()));
    assert!(graph.entity("src/events.ts::function::added").is_some());
    Ok(())
}

#[cfg(feature = "lang-typescript")]
#[test]
fn other_test_dirs_miss_only_the_files_they_mark() -> Result<()> {
    let case = TestRepo::unstaged("consumers")?;
    fs::create_dir(case.path().join("custom"))?;
    fs::write(
        case.path().join("custom/tools.ts"),
        "export function sharpen() {}\n",
    )?;
    Graph::build(case.path())?;
    tamper(&case, "formatPrice")?;
    tamper(&case, "sharpen")?;
    fs::write(case.path().join(".semrc"), "test-dirs = custom\n")?;
    let graph = Graph::build(case.path())?;
    assert!(names(&graph, "src/cart.ts").contains(&"xxxxxxxxxxx".to_owned()));
    assert!(names(&graph, "custom/tools.ts").contains(&"sharpen".to_owned()));
    Ok(())
}

#[cfg(feature = "lang-typescript")]
#[test]
fn a_linked_worktree_shares_the_cache() -> Result<()> {
    let case = TestRepo::unstaged("consumers")?;
    case.commit("after")?;
    Graph::build(case.path())?;
    tamper(&case, "formatPrice")?;
    let linked = tempfile::TempDir::new()?;
    let tree = linked.path().join("linked");
    git(
        case.path(),
        &["worktree", "add", "--detach", &tree.to_string_lossy()],
    )?;
    let graph = Graph::build(&tree)?;
    assert!(names(&graph, "src/cart.ts").contains(&"xxxxxxxxxxx".to_owned()));
    Ok(())
}

#[cfg(feature = "lang-typescript")]
#[test]
fn a_corrupt_cache_is_ignored_and_replaced() -> Result<()> {
    let case = TestRepo::unstaged("consumers")?;
    let expected = Graph::build(case.path())?;
    let files = cache_files(&case)?;
    for path in &files {
        fs::write(path, [1, 2, 3])?;
    }
    let graph = Graph::build(case.path())?;
    assert_eq!(graph.entities(), expected.entities());
    assert!(fs::metadata(files.first().context("a cache file")?)?.len() > 3);
    Ok(())
}

#[cfg(feature = "lang-python")]
#[test]
fn a_directory_outside_git_has_no_cache() -> Result<()> {
    let directory = tempfile::TempDir::new()?;
    fs::write(directory.path().join("a.py"), "def f(): pass\n")?;
    assert_eq!(Graph::build(directory.path())?.entities().len(), 1);
    assert!(!directory.path().join(".git").exists());
    Ok(())
}
