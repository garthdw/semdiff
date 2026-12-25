//! One side of a file, parsed, with its entities and leaves.

use std::iter::once;
use std::ops::{Range, RangeInclusive};
use std::sync::{Arc, OnceLock};

use tree_sitter::Tree;

use crate::model::TokenRange;
use crate::token_diff::{SideTokens, merge_ranges};
use semdiff_lang_api::Language;
use semdiff_lang_api::data_formats::Layout;
use semdiff_lang_api::extract::Span;
use semdiff_lang_api::extract::{Entity, LineIndex, scope, trimmed};
use semdiff_lang_api::syntax::Syntax;
use semdiff_lang_api::tokens::{Deferred, Leaf, Tokens, leaf_range, with_deferred};
use semdiff_lang_api::{FastMap, FastSet};

#[derive(Clone)]
pub(crate) struct Parsed {
    pub(crate) path: String,
    pub(crate) language: Language,
    /// Pairing reads the arena for deferred hashes and staging while it
    /// builds its plan, then frees it.
    pub(crate) syntax: Syntax,
    lines: LineIndex,
    pub(crate) entities: Vec<Entity>,
    /// Only what lies outside every entity until `collect_changed_leaves`,
    /// then also what changed entities hold.
    pub(crate) leaves: Vec<Leaf>,
    /// The subtrees of entities whose leaves `leaves` lacks until
    /// `collect_changed_leaves`.
    pub(crate) deferred: Vec<Deferred>,
    /// Positions in `leaves` before which lie leaves never collected (of an
    /// unchanged entity): the leaves around them are not adjacent.
    pub(crate) gaps: Vec<usize>,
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
    pub(crate) fn side(&self) -> SideTokens<'_> {
        SideTokens {
            source: self.syntax.source(),
            leaves: &self.leaves,
            by_lines: true,
            pair_lines: self.language.info().is_data,
        }
    }

    pub(crate) fn leaf_range(&self, entity: &Entity) -> Range<usize> {
        leaf_range(&self.leaves, &self.staged_span(entity))
    }

    /// The deferred subtrees that overlap `span`.
    pub(crate) fn deferred_within(&self, span: &Range<usize>) -> &[Deferred] {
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
    pub(crate) fn collect_leaves_in(&mut self, needed: Vec<Range<usize>>) {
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
    pub(crate) fn token_ranges(&self, changed: &[usize]) -> Vec<TokenRange> {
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
        if self.language.info().is_data {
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
    pub(crate) fn attached_comments(&self, entity: &Entity) -> Option<Range<usize>> {
        let start = entity.span.start_byte;
        let end = self.syntax.past_comments(start)?;
        (start < end).then_some(start..end)
    }

    pub(crate) fn breadcrumb(&self, entity: &Entity, index: usize) -> Vec<String> {
        let names = scope(&self.entities, index)
            .into_iter()
            .chain(once((entity.kind.as_str(), entity.name.as_str())));
        let mut breadcrumb = vec![self.path.clone()];
        for (kind, name) in names {
            let is_container =
                self.language.info().container_key == Some(name) && breadcrumb.len() > 1;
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
    pub(crate) fn leaves_outside<'a>(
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

    pub(crate) fn children_of(&self, index: usize) -> impl Iterator<Item = &Entity> + Clone {
        self.children
            .get(index)
            .into_iter()
            .flatten()
            .filter_map(|&child| self.entities.get(child))
    }

    /// Lines of the `excluded` entities that hold none of the `own` leaves,
    /// as sorted ranges.
    pub(crate) fn nested_lines<'a>(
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
    pub(crate) fn paired_descendants(
        &self,
        index: usize,
        is_paired: &dyn Fn(usize) -> bool,
    ) -> Vec<usize> {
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
    pub(crate) fn own_leaves(&self, entity: &Entity, index: usize) -> Vec<usize> {
        self.leaves_outside(self.leaf_range(entity), self.children_of(index))
    }

    /// The whitespace before each of the `own` leaves but the first, and
    /// whether a child comes before it. After a child it is the whitespace out
    /// of the child: whitespace belongs to what follows it, as in staging, so a
    /// blank line after a child is this entity's layout and one before a child
    /// is between entities (the module's).
    pub(crate) fn own_gaps(&self, own: &[usize]) -> Vec<Option<(bool, &str)>> {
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

    pub(crate) fn roots(&self) -> impl Iterator<Item = &Entity> + Clone {
        self.entities
            .iter()
            .filter(|entity| entity.parent.is_none())
    }

    /// Leaves outside every entity and outside the `claimed` lines: imports
    /// and other top-level statements.
    pub(crate) fn module_leaves(&self, claimed: &[RangeInclusive<usize>]) -> Vec<usize> {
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
    pub(crate) fn layout_of(&self, entity: &Entity) -> Option<Layout<'_>> {
        self.language
            .layout_of(&self.syntax, &self.staged_span(entity))
    }

    /// 1-based number of the line holding `byte`.
    pub(crate) fn line_of(&self, byte: usize) -> usize {
        self.lines.line_of(byte)
    }

    /// 1-based line range of every syntax error.
    pub(crate) fn error_lines(&self) -> impl Iterator<Item = RangeInclusive<usize>> {
        self.errors.iter().map(|error| {
            self.line_of(error.start)..=self.line_of(error.end.saturating_sub(1).max(error.start))
        })
    }

    /// Whole lines `first..=last` as a span.
    pub(crate) fn lines_span(&self, first: usize, last: usize) -> Span {
        Span {
            start_line: first,
            end_line: last,
            start_byte: self.lines.start_of(first),
            end_byte: self.lines.start_of(last + 1),
        }
    }

    pub(crate) fn text(&self, span: &Span) -> &str {
        self.syntax
            .source()
            .get(span.start_byte..span.end_byte)
            .unwrap_or_default()
    }

    /// Whether a syntax error touches `span` outside the `excluded` entities.
    pub(crate) fn has_error_outside<'a>(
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

    pub(crate) fn has_own_error(&self, entity: &Entity, index: usize) -> bool {
        self.has_error_outside(&entity.span, self.children_of(index))
    }

    pub(crate) fn has_error(&self, entity: &Entity) -> bool {
        self.has_error_outside(&entity.span, std::iter::empty())
    }

    pub(crate) fn has_module_error(&self) -> bool {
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
    pub(crate) fn errors_kept_in(
        &self,
        other: &Parsed,
        other_line: &FastMap<usize, usize>,
    ) -> bool {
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
    pub(crate) fn has_wide_module_error(&self) -> bool {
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
    pub(crate) fn refusals(&self) -> Vec<Option<String>> {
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

    /// Leaves out the entities that `keep` doesn't mark.
    pub(crate) fn retain_entities(&mut self, keep: &[bool]) {
        self.entities = retain_entities(std::mem::take(&mut self.entities), keep);
        self.children = child_indices(&self.entities);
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
pub(crate) fn disjoint(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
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
