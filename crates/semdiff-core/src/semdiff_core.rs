mod analysis;
mod analysis_cache;
mod changed_files;
mod completeness;
mod config;
mod data_formats;
mod diff;
mod extract;
mod file_lines;
mod file_order;
mod git;
#[doc(hidden)]
pub mod graph;
mod highlight;
mod images;
mod impact;
mod impact_cache;
mod integration;
mod languages;
mod line_diff;
mod model;
mod pairing;
mod parallel;
mod parsed;
mod patch;
mod render;
mod report;
#[doc(hidden)]
pub mod repository;
mod source_tree;
mod staging;
mod syntax;
mod tokens;
#[cfg(test)]
mod work;

use std::path::Path;
use std::sync::{Mutex, PoisonError};

use anyhow::{Context, Result, bail, ensure};

pub use config::Config;
pub use diff::ParsedSide;
use extract::StructuralHash;
pub use file_order::{FileOrder, order_by_dependency};
pub use git::DiffSource;
pub use impact::{
    ImpactBasis, ImpactDiffReport, ImpactFailure, ImpactItem, ImpactReport, ImpactTarget,
    impact_diff, impact_entity,
};
pub use impact_cache::{cached_summaries, warm as warm_impact_cache};
pub use integration::{ContentsDiff, ExternalDiff, render_patch_stream};
pub use languages::{Languages, UnknownLanguage};
use model::SCHEMA_VERSION;
pub use model::{
    ChangeKind, EntitiesReport, FileStatus, ImpactSummary, StagingFile, StagingWarning, WarningKind,
};
use parallel::map_in_parallel;
pub use patch::{PatchRequest, StagedPatch};
use render::Item;
pub use render::images::ImageMode;
pub use render::style::{ChangedLines, Collapse, Colors, Icons, Rgb, SyntaxMode, Theme};
pub use render::{RenderOptions, render};
pub use report::{FileChange, Report};

// Fixed-seed foldhash: quick on the short keys of source text, with the same
// iteration order on every run of a build. The seed is public, so a crafted
// file could force collisions; that costs time, never correctness.
type FastMap<K, V> = std::collections::HashMap<K, V, foldhash::fast::FixedState>;
type FastSet<T> = std::collections::HashSet<T, foldhash::fast::FixedState>;

/// An entity as its language plugin reports it, for recording the extraction.
#[doc(hidden)]
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityRecord {
    id: String,
    kind: String,
    name: String,
    /// The parent's id.
    parent: Option<String>,
    receiver: Option<String>,
    #[serde(flatten)]
    span: model::Span,
    structural_hash: Option<String>,
}

/// The entities of a file in document order; `None` when no enabled language
/// takes the file or it does not parse.
#[doc(hidden)]
pub fn extract_entities(
    languages: &Languages,
    path: &str,
    source: &str,
) -> Option<Vec<EntityRecord>> {
    let entities = languages.extract_entities(path, source)?;
    let parents: Vec<_> = entities
        .iter()
        .map(|entity| {
            let parent = entities.get(entity.parent?)?;
            Some(parent.id.clone())
        })
        .collect();
    Some(
        entities
            .into_iter()
            .zip(parents)
            .map(|(entity, parent)| EntityRecord {
                id: entity.id,
                kind: entity.kind,
                name: entity.name,
                parent,
                receiver: entity.receiver,
                span: entity.span,
                structural_hash: match entity.structural_hash {
                    Some(StructuralHash::Computed(hash)) => Some(hash),
                    _ => None,
                },
            })
            .collect(),
    )
}

/// Diffs two versions of a file given as (path, bytes); `None` means the file
/// does not exist on that side.
pub fn diff_contents(
    languages: &Languages,
    old: Option<(String, Vec<u8>)>,
    new: Option<(String, Vec<u8>)>,
) -> FileChange {
    diff::diff_file(
        git::FileInput::from_contents(languages.clone(), old, new),
        true,
    )
}

