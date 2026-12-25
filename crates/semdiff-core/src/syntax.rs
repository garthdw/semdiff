//! A tree-sitter tree flattened once into an arena in document order, so that
//! the passes over it (extraction, hashing, references, tokens, staging) step
//! through a `Vec` instead of tree-sitter's cursors.

// Each language uses some of the node methods; a build without all of them
// leaves the rest unused.
#![cfg_attr(
    not(all(
        feature = "lang-typescript",
        feature = "lang-rust",
        feature = "lang-go",
        feature = "lang-python",
        feature = "lang-lua"
    )),
    allow(dead_code)
)]

use std::hash::Hasher;
use std::ops::Range;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use tree_sitter::{FlatNode as Entry, Language as Grammar, Tree};
use xxhash_rust::xxh3::Xxh3;

/// The names of a grammar's kinds and fields by id.
pub(crate) struct Names {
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
pub(crate) struct Syntax {
    tree: Tree,
    source: Arc<str>,
    names: &'static Names,
    entries: OnceLock<Vec<Entry>>,
}

impl Syntax {
    /// `source` is the text that `tree` was parsed from.
    pub(crate) fn new(tree: Tree, source: impl Into<Arc<str>>, grammar: &'static Grammar) -> Self {
        Self {
            tree,
            source: source.into(),
            names: Names::of(grammar),
            entries: OnceLock::new(),
        }
    }

    /// A `Syntax` to look for errors in: a node without any has no children.
    /// Staging asks once per change unit, and most of a file has no errors.
    pub(crate) fn of_errors(tree: Tree, source: &str, grammar: &'static Grammar) -> Self {
        let entries = tree.flatten(true);
        Self {
            entries: OnceLock::from(entries),
            ..Self::new(tree, source, grammar)
        }
    }

    pub(crate) fn tree(&self) -> &Tree {
        &self.tree
    }

    pub(crate) fn source(&self) -> &str {
        &self.source
    }

    /// Frees the arena once no pass needs it; a later one flattens again.
    pub(crate) fn release(&mut self) {
        self.entries.take();
    }

    /// The smallest node that spans the non-empty `start..end`, chosen as
    /// tree-sitter's `descendant_for_byte_range` chooses it.
    pub(crate) fn descendant_for_byte_range(
        &self,
        start: usize,
        end: usize,
    ) -> Option<SyntaxNode<'_>> {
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
    pub(crate) fn past_comments(&self, start: usize) -> Option<usize> {
        let mut start = start;
        loop {
            let Some(comment) =
                std::iter::successors(self.descendant_for_byte_range(start, start + 1), |node| {
                    node.parent()
                })
                .take_while(|node| node.start_byte() == start)
                .filter(|node| is_comment(node.kind()))
                .last()
            else {
                return Some(start);
            };
            // A comment can end the subtree of the node before it: what
            // follows it is then the next sibling of an ancestor.
            start = std::iter::successors(Some(comment), |node| node.parent())
                .find_map(SyntaxNode::next_sibling)?
                .start_byte();
        }
    }

    fn entries(&self) -> &[Entry] {
        self.entries.get_or_init(|| self.tree.flatten(false))
    }

    /// `Tree::flatten` writes the root first, so the empty node only stands
    /// in for an arena that cannot be empty, rather than a panic.
    pub(crate) fn root(&self) -> SyntaxNode<'_> {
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
    pub(crate) fn nodes(&self) -> impl Iterator<Item = SyntaxNode<'_>> {
        (0..self.entries().len()).filter_map(|index| self.node(u32::try_from(index).ok()?))
    }

    /// The node whose `SyntaxNode::id` is `id`.
    pub(crate) fn node_by_id(&self, id: usize) -> Option<SyntaxNode<'_>> {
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
    pub(crate) fn structural_hash(&self, deferred: &DeferredHash) -> Option<String> {
        Some(
            self.node(deferred.node)?
                .structural_hash(&deferred.excluded),
        )
    }
}

/// A `SyntaxNode::structural_hash` not computed yet: arena indices are the
/// same each time a tree is flattened, so it outlives a `release`.
#[derive(Clone, Debug)]
pub(crate) struct DeferredHash {
    node: u32,
    excluded: Vec<Range<usize>>,
}

#[derive(Clone, Copy)]
pub(crate) struct SyntaxNode<'s> {
    syntax: &'s Syntax,
    index: u32,
    entry: &'s Entry,
}

