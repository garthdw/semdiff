use std::cell::OnceCell;
use std::ops::{Range, RangeInclusive};
use std::sync::Arc;
use std::thread;

use tree_sitter::Tree;

use crate::git::{FileContent, FileInput, ImageSource, ThirdVersion};
use crate::images;
use crate::languages::Languages;
use crate::model::{
    ChangeKind, ChangedTokens, EntityChange, FileStatus, FormattingChange, NestedMember, module_id,
};
use crate::report::{FallbackReason, FileChange, FileMode, Unstageable};
use semdiff_lang_api::Language;
use semdiff_lang_api::extract::Span;
use semdiff_lang_api::extract::{Entity, indent_before};
use semdiff_lang_api::tokens::{leaf_range, parse_tree};
use semdiff_lang_api::{FastMap, FastSet};
use semdiff_staging::StagePlan;
use semdiff_staging::line_diff::reparse_tree;
use semdiff_staging::pairing::{
    Pair, SIMILARITY_THRESHOLD, kept_indices, kept_lines, mark_moves, pair_file,
    rename_deleted_twins, words,
};
use semdiff_staging::parsed::{Parsed, parse};
use semdiff_staging::token_diff::{SideTokens, TokenDiff, diff_tokens};

struct PairedFile {
    language: Language,
    old: Option<Parsed>,
    new: Option<Parsed>,
    parse_errors: bool,
    pairs: Vec<Pair>,
    /// Of each pair, whether it is unchanged, its leaves then left uncollected.
    unchanged: Vec<bool>,
}

/// Whether diffing `path`, whose new side starts with `head`, takes both
/// sides' contents (its language's entities, an image's preview) rather than
/// git's line changes alone.
pub fn reads_contents(languages: &Languages, path: &str, head: &[u8]) -> bool {
    languages.for_text(path, head).is_some() || images::format_of(path).is_some()
}

/// `split_sides` extracts the old side on its own thread: it shortens a single
/// file's diff, but slows a pool that already diffs files in parallel.
pub fn diff_file(input: FileInput, split_sides: bool) -> FileChange {
    diff_file_against(input, split_sides, &[])
}

/// A text parsed and its entities extracted once, so that diffs of it
/// against many others (as staging one piece after another makes), on
/// either side, parse only the other side.
pub struct ParsedSide {
    tree: Tree,
    parsed: Parsed,
}

/// `text` at `path` parsed as `diff_file` parses a side; `None` when it
/// wouldn't parse one (no language, minified, over the parse budget).
pub(crate) fn parse_once(languages: &Languages, path: &str, text: &str) -> Option<ParsedSide> {
    let language = languages.for_file(path, text)?;
    if is_minified(text) {
        return None;
    }
    let tree = parse_tree(language, text)?;
    let parsed = parse(path.to_owned(), Arc::from(text), language, tree.clone())?;
    Some(ParsedSide { tree, parsed })
}

impl ParsedSide {
    pub fn path(&self) -> &str {
        &self.parsed.path
    }

    pub fn text(&self) -> &str {
        self.parsed.syntax.source()
    }
}

/// `diff_file`, taking a side from `parsed` when one of those is that text
/// at that path in that language, instead of parsing it again.
pub(crate) fn diff_file_against(
    input: FileInput,
    split_sides: bool,
    parsed: &[&ParsedSide],
) -> FileChange {
    let (mut change, paired) = pair_sides(input, split_sides, parsed);
    let Some(PairedFile {
        language,
        old,
        new,
        parse_errors,
        pairs,
        unchanged,
    }) = paired
    else {
        return change;
    };
    change.entities = diff_entities(
        &change.path,
        language,
        old.as_ref(),
        new.as_ref(),
        &pairs,
        &unchanged,
    );
    let kept = match (&old, &new) {
        (Some(old), Some(new)) if parse_errors => {
            Some(kept_lines(old.syntax.source(), new.syntax.source()))
        }
        _ => None,
    };
    let stretched = change.entities.iter().any(|entity| entity.parse_error)
        && kept
            .as_ref()
            .is_some_and(|kept| recovery_stretched(&change.entities, kept));
    if stretched {
        // The file shows as a line diff instead.
        change.entities.clear();
    }
    let module = module_id(&change.path);
    let refused = match (&old, &new, &kept) {
        _ if !parse_errors => Some(FastMap::default()),
        (Some(old), Some(new), Some(kept)) if !stretched => {
            refusals(old, new, &pairs, kept, &module)
        }
        _ => None,
    };
    let plan = match refused {
        Some(refused) => StagePlan::new(language, module, old, new, &pairs, refused)
            .map(Box::new)
            .map_err(|error| Unstageable::Unplanned(error.to_string())),
        None => Err(Unstageable::SyntaxErrors),
    };
    // A declaration that only moved to another statement of its parent
    // changes no tokens, of its own or its parent's: the parent shows as
    // reordered, and its unit stages the move.
    if let Ok(plan) = &plan {
        let module = module_id(&change.path);
        let reordered: Vec<EntityChange> = plan
            .moved_across()
            .map(|(old, old_index, new, new_index)| {
                reordered_parent(old, old_index, new, new_index)
                    .unwrap_or_else(|| module_entity(&change.path, language, ChangeKind::Modified))
            })
            .collect();
        for parent in reordered {
            let shown = change.entities.iter().any(|shown| {
                shown.id == parent.id
                    || (parent.id != module && parent.id.starts_with(&format!("{}::", shown.id)))
            });
            if shown {
                continue;
            }
            let at = if parent.id == module {
                0
            } else {
                let start = parent.new_span.as_ref().map_or(0, |span| span.start_byte);
                change
                    .entities
                    .iter()
                    .position(|shown| {
                        shown
                            .new_span
                            .as_ref()
                            .is_some_and(|span| span.start_byte > start)
                    })
                    .unwrap_or(change.entities.len())
            };
            change.entities.insert(at, parent);
        }
    }
    // The plan has every change of the text, so an entity on both sides that
    // stages none changed only in what surrounds it: the indentation that the
    // entity around it took along, a space next to one that came or went.
    // Text outside every entity that came or went only with an entity next
    // to it (a stray `/**` above a doc comment) is that entity's to stage
    // and show, so the module has no change of its own.
    if let Ok(plan) = &plan {
        let module = module_id(&change.path);
        change.entities.retain(|entity| {
            plan.owns_edits(&entity.id)
                || plan.is_inside_statement(&entity.id)
                || entity.moved
                || (entity.id != module
                    && matches!(entity.change, ChangeKind::Added | ChangeKind::Deleted))
        });
    }
    // Whitespace that nothing else explains (between entities, or at the end
    // of the file) is the module entity's, even when it has no token changes.
    if let Ok(plan) = &plan
        && plan.module_changes_own_text()
        && change
            .entities
            .first()
            .is_none_or(|first| first.id != module_id(&change.path))
    {
        change.entities.insert(
            0,
            module_entity(&change.path, language, ChangeKind::Modified),
        );
    }
    change.mode = FileMode::Entities {
        language,
        parse_errors,
        plan,
    };
    change
}

/// Whether error recovery stretched a changed entity over lines that the
/// line diff keeps (`kept`, old and new line) outside it on the other side,
/// a neighbour's or the module's, or reported one added or deleted whose
/// every line it keeps: entity blocks would show changes that are not there.
fn recovery_stretched(entities: &[EntityChange], kept: &[(usize, usize)]) -> bool {
    let new_of: FastMap<usize, usize> = kept.iter().copied().collect();
    let old_of: FastMap<usize, usize> = kept.iter().map(|&(old, new)| (new, old)).collect();
    let lines = |span: Option<&Span>| span.map(Span::lines);
    let strays = |lines: &RangeInclusive<usize>,
                  other: &RangeInclusive<usize>,
                  counterpart: &FastMap<usize, usize>| {
        lines.clone().any(|line| {
            counterpart
                .get(&line)
                .is_some_and(|line| !other.contains(line))
        })
    };
    entities
        .iter()
        .filter(|entity| entity.parse_error)
        .any(|entity| {
            match (
                lines(entity.old_span.as_ref()),
                lines(entity.new_span.as_ref()),
            ) {
                (Some(old), Some(new)) => {
                    strays(&old, &new, &new_of) || strays(&new, &old, &old_of)
                }
                (Some(old), None) => old.clone().all(|line| new_of.contains_key(&line)),
                (None, Some(new)) => new.clone().all(|line| old_of.contains_key(&line)),
                (None, None) => false,
            }
        })
}

