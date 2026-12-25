use std::ops::{ControlFlow, Range};

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::Hash;
use std::time::{Duration, Instant};

use similar::{Algorithm, DiffOp, capture_diff_slices};
use tree_sitter::{InputEdit, ParseOptions, ParseState, Parser, Point, Tree};

use crate::FastMap;
use crate::extract::LineIndex;
use crate::languages::LanguagePlugin;
use crate::languages::data_formats::{self, Spaces};
use crate::line_diff::line_diff;
use crate::model::TokenRange;
use crate::syntax::{Syntax, SyntaxNode as Node, is_comment};

/// What a leaf is compared by: tree-sitter's symbol, or a kind of our own
/// where the symbol alone does not say.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
#[cfg_attr(
    not(all(feature = "lang-html", feature = "lang-python")),
    allow(dead_code)
)]
pub enum LeafKind {
    Grammar(u16),
    /// The name of a field or attribute where its symbol is any identifier's.
    FieldName,
    /// The `<` of a tag that opens an HTML element: it opens a block without
    /// being a bracket.
    TagOpening,
    /// The `</` of a tag that closes one.
    TagClosing,
    /// The `<` of a tag with no counterpart (`<br>`).
    LoneTag,
    /// Of a text split into words.
    Word,
    Punctuation,
    Space,
    LineBreak,
    /// Whitespace that separates what is around it, however much of it there
    /// is (between two words of an HTML page).
    Separator,
}

#[derive(Debug, Clone)]
pub struct Leaf {
    pub kind: LeafKind,
    pub bytes: Range<usize>,
    pub start: Point,
    pub end: Point,
    /// First token of a node's `name` field.
    pub is_name: bool,
    /// Punctuation inside a string or prose, or spaces inside a string: when
    /// it alone separates two changes, it is part of the one change.
    pub weak: bool,
    /// How many blocks deep a statement's first token is, where indentation is
    /// syntax (0 for any other token). Indentation is not a token, so without this a statement
    /// dedented out of its `if` would read as formatting only.
    pub indent: usize,
    /// The order-insensitive list item this token belongs to.
    pub member: Option<Member>,
}

/// An item of a list whose order carries no meaning: JSX attributes, object
/// pattern properties, import specifiers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Member {
    /// The list's node.
    pub group: usize,
    pub index: usize,
}

#[derive(PartialEq, Eq, Hash, Clone, Copy, PartialOrd, Ord)]
struct Key<'a> {
    kind: LeafKind,
    text: &'a str,
    indent: usize,
}

/// Where `collect_leaves` is in a language whose indentation is syntax; all
/// zero elsewhere.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Nesting {
    blocks: usize,
    /// The node starts a statement of a block.
    leading: bool,
}

/// How much wall time one parse may take before it is given up. The largest
/// clean files measured (54k lines of TypeScript, 52k of Rust) parse in
/// under 100 ms, while error recovery on a grammar the file is not written
/// in (a 6k-line Flow file read as JavaScript) takes seconds. Tree-sitter's
/// operation count cannot stand in for time: that Flow file takes a sixth of
/// the operations of the TypeScript one.
pub(crate) const PARSE_BUDGET: Duration = Duration::from_millis(500);

#[cfg(test)]
thread_local! {
    static BUDGET: std::cell::Cell<Duration> = const { std::cell::Cell::new(PARSE_BUDGET) };
}

/// Runs `run` with parses on this thread given `budget` instead of
/// `PARSE_BUDGET`, so that a test can time one out whatever the machine.
#[cfg(test)]
pub(crate) fn with_parse_budget<T>(budget: Duration, run: impl FnOnce() -> T) -> T {
    let previous = BUDGET.replace(budget);
    let result = run();
    BUDGET.set(previous);
    result
}

/// `None` if tree-sitter produces no tree, as when the parse runs over
/// `PARSE_BUDGET`.
pub fn parse_tree<L: LanguagePlugin + ?Sized>(language: &L, source: &str) -> Option<Tree> {
    parse_within(language, source, None, Some(budget()))
}

fn budget() -> Duration {
    #[cfg(test)]
    return BUDGET.get();
    #[cfg(not(test))]
    PARSE_BUDGET
}

/// `parse_tree` with no budget, for what is cached or compared (the impact
/// graph, golden entities): a tree given up on a loaded machine would be
/// missing for good.
pub(crate) fn parse_tree_in_full<L: LanguagePlugin + ?Sized>(
    language: &L,
    source: &str,
) -> Option<Tree> {
    parse_within(language, source, None, None)
}

