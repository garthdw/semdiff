//! A tree-sitter tree flattened once into an arena in document order, so that
//! the passes over it (extraction, hashing, references, tokens, staging) step
//! through a `Vec` instead of tree-sitter's cursors.

use std::hash::Hasher;
use std::ops::Range;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use tree_sitter::{FlatNode as Entry, Language as Grammar, Tree};
use xxhash_rust::xxh3::Xxh3;

/// The names of a grammar's kinds and fields by id.
pub struct Names {
    kinds: Vec<&'static str>,
    /// Index 0 is no field.
    fields: Vec<&'static str>,
}

impl Names {
    /// The names of `grammar`, read once per grammar.
    fn of(grammar: &'static Grammar) -> &'static Names {
        static KNOWN: Mutex<Vec<(Grammar, &'static Names)>> = Mutex::new(Vec::new());
        let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, names)) = known.iter().find(|(known, _)| known == grammar) {
            return names;
        }
        let kinds = (0..grammar.node_kind_count())
            .map(|id| {
                u16::try_from(id)
                    .ok()
                    .and_then(|id| grammar.node_kind_for_id(id))
                    .unwrap_or_default()
            })
            .collect();
        let fields = (0..=grammar.field_count())
            .map(|id| {
                u16::try_from(id)
                    .ok()
                    .and_then(|id| grammar.field_name_for_id(id))
                    .unwrap_or_default()
            })
            .collect();
        let names: &'static Names = Box::leak(Box::new(Names { kinds, fields }));
        known.push((grammar.clone(), names));
        names
    }

    fn kind(&self, id: u16) -> &'static str {
        // tree-sitter's error symbol is -1 as a `u16`, past the table.
        if id == u16::MAX {
            return "ERROR";
        }
        self.kinds.get(usize::from(id)).copied().unwrap_or_default()
    }

    fn field(&self, id: u16) -> Option<&'static str> {
        (id != 0)
            .then(|| self.fields.get(usize::from(id)).copied())
            .flatten()
    }
}

/// A parsed tree with its source and, once a pass asks for them, its visible
/// nodes in document order (each node before its descendants, which come before
/// its next sibling). Flattening waits for the first pass that steps through
/// the arena, so a language that still walks the tree does not pay for it.
#[derive(Clone)]
pub struct Syntax {
    tree: Tree,
    source: Arc<str>,
    names: &'static Names,
    entries: OnceLock<Vec<Entry>>,
}

impl Syntax {
    /// `source` is the text that `tree` was parsed from.
    pub fn new(tree: Tree, source: impl Into<Arc<str>>, grammar: &'static Grammar) -> Self {
        Self {
            tree,
            source: source.into(),
            names: Names::of(grammar),
            entries: OnceLock::new(),
        }
    }

    /// A `Syntax` to look for errors in: a node without any has no children.
    /// Staging asks once per change unit, and most of a file has no errors.
    pub fn of_errors(tree: Tree, source: &str, grammar: &'static Grammar) -> Self {
        let entries = tree.flatten(true);
        Self {
            entries: OnceLock::from(entries),
            ..Self::new(tree, source, grammar)
        }
    }

    pub fn tree(&self) -> &Tree {
        &self.tree
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    /// Frees the arena once no pass needs it; a later one flattens again.
    pub fn release(&mut self) {
        self.entries.take();
    }

    /// The smallest node that spans the non-empty `start..end`, chosen as
    /// tree-sitter's `descendant_for_byte_range` chooses it.
    pub fn descendant_for_byte_range(&self, start: usize, end: usize) -> Option<SyntaxNode<'_>> {
        // Siblings do not overlap and the arena is in document order, so the
        // last node starting at or before `start` lies inside the answer: a
        // binary search instead of a scan of every sibling.
        let entries = self.entries();
        let after = entries.partition_point(|entry| entry.start_byte as usize <= start);
        let mut node = self.node(u32::try_from(after.checked_sub(1)?).ok()?)?;
        while node.end_byte() < end {
            node = node.parent()?;
        }
        Some(node)
    }

