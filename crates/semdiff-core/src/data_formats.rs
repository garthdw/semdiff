//! What the data format plugins (JSON, YAML, Markdown, ferric content)
//! share: token rules, words in strings and prose, statements and layout.

#![cfg_attr(
    not(all(
        feature = "lang-json",
        feature = "lang-yaml",
        feature = "lang-markdown",
        feature = "lang-toml"
    )),
    allow(dead_code)
)]

use std::ops::Range;

use crate::extract::{LineIndex, trimmed};
use crate::syntax::{Syntax, SyntaxNode};
use crate::tokens::{Leaf, LeafKind};

pub(crate) fn named_children(node: SyntaxNode<'_>) -> Vec<SyntaxNode<'_>> {
    node.named_children().collect()
}

pub(crate) fn unquoted(text: &str) -> &str {
    let text = text.trim();
    ['"', '\'']
        .into_iter()
        .find_map(|quote| text.strip_prefix(quote)?.strip_suffix(quote))
        .unwrap_or(text)
}

/// The smallest node of one of `kinds` that starts `span`, past the comments
/// above it that the span takes in, and spans at least the rest of it.
pub(crate) fn entity_node<'s>(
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

/// What differs between data formats when their trees become tokens.
pub(crate) trait DataRules {
    /// Leaf kinds whose text is split into words and punctuation, so that one
    /// changed word is not a changed string.
    fn is_text(&self, node: SyntaxNode) -> bool;

    /// Nodes that are one leaf (or one run of words) although they have children.
    fn is_opaque(&self, _node: SyntaxNode, _source: &str) -> bool {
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
    fn is_inline_value(&self, _node: SyntaxNode, _source: &str) -> bool {
        false
    }

    /// A token that only separates entities (outside an inline value);
    /// counting it would make adding a last entry change the one before it.
    fn is_separator(&self, _kind: &str) -> bool {
        false
    }
}

struct Collector<'s, R: ?Sized> {
    rules: &'s R,
    source: &'s str,
    /// The arena has no rows and columns.
    lines: LineIndex,
    leaves: Vec<Leaf>,
    errors: Vec<Range<usize>>,
    /// Inside a one-line JSON object or array, where commas are content.
    inline: bool,
}

/// Leaf tokens in document order, and the byte ranges of syntax errors.
pub(crate) fn leaves_of<R: DataRules + ?Sized>(
    rules: &R,
    syntax: &Syntax,
    source: &str,
) -> (Vec<Leaf>, Vec<Range<usize>>) {
    let mut collector = Collector {
        rules,
        source,
        lines: LineIndex::new(source),
        leaves: Vec::new(),
        errors: Vec::new(),
        inline: false,
    };
    if let Some(root) = syntax.root() {
        collector.walk(root, false);
    }
    (collector.leaves, collector.errors)
}

impl<R: DataRules + ?Sized> Collector<'_, R> {
    fn walk(&mut self, node: SyntaxNode, is_name: bool) {
        if node.is_error() || node.is_missing() {
            self.errors.push(node.byte_range());
        }
        if !node.has_children() || self.rules.is_opaque(node, self.source) {
            self.emit(node, is_name);
            return;
        }
        let name = self.rules.name_child(node).map(SyntaxNode::id);
        let outer = self.inline;
        self.inline |= self.rules.is_inline_value(node, self.source);
        for child in node.children() {
            self.walk(child, is_name || Some(child.id()) == name);
        }
        self.inline = outer;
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
            push_words(
                &mut self.leaves,
                self.source,
                &self.lines,
                range,
                is_name,
                self.rules.is_string(kind),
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
            weak: false,
            indent: 0,
            member: None,
        });
    }
}

/// Leaves for the words and punctuation of `range`, a text node of `source`.
/// `spaces`: the text is a string's, whose spaces inside a line are part of
/// its value, so each run of them is a leaf too.
pub(crate) fn push_words(
    leaves: &mut Vec<Leaf>,
    source: &str,
    lines: &LineIndex,
    range: Range<usize>,
    is_name: bool,
    spaces: bool,
) {
    let Some(text) = source.get(range.clone()) else {
        return;
    };
    let mut found = Vec::new();
    let mut word_start: Option<usize> = None;
    let mut space_start: Option<usize> = None;
    // Spaces at the start or end of a line inside the text are its layout.
    let mut line_start = range.start == 0
        || source
            .get(..range.start)
            .is_some_and(|before| before.ends_with('\n'));
    let end = (text.len(), '\0');
    for (at, character) in text.char_indices().chain(std::iter::once(end)) {
        let in_word = character.is_alphanumeric() || character == '_';
        if let Some(start) = word_start.filter(|_| !in_word) {
            found.push((start..at, LeafKind::Named("word"), false));
            word_start = None;
        }
        let line_break = matches!(character, '\n' | '\r');
        if character.is_whitespace() && !line_break {
            space_start.get_or_insert(at);
            continue;
        }
        if let Some(start) = space_start.take()
            && spaces
            && !line_start
            && !line_break
        {
            found.push((start..at, LeafKind::Named("space"), true));
        }
        line_start = line_break;
        if (at, character) == end {
            break;
        }
        if in_word {
            word_start.get_or_insert(at);
        } else if !line_break {
            found.push((
                at..at + character.len_utf8(),
                LeafKind::Named("punct"),
                true,
            ));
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
            weak,
            indent: 0,
            member: None,
        });
    }
}

/// The statements of `container`, trimmed of trailing whitespace.
pub(crate) fn statements(container: SyntaxNode<'_>, source: &str) -> Vec<(Range<usize>, u16)> {
    named_children(container)
        .into_iter()
        .map(|child| statement(child, source))
        .collect()
}

/// A statement's range, trimmed of trailing whitespace, and grammar kind.
pub(crate) fn statement(node: SyntaxNode, source: &str) -> (Range<usize>, u16) {
    (trimmed(source, node.byte_range()), node.kind_id())
}

/// The whitespace around an entity that is not content. An entity changed
/// only in its layout is formatting only.
#[derive(PartialEq, Eq, Debug)]
pub(crate) struct Layout<'a> {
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
pub(crate) fn layout<'a>(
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

#[cfg(test)]
pub(crate) mod test_support {
    use crate::extract::Entity;
    use crate::languages::LanguagePlugin;
    use crate::syntax::Syntax;
    use crate::tokens::parse_tree;

    pub fn entities(language: &dyn LanguagePlugin, path: &str, source: &str) -> Vec<Entity> {
        let syntax = Syntax::new(
            parse_tree(language, source).expect("parse"),
            language.grammar(),
        );
        language
            .extract_entities(path, &syntax, source)
            .expect("entities")
    }

    pub fn breadcrumbs(language: &dyn LanguagePlugin, path: &str, source: &str) -> Vec<String> {
        let entities = entities(language, path, source);
        entities
            .iter()
            .map(|entity| {
                let mut names = vec![entity.name.as_str()];
                let mut parent = entity.parent;
                while let Some(index) = parent {
                    let Some(ancestor) = entities.get(index) else {
                        break;
                    };
                    names.push(&ancestor.name);
                    parent = ancestor.parent;
                }
                names.reverse();
                names.join(" > ")
            })
            .collect()
    }

    pub fn tokens(language: &dyn LanguagePlugin, source: &str) -> Vec<String> {
        let syntax = Syntax::new(
            parse_tree(language, source).expect("parse"),
            language.grammar(),
        );
        let (leaves, _) = language.leaves(&syntax, source);
        leaves
            .iter()
            .filter_map(|leaf| source.get(leaf.bytes.clone()))
            .map(str::to_owned)
            .collect()
    }
}