fn parse_within<L: LanguagePlugin + ?Sized>(
    language: &L,
    source: &str,
    old_tree: Option<&Tree>,
    budget: Option<Duration>,
) -> Option<Tree> {
    let mut parser = Parser::new();
    parser.set_language(language.grammar()).ok()?;
    let bytes = source.as_bytes();
    let mut read = |offset, _| bytes.get(offset..).unwrap_or_default();
    let Some(budget) = budget else {
        return parser.parse_with_options(&mut read, old_tree, None);
    };
    let start = Instant::now();
    let mut over_budget = |_: &ParseState| {
        if start.elapsed() > budget {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    parser.parse_with_options(
        &mut read,
        old_tree,
        Some(ParseOptions::new().progress_callback(&mut over_budget)),
    )
}

/// The tree of `source`, parsed incrementally from `old_tree` (the tree of
/// `old_source`): one edit per changed run of lines, so the lines between
/// changes keep their subtrees.
pub(crate) fn reparse_tree<L: LanguagePlugin + ?Sized>(
    language: &L,
    old_tree: &Tree,
    old_source: &str,
    source: &str,
) -> Option<Tree> {
    let (old, new) = (Lines::new(old_source), Lines::new(source));
    let mut tree = old_tree.clone();
    // Each edit is applied after the ones before it, so it is placed in the
    // new text's coordinates; a hunk starts at a line start, column 0.
    for hunk in line_diff(old_source, source).1.hunks() {
        let ((old_start, old_start_at), (old_end, old_end_at)) =
            (old.at(hunk.before.start), old.at(hunk.before.end));
        let ((start, start_at), (new_end, new_end_at)) =
            (new.at(hunk.after.start), new.at(hunk.after.end));
        tree.edit(&InputEdit {
            start_byte: start,
            old_end_byte: start + old_end - old_start,
            new_end_byte: new_end,
            start_position: start_at,
            old_end_position: Point::new(
                start_at.row + old_end_at.row - old_start_at.row,
                old_end_at.column,
            ),
            new_end_position: new_end_at,
        });
    }
    parse_within(language, source, Some(&tree), Some(budget()))
}

/// Where each line of a text starts, numbered as a line diff numbers them.
struct Lines {
    starts: Vec<usize>,
    end: (usize, Point),
}

impl Lines {
    fn new(text: &str) -> Self {
        let bytes = text.as_bytes();
        let mut starts: Vec<usize> = std::iter::once(0)
            .chain(memchr::memchr_iter(b'\n', bytes).map(|newline| newline + 1))
            .collect();
        let last = starts.last().copied().unwrap_or(0);
        let end = (text.len(), Point::new(starts.len() - 1, text.len() - last));
        starts.retain(|&start| start < text.len());
        Self { starts, end }
    }

    /// The byte and point where line `line` starts, or the end of the text.
    fn at(&self, line: u32) -> (usize, Point) {
        let line = line as usize;
        self.starts
            .get(line)
            .map_or(self.end, |&start| (start, Point::new(line, 0)))
    }
}

/// The leaves of a file, the byte ranges of its syntax errors (ERROR and
/// MISSING nodes), and the subtrees whose leaves wait until they are asked
/// for (`with_deferred`).
pub(crate) struct Tokens {
    pub(crate) leaves: Vec<Leaf>,
    pub(crate) errors: Vec<Range<usize>>,
    pub(crate) deferred: Vec<Deferred>,
}

/// A subtree that `code_leaves` did not collect, with what the walk knew where
/// it stopped, so that collecting it later gives the leaves the walk would
/// have. Apart from that, its leaves depend on the subtree alone: the token
/// rules of a language that defers look up from a token no further than the
/// declaration around it, and a deferred subtree is a whole declaration.
#[derive(Clone)]
pub(crate) struct Deferred {
    pub(crate) bytes: Range<usize>,
    /// Its root, as `SyntaxNode::id`.
    node: usize,
    /// How many of the collected leaves come before it.
    at: usize,
    context: Context,
    nesting: Nesting,
}

impl Deferred {
    /// Whether `self` of `syntax` and `other` of `other_syntax` collect leaves
    /// of the same kinds, text and indentation at the same offsets from their
    /// starts.
    pub(crate) fn same_tokens(&self, syntax: &Syntax, other: &Self, other_syntax: &Syntax) -> bool {
        let text = syntax.source().get(self.bytes.clone());
        self.nesting == other.nesting
            && text.is_some_and(|text| other_syntax.source().get(other.bytes.clone()) == Some(text))
            && syntax
                .node_by_id(self.node)
                .zip(other_syntax.node_by_id(other.node))
                .is_some_and(|(node, other)| node.same_shape(other))
    }
}

/// Leaf tokens of a code language in document order, and the byte ranges of
/// syntax errors (ERROR and MISSING nodes). The subtrees inside `deferrable`
/// (sorted, apart) that hold no error are deferred instead.
pub(crate) fn code_leaves<L: LanguagePlugin + ?Sized>(
    language: &L,
    syntax: &Syntax,
    deferrable: &[Range<usize>],
) -> Tokens {
    let mut collector = Collector::new(language, syntax.source(), deferrable);
    collector.has_errors = syntax.tree().root_node().has_error();
    collector.collect(syntax.root(), (false, None), Nesting::default());
    Tokens {
        leaves: collector.leaves,
        errors: collector.errors,
        deferred: collector.deferred,
    }
}

/// `leaves`, collected with `deferred` left out, with the leaves of the
/// `deferred` that `wanted` picks in their places, and the positions before
/// which the others lie.
pub(crate) fn with_deferred<L: LanguagePlugin + ?Sized>(
    language: &L,
    syntax: &Syntax,
    leaves: Vec<Leaf>,
    deferred: Vec<Deferred>,
    wanted: impl Fn(&Deferred) -> bool,
) -> (Vec<Leaf>, Vec<usize>) {
    let mut collector = Collector::new(language, syntax.source(), &[]);
    let mut gaps = Vec::new();
    let mut rest = leaves.into_iter();
    let mut taken = 0;
    for subtree in deferred {
        collector
            .leaves
            .extend(rest.by_ref().take(subtree.at.saturating_sub(taken)));
        taken = taken.max(subtree.at);
        if !wanted(&subtree) {
            gaps.push(collector.leaves.len());
        } else if let Some(node) = syntax.node_by_id(subtree.node) {
            collector.collect(node, subtree.context, subtree.nesting);
        }
    }
    collector.leaves.extend(rest);
    (collector.leaves, gaps)
}

/// `is_name` and the order-insensitive member that `node` sits in.
type Context = (bool, Option<Member>);

/// What `Collector::collect` does next.
enum Step<'s> {
    Collect(Node<'s>, Context, Nesting),
    /// The words of a stretch of string text.
    Words(Range<usize>, Option<Member>, Spaces),
    /// Text of a node that lies in none of its children.
    TextGap(Node<'s>, Range<usize>),
}

struct Collector<'a, L: ?Sized> {
    language: &'a L,
    source: &'a str,
    /// The arena has no rows and columns.
    lines: LineIndex,
    leaves: Vec<Leaf>,
    errors: Vec<Range<usize>>,
    deferrable: &'a [Range<usize>],
    deferred: Vec<Deferred>,
    /// Whether the tree has an error anywhere, so that a subtree needs looking at.
    has_errors: bool,
}

impl<'a, L: LanguagePlugin + ?Sized> Collector<'a, L> {
    fn new(language: &'a L, source: &'a str, deferrable: &'a [Range<usize>]) -> Self {
        Self {
            language,
            source,
            lines: LineIndex::new(source),
            leaves: Vec::new(),
            errors: Vec::new(),
            deferrable,
            deferred: Vec::new(),
            has_errors: false,
        }
    }

    /// Whether to leave `node`, which has children and is neither a comment
    /// nor text, for later: it lies inside a deferrable range, holds no
    /// syntax error (every one is found now), and surely yields a leaf, so
    /// that the leaves on either side of it are not adjacent.
    fn defers(&self, node: Node) -> bool {
        let bytes = node.byte_range();
        let containing = self
            .deferrable
            .partition_point(|deferrable| deferrable.end < bytes.end);
        self.deferrable
            .get(containing)
            .is_some_and(|deferrable| deferrable.start <= bytes.start)
            && !(self.has_errors && node.has_error())
            && self.yields_leaf(node)
    }

    /// Whether collecting `node` gives at least one leaf: its first
    /// descendant without children is a token, outside any text or comment.
    fn yields_leaf(&self, node: Node) -> bool {
        let mut node = node;
        loop {
            if is_comment(node.kind())
                || self.language.words(node).is_some()
                || self
                    .language
                    .info()
                    .string_text_kinds
                    .contains(&node.kind())
            {
                return false;
            }
            match node.children().next() {
                Some(child) => node = child,
                None => return !node.byte_range().is_empty(),
            }
        }
    }

    fn push_words(&mut self, range: Range<usize>, member: Option<Member>, spaces: Spaces) {
        let first = self.leaves.len();
        data_formats::push_words(
            &mut self.leaves,
            self.source,
            &self.lines,
            range,
            false,
            spaces,
        );
        for leaf in self.leaves.iter_mut().skip(first) {
            leaf.member = member;
        }
    }

    /// The leaves of the tree below `root`, in document order. A loop with a
    /// stack of its own, not recursion: a chain of operators nests deeper
    /// than a worker thread's stack has room for. `context` and `nesting` are
    /// where the walk is at `root`.
    fn collect(&mut self, root: Node, context: Context, nesting: Nesting) {
        let mut pending = vec![Step::Collect(root, context, nesting)];
        let mut steps = Vec::new();
        while let Some(step) = pending.pop() {
            match step {
                Step::Collect(node, context, nesting) => {
                    self.collect_node(node, context, nesting, &mut steps);
                }
                Step::Words(range, member, spaces) => self.push_words(range, member, spaces),
                Step::TextGap(node, range) => self.push_text_gap(node, range),
            }
            pending.extend(steps.drain(..).rev());
        }
    }

    /// Pushes the leaves of `node` itself, and to `steps` what comes after
    /// them, in order.
    fn collect_node<'s>(
        &mut self,
        node: Node<'s>,
        (is_name, member): Context,
        nesting: Nesting,
        steps: &mut Vec<Step<'s>>,
    ) {
        let language = self.language;
        if node.is_error() || node.is_missing() {
            self.errors.push(node.byte_range());
        }
        if let Some(range) = language.words(node) {
            self.push_words(range, member, Spaces::Layout);
            return;
        }
        if language.info().string_text_kinds.contains(&node.kind()) {
            let (spaces, mut start) = match language.verbatim_text_start(node) {
                Some(start) => (Spaces::All, start),
                None => (Spaces::InLine, node.start_byte()),
            };
            // An escape nested in the text (Python, Lua) is a token of its
            // own, not the start of the word after it.
            for child in node.children() {
                steps.push(Step::Words(start..child.start_byte(), member, spaces));
                steps.push(Step::Collect(child, (is_name, member), nesting));
                start = child.end_byte();
            }
            steps.push(Step::Words(start..node.end_byte(), member, spaces));
            return;
        }
        // tree-sitter-rust gives a comment's text no node of its own, only its
        // markers, so a comment is a node of its own, diffed by word.
        if !node.has_children() || is_comment(node.kind()) {
            // The root of an empty file has no tokens.
            if node.byte_range().is_empty() && !node.is_missing() {
                return;
            }
            let mut bytes = node.byte_range();
            // A line comment's node includes its newline, and a multi-line
            // string's content can end with one.
            let trimmed = node.text().trim_end_matches(['\n', '\r']);
            if !trimmed.is_empty() {
                bytes.end = bytes.start + trimmed.len();
            }
            if is_comment(node.kind()) {
                self.push_words(bytes, member, Spaces::Layout);
                return;
            }
            self.leaves.push(Leaf {
                kind: language.leaf_kind(node),
                start: self.lines.point(bytes.start),
                end: self.lines.point(bytes.end),
                bytes,
                is_name,
                weak: false,
                indent: if nesting.leading { nesting.blocks } else { 0 },
                member,
            });
            return;
        }
        if self.defers(node) {
            self.deferred.push(Deferred {
                bytes: node.byte_range(),
                node: node.id(),
                at: self.leaves.len(),
                context: (is_name, member),
                nesting,
            });
            return;
        }
        let in_block = language.info().indented_block == Some(node.kind());
        let blocks = nesting.blocks + usize::from(in_block);
        let name_id = node
            .child_by_field_name(language.name_field(node.kind()))
            .map(Node::id);
        let name_parts: Vec<_> = if is_name {
            language
                .info()
                .qualified_name_fields
                .iter()
                .filter_map(|field| node.child_by_field_name(field))
                .map(Node::id)
                .collect()
        } else {
            Vec::new()
        };
        let has_text_gaps = language.info().text_gap_kinds.contains(&node.kind());
        let mut covered = node.start_byte();
        let members = if member.is_none() {
            language.unordered_members(node)
        } else {
            Vec::new()
        };
        for (index, child) in node.children().enumerate() {
            if has_text_gaps && covered < child.start_byte() {
                steps.push(Step::TextGap(node, covered..child.start_byte()));
            }
            covered = child.end_byte();
            // In a qualified name only its last part names the entity.
            let is_name = (is_name
                && if name_parts.is_empty() {
                    index == 0
                } else {
                    name_parts.contains(&child.id())
                })
                || Some(child.id()) == name_id;
            let nesting = Nesting {
                blocks,
                leading: in_block || (nesting.leading && index == 0),
            };
            let member = member.or_else(|| {
                let index = members.iter().position(|&id| id == child.id())?;
                Some(Member {
                    group: node.id(),
                    index,
                })
            });
            steps.push(Step::Collect(child, (is_name, member), nesting));
        }
        if has_text_gaps && covered < node.end_byte() {
            steps.push(Step::TextGap(node, covered..node.end_byte()));
        }
    }

    fn push_text_gap(&mut self, node: Node, bytes: Range<usize>) {
        self.leaves.push(Leaf {
            kind: LeafKind::Grammar(node.kind_id()),
            start: self.lines.point(bytes.start),
            end: self.lines.point(bytes.end),
            bytes,
            is_name: false,
            weak: false,
            indent: 0,
            member: None,
        });
    }
}

/// Indices of the leaves lying entirely inside `span`.
pub fn leaf_range(leaves: &[Leaf], span: &Range<usize>) -> Range<usize> {
    let start = leaves.partition_point(|leaf| leaf.bytes.start < span.start);
    let end = leaves.partition_point(|leaf| leaf.bytes.end <= span.end);
    start..end.max(start)
}

#[derive(Default)]
pub struct SideTokens<'a> {
    pub source: &'a str,
    pub leaves: &'a [Leaf],
    /// A whole line inserted or deleted is changed as a line, not as the
    /// tokens that happen to differ from the line next to it.
    pub by_lines: bool,
    /// Prose and data: lines of a replaced region are paired by likeness.
    /// Code diffs the tokens of the region.
    pub pair_lines: bool,
}