    /// Where the comments that begin at `start` end: at the start of the
    /// first node after them, or `start` when none begins there.
    pub fn past_comments(&self, start: usize) -> Option<usize> {
        let mut start = start;
        while let Some(comment) = self.comment_at(start) {
            start = Self::past_comment(comment)?;
        }
        Some(start)
    }

    /// Where the node after each comment from `start` on starts: the next
    /// comment, or what follows the last one.
    pub fn comment_ends(&self, start: usize) -> impl Iterator<Item = usize> {
        std::iter::successors(Some(start), |&start| {
            Self::past_comment(self.comment_at(start)?)
        })
        .skip(1)
    }

    fn comment_at(&self, start: usize) -> Option<SyntaxNode<'_>> {
        std::iter::successors(self.descendant_for_byte_range(start, start + 1), |node| {
            node.parent()
        })
        .take_while(|node| node.start_byte() == start)
        .filter(|node| is_comment(node.kind()))
        .last()
    }

    fn past_comment(comment: SyntaxNode<'_>) -> Option<usize> {
        // A comment can end the subtree of the node before it: what follows
        // it is then the next sibling of an ancestor.
        std::iter::successors(Some(comment), |node| node.parent())
            .find_map(SyntaxNode::next_sibling)
            .map(SyntaxNode::start_byte)
    }

    fn entries(&self) -> &[Entry] {
        self.entries.get_or_init(|| self.tree.flatten(false))
    }

    /// `Tree::flatten` writes the root first, so the empty node only stands
    /// in for an arena that cannot be empty, rather than a panic.
    pub fn root(&self) -> SyntaxNode<'_> {
        const EMPTY: Entry = Entry {
            start_byte: 0,
            end_byte: 0,
            parent: Entry::NO_PARENT,
            end: 1,
            kind: 0,
            field: 0,
            is_named: false,
            is_missing: false,
        };
        self.node(0).unwrap_or(SyntaxNode {
            syntax: self,
            index: 0,
            entry: &EMPTY,
        })
    }

    /// Every node, in document order.
    pub fn nodes(&self) -> impl Iterator<Item = SyntaxNode<'_>> {
        (0..self.entries().len()).filter_map(|index| self.node(u32::try_from(index).ok()?))
    }

    /// The node whose `SyntaxNode::id` is `id`.
    pub fn node_by_id(&self, id: usize) -> Option<SyntaxNode<'_>> {
        self.node(u32::try_from(id).ok()?)
    }

    fn node(&self, index: u32) -> Option<SyntaxNode<'_>> {
        let entry = self.entries().get(index as usize)?;
        Some(SyntaxNode {
            syntax: self,
            index,
            entry,
        })
    }

    /// The hash `SyntaxNode::deferred_hash` put off. `None` when the arena
    /// has no such node.
    pub fn structural_hash(&self, deferred: &DeferredHash) -> Option<String> {
        let first = self.node(deferred.first)?;
        Some(first.hash_through(self.node(deferred.last)?, &deferred.excluded))
    }
}

/// A `SyntaxNode::structural_hash` not computed yet: arena indices are the
/// same each time a tree is flattened, so it outlives a `release`.
#[derive(Clone, Debug)]
pub struct DeferredHash {
    first: u32,
    last: u32,
    excluded: Vec<Range<usize>>,
}

#[derive(Clone, Copy)]
pub struct SyntaxNode<'s> {
    syntax: &'s Syntax,
    index: u32,
    entry: &'s Entry,
}

