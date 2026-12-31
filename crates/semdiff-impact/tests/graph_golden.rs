//! Dependents, tests, verdicts and text search recorded as they are, so that
//! each change to the graph shows. Review a diff here like any snapshot.
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::PathBuf;

use anyhow::{Context, Result};
use semdiff_core::Languages;
use semdiff_core::git::DiffSource;
use semdiff_impact::repository::{Entity, Repository};
use serde_json::{Value, json};

use semdiff_test_support::golden::{
    corpus_name, corpus_roots, corpus_settings, fixture_settings, fixture_trees,
};

/// More files than this per corpus root would take hours.
const CORPUS_FILES_PER_ROOT: usize = 200;

fn describe(entity: &Entity) -> String {
    format!(
        "{} {} {} {}:{}-{}",
        entity.id, entity.kind, entity.name, entity.file, entity.start_line, entity.end_line
    )
}

fn impact_view(repository: &Repository, id: &str, depth: usize) -> Result<Value> {
    let Some(impact) = repository.impact(id, depth)? else {
        return Ok(Value::Null);
    };
    Ok(json!({
        "dependents": impact.dependents.iter()
            .map(|dependent| format!("{} {}", dependent.depth, describe(&dependent.entity)))
            .collect::<Vec<_>>(),
        "tests": impact.tests.iter()
            .map(|test| format!("{} {}", if test.direct { "direct" } else { "indirect" }, describe(&test.entity)))
            .collect::<Vec<_>>(),
        "complete": impact.verdict.complete(),
        "incompleteBecause": serde_json::to_value(&impact.verdict.incomplete_because)?,
        "possibleCallers": serde_json::to_value(&impact.verdict.possible_callers)?,
    }))
}

/// Entity id to its impact at each depth.
fn impacts(
    repository: &Repository,
    entities: &[&Entity],
    depths: &[usize],
) -> Result<BTreeMap<String, BTreeMap<String, Value>>> {
    entities
        .iter()
        .map(|entity| {
            let by_depth = depths
                .iter()
                .map(|&depth| {
                    Ok((
                        format!("depth {depth}"),
                        impact_view(repository, &entity.id, depth)?,
                    ))
                })
                .collect::<Result<_>>()?;
            Ok((entity.id.clone(), by_depth))
        })
        .collect()
}

#[test]
fn golden_impact_of_every_m4_entity() -> Result<()> {
    let settings = fixture_settings();
    for (name, tree) in fixture_trees()? {
        let Some(case) = name
            .strip_prefix("m4__")
            .and_then(|case| case.strip_suffix("__after"))
        else {
            continue;
        };
        let repository = Repository::open(&Languages::new(semdiff_languages::ALL), &tree);
        let entities = repository.entities()?;
        let searches: BTreeMap<String, Vec<String>> = [entities.first(), entities.last()]
            .into_iter()
            .flatten()
            .map(|entity| {
                let pattern = format!(r"\b{}\b", regex::escape(&entity.name));
                let hits = repository.grep(&pattern)?;
                Ok((
                    pattern,
                    hits.iter()
                        .map(|hit| format!("{}:{}", hit.file, hit.line))
                        .collect(),
                ))
            })
            .collect::<Result<_>>()?;
        let recorded = json!({
            "impacts": impacts(&repository, &entities.iter().collect::<Vec<_>>(), &[1, 2, 0])?,
            "grep": searches,
        });
        settings.bind(|| insta::assert_json_snapshot!(format!("graph__m4__{case}"), recorded));
    }
    Ok(())
}

#[test]
#[ignore = "needs SEMDIFF_GOLDEN_CORPUS; run with --profile profiling"]
fn golden_impact_in_the_corpus() -> Result<()> {
    let settings = corpus_settings("impact")?;
    for root in corpus_roots()? {
        let repository = Repository::open(&Languages::new(semdiff_languages::ALL), &root);
        let mut by_file: BTreeMap<&str, Vec<&Entity>> = BTreeMap::new();
        let entities = repository.entities()?;
        for entity in &entities {
            by_file
                .entry(entity.file.as_str())
                .or_default()
                .push(entity);
        }
        for (file, entities) in by_file.into_iter().take(CORPUS_FILES_PER_ROOT) {
            let recorded = impacts(&repository, &entities, &[0])?;
            let name = corpus_name(&root, file);
            settings.bind(|| insta::assert_json_snapshot!(name, recorded));
        }
    }
    Ok(())
}

#[test]
#[ignore = "run by scripts/graph-diff"]
fn edges_of_the_last_commit() -> Result<()> {
    let repositories = env::var_os("SEMDIFF_EDGES_REPOS").context("SEMDIFF_EDGES_REPOS")?;
    let out = PathBuf::from(env::var_os("SEMDIFF_EDGES_OUT").context("SEMDIFF_EDGES_OUT")?);
    let languages = Languages::new(semdiff_languages::ALL);
    let source = DiffSource::Range {
        from: "HEAD".to_owned(),
        to: "HEAD".to_owned(),
    };
    for root in env::split_paths(&repositories) {
        let name = root.file_name().context("repository name")?;
        let repository = Repository::of_diff(&languages, &root, &source)
            .with_context(|| root.display().to_string())?;
        let edges: BTreeSet<_> = repository.edges()?.collect();
        // Named so once complete: the script keeps what is there.
        let partial = out.join("partial");
        let mut file = BufWriter::new(File::create(&partial)?);
        for (used, user) in edges {
            writeln!(file, "{used}\t{user}")?;
        }
        file.flush()?;
        fs::rename(partial, out.join(name).with_added_extension("tsv"))?;
    }
    Ok(())
}
