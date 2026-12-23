use std::cell::OnceCell;
use std::iter::once;
use std::ops::{Range, RangeInclusive};
use std::sync::{Arc, OnceLock};
use std::thread;

use similar::{Algorithm, DiffOp, capture_diff_slices};
use tree_sitter::Tree;

use crate::data_formats::Layout;
use crate::extract::{Entity, LineIndex, indent_before, scope, trimmed};
use crate::git::{FileContent, FileInput, ImageSource};
use crate::images;
use crate::languages::{Language, Languages};
use crate::model::{
    ChangeKind, ChangedTokens, EntityChange, FileChange, FileStatus, NestedMember, Span,
    TokenRange, module_id,
};
use crate::pairing::{
    Pair, SIMILARITY_THRESHOLD, kept_lines, pair_file, rename_deleted_twins, words,
};
use crate::staging::StagePlan;
use crate::syntax::Syntax;
use crate::tokens::{
    Deferred, Leaf, Side, TokenDiff, Tokens, diff_tokens, leaf_range, merge_ranges, parse_tree,
    reparse_tree, with_deferred,
};
use crate::{FastMap, FastSet};

#[derive(Clone)]
pub(crate) struct Parsed {
    path: String,
    pub(crate) language: Language,
    /// Pairing reads the arena for deferred hashes and staging while it
    /// builds its plan, then frees it.
    pub(crate) syntax: Syntax,
    lines: LineIndex,
    pub(crate) entities: Vec<Entity>,
    /// Only what lies outside every entity until `collect_changed_leaves`,
    /// then also what changed entities hold.
    leaves: Vec<Leaf>,
    /// The subtrees of entities whose leaves `leaves` lacks until
    /// `collect_changed_leaves`.
    deferred: Vec<Deferred>,
    /// Positions in `leaves` before which lie leaves never collected (of an
    /// unchanged entity): the leaves around them are not adjacent.
    gaps: Vec<usize>,
    /// Byte ranges of syntax errors.
    pub(crate) errors: Vec<Range<usize>>,
    /// Entity indices by parent index, in document order.
    pub(crate) children: Vec<Vec<usize>>,
    /// Byte ranges of the identifier leaves of the whole side, which
    /// staging warnings collect when they first ask. Clones share them: a
    /// side reused across diffs collects them once.
    pub(crate) identifier_leaves: Arc<OnceLock<Vec<Range<usize>>>>,
}