/// `text` at `path`, parsed once for `diff_contents_reusing`; `None` when
/// semdiff wouldn't parse it.
#[doc(hidden)]
pub fn parse_contents(languages: &Languages, path: &str, text: &str) -> Option<ParsedSide> {
    diff::parse_once(languages, path, text)
}

/// `diff_contents`, taking either side from `parsed` (made by
/// `parse_contents`) when one of them is that text at that path, instead
/// of parsing it again.
#[doc(hidden)]
pub fn diff_contents_reusing(
    languages: &Languages,
    old: Option<(String, Vec<u8>)>,
    new: Option<(String, Vec<u8>)>,
    parsed: &[&ParsedSide],
) -> FileChange {
    diff::diff_file_against(
        git::FileInput::from_contents(languages.clone(), old, new),
        true,
        parsed,
    )
}

/// Renders two versions of a file, as `diff_contents` pairs them.
pub fn render_contents(
    languages: &Languages,
    old: Option<(String, Vec<u8>)>,
    new: Option<(String, Vec<u8>)>,
    options: &RenderOptions,
) -> String {
    render::render_items(
        [Item::File(&diff_contents(languages, old, new))],
        options,
        false,
    )
}

/// The changes of `source` in the repository containing `directory`, whose
/// attributes choose among `languages`, as for every function that takes both.
pub fn diff(
    languages: &Languages,
    directory: &Path,
    source: &DiffSource,
    pathspecs: &[String],
) -> Result<Report> {
    let (files, unmerged) = map_changes(languages, directory, source, pathspecs, diff::diff_file)?;
    Ok(Report {
        schema_version: SCHEMA_VERSION,
        files,
        unmerged,
    })
}

/// `work` on each changed file in parallel (with whether it is the only
/// one), in git's order, and the unmerged paths.
pub(crate) fn map_changes<R: Send>(
    languages: &Languages,
    directory: &Path,
    source: &DiffSource,
    pathspecs: &[String],
    work: impl Fn(git::FileInput, bool) -> R + Sync,
) -> Result<(Vec<R>, Vec<String>)> {
    let (inputs, unmerged) = git::read_changes(languages, directory, source, pathspecs)?;
    let inputs: Vec<_> = inputs
        .into_iter()
        .map(|input| Mutex::new(Some(input)))
        .collect();
    let split_sides = inputs.len() == 1;
    Ok((
        // `map_in_parallel` lends items, so each worker takes its input out.
        map_in_parallel(&inputs, |input| {
            let taken = input.lock().unwrap_or_else(PoisonError::into_inner).take();
            taken
                .map(|input| work(input, split_sides))
                .context("a changed file was taken twice")
        })
        .into_iter()
        .collect::<Result<_>>()?,
        unmerged,
    ))
}

