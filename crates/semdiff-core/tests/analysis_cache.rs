//! The per-file analysis cache under the git common dir, on tests/fixtures/m4.
#![cfg_attr(not(feature = "lang-typescript"), allow(dead_code, unused_imports))]

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use semdiff_core::Languages;
use semdiff_core::graph::Graph;

#[path = "support/harness.rs"]
mod harness;
use harness::{TestRepo, git};

const FORMAT_PRICE: &str = "src/cart.ts::function::formatPrice";

fn cache_files(case: &TestRepo) -> Result<Vec<PathBuf>> {
    let directory = case.repo.commondir().join("semdiff").join("analysis");
    let files = fs::read_dir(&directory)
        .with_context(|| format!("no {}", directory.display()))?
        .map(|entry| Ok(entry?.path()))
        .collect::<Result<Vec<_>>>()?;
    ensure!(!files.is_empty(), "no analysis cache file");
    Ok(files)
}

/// Renames `name` to as many `x`s in every cache file (the format is
/// binary), to see later whether the cache or the source answered.
fn tamper(case: &TestRepo, name: &str) -> Result<()> {
    let mut found = false;
    for path in cache_files(case)? {
        let mut bytes = fs::read(&path)?;
        for start in 0..bytes.len().saturating_sub(name.len()) {
            if bytes.get(start..start + name.len()) == Some(name.as_bytes()) {
                bytes[start..start + name.len()].fill(b'x');
                found = true;
            }
        }
        fs::write(path, bytes)?;
    }
    ensure!(found, "{name} in cache");
    Ok(())
}

fn names(graph: &Graph, file: &str) -> Vec<String> {
    graph
        .file_entities(file)
        .iter()
        .map(|node| node.name.clone())
        .collect()
}

#[cfg(feature = "lang-typescript")]
#[test]
fn a_warm_build_answers_as_the_cold_one_did() -> Result<()> {
    let case = TestRepo::unstaged("consumers")?;
    let cold = Graph::build(&Languages::default(), case.path())?;
    cache_files(&case)?;
    let warm = Graph::build(&Languages::default(), case.path())?;
    assert_eq!(cold.entities(), warm.entities());
    assert!(!warm.dependents(FORMAT_PRICE).is_empty());
    assert_eq!(cold.dependents(FORMAT_PRICE), warm.dependents(FORMAT_PRICE));
    Ok(())
}

#[cfg(feature = "lang-typescript")]
#[test]
fn an_edit_misses_only_its_file() -> Result<()> {
    let case = TestRepo::unstaged("consumers")?;
    Graph::build(&Languages::default(), case.path())?;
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
    let graph = Graph::build(&Languages::default(), case.path())?;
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
    Graph::build(&Languages::default(), case.path())?;
    tamper(&case, "formatPrice")?;
    tamper(&case, "sharpen")?;
    fs::write(case.path().join(".semrc"), "test-dirs = custom\n")?;
    let graph = Graph::build(&Languages::default(), case.path())?;
    assert!(names(&graph, "src/cart.ts").contains(&"xxxxxxxxxxx".to_owned()));
    assert!(names(&graph, "custom/tools.ts").contains(&"sharpen".to_owned()));
    Ok(())
}

#[cfg(feature = "lang-typescript")]
#[test]
fn a_linked_worktree_shares_the_cache() -> Result<()> {
    let case = TestRepo::unstaged("consumers")?;
    case.commit("after")?;
    Graph::build(&Languages::default(), case.path())?;
    tamper(&case, "formatPrice")?;
    let linked = tempfile::TempDir::new()?;
    let tree = linked.path().join("linked");
    git(
        case.path(),
        &["worktree", "add", "--detach", &tree.to_string_lossy()],
    )?;
    let graph = Graph::build(&Languages::default(), &tree)?;
    assert!(names(&graph, "src/cart.ts").contains(&"xxxxxxxxxxx".to_owned()));
    Ok(())
}

#[cfg(feature = "lang-typescript")]
#[test]
fn a_corrupt_cache_is_ignored_and_replaced() -> Result<()> {
    let case = TestRepo::unstaged("consumers")?;
    let expected = Graph::build(&Languages::default(), case.path())?;
    let files = cache_files(&case)?;
    for path in &files {
        fs::write(path, [1, 2, 3])?;
    }
    let graph = Graph::build(&Languages::default(), case.path())?;
    assert_eq!(graph.entities(), expected.entities());
    assert!(fs::metadata(files.first().context("a cache file")?)?.len() > 3);
    Ok(())
}

#[cfg(feature = "lang-python")]
#[test]
fn a_directory_outside_git_has_no_cache() -> Result<()> {
    let directory = tempfile::TempDir::new()?;
    fs::write(directory.path().join("a.py"), "def f(): pass\n")?;
    assert_eq!(
        Graph::build(&Languages::default(), directory.path())?
            .entities()
            .len(),
        1
    );
    assert!(!directory.path().join(".git").exists());
    Ok(())
}

#[cfg(all(feature = "lang-python", feature = "lang-typescript"))]
#[test]
fn toggling_a_language_keeps_the_entries_of_the_others_and_its_own() -> Result<()> {
    let case = TestRepo::new()?;
    fs::write(case.path().join("a.py"), "def pyprice():\n    pass\n")?;
    fs::write(case.path().join("b.ts"), "export function tsprice() {}\n")?;
    Graph::build(&Languages::default(), case.path())?;
    tamper(&case, "pyprice")?;
    tamper(&case, "tsprice")?;

    let mut languages = Languages::default();
    languages.set_enabled("python", false)?;
    let without_python = Graph::build(&languages, case.path())?;
    assert!(names(&without_python, "a.py").is_empty());
    assert_eq!(names(&without_python, "b.ts"), ["xxxxxxx"]);

    let with_python = Graph::build(&Languages::default(), case.path())?;
    assert_eq!(names(&with_python, "a.py"), ["xxxxxxx"]);
    assert_eq!(names(&with_python, "b.ts"), ["xxxxxxx"]);
    Ok(())
}