impl Parsed {
    fn side(&self) -> Side<'_> {
        Side {
            source: self.syntax.source(),
            leaves: &self.leaves,
            by_lines: true,
            pair_lines: self.language.is_data(),
        }
    }

    fn leaf_range(&self, entity: &Entity) -> Range<usize> {
        leaf_range(&self.leaves, &self.staged_span(entity))
    }

    /// The deferred subtrees that overlap `span`.
    fn deferred_within(&self, span: &Range<usize>) -> &[Deferred] {
        let first = self
            .deferred
            .partition_point(|deferred| deferred.bytes.end <= span.start);
        let end = self
            .deferred
            .partition_point(|deferred| deferred.bytes.start < span.end);
        self.deferred.get(first..end.max(first)).unwrap_or_default()
    }

    /// Collects the deferred leaves that lie in `needed`, the spans of the
    /// entities whose leaves are compared.
    fn collect_leaves_in(&mut self, needed: Vec<Range<usize>>) {
        let needed = disjoint(needed);
        let overlaps = |deferred: &Deferred| {
            let at = needed.partition_point(|range| range.end <= deferred.bytes.start);
            needed
                .get(at)
                .is_some_and(|range| range.start < deferred.bytes.end)
        };
        (self.leaves, self.gaps) = with_deferred(
            self.language,
            &self.syntax,
            std::mem::take(&mut self.leaves),
            std::mem::take(&mut self.deferred),
            overlaps,
        );
    }

    /// The `changed` leaves as ranges, a run of adjacent ones as one.
    fn token_ranges(&self, changed: &[usize]) -> Vec<TokenRange> {
        changed
            .chunk_by(|&previous, &next| {
                let gap = self.gaps.partition_point(|&gap| gap <= previous);
                self.gaps.get(gap).is_none_or(|&gap| gap > next)
            })
            .flat_map(|run| merge_ranges(&self.leaves, run))
            .collect()
    }

    /// An entity's span with the anonymous tokens behind it, whitespace
    /// between or not (a class field's `;`): left out, they would lead the
    /// next item and move or stage with it, or change its parent when the
    /// entity moves out, and a `;` put on a line of its own would leave its
    /// field for the body. The closing
    /// delimiter of the enclosing body stays the body's. A data format's
    /// separating commas are layout that stays in front of the next entry.
    pub(crate) fn staged_span(&self, entity: &Entity) -> Range<usize> {
        let mut span = entity.span.start_byte..entity.span.end_byte;
        if self.language.is_data() {
            // A YAML entry whose value is a block ends past its line break;
            // the line break is its slot's, as for every other entry.
            return trimmed(self.syntax.source(), span);
        }
        let Some(mut node) = self
            .syntax
            .descendant_for_byte_range(span.end.saturating_sub(1), span.end)
        else {
            return span;
        };
        while let Some(parent) = node
            .parent()
            .filter(|parent| parent.end_byte() == span.end && parent.start_byte() >= span.start)
        {
            node = parent;
        }
        while let Some(token) = node.next_sibling().filter(|token| {
            // Only the first token may stand apart: a stray `;` on the line
            // after a field's own is the body's.
            let first = span.end == entity.span.end_byte;
            !token.is_named()
                && !self.language.starts_statement(*token)
                && self
                    .syntax
                    .source()
                    .get(span.end..token.start_byte())
                    .is_some_and(|gap| gap.is_empty() || first && gap.trim().is_empty())
                && token.next_sibling().is_some()
        }) {
            span.end = token.end_byte();
            node = token;
        }
        span
    }

    /// The comments directly above an entity that extraction gave it: from
    /// its span's start to the first node after them.
    fn attached_comments(&self, entity: &Entity) -> Option<Range<usize>> {
        let start = entity.span.start_byte;
        let end = self.syntax.past_comments(start)?;
        (start < end).then_some(start..end)
    }

    fn breadcrumb(&self, entity: &Entity, index: usize) -> Vec<String> {
        let names = scope(&self.entities, index)
            .into_iter()
            .chain(once((entity.kind.as_str(), entity.name.as_str())));
        let mut breadcrumb = vec![self.path.clone()];
        for (kind, name) in names {
            let is_container = self.language.container_key() == Some(name) && breadcrumb.len() > 1;
            // An array's item reads as an index: `include[1]`. A TOML array
            // table's name says its own (`bin[1]`).
            let is_index = kind == "item" && name.bytes().all(|byte| byte.is_ascii_digit());
            let is_nested = breadcrumb.len() > 1;
            match breadcrumb.last_mut() {
                Some(parent) if is_container => parent.push_str("{}"),
                Some(parent) if is_index && is_nested => parent.push_str(&format!("[{name}]")),
                _ if is_index => breadcrumb.push(format!("[{name}]")),
                _ => breadcrumb.push(name.to_owned()),
            }
        }
        breadcrumb
    }

    /// Leaves of `range` outside `excluded`, which must be in document order.
    fn leaves_outside<'a>(
        &self,
        range: Range<usize>,
        excluded: impl Iterator<Item = &'a Entity>,
    ) -> Vec<usize> {
        let mut leaves = Vec::new();
        let mut next = range.start;
        for entity in excluded {
            let excluded_range = self.leaf_range(entity);
            leaves.extend(next..excluded_range.start);
            next = next.max(excluded_range.end);
        }
        leaves.extend(next..range.end);
        leaves
    }

    fn children_of(&self, index: usize) -> impl Iterator<Item = &Entity> + Clone {
        self.children
            .get(index)
            .into_iter()
            .flatten()
            .filter_map(|&child| self.entities.get(child))
    }

    /// Lines of the `excluded` entities that hold none of the `own` leaves,
    /// as sorted ranges.
    fn nested_lines<'a>(
        &self,
        own: &[usize],
        excluded: impl Iterator<Item = &'a Entity>,
    ) -> Vec<RangeInclusive<usize>> {
        let own_lines: FastSet<usize> = own
            .iter()
            .filter_map(|&index| self.leaves.get(index))
            .flat_map(|leaf| leaf.start.row + 1..=leaf.end.row + 1)
            .collect();
        let mut ranges: Vec<RangeInclusive<usize>> = Vec::new();
        let nested = excluded
            .flat_map(|entity| entity.span.start_line..=entity.span.end_line)
            .filter(|line| !own_lines.contains(line));
        for line in nested {
            match ranges.last_mut() {
                Some(last) if line <= last.end() + 1 => {
                    *last = *last.start()..=line.max(*last.end());
                }
                _ => ranges.push(line..=line),
            }
        }
        ranges
    }

    /// The nearest descendants of `index` that `is_paired` holds. A lone
    /// entity covers its other descendants, but these have blocks of their
    /// own (a member moved out of a deleted class).
    fn paired_descendants(&self, index: usize, is_paired: &dyn Fn(usize) -> bool) -> Vec<usize> {
        // A loop with a stack of its own, not recursion: entities can nest
        // deeper than a thread's stack holds frames.
        let children = |index: usize| self.children.get(index).into_iter().flatten().rev();
        let mut paired = Vec::new();
        let mut pending: Vec<usize> = children(index).copied().collect();
        while let Some(child) = pending.pop() {
            if is_paired(child) {
                paired.push(child);
            } else {
                pending.extend(children(child));
            }
        }
        paired
    }

    /// Leaves of an entity that belong to none of its child entities.
    fn own_leaves(&self, entity: &Entity, index: usize) -> Vec<usize> {
        self.leaves_outside(self.leaf_range(entity), self.children_of(index))
    }

    /// The whitespace before each of the `own` leaves but the first, and
    /// whether a child comes before it. After a child it is the whitespace out
    /// of the child: whitespace belongs to what follows it, as in staging, so a
    /// blank line after a child is this entity's layout and one before a child
    /// is between entities (the module's).
    fn own_gaps(&self, own: &[usize]) -> Vec<Option<(bool, &str)>> {
        own.windows(2)
            .map(|pair| {
                let (&previous, &current) = (pair.first()?, pair.get(1)?);
                let gap = self.syntax.source().get(
                    self.leaves.get(current.checked_sub(1)?)?.bytes.end
                        ..self.leaves.get(current)?.bytes.start,
                )?;
                Some((previous + 1 != current, gap))
            })
            .collect()
    }

    fn roots(&self) -> impl Iterator<Item = &Entity> + Clone {
        self.entities
            .iter()
            .filter(|entity| entity.parent.is_none())
    }

    /// Leaves outside every entity and outside the `claimed` lines: imports
    /// and other top-level statements.
    fn module_leaves(&self, claimed: &[RangeInclusive<usize>]) -> Vec<usize> {
        let mut leaves = self.leaves_outside(0..self.leaves.len(), self.roots());
        leaves.retain(|&index| {
            self.leaves.get(index).is_some_and(|leaf| {
                // A token the parser found missing has no text: it sits after
                // the text before it, which at the end of the file is on the
                // last line, not past it.
                let line = if leaf.bytes.is_empty() {
                    self.line_of(leaf.bytes.start.saturating_sub(1))
                } else {
                    leaf.start.row + 1
                };
                !claimed.iter().any(|lines| lines.contains(&line))
            })
        });
        leaves
    }

    /// The layout of an entity that is not content, for languages where it
    /// counts (`LanguagePlugin::layout_of`).
    fn layout_of(&self, entity: &Entity) -> Option<Layout<'_>> {
        self.language
            .layout_of(&self.syntax, &self.staged_span(entity))
    }

    /// 1-based number of the line holding `byte`.
    pub(crate) fn line_of(&self, byte: usize) -> usize {
        self.lines.line_of(byte)
    }

    /// 1-based line range of every syntax error.
    fn error_lines(&self) -> impl Iterator<Item = RangeInclusive<usize>> {
        self.errors.iter().map(|error| {
            self.line_of(error.start)..=self.line_of(error.end.saturating_sub(1).max(error.start))
        })
    }

    /// Whole lines `first..=last` as a span.
    fn lines_span(&self, first: usize, last: usize) -> Span {
        Span {
            start_line: first,
            end_line: last,
            start_byte: self.lines.start_of(first),
            end_byte: self.lines.start_of(last + 1),
        }
    }

    fn text(&self, span: &Span) -> &str {
        self.syntax
            .source()
            .get(span.start_byte..span.end_byte)
            .unwrap_or_default()
    }

    /// An entity that extraction lost to a syntax error on this side has no
    /// counterpart to pair with, and would read as added or deleted. Heuristic:
    /// `lines` are where this side has what the `other` side has as the
    /// entity (`salvaged_region`), and `own_lines` those of them that are
    /// the entity's alone. When errors here cover any of the `lines`, those
    /// hold most of the entity's words, and the errors and `own_lines` hold
    /// its name, that is the entity, and this is their span. The rest of
    /// `lines` can be a neighbour's and stays with the module.
    fn error_region_of(
        &self,
        other: &Parsed,
        other_entity: &Entity,
        lines: &RangeInclusive<usize>,
        own_lines: Option<RangeInclusive<usize>>,
    ) -> Option<Span> {
        let widen = |(first, last): (usize, usize), lines: &RangeInclusive<usize>| {
            (first.min(*lines.start()), last.max(*lines.end()))
        };
        let error_bounds = self
            .error_lines()
            .filter(|error| error.start() <= lines.end() && lines.start() <= error.end())
            .fold(None, |bounds, error| {
                Some(bounds.map_or((*error.start(), *error.end()), |bounds| {
                    widen(bounds, &error)
                }))
            })?;
        let own = other.text(&other_entity.span);
        let counterpart = self.text(&self.lines_span(*lines.start(), *lines.end()));
        // How much of the entity the lines hold, not how alike they are: the
        // lines run between kept lines, so they can hold its neighbours too.
        let own_words: FastSet<&str> = words(own).collect();
        let counterpart_words: FastSet<&str> = words(counterpart).collect();
        let held = own_words.intersection(&counterpart_words).count();
        if held == 0 || (held as f64 / own_words.len() as f64) < SIMILARITY_THRESHOLD {
            return None;
        }
        let (first, last) =
            own_lines.map_or(error_bounds, |own_lines| widen(error_bounds, &own_lines));
        let region = self.lines_span(first, last);
        let region_text = self.text(&region);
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

    /// Whether a syntax error touches `span` outside the `excluded` entities.
    fn has_error_outside<'a>(
        &self,
        span: &Span,
        excluded: impl Iterator<Item = &'a Entity> + Clone,
    ) -> bool {
        self.errors.iter().any(|error| {
            let touches = if error.is_empty() {
                (span.start_byte..=span.end_byte).contains(&error.start)
            } else {
                error.start < span.end_byte && error.end > span.start_byte
            };
            touches
                && !excluded.clone().any(|entity| {
                    entity.span.start_byte <= error.start && error.end <= entity.span.end_byte
                })
        })
    }

    fn has_own_error(&self, entity: &Entity, index: usize) -> bool {
        self.has_error_outside(&entity.span, self.children_of(index))
    }

    fn has_error(&self, entity: &Entity) -> bool {
        self.has_error_outside(&entity.span, std::iter::empty())
    }

    fn has_module_error(&self) -> bool {
        let whole_file = Span {
            start_line: 0,
            end_line: 0,
            start_byte: 0,
            end_byte: self.syntax.source().len(),
        };
        self.has_error_outside(&whole_file, self.roots())
    }

    /// Whether every syntax error here is on lines that `other_line` (this
    /// side's line to the other's) keeps in a row, and the other side has the
    /// same error at the same place on its lines.
    fn errors_kept_in(&self, other: &Parsed, other_line: &FastMap<usize, usize>) -> bool {
        let other_errors: FastSet<&Range<usize>> = other.errors.iter().collect();
        self.errors
            .iter()
            .zip(self.error_lines())
            .all(|(error, lines)| {
                let first = *lines.start();
                let Some(&other_first) = other_line.get(&first) else {
                    return false;
                };
                let start =
                    other.lines.start_of(other_first) + error.start - self.lines.start_of(first);
                lines
                    .clone()
                    .all(|line| other_line.get(&line) == Some(&(other_first + line - first)))
                    && other_errors.contains(&(start..start + error.len()))
            })
    }

    /// Whether a syntax error outside every entity spans lines, or is the
    /// root of the tree: error recovery may have swallowed entities in it,
    /// and moved the boundaries of those around it.
    fn has_wide_module_error(&self) -> bool {
        self.syntax.tree().root_node().is_error()
            || self
                .errors
                .iter()
                .zip(self.error_lines())
                .any(|(error, lines)| {
                    lines.start() != lines.end()
                        && !self.roots().any(|root| {
                            root.span.start_byte <= error.start && error.end <= root.span.end_byte
                        })
                })
    }

    /// Why the syntax errors of this side keep each entity from being
    /// staged, if they do: one inside it, or one in the own text of an entity
    /// around it, which bounds it.
    fn refusals(&self) -> Vec<Option<String>> {
        self.entities
            .iter()
            .map(|entity| {
                if self.has_error(entity) {
                    return Some("a syntax error inside it makes its boundaries unreliable".to_owned());
                }
                std::iter::successors(entity.parent, |&parent| self.entities.get(parent)?.parent)
                    .find_map(|ancestor| {
                        let around = self.entities.get(ancestor)?;
                        self.has_own_error(around, ancestor).then(|| {
                            format!(
                                "a syntax error in `{}`, around it, makes its boundaries unreliable",
                                around.name
                            )
                        })
                    })
            })
            .collect()
    }
}

