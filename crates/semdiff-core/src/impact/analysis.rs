//! What a file gives on its own, before any other file is known: its
//! entities, which are tests, and its references. The analysis cache keeps
//! it per file.

use serde::{Deserialize, Serialize};

use crate::languages::Languages;
use semdiff_lang_api::extract::{Entity, LineIndex};
use semdiff_lang_api::syntax::Syntax;
use semdiff_lang_api::tokens;
use semdiff_lang_api::{GraphLanguage, Name, Names, References, TestCandidate};

/// A file over this size with a line over it is not parsed: some grammars
/// take minutes on one huge line (minified bundles, data dumps).
pub(crate) const PATHOLOGICAL_LIMIT: usize = 6 * 1024 * 1024;

/// What a file gives, found apart from the others: its entities
/// with whether each is a test, references, the name it declares and the
/// lines of the interface members that are no entity.
#[derive(Serialize, Deserialize)]
pub(crate) struct Analysed {
    pub(crate) entities: Vec<Entity>,
    pub(crate) tests: Vec<bool>,
    /// Whether each entity is only declared, without a body.
    pub(crate) declared: Vec<bool>,
    pub(crate) names: Names,
    pub(crate) found: References<Name>,
    pub(crate) declared_name: Option<String>,
    pub(crate) spec_lines: Vec<(usize, usize)>,
}

/// What `analyse` reads of a file besides its path and text: the analysis
/// cache keys on it.
pub(crate) struct Inputs {
    /// The enabled language of code that takes the file.
    pub(crate) language: Option<GraphLanguage>,
    pub(crate) in_test_file: bool,
}

impl Inputs {
    pub(crate) fn of(
        path: &str,
        source: &str,
        test_dirs: &[String],
        languages: &Languages,
    ) -> Self {
        Self {
            language: languages
                .for_file(path, source)
                .and_then(|language| language.graph()),
            in_test_file: is_test_path(path, test_dirs),
        }
    }
}

/// `None` for a file no language of code takes, one that does not parse, and
/// one too large to parse.
pub(crate) fn analyse(
    path: &str,
    source: &str,
    test_dirs: &[String],
    languages: &Languages,
) -> Option<Analysed> {
    if is_pathological(source) {
        return None;
    }
    let Inputs {
        language,
        in_test_file,
    } = Inputs::of(path, source, test_dirs, languages);
    let language = language?;
    let syntax = Syntax::new(
        tokens::parse_tree_in_full(language, source)?,
        source,
        language.grammar(),
    );
    let mut entities = language.extract_entities(path, &syntax)?;
    // A deferred hash means nothing without this file's syntax tree.
    for entity in &mut entities {
        entity.structural_hash = None;
    }
    let found = language.references(&syntax);
    let tests = entities
        .iter()
        .map(|entity| {
            let parent = entity.parent.and_then(|parent| entities.get(parent));
            let candidate = TestCandidate::of(path, entity, parent, source);
            is_test_entity(&entity.name, in_test_file, candidate.declaration)
                || language.is_test(&candidate)
        })
        .collect();
    let declared = entities
        .iter()
        .map(|entity| {
            let parent = entity.parent.and_then(|parent| entities.get(parent))?;
            let text = source
                .get(entity.span.start_byte..entity.span.end_byte)
                .unwrap_or_default();
            Some(language.declares_only(&parent.kind, &entity.kind, text))
        })
        .map(|declared| declared.unwrap_or(false))
        .collect();
    let lines = LineIndex::new(source);
    let spec_lines = found
        .specs
        .iter()
        .map(|spec| {
            (
                lines.line_of(spec.span.start),
                lines.line_of(spec.span.end.saturating_sub(1)),
            )
        })
        .collect();
    let declared_name = language.declared_name(&syntax);
    let (names, found) = found.intern();
    Some(Analysed {
        entities,
        tests,
        declared,
        names,
        found,
        declared_name,
        spec_lines,
    })
}

fn is_pathological(source: &str) -> bool {
    source.len() > PATHOLOGICAL_LIMIT
        && source
            .as_bytes()
            .split(|&byte| byte == b'\n')
            .any(|line| line.len() > PATHOLOGICAL_LIMIT)
}

// Test detection, adapted from sem-core (Ataraxy Labs, MIT OR Apache-2.0,
// licences in `third-party/`).

const TEST_TOKENS: &[&str] = &["test", "tests", "spec", "specs"];

const TEST_DIRECTORIES: &[&str] = &[
    "e2e",
    "cypress",
    "playwright",
    "testing",
    "fixtures",
    "fixture",
    "benchmarks",
    "benchmark",
    "__tests__",
    "__mocks__",
];

const TEST_FILE_PATTERNS: &[&str] = &["_test.", ".test.", "_spec.", ".spec."];

const TEST_MARKERS: &[&str] = &[
    "#[test]",
    "#[cfg(test)]",
    "@Test",
    "@pytest",
    "@test",
    "describe(",
    "it(",
    "test(",
];

pub(crate) fn is_test_path(path: &str, test_dirs: &[String]) -> bool {
    let lower = path.to_lowercase();
    let file_name = lower.rsplit('/').next().unwrap_or_default();
    if TEST_FILE_PATTERNS
        .iter()
        .any(|pattern| file_name.contains(pattern))
    {
        return true;
    }
    lower
        .split('/')
        .filter(|component| !component.is_empty())
        .any(|component| {
            TEST_DIRECTORIES.contains(&component)
                || test_dirs
                    .iter()
                    .any(|dir| dir.eq_ignore_ascii_case(component))
                || component
                    .split(['-', '_', '.'])
                    .any(|token| TEST_TOKENS.contains(&token))
        })
}

/// A marker counts at the start of a word: `it(` is not in `submit(`.
fn has_test_marker(content: &str) -> bool {
    TEST_MARKERS.iter().any(|marker| {
        content.match_indices(marker).any(|(at, _)| {
            !content
                .get(..at)
                .and_then(|before| before.chars().next_back())
                .is_some_and(|before| before.is_alphanumeric() || before == '_')
        })
    })
}

fn is_test_entity(name: &str, in_test_file: bool, content: &str) -> bool {
    let named_like_a_test = ["test_", "Test", "it_", "describe_", "spec_"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
        || name.ends_with("_test")
        || name.ends_with("Test");
    named_like_a_test || (in_test_file && has_test_marker(content))
}