/// The entities that the syntax errors of a file keep from being staged, by
/// their ids on both sides, each with the reason; `module` is the id of the
/// module entity. `None` when the errors leave no entity boundary reliable:
/// a side has an error that the other lacks on the lines the line diff keeps
/// (`kept`), as there error recovery can have drawn the boundaries of either
/// side differently, or an error outside every entity spans lines, where it
/// can have swallowed entities and moved the boundaries around it.
fn refusals(
    old: &Parsed,
    new: &Parsed,
    pairs: &[Pair],
    kept: &[(usize, usize)],
    module: &str,
) -> Option<FastMap<String, String>> {
    let new_of: FastMap<usize, usize> = kept.iter().copied().collect();
    let old_of: FastMap<usize, usize> = kept.iter().map(|&(old, new)| (new, old)).collect();
    if !old.errors_kept_in(new, &new_of)
        || !new.errors_kept_in(old, &old_of)
        || old.has_wide_module_error()
        || new.has_wide_module_error()
    {
        return None;
    }
    let (old_reasons, new_reasons) = (old.refusals(), new.refusals());
    let mut refused = FastMap::default();
    for pair in pairs {
        let reason = old_reasons
            .get(pair.old)
            .cloned()
            .flatten()
            .or_else(|| new_reasons.get(pair.new).cloned().flatten());
        if let Some(reason) = reason {
            let ids = [old.entities.get(pair.old), new.entities.get(pair.new)];
            for entity in ids.into_iter().flatten() {
                refused.insert(entity.id.clone(), reason.clone());
            }
        }
    }
    for (side, reasons) in [(old, old_reasons), (new, new_reasons)] {
        for (entity, reason) in side.entities.iter().zip(reasons) {
            if let Some(reason) = reason {
                refused.entry(entity.id.clone()).or_insert(reason);
            }
        }
    }
    if old.has_module_error() || new.has_module_error() {
        refused.insert(
            module.to_owned(),
            "a syntax error outside every entity makes its boundaries unreliable".to_owned(),
        );
    }
    Some(refused)
}

/// The ids of what impact runs on: the entities `diff_file` reports changed,
/// in its order, except those of files without consumers and the synthetic
/// module entity for changes outside every entity.
pub(crate) fn changed_entity_ids(input: FileInput, split_sides: bool) -> Vec<String> {
    if input
        .languages
        .for_text(input.path(), input.head())
        .is_none_or(|language| language.graph().is_none())
    {
        return Vec::new();
    }
    let (
        _,
        Some(PairedFile {
            old,
            new,
            pairs,
            unchanged,
            ..
        }),
    ) = pair_sides(input, split_sides, &[])
    else {
        return Vec::new();
    };
    changed_entities(old.as_ref(), new.as_ref(), &pairs, &unchanged)
        .changed
        .iter()
        .map(Changed::entity)
        .map(|entity| entity.id.clone())
        .collect()
}

/// A line this long was not written by hand.
const MINIFIED_LINE: usize = 5000;

/// Whether most of `text` is on lines that nobody wrote: its entities share
/// them, so showing each would repeat the line.
fn is_minified(text: &str) -> bool {
    let minified: usize = text
        .lines()
        .map(str::len)
        .filter(|&length| length > MINIFIED_LINE)
        .sum();
    minified > text.len() / 2
}

/// The file's change without its entities, and both sides paired when its
/// language takes it and they parse.
fn pair_sides(
    input: FileInput,
    split_sides: bool,
    parsed: &[&ParsedSide],
) -> (FileChange, Option<PairedFile>) {
    let path = input.path().to_owned();
    let FileInput {
        status,
        old_path,
        new_path,
        old,
        new,
        old_mode,
        new_mode,
        languages,
        third_version,
    } = input;
    // A side's text (`None` when there is none to diff) and its image bytes.
    let split = |path: Option<&str>, content: Option<FileContent>| match content {
        None => (Some(None), None),
        Some(FileContent::Bytes(bytes)) => {
            let previews = path.is_some_and(|path| images::previews(path, &bytes));
            match String::from_utf8(bytes) {
                Ok(text) => {
                    let text: Arc<str> = Arc::from(text);
                    let image = previews.then(|| ImageSource::memory(Arc::from(text.clone())));
                    (Some(Some(text)), image)
                }
                Err(error) => {
                    let image = previews.then(|| ImageSource::memory(error.into_bytes().into()));
                    (None, image)
                }
            }
        }
        Some(FileContent::Image(source)) => (None, Some(source)),
        Some(FileContent::Opaque) => (None, None),
    };
    let (old_text, old_image) = split(old_path.as_deref(), old);
    let (new_text, new_image) = split(new_path.as_deref(), new);
    let mut change = FileChange {
        old_path: old_path.clone().filter(|_| status == FileStatus::Renamed),
        path,
        status,
        mode: FileMode::Binary,
        entities: Vec::new(),
        old_text: None,
        new_text: None,
        old_image,
        new_image,
        old_mode,
        new_mode,
    };
    let (Some(old_text), Some(new_text)) = (old_text, new_text) else {
        return (change, None);
    };
    change.mode = FileMode::LineDiff(FallbackReason::Unsupported);
    change.old_text = old_text;
    change.new_text = new_text;
    let (old_text, new_text) = (change.old_text.clone(), change.new_text.clone());
    // Both sides parse alike, as the new side (the one the impact graph
    // reads) declares.
    let Some(language) = languages.for_file(
        &change.path,
        new_text
            .as_deref()
            .or(old_text.as_deref())
            .unwrap_or_default(),
    ) else {
        return (change, None);
    };
    if [&old_text, &new_text]
        .into_iter()
        .flatten()
        .any(|text| is_minified(text))
    {
        change.mode = FileMode::LineDiff(FallbackReason::Minified(language));
        return (change, None);
    }
    // A side with text but no tree ran over the parse budget.
    let timed_out = |mut change: FileChange| {
        change.mode = FileMode::LineDiff(FallbackReason::ParseTimedOut(language));
        (change, None)
    };
    let reusable = |path: &Option<String>, text: &Option<Arc<str>>| {
        parsed.iter().copied().find(|side| {
            side.parsed.language.info().name == language.info().name
                && path.as_deref() == Some(side.path())
                && text.as_deref() == Some(side.text())
        })
    };
    let (reused_old, reused_new) = (
        reusable(&old_path, &old_text),
        reusable(&new_path, &new_text),
    );
    let old_tree = match reused_old {
        Some(side) => Some(side.tree.clone()),
        None => match old_text.as_deref().map(|text| parse_tree(language, text)) {
            Some(None) => return timed_out(change),
            tree => tree.flatten(),
        },
    };
    let new_tree = match reused_new {
        Some(side) => Some(side.tree.clone()),
        None => match new_text
            .as_deref()
            .map(|text| match (&old_tree, old_text.as_deref()) {
                (Some(tree), Some(old_source)) => reparse_tree(language, tree, old_source, text),
                _ => parse_tree(language, text),
            }) {
            Some(None) => return timed_out(change),
            tree => tree.flatten(),
        },
    };
    let parse_old = move |old_path, old_text, old_tree| match reused_old {
        Some(side) => Some(Some(side.parsed.clone())),
        None => parse_side(old_path, old_text, language, old_tree),
    };
    let parse_new = move |new_path, new_text, new_tree| match reused_new {
        Some(side) => Some(Some(side.parsed.clone())),
        None => parse_side(new_path, new_text, language, new_tree),
    };
    let sides = if split_sides {
        thread::scope(|scope| {
            let old = scope.spawn(move || parse_old(old_path, old_text, old_tree));
            let new = parse_new(new_path, new_text, new_tree);
            let old = old
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            (old, new)
        })
    } else {
        (
            parse_old(old_path, old_text, old_tree),
            parse_new(new_path, new_text, new_tree),
        )
    };
    let (Some(mut old), Some(mut new)) = sides else {
        return (change, None);
    };
    let parse_errors = [&old, &new]
        .into_iter()
        .flatten()
        .any(|parsed| !parsed.errors.is_empty());
    let pairs = match (&mut old, &mut new) {
        (Some(old), Some(new)) => {
            let mut pairs = pair_file(old, new, parse_errors);
            if language.info().is_data && unfold_reflowed(old, new, &pairs) {
                pairs = pair_file(old, new, parse_errors);
            }
            if language.info().wraps_entities && dissolve_wrappers(old, new, &pairs) {
                pairs = pair_file(old, new, parse_errors);
            }
            if pairs.iter().any(|pair| pair.moved && !pair.reparented)
                && let Some(third_version) = third_version()
            {
                mark_moves_of_half(old, new, &mut pairs, parse_errors, third_version);
            }
            pairs
        }
        _ => Vec::new(),
    };
    if let (Some(old), Some(new)) = (old.as_mut(), new.as_mut()) {
        detach_regrouped_comments(old, new, &pairs);
        rename_deleted_twins(&mut old.entities, &new.entities, &pairs);
    }
    let unchanged = collect_changed_leaves(old.as_mut(), new.as_mut(), &pairs);
    (
        change,
        Some(PairedFile {
            language,
            old,
            new,
            parse_errors,
            pairs,
            unchanged,
        }),
    )
}