/// `None` when the side cannot be diffed at all (no parse tree).
pub(crate) fn parse(
    path: String,
    source: Arc<str>,
    language: Language,
    tree: Tree,
) -> Option<Parsed> {
    let syntax = Syntax::new(tree, source, language.grammar());
    let entities = language.extract_entities(&path, &syntax)?;
    let lines = LineIndex::new(syntax.source());
    let children = child_indices(&entities);
    let mut parsed = Parsed {
        path,
        language,
        syntax,
        lines,
        entities,
        leaves: Vec::new(),
        deferred: Vec::new(),
        gaps: Vec::new(),
        errors: Vec::new(),
        children,
        identifier_leaves: Arc::default(),
    };
    // Which entities changed is known once they are paired.
    let roots = disjoint(
        parsed
            .roots()
            .map(|entity| parsed.staged_span(entity))
            .collect(),
    );
    let Tokens {
        leaves,
        errors,
        deferred,
    } = language.leaves(&parsed.syntax, &roots);
    parsed.leaves = leaves;
    parsed.errors = errors;
    parsed.deferred = deferred;
    Some(parsed)
}

/// `ranges`, sorted, with those that overlap joined.
fn disjoint(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.sort_unstable_by_key(|range| range.start);
    let mut joined: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for range in ranges {
        match joined.last_mut() {
            Some(last) if range.start < last.end => last.end = last.end.max(range.end),
            _ => joined.push(range),
        }
    }
    joined
}

