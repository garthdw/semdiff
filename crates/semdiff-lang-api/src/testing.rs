//! What the tests of the languages, and of what uses them, share.

use std::path::{Path, PathBuf};

use tree_sitter::Language as Grammar;

use crate::extract::Entity;
use crate::syntax::Syntax;
use crate::tokens::parse_tree;
use crate::{Body, Language, LanguagePlugin, LanguageSet, extract_entities};

pub fn ids(entities: &[Entity]) -> Vec<&str> {
    entities.iter().map(|entity| entity.id.as_str()).collect()
}

/// The names of the grammar kinds of `body`'s statements.
pub fn statement_kind_names<'g>(grammar: &'g Grammar, body: &Body) -> Vec<&'g str> {
    body.statements
        .iter()
        .map(|(_, kind)| {
            grammar
                .node_kind_for_id(*kind)
                .expect("statement kind known to its grammar")
        })
        .collect()
}

pub fn syntax(language: &dyn LanguagePlugin, source: &str) -> Syntax {
    Syntax::new(
        parse_tree(language, source).expect("parse"),
        source,
        language.grammar(),
    )
}

pub fn entities(language: Language, path: &str, source: &str) -> Vec<Entity> {
    extract_entities(language, path, source).expect("entities")
}

pub fn breadcrumbs(language: Language, path: &str, source: &str) -> Vec<String> {
    let entities = entities(language, path, source);
    entities
        .iter()
        .map(|entity| {
            let mut names = vec![entity.name.as_str()];
            let mut parent = entity.parent;
            while let Some(index) = parent {
                let Some(ancestor) = entities.get(index) else {
                    break;
                };
                names.push(&ancestor.name);
                parent = ancestor.parent;
            }
            names.reverse();
            names.join(" > ")
        })
        .collect()
}

pub fn tokens(language: &dyn LanguagePlugin, source: &str) -> Vec<String> {
    let syntax = syntax(language, source);
    language
        .leaves(&syntax, &[])
        .leaves
        .iter()
        .filter_map(|leaf| source.get(leaf.bytes.clone()))
        .map(str::to_owned)
        .collect()
}

/// (path, source) of every file in `tests/fixtures` of a language in `languages`.
pub fn fixture_sources(languages: LanguageSet) -> Vec<(String, String)> {
    let mut paths = Vec::new();
    collect_sources(
        languages,
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures"),
        &mut paths,
    );
    assert!(!paths.is_empty());
    paths
        .iter()
        .map(|path| {
            let source = std::fs::read_to_string(path).expect("fixture source");
            (path.to_string_lossy().replace('\\', "/"), source)
        })
        .collect()
}

fn collect_sources(languages: LanguageSet, directory: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).expect("fixture directory") {
        let path = entry.expect("fixture entry").path();
        if path.is_dir() {
            collect_sources(languages, &path, found);
        } else if languages.by_extension(&path.to_string_lossy()).is_some() {
            found.push(path);
        }
    }
}