/// Marks the moves of one half of a partly staged file again: of siblings that
/// changed places, the one that moved is the one that moved from `HEAD` to the
/// working tree. Lines alone can tell it otherwise for each half, as staging
/// other entities shifts them.
fn mark_moves_of_half(
    old: &Parsed,
    new: &Parsed,
    pairs: &mut [Pair],
    parse_errors: bool,
    third_version: ThirdVersion,
) {
    // Most of a third version is as in the index.
    let parse_like = |index: &Parsed, text: String| {
        let syntax = &index.syntax;
        let tree = reparse_tree(new.language, syntax.tree(), syntax.source(), &text)?;
        parse(new.path.clone(), Arc::from(text), new.language, tree)
    };
    let pair_whole = |old: &Parsed, new: &Parsed, third: &Parsed| {
        pair_file(old, new, parse_errors || !third.errors.is_empty())
    };
    let shared: fn(&Pair) -> usize;
    let whole = match third_version {
        ThirdVersion::Head(text) => {
            shared = |pair| pair.new;
            parse_like(old, text).map(|head| pair_whole(&head, new, &head))
        }
        // All of the change is staged.
        ThirdVersion::Worktree(text) if text == new.syntax.source() => return,
        ThirdVersion::Worktree(text) => {
            shared = |pair| pair.old;
            parse_like(new, text).map(|worktree| pair_whole(old, &worktree, &worktree))
        }
    };
    let Some(whole) = whole else {
        return;
    };
    let stayed: FastSet<usize> = whole
        .iter()
        .filter(|pair| !pair.moved)
        .map(shared)
        .collect();
    mark_moves(old, new, pairs, parse_errors, |pair| {
        stayed.contains(&shared(pair))
    });
}

/// Which pairs are unchanged (`is_unchanged`), once the leaves of the
/// entities of the others are collected: no other entity's are compared. So
/// are those of an added or deleted entity around paired ones, which tell the
/// lines that it shares with them.
fn collect_changed_leaves(
    old: Option<&mut Parsed>,
    new: Option<&mut Parsed>,
    pairs: &[Pair],
) -> Vec<bool> {
    let unchanged: Vec<bool> = match (old.as_deref(), new.as_deref()) {
        (Some(old), Some(new)) => {
            let mut shapes = FastMap::default();
            pairs
                .iter()
                .map(|pair| is_unchanged(old, new, pair, &mut shapes))
                .collect()
        }
        _ => Vec::new(),
    };
    let needed = |side: Option<&Parsed>, index: fn(&Pair) -> usize| -> Vec<Range<usize>> {
        let Some(side) = side else {
            return Vec::new();
        };
        let paired: FastSet<usize> = pairs.iter().map(index).collect();
        let is_lone = |index: usize| !paired.contains(&index);
        let around_paired = (side.entities.iter().enumerate())
            .filter(|&(index, entity)| is_lone(index) && !entity.parent.is_some_and(is_lone))
            .map(|(index, _)| index)
            .filter(|&index| {
                let members = side.paired_descendants(index, &|child| !is_lone(child));
                !members.is_empty()
            });
        pairs
            .iter()
            .zip(&unchanged)
            .filter(|&(_, &unchanged)| !unchanged)
            .map(|(pair, _)| index(pair))
            .chain(around_paired)
            .filter_map(|index| side.entities.get(index))
            .map(|entity| side.staged_span(entity))
            .collect()
    };
    let old_needed = needed(old.as_deref(), |pair| pair.old);
    let new_needed = needed(new.as_deref(), |pair| pair.new);
    for (side, needed) in [(old, old_needed), (new, new_needed)] {
        if let Some(side) = side {
            side.collect_leaves_in(needed);
        }
    }
    unchanged
}

/// Whether `diff_pair` finds `pair` unchanged, told without the leaves that
/// `parse` deferred: it is neither renamed nor moved, and its text, tokens,
/// children and layout are the same on both sides. `shapes` caches the
/// comparisons of deferred subtrees, which a parent and its children share.
fn is_unchanged(
    old: &Parsed,
    new: &Parsed,
    pair: &Pair,
    shapes: &mut FastMap<(usize, usize), bool>,
) -> bool {
    let (Some(old_entity), Some(new_entity)) =
        (old.entities.get(pair.old), new.entities.get(pair.new))
    else {
        return false;
    };
    if pair.renamed || pair.moved || pair.rewrapped.is_some() {
        return false;
    }
    let (old_span, new_span) = (old.staged_span(old_entity), new.staged_span(new_entity));
    // The same place relative to each side's span.
    let aligned = |old_range: &Range<usize>, new_range: &Range<usize>| {
        old_range.start + new_span.start == new_range.start + old_span.start
            && old_range.end + new_span.start == new_range.end + old_span.start
    };
    let old_text = old.syntax.source().get(old_span.clone());
    if old_text.is_none_or(|old_text| new.syntax.source().get(new_span.clone()) != Some(old_text))
        || indentation(old.syntax.source(), old_entity.span.start_byte)
            != indentation(new.syntax.source(), new_entity.span.start_byte)
        || old.layout_of(old_entity) != new.layout_of(new_entity)
    {
        return false;
    }
    let children = |side: &Parsed, index: usize| -> Vec<Range<usize>> {
        side.children_of(index)
            .map(|child| side.staged_span(child))
            .collect()
    };
    let (old_children, new_children) = (children(old, pair.old), children(new, pair.new));
    let (old_leaves, new_leaves) = (
        old.leaves
            .get(leaf_range(&old.leaves, &old_span))
            .unwrap_or_default(),
        new.leaves
            .get(leaf_range(&new.leaves, &new_span))
            .unwrap_or_default(),
    );
    let (old_deferred, new_deferred) = (
        old.deferred_within(&old_span),
        new.deferred_within(&new_span),
    );
    old_children.len() == new_children.len()
        && old_children
            .iter()
            .zip(&new_children)
            .all(|(old_child, new_child)| aligned(old_child, new_child))
        && old_leaves.len() == new_leaves.len()
        && old_leaves
            .iter()
            .zip(new_leaves)
            .all(|(old_leaf, new_leaf)| {
                old_leaf.kind == new_leaf.kind
                    && old_leaf.indent == new_leaf.indent
                    && aligned(&old_leaf.bytes, &new_leaf.bytes)
            })
        && old_deferred.len() == new_deferred.len()
        && old_deferred
            .iter()
            .zip(new_deferred)
            .all(|(old_subtree, new_subtree)| {
                aligned(&old_subtree.bytes, &new_subtree.bytes)
                    && *shapes
                        .entry((old_subtree.bytes.start, new_subtree.bytes.start))
                        .or_insert_with(|| {
                            old_subtree.same_tokens(&old.syntax, new_subtree, &new.syntax)
                        })
            })
}

/// Leaves out the entities on one side only that were put around text of their
/// parent, or taken away from around it: the text did not change, so the
/// parent has it on both sides and its change is the wrapper's tags. Returns
/// whether there were any.
fn dissolve_wrappers(old: &mut Parsed, new: &mut Parsed, pairs: &[Pair]) -> bool {
    let new_of_old: FastMap<usize, usize> = pairs.iter().map(|pair| (pair.old, pair.new)).collect();
    let old_of_new: FastMap<usize, usize> = pairs.iter().map(|pair| (pair.new, pair.old)).collect();
    let (old_lines, new_lines) = (lines_by_owner(old), lines_by_owner(new));
    let keep_old = kept_entities(old, &old_lines, &new_lines, &new_of_old);
    let keep_new = kept_entities(new, &new_lines, &old_lines, &old_of_new);
    retain_entities(old, &keep_old) | retain_entities(new, &keep_new)
}

/// How often each line of text, without its indentation, occurs among the
/// lines that belong to an entity (`None`: to no entity) but to none inside it
/// and are not its first or last, which hold its tags.
type OwnLines<'a> = FastMap<Option<usize>, FastMap<&'a str, usize>>;

fn lines_by_owner(side: &Parsed) -> OwnLines<'_> {
    let mut owners: Vec<(Option<usize>, &str)> = side
        .syntax
        .source()
        .lines()
        .map(|line| (None, line.trim()))
        .collect();
    // Parents come before the entities inside them.
    for (index, entity) in side.entities.iter().enumerate() {
        let lines = entity.span.start_line.saturating_sub(1)..entity.span.end_line;
        for (owner, _) in owners.get_mut(lines).into_iter().flatten() {
            *owner = Some(index);
        }
    }
    let mut own = OwnLines::default();
    for (number, (owner, text)) in (1..).zip(owners) {
        let is_tag = owner
            .and_then(|index| side.entities.get(index))
            .is_some_and(|entity| [entity.span.start_line, entity.span.end_line].contains(&number));
        if !text.is_empty() && !is_tag {
            *own.entry(owner).or_default().entry(text).or_default() += 1;
        }
    }
    own
}

/// Which entities of `side` are more than a wrapper around text that the
/// `other` side has in their parent and this side does not.
fn kept_entities(
    side: &Parsed,
    own: &OwnLines,
    other_own: &OwnLines,
    counterparts: &FastMap<usize, usize>,
) -> Vec<bool> {
    let parent = |index: usize| side.entities.get(index).and_then(|entity| entity.parent);
    let none = FastMap::default();
    (0..side.entities.len())
        .map(|index| {
            let Some(lines) = own
                .get(&Some(index))
                .filter(|_| !counterparts.contains_key(&index))
            else {
                return true;
            };
            let around = std::iter::successors(parent(index), |&ancestor| parent(ancestor))
                .find(|ancestor| counterparts.contains_key(ancestor));
            let stayed = own.get(&around).unwrap_or(&none);
            let was = other_own
                .get(&around.and_then(|ancestor| counterparts.get(&ancestor).copied()))
                .unwrap_or(&none);
            let count = |lines: &FastMap<&str, usize>, text: &str| {
                lines.get(text).copied().unwrap_or_default()
            };
            let wrapped: usize = lines
                .iter()
                .map(|(text, &times)| {
                    times.min(count(was, text).saturating_sub(count(stayed, text)))
                })
                .sum();
            let all: usize = lines.values().sum();
            (wrapped as f64 / all as f64) < SIMILARITY_THRESHOLD
        })
        .collect()
}