impl SideTokens<'_> {
    fn key(&self, index: usize) -> Option<Key<'_>> {
        let leaf = self.leaves.get(index)?;
        Some(Key {
            kind: leaf.kind,
            text: match leaf.kind {
                LeafKind::Separator => " ",
                _ => self.source.get(leaf.bytes.clone())?,
            },
            indent: leaf.indent,
        })
    }

    /// Keys of `leaves` with their indices.
    fn keyed(&self, leaves: &[usize]) -> Vec<(usize, Key<'_>)> {
        leaves
            .iter()
            .filter_map(|&index| Some((index, self.key(index)?)))
            .collect()
    }

    /// The tokens of the declaration's name within `range`: in the first
    /// stretch of consecutive name leaves with a part that reads as `name`,
    /// the last such part (`format_price` in `M.format_price`, the field in
    /// `M.M`).
    pub fn name_leaves(&self, range: &Range<usize>, name: &str) -> Vec<usize> {
        let is_name = |index: usize| self.leaves.get(index).is_some_and(|leaf| leaf.is_name);
        let text = |first: usize, last: usize| {
            self.source
                .get(self.leaves.get(first)?.bytes.start..self.leaves.get(last)?.bytes.end)
        };
        let mut next = range.start;
        while next < range.end {
            if !is_name(next) {
                next += 1;
                continue;
            }
            let run: Vec<usize> = (next..range.end)
                .take_while(|&index| is_name(index))
                .collect();
            next += run.len();
            let found = (0..run.len()).rev().find_map(|offset| {
                let part = run.get(offset..)?;
                let first = *part.first()?;
                (0..part.len()).find_map(|length| {
                    let last = *part.get(length)?;
                    (text(first, last) == Some(name)).then(|| part.get(..=length))?
                })
            });
            if let Some(part) = found {
                return part.to_vec();
            }
        }
        Vec::new()
    }
}

/// Patience diff over the leaves `old_leaves` / `new_leaves` (global indices),
/// keyed by (kind, text). Returns the global indices that changed on each
/// side. A weak leaf (punctuation) that is all that is equal between two
/// changes counts as changed too, so `2.10.1` to `2.12.0` is one change.
///
/// With `by_lines` the lines are diffed first: an added list item or import
/// is an added line, not tokens spread over the lines around it. In prose and
/// data (`pair_lines`) only lines that are alike by token are paired within a
/// replaced region; in code the region is diffed by token, apart from the
/// lines one side adds beside the others, or line by line where that keeps
/// as much (`diff_code_region`).
pub fn diff_tokens(
    old: &SideTokens,
    old_leaves: &[usize],
    new: &SideTokens,
    new_leaves: &[usize],
) -> TokenDiff {
    let old_keyed = old.keyed(old_leaves);
    let new_keyed = new.keyed(new_leaves);
    let mut changed = diff_keyed(old, &old_keyed, new, &new_keyed);
    if old.by_lines && new.by_lines && !(changed.0.is_empty() && changed.1.is_empty()) {
        changed = diff_by_lines(old, &old_keyed, new, &new_keyed);
    }
    let globalize = |keyed: &Keyed, changed: Vec<usize>| -> BTreeSet<usize> {
        changed
            .into_iter()
            .filter_map(|position| keyed.get(position).map(|&(index, _)| index))
            .collect()
    };
    let mut diff = TokenDiff {
        old: globalize(&old_keyed, changed.0),
        new: globalize(&new_keyed, changed.1),
        reordered: false,
    };
    diff.reordered = diff.ignore_reordering(old, &old_keyed, new, &new_keyed);
    diff
}

/// The leaves that changed on each side.
#[derive(Debug, Default)]
pub struct TokenDiff {
    pub old: BTreeSet<usize>,
    pub new: BTreeSet<usize>,
    /// Items of an order-insensitive list changed places; that alone is not
    /// in `old` or `new`.
    pub reordered: bool,
}

/// The items of one order-insensitive list.
struct Group<'a> {
    members: Vec<(&'a str, Vec<usize>)>,
}

impl<'a> Group<'a> {
    /// Whether any item has a changed leaf, and the keys of the items, sorted.
    fn profile(&self, changed: &BTreeSet<usize>) -> (bool, Vec<&'a str>) {
        let touched = self
            .members
            .iter()
            .any(|(_, leaves)| leaves.iter().any(|leaf| changed.contains(leaf)));
        let mut keys: Vec<&str> = self.members.iter().map(|&(key, _)| key).collect();
        keys.sort_unstable();
        (touched, keys)
    }
}

impl TokenDiff {
    /// The order of the items of a list such as JSX attributes means
    /// nothing: items present on both sides are compared with each other
    /// wherever they sit, the rest are wholly added or removed. Returns
    /// whether any list was reordered.
    fn ignore_reordering(
        &mut self,
        old: &SideTokens,
        old_keyed: &Keyed,
        new: &SideTokens,
        new_keyed: &Keyed,
    ) -> bool {
        let old_groups = groups_of(old, old_keyed);
        let new_groups = groups_of(new, new_keyed);
        let old_profiles: Vec<_> = old_groups
            .iter()
            .map(|group| group.profile(&self.old))
            .collect();
        let new_profiles: Vec<_> = new_groups
            .iter()
            .map(|group| group.profile(&self.new))
            .collect();
        // Each list goes with the list of the other side it shares the most
        // keys with. An unchanged list takes part, so that a list that only
        // lost (or gained) items is not compared with another that changed.
        let mut candidates = Vec::new();
        for (old_at, (old_group, (old_touched, old_keys))) in
            old_groups.iter().zip(&old_profiles).enumerate()
        {
            for (new_at, (new_group, (new_touched, new_keys))) in
                new_groups.iter().zip(&new_profiles).enumerate()
            {
                if !old_touched && !new_touched {
                    continue;
                }
                let shared = old_keys
                    .iter()
                    .filter(|key| new_keys.binary_search(key).is_ok())
                    .count();
                if shared > 0 {
                    candidates.push((
                        shared,
                        (old_at, old_group),
                        (new_at, new_group),
                        *old_touched && *new_touched,
                    ));
                }
            }
        }
        // On a tie, two changed lists go together before a changed one goes
        // with an unchanged one.
        candidates.sort_by_key(|&(shared, .., both_touched)| Reverse((shared, both_touched)));
        let mut old_taken = vec![false; old_groups.len()];
        let mut new_taken = vec![false; new_groups.len()];
        let mut reordered = false;
        for (_, (old_at, old_group), (new_at, new_group), both_touched) in candidates {
            let (Some(old_slot), Some(new_slot)) =
                (old_taken.get_mut(old_at), new_taken.get_mut(new_at))
            else {
                continue;
            };
            if *old_slot || *new_slot {
                continue;
            }
            (*old_slot, *new_slot) = (true, true);
            if both_touched {
                reordered |= self.compare_members(old, old_group, new, new_group);
            }
        }
        reordered
    }

