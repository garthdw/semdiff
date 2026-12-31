//! What the data format plugins (JSON, YAML, Markdown, ferric content)
//! share: nested entries, token rules, words in strings and prose,
//! statements and layout.

use std::ops::Range;

use crate::extract::{Extractor, LineIndex, trimmed, words_hash};
use crate::syntax::{Syntax, SyntaxNode};
use crate::tokens::{Deferred, Leaf, LeafKind, Nesting, Tokens, is_deferrable};

pub fn named_children(node: SyntaxNode<'_>) -> Vec<SyntaxNode<'_>> {
    node.named_children().collect()
}

pub fn unquoted(text: &str) -> &str {
    let text = text.trim();
    ['"', '\'']
        .into_iter()
        .find_map(|quote| text.strip_prefix(quote)?.strip_suffix(quote))
        .unwrap_or(text)
}

/// The smallest node of one of `kinds` that starts `span`, past the comments
/// above it that the span takes in, and spans at least the rest of it.
pub fn entity_node<'s>(
    syntax: &'s Syntax,
    span: &Range<usize>,
    kinds: &[&str],
) -> Option<SyntaxNode<'s>> {
    let start = syntax.past_comments(span.start)?;
    let mut node = syntax.descendant_for_byte_range(start, span.end)?;
    loop {
        if kinds.contains(&node.kind()) && node.start_byte() == start {
            return Some(node);
        }
        node = node.parent()?;
    }
}

/// A key or item of a data file, and the value whose own entries nest in it.
pub struct Entry<'t> {
    pub kind: &'static str,
    pub name: String,
    pub range: Range<usize>,
    pub value: Option<SyntaxNode<'t>>,
}

/// Pushes `entries` under `parent`, each followed by the entries that
/// `entries_of` finds in its value, depth first in document order. A loop
/// with a stack of its own, not recursion: data can nest deeper than a
/// thread's stack holds frames.
pub fn push_entries<'t>(
    extractor: &mut Extractor,
    parent: Option<usize>,
    entries: Vec<Entry<'t>>,
    entries_of: impl Fn(SyntaxNode<'t>) -> Vec<Entry<'t>>,
) {
    let mut pending: Vec<_> = entries
        .into_iter()
        .rev()
        .map(|entry| (entry, parent))
        .collect();
    while let Some((entry, parent)) = pending.pop() {
        let hash = entry.value.map(|value| words_hash(value.text()));
        let index = extractor.push(entry.kind, entry.name, None, parent, entry.range, hash);
        if let Some(value) = entry.value {
            pending.extend(
                entries_of(value)
                    .into_iter()
                    .rev()
                    .map(|entry| (entry, Some(index))),
            );
        }
    }
}

/// What differs between data formats when their trees become tokens.
pub trait DataRules {
    /// Leaf kinds whose text is split into words and punctuation, so that one
    /// changed word is not a changed string.
    fn is_text(&self, node: SyntaxNode) -> bool;

    /// Nodes that are one leaf (or one run of words) although they have children.
    fn is_opaque(&self, _node: SyntaxNode) -> bool {
        false
    }

    /// Text kinds that are a string's value, whose spaces inside a line are
    /// part of it, unlike prose and comments.
    fn is_string(&self, _kind: &str) -> bool {
        false
    }

    /// Text kinds whose quotes are not part of a key's name.
    fn is_quoted(&self, _kind: &str) -> bool {
        false
    }

    /// The part of a node that names its entity: a key, or a heading's text.
    fn name_child<'t>(&self, node: SyntaxNode<'t>) -> Option<SyntaxNode<'t>>;

    /// A one-line value, where separators are content.
    fn is_inline_value(&self, _node: SyntaxNode) -> bool {
        false
    }

    /// A token that only separates entities (outside an inline value);
    /// counting it would make adding a last entry change the one before it.
    fn is_separator(&self, _kind: &str) -> bool {
        false
    }
}

struct Collector<'r> {
    rules: &'r dyn DataRules,
    /// The arena has no rows and columns.
    lines: &'r LineIndex,
    leaves: Vec<Leaf>,
    errors: Vec<Range<usize>>,
    deferrable: &'r [Range<usize>],
    deferred: Vec<Deferred>,
    /// Whether the tree has an error anywhere, so that a subtree needs looking at.
    has_errors: bool,
    /// Inside a one-line JSON object or array, where commas are content.
    inline: bool,
}

/// `code_leaves` for a data format.
pub fn leaves_of(rules: &dyn DataRules, syntax: &Syntax, deferrable: &[Range<usize>]) -> Tokens {
    let mut collector = Collector {
        rules,
        lines: &LineIndex::new(syntax.source()),
        leaves: Vec::new(),
        errors: Vec::new(),
        deferrable,
        deferred: Vec::new(),
        has_errors: syntax.tree().root_node().has_error(),
        inline: false,
    };
    collector.walk(syntax.root(), false);
    Tokens {
        leaves: collector.leaves,
        errors: collector.errors,
        deferred: collector.deferred,
    }
}