/// Leaves out the descendants of an entity whose value is on one line on the
/// other side: a one-line array or object is one value there, so laying it
/// out over several lines is its formatting, not new entries. Returns whether
/// there were any.
fn unfold_reflowed(old: &mut Parsed, new: &mut Parsed, pairs: &[Pair]) -> bool {
    let is_inline = |side: &Parsed, index: usize| {
        side.children.get(index).is_none_or(Vec::is_empty)
            && side
                .entities
                .get(index)
                .and_then(|entity| {
                    let start = side.syntax.past_comments(entity.span.start_byte)?;
                    side.syntax.source().get(start..entity.span.end_byte)
                })
                .is_some_and(|value| !value.contains('\n'))
    };
    let without_descendants = |side: &Parsed, reflowed: FastSet<usize>| {
        let mut keep: Vec<bool> = Vec::with_capacity(side.entities.len());
        for entity in &side.entities {
            keep.push(entity.parent.is_none_or(|parent| {
                !reflowed.contains(&parent) && keep.get(parent).is_some_and(|&kept| kept)
            }));
        }
        keep
    };
    let keep_old = without_descendants(
        old,
        pairs
            .iter()
            .filter(|pair| is_inline(new, pair.new))
            .map(|pair| pair.old)
            .collect(),
    );
    let keep_new = without_descendants(
        new,
        pairs
            .iter()
            .filter(|pair| is_inline(old, pair.old))
            .map(|pair| pair.new)
            .collect(),
    );
    retain_entities(old, &keep_old) | retain_entities(new, &keep_new)
}

/// Returns whether `keep` leaves any out.
fn retain_entities(side: &mut Parsed, keep: &[bool]) -> bool {
    let leaves_out = keep.iter().any(|&kept| !kept);
    if leaves_out {
        side.retain_entities(keep);
    }
    leaves_out
}

/// Leaves out of an entity the first of the comments right above it, as many
/// as the line diff keeps unchanged outside its pair's other entity, or at
/// all when it has none: a blank line or a neighbour came or went between
/// comment and entity, or the entity came or went below a comment that stays,
/// which changes what the comment attaches to, not the comment.
fn detach_regrouped_comments(old: &mut Parsed, new: &mut Parsed, pairs: &[Pair]) {
    let has_comments = |side: &Parsed| {
        side.entities
            .iter()
            .any(|entity| side.attached_comments(entity).is_some())
    };
    if !has_comments(old) && !has_comments(new) {
        return;
    }
    let lines =
        |source: &str| -> Vec<String> { source.split_inclusive('\n').map(str::to_owned).collect() };
    let (old_lines, new_lines) = (lines(old.syntax.source()), lines(new.syntax.source()));
    // The diff aligns lines without their indentation, so a reindented
    // entity's lines are kept like any other's and a comment beside them
    // attaches the same way; a line counts as kept only if it is identical,
    // so a comment never pairs with one at another depth.
    let trimmed = |lines: &[String]| -> Vec<String> {
        lines.iter().map(|line| line.trim().to_owned()).collect()
    };
    // 1-based line numbers of the lines the diff keeps, each way.
    let mut old_to_new = FastMap::default();
    let mut new_to_old = FastMap::default();
    for (old_index, new_index) in kept_indices(&trimmed(&old_lines), &trimmed(&new_lines)) {
        if old_lines.get(old_index) == new_lines.get(new_index) {
            old_to_new.insert(old_index + 1, new_index + 1);
            new_to_old.insert(new_index + 1, old_index + 1);
        }
    }
    // The diff can keep either copy of a repeated line: a pair keeps those
    // that its comments have on both sides. Matched from the entity upwards,
    // as a comment that only came to stand there is above its own.
    fn upwards<'lines>(lines: &'lines [String], range: &Range<usize>) -> Vec<&'lines String> {
        let lines = lines.get(range.start - 1..range.end - 1);
        lines.unwrap_or_default().iter().rev().collect()
    }
    let comment_lines = |side: &Parsed, index: usize| {
        let comments = side.attached_comments(side.entities.get(index)?)?;
        Some(side.line_of(comments.start)..side.line_of(comments.end))
    };
    for pair in pairs {
        let (Some(old_range), Some(new_range)) =
            (comment_lines(old, pair.old), comment_lines(new, pair.new))
        else {
            continue;
        };
        for (old_index, new_index) in kept_indices(
            &upwards(&old_lines, &old_range),
            &upwards(&new_lines, &new_range),
        ) {
            let (old_line, new_line) =
                (old_range.end - 1 - old_index, new_range.end - 1 - new_index);
            if let Some(stale) = old_to_new
                .insert(old_line, new_line)
                .filter(|&at| at != new_line)
            {
                new_to_old.remove(&stale);
            }
            if let Some(stale) = new_to_old
                .insert(new_line, old_line)
                .filter(|&at| at != old_line)
            {
                old_to_new.remove(&stale);
            }
        }
    }
    // Which side's entity to leave the comments out of, and where it starts then.
    let detached = |side: &Parsed,
                    other: &Parsed,
                    counterparts: &FastMap<usize, usize>,
                    map: &FastMap<usize, usize>| {
        side.entities
            .iter()
            .enumerate()
            .filter_map(|(index, entity)| {
                let start = entity.span.start_byte;
                let counterpart = counterparts
                    .get(&index)
                    .and_then(|&other_index| other.entities.get(other_index));
                let is_kept_outside = |line| {
                    map.get(&line).is_some_and(|other_line| {
                        counterpart.is_none_or(|other_entity| {
                            !other_entity.span.lines().contains(other_line)
                        })
                    })
                };
                let end = side
                    .syntax
                    .comment_ends(start)
                    .take_while(|&end| {
                        (side.line_of(start)..side.line_of(end)).all(is_kept_outside)
                    })
                    .filter(|&end| indent_before(side.syntax.source(), end).is_some())
                    .last()?;
                Some((index, end, side.line_of(end)))
            })
            .collect::<Vec<_>>()
    };
    let old_detached = detached(
        old,
        new,
        &pairs.iter().map(|pair| (pair.old, pair.new)).collect(),
        &old_to_new,
    );
    let new_detached = detached(
        new,
        old,
        &pairs.iter().map(|pair| (pair.new, pair.old)).collect(),
        &new_to_old,
    );
    for (side, detached) in [(old, old_detached), (new, new_detached)] {
        for (index, start_byte, start_line) in detached {
            if let Some(entity) = side.entities.get_mut(index) {
                entity.span.start_byte = start_byte;
                entity.span.start_line = start_line;
            }
        }
    }
}

/// `Some(None)` for a side that does not exist.
#[expect(clippy::option_option)]
fn parse_side(
    path: Option<String>,
    text: Option<Arc<str>>,
    language: Language,
    tree: Option<Tree>,
) -> Option<Option<Parsed>> {
    match (path, text) {
        (Some(path), Some(text)) => parse(path, text, language, tree?).map(Some),
        _ => Some(None),
    }
}

fn diff_entities(
    path: &str,
    language: Language,
    old: Option<&Parsed>,
    new: Option<&Parsed>,
    pairs: &[Pair],
    unchanged: &[bool],
) -> Vec<EntityChange> {
    let ChangedEntities {
        changed,
        claimed_old,
        claimed_new,
    } = changed_entities(old, new, pairs, unchanged);
    let mut changes: Vec<EntityChange> =
        module_change(path, language, old, new, &claimed_old, &claimed_new)
            .into_iter()
            .collect();
    changes.extend(changed.into_iter().map(Changed::into_entity_change));
    changes
}

/// An entity that changed, before it is described for showing.
enum Changed<'a> {
    Paired(PairedChange<'a>),
    Lone(LoneChange<'a>),
}

impl<'a> Changed<'a> {
    /// The entity as it is now, or as it was when it was deleted.
    fn entity(&self) -> &'a Entity {
        match self {
            Changed::Paired(paired) => paired.new_entity,
            Changed::Lone(lone) => lone.entity,
        }
    }

    fn into_entity_change(self) -> EntityChange {
        match self {
            Changed::Paired(paired) => paired.into_entity_change(),
            Changed::Lone(lone) => lone.into_entity_change(),
        }
    }
}

struct ChangedEntities<'a> {
    /// In document order.
    changed: Vec<Changed<'a>>,
    /// Lines of each side that a salvaged entity already accounts for.
    claimed_old: Vec<RangeInclusive<usize>>,
    claimed_new: Vec<RangeInclusive<usize>>,
}