    fn compare_members(
        &mut self,
        old: &SideTokens,
        old_group: &Group,
        new: &SideTokens,
        new_group: &Group,
    ) -> bool {
        let mut matched_positions = Vec::new();
        let mut all_matched = old_group.members.len() == new_group.members.len();
        for (key, old_leaves) in &old_group.members {
            let Some((new_at, (_, new_leaves))) = new_group
                .members
                .iter()
                .enumerate()
                .find(|(_, (new_key, _))| new_key == key)
            else {
                all_matched = false;
                self.old.extend(old_leaves);
                continue;
            };
            matched_positions.push(new_at);
            for leaf in old_leaves {
                self.old.remove(leaf);
            }
            for leaf in new_leaves {
                self.new.remove(leaf);
            }
            let (old_keyed, new_keyed) = (old.keyed(old_leaves), new.keyed(new_leaves));
            let (old_changed, new_changed) = diff_keyed(old, &old_keyed, new, &new_keyed);
            self.old.extend(
                old_changed
                    .iter()
                    .filter_map(|&at| old_keyed.get(at).map(|&(leaf, _)| leaf)),
            );
            self.new.extend(
                new_changed
                    .iter()
                    .filter_map(|&at| new_keyed.get(at).map(|&(leaf, _)| leaf)),
            );
        }
        for (key, new_leaves) in &new_group.members {
            if !old_group.members.iter().any(|(old_key, _)| old_key == key) {
                all_matched = false;
                self.new.extend(new_leaves);
            }
        }
        if all_matched {
            for (side, group, changed) in [
                (old, old_group, &mut self.old),
                (new, new_group, &mut self.new),
            ] {
                let leaves: Vec<usize> = group
                    .members
                    .iter()
                    .flat_map(|(_, leaves)| leaves.iter().copied())
                    .collect();
                if let Some((&first, &last)) = leaves.iter().min().zip(leaves.iter().max()) {
                    let separators: Vec<usize> = (first..=last)
                        .filter(|leaf| !leaves.contains(leaf) && side.leaves.get(*leaf).is_some())
                        .collect();
                    for leaf in separators {
                        changed.remove(&leaf);
                    }
                }
            }
        }
        !matched_positions.is_sorted()
    }
}

/// The order-insensitive lists among the leaves `keyed`, skipping a list
/// whose items cannot be told apart by their first token.
fn groups_of<'a>(side: &SideTokens<'a>, keyed: &Keyed) -> Vec<Group<'a>> {
    let mut groups: Vec<(usize, BTreeMap<usize, Vec<usize>>)> = Vec::new();
    for &(leaf, _) in keyed {
        let Some(member) = side.leaves.get(leaf).and_then(|leaf| leaf.member) else {
            continue;
        };
        let at = if let Some(at) = groups.iter().position(|(group, _)| *group == member.group) {
            at
        } else {
            groups.push((member.group, BTreeMap::new()));
            groups.len() - 1
        };
        if let Some((_, members)) = groups.get_mut(at) {
            members.entry(member.index).or_default().push(leaf);
        }
    }
    groups
        .into_iter()
        .filter_map(|(_, members)| {
            let members: Vec<(&str, Vec<usize>)> = members
                .into_values()
                .filter_map(|leaves| {
                    let first = side.leaves.get(*leaves.first()?)?;
                    Some((side.source.get(first.bytes.clone())?, leaves))
                })
                .collect();
            let unique = members
                .iter()
                .enumerate()
                .all(|(at, (key, _))| members.iter().skip(at + 1).all(|(other, _)| other != key));
            (unique && members.len() > 1).then_some(Group { members })
        })
        .collect()
}

type Keyed<'k> = [(usize, Key<'k>)];

/// Brackets or blocks a token of the grammar opens (1) or closes (-1); a
/// bracket inside a string or prose is text.
fn depth(key: &Key) -> i32 {
    match (key.kind, key.text) {
        (LeafKind::Grammar(_), "{" | "(" | "[") | (LeafKind::TagOpening, _) => 1,
        (LeafKind::Grammar(_), "}" | ")" | "]") | (LeafKind::TagClosing, _) => -1,
        _ => 0,
    }
}

fn starts_tag(key: &Key) -> bool {
    matches!(
        key.kind,
        LeafKind::TagOpening | LeafKind::TagClosing | LeafKind::LoneTag
    )
}

/// One side of `align`: its elements, the column of an element that starts
/// its line, whether an element ends its line, the brackets an element opens
/// or closes, and whether it starts a tag.
struct Sliding<'s, T> {
    elements: &'s [T],
    column: &'s dyn Fn(usize) -> Option<usize>,
    ends_line: &'s dyn Fn(usize) -> bool,
    depth: &'s dyn Fn(usize) -> i32,
    starts_tag: &'s dyn Fn(usize) -> bool,
}

impl<T: PartialEq> Sliding<'_, T> {
    /// How far a run at `start..start + len` can move up, after `kept`
    /// equal elements: as long as the element before it equals its last.
    fn reach(&self, start: usize, len: usize, kept: usize) -> usize {
        (1..=kept.min(start))
            .take_while(|&shift| {
                self.elements.get(start - shift) == self.elements.get(start + len - shift)
            })
            .count()
    }

    /// Whether `run` starts a line and ends one.
    fn whole_lines(&self, run: Range<usize>) -> bool {
        (self.column)(run.start).is_some()
            && run
                .end
                .checked_sub(1)
                .is_some_and(|last| (self.ends_line)(last))
    }

    /// A run that opens every bracket before it closes it.
    fn balanced(&self, run: Range<usize>) -> bool {
        let mut open = 0;
        for at in run {
            open += (self.depth)(at);
            if open < 0 {
                return false;
            }
        }
        open == 0
    }
}

