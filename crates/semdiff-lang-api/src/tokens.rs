use std::ops::{ControlFlow, Range};

use std::time::{Duration, Instant};

use tree_sitter::{ParseOptions, ParseState, Parser, Point, Tree};

use crate::LanguagePlugin;
use crate::data_formats::{self, Spaces};
use crate::extract::LineIndex;
use crate::syntax::{Syntax, SyntaxNode as Node, is_comment};

/// What a leaf is compared by: tree-sitter's symbol, or a kind of our own
/// where the symbol alone does not say.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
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
    /// Part of a comment node.
    pub is_comment: bool,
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

/// What the leaves of a subtree take from the nodes around it, besides
/// `Context`; the default where nothing does.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Nesting {
    /// How many blocks it is in, where indentation is syntax.
    blocks: usize,
    /// It starts a statement of such a block.
    leading: bool,
    /// It is in a value of a data format whose separators are content.
    pub(crate) inline: bool,
}

impl Nesting {
    pub(crate) fn of_data(inline: bool) -> Self {
        Self {
            inline,
            ..Self::default()
        }
    }
}

/// How much wall time one parse may take before it is given up. The largest
/// clean files measured (54k lines of TypeScript, 52k of Rust) parse in
/// under 100 ms, while error recovery on a grammar the file is not written
/// in (a 6k-line Flow file read as JavaScript) takes seconds. Tree-sitter's
/// operation count cannot stand in for time: that Flow file takes a sixth of
/// the operations of the TypeScript one.
pub const PARSE_BUDGET: Duration = Duration::from_millis(500);

thread_local! {
    static BUDGET: std::cell::Cell<Duration> = const { std::cell::Cell::new(PARSE_BUDGET) };
}

/// Runs `run` with parses on this thread given `budget` instead of
/// `PARSE_BUDGET`, so that a test can time one out whatever the machine.
#[doc(hidden)]
pub fn with_parse_budget<T>(budget: Duration, run: impl FnOnce() -> T) -> T {
    let previous = BUDGET.replace(budget);
    let result = run();
    BUDGET.set(previous);
    result
}

/// `None` if tree-sitter produces no tree, as when the parse runs over
/// `PARSE_BUDGET`.
pub fn parse_tree<L: LanguagePlugin + ?Sized>(language: &L, source: &str) -> Option<Tree> {
    parse_within(language, source, None, Some(BUDGET.get()))
}

/// `parse_tree` with no budget, for what is cached or compared (the impact
/// graph, golden entities): a tree given up on a loaded machine would be
/// missing for good.
pub fn parse_tree_in_full<L: LanguagePlugin + ?Sized>(language: &L, source: &str) -> Option<Tree> {
    parse_within(language, source, None, None)
}

/// `parse_tree` reusing what it can of `edited`, the tree of an earlier text
/// with the edits that made it `source`.
pub fn parse_edited_tree<L: LanguagePlugin + ?Sized>(
    language: &L,
    source: &str,
    edited: &Tree,
) -> Option<Tree> {
    parse_within(language, source, Some(edited), Some(BUDGET.get()))
}