fn changed_entities<'a>(
    old: Option<&'a Parsed>,
    new: Option<&'a Parsed>,
    pairs: &'a [Pair],
    unchanged: &[bool],
) -> ChangedEntities<'a> {
    let both = old.zip(new);
    let kept = OnceCell::new();
    let mut keyed: Vec<(usize, Changed<'a>)> = Vec::new();
    let mut claimed_old = Vec::new();
    let mut claimed_new = Vec::new();

    if let Some((old, new)) = both {
        let partners = partners(pairs);
        for (pair, _) in pairs
            .iter()
            .zip(unchanged)
            .filter(|&(_, &unchanged)| !unchanged)
        {
            if let (Some(old_entity), Some(new_entity)) =
                (old.entities.get(pair.old), new.entities.get(pair.new))
                && let Some(diff) = diff_pair(old, old_entity, new, new_entity, pair, &partners)
            {
                keyed.push((
                    new_entity.span.start_byte,
                    Changed::Paired(PairedChange {
                        old,
                        old_entity,
                        new,
                        new_entity,
                        pair,
                        diff,
                    }),
                ));
            }
        }
    }
    if let Some(new) = new {
        let paired_new: FastSet<usize> = pairs.iter().map(|pair| pair.new).collect();
        let is_added = |index: usize| !paired_new.contains(&index);
        for (index, entity) in new.entities.iter().enumerate() {
            // An added entity covers its descendants.
            if is_added(index) && !entity.parent.is_some_and(is_added) {
                let salvaged =
                    old.and_then(|old| salvaged_region(old, new, entity, ChangeKind::Added, &kept));
                claimed_old.extend(salvaged.as_ref().map(Span::lines));
                keyed.push((
                    entity.span.start_byte,
                    Changed::Lone(LoneChange {
                        side: new,
                        entity,
                        index,
                        kind: ChangeKind::Added,
                        salvaged,
                        members: new.paired_descendants(index, &|child| !is_added(child)),
                    }),
                ));
            }
        }
    }
    if let Some(old) = old {
        let new_of_old: FastMap<usize, usize> =
            pairs.iter().map(|pair| (pair.old, pair.new)).collect();
        // A deleted entity sorts right after the closest preceding entity
        // that survives, so the output follows document order.
        let mut anchor = 0;
        let is_deleted = |index: usize| !new_of_old.contains_key(&index);
        for (index, entity) in old.entities.iter().enumerate() {
            if is_deleted(index) && entity.parent.is_some_and(is_deleted) {
                continue;
            }
            let counterpart = new_of_old
                .get(&index)
                .and_then(|&new_index| new?.entities.get(new_index));
            if let Some(counterpart) = counterpart {
                anchor = counterpart.span.start_byte;
            } else {
                let salvaged = new
                    .and_then(|new| salvaged_region(old, new, entity, ChangeKind::Deleted, &kept));
                claimed_new.extend(salvaged.as_ref().map(Span::lines));
                keyed.push((
                    anchor,
                    Changed::Lone(LoneChange {
                        side: old,
                        entity,
                        index,
                        kind: ChangeKind::Deleted,
                        salvaged,
                        members: old.paired_descendants(index, &|child| !is_deleted(child)),
                    }),
                ));
            }
        }
    }
    keyed.sort_by_key(|(position, changed)| {
        let deleted =
            matches!(changed, Changed::Lone(lone) if lone.change() == ChangeKind::Deleted);
        (*position, deleted)
    });
    ChangedEntities {
        changed: keyed.into_iter().map(|(_, changed)| changed).collect(),
        claimed_old,
        claimed_new,
    }
}

/// The span on the other side of the syntax errors that swallowed the
/// counterpart of `entity`, an entity `change` (added or deleted), and of the
/// counterpart's own lines (`error_region_of`). `kept` caches the
/// line diff's kept lines.
fn salvaged_region(
    old: &Parsed,
    new: &Parsed,
    entity: &Entity,
    change: ChangeKind,
    kept: &OnceCell<Vec<(usize, usize)>>,
) -> Option<Span> {
    let added = change == ChangeKind::Added;
    let (side, lost_on) = if added { (new, old) } else { (old, new) };
    if lost_on.errors.is_empty() {
        return None;
    }
    let kept = kept.get_or_init(|| kept_lines(old.syntax.source(), new.syntax.source()));
    let entity_line =
        |&(old_line, new_line): &(usize, usize)| if added { new_line } else { old_line };
    let lost_line =
        |&(old_line, new_line): &(usize, usize)| if added { old_line } else { new_line };
    // The lost side's lines between the kept lines around the entity: where
    // it has what the entity's side has there, nothing for inserted lines.
    let before = kept.partition_point(|line| entity_line(line) < entity.span.start_line);
    let after = kept.partition_point(|line| entity_line(line) <= entity.span.end_line);
    let previous = kept.get(..before).and_then(<[_]>::last);
    let next = kept.get(after);
    let first = previous.map_or(1, |line| lost_line(line) + 1);
    let last = next.map_or_else(
        || lost_on.line_of(lost_on.syntax.source().len().saturating_sub(1)),
        |line| lost_line(line).saturating_sub(1),
    );
    if first > last {
        return None;
    }
    // Of those, the entity's own: counted line for line out from its kept
    // lines, so that a neighbour's lines in the same hunk, such as an import
    // edited or added right above, stay with the module. With none of its
    // lines kept, from the edge of a hunk that it starts or ends.
    let (start, end) = (entity.span.start_line, entity.span.end_line);
    let own = match kept.get(before..after).unwrap_or_default() {
        [] => {
            let starts_hunk = previous.map_or(start == 1, |line| entity_line(line) + 1 == start);
            let ends_hunk = next.map_or(
                end >= side.line_of(side.syntax.source().len().saturating_sub(1)),
                |line| entity_line(line) == end + 1,
            );
            match (starts_hunk, ends_hunk) {
                (true, true) => Some(first..=last),
                (true, false) => Some(first..=last.min(first + (end - start))),
                (false, true) => Some(first.max(last.saturating_sub(end - start))..=last),
                (false, false) => None,
            }
        }
        within @ [first_kept, ..] => {
            let last_kept = within.last().unwrap_or(first_kept);
            let own_first =
                lost_line(first_kept).saturating_sub(entity_line(first_kept).saturating_sub(start));
            let own_last = lost_line(last_kept) + end.saturating_sub(entity_line(last_kept));
            Some(first.max(own_first)..=last.min(own_last))
        }
    };
    error_region_of(lost_on, side, entity, &(first..=last), own)
}

/// An entity that extraction lost to a syntax error on the side `lost_on` has
/// no counterpart to pair with, and would read as added or deleted. Heuristic:
/// `lines` are where that side has what the `other` side has as the entity
/// (`salvaged_region`), and `own_lines` those of them that are the entity's
/// alone. When errors cover any of the `lines`, those hold most of the
/// entity's words, and the errors and `own_lines` hold its name, that is the
/// entity, and this is their span. The rest of `lines` can be a neighbour's
/// and stays with the module.
fn error_region_of(
    lost_on: &Parsed,
    other: &Parsed,
    other_entity: &Entity,
    lines: &RangeInclusive<usize>,
    own_lines: Option<RangeInclusive<usize>>,
) -> Option<Span> {
    let widen = |(first, last): (usize, usize), lines: &RangeInclusive<usize>| {
        (first.min(*lines.start()), last.max(*lines.end()))
    };
    let error_bounds = lost_on
        .error_lines()
        .filter(|error| error.start() <= lines.end() && lines.start() <= error.end())
        .fold(None, |bounds, error| {
            Some(bounds.map_or((*error.start(), *error.end()), |bounds| {
                widen(bounds, &error)
            }))
        })?;
    let own = other.text(&other_entity.span);
    let counterpart = lost_on.text(&lost_on.lines_span(*lines.start(), *lines.end()));
    // How much of the entity the lines hold, not how alike they are: the
    // lines run between kept lines, so they can hold its neighbours too.
    let own_words: FastSet<&str> = words(own).collect();
    let counterpart_words: FastSet<&str> = words(counterpart).collect();
    let held = own_words.intersection(&counterpart_words).count();
    if held == 0 || (held as f64 / own_words.len() as f64) < SIMILARITY_THRESHOLD {
        return None;
    }
    let (first, last) = own_lines.map_or(error_bounds, |own_lines| widen(error_bounds, &own_lines));
    let region = lost_on.lines_span(first, last);
    let region_text = lost_on.text(&region);
    let has_word = |text: &str, name: &str| words(text).any(|word| word == name);
    // The name keeps out an entity that only shares the lines' words, such
    // as a new neighbour in the same replaced hunk. A name the entity's
    // own text lacks, such as `default` for `module.exports = function
    // () {}`, is extraction's, so no text holds it.
    words(&other_entity.name)
        .filter(|name| has_word(own, name))
        .all(|name| has_word(region_text, name))
        .then_some(region)
}

struct LoneChange<'a> {
    side: &'a Parsed,
    entity: &'a Entity,
    index: usize,
    /// Added or deleted.
    kind: ChangeKind,
    /// The span on the other side of the entity's counterpart and the syntax
    /// errors that swallowed it; the entity is then modified, with no token diff.
    salvaged: Option<Span>,
    /// On the entity's side: descendants shown as entities of their own.
    members: Vec<usize>,
}