impl<'s> SyntaxNode<'s> {
    pub(crate) fn text(self) -> &'s str {
        self.source().get(self.byte_range()).unwrap_or_default()
    }

    /// The source of the whole file.
    pub(crate) fn source(self) -> &'s str {
        self.syntax.source()
    }

    pub(crate) fn field_name(self) -> Option<&'static str> {
        self.syntax.names.field(self.entry.field)
    }

    /// tree-sitter's error symbol, as `Node::is_error`.
    pub(crate) fn is_error(self) -> bool {
        self.entry.kind == u16::MAX
    }

    pub(crate) fn is_missing(self) -> bool {
        self.entry.is_missing
    }

    pub(crate) fn has_children(self) -> bool {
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
    pub(crate) fn has_error(self) -> bool {
        self.subtree()
            .iter()
            .any(|entry| entry.kind == u16::MAX || entry.is_missing)
    }

    /// Whether `other` has the same nodes as this one, each with the same
    /// kind, field and offsets from the root: of the same text, the same
    /// subtree wherever it sits.
    pub(crate) fn same_shape(self, other: Self) -> bool {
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

    pub(crate) fn children_by_field_name(
        self,
        field: &str,
    ) -> impl Iterator<Item = Self> + use<'s, '_> {
        self.children()
            .filter(move |child| child.field_name() == Some(field))
    }

    /// The entry before a node is its parent or lies in its previous sibling,
    /// whose own parent is the node's.
    pub(crate) fn prev_sibling(self) -> Option<Self> {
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

    pub(crate) fn next_sibling(self) -> Option<Self> {
        let next = self.syntax.node(self.entry.end)?;
        (next.entry.parent == self.entry.parent).then_some(next)
    }

    pub(crate) fn prev_named_sibling(self) -> Option<Self> {
        std::iter::successors(self.prev_sibling(), |node| node.prev_sibling())
            .find(|node| node.is_named())
    }

    pub(crate) fn kind(self) -> &'s str {
        self.syntax.names.kind(self.entry.kind)
    }

    pub(crate) fn kind_id(self) -> u16 {
        self.entry.kind
    }

    pub(crate) fn id(self) -> usize {
        self.index as usize
    }

    pub(crate) fn is_named(self) -> bool {
        self.entry.is_named
    }

    pub(crate) fn start_byte(self) -> usize {
        self.entry.start_byte as usize
    }

    pub(crate) fn end_byte(self) -> usize {
        self.entry.end_byte as usize
    }

    /// The root's `Entry::NO_PARENT` lies past the arena.
    pub(crate) fn parent(self) -> Option<Self> {
        self.syntax.node(self.entry.parent)
    }

    /// The first child that fills `field`, as the cursor reports it, which is
    /// not always what `Node::child_by_field_name` answers around hidden rules.
    pub(crate) fn child_by_field_name(self, field: &str) -> Option<Self> {
        self.children_by_field_name(field).next()
    }

    pub(crate) fn named_child(self, index: u32) -> Option<Self> {
        self.named_children().nth(index as usize)
    }

    pub(crate) fn children(self) -> impl Iterator<Item = Self> + use<'s> {
        let syntax = self.syntax;
        let end = self.entry.end;
        let first = (self.has_children()).then(|| syntax.node(self.index + 1));
        std::iter::successors(first.flatten(), move |child| {
            let next = child.entry.end;
            (next < end).then(|| syntax.node(next)).flatten()
        })
    }

    pub(crate) fn named_children(self) -> impl Iterator<Item = Self> + use<'s> {
        self.children().filter(|child| child.is_named())
    }

    /// The node, then its named descendants in document order, but for those
    /// `skips` and theirs. A loop over the arena, as a chain of operators
    /// nests deeper than a thread's stack has room to recurse.
    pub(crate) fn named_descendants_without<Skips: Fn(Self) -> bool>(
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

    pub(crate) fn byte_range(self) -> Range<usize> {
        self.start_byte()..self.end_byte()
    }

    /// What `Syntax::structural_hash` needs to compute this node's
    /// `structural_hash` later, when it turns out to be read.
    pub(crate) fn deferred_hash(self, excluded: Vec<Range<usize>>) -> DeferredHash {
        DeferredHash {
            node: self.index,
            excluded,
        }
    }

    /// A hash of the subtree's kinds and leaf text, so that layout and
    /// comments do not change it. What `excluded` (the name's byte ranges)
    /// holds is left out: a renamed entity keeps its hash, which is how renames
    /// are paired.
    pub(crate) fn structural_hash(self, excluded: &[Range<usize>]) -> String {
        let source = self.source();
        let mut hasher = Xxh3::new();
        let mut index = self.index;
        // Where the text read so far ends. A grammar can leave text between
        // a node's children in none of them (the digits of CSS's `10px`).
        let mut read = self.start_byte();
        while index < self.entry.end {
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
        hash_text(&mut hasher, source, read..self.end_byte());
        format!("{:016x}", hasher.finish())
    }
}

/// Grammars name their kinds of comment `comment`, `line_comment`,
/// `js_comment` and so on.
pub(crate) fn is_comment(kind: &str) -> bool {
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

#[cfg(test)]
pub(crate) mod tests {
    use std::path::{Path, PathBuf};

    use tree_sitter::Node;

    use super::*;
    use crate::extract::compute_hashes;
    use crate::languages::Languages;
    use crate::tokens::parse_tree;

    /// The arena as a walk of tree-sitter's cursor builds it, to check
    /// `Tree::flatten` against. Leaves out the descendants of a node that
    /// `enters` refuses.
    fn cursor_flatten(tree: &Tree, enters: impl Fn(Node) -> bool) -> Vec<Entry> {
        let mut entries: Vec<Entry> = Vec::new();
        let mut open: Vec<u32> = Vec::new();
        let mut cursor = tree.walk();
        'walk: loop {
            let node = cursor.node();
            let index = u32::try_from(entries.len()).expect("index");
            let offset = |offset: usize| u32::try_from(offset).expect("offset");
            entries.push(Entry {
                start_byte: offset(node.start_byte()),
                end_byte: offset(node.end_byte()),
                parent: open.last().copied().unwrap_or(Entry::NO_PARENT),
                end: index + 1,
                kind: node.kind_id(),
                field: cursor.field_id().map_or(0, u16::from),
                is_named: node.is_named(),
                is_missing: node.is_missing(),
            });
            if enters(node) && cursor.goto_first_child() {
                open.push(index);
                continue;
            }
            while !cursor.goto_next_sibling() {
                if !cursor.goto_parent() {
                    break 'walk;
                }
                let past = u32::try_from(entries.len()).expect("index");
                if let Some(parent) = open
                    .pop()
                    .and_then(|parent| entries.get_mut(parent as usize))
                {
                    parent.end = past;
                }
            }
        }
        entries
    }

    /// Asserts that `Tree::flatten` builds the arena the cursor walk does,
    /// for `source` and for it cut short at a few places, which leaves
    /// ERROR and MISSING nodes.
    fn assert_flattens_as_the_cursor_does(name: &str, source: &str) {
        let Some(language) = Languages::default().for_file(name, source) else {
            return;
        };
        let cuts = [
            source.len(),
            source.len() / 2,
            source.len() / 3,
            source.len() * 3 / 4,
        ];
        for cut in cuts.into_iter().filter(|&cut| source.is_char_boundary(cut)) {
            let text = &source[..cut];
            let Some(tree) = parse_tree(language, text) else {
                continue;
            };
            assert_eq!(
                tree.flatten(false),
                cursor_flatten(&tree, |_| true),
                "{name} cut at {cut}"
            );
            assert_eq!(
                tree.flatten(true),
                cursor_flatten(&tree, |node| node.has_error()),
                "{name} cut at {cut}, errors only"
            );
        }
    }

    #[cfg(feature = "any-language")]
    #[test]
    fn the_arena_is_the_cursor_walks_for_every_fixture() {
        for (path, source) in fixture_sources() {
            assert_flattens_as_the_cursor_does(&path, &source);
        }
    }

    /// `SEMDIFF_FLATTEN_DIR=<dir>`: every file of a known language in it.
    #[test]
    #[ignore = "reads the directory SEMDIFF_FLATTEN_DIR names"]
    fn the_arena_is_the_cursor_walks_for_a_directory() {
        let directory = std::env::var("SEMDIFF_FLATTEN_DIR").expect("set SEMDIFF_FLATTEN_DIR");
        let mut checked = 0;
        for entry in ignore::Walk::new(directory).flatten() {
            let path = entry.path();
            let Ok(source) = std::fs::read_to_string(path) else {
                continue;
            };
            assert_flattens_as_the_cursor_does(&path.to_string_lossy(), &source);
            checked += 1;
        }
        eprintln!("checked {checked} files");
        assert!(checked > 0);
    }

    /// `SyntaxNode::structural_hash` computed over tree-sitter's nodes, to check it against.
    fn tree_sitter_hash(node: Node, source: &str, excluded: &[Node]) -> String {
        let excluded: Vec<_> = excluded.iter().map(Node::byte_range).collect();
        let mut hasher = Xxh3::new();
        let mut read = node.start_byte();
        let end = node.end_byte();
        // A cursor made from `node` never leaves its subtree.
        let mut cursor = node.walk();
        'walk: loop {
            let node = cursor.node();
            hash_text(&mut hasher, source, read..node.start_byte());
            read = node.start_byte();
            if is_comment(node.kind()) || is_within(&node.byte_range(), &excluded) {
                read = node.end_byte();
            } else if node.child_count() == 0 {
                hash_text(&mut hasher, source, node.byte_range());
                read = node.end_byte();
            } else {
                hasher.write(node.kind().as_bytes());
                hasher.write(b":");
                cursor.goto_first_child();
                continue;
            }
            while !cursor.goto_next_sibling() {
                if !cursor.goto_parent() {
                    break 'walk;
                }
            }
        }
        hash_text(&mut hasher, source, read..end);
        format!("{:016x}", hasher.finish())
    }

    fn sources(directory: &Path, found: &mut Vec<PathBuf>) {
        let entries = std::fs::read_dir(directory).expect("fixture directory");
        for entry in entries {
            let path = entry.expect("fixture entry").path();
            if path.is_dir() {
                sources(&path, found);
            } else if Languages::default()
                .for_path(&path.to_string_lossy())
                .is_some()
            {
                found.push(path);
            }
        }
    }

    /// (path, source) of every fixture file of a known language.
    pub(crate) fn fixture_sources() -> Vec<(String, String)> {
        let mut paths = Vec::new();
        sources(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures"),
            &mut paths,
        );
        assert!(!paths.is_empty());
        paths
            .iter()
            .map(|path| {
                let source = std::fs::read_to_string(path).expect("fixture source");
                (path.to_string_lossy().replace('\\', "/"), source)
            })
            .collect()
    }

    fn assert_same(node: Node, flat: SyntaxNode, source: &str, fields: &[&str]) {
        let range = |node: Node| Node::byte_range(&node);
        assert_eq!(node.kind(), flat.kind());
        assert_eq!(node.kind_id(), flat.kind_id());
        assert_eq!(range(node), flat.byte_range());
        assert_eq!(Node::is_named(&node), flat.is_named());
        assert_eq!(node.is_error(), flat.is_error());
        assert_eq!(node.is_missing(), flat.is_missing());
        assert_eq!(node.child_count() > 0, flat.has_children());
        assert_eq!(
            Node::parent(&node).map(range),
            flat.parent().map(SyntaxNode::byte_range)
        );
        // Against the cursor: `Node::child_by_field_name` answers otherwise
        // around hidden nodes (`field_lookups_answer_as_the_cursor_does`).
        let mut cursor = node.walk();
        for field in fields {
            assert_eq!(
                node.children_by_field_name(field, &mut cursor)
                    .next()
                    .map(range),
                flat.child_by_field_name(field).map(SyntaxNode::byte_range),
                "field {field} of {} at {:?}",
                flat.kind(),
                flat.byte_range()
            );
        }
        assert_eq!(
            Node::named_child(&node, 0).map(range),
            flat.named_child(0).map(SyntaxNode::byte_range)
        );
        assert_eq!(
            tree_sitter_hash(node, source, &[]),
            flat.structural_hash(&[])
        );
        let children: Vec<_> = node.children(&mut node.walk()).collect();
        let flat_children: Vec<_> = flat.children().collect();
        assert_eq!(children.len(), flat_children.len());
        // Against the cursor's order: tree-sitter's own `prev_sibling` skips
        // zero-width nodes (tree-sitter-md's `block_continuation`).
        for (at, child) in flat_children.iter().enumerate() {
            let earlier = flat_children.get(..at).unwrap_or_default();
            assert!(child.prev_sibling() == earlier.last().copied());
            assert!(child.next_sibling() == flat_children.get(at + 1).copied());
            assert!(
                child.prev_named_sibling()
                    == earlier
                        .iter()
                        .rev()
                        .find(|sibling| sibling.is_named())
                        .copied()
            );
        }
        for (child, flat_child) in children.into_iter().zip(flat_children) {
            assert_same(child, flat_child, source, fields);
        }
    }

    fn assert_matches_tree_sitter(name: &str, source: &str) -> Syntax {
        let language = Languages::default()
            .for_file(name, source)
            .expect("a language");
        let tree = parse_tree(language, source).expect("tree");
        let names = Names::of(language.grammar());
        let fields: Vec<&str> = names.fields.iter().copied().skip(1).collect();
        let syntax = Syntax::new(tree.clone(), source, language.grammar());
        assert_eq!(syntax.nodes().count(), syntax.entries().len());
        // Not empty ranges: for one, tree-sitter can stop in a hidden zero-width
        // node, which the arena does not keep. Staging asks for entity spans.
        let root = tree.root_node();
        // Spans, and the last byte of a span as `diff` asks for it.
        let ranges = syntax
            .nodes()
            .filter(|node| !node.byte_range().is_empty())
            .flat_map(|node| [node.byte_range(), node.end_byte() - 1..node.end_byte()]);
        for Range { start, end } in ranges {
            assert_eq!(
                root.descendant_for_byte_range(start, end)
                    .map(|found| Node::byte_range(&found)),
                syntax
                    .descendant_for_byte_range(start, end)
                    .map(SyntaxNode::byte_range),
                "{name}: {start}..{end}"
            );
        }
        assert_same(tree.root_node(), syntax.root(), source, &fields);
        syntax
    }

    /// tree-sitter-python gives an escape in a string a node, and the text
    /// around it none.
    #[cfg(feature = "lang-python")]
    #[test]
    fn text_outside_every_child_node_counts_in_the_hash() {
        let hash = |source: &str| {
            let language = Languages::default().for_path("a.py").expect("Python");
            let tree = parse_tree(language, source).expect("parse");
            Syntax::new(tree, source, language.grammar())
                .root()
                .structural_hash(&[])
        };
        assert_ne!(hash("x = 'one\\n'"), hash("x = 'two\\n'"));
        assert_eq!(hash("x = 'one\\n'"), hash("x  =  'one\\n'"));
    }

    #[cfg(feature = "lang-rust")]
    #[test]
    fn the_shape_of_a_name_does_not_count_in_the_hash() {
        let hash = |name: &str| {
            let source = format!("impl {name} {{ fn f() {{}} }}");
            let language = Languages::default().for_path("a.rs").expect("Rust");
            let tree = parse_tree(language, &source).expect("parse");
            let named = 5..5 + name.len();
            Syntax::new(tree, source.as_str(), language.grammar())
                .root()
                .structural_hash(std::slice::from_ref(&named))
        };
        assert_eq!(hash("Cart"), hash("Cart<Vec<u8>>"));
    }

    #[cfg(feature = "any-language")]
    #[test]
    fn the_arena_answers_as_tree_sitter_does_for_every_fixture() {
        for (path, source) in fixture_sources() {
            assert_matches_tree_sitter(&path, &source);
        }
    }

    /// Asserts that every entity's hash, computed after the arena was
    /// released, is the one computed before; returns how many.
    fn assert_hashes_outlive_a_release(path: &str, source: &str) -> usize {
        let Some(language) = Languages::default()
            .for_file(path, source)
            .filter(|language| !language.info().is_data)
        else {
            return 0;
        };
        let Some(tree) = parse_tree(language, source) else {
            return 0;
        };
        let mut syntax = Syntax::new(tree, source, language.grammar());
        let extract = |syntax: &Syntax| language.extract_entities(path, syntax).expect("entities");
        let mut before = extract(&syntax);
        compute_hashes(&mut before, &syntax);
        let mut after = extract(&syntax);
        syntax.release();
        compute_hashes(&mut after, &syntax);
        assert_eq!(before.len(), after.len(), "{path}");
        for (before, after) in before.iter().zip(&after) {
            assert_eq!(before.id, after.id, "{path}");
            assert!(before.computed_hash().is_some(), "{path}: {}", before.id);
            assert_eq!(
                before.computed_hash(),
                after.computed_hash(),
                "{path}: {}",
                before.id
            );
        }
        before.len()
    }

    #[cfg(any(
        feature = "lang-typescript",
        feature = "lang-rust",
        feature = "lang-go",
        feature = "lang-python",
        feature = "lang-lua"
    ))]
    #[test]
    fn deferred_hashes_outlive_a_release_for_every_fixture() {
        let checked: usize = fixture_sources()
            .iter()
            .map(|(path, source)| assert_hashes_outlive_a_release(path, source))
            .sum();
        assert!(checked > 0);
    }

    #[cfg(all(
        feature = "lang-typescript",
        feature = "lang-rust",
        feature = "lang-go",
        feature = "lang-python",
        feature = "lang-lua"
    ))]
    #[test]
    fn hashes_of_composed_names_and_nested_entities_outlive_a_release() {
        let sources = [
            (
                "a.rs",
                "mod m {\n    impl<T> Trait<T> for Type<T> {\n        fn f(&self) -> T { g() }\n    }\n}\n",
            ),
            (
                "a.ts",
                "export class C {\n  m() { return 1 }\n  get x() { return 2 }\n}\nexport { a as b };\ndescribe('s', () => { it('t', () => {}) })\n",
            ),
            (
                "a.lua",
                "local M = {}\nfunction M.sub.f(a) return a end\nfunction M:g() end\nreturn M\n",
            ),
            (
                "a.go",
                "type T struct{}\nfunc (t *T) M() int { return 1 }\n",
            ),
            (
                "a.py",
                "class C:\n    @property\n    def p(self):\n        def inner():\n            pass\n",
            ),
        ];
        for (path, source) in sources {
            assert!(assert_hashes_outlive_a_release(path, source) > 1, "{path}");
        }
    }

    #[cfg(feature = "lang-rust")]
    #[test]
    fn the_arena_keeps_error_and_missing_nodes() {
        let syntax = assert_matches_tree_sitter("a.rs", "fn a() { b(; }\nfn c( {\n");
        assert!(syntax.nodes().any(SyntaxNode::is_error));
        let syntax = assert_matches_tree_sitter("a.rs", "fn a() { let x = 1 }\n");
        assert!(syntax.nodes().any(SyntaxNode::is_missing));
    }

    /// The node at `path` (named child indexes from the root) of `source`
    /// answers `field` with `arena`, where tree-sitter's own lookup answers
    /// `tree_sitter`.
    #[expect(clippy::disallowed_methods)]
    fn assert_field(
        name: &str,
        source: &str,
        path: &[u32],
        field: &str,
        arena: Option<Range<usize>>,
        tree_sitter: Option<Range<usize>>,
    ) {
        let syntax = assert_matches_tree_sitter(name, source);
        let flat = path
            .iter()
            .try_fold(syntax.root(), |node, &index| node.named_child(index))
            .expect("arena node");
        assert_eq!(
            flat.child_by_field_name(field).map(SyntaxNode::byte_range),
            arena
        );
        let node = path
            .iter()
            .try_fold(syntax.tree().root_node(), |node, &index| {
                node.named_child(index)
            })
            .expect("tree-sitter node");
        assert_eq!(
            node.child_by_field_name(field)
                .map(|child| Node::byte_range(&child)),
            tree_sitter,
            "tree-sitter's lookup changed: if it now answers as the cursor \
             does, its entries in clippy.toml's `disallowed-methods` can go"
        );
    }

    /// tree-sitter's `child_by_field_name` misses a field set in a hidden rule
    /// that sits in a repeat, and reaches through a node aliased from a hidden
    /// rule to a field of its children. The arena answers as the cursor does.
    #[cfg(all(
        feature = "lang-lua",
        feature = "lang-markdown",
        feature = "lang-typescript"
    ))]
    #[test]
    fn field_lookups_answer_as_the_cursor_does() {
        // Lua's hidden `declaration` sets `local_declaration`, repeated in a
        // chunk and in a block.
        let source = "local M = {}\n\nlocal function r()\n  local x = 1\nend\n";
        assert_field("a.lua", source, &[], "local_declaration", Some(0..12), None);
        assert_field(
            "a.lua",
            source,
            &[1, 2],
            "local_declaration",
            Some(35..46),
            None,
        );

        // `x = 1`: the `name` is the variable list's, not the assignment's.
        assert_field("a.lua", "x = 1\n", &[0], "name", None, Some(0..1));

        // A nested section's `heading_content` is its heading's.
        assert_field(
            "a.md",
            "# A\n\n## B\n",
            &[0, 1],
            "heading_content",
            None,
            Some(8..9),
        );

        // In `typeof a.b.c` the member's `property` is `c`, not its object's `b`.
        assert_field(
            "a.ts",
            "let x: typeof a.b.c;\n",
            &[0, 0, 1, 0, 0],
            "property",
            Some(18..19),
            Some(16..17),
        );
    }
}