/// `leaves` with those of `node`, the root of `deferred`, after them.
pub(crate) fn collect_deferred(
    rules: &dyn DataRules,
    lines: &LineIndex,
    node: SyntaxNode,
    deferred: &Deferred,
    leaves: Vec<Leaf>,
) -> Vec<Leaf> {
    let mut collector = Collector {
        rules,
        lines,
        leaves,
        errors: Vec::new(),
        deferrable: &[],
        deferred: Vec::new(),
        has_errors: false,
        inline: deferred.nesting.inline,
    };
    let (is_name, _) = deferred.context;
    collector.walk(node, is_name);
    collector.leaves
}

/// What `Collector::walk` does next.
enum Step<'s> {
    /// Walk the node, which is (part of) a name or not.
    Walk(SyntaxNode<'s>, bool),
    /// Text of a syntax error that lies in none of its children.
    ErrorText(Range<usize>),
    /// Leave a node: whether what is around it is inline.
    Leave(bool),
}

impl Collector<'_> {
    /// A loop with a stack of its own, not recursion: nested data can nest
    /// deeper than a worker thread's stack has room for.
    fn walk(&mut self, root: SyntaxNode, is_name: bool) {
        let mut pending = vec![Step::Walk(root, is_name)];
        while let Some(step) = pending.pop() {
            let (node, is_name) = match step {
                Step::Walk(node, is_name) => (node, is_name),
                Step::Leave(outer) => {
                    self.inline = outer;
                    continue;
                }
                Step::ErrorText(range) => {
                    push_words(
                        &mut self.leaves,
                        root.source(),
                        self.lines,
                        range,
                        false,
                        Spaces::Layout,
                    );
                    continue;
                }
            };
            if node.is_missing() || node.is_error() && !self.rules.is_opaque(node) {
                self.errors.push(node.byte_range());
            }
            if !node.has_children() || self.rules.is_opaque(node) {
                self.emit(node, is_name);
                continue;
            }
            if self.defers(node) {
                self.deferred.push(Deferred::new(
                    node,
                    self.leaves.len(),
                    (is_name, None),
                    Nesting::of_data(self.inline),
                ));
                continue;
            }
            let name = self.rules.name_child(node).map(SyntaxNode::id);
            pending.push(Step::Leave(self.inline));
            self.inline |= self.rules.is_inline_value(node);
            let before = pending.len();
            let mut covered = node.start_byte();
            for child in node.children() {
                if node.is_error() && covered < child.start_byte() {
                    pending.push(Step::ErrorText(covered..child.start_byte()));
                }
                covered = child.end_byte();
                pending.push(Step::Walk(child, is_name || Some(child.id()) == name));
            }
            if node.is_error() && covered < node.end_byte() {
                pending.push(Step::ErrorText(covered..node.end_byte()));
            }
            pending[before..].reverse();
        }
    }

    /// Whether to leave `node`, which has children that are walked, for later:
    /// it lies inside a deferrable range, holds no syntax error (every one is
    /// found now), and surely yields a leaf, so that the leaves on either side
    /// of it are not adjacent.
    fn defers(&self, node: SyntaxNode) -> bool {
        is_deferrable(self.deferrable, &node.byte_range())
            && !(self.has_errors && node.has_error())
            && self.yields_leaf(node)
    }

    /// Whether walking `node` gives at least one leaf, told by its first
    /// descendant that is not walked further.
    fn yields_leaf(&self, node: SyntaxNode) -> bool {
        let mut first = node;
        while !self.rules.is_opaque(first)
            && let Some(child) = first.children().next()
        {
            first = child;
        }
        let text = first.text();
        if self.rules.is_quoted(first.kind()) {
            // Its quotes are no leaves when it is a name.
            text.contains(char::is_alphanumeric)
        } else {
            !text.trim().is_empty() && !self.rules.is_separator(first.kind())
        }
    }

    fn emit(&mut self, node: SyntaxNode, is_name: bool) {
        let mut range = node.byte_range();
        if range.is_empty() && !node.is_missing() {
            return;
        }
        let kind = node.kind();
        if self.rules.is_separator(kind) && !self.inline {
            return;
        }
        if self.rules.is_text(node) {
            if is_name && self.rules.is_quoted(kind) {
                range = range.start + 1..range.end.saturating_sub(1).max(range.start + 1);
            }
            let spaces = if self.rules.is_string(kind) {
                Spaces::InLine
            } else {
                Spaces::Layout
            };
            push_words(
                &mut self.leaves,
                node.source(),
                self.lines,
                range,
                is_name,
                spaces,
            );
            return;
        }
        let quote = matches!(kind, "\"" | "'");
        self.leaves.push(Leaf {
            kind: LeafKind::Grammar(node.kind_id()),
            bytes: range,
            start: self.lines.point(node.start_byte()),
            end: self.lines.point(node.end_byte()),
            is_name: is_name && !quote,
            is_comment: false,
            weak: false,
            indent: 0,
            member: None,
        });
    }
}

/// Which runs of spaces in a text are part of its value, each a leaf.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Spaces {
    /// None: prose and comments.
    Layout,
    /// Those inside a line; at its start or end they are layout (a string's).
    InLine,
    /// Every one, a line's indentation too (a shell heredoc's).
    All,
}

