//! Who consumes an entity. Graph answers come from `Repository`; an entity
//! that no longer exists in its files (deleted) is answered by what still
//! mentions its name.

mod analysis;
mod analysis_cache;
mod cache;
mod changed_files;
mod completeness;
mod file_order;
#[doc(hidden)]
pub mod graph;
mod impact_cache;
pub mod repository;
mod source_tree;

use std::collections::HashSet;
use std::path::Path;
use std::thread;

use anyhow::{Result, bail};
use serde::{Serialize, Serializer};

pub use crate::file_order::order_by_dependency;
pub use crate::impact_cache::{cached_summaries, warm as warm_impact_cache};
use crate::repository::{
    Entity, Impact, Kind, PossibleCaller, Reason, ReasonCode, Repository, Site,
};
use semdiff_core::changed_entity_ids;
use semdiff_core::git::DiffSource;
use semdiff_core::model::{ImpactSummary, SCHEMA_VERSION};
use semdiff_core::parallel::map_in_parallel;
use semdiff_lang_api::{Language, TestCandidate};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImpactReport {
    pub schema_version: u32,
    pub entity: ImpactEntity,
    pub basis: ImpactBasis,
    /// Depth asked for; 0 is unlimited.
    pub depth: usize,
    /// Why `dependents` may lack some; none when they are complete.
    #[serde(flatten, serialize_with = "completeness_fields")]
    pub incomplete_reasons: Vec<Reason>,
    /// Entities that use the target, nearest first; tests are not among them.
    pub dependents: Vec<ImpactItem<Dependency>>,
    /// Tests that reach the target at any depth.
    pub tests: Vec<ImpactItem<Coverage>>,
    pub possible_callers: Vec<PossibleCaller>,
}

fn completeness_fields<S: Serializer>(
    reasons: &[Reason],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Fields<'a> {
        complete: bool,
        incomplete_reasons: &'a [Reason],
    }
    Fields {
        complete: reasons.is_empty(),
        incomplete_reasons: reasons,
    }
    .serialize(serializer)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ImpactBasis {
    /// The impact graph.
    Graph,
    /// Whole-word text matches mapped to the entity holding them (the target
    /// is not in the files, so the graph cannot answer).
    Textual,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImpactEntity {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub breadcrumb: Vec<String>,
    pub file: String,
}

/// An entity that reaches the target, and how.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImpactItem<Reach> {
    #[serde(flatten)]
    pub entity: ImpactEntity,
    pub line: usize,
    pub end_line: usize,
    #[serde(flatten)]
    pub reach: Reach,
}

#[derive(Debug, Serialize)]
pub struct Dependency {
    /// 1 for an entity that uses the target itself.
    pub depth: usize,
}

#[derive(Debug, Serialize)]
pub struct Coverage {
    /// Whether the test uses the target itself.
    pub direct: bool,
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

impl ImpactReport {
    /// False when the graph found places that may call the entity but cannot say.
    pub fn complete(&self) -> bool {
        self.incomplete_reasons.is_empty()
    }

    pub fn summary(&self) -> ImpactSummary {
        ImpactSummary {
            consumers: self
                .dependents
                .iter()
                .filter(|item| item.reach.depth == 1)
                .count(),
            tests: self.tests.iter().filter(|test| test.reach.direct).count(),
            possible: if self.complete() {
                0
            } else {
                self.possible_callers.len()
            },
            approximate: self.basis == ImpactBasis::Textual,
        }
    }
}

impl<Reach> ImpactItem<Reach> {
    fn new(entity: Entity, reach: Reach) -> Self {
        Self {
            entity: ImpactEntity {
                breadcrumb: entity.breadcrumb,
                id: entity.id,
                name: entity.name,
                kind: entity.kind,
                file: entity.file,
            },
            line: entity.start_line,
            end_line: entity.end_line,
            reach,
        }
    }
}

/// `file`, entity kind and the names from the entity's own id:
/// `src/cart.ts::class::Cart::addItem`. A name can hold `::` itself, between
/// brackets: `price(const std::string&)`.
fn split_id(id: &str) -> (&str, &str, Vec<&str>) {
    let mut parts = id.splitn(3, "::");
    let file = parts.next().unwrap_or_default();
    let kind = parts.next().unwrap_or_default();
    let mut names = Vec::new();
    let mut rest = parts.next();
    while let Some(path) = rest {
        let end = name_end(path);
        names.push(path.get(..end).unwrap_or(path));
        rest = path.get(end + "::".len()..);
    }
    (file, kind, names)
}

/// Where the first name of `path` ends: at the first `::` outside brackets.
/// A bracket that nothing closes, as in `operator<(int)`, is part of the name.
fn name_end(path: &str) -> usize {
    let bytes = path.as_bytes();
    let closing = |open_at: usize, open: u8, close: u8| {
        let mut depth = 0_usize;
        bytes
            .iter()
            .enumerate()
            .skip(open_at)
            .find_map(|(at, &byte)| {
                if byte == open {
                    depth += 1;
                } else if byte == close {
                    depth -= 1;
                }
                (depth == 0).then_some(at)
            })
    };
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        let closed_at = match byte {
            b':' if bytes.get(at + 1) == Some(&b':') => return at,
            b'(' => closing(at, b'(', b')'),
            b'<' => closing(at, b'<', b'>'),
            _ => None,
        };
        at = closed_at.unwrap_or(at) + 1;
    }
    bytes.len()
}