impl LoneChange<'_> {
    fn change(&self) -> ChangeKind {
        if self.salvaged.is_some() {
            ChangeKind::Modified
        } else {
            self.kind
        }
    }

    fn into_entity_change(self) -> EntityChange {
        let change = self.change();
        let LoneChange {
            side,
            entity,
            index,
            kind,
            salvaged,
            members,
        } = self;
        let members: Vec<&Entity> = members
            .iter()
            .filter_map(|&member| side.entities.get(member))
            .collect();
        let nested_lines = if members.is_empty() {
            Vec::new()
        } else {
            let own = side.leaves_outside(side.leaf_range(entity), members.iter().copied());
            side.nested_lines(&own, members.iter().copied())
        };
        let (old_span, new_span, old_nested_lines, nested_lines) = if kind == ChangeKind::Added {
            (
                salvaged.clone(),
                Some(entity.span.clone()),
                Vec::new(),
                nested_lines,
            )
        } else {
            (
                Some(entity.span.clone()),
                salvaged.clone(),
                nested_lines,
                Vec::new(),
            )
        };
        EntityChange {
            id: entity.id.clone(),
            old_id: None,
            kind: entity.kind.clone(),
            change,
            renamed: false,
            moved: false,
            reparented: false,
            formatting_only: None,
            parse_error: salvaged.is_some() || side.has_error(entity),
            breadcrumb: side.breadcrumb(entity, index),
            old_breadcrumb: None,
            old_span,
            new_span,
            changed_tokens: ChangedTokens::default(),
            nested_lines,
            old_nested_lines,
            members: members
                .iter()
                .map(|member| NestedMember {
                    id: member.id.clone(),
                    name: member.name.clone(),
                    start_line: member.span.start_line,
                })
                .collect(),
        }
    }
}

/// The parent of an entity that only moved within it, as reordered; `None`
/// for a top-level entity, whose parent is the module.
fn reordered_parent(
    old: &Parsed,
    old_index: usize,
    new: &Parsed,
    new_index: usize,
) -> Option<EntityChange> {
    let old_index = old.entities.get(old_index)?.parent?;
    let new_index = new.entities.get(new_index)?.parent?;
    let (old_entity, new_entity) = (old.entities.get(old_index)?, new.entities.get(new_index)?);
    Some(EntityChange {
        id: new_entity.id.clone(),
        old_id: (old_entity.id != new_entity.id).then(|| old_entity.id.clone()),
        kind: new_entity.kind.clone(),
        change: ChangeKind::FormattingOnly,
        renamed: false,
        moved: false,
        reparented: false,
        formatting_only: Some(FormattingChange::Reordered),
        parse_error: false,
        breadcrumb: new.breadcrumb(new_entity, new_index),
        old_breadcrumb: None,
        old_span: Some(old_entity.span.clone()),
        new_span: Some(new_entity.span.clone()),
        changed_tokens: ChangedTokens::default(),
        nested_lines: Vec::new(),
        old_nested_lines: Vec::new(),
        members: Vec::new(),
    })
}

/// The whitespace an entity's first line starts with, before the entity.
fn indentation(source: &str, start: usize) -> &str {
    indent_before(source, start).unwrap_or_default()
}

struct PairDiff {
    change: ChangeKind,
    old_own: Vec<usize>,
    new_own: Vec<usize>,
    old_changed: Vec<usize>,
    new_changed: Vec<usize>,
    /// The name leaves of a renamed entity: changed, but not compared.
    names: Option<(Vec<usize>, Vec<usize>)>,
    formatting_only: Option<FormattingChange>,
}

/// The entity of the new side each paired one of the old side pairs with.
fn partners(pairs: &[Pair]) -> FastMap<usize, usize> {
    pairs.iter().map(|pair| (pair.old, pair.new)).collect()
}

/// `None` when the pair did not change.
/// `partners`: the entity of the new side each paired one of the old side
/// pairs with.
fn diff_pair(
    old: &Parsed,
    old_entity: &Entity,
    new: &Parsed,
    new_entity: &Entity,
    pair: &Pair,
    partners: &FastMap<usize, usize>,
) -> Option<PairDiff> {
    let (old_own, new_own) = (
        old.own_leaves(old_entity, pair.old),
        new.own_leaves(new_entity, pair.new),
    );
    let names = pair
        .renamed
        .then(|| {
            // A name of more than the renamed word (`Display for Cart<u8>`)
            // is found by that word.
            let words = |name: &str| -> Vec<String> {
                name.split(|character: char| !(character.is_alphanumeric() || character == '_'))
                    .filter(|word| !word.is_empty())
                    .map(str::to_owned)
                    .collect()
            };
            let (old_words, new_words) = (words(&old_entity.name), words(&new_entity.name));
            let only = |words: &[String], other: &[String]| match words
                .iter()
                .filter(|word| !other.contains(word))
                .collect::<Vec<_>>()[..]
            {
                [word] => Some(word.clone()),
                _ => None,
            };
            let name_leaves = |side: &Parsed, entity: &Entity, renamed_word: Option<String>| {
                let range = side.leaf_range(entity);
                let name = side.language.written_name(&entity.name);
                let leaves = side.side().name_leaves(&range, name);
                match renamed_word {
                    Some(word) if leaves.is_empty() => side.side().name_leaves(&range, &word),
                    _ => leaves,
                }
            };
            let old_names = name_leaves(old, old_entity, only(&old_words, &new_words));
            let new_names = name_leaves(new, new_entity, only(&new_words, &old_words));
            (!old_names.is_empty() && !new_names.is_empty()).then_some((old_names, new_names))
        })
        .flatten();
    // The name of a renamed entity is not compared, only marked changed.
    let without = |own: &[usize], names: Option<&Vec<usize>>| -> Vec<usize> {
        own.iter()
            .copied()
            .filter(|index| names.is_none_or(|names| !names.contains(index)))
            .collect()
    };
    let (old_compared, new_compared) = (
        without(&old_own, names.as_ref().map(|(old, _)| old)),
        without(&new_own, names.as_ref().map(|(_, new)| new)),
    );
    // Changes inside child entities belong to the children. The children in
    // the same order on both sides anchor the comparison, as they anchor
    // staging: tokens that moved past one changed, though the tokens around
    // the children read the same.
    let new_children: FastSet<usize> = new
        .children
        .get(pair.new)
        .into_iter()
        .flatten()
        .copied()
        .collect();
    let old_anchors: Vec<usize> = old
        .children
        .get(pair.old)
        .into_iter()
        .flatten()
        .copied()
        .filter(|child| {
            partners
                .get(child)
                .is_some_and(|partner| new_children.contains(partner))
        })
        .collect();
    let new_anchors: Vec<usize> = old_anchors
        .iter()
        .filter_map(|child| partners.get(child).copied())
        .collect();
    let anchored: FastSet<usize> = new_anchors.iter().copied().collect();
    let in_order = new
        .children
        .get(pair.new)
        .into_iter()
        .flatten()
        .filter(|child| anchored.contains(child))
        .eq(&new_anchors);
    // The compared leaves between one anchor and the next.
    let stretches = |side: &Parsed, anchors: &[usize], compared: &[usize]| {
        let starts: Vec<usize> = anchors
            .iter()
            .filter(|_| in_order)
            .filter_map(|&anchor| side.entities.get(anchor))
            .map(|anchor| side.leaf_range(anchor).start)
            .collect();
        let mut stretches = vec![Vec::new(); starts.len() + 1];
        for &leaf in compared {
            if let Some(stretch) = stretches.get_mut(starts.partition_point(|&start| start <= leaf))
            {
                stretch.push(leaf);
            }
        }
        stretches
    };
    let mut token_diff = TokenDiff::default();
    for (old_stretch, new_stretch) in stretches(old, &old_anchors, &old_compared)
        .iter()
        .zip(&stretches(new, &new_anchors, &new_compared))
    {
        let stretch = diff_tokens(&old.side(), old_stretch, &new.side(), new_stretch);
        token_diff.old.extend(stretch.old);
        token_diff.new.extend(stretch.new);
        token_diff.reordered |= stretch.reordered;
    }
    let TokenDiff {
        old: old_changed,
        new: new_changed,
        reordered,
    } = token_diff;
    let (old_changed, new_changed): (Vec<usize>, Vec<usize>) = (
        old_changed.into_iter().collect(),
        new_changed.into_iter().collect(),
    );
    let real_changes = !old_changed.is_empty() || !new_changed.is_empty();
    // The indentation that an entity around this one gave it, or took.
    let bases = pair.rewrapped.and_then(|(old_index, new_index)| {
        let base = |side: &'_ Parsed, index: usize| {
            let start = side.entities.get(index)?.span.start_byte;
            Some(indentation(side.syntax.source(), start).to_owned())
        };
        Some((base(old, old_index)?, base(new, new_index)?))
    });
    // `gap` as it would read on the new side: the line it ends on is indented
    // anew, the blank ones are not.
    let rebased = |gap: &str| -> String {
        let (lines, last) = gap
            .rsplit_once('\n')
            .map_or(("", gap), |(_, last)| gap.split_at(gap.len() - last.len()));
        let last = bases
            .as_ref()
            .filter(|_| !lines.is_empty())
            .and_then(|(old, new)| Some(format!("{new}{}", last.strip_prefix(old.as_str())?)));
        last.map_or_else(|| gap.to_owned(), |last| format!("{lines}{last}"))
    };
    let changes_gaps = || {
        // A child where there was none, or none where there was one, is the
        // child's change, not this entity's layout.
        old.own_gaps(&old_compared)
            .iter()
            .zip(new.own_gaps(&new_compared))
            .any(|(old_gap, new_gap)| {
                old_gap.zip(new_gap).is_some_and(
                    |((old_after_child, old), (new_after_child, new))| {
                        old_after_child == new_after_child && rebased(old) != new
                    },
                )
            })
    };
    // A layout holds the indentation, as far as it is the entity's.
    let changes_layout = || match (old.layout_of(old_entity), new.layout_of(new_entity)) {
        (None, None) => {
            let old_indentation = indentation(old.syntax.source(), old_entity.span.start_byte);
            rebased(&format!("\n{old_indentation}")).strip_prefix('\n')
                != Some(indentation(new.syntax.source(), new_entity.span.start_byte))
        }
        (old_layout, new_layout) => old_layout != new_layout,
    };
    let formatting_only = if real_changes {
        None
    } else if reordered {
        Some(FormattingChange::Reordered)
    } else {
        (changes_gaps() || changes_layout()).then_some(FormattingChange::Layout)
    };
    let change = if real_changes {
        ChangeKind::Modified
    } else if pair.renamed {
        ChangeKind::Renamed
    } else if pair.moved {
        ChangeKind::Moved
    } else if formatting_only.is_some() {
        ChangeKind::FormattingOnly
    } else {
        return None;
    };
    Some(PairDiff {
        change,
        old_own,
        new_own,
        old_changed,
        new_changed,
        names,
        formatting_only,
    })
}