/// Leaves for the words and punctuation of `range`, a text node of `source`,
/// and for the runs of spaces that `spaces` counts.
pub fn push_words(
    leaves: &mut Vec<Leaf>,
    source: &str,
    lines: &LineIndex,
    range: Range<usize>,
    is_name: bool,
    spaces: Spaces,
) {
    let Some(text) = source.get(range.clone()) else {
        return;
    };
    let mut found = Vec::new();
    let mut word_start: Option<usize> = None;
    let mut space_start: Option<usize> = None;
    // Spaces at the start or end of a line inside the text are its layout,
    // unless all count.
    let mut line_start = range.start == 0
        || source
            .get(..range.start)
            .is_some_and(|before| before.ends_with('\n'));
    let end = (text.len(), '\0');
    for (at, character) in text.char_indices().chain(std::iter::once(end)) {
        let in_word = character.is_alphanumeric() || character == '_';
        if let Some(start) = word_start.filter(|_| !in_word) {
            found.push((start..at, LeafKind::Word, false));
            word_start = None;
        }
        let line_break = matches!(character, '\n' | '\r');
        if character.is_whitespace() && !line_break {
            space_start.get_or_insert(at);
            continue;
        }
        if let Some(start) = space_start.take()
            && match spaces {
                Spaces::Layout => false,
                Spaces::InLine => !line_start && !line_break,
                Spaces::All => true,
            }
        {
            found.push((start..at, LeafKind::Space, true));
        }
        line_start = line_break;
        if (at, character) == end {
            break;
        }
        if in_word {
            word_start.get_or_insert(at);
        } else if !line_break {
            found.push((at..at + character.len_utf8(), LeafKind::Punctuation, true));
        }
    }
    for (relative, kind, weak) in found {
        let bytes = range.start + relative.start..range.start + relative.end;
        leaves.push(Leaf {
            kind,
            start: lines.point(bytes.start),
            end: lines.point(bytes.end),
            bytes,
            is_name,
            is_comment: false,
            weak,
            indent: 0,
            member: None,
        });
    }
}

/// The statements of `container`, trimmed of trailing whitespace.
pub fn statements(container: SyntaxNode<'_>) -> Vec<(Range<usize>, u16)> {
    named_children(container)
        .into_iter()
        .map(statement)
        .collect()
}

/// A statement's range, trimmed of trailing whitespace, and grammar kind.
pub fn statement(node: SyntaxNode) -> (Range<usize>, u16) {
    (trimmed(node.source(), node.byte_range()), node.kind_id())
}

/// The whitespace around an entity that is not content. An entity changed
/// only in its layout is formatting only.
#[derive(PartialEq, Eq, Debug)]
pub struct Layout<'a> {
    /// In front of it: blank lines and indentation, from the line break
    /// that ends the line above when the line break is not the line's own.
    pub lead: &'a str,
    /// After it on its line (spaces in front of its line break), when the
    /// line break is its own.
    pub trail: &'a str,
    /// The indentation of its closing line.
    pub closing_indent: &'a str,
}

/// The layout of the entity at `span` (see `Layout`). `owns_line_break`:
/// an entry's line break is its own, as in config; in prose it leads the
/// entry after it. `closing_indent`: the closing line's indentation counts.
pub fn layout<'a>(
    source: &'a str,
    span: &Range<usize>,
    closing_indent: bool,
    owns_line_break: bool,
) -> Layout<'a> {
    let before = source.get(..span.start).unwrap_or_default();
    let content_end = before.trim_end().len();
    // Spaces that end the line above are that line's.
    let line_break = before
        .get(content_end..)
        .and_then(|gap| gap.find('\n'))
        .map(|at| content_end + at)
        .filter(|_| content_end > 0);
    let lead_start = match line_break {
        Some(at) if owns_line_break => at + 1,
        Some(at) => at,
        None => content_end,
    };
    let after = source.get(span.end..).unwrap_or_default();
    // A separating comma stays out of the trail.
    let after = after.strip_prefix(',').unwrap_or(after);
    let trail = after
        .find('\n')
        .and_then(|at| after.get(..at))
        .filter(|line| owns_line_break && line.trim().is_empty())
        .unwrap_or_default();
    let body = source.get(span.clone()).unwrap_or_default();
    let last_line = body
        .rsplit_once('\n')
        .filter(|_| closing_indent)
        .map_or("", |(_, line)| line);
    Layout {
        lead: before.get(lead_start..).unwrap_or_default(),
        trail,
        closing_indent: last_line
            .get(..last_line.len() - last_line.trim_start().len())
            .unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::layout;

    #[test]
    fn spaces_ending_the_line_above_are_no_layout_of_the_entity() {
        let lead = |source: &str| {
            let start = source.find('y').expect("entity");
            layout(source, &(start..source.len()), false, false)
                .lead
                .to_owned()
        };
        assert_eq!(lead("x: 1  \ny: 2"), lead("x: 1\ny: 2"));
        assert_eq!(lead("x: 1 \n\ny: 2"), lead("x: 1\n\ny: 2"));
    }
}