impl<'s> SyntaxNode<'s> {
    pub fn text(self) -> &'s str {
        self.source().get(self.byte_range()).unwrap_or_default()
    }

    /// The source of the whole file.
    pub fn source(self) -> &'s str {
        self.syntax.source()
    }

    pub fn field_name(self) -> Option<&'static str> {
        self.syntax.names.field(self.entry.field)
    }

    /// tree-sitter's error symbol, as `Node::is_error`.
    pub fn is_error(self) -> bool {
        self.entry.kind == u16::MAX
    }

    pub fn is_missing(self) -> bool {
        self.entry.is_missing
    }

    pub fn has_children(self) -> bool {
        self.entry.end > self.index + 1
    }

    /// The node and its descendants, in document order.
    fn subtree(self) -> &'s [Entry] {
        self.syntax
            .entries()
            .get(self.index as usize..self.entry.end as usize)
            .unwrap_or_default()
    }

    /// Whether the node or a descendant is an ERROR or MISSING node.
    pub fn has_error(self) -> bool {
        self.subtree()
            .iter()
            .any(|entry| entry.kind == u16::MAX || entry.is_missing)
    }

    /// Whether `other` has the same nodes as this one, each with the same
    /// kind, field and offsets from the root: of the same text, the same
    /// subtree wherever it sits.
    pub fn same_shape(self, other: Self) -> bool {
        let (subtree, other_subtree) = (self.subtree(), other.subtree());
        // Offsets from the root; the root's parent lies outside.
        let offset = |value: u32, root: u32| value.wrapping_sub(root);
        let (start, other_start) = (self.entry.start_byte, other.entry.start_byte);
        let (index, other_index) = (self.index, other.index);
        subtree.len() == other_subtree.len()
            && (subtree.iter().zip(other_subtree).enumerate()).all(|(position, (entry, other))| {
                offset(entry.start_byte, start) == offset(other.start_byte, other_start)
                    && offset(entry.end_byte, start) == offset(other.end_byte, other_start)
                    && offset(entry.end, index) == offset(other.end, other_index)
                    && (position == 0
                        || offset(entry.parent, index) == offset(other.parent, other_index))
                    && entry.kind == other.kind
                    && entry.field == other.field
                    && entry.is_named == other.is_named
                    && entry.is_missing == other.is_missing
            })
    }

    pub fn children_by_field_name(self, field: &str) -> impl Iterator<Item = Self> + use<'s, '_> {
        self.children()
            .filter(move |child| child.field_name() == Some(field))
    }

    /// The entry before a node is its parent or lies in its previous sibling,
    /// whose own parent is the node's.
    pub fn prev_sibling(self) -> Option<Self> {
        let parent = self.entry.parent;
        let mut index = self.index.checked_sub(1)?;
        while index != parent {
            let entry = self.syntax.entries().get(index as usize)?;
            if entry.parent == parent {
                return self.syntax.node(index);
            }
            index = entry.parent;
        }
        None
    }

    pub fn next_sibling(self) -> Option<Self> {
        let next = self.syntax.node(self.entry.end)?;
        (next.entry.parent == self.entry.parent).then_some(next)
    }

    pub fn prev_named_sibling(self) -> Option<Self> {
        std::iter::successors(self.prev_sibling(), |node| node.prev_sibling())
            .find(|node| node.is_named())
    }

    pub fn kind(self) -> &'s str {
        self.syntax.names.kind(self.entry.kind)
    }

    pub fn kind_id(self) -> u16 {
        self.entry.kind
    }

    pub fn id(self) -> usize {
        self.index as usize
    }

    pub fn is_named(self) -> bool {
        self.entry.is_named
    }

    pub fn start_byte(self) -> usize {
        self.entry.start_byte as usize
    }

    pub fn end_byte(self) -> usize {
        self.entry.end_byte as usize
    }

    /// The root's `Entry::NO_PARENT` lies past the arena.
    pub fn parent(self) -> Option<Self> {
        self.syntax.node(self.entry.parent)
    }

    /// The first child that fills `field`, as the cursor reports it, which is
    /// not always what `Node::child_by_field_name` answers around hidden rules.
    pub fn child_by_field_name(self, field: &str) -> Option<Self> {
        self.children_by_field_name(field).next()
    }

    pub fn named_child(self, index: u32) -> Option<Self> {
        self.named_children().nth(index as usize)
    }

    pub fn children(self) -> impl Iterator<Item = Self> + use<'s> {
        let syntax = self.syntax;
        let end = self.entry.end;
        let first = (self.has_children()).then(|| syntax.node(self.index + 1));
        std::iter::successors(first.flatten(), move |child| {
            let next = child.entry.end;
            (next < end).then(|| syntax.node(next)).flatten()
        })
    }

    pub fn named_children(self) -> impl Iterator<Item = Self> + use<'s> {
        self.children().filter(|child| child.is_named())
    }

    /// The node, then its named descendants in document order, but for those
    /// `skips` and theirs. A loop over the arena, as a chain of operators
    /// nests deeper than a thread's stack has room to recurse.
    pub fn named_descendants_without<Skips: Fn(Self) -> bool>(
        self,
        skips: Skips,
    ) -> impl Iterator<Item = Self> + use<'s, Skips> {
        let syntax = self.syntax;
        let end = self.entry.end;
        let root = self.index;
        let mut next = Some(root);
        std::iter::from_fn(move || {
            loop {
                let node = syntax.node(next?)?;
                let skipped = node.index != root && (!node.is_named() || skips(node));
                let after = if skipped {
                    node.entry.end
                } else {
                    node.index + 1
                };
                next = (after < end).then_some(after);
                if !skipped {
                    return Some(node);
                }
            }
        })
    }

    pub fn byte_range(self) -> Range<usize> {
        self.start_byte()..self.end_byte()
    }

    /// What `Syntax::structural_hash` needs to compute the `structural_hash`
    /// of this node and its siblings up to `last` later, when it turns out to
    /// be read.
    pub fn deferred_hash(self, last: Self, excluded: Vec<Range<usize>>) -> DeferredHash {
        DeferredHash {
            first: self.index,
            last: last.index,
            excluded,
        }
    }

    /// A hash of the subtree's kinds and leaf text, so that layout and
    /// comments do not change it. What `excluded` (the name's byte ranges)
    /// holds is left out: a renamed entity keeps its hash, which is how renames
    /// are paired.
    pub fn structural_hash(self, excluded: &[Range<usize>]) -> String {
        self.hash_through(self, excluded)
    }

    /// `structural_hash` of this node and its siblings up to `last`.
    fn hash_through(self, last: Self, excluded: &[Range<usize>]) -> String {
        let source = self.source();
        let mut hasher = Xxh3::new();
        let mut index = self.index;
        // Where the text read so far ends. A grammar can leave text between
        // a node's children in none of them (the digits of CSS's `10px`).
        let mut read = self.start_byte();
        while index < last.entry.end {
            let Some(node) = self.syntax.node(index) else {
                break;
            };
            hash_text(&mut hasher, source, read..node.start_byte());
            read = node.start_byte();
            if is_comment(node.kind()) || is_within(&node.byte_range(), excluded) {
                read = node.end_byte();
                index = node.entry.end;
                continue;
            }
            if node.has_children() {
                hasher.write(node.kind().as_bytes());
                hasher.write(b":");
            } else {
                hash_text(&mut hasher, source, node.byte_range());
                read = node.end_byte();
            }
            index += 1;
        }
        hash_text(&mut hasher, source, read..last.end_byte());
        format!("{:016x}", hasher.finish())
    }
}

/// Grammars name their kinds of comment `comment`, `line_comment`,
/// `js_comment` and so on.
pub fn is_comment(kind: &str) -> bool {
    kind.ends_with("comment")
}

fn is_within(range: &Range<usize>, names: &[Range<usize>]) -> bool {
    names
        .iter()
        .any(|name| name.start <= range.start && range.end <= name.end)
}

/// Adds the text of `range`, unless it is layout.
fn hash_text(hasher: &mut Xxh3, source: &str, range: Range<usize>) {
    let text = source
        .as_bytes()
        .get(range)
        .unwrap_or_default()
        .trim_ascii();
    if !text.is_empty() {
        hasher.write(text);
        hasher.write(b" ");
    }
}

impl PartialEq for SyntaxNode<'_> {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.syntax, other.syntax) && self.index == other.index
    }
}