struct PairedChange<'a> {
    old: &'a Parsed,
    old_entity: &'a Entity,
    new: &'a Parsed,
    new_entity: &'a Entity,
    pair: &'a Pair,
    diff: PairDiff,
}

impl PairedChange<'_> {
    fn into_entity_change(self) -> EntityChange {
        let PairedChange {
            old,
            old_entity,
            new,
            new_entity,
            pair,
            diff,
        } = self;
        let PairDiff {
            change,
            old_own,
            new_own,
            mut old_changed,
            mut new_changed,
            names,
            formatting_only,
        } = diff;
        if let Some((old_names, new_names)) = names {
            old_changed.extend(old_names);
            new_changed.extend(new_names);
            old_changed.sort_unstable();
            new_changed.sort_unstable();
        }
        let parse_error =
            old.has_own_error(old_entity, pair.old) || new.has_own_error(new_entity, pair.new);
        let breadcrumb = new.breadcrumb(new_entity, pair.new);
        let old_breadcrumb = old.breadcrumb(old_entity, pair.old);
        EntityChange {
            id: new_entity.id.clone(),
            old_id: (old_entity.id != new_entity.id).then(|| old_entity.id.clone()),
            kind: new_entity.kind.clone(),
            change,
            renamed: pair.renamed,
            moved: pair.moved,
            reparented: pair.reparented,
            formatting_only,
            parse_error,
            old_breadcrumb: (old_breadcrumb.get(1..) != breadcrumb.get(1..))
                .then_some(old_breadcrumb),
            breadcrumb,
            old_span: Some(old_entity.span.clone()),
            new_span: Some(new_entity.span.clone()),
            changed_tokens: if parse_error {
                ChangedTokens::default()
            } else {
                ChangedTokens {
                    old: old.token_ranges(&old_changed),
                    new: new.token_ranges(&new_changed),
                }
            },
            nested_lines: new.nested_lines(&new_own, new.children_of(pair.new)),
            old_nested_lines: old.nested_lines(&old_own, old.children_of(pair.old)),
            members: Vec::new(),
        }
    }
}

fn side_of(parsed: Option<&Parsed>) -> SideTokens<'_> {
    parsed.map_or_default(Parsed::side)
}

fn module_span(side: Option<&Parsed>, leaf_indices: &[usize]) -> Option<Span> {
    let side = side?;
    let first = side.leaves.get(*leaf_indices.first()?)?;
    let last = side.leaves.get(*leaf_indices.last()?)?;
    Some(Span {
        start_line: first.start.row + 1,
        end_line: last.end.row + 1,
        start_byte: first.bytes.start,
        end_byte: last.bytes.end,
    })
}

/// The synthetic entity for changes outside every entity (imports, and
/// whitespace between entities), before its spans and tokens.
fn module_entity(path: &str, language: Language, change: ChangeKind) -> EntityChange {
    EntityChange {
        id: module_id(path),
        old_id: None,
        kind: "module".to_owned(),
        change,
        renamed: false,
        moved: false,
        reparented: false,
        formatting_only: None,
        parse_error: false,
        breadcrumb: vec![path.to_owned(), language.info().module_name.to_owned()],
        old_breadcrumb: None,
        old_span: None,
        new_span: None,
        changed_tokens: ChangedTokens::default(),
        nested_lines: Vec::new(),
        old_nested_lines: Vec::new(),
        members: Vec::new(),
    }
}