/// Which of equal neighbours an insertion or deletion takes is a guess of
/// the diff. Take the place where the run is a block of its own (balanced
/// brackets), so `if (b) {}` added before `if (b) { … }` is the new one, and
/// of those one where it starts a line, so a removed line before one that
/// starts the same way (`Tag::Equal …,` above `Tag::Delete …`) is removed
/// whole rather than with the start of the next; else the one that leaves
/// the kept pair at the same column, so a block wrapped around code takes
/// its own `}`, not its parent's. A run that is whole lines is not moved
/// to balance it inside lines (`} else {` to `{ } else`), which would take
/// a `{` from the line before. A run never ends in the start of a tag. A
/// column is only given for a token that starts its line.
fn align<T: Hash + Eq + Ord>(old: &Sliding<T>, new: &Sliding<T>) -> Vec<DiffOp> {
    let operations = patience(old.elements, new.elements);
    let mut slid: Vec<DiffOp> = Vec::with_capacity(operations.len());
    for operation in operations {
        let kept = match slid.last() {
            Some(&DiffOp::Equal {
                old_index,
                new_index,
                len,
            }) => Some((old_index, new_index, len)),
            _ => None,
        };
        // The side the run is on, its start and length, and the other side's
        // index where it sits.
        let run = match operation {
            DiffOp::Insert {
                new_index, new_len, ..
            } => Some((new, old, new_index, new_len, true)),
            DiffOp::Delete {
                old_index, old_len, ..
            } => Some((old, new, old_index, old_len, false)),
            _ => None,
        };
        let shift = kept.zip(run).map_or(0, |((kept_old, kept_new, len), run)| {
            let (side, other, start, run_len, inserted) = run;
            let (kept_here, kept_there) = if inserted {
                (kept_new + len - 1, kept_old + len - 1)
            } else {
                (kept_old + len - 1, kept_new + len - 1)
            };
            let reach = side.reach(start, run_len, len);
            if reach == 0 {
                return 0;
            }
            // `code></` of `</code></a>`: the end of one tag and the start of
            // the next.
            if (side.starts_tag)(start + run_len - 1) {
                return (1..=reach)
                    .find(|&shift| side.balanced(start - shift..start + run_len - shift))
                    .unwrap_or(1);
            }
            let starts_line = |shift: usize| (side.column)(start - shift).is_some();
            if side.balanced(start..start + run_len) {
                return if starts_line(0) {
                    0
                } else {
                    (1..=reach)
                        .find(|&shift| {
                            starts_line(shift)
                                && side.balanced(start - shift..start + run_len - shift)
                        })
                        .unwrap_or(0)
                };
            }
            let whole = |shift| side.whole_lines(start - shift..start + run_len - shift);
            let keeps_lines = |shift| !whole(0) || whole(shift);
            if let Some(shift) = (1..=reach).find(|&shift| {
                side.balanced(start - shift..start + run_len - shift) && keeps_lines(shift)
            }) {
                return shift;
            }
            let last = start + run_len - 1;
            let column_fits = (other.column)(kept_there)
                .is_some_and(|column| (side.column)(last) == Some(column))
                && (side.column)(kept_here) != (side.column)(last);
            usize::from(column_fits)
        });
        if shift == 0 {
            match (slid.last_mut(), operation) {
                (
                    Some(DiffOp::Equal {
                        old_index: last_old,
                        new_index: last_new,
                        len,
                    }),
                    DiffOp::Equal {
                        old_index,
                        new_index,
                        len: next,
                    },
                ) if *last_old + *len == old_index && *last_new + *len == new_index => {
                    *len += next;
                }
                _ => slid.push(operation),
            }
            continue;
        }
        if let Some(DiffOp::Equal { len, .. }) = slid.last_mut() {
            *len -= shift;
            if *len == 0 {
                slid.pop();
            }
        }
        let (changed, equal) = match operation {
            DiffOp::Insert {
                old_index,
                new_index,
                new_len,
            } => (
                DiffOp::Insert {
                    old_index: old_index - shift,
                    new_index: new_index - shift,
                    new_len,
                },
                (old_index - shift, new_index + new_len - shift),
            ),
            DiffOp::Delete {
                old_index,
                old_len,
                new_index,
            } => (
                DiffOp::Delete {
                    old_index: old_index - shift,
                    old_len,
                    new_index: new_index - shift,
                },
                (old_index + old_len - shift, new_index - shift),
            ),
            other => (other, (0, 0)),
        };
        slid.push(changed);
        slid.push(DiffOp::Equal {
            old_index: equal.0,
            new_index: equal.1,
            len: shift,
        });
    }
    slid
}

/// Patience diff of `old` and `new`. Two runs that swap places can be told
/// as either one moving past the other. Patience keeps a unique element in
/// place, even when that marks the longer run (`record(a);` moving into the
/// next `if` shows as `}` and `if (b) {` moving up); mark the shorter one.
pub(crate) fn patience<T: Hash + Eq + Ord>(old: &[T], new: &[T]) -> Vec<DiffOp> {
    let mut operations = capture_diff_slices(Algorithm::Patience, old, new);
    for at in 1..operations.len().saturating_sub(1) {
        let (
            Some(&before),
            Some(&DiffOp::Equal {
                old_index,
                new_index,
                len: kept,
            }),
            Some(&after),
        ) = (
            operations.get(at - 1),
            operations.get(at),
            operations.get(at + 1),
        )
        else {
            continue;
        };
        // Whether the old side has the moved run first: old `moved, kept`,
        // new `kept, moved`.
        let (deleted, inserted, moved, deleted_first) = match (before, after) {
            (
                DiffOp::Delete {
                    old_index: deleted,
                    old_len,
                    ..
                },
                DiffOp::Insert {
                    new_index: inserted,
                    new_len,
                    ..
                },
            ) if old_len == new_len => (deleted, inserted, old_len, true),
            (
                DiffOp::Insert {
                    new_index: inserted,
                    new_len,
                    ..
                },
                DiffOp::Delete {
                    old_index: deleted,
                    old_len,
                    ..
                },
            ) if old_len == new_len => (deleted, inserted, old_len, false),
            _ => continue,
        };
        if kept >= moved || old.get(deleted..deleted + moved) != new.get(inserted..inserted + moved)
        {
            continue;
        }
        let (insert_at, delete_at) = if deleted_first {
            (deleted, inserted + moved)
        } else {
            (deleted + moved, inserted)
        };
        let insert = DiffOp::Insert {
            old_index: insert_at,
            new_index,
            new_len: kept,
        };
        let equal = DiffOp::Equal {
            old_index: deleted,
            new_index: inserted,
            len: moved,
        };
        let delete = DiffOp::Delete {
            old_index,
            old_len: kept,
            new_index: delete_at,
        };
        let swapped = if deleted_first {
            [insert, equal, delete]
        } else {
            [delete, equal, insert]
        };
        if let Some(window) = operations.get_mut(at - 1..=at + 1) {
            window.copy_from_slice(&swapped);
        }
    }
    operations
}

/// Positions in `old` and `new` that changed, by patience diff over all tokens.
fn diff_keyed(
    old_side: &SideTokens,
    old: &Keyed,
    new_side: &SideTokens,
    new: &Keyed,
) -> (Vec<usize>, Vec<usize>) {
    let old_keys: Vec<Key> = old.iter().map(|&(_, key)| key).collect();
    let new_keys: Vec<Key> = new.iter().map(|&(_, key)| key).collect();
    let mut old_changed = Vec::new();
    let mut new_changed = Vec::new();
    let column = |keyed: &Keyed, side: &SideTokens, at: usize| {
        let &(leaf, _) = keyed.get(at)?;
        let leaf = side.leaves.get(leaf)?;
        let indent = side
            .source
            .get(leaf.bytes.start - leaf.start.column..leaf.bytes.start)?;
        indent.trim().is_empty().then_some(leaf.start.column)
    };
    let ends_line = |keyed: &Keyed, side: &SideTokens, at: usize| {
        keyed
            .get(at)
            .and_then(|&(leaf, _)| side.leaves.get(leaf))
            .and_then(|leaf| side.source.get(leaf.bytes.end..))
            .is_some_and(|rest| {
                rest.split('\n')
                    .next()
                    .is_some_and(|line| line.trim().is_empty())
            })
    };
    let operations = align(
        &Sliding {
            elements: &old_keys,
            column: &|at| column(old, old_side, at),
            ends_line: &|at| ends_line(old, old_side, at),
            depth: &|at| old_keys.get(at).map_or(0, depth),
            starts_tag: &|at| old_keys.get(at).is_some_and(starts_tag),
        },
        &Sliding {
            elements: &new_keys,
            column: &|at| column(new, new_side, at),
            ends_line: &|at| ends_line(new, new_side, at),
            depth: &|at| new_keys.get(at).map_or(0, depth),
            starts_tag: &|at| new_keys.get(at).is_some_and(starts_tag),
        },
    );
    for (position, operation) in operations.iter().enumerate() {
        if let DiffOp::Equal {
            old_index,
            new_index,
            len: 1,
        } = *operation
        {
            let between_changes = position > 0 && position + 1 < operations.len();
            let weak = old
                .get(old_index)
                .and_then(|&(index, _)| old_side.leaves.get(index))
                .is_some_and(|leaf| leaf.weak);
            if between_changes && weak {
                old_changed.push(old_index);
                new_changed.push(new_index);
            }
            continue;
        }
        if matches!(operation, DiffOp::Equal { .. }) {
            continue;
        }
        old_changed.extend(operation.old_range());
        new_changed.extend(operation.new_range());
    }
    (old_changed, new_changed)
}

/// The positions of `keyed` grouped by the line each token starts on.
fn lines_of(side: &SideTokens, keyed: &Keyed) -> Vec<Range<usize>> {
    let mut lines: Vec<Range<usize>> = Vec::new();
    let mut row = None;
    for (position, &(leaf, _)) in keyed.iter().enumerate() {
        let leaf_row = side.leaves.get(leaf).map(|leaf| leaf.start.row);
        match lines.last_mut() {
            Some(last) if leaf_row == row => last.end = position + 1,
            _ => lines.push(position..position + 1),
        }
        row = leaf_row;
    }
    lines
}