fn target_of(id: &str, kind: &str, breadcrumb: Vec<String>) -> ImpactEntity {
    let (file, _, _) = split_id(id);
    ImpactEntity {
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
        .map(|dependent| {
            let depth = dependent.depth;
            ImpactItem::new(dependent.entity, Dependency { depth })
        })
        .collect();
    let tests = impact
        .tests
        .into_iter()
        .map(|test| {
            let direct = test.direct;
            ImpactItem::new(test.entity, Coverage { direct })
        })
        .collect();
    ImpactReport {
        schema_version: SCHEMA_VERSION,
        entity: target_of(id, &impact.entity.kind, impact.entity.breadcrumb),
        basis: ImpactBasis::Graph,
        depth,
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
        .map(|item| &item.entity)
        .chain(report.tests.iter().map(|test| &test.entity))
        .map(|entity| entity.id.as_str())
        .chain([target.id.as_str()])
        .collect();
    let mut found: Vec<PossibleCaller> = Vec::new();
    let mut tests: Vec<ImpactItem<Coverage>> = Vec::new();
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
            .and_then(|language| language.graph())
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
                breadcrumb: vec![hit.file.clone(), language.info().module_name.to_owned()],
                id: format!("{}::module::imports", hit.file),
                name: language.info().module_name.to_owned(),
                kind: kind.to_owned(),
                file: hit.file.clone(),
                start_line: hit.line,
                end_line: hit.line,
            });
            if tests.iter().all(|test| test.entity.id != entity.id) {
                tests.push(ImpactItem::new(entity, Coverage { direct: true }));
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
    report.incomplete_reasons.push(Reason {
        code: ReasonCode::NameSearch,
        detail: format!(
            "{} reaches code through values the call graph cannot follow; places that mention `{}` are possible callers",
            language.info().label,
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

/// Entities of `repository` that mention the target's name.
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
            dependents.push(ImpactItem::new(holder, Dependency { depth: 1 }));
        }
    }
    Ok(ImpactReport {
        schema_version: SCHEMA_VERSION,
        entity: target,
        basis: ImpactBasis::Textual,
        depth,
        incomplete_reasons: vec![Reason {
            code: ReasonCode::Textual,
            detail: "the entity no longer exists; matched by name".to_owned(),
        }],
        dependents,
        tests: Vec::new(),
        possible_callers: Vec::new(),
    })
}

pub(crate) fn report_in(repository: &Repository, id: &str, depth: usize) -> Result<ImpactReport> {
    let (file, _, _) = split_id(id);
    let language = repository
        .tree()
        .language_of(repository.languages(), file)?;
    if let Some(language) = language {
        if !repository.languages().is_enabled(language) {
            bail!("language {} is disabled", language.info().name);
        }
        if language.graph().is_none() {
            bail!(
                "impact is not supported for {}: its entities have no consumers",
                language.info().name
            );
        }
    }
    let Some(impact) = repository.impact(id, depth)? else {
        return textual_report(repository, id, depth);
    };
    let target = impact.entity.clone();
    let mut report = graph_report(id, depth, impact);
    if let Some(language) = language.filter(|language| {
        language
            .graph()
            .is_some_and(|graph| !graph.rules().resolves_calls)
    }) {
        add_name_matches(repository, language, &target, &mut report)?;
    }
    Ok(report)
}

/// Consumers of one entity in `repository`. `depth` 0 is unlimited.
pub fn impact_entity(repository: &Repository, id: &str, depth: usize) -> Result<ImpactReport> {
    report_in(repository, id, depth)
}

/// One report per changed entity of the diff of `directory`, in diff order.
/// `repository` is `Repository::of_diff` of the same `directory` and
/// `source`; the attributes of its working tree choose the languages of both.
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

/// Ids of the changed entities of the diff (`changed_entity_ids`), with
/// the graph built meanwhile: neither needs the other, and both take a while
/// on a big repository.
pub(crate) fn changed_entity_ids_building(
    repository: &Repository,
    directory: &Path,
    source: &DiffSource,
) -> Result<Vec<String>> {
    thread::scope(|scope| {
        let building = scope.spawn(|| repository.build_graph());
        let ids = changed_entity_ids(repository.languages(), directory, source)?;
        building
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))?;
        Ok(ids)
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use anyhow::{Result, anyhow};

    use super::{ImpactFailure, gathered, report_in, split_id};
    use crate::repository::Repository;
    use semdiff_test_support::every_language;

    #[test]
    fn an_id_splits_only_outside_the_brackets_of_a_name() {
        for (id, names) in [
            ("a.ts::class::Cart::add", vec!["Cart", "add"]),
            (
                "a.cpp::namespace::shop::price(const std::string&,int)",
                vec!["shop", "price(const std::string&,int)"],
            ),
            (
                "a.cpp::struct::formatter<std::byte, Char>::format(T)const",
                vec!["formatter<std::byte, Char>", "format(T)const"],
            ),
            (
                "a.cpp::struct::Cart::operator<(const shop::Cart&)const",
                vec!["Cart", "operator<(const shop::Cart&)const"],
            ),
            (
                "a.rs::impl::From<fmt::Error> for Cart::from",
                vec!["From<fmt::Error> for Cart", "from"],
            ),
            ("a.test.ts::test::fixes (a::adds", vec!["fixes (a", "adds"]),
        ] {
            assert_eq!(split_id(id).2, names, "{id}");
        }
    }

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
            if !every_language().names().contains(&format) {
                continue;
            }
            let repository = Repository::open(&every_language(), Path::new("."));
            let error = report_in(&repository, id, 1).expect_err(id);
            assert!(
                error
                    .to_string()
                    .starts_with(&format!("impact is not supported for {format}")),
                "{error}"
            );
        }
    }
}