/// Renders `report` with git's own diff of each unmerged path: where it falls
/// among files in path order, else before them all, as conflicts come first.
pub fn render_with_unmerged(
    directory: &Path,
    source: &DiffSource,
    report: &Report,
    order: FileOrder,
    options: &RenderOptions,
) -> Result<String> {
    let unmerged = report
        .unmerged
        .iter()
        .map(|path| {
            Ok((
                path.as_str(),
                git::git_display(directory, source, path, options.color)?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut pending = unmerged.iter().peekable();
    let mut items = Vec::new();
    for file in &report.files {
        while let Some((_, text)) =
            pending.next_if(|(path, _)| order != FileOrder::Path || *path < file.path.as_str())
        {
            items.push(Item::Text(text));
        }
        items.push(Item::File(file));
    }
    items.extend(pending.map(|(_, text)| Item::Text(text)));
    let paths = report.files.len() + unmerged.len() > 1;
    Ok(render::render_items(items, options, paths))
}

fn staging_source(staged: bool) -> DiffSource {
    if staged {
        DiffSource::Staged(None)
    } else {
        DiffSource::WorkingTreeVsIndex
    }
}

/// The changed entities of `pathspecs` in the unstaged (or, with `staged`,
/// staged) diff, with the change units to stage them by.
pub fn entities(
    languages: &Languages,
    directory: &Path,
    staged: bool,
    pathspecs: &[String],
) -> Result<EntitiesReport> {
    let report = diff(languages, directory, &staging_source(staged), pathspecs)?;
    Ok(EntitiesReport {
        schema_version: SCHEMA_VERSION,
        files: report.files.iter().map(patch::staging_file).collect(),
    })
}

/// A patch for `git apply --cached` that stages (or, with `staged` and
/// `reverse`, unstages) one entity or some of its change units.
pub fn patch(
    languages: &Languages,
    directory: &Path,
    staged: bool,
    request: &PatchRequest,
    pathspecs: &[String],
) -> Result<StagedPatch> {
    patch_contents(
        &changed_file(languages, directory, staged, request, pathspecs)?,
        request,
    )
}

/// What `stage` changed besides the requested entity.
pub struct StageReport {
    /// The hazards of the change it made to the index.
    pub warnings: Vec<StagingWarning>,
    /// The other entities whose changes it staged (or unstaged) too, as the
    /// file would break without them.
    pub also: Vec<String>,
}

/// Stages (or, with `staged` and `reverse`, unstages) one entity or some of
/// its change units, leaving the index as `git apply --cached` would with
/// `patch`'s patch.
pub fn stage(
    languages: &Languages,
    directory: &Path,
    staged: bool,
    request: &PatchRequest,
    pathspecs: &[String],
) -> Result<StageReport> {
    // The other two take a change out of the working tree, or add a staged
    // one to HEAD: neither is an index write.
    ensure!(
        staged == request.reverse,
        "stage unstages with --staged and --reverse together, and stages with neither"
    );
    let file = changed_file(languages, directory, staged, request, pathspecs)?;
    ensure_changed_entity(&file, request)?;
    let staged = patch::staged(&file, request)?;
    git::write_index(directory, staged.base, staged.result(), || {
        staged.patch_text()
    })?;
    Ok(StageReport {
        warnings: staged.warnings,
        also: staged.also,
    })
}

/// The file in the unstaged (or staged) diff that holds `request`'s entity.
fn changed_file(
    languages: &Languages,
    directory: &Path,
    staged: bool,
    request: &PatchRequest,
    pathspecs: &[String],
) -> Result<FileChange> {
    let input = git::read_changes(languages, directory, &staging_source(staged), pathspecs)?
        .0
        .into_iter()
        .find(|input| {
            [&input.old_path, &input.new_path]
                .into_iter()
                .flatten()
                .any(|path| {
                    request
                        .entity
                        .strip_prefix(path.as_str())
                        .is_some_and(|rest| rest.starts_with("::"))
                })
        })
        .with_context(|| format!("no changed entity {}", request.entity))?;
    Ok(diff::diff_file(input, true))
}

/// The list leaves out an entity whose only change is the declarations inside
/// one of its statements, but rows still name it as what stages that statement.
fn ensure_changed_entity(file: &FileChange, request: &PatchRequest) -> Result<()> {
    let listed = file
        .entities
        .iter()
        .any(|entity| entity.id == request.entity);
    let staged = file
        .plan
        .as_ref()
        .is_ok_and(|plan| plan.owns_edits(&request.entity));
    if !listed && !staged {
        bail!("no changed entity {}", request.entity);
    }
    Ok(())
}

/// The entities of a diffed file and their change units, as `entities` lists
/// them, without a repository.
#[doc(hidden)]
pub fn staging_contents(file: &FileChange) -> StagingFile {
    patch::staging_file(file)
}

/// The patch `patch` gives for a diffed file, without a repository.
#[doc(hidden)]
pub fn patch_contents(file: &FileChange, request: &PatchRequest) -> Result<StagedPatch> {
    ensure_changed_entity(file, request)?;
    patch::patch(file, request)
}