/// Share of tokens two lines have in common, from 0 to 1.
fn likeness(old: &[Key], new: &[Key]) -> f64 {
    (2 * shared_count(old, new)) as f64 / (old.len() + new.len()).max(1) as f64
}

/// How many tokens two lines have in common, each counted as often as both
/// have it.
fn shared_count(old: &[Key], new: &[Key]) -> usize {
    let mut counts: FastMap<Key, usize> = FastMap::default();
    for &key in old {
        *counts.entry(key).or_default() += 1;
    }
    let mut shared = 0;
    for key in new {
        if let Some(count) = counts.get_mut(key).filter(|count| **count > 0) {
            *count -= 1;
            shared += 1;
        }
    }
    shared
}

const LIKE_LINES: f64 = 0.5;
const MAX_LINE_PAIRS: usize = 250_000;

/// Which old lines of a replaced region correspond to which new ones, in
/// order, maximising how alike they are.
fn like_lines(old: &[Vec<Key>], new: &[Vec<Key>]) -> Vec<(usize, usize)> {
    let score = |row: usize, column: usize| {
        let like = likeness(old.get(row)?, new.get(column)?);
        (like >= LIKE_LINES).then_some(like)
    };
    like_pairs(old.len(), new.len(), score)
}

/// Which of `rows` old things correspond to which of `columns` new ones, in
/// order, maximising the sum of the scores of the pairs.
pub(crate) fn like_pairs(
    rows: usize,
    columns: usize,
    score: impl Fn(usize, usize) -> Option<f64>,
) -> Vec<(usize, usize)> {
    // A rewrite of a huge region is not worth pairing.
    if rows * columns > MAX_LINE_PAIRS {
        return Vec::new();
    }
    let mut best = vec![vec![0.0_f64; columns + 1]; rows + 1];
    for row in 1..=rows {
        for column in 1..=columns {
            let skipped = best[row - 1][column].max(best[row][column - 1]);
            let matched = score(row - 1, column - 1).map(|like| best[row - 1][column - 1] + like);
            best[row][column] = matched.map_or(skipped, |matched| matched.max(skipped));
        }
    }
    let (mut row, mut column) = (rows, columns);
    let mut pairs = Vec::new();
    while row > 0 && column > 0 {
        let here = best[row][column];
        let matched = score(row - 1, column - 1);
        if matched.is_some_and(|like| (best[row - 1][column - 1] + like - here).abs() < 1e-9) {
            pairs.push((row - 1, column - 1));
            row -= 1;
            column -= 1;
        } else if best[row - 1][column] >= best[row][column - 1] {
            row -= 1;
        } else {
            column -= 1;
        }
    }
    pairs.reverse();
    pairs
}

fn line_keys<'k>(keyed: &Keyed<'k>, lines: &[Range<usize>]) -> Vec<Vec<Key<'k>>> {
    lines
        .iter()
        .map(|line| {
            keyed
                .get(line.clone())
                .unwrap_or_default()
                .iter()
                .map(|&(_, key)| key)
                .collect()
        })
        .collect()
}

fn positions_of(lines: &[Range<usize>]) -> impl Iterator<Item = usize> + '_ {
    lines.iter().flat_map(Clone::clone)
}

/// The positions of the lines `range` of `lines`, changed as whole lines.
fn whole(lines: &[Range<usize>], range: Range<usize>) -> impl Iterator<Item = usize> + '_ {
    positions_of(lines.get(range).unwrap_or_default())
}

/// Changed positions of the tokens on `old_lines` against those on
/// `new_lines`.
fn diff_lines<'k>(
    old_side: &SideTokens,
    old: &Keyed<'k>,
    old_lines: &[Range<usize>],
    new_side: &SideTokens,
    new: &Keyed<'k>,
    new_lines: &[Range<usize>],
) -> (Vec<usize>, Vec<usize>) {
    let tokens =
        |keyed: &Keyed<'k>, lines: &[Range<usize>]| -> (Vec<usize>, Vec<(usize, Key<'k>)>) {
            positions_of(lines)
                .filter_map(|position| Some((position, *keyed.get(position)?)))
                .unzip()
        };
    let ((old_positions, old_tokens), (new_positions, new_tokens)) =
        (tokens(old, old_lines), tokens(new, new_lines));
    let (old_changed, new_changed) = diff_keyed(old_side, &old_tokens, new_side, &new_tokens);
    let global = |changed: Vec<usize>, positions: &[usize]| -> Vec<usize> {
        changed
            .into_iter()
            .filter_map(|at| positions.get(at).copied())
            .collect()
    };
    (
        global(old_changed, &old_positions),
        global(new_changed, &new_positions),
    )
}

/// Changed positions of a replaced region of code. Diffed across its lines,
/// two edited lines that swapped places can tie with a reading that spreads
/// one line's kept tokens over both lines of the other side (`x(1);` kept as
/// `x(1` and a `);` of the line after). When both keep as many identifiers
/// and literals and as many tokens, lines are diffed one with another.
/// Otherwise the diff across lines stands: a reflow keeps more there, and
/// pairing lines in order keeps more only by matching a block that moved
/// rather than the line it moved past.
fn diff_code_region<'k>(
    old_side: &SideTokens,
    old: &Keyed<'k>,
    old_lines: &[Range<usize>],
    new_side: &SideTokens,
    new: &Keyed<'k>,
    new_lines: &[Range<usize>],
) -> (Vec<usize>, Vec<usize>) {
    let across = diff_across_lines(old_side, old, old_lines, new_side, new, new_lines);
    // One line on each side is diffed the same either way.
    if old_lines.len() == 1 && new_lines.len() == 1 {
        return across;
    }
    let by_line = diff_alike_lines(old_side, old, old_lines, new_side, new, new_lines);
    // Both cover the same tokens, so as many changed means as many kept.
    let changed = |(old_changed, new_changed): &(Vec<usize>, Vec<usize>)| {
        let words = |keyed: &Keyed, changed: &[usize]| {
            changed
                .iter()
                .filter(|&&position| {
                    keyed
                        .get(position)
                        .is_some_and(|(_, key)| is_word(key.text))
                })
                .count()
        };
        (
            words(old, old_changed) + words(new, new_changed),
            old_changed.len() + new_changed.len(),
        )
    };
    if changed(&by_line) == changed(&across) {
        by_line
    } else {
        across
    }
}

pub(crate) fn is_identifier(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}

/// Every whole-word occurrence of `name` in `source`.
pub(crate) fn occurrences(source: &[u8], name: &str) -> Vec<usize> {
    let needle = name.as_bytes();
    if needle.is_empty() {
        return Vec::new();
    }
    memchr::memmem::find_iter(source, needle)
        .filter(|&at| {
            let before = at.checked_sub(1).and_then(|index| source.get(index));
            let after = source.get(at + needle.len());
            before.is_none_or(|&byte| !is_identifier(byte))
                && after.is_none_or(|&byte| !is_identifier(byte))
        })
        .collect()
}

/// Whether `text` holds an identifier or literal, not punctuation alone.
pub(crate) fn is_word(text: &str) -> bool {
    text.starts_with(['"', '\'', '`'])
        || text
            .chars()
            .any(|character| character.is_alphanumeric() || matches!(character, '_' | '$'))
}

/// Changed positions of a replaced region of code, its lines paired in order
/// by the identifiers and literals they share and diffed pair by pair; the
/// rest are changed whole.
fn diff_alike_lines<'k>(
    old_side: &SideTokens,
    old: &Keyed<'k>,
    old_lines: &[Range<usize>],
    new_side: &SideTokens,
    new: &Keyed<'k>,
    new_lines: &[Range<usize>],
) -> (Vec<usize>, Vec<usize>) {
    let words = |keyed: &Keyed<'k>, lines: &[Range<usize>]| -> Vec<Vec<Key<'k>>> {
        line_keys(keyed, lines)
            .into_iter()
            .map(|keys| keys.into_iter().filter(|key| is_word(key.text)).collect())
            .collect()
    };
    let (old_words, new_words) = (words(old, old_lines), words(new, new_lines));
    let shared = |row: usize, column: usize| {
        let shared = shared_count(old_words.get(row)?, new_words.get(column)?);
        (shared > 0).then_some(shared as f64)
    };
    let pairs = like_pairs(old_lines.len(), new_lines.len(), shared);
    diff_paired_lines(old_side, old, old_lines, new_side, new, new_lines, &pairs)
}