/// Token changes outside every entity, e.g. imports.
fn module_change(
    path: &str,
    language: Language,
    old: Option<&Parsed>,
    new: Option<&Parsed>,
    claimed_old: &[RangeInclusive<usize>],
    claimed_new: &[RangeInclusive<usize>],
) -> Option<EntityChange> {
    let module_leaves =
        |side: Option<&Parsed>, claimed| side.map_or_default(|side| side.module_leaves(claimed));
    let (old_leaves, new_leaves) = (
        module_leaves(old, claimed_old),
        module_leaves(new, claimed_new),
    );
    if old_leaves.is_empty() && new_leaves.is_empty() {
        return None;
    }
    let (old_side, new_side) = (side_of(old), side_of(new));
    let TokenDiff {
        old: old_changed,
        new: new_changed,
        reordered,
    } = diff_tokens(&old_side, &old_leaves, &new_side, &new_leaves);
    let (old_changed, new_changed): (Vec<usize>, Vec<usize>) = (
        old_changed.into_iter().collect(),
        new_changed.into_iter().collect(),
    );
    if old_changed.is_empty() && new_changed.is_empty() && !reordered {
        return None;
    }

    let change = match (old_leaves.is_empty(), new_leaves.is_empty()) {
        (true, _) => ChangeKind::Added,
        (_, true) => ChangeKind::Deleted,
        _ if old_changed.is_empty() && new_changed.is_empty() => ChangeKind::FormattingOnly,
        _ => ChangeKind::Modified,
    };
    let parse_error =
        old.is_some_and(Parsed::has_module_error) || new.is_some_and(Parsed::has_module_error);
    Some(EntityChange {
        parse_error,
        formatting_only: (change == ChangeKind::FormattingOnly)
            .then_some(FormattingChange::Reordered),
        old_span: module_span(old, &old_leaves),
        new_span: module_span(new, &new_leaves),
        changed_tokens: if parse_error {
            ChangedTokens::default()
        } else {
            ChangedTokens {
                old: old.map_or_default(|old| old.token_ranges(&old_changed)),
                new: new.map_or_default(|new| new.token_ranges(&new_changed)),
            }
        },
        nested_lines: new.map_or_default(|side| side.nested_lines(&new_leaves, side.roots())),
        old_nested_lines: old.map_or_default(|side| side.nested_lines(&old_leaves, side.roots())),
        ..module_entity(path, language, change)
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::changed_entity_ids;
    use crate::diff_contents;
    use crate::git::FileInput;
    use crate::languages::every_language;
    use crate::model::module_id;
    use crate::report::{FallbackReason, FileMode};
    use semdiff_lang_api::tokens::with_parse_budget;

    /// tree-sitter puts the `fi` it finds missing at the very end, past the
    /// last line break.
    #[test]
    fn a_token_missing_at_the_end_of_the_file_is_no_change_of_its_own() {
        let side = |text: &str| Some(("orders.sh".to_owned(), text.as_bytes().to_vec()));
        let old = "a() {\n  ls\n}\n\nb() {\n  cat x\n}\n";
        let new = "a() {\n  ls\n}\n\nb() {\n  if true; then\n    cat x\n}\n";
        let file = diff_contents(&every_language(), side(old), side(new));
        let changed: Vec<_> = file
            .entities
            .iter()
            .map(|entity| entity.id.as_str())
            .collect();
        assert_eq!(changed, ["orders.sh::function::b"]);
    }

    #[test]
    fn changed_entity_ids_are_the_diffs_entities_impact_runs_on() {
        let rust_old = "use a::b;\n\nmod inner {\n    fn kept() {}\n}\n\nfn edited() { 1 }\n\nfn deleted() { let gone = [3, 4]; }\n\nfn formatted(x: u8) {}\n\nfn moved() {}\n\nstruct Holder;\n";
        let rust_new = "use a::c;\n\npub mod inner {\n    fn kept() { 2 }\n}\n\nfn moved() {}\n\nfn edited() { 2 }\n\nfn added() {}\n\nfn formatted( x: u8 ) {}\n\nstruct Holder;\n";
        let side = |side: Option<(&str, &str)>| {
            side.map(|(path, text)| (path.to_owned(), text.as_bytes().to_vec()))
        };
        let ids = |old, new, split_sides| {
            changed_entity_ids(
                FileInput::from_contents(every_language(), side(old), side(new)),
                split_sides,
            )
        };
        assert_eq!(
            ids(Some(("lib.rs", rust_old)), Some(("lib.rs", rust_new)), true),
            [
                "lib.rs::module::inner",
                "lib.rs::module::inner::kept",
                "lib.rs::function::moved",
                "lib.rs::function::edited",
                "lib.rs::function::deleted",
                "lib.rs::function::added",
                "lib.rs::function::formatted",
            ]
        );

        // The same ids as `diff_file`'s report, filtered by what impact supports.
        let cases = [
            (Some(("lib.rs", rust_old)), Some(("lib.rs", rust_new))),
            (Some(("old.rs", rust_old)), Some(("lib.rs", rust_new))),
            (None, Some(("lib.rs", rust_new))),
            (Some(("lib.rs", rust_old)), None),
            (
                Some(("lib.rs", "fn a() {}\n\nfn b() { 1 }\n\nfn c() {}\n")),
                Some(("lib.rs", "fn a() {}\n\nfn b( { 1 }\n\nfn c() { 2 }\n")),
            ),
            (
                Some(("data.json", "{\"a\": 1}\n")),
                Some(("data.json", "{\"a\": 2}\n")),
            ),
            (Some(("notes.txt", "a\n")), Some(("notes.txt", "b\n"))),
        ];
        for (old, new) in cases {
            let file = diff_contents(&every_language(), side(old), side(new));
            let has_impact = every_language()
                .for_path(&file.path)
                .is_none_or(|language| language.graph().is_some());
            let expected: Vec<String> = file
                .entities
                .into_iter()
                .filter(|entity| has_impact && entity.id != module_id(&file.path))
                .map(|entity| entity.id)
                .collect();
            for split_sides in [true, false] {
                assert_eq!(ids(old, new, split_sides), expected, "{old:?} -> {new:?}");
            }
        }
    }

    /// The line diff can keep either copy of a repeated comment; the one
    /// above the entity that stays is still that entity's.
    #[test]
    fn an_entity_added_above_a_repeated_comment_takes_its_own_copy() {
        let side = |text: &str| Some(("x.yaml".to_owned(), text.as_bytes().to_vec()));
        let file = diff_contents(
            &every_language(),
            side("# default\na: 1\n"),
            side("# default\nb: 2\n# default\na: 1\n"),
        );
        let changed: Vec<(&str, Option<usize>)> = file
            .entities
            .iter()
            .map(|entity| {
                (
                    entity.id.as_str(),
                    entity.new_span.as_ref().map(|span| span.start_line),
                )
            })
            .collect();
        assert_eq!(changed, [("x.yaml::property::b", Some(1))]);
    }

    #[test]
    fn a_minified_file_is_a_line_diff() {
        let side = |text: &str| Some(("cart.js".to_owned(), text.as_bytes().to_vec()));
        let bundle = "/*! cart 1.0 */\n".to_owned() + &"function a(b){return b+1}".repeat(400);
        let edited = bundle.replacen("b+1", "b+2", 1);
        let source = "function a(b) {\n  return b + 1;\n}\n";
        for (old, new) in [
            (bundle.as_str(), edited.as_str()),
            (source, &bundle),
            (&bundle, source),
        ] {
            let file = diff_contents(&every_language(), side(old), side(new));
            assert!(file.minified() && !file.supported(), "{file:?}");
            assert_eq!(file.entities.len(), 0);
        }
    }

    #[test]
    fn a_long_line_in_a_file_of_code_is_not_minified() {
        let side = |text: &str| Some(("cart.js".to_owned(), text.as_bytes().to_vec()));
        let data = format!("const data = \"{}\";\n", "x".repeat(6000));
        let old = data + &"function a(b) {\n  return b + 1;\n}\n".repeat(300);
        let new = old.replacen("b + 1", "b + 2", 1);
        let file = diff_contents(&every_language(), side(&old), side(&new));
        assert!(file.supported() && !file.minified(), "{file:?}");
    }

    #[test]
    fn a_file_too_slow_to_parse_is_a_line_diff() {
        let old = "fn a() {\n    b(1, 2, 3);\n}\n".repeat(50);
        let new = old.replacen("b(1", "b(4", 1);
        let side = |text: &str| Some(("lib.rs".to_owned(), text.as_bytes().to_vec()));
        let file = with_parse_budget(Duration::ZERO, || {
            diff_contents(&every_language(), side(&old), side(&new))
        });
        assert!(
            matches!(
                file.mode,
                FileMode::LineDiff(FallbackReason::ParseTimedOut(_))
            ),
            "{file:?}"
        );
        assert_eq!(file.language_name(), Some("rust"));
    }
}

#[cfg(test)]
mod deferred_tests {
    use super::*;
    use crate::languages::every_language;
    use semdiff_lang_api::testing::fixture_sources;
    use semdiff_lang_api::tokens::Leaf;

    /// Each fixture file as `parse` leaves it, with the leaves of a walk of
    /// its whole tree.
    fn parsed_fixtures() -> Vec<(String, Parsed, Vec<Leaf>)> {
        fixture_sources(semdiff_languages::ALL)
            .into_iter()
            .filter_map(|(path, source)| {
                let language = every_language().for_path(&path)?;
                let tree = parse_tree(language, &source)?;
                let parsed = parse(path.clone(), Arc::from(source), language, tree)?;
                let whole = language.leaves(&parsed.syntax, &[]).leaves;
                Some((path, parsed, whole))
            })
            .collect()
    }

    #[test]
    fn deferred_leaves_collected_later_are_those_of_a_whole_walk() {
        let mut deferred = 0;
        for (path, mut parsed, whole) in parsed_fixtures() {
            deferred += parsed.deferred.len();
            let everything = 0..parsed.syntax.source().len();
            parsed.collect_leaves_in(vec![everything]);
            assert_eq!(
                format!("{:?}", parsed.leaves),
                format!("{whole:?}"),
                "{path}"
            );
            assert!(parsed.gaps.is_empty(), "{path}");
        }
        assert!(deferred > 0);
    }

    #[test]
    fn every_data_format_defers_leaves() {
        let mut deferring: FastMap<&str, bool> = FastMap::default();
        for (_, parsed, _) in parsed_fixtures() {
            if parsed.language.data_rules().is_some() {
                *deferring.entry(parsed.language.info().name).or_default() |=
                    !parsed.deferred.is_empty();
            }
        }
        assert!(!deferring.is_empty());
        for (language, defers) in deferring {
            assert!(defers, "{language}");
        }
    }

    #[test]
    fn a_pair_told_unchanged_changes_no_token_of_a_whole_walk() {
        let mut unchanged_pairs = 0;
        for (path, old_source) in fixture_sources(semdiff_languages::ALL) {
            let new_path = path
                .replace("/before/", "/after/")
                .replace("/old.", "/new.");
            let Ok(new_source) = std::fs::read_to_string(&new_path) else {
                continue;
            };
            if new_path == path {
                continue;
            }
            let side = |source: String| Some((path.clone(), source.into_bytes()));
            let input =
                FileInput::from_contents(every_language(), side(old_source), side(new_source));
            let (
                _,
                Some(PairedFile {
                    old: Some(mut old),
                    new: Some(mut new),
                    pairs,
                    unchanged,
                    ..
                }),
            ) = pair_sides(input, false, &[])
            else {
                continue;
            };
            for side in [&mut old, &mut new] {
                side.leaves = side.language.leaves(&side.syntax, &[]).leaves;
                side.gaps.clear();
            }
            let partners = partners(&pairs);
            for (pair, _) in pairs
                .iter()
                .zip(&unchanged)
                .filter(|&(_, &unchanged)| unchanged)
            {
                unchanged_pairs += 1;
                let (Some(old_entity), Some(new_entity)) =
                    (old.entities.get(pair.old), new.entities.get(pair.new))
                else {
                    panic!("{path}: a pair of unknown entities");
                };
                assert!(
                    diff_pair(&old, old_entity, &new, new_entity, pair, &partners).is_none(),
                    "{path}: {}",
                    new_entity.id
                );
            }
        }
        assert!(unchanged_pairs > 0);
    }

    #[test]
    fn leaves_on_either_side_of_a_gap_are_apart_in_a_whole_walk() {
        for (path, mut parsed, whole) in parsed_fixtures() {
            let deferred = parsed.deferred.len();
            parsed.collect_leaves_in(Vec::new());
            assert_eq!(parsed.gaps.len(), deferred, "{path}");
            let in_whole = |leaf: &Leaf| whole.iter().position(|other| other.bytes == leaf.bytes);
            for &gap in &parsed.gaps {
                let before = gap
                    .checked_sub(1)
                    .and_then(|before| parsed.leaves.get(before))
                    .and_then(in_whole);
                let after = parsed.leaves.get(gap).and_then(in_whole);
                match (before, after) {
                    (Some(before), Some(after)) => assert!(before + 1 < after, "{path} at {gap}"),
                    (None, Some(after)) => assert!(after > 0, "{path} at {gap}"),
                    (Some(before), None) => assert!(before + 1 < whole.len(), "{path} at {gap}"),
                    (None, None) => assert!(!whole.is_empty(), "{path} at {gap}"),
                }
            }
        }
    }
}