/// The entities that `keep` marks, each with the nearest of its ancestors that
/// is kept as its parent, renumbered to its new index.
fn retain_entities(entities: Vec<Entity>, keep: &[bool]) -> Vec<Entity> {
    let mut next = 0;
    let numbers: Vec<Option<usize>> = keep
        .iter()
        .map(|&kept| {
            kept.then(|| {
                next += 1;
                next - 1
            })
        })
        .collect();
    let parents: Vec<Option<usize>> = entities.iter().map(|entity| entity.parent).collect();
    entities
        .into_iter()
        .zip(&numbers)
        .filter_map(|(mut entity, number)| {
            (*number)?;
            entity.parent = std::iter::successors(entity.parent, |&parent| {
                parents.get(parent).copied().flatten()
            })
            .find_map(|ancestor| numbers.get(ancestor).copied().flatten());
            Some(entity)
        })
        .collect()
}

/// The indices of each entity's children, in document order.
fn child_indices(entities: &[Entity]) -> Vec<Vec<usize>> {
    let mut children = vec![Vec::new(); entities.len()];
    for (index, entity) in entities.iter().enumerate() {
        if let Some(siblings) = entity.parent.and_then(|parent| children.get_mut(parent)) {
            siblings.push(index);
        }
    }
    children
}