/// Changed positions of a replaced region whose lines `pairs` matches, in
/// order: each pair is diffed by itself, the other lines are changed whole.
fn diff_paired_lines(
    old_side: &SideTokens,
    old: &Keyed,
    old_lines: &[Range<usize>],
    new_side: &SideTokens,
    new: &Keyed,
    new_lines: &[Range<usize>],
    pairs: &[(usize, usize)],
) -> (Vec<usize>, Vec<usize>) {
    let (mut old_changed, mut new_changed) = (Vec::new(), Vec::new());
    let mut next = (0, 0);
    for &(old_at, new_at) in pairs {
        old_changed.extend(whole(old_lines, next.0..old_at));
        new_changed.extend(whole(new_lines, next.1..new_at));
        next = (old_at + 1, new_at + 1);
        let (Some(old_line), Some(new_line)) = (
            old_lines.get(old_at..=old_at),
            new_lines.get(new_at..=new_at),
        ) else {
            continue;
        };
        let (within_old, within_new) = diff_lines(old_side, old, old_line, new_side, new, new_line);
        old_changed.extend(within_old);
        new_changed.extend(within_new);
    }
    old_changed.extend(whole(old_lines, next.0..old_lines.len()));
    new_changed.extend(whole(new_lines, next.1..new_lines.len()));
    (old_changed, new_changed)
}

/// Changed positions of a replaced region of code, diffed by token across
/// its lines, so reflowed code keeps its tokens. Lines that were added or
/// removed beside the others are changed whole, and the rest is diffed again
/// without them so that they lend the others none of their tokens. That can
/// leave another line with the tokens they had, so it repeats.
fn diff_across_lines<'k>(
    old_side: &SideTokens,
    old: &Keyed<'k>,
    old_lines: &[Range<usize>],
    new_side: &SideTokens,
    new: &Keyed<'k>,
    new_lines: &[Range<usize>],
) -> (Vec<usize>, Vec<usize>) {
    let (mut old_rest, mut new_rest) = (old_lines.to_vec(), new_lines.to_vec());
    let (mut old_whole, mut new_whole) = (Vec::new(), Vec::new());
    let mut old_surplus = old_lines.len().saturating_sub(new_lines.len());
    let mut new_surplus = new_lines.len().saturating_sub(old_lines.len());
    loop {
        let (mut old_changed, mut new_changed) =
            diff_lines(old_side, old, &old_rest, new_side, new, &new_rest);
        let old_kept = KeptLines::new(&old_rest, &old_changed);
        let new_kept = KeptLines::new(&new_rest, &new_changed);
        let mut old_added = old_kept.sparsest(std::mem::take(&mut old_surplus));
        let mut new_added = new_kept.sparsest(std::mem::take(&mut new_surplus));
        // A line of the surplus is no better match for the tokens of another.
        if old_added.is_empty() && new_added.is_empty() {
            old_added = old_kept.strays(&new_kept);
            new_added = new_kept.strays(&old_kept);
        }
        if old_added.is_empty() && new_added.is_empty() {
            old_changed.extend(old_whole);
            new_changed.extend(new_whole);
            return (old_changed, new_changed);
        }
        old_whole.extend(take_lines(&mut old_rest, &old_added));
        new_whole.extend(take_lines(&mut new_rest, &new_added));
    }
}

/// Takes the lines at `taken` out of `lines`, and gives their positions.
fn take_lines(lines: &mut Vec<Range<usize>>, taken: &BTreeSet<usize>) -> Vec<usize> {
    let (gone, rest): (Vec<_>, Vec<_>) = std::mem::take(lines)
        .into_iter()
        .enumerate()
        .partition(|(at, _)| taken.contains(at));
    lines.extend(rest.into_iter().map(|(_, line)| line));
    gone.into_iter().flat_map(|(_, line)| line).collect()
}

/// The lines of one side of a diffed region, and the tokens they kept.
struct KeptLines<'l> {
    lines: &'l [Range<usize>],
    /// The line of each kept token. Kept tokens pair up in order, so the same
    /// place on the other side holds the line of its counterpart.
    line_of_kept: Vec<usize>,
}

impl<'l> KeptLines<'l> {
    fn new(lines: &'l [Range<usize>], changed: &[usize]) -> Self {
        let changed: BTreeSet<usize> = changed.iter().copied().collect();
        let line_of_kept = lines
            .iter()
            .enumerate()
            .flat_map(|(at, line)| line.clone().map(move |position| (at, position)))
            .filter(|(_, position)| !changed.contains(position))
            .map(|(at, _)| at)
            .collect();
        Self {
            lines,
            line_of_kept,
        }
    }

    /// The lines that keep under half of their tokens, each with how many it
    /// keeps and has.
    fn sparse(&self) -> Vec<(usize, usize, usize)> {
        let mut kept = vec![0; self.lines.len()];
        for &at in &self.line_of_kept {
            if let Some(count) = kept.get_mut(at) {
                *count += 1;
            }
        }
        self.lines
            .iter()
            .zip(kept)
            .enumerate()
            .filter(|(_, (line, kept))| kept * 2 < line.len())
            .map(|(at, (line, kept))| (at, kept, line.len()))
            .collect()
    }

    /// The `count` lines that keep the smallest share of their tokens, of
    /// those that keep under half.
    fn sparsest(&self, count: usize) -> BTreeSet<usize> {
        let mut sparse = self.sparse();
        sparse.sort_by(|left, right| (left.1 * right.2).cmp(&(right.1 * left.2)));
        sparse.into_iter().take(count).map(|(at, ..)| at).collect()
    }

    /// The lines that keep under half of their tokens, some of them from a
    /// line of `other` that shares more with another line. An edited line also
    /// keeps few tokens, but its counterpart has no better match.
    fn strays(&self, other: &Self) -> BTreeSet<usize> {
        let mut shared: BTreeMap<(usize, usize), usize> = BTreeMap::new();
        for (&theirs, &ours) in other.line_of_kept.iter().zip(&self.line_of_kept) {
            *shared.entry((theirs, ours)).or_default() += 1;
        }
        let mut most: BTreeMap<usize, usize> = BTreeMap::new();
        for (&(theirs, _), &count) in &shared {
            let most = most.entry(theirs).or_default();
            *most = count.max(*most);
        }
        let sparse: BTreeSet<usize> = self.sparse().into_iter().map(|(at, ..)| at).collect();
        shared
            .iter()
            .filter(|&((theirs, ours), count)| {
                sparse.contains(ours) && most.get(theirs).is_some_and(|most| count < most)
            })
            .map(|(&(_, ours), _)| ours)
            .collect()
    }
}

fn diff_by_lines(
    old_side: &SideTokens,
    old: &Keyed,
    new_side: &SideTokens,
    new: &Keyed,
) -> (Vec<usize>, Vec<usize>) {
    let (old_lines, new_lines) = (lines_of(old_side, old), lines_of(new_side, new));
    let (old_keys, new_keys) = (line_keys(old, &old_lines), line_keys(new, &new_lines));
    let (mut old_changed, mut new_changed) = (Vec::new(), Vec::new());
    let column = |lines: &[Range<usize>], keyed: &Keyed, side: &SideTokens, at: usize| {
        let &(leaf, _) = keyed.get(lines.get(at)?.start)?;
        side.leaves.get(leaf).map(|leaf| leaf.start.column)
    };
    let line_depth =
        |keys: &[Vec<Key>], at: usize| keys.get(at).map_or(0, |line| line.iter().map(depth).sum());
    let operations = align(
        &Sliding {
            elements: &old_keys,
            column: &|at| column(&old_lines, old, old_side, at),
            ends_line: &|_| true,
            depth: &|at| line_depth(&old_keys, at),
            starts_tag: &|_| false,
        },
        &Sliding {
            elements: &new_keys,
            column: &|at| column(&new_lines, new, new_side, at),
            ends_line: &|_| true,
            depth: &|at| line_depth(&new_keys, at),
            starts_tag: &|_| false,
        },
    );
    for operation in operations {
        match operation {
            DiffOp::Equal { .. } => {}
            DiffOp::Delete { .. } => old_changed.extend(whole(&old_lines, operation.old_range())),
            DiffOp::Insert { .. } => new_changed.extend(whole(&new_lines, operation.new_range())),
            DiffOp::Replace { .. } => {
                let (old_range, new_range) = (operation.old_range(), operation.new_range());
                let (Some(old_region), Some(new_region)) = (
                    old_lines.get(old_range.clone()),
                    new_lines.get(new_range.clone()),
                ) else {
                    continue;
                };
                let (within_old, within_new) = if old_side.pair_lines {
                    let pairs = like_lines(
                        old_keys.get(old_range).unwrap_or_default(),
                        new_keys.get(new_range).unwrap_or_default(),
                    );
                    diff_paired_lines(old_side, old, old_region, new_side, new, new_region, &pairs)
                } else {
                    diff_code_region(old_side, old, old_region, new_side, new, new_region)
                };
                old_changed.extend(within_old);
                new_changed.extend(within_new);
            }
        }
    }
    (old_changed, new_changed)
}

