//! Who consumes an entity. Graph answers come from `Repository`; an entity
//! that no longer exists in the working tree (deleted) is answered by what
//! still mentions its name.

use std::collections::HashSet;
use std::path::Path;
use std::thread;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::git::DiffSource;
use crate::languages::{Language, Registry, TestCandidate, map_in_parallel};
use crate::model::SCHEMA_VERSION;
use crate::repository::{Entity, Impact, Kind, PossibleCaller, Reason, Repository, Site};
use crate::{diff, map_changes};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImpactReport {
    pub schema_version: u32,
    pub entity: ImpactTarget,
    pub basis: ImpactBasis,
    /// Depth asked for; 0 is unlimited.
    pub depth: usize,
    /// False when the graph found places that may call the entity but cannot say.
    pub complete: bool,
    pub incomplete_reasons: Vec<Reason>,
    /// Entities that use the target, nearest first; tests are not among them.
    pub dependents: Vec<ImpactItem>,
    /// Tests that reach the target at any depth.
    pub tests: Vec<ImpactItem>,
    pub possible_callers: Vec<PossibleCaller>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ImpactBasis {
    /// The impact graph.
    Graph,
    /// Whole-word text matches mapped to the entity holding them (the target
    /// is not in the working tree, so the graph cannot answer).
    Textual,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImpactTarget {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub breadcrumb: Vec<String>,
    pub file: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImpactItem {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub breadcrumb: Vec<String>,
    pub file: String,
    pub line: usize,
    pub end_line: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub depth: Option<usize>,
    /// Tests only: whether the test is a direct dependent (depth 1).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direct: Option<bool>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImpactDiffReport {
    pub schema_version: u32,
    pub reports: Vec<ImpactReport>,
    /// Changed entities whose impact could not be worked out; the rest are
    /// still reported.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<ImpactFailure>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct ImpactFailure {
    pub id: String,
    pub error: String,
}

/// The results of `ids`, split into reports and failures. Only every entity
/// failing is an error.
fn gathered<T>(ids: &[String], results: Vec<Result<T>>) -> Result<(Vec<T>, Vec<ImpactFailure>)> {
    let mut reports = Vec::new();
    let mut failures = Vec::new();
    for (id, result) in ids.iter().zip(results) {
        match result {
            Ok(report) => reports.push(report),
            Err(error) => failures.push(ImpactFailure {
                id: id.clone(),
                error: format!("{error:#}"),
            }),
        }
    }
    if reports.is_empty()
        && let Some(failure) = failures.first()
    {
        bail!(
            "impact failed for every changed entity: {}: {}",
            failure.id,
            failure.error
        );
    }
    Ok((reports, failures))
}

/// What a badge says about one entity: direct consumers, direct tests,
/// places that may call it, and whether the counts come from a name search.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImpactSummary {
    pub consumers: usize,
    pub tests: usize,
    pub possible: usize,
    pub approximate: bool,
}

fn plural(count: usize, noun: &str) -> String {
    format!("{count} {noun}{}", if count == 1 { "" } else { "s" })
}

impl ImpactSummary {
    /// The text after `↳ `, or `None` when there is nothing to say.
    pub fn badge(&self, deleted: bool) -> Option<String> {
        let mut parts = Vec::new();
        if self.consumers > 0 {
            let approximate = if self.approximate { "~" } else { "" };
            let still = match (deleted, self.consumers) {
                (false, _) => "",
                (true, 1) => " still references it",
                (true, _) => " still reference it",
            };
            parts.push(format!(
                "{approximate}{}{still}",
                plural(self.consumers, "consumer")
            ));
        }
        if self.tests > 0 {
            parts.push(plural(self.tests, "test"));
        }
        if self.possible > 0 {
            let count = if self.possible > 99 {
                "99+".to_owned()
            } else {
                self.possible.to_string()
            };
            parts.push(format!("{count} possible"));
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }
}

impl ImpactReport {
    pub fn summary(&self) -> ImpactSummary {
        ImpactSummary {
            consumers: self
                .dependents
                .iter()
                .filter(|item| item.depth.is_none_or(|depth| depth == 1))
                .count(),
            tests: self
                .tests
                .iter()
                .filter(|test| test.direct == Some(true))
                .count(),
            possible: if self.complete {
                0
            } else {
                self.possible_callers.len()
            },
            approximate: self.basis == ImpactBasis::Textual,
        }
    }
}

impl ImpactItem {
    fn new(entity: Entity, depth: Option<usize>, direct: Option<bool>) -> Self {
        Self {
            breadcrumb: entity.breadcrumb,
            id: entity.id,
            name: entity.name,
            kind: entity.kind,
            file: entity.file,
            line: entity.start_line,
            end_line: entity.end_line,
            depth,
            direct,
        }
    }
}

/// `file`, entity kind and the names from the entity's own id:
/// `src/cart.ts::class::Cart::addItem`.
fn split_id(id: &str) -> (&str, &str, Vec<&str>) {
    let mut parts = id.split("::");
    let file = parts.next().unwrap_or_default();
    let kind = parts.next().unwrap_or_default();
    (file, kind, parts.collect())
}

fn target_of(id: &str, kind: &str, breadcrumb: Vec<String>) -> ImpactTarget {
    let (file, _, _) = split_id(id);
    ImpactTarget {
        id: id.to_owned(),
        name: breadcrumb.last().cloned().unwrap_or_default(),
        kind: kind.to_owned(),
        breadcrumb,
        file: file.to_owned(),
    }
}

fn graph_report(id: &str, depth: usize, impact: Impact) -> ImpactReport {
    let dependents = impact
        .dependents
        .into_iter()
        .map(|dependent| ImpactItem::new(dependent.entity, Some(dependent.depth), None))
        .collect();
    let tests = impact
        .tests
        .into_iter()
        .map(|test| ImpactItem::new(test.entity, None, Some(test.direct)))
        .collect();
    ImpactReport {
        schema_version: SCHEMA_VERSION,
        entity: target_of(id, &impact.entity.kind, impact.entity.breadcrumb),
        basis: ImpactBasis::Graph,
        depth,
        complete: impact.verdict.complete,
        incomplete_reasons: impact.verdict.incomplete_because,
        dependents,
        tests,
        possible_callers: impact.verdict.possible_callers,
    }
}

/// For a language whose calls the graph cannot follow: the places that mention
/// the target's name and that the graph did not list are possible callers, and
/// the report is incomplete however the graph judged it.
fn add_name_matches(
    repository: &Repository,
    language: Language,
    target: &Entity,
    report: &mut ImpactReport,
) -> Result<()> {
    let known: HashSet<&str> = report
        .dependents
        .iter()
        .chain(&report.tests)
        .map(|item| item.id.as_str())
        .chain([target.id.as_str()])
        .collect();
    let mut found: Vec<PossibleCaller> = Vec::new();
    let mut tests: Vec<ImpactItem> = Vec::new();
    let name = language.base_name(&target.name);
    for hit in repository.grep(&format!(r"\b{}\b", regex::escape(name)))? {
        let holder = repository.entity_at(&hit.file, hit.line)?;
        if holder
            .as_ref()
            .is_some_and(|holder| known.contains(holder.id.as_str()))
        {
            continue;
        }
        let (name, kind) = holder
            .as_ref()
            .map_or((hit.file.as_str(), "module"), |holder| {
                (holder.name.as_str(), holder.kind.as_str())
            });
        let is_test = repository
            .languages()
            .for_path(&hit.file)
            .is_some_and(|language| {
                language.is_test(&TestCandidate {
                    file: &hit.file,
                    kind,
                    name,
                    declaration: "",
                    parent: None,
                })
            });
        if is_test {
            let entity = holder.clone().unwrap_or_else(|| Entity {
                breadcrumb: vec![hit.file.clone(), language.module_name().to_owned()],
                id: format!("{}::module::imports", hit.file),
                name: language.module_name().to_owned(),
                kind: kind.to_owned(),
                file: hit.file.clone(),
                start_line: hit.line,
                end_line: hit.line,
            });
            if tests.iter().all(|test: &ImpactItem| test.id != entity.id) {
                tests.push(ImpactItem::new(entity, None, Some(true)));
            }
            continue;
        }
        let site = Site {
            kind: Kind::NameMatch,
            line: hit.line,
            via: None,
        };
        match found
            .iter_mut()
            .find(|caller| caller.file == hit.file && caller.name == name)
        {
            Some(caller) => caller.sites.push(site),
            None => found.push(PossibleCaller {
                name: name.to_owned(),
                kind: kind.to_owned(),
                file: hit.file.clone(),
                line: holder.as_ref().map_or(hit.line, |holder| holder.start_line),
                sites: vec![site],
            }),
        }
    }
    report.complete = false;
    report.incomplete_reasons.push(Reason {
        code: "name_search",
        detail: format!(
            "{} reaches code through values the call graph cannot follow; places that mention `{}` are possible callers",
            language.label(),
            target.name
        ),
    });
    report.possible_callers.extend(found);
    report.tests.extend(tests);
    Ok(())
}

/// What an id's last segment names: it also carries the ordinal of a repeat
/// (`x#2`, `x#-2` for a deleted one) and the roles of a static member or
/// accessor (`x.static.setter`).
fn name_in_segment(segment: &str) -> &str {
    let mut name = segment;
    loop {
        let stripped = name
            .rsplit_once('#')
            .filter(|(_, ordinal)| {
                let ordinal = ordinal.strip_prefix('-').unwrap_or(ordinal);
                !ordinal.is_empty() && ordinal.bytes().all(|byte| byte.is_ascii_digit())
            })
            .map(|(head, _)| head)
            .or_else(|| {
                [".static", ".setter", ".deleter"]
                    .iter()
                    .find_map(|role| name.strip_suffix(role))
            });
        match stripped {
            Some(head) => name = head,
            None => return name,
        }
    }
}

/// Entities of the working tree that mention the target's name.
fn textual_report(repository: &Repository, id: &str, depth: usize) -> Result<ImpactReport> {
    let (file, kind_in_id, names) = split_id(id);
    // Only a top-level id says its own kind; a nested one names its root's.
    let breadcrumb = std::iter::once(file)
        .chain(names.iter().copied())
        .map(str::to_owned)
        .collect();
    let target = target_of(
        id,
        if names.len() == 1 { kind_in_id } else { "" },
        breadcrumb,
    );
    let name = name_in_segment(&target.name);
    let name = repository
        .languages()
        .for_path(file)
        .map_or(name, |language| language.base_name(name));
    let hits = repository.grep(&format!(r"\b{}\b", regex::escape(name)))?;
    let mut seen = HashSet::new();
    let mut dependents = Vec::new();
    for hit in hits {
        let Some(holder) = repository.entity_at(&hit.file, hit.line)? else {
            continue;
        };
        if seen.insert(holder.id.clone()) {
            dependents.push(ImpactItem::new(holder, Some(1), None));
        }
    }
    Ok(ImpactReport {
        schema_version: SCHEMA_VERSION,
        entity: target,
        basis: ImpactBasis::Textual,
        depth,
        complete: false,
        incomplete_reasons: vec![Reason {
            code: "textual",
            detail: "the entity is not in the working tree; matched by name".to_owned(),
        }],
        dependents,
        tests: Vec::new(),
        possible_callers: Vec::new(),
    })
}

pub(crate) fn report_in(repository: &Repository, id: &str, depth: usize) -> Result<ImpactReport> {
    let (file, _, _) = split_id(id);
    let language = repository
        .languages()
        .lookup_file(repository.tree(), file)?;
    if let Some(language) = language {
        if !Registry::is_enabled(language.name()) {
            bail!("language {} is disabled", language.name());
        }
        if !language.has_consumers() {
            bail!(
                "impact is not supported for {}: its entities have no consumers",
                language.name()
            );
        }
    }
    let Some(impact) = repository.impact(id, depth)? else {
        return textual_report(repository, id, depth);
    };
    let target = impact.entity.clone();
    let mut report = graph_report(id, depth, impact);
    if let Some(language) = language.filter(|language| !language.resolves_calls()) {
        add_name_matches(repository, language, &target, &mut report)?;
    }
    Ok(report)
}

/// Consumers of one entity in the working tree of `repository`. `depth` 0
/// is unlimited.
pub fn impact_entity(repository: &Repository, id: &str, depth: usize) -> Result<ImpactReport> {
    report_in(repository, id, depth)
}

/// One report per changed entity of the diff of `directory`, in diff order.
/// The graph is always the working tree's, whatever the diff compares.
/// `directory` is in `repository`'s working tree, whose attributes choose
/// the languages of both.
pub fn impact_diff(
    repository: &Repository,
    directory: &Path,
    source: &DiffSource,
    depth: usize,
) -> Result<ImpactDiffReport> {
    let ids = changed_entity_ids_building(repository, directory, source)?;
    let (reports, failures) = gathered(
        &ids,
        map_in_parallel(&ids, |id| report_in(repository, id, depth)),
    )?;
    Ok(ImpactDiffReport {
        schema_version: SCHEMA_VERSION,
        reports,
        failures,
    })
}

/// Ids of the changed entities of the diff (`diff::changed_entity_ids`), with
/// the graph built meanwhile: neither needs the other, and both take a while
/// on a big repository.
pub(crate) fn changed_entity_ids_building(
    repository: &Repository,
    directory: &Path,
    source: &DiffSource,
) -> Result<Vec<String>> {
    thread::scope(|scope| {
        let building = scope.spawn(|| repository.build_graph());
        let (ids, _) = map_changes(
            directory,
            source,
            &[],
            Some(repository.languages()),
            diff::changed_entity_ids,
        )?;
        building
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))?;
        Ok(ids.into_iter().flatten().collect())
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use anyhow::{Result, anyhow};

    use super::{ImpactFailure, gathered, report_in};
    use crate::repository::Repository;

    #[test]
    fn a_failing_entity_is_skipped_with_its_error() -> Result<()> {
        let ids = ["a".to_owned(), "b".to_owned(), "c".to_owned()];
        let (reports, failures) = gathered(&ids, vec![Ok(1), Err(anyhow!("broken")), Ok(3)])?;
        assert_eq!(reports, [1, 3]);
        assert_eq!(
            failures,
            [ImpactFailure {
                id: "b".to_owned(),
                error: "broken".to_owned(),
            }]
        );
        Ok(())
    }

    #[test]
    fn every_entity_failing_is_an_error() {
        let ids = ["a".to_owned()];
        let results: Vec<Result<u8>> = vec![Err(anyhow!("broken"))];
        assert!(gathered(&ids, results).is_err());
        assert!(gathered::<u8>(&[], Vec::new()).is_ok());
    }

    #[test]
    fn impact_is_not_supported_for_data_formats() {
        for (id, format) in [
            ("package.json::property::dependencies", "json"),
            ("ci.yml::property::jobs", "yaml"),
            ("README.md::section::Install", "markdown"),
        ] {
            if crate::languages::by_name(format).is_none() {
                continue;
            }
            let error = report_in(&Repository::open(Path::new(".")), id, 1).expect_err(id);
            assert!(
                error
                    .to_string()
                    .starts_with(&format!("impact is not supported for {format}")),
                "{error}"
            );
        }
    }
}