struct PairedFile {
    language: Language,
    old: Option<Parsed>,
    new: Option<Parsed>,
    pairs: Vec<Pair>,
    /// Of each pair, whether it is unchanged, its leaves then left uncollected.
    unchanged: Vec<bool>,
}

/// Whether diffing `path`, whose new side starts with `head`, takes both
/// sides' contents (its language's entities, an image's preview) rather than
/// git's line changes alone.
pub(crate) fn reads_contents(languages: &Languages, path: &str, head: &[u8]) -> bool {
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
        (Some(old), Some(new)) if change.parse_errors => {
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
        _ if !change.parse_errors => Some(FastMap::default()),
        (Some(old), Some(new), Some(kept)) if !stretched => {
            refusals(old, new, &pairs, kept, &module)
        }
        _ => None,
    };
    change.plan = match refused {
        Some(refused) => StagePlan::new(language, module, old, new, &pairs, refused)
            .map_err(|error| error.to_string()),
        None => Err("a side has syntax errors, so entity boundaries are unreliable".to_owned()),
    };
    // A declaration that only moved to another statement of its parent
    // changes no tokens, of its own or its parent's: the parent shows as
    // reordered, and its unit stages the move.
    if let Ok(plan) = &change.plan {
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
    if let Ok(plan) = &change.plan {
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
    if let Ok(plan) = &change.plan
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
    change
}

/// Whether error recovery stretched a changed entity over lines that the
/// line diff keeps (`kept`, old and new line) outside it on the other side,
/// a neighbour's or the module's, or reported one added or deleted whose
/// every line it keeps: entity blocks would show changes that are not there.
fn recovery_stretched(entities: &[EntityChange], kept: &[(usize, usize)]) -> bool {
    let new_of: FastMap<usize, usize> = kept.iter().copied().collect();
    let old_of: FastMap<usize, usize> = kept.iter().map(|&(old, new)| (new, old)).collect();
    let lines = |span: Option<&Span>| span.map(|span| span.start_line..=span.end_line);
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
/// in its order, but not those of files without consumers or of kind `module`.
pub(crate) fn changed_entity_ids(input: FileInput, split_sides: bool) -> Vec<String> {
    if input
        .languages
        .for_text(input.path(), input.head())
        .is_none_or(|language| !language.has_consumers())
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
        .filter(|entity| entity.kind != "module")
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
        binary: old_text.is_none() || new_text.is_none(),
        supported: false,
        parse_errors: false,
        parse_timed_out: false,
        minified: false,
        language: None,
        entities: Vec::new(),
        old_text: None,
        new_text: None,
        old_image,
        new_image,
        old_mode,
        new_mode,
        plan: Err("unsupported language or binary file".to_owned()),
    };
    let (Some(old_text), Some(new_text)) = (old_text, new_text) else {
        return (change, None);
    };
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
        change.minified = true;
        change.language = Some(language.name());
        change.plan = Err("a side is minified".to_owned());
        return (change, None);
    }
    // A side with text but no tree ran over the parse budget.
    let timed_out = |mut change: FileChange| {
        change.parse_timed_out = true;
        change.language = Some(language.name());
        change.plan = Err("a side is too slow to parse".to_owned());
        (change, None)
    };
    let reusable = |path: &Option<String>, text: &Option<Arc<str>>| {
        parsed.iter().copied().find(|side| {
            side.parsed.language.name() == language.name()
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
    if language.is_data()
        && let (Some(old), Some(new)) = (old.as_mut(), new.as_mut())
    {
        unfold_reflowed(old, new);
        unfold_reflowed(new, old);
    }
    change.supported = true;
    change.parse_errors = [&old, &new]
        .into_iter()
        .flatten()
        .any(|parsed| !parsed.errors.is_empty());
    change.language = Some(language.name());
    let pairs = match (&mut old, &mut new) {
        (Some(old), Some(new)) => {
            let pairs = pair_file(old, new, change.parse_errors);
            if language.wraps_entities() && dissolve_wrappers(old, new, &pairs) {
                pair_file(old, new, change.parse_errors)
            } else {
                pairs
            }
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
            pairs,
            unchanged,
        }),
    )
}

/// Which pairs are unchanged (`is_unchanged`), once the leaves of the
/// entities of the others are collected: no other entity's are compared.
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
        pairs
            .iter()
            .zip(&unchanged)
            .filter(|&(_, &unchanged)| !unchanged)
            .filter_map(|(pair, _)| side.entities.get(index(pair)))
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
    let mut dissolved = false;
    for (side, keep) in [(old, keep_old), (new, keep_new)] {
        if keep.iter().all(|&kept| kept) {
            continue;
        }
        dissolved = true;
        side.entities = retain_entities(std::mem::take(&mut side.entities), &keep);
        side.children = child_indices(&side.entities);
    }
    dissolved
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

/// Leaves out the descendants of `side`'s entities whose value is on one
/// line on the `other` side: a one-line array or object is one value there,
/// so laying it out over several lines is its formatting, not new entries.
fn unfold_reflowed(side: &mut Parsed, other: &Parsed) {
    let inline: FastSet<&str> = other
        .entities
        .iter()
        .enumerate()
        .filter(|(index, entity)| {
            other.children.get(*index).is_none_or(Vec::is_empty)
                && other
                    .syntax
                    .past_comments(entity.span.start_byte)
                    .and_then(|start| other.syntax.source().get(start..entity.span.end_byte))
                    .is_some_and(|value| !value.contains('\n'))
        })
        .map(|(_, entity)| entity.id.as_str())
        .collect();
    let mut keep: Vec<bool> = Vec::with_capacity(side.entities.len());
    for entity in &side.entities {
        let parent = entity
            .parent
            .and_then(|parent| Some((side.entities.get(parent)?, *keep.get(parent)?)));
        keep.push(match parent {
            Some((parent, parent_kept)) => parent_kept && !inline.contains(parent.id.as_str()),
            None => true,
        });
    }
    if keep.iter().all(|&kept| kept) {
        return;
    }
    side.entities = retain_entities(std::mem::take(&mut side.entities), &keep);
    side.children = child_indices(&side.entities);
}

/// Leaves out of an entity the comment lines right above it that the line
/// diff keeps unchanged outside its pair's other entity, or at all when it
/// has none: a blank line or a neighbour came or went between comment and
/// entity, or the entity came or went below a comment that stays, which
/// changes what the comment attaches to, not the comment.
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
    for operation in
        capture_diff_slices(Algorithm::Myers, &trimmed(&old_lines), &trimmed(&new_lines))
    {
        if let DiffOp::Equal {
            old_index,
            new_index,
            len,
        } = operation
        {
            for offset in 1..=len {
                let (old_line, new_line) = (old_index + offset, new_index + offset);
                if old_lines.get(old_line - 1) != new_lines.get(new_line - 1) {
                    continue;
                }
                old_to_new.insert(old_line, new_line);
                new_to_old.insert(new_line, old_line);
            }
        }
    }
    // The diff can keep either copy of a repeated comment: a pair whose
    // comments read the same on both sides keeps its own.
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
        let old_text = old_lines.get(old_range.start - 1..old_range.end - 1);
        if old_text.is_none() || old_text != new_lines.get(new_range.start - 1..new_range.end - 1) {
            continue;
        }
        for (old_line, new_line) in old_range.zip(new_range) {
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
                let comments = side.attached_comments(entity)?;
                let counterpart = counterparts
                    .get(&index)
                    .and_then(|&other_index| other.entities.get(other_index));
                let kept_outside =
                    (side.line_of(comments.start)..side.line_of(comments.end)).all(|line| {
                        map.get(&line).is_some_and(|other_line| {
                            counterpart.is_none_or(|other_entity| {
                                !(other_entity.span.start_line..=other_entity.span.end_line)
                                    .contains(other_line)
                            })
                        })
                    });
                kept_outside.then(|| (index, comments.end, side.line_of(comments.end)))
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
                claimed_old.extend(
                    salvaged
                        .as_ref()
                        .map(|span| span.start_line..=span.end_line),
                );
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
                claimed_new.extend(
                    salvaged
                        .as_ref()
                        .map(|span| span.start_line..=span.end_line),
                );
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
/// counterpart's own lines (`Parsed::error_region_of`). `kept` caches the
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
    lost_on.error_region_of(side, entity, &(first..=last), own)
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
        // A line that the entity starts or ends on is its own, also when a
        // member shares it (`class Tax { rate() {} }`).
        let range = side.leaf_range(entity);
        let ends: Vec<usize> = [Some(range.start), range.end.checked_sub(1)]
            .into_iter()
            .flatten()
            .filter(|leaf| {
                !members
                    .iter()
                    .any(|member| side.leaf_range(member).contains(leaf))
            })
            .collect();
        let nested_lines = side.nested_lines(&ends, members.iter().copied());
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
            formatting_only: false,
            reordered: false,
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
        formatting_only: true,
        reordered: true,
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
    formatting_only: bool,
    reordered: bool,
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
    let formatting_only = !real_changes
        && (reordered
            || old
                .own_gaps(&old_compared)
                .iter()
                .zip(new.own_gaps(&new_compared))
                // A child where there was none, or none where there was one,
                // is the child's change, not this entity's layout.
                .any(|(old_gap, new_gap)| {
                    old_gap.zip(new_gap).is_some_and(
                        |((old_after_child, old), (new_after_child, new))| {
                            old_after_child == new_after_child && rebased(old) != new
                        },
                    )
                })
            // A layout holds the indentation, as far as it is the entity's.
            || match (old.layout_of(old_entity), new.layout_of(new_entity)) {
                (None, None) => {
                    let old_indentation = indentation(old.syntax.source(), old_entity.span.start_byte);
                    rebased(&format!("\n{old_indentation}")).strip_prefix('\n')
                        != Some(indentation(new.syntax.source(), new_entity.span.start_byte))
                }
                (old_layout, new_layout) => old_layout != new_layout,
            });
    let change = if real_changes {
        ChangeKind::Modified
    } else if pair.renamed {
        ChangeKind::Renamed
    } else if pair.moved {
        ChangeKind::Moved
    } else if formatting_only {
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
        reordered: reordered && !real_changes,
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
            reordered,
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
            reordered,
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

fn side_of(parsed: Option<&Parsed>) -> Side<'_> {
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
        formatting_only: false,
        reordered: false,
        parse_error: false,
        breadcrumb: vec![path.to_owned(), language.module_name().to_owned()],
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
        formatting_only: change == ChangeKind::FormattingOnly,
        reordered: change == ChangeKind::FormattingOnly,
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

#[cfg(all(test, feature = "lang-rust", feature = "lang-json"))]
mod tests {
    use std::time::Duration;

    use super::changed_entity_ids;
    use crate::git::FileInput;
    use crate::languages::{LanguagePlugin, Languages};
    use crate::tokens::with_parse_budget;
    use crate::{RenderOptions, diff_contents, render_contents};

    #[test]
    fn changed_entity_ids_are_the_diffs_entities_impact_runs_on() {
        let rust_old = "use a::b;\n\nmod inner {\n    fn kept() {}\n}\n\nfn edited() { 1 }\n\nfn deleted() { let gone = [3, 4]; }\n\nfn formatted(x: u8) {}\n\nfn moved() {}\n\nstruct Holder;\n";
        let rust_new = "use a::c;\n\npub mod inner {\n    fn kept() { 2 }\n}\n\nfn moved() {}\n\nfn edited() { 2 }\n\nfn added() {}\n\nfn formatted( x: u8 ) {}\n\nstruct Holder;\n";
        let side = |side: Option<(&str, &str)>| {
            side.map(|(path, text)| (path.to_owned(), text.as_bytes().to_vec()))
        };
        let ids = |old, new, split_sides| {
            changed_entity_ids(
                FileInput::from_contents(Languages::default(), side(old), side(new)),
                split_sides,
            )
        };
        assert_eq!(
            ids(Some(("lib.rs", rust_old)), Some(("lib.rs", rust_new)), true),
            [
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
            let file = diff_contents(&Languages::default(), side(old), side(new));
            let has_impact = Languages::default()
                .for_path(&file.path)
                .is_none_or(LanguagePlugin::has_consumers);
            let expected: Vec<String> = file
                .entities
                .into_iter()
                .filter(|entity| has_impact && entity.kind != "module")
                .map(|entity| entity.id)
                .collect();
            for split_sides in [true, false] {
                assert_eq!(ids(old, new, split_sides), expected, "{old:?} -> {new:?}");
            }
        }
    }

    /// The line diff can keep either copy of a repeated comment; the one
    /// above the entity that stays is still that entity's.
    #[cfg(feature = "lang-yaml")]
    #[test]
    fn an_entity_added_above_a_repeated_comment_takes_its_own_copy() {
        let side = |text: &str| Some(("x.yaml".to_owned(), text.as_bytes().to_vec()));
        let file = diff_contents(
            &Languages::default(),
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
            let file = diff_contents(&Languages::default(), side(old), side(new));
            assert!(file.minified && !file.supported, "{file:?}");
            assert_eq!(file.entities.len(), 0);
        }
        let rendered = render_contents(
            &Languages::default(),
            side(&bundle),
            side(&edited),
            &RenderOptions::default(),
        );
        assert!(
            rendered.starts_with("cart.js · JavaScript · minified, line diff\n"),
            "{rendered}"
        );
    }

    #[test]
    fn a_long_line_in_a_file_of_code_is_not_minified() {
        let side = |text: &str| Some(("cart.js".to_owned(), text.as_bytes().to_vec()));
        let data = format!("const data = \"{}\";\n", "x".repeat(6000));
        let old = data + &"function a(b) {\n  return b + 1;\n}\n".repeat(300);
        let new = old.replacen("b + 1", "b + 2", 1);
        let file = diff_contents(&Languages::default(), side(&old), side(&new));
        assert!(file.supported && !file.minified, "{file:?}");
    }

    #[test]
    fn a_file_too_slow_to_parse_is_a_line_diff() {
        let old = "fn a() {\n    b(1, 2, 3);\n}\n".repeat(50);
        let new = old.replacen("b(1", "b(4", 1);
        let side = |text: &str| Some(("lib.rs".to_owned(), text.as_bytes().to_vec()));
        let (file, rendered) = with_parse_budget(Duration::ZERO, || {
            (
                diff_contents(&Languages::default(), side(&old), side(&new)),
                render_contents(
                    &Languages::default(),
                    side(&old),
                    side(&new),
                    &RenderOptions::default(),
                ),
            )
        });
        assert!(file.parse_timed_out && !file.supported, "{file:?}");
        assert_eq!(file.language, Some("rust"));
        assert!(
            rendered.starts_with("lib.rs · Rust · too slow to parse, line diff\n"),
            "{rendered}"
        );
        assert!(
            rendered.contains("~     b({+4+}[-1-], 2, 3);\n"),
            "{rendered}"
        );
    }
}

#[cfg(test)]
mod deferred_tests {
    use super::*;
    use crate::syntax::tests::fixture_sources;

    /// Each fixture file as `parse` leaves it, with the leaves of a walk of
    /// its whole tree.
    fn parsed_fixtures() -> Vec<(String, Parsed, Vec<Leaf>)> {
        fixture_sources()
            .into_iter()
            .filter_map(|(path, source)| {
                let language = Languages::default().for_path(&path)?;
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
    fn a_pair_told_unchanged_changes_no_token_of_a_whole_walk() {
        let mut unchanged_pairs = 0;
        for (path, old_source) in fixture_sources() {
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
                FileInput::from_contents(Languages::default(), side(old_source), side(new_source));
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
