//! The extraction recorded as it is, so that a change to it shows every
//! difference. Review a diff here like any snapshot.
#![cfg(all(
    feature = "lang-typescript",
    feature = "lang-rust",
    feature = "lang-go",
    feature = "lang-python",
    feature = "lang-json",
    feature = "lang-yaml",
    feature = "lang-markdown",
    feature = "lang-lua",
    feature = "lang-toml",
    feature = "lang-css",
    feature = "lang-html",
    feature = "lang-swift",
    feature = "lang-shell",
    feature = "lang-csharp",
))]
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::Result;
use ignore::WalkBuilder;
use semdiff_core::{EntityRecord, Languages, extract_entities};

#[path = "support/golden.rs"]
mod golden;
use golden::{corpus_name, corpus_roots, corpus_settings, fixture_settings, fixture_trees};

/// Paths relative to `root`, sorted, honouring .gitignore.
pub fn source_files(root: &Path) -> Result<Vec<String>> {
    let mut files = Vec::new();
    for entry in WalkBuilder::new(root)
        .require_git(false)
        .git_global(false)
        .hidden(false)
        .filter_entry(|entry| entry.file_name() != ".git")
        .build()
    {
        let entry = entry?;
        if entry.file_type().is_some_and(|kind| kind.is_file()) {
            files.push(
                entry
                    .path()
                    .strip_prefix(root)?
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
        }
    }
    files.sort();
    Ok(files)
}

/// Every file under `root`; a file nothing extracts is `None`.
fn entities_by_file(root: &Path) -> Result<BTreeMap<String, Option<Vec<EntityRecord>>>> {
    source_files(root)?
        .into_iter()
        .map(|file| {
            let source = fs::read_to_string(root.join(&file)).ok();
            let entities =
                source.and_then(|source| extract_entities(&Languages::default(), &file, &source));
            Ok((file, entities))
        })
        .collect()
}

#[test]
fn golden_entities_of_every_fixture_side() -> Result<()> {
    let settings = fixture_settings();
    for (name, tree) in fixture_trees()? {
        // Its languages come from its attributes, which extraction alone
        // does not read: the snapshot would hold no entities.
        if tree.join(".gitattributes").exists() {
            continue;
        }
        let entities = entities_by_file(&tree)?;
        settings.bind(|| insta::assert_json_snapshot!(name, entities));
    }
    Ok(())
}

#[test]
#[ignore = "needs SEMDIFF_GOLDEN_CORPUS"]
fn golden_entities_of_the_corpus() -> Result<()> {
    let settings = corpus_settings("entities")?;
    for root in corpus_roots()? {
        for (file, entities) in entities_by_file(&root)? {
            if let Some(entities) = entities {
                let name = corpus_name(&root, &file);
                settings.bind(|| insta::assert_json_snapshot!(name, entities));
            }
        }
    }
    Ok(())
}