/// Merges runs of consecutive leaf indices (the whitespace between adjacent
/// tokens is included) into single ranges.
pub fn merge_ranges(leaves: &[Leaf], changed: &[usize]) -> Vec<TokenRange> {
    let mut ranges: Vec<TokenRange> = Vec::new();
    let mut previous = None;
    for &index in changed {
        let Some(leaf) = leaves.get(index) else {
            continue;
        };
        match ranges.last_mut() {
            Some(range) if previous.is_some_and(|last| last + 1 == index) => {
                range.end_byte = leaf.bytes.end;
                range.end_line = leaf.end.row + 1;
                range.end_column = leaf.end.column;
            }
            _ => ranges.push(TokenRange {
                start_byte: leaf.bytes.start,
                end_byte: leaf.bytes.end,
                start_line: leaf.start.row + 1,
                start_column: leaf.start.column,
                end_line: leaf.end.row + 1,
                end_column: leaf.end.column,
            }),
        }
        previous = Some(index);
    }
    ranges
}

#[cfg(test)]
mod patience_tests {
    use proptest::prelude::*;

    use super::*;

    fn changed(operations: &[DiffOp]) -> (Vec<usize>, Vec<usize>) {
        let changes = operations
            .iter()
            .filter(|operation| !matches!(operation, DiffOp::Equal { .. }));
        (
            changes.clone().flat_map(DiffOp::old_range).collect(),
            changes.flat_map(DiffOp::new_range).collect(),
        )
    }

    /// Unrelated sides, or one with two neighbouring runs of the other
    /// swapped; patience only keeps the longer run in place when one of the
    /// runs holds an element unique to both sides.
    fn pairs() -> impl Strategy<Value = (Vec<u8>, Vec<u8>)> {
        let unrelated = (
            prop::collection::vec(0..5_u8, 0..24),
            prop::collection::vec(0..5_u8, 0..24),
        );
        let swapped = (
            prop::collection::vec(0..12_u8, 2..24),
            prop::collection::vec(any::<prop::sample::Index>(), 3),
        )
            .prop_map(|(old, picks)| {
                let mut bounds: Vec<usize> =
                    picks.iter().map(|pick| pick.index(old.len() + 1)).collect();
                bounds.sort_unstable();
                let [first, middle, last] = bounds[..] else {
                    return (old.clone(), old);
                };
                let new = [
                    &old[..first],
                    &old[middle..last],
                    &old[first..middle],
                    &old[last..],
                ]
                .concat();
                (old, new)
            });
        prop_oneof![unrelated, swapped]
    }

    proptest! {
        #[test]
        fn patience_aligns_both_sides_in_order((old, new) in pairs()) {
            let operations = patience(&old, &new);
            // `similar` gives no position on the side an insertion or
            // deletion leaves empty, so only the other side is followed.
            let (mut old_at, mut new_at) = (0, 0);
            for operation in &operations {
                let (old_range, new_range) = (operation.old_range(), operation.new_range());
                if !old_range.is_empty() {
                    prop_assert_eq!(old_range.start, old_at);
                    old_at = old_range.end;
                }
                if !new_range.is_empty() {
                    prop_assert_eq!(new_range.start, new_at);
                    new_at = new_range.end;
                }
                if let DiffOp::Equal { .. } = operation {
                    prop_assert_eq!(old.get(old_range), new.get(new_range));
                }
            }
            prop_assert_eq!((old_at, new_at), (old.len(), new.len()));
            for window in operations.windows(3) {
                let [before, DiffOp::Equal { len: kept, .. }, after] = *window else {
                    continue;
                };
                let moved = match (before, after) {
                    (DiffOp::Delete { .. }, DiffOp::Insert { .. }) => {
                        (before.old_range(), after.new_range())
                    }
                    (DiffOp::Insert { .. }, DiffOp::Delete { .. }) => {
                        (after.old_range(), before.new_range())
                    }
                    _ => continue,
                };
                prop_assert!(
                    kept >= moved.0.len() || old.get(moved.0) != new.get(moved.1),
                    "a longer run is marked: {:?}",
                    operations
                );
            }
        }
    }

    #[test]
    fn a_short_run_moved_past_a_long_one_is_the_one_marked() {
        let (old, new) = ([0, 9, 1, 2, 3], [0, 1, 2, 9, 3]);
        assert_eq!(changed(&patience(&old, &new)), (vec![1], vec![3]));
        assert_eq!(changed(&patience(&new, &old)), (vec![3], vec![1]));
    }
}

#[cfg(all(test, feature = "lang-python", feature = "lang-rust"))]
mod tests {
    use super::*;
    use crate::languages::Languages;

    #[test]
    fn a_reparse_from_the_old_tree_equals_a_fresh_parse() {
        let rust = "fn a() {\n    b();\n}\n\nfn c() -> u8 {\n    1\n}\n";
        let python =
            "class Cart:\n    def total(self):\n        return 1\n\ndef price():\n    pass\n";
        let cases = [
            ("a.rs", rust, rust.replace("b();", "b(;")),
            ("a.rs", &rust.replace("b();", "b(;"), rust.to_owned()),
            (
                "a.rs",
                rust,
                rust.replace("b()", "é()").replace("1\n", "2 + 3\n"),
            ),
            ("a.rs", rust, rust.replace("fn c", "fn")),
            ("a.rs", rust, String::new()),
            (
                "a.py",
                python,
                python.replace("        return 1", "    return 1"),
            ),
            ("a.py", python, python.replace("pass", "x = (")),
            (
                "a.py",
                python,
                python
                    .replace("class Cart", "class Basket")
                    .replace("pass", "return 2"),
            ),
            ("a.py", python, format!("{python}x = 1")),
            ("a.py", python, python.trim_end().to_owned()),
            ("a.py", python.trim_end(), python.to_owned()),
            ("a.py", python, python.replace('\n', "\r\n")),
            (
                "a.py",
                python,
                python.replace("Cart:\n", "Cart:\n    é = 1\n\n") + "y = 2\n",
            ),
            (
                "a.rs",
                &rust.repeat(3),
                "use a::b;\n".repeat(20) + &rust.repeat(3).replacen("b();", "b(1);", 2),
            ),
        ];
        for (path, old, new) in cases {
            let language = Languages::default().for_path(path).expect("language");
            let old_tree = parse_tree(language, old).expect("old tree");
            let fresh = parse_tree(language, &new).expect("fresh tree");
            let reparsed = reparse_tree(language, &old_tree, old, &new).expect("reparsed tree");
            assert_eq!(nodes(&reparsed), nodes(&fresh), "{path}: {new:?}");
        }
    }

    /// Every node of `tree` with where it lies, in document order.
    fn nodes(tree: &Tree) -> Vec<(String, Range<usize>, Point, Point)> {
        let mut nodes = Vec::new();
        let mut cursor = tree.walk();
        'walk: loop {
            let node = cursor.node();
            nodes.push((
                node.kind().to_owned(),
                node.byte_range(),
                node.start_position(),
                node.end_position(),
            ));
            if cursor.goto_first_child() {
                continue;
            }
            while !cursor.goto_next_sibling() {
                if !cursor.goto_parent() {
                    break 'walk;
                }
            }
        }
        nodes
    }

    #[test]
    fn a_parse_over_its_budget_gives_no_tree() {
        let language = Languages::default().for_path("a.rs").expect("language");
        let old = "fn a() {\n    b(1, 2, 3);\n}\n".repeat(50);
        let new = old.replace("b(1", "b(4");
        let old_tree = parse_tree(language, &old).expect("old tree");
        with_parse_budget(Duration::ZERO, || {
            assert!(parse_tree(language, &old).is_none());
            assert!(reparse_tree(language, &old_tree, &old, &new).is_none());
        });
        assert!(reparse_tree(language, &old_tree, &old, &new).is_some());
    }
}