fn parse_within<L: LanguagePlugin + ?Sized>(
    language: &L,
    source: &str,
    old_tree: Option<&Tree>,
    budget: Option<Duration>,
) -> Option<Tree> {
    let mut parser = Parser::new();
    parser.set_language(language.grammar()).ok()?;
    let text = language.grammar_text(source);
    debug_assert_eq!(text.len(), source.len());
    let bytes = text.as_bytes();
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

/// The leaves of a file, the byte ranges of its syntax errors (ERROR and
/// MISSING nodes), and the subtrees whose leaves wait until they are asked
/// for (`with_deferred`).
pub struct Tokens {
    pub leaves: Vec<Leaf>,
    pub errors: Vec<Range<usize>>,
    pub deferred: Vec<Deferred>,
}

/// A subtree that `code_leaves` did not collect, with what the walk knew where
/// it stopped, so that collecting it later gives the leaves the walk would
/// have. Apart from that, its leaves depend on the subtree alone: the token
/// rules of a language that defers look up from a token no further than the
/// declaration around it, and a deferred subtree is a whole declaration.
#[derive(Clone)]
pub struct Deferred {
    pub bytes: Range<usize>,
    /// Its root, as `SyntaxNode::id`.
    node: usize,
    /// How many of the collected leaves come before it.
    at: usize,
    pub(crate) context: Context,
    pub(crate) nesting: Nesting,
}

impl Deferred {
    pub(crate) fn new(node: Node, at: usize, context: Context, nesting: Nesting) -> Self {
        Self {
            bytes: node.byte_range(),
            node: node.id(),
            at,
            context,
            nesting,
        }
    }

    /// Whether `self` of `syntax` and `other` of `other_syntax` collect leaves
    /// of the same kinds, text and indentation at the same offsets from their
    /// starts.
    pub fn same_tokens(&self, syntax: &Syntax, other: &Self, other_syntax: &Syntax) -> bool {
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
pub fn code_leaves<L: LanguagePlugin + ?Sized>(
    language: &L,
    syntax: &Syntax,
    deferrable: &[Range<usize>],
) -> Tokens {
    let lines = LineIndex::new(syntax.source());
    let mut collector = Collector::new(language, syntax.source(), &lines, deferrable, Vec::new());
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
pub fn with_deferred<L: LanguagePlugin + ?Sized>(
    language: &L,
    syntax: &Syntax,
    leaves: Vec<Leaf>,
    deferred: Vec<Deferred>,
    wanted: impl Fn(&Deferred) -> bool,
) -> (Vec<Leaf>, Vec<usize>) {
    if deferred.is_empty() {
        return (leaves, Vec::new());
    }
    let lines = LineIndex::new(syntax.source());
    let mut collected = Vec::new();
    let mut gaps = Vec::new();
    let mut rest = leaves.into_iter();
    let mut taken = 0;
    for subtree in deferred {
        collected.extend(rest.by_ref().take(subtree.at.saturating_sub(taken)));
        taken = taken.max(subtree.at);
        if !wanted(&subtree) {
            gaps.push(collected.len());
        } else if let Some(node) = syntax.node_by_id(subtree.node) {
            collected = if let Some(rules) = language.data_rules() {
                data_formats::collect_deferred(rules, &lines, node, &subtree, collected)
            } else {
                let mut collector =
                    Collector::new(language, syntax.source(), &lines, &[], collected);
                collector.collect(node, subtree.context, subtree.nesting);
                collector.leaves
            };
        }
    }
    collected.extend(rest);
    (collected, gaps)
}

/// `is_name` and the order-insensitive member that `node` sits in.
pub(crate) type Context = (bool, Option<Member>);

/// What `Collector::collect` does next.
enum Step<'s> {
    Collect(Node<'s>, Context, Nesting),
    /// The words of a stretch of string text.
    Words(Range<usize>, Option<Member>, Spaces),
    /// Text of a node that lies in none of its children.
    TextGap(Node<'s>, Range<usize>),
}

/// Whether `bytes` lie in one of `deferrable` (sorted, apart).
pub(crate) fn is_deferrable(deferrable: &[Range<usize>], bytes: &Range<usize>) -> bool {
    let containing = deferrable.partition_point(|range| range.end < bytes.end);
    deferrable
        .get(containing)
        .is_some_and(|range| range.start <= bytes.start)
}

struct Collector<'a, L: ?Sized> {
    language: &'a L,
    source: &'a str,
    /// The arena has no rows and columns.
    lines: &'a LineIndex,
    leaves: Vec<Leaf>,
    errors: Vec<Range<usize>>,
    deferrable: &'a [Range<usize>],
    deferred: Vec<Deferred>,
    /// Whether the tree has an error anywhere, so that a subtree needs looking at.
    has_errors: bool,
}

impl<'a, L: LanguagePlugin + ?Sized> Collector<'a, L> {
    fn new(
        language: &'a L,
        source: &'a str,
        lines: &'a LineIndex,
        deferrable: &'a [Range<usize>],
        leaves: Vec<Leaf>,
    ) -> Self {
        Self {
            language,
            source,
            lines,
            leaves,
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
        is_deferrable(self.deferrable, &node.byte_range())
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

    fn push_words(
        &mut self,
        range: Range<usize>,
        member: Option<Member>,
        spaces: Spaces,
        is_comment: bool,
    ) {
        let first = self.leaves.len();
        data_formats::push_words(
            &mut self.leaves,
            self.source,
            self.lines,
            range,
            false,
            spaces,
        );
        for leaf in self.leaves.iter_mut().skip(first) {
            leaf.member = member;
            leaf.is_comment = is_comment;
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
                Step::Words(range, member, spaces) => self.push_words(range, member, spaces, false),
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
            self.push_words(range, member, Spaces::Layout, false);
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
                self.push_words(bytes, member, Spaces::Layout, true);
                return;
            }
            self.leaves.push(Leaf {
                kind: language.leaf_kind(node),
                start: self.lines.point(bytes.start),
                end: self.lines.point(bytes.end),
                bytes,
                is_name,
                is_comment: false,
                weak: false,
                indent: if nesting.leading { nesting.blocks } else { 0 },
                member,
            });
            return;
        }
        if self.defers(node) {
            self.deferred.push(Deferred::new(
                node,
                self.leaves.len(),
                (is_name, member),
                nesting,
            ));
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
                ..nesting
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
            is_comment: false,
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

pub fn is_identifier(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}

/// Every whole-word occurrence of `name` in `source`.
pub fn occurrences(source: &[u8], name: &str) -> Vec<usize> {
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
pub fn is_word(text: &str) -> bool {
    text.starts_with(['"', '\'', '`'])
        || text
            .chars()
            .any(|character| character.is_alphanumeric() || matches!(character, '_' | '$'))
}
