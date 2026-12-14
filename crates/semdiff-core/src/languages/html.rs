//! HTML. An entity is an element that can be named: one with an `id`, a
//! landmark or a custom element.

use std::ops::Range;
use std::sync::LazyLock;

use tree_sitter::Language as Grammar;

use super::{Body, Comments, LanguagePlugin};
use crate::data_formats::entity_node;
use crate::extract::{Entity, Extractor, Found, LineIndex, Name, trimmed};
use crate::syntax::{Syntax, SyntaxNode as Node};
use crate::tokens::{self, Leaf, LeafKind};

pub(super) static PLUGINS: &[&dyn LanguagePlugin] = &[&Html];

struct Html;

static GRAMMAR: LazyLock<Grammar> = LazyLock::new(|| tree_sitter_html::LANGUAGE.into());

const ELEMENT_KINDS: &[&str] = &["element", "script_element", "style_element"];

/// Elements that are entities without an `id`.
const LANDMARKS: &[&str] = &[
    "head", "header", "nav", "main", "aside", "footer", "section", "article", "form", "dialog",
    "template", "search",
];

/// Landmarks a page can have several of, which a label tells apart.
const LABELLED: &[&str] = &["section", "article", "aside", "nav", "form", "dialog"];

const HEADINGS: &[&str] = &["h1", "h2", "h3", "h4", "h5", "h6"];

/// Elements that an `id` does not make an entity: those around the whole
/// page, and those that are part of a text or a form rather than a block that
/// holds others. Headings are too, see `HEADINGS`.
const NEVER_ENTITIES: &[&str] = &[
    "html", "body", "p", "a", "abbr", "area", "b", "base", "bdi", "bdo", "br", "button", "cite",
    "code", "col", "data", "dfn", "em", "embed", "g", "hr", "i", "img", "input", "kbd", "label",
    "link", "mark", "meta", "meter", "option", "output", "path", "progress", "q", "s", "samp",
    "select", "small", "source", "span", "strong", "sub", "sup", "symbol", "textarea", "time",
    "track", "u", "var", "wbr",
];

/// Elements next to which whitespace has no effect on the page: those that
/// browsers lay out as blocks or do not show. Any other element, a custom one
/// too, can sit in a line of text.
const BLOCKS: &[&str] = &[
    "address",
    "article",
    "aside",
    "base",
    "blockquote",
    "body",
    "br",
    "caption",
    "center",
    "col",
    "colgroup",
    "dd",
    "details",
    "dialog",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hgroup",
    "hr",
    "html",
    "legend",
    "li",
    "link",
    "main",
    "menu",
    "meta",
    "nav",
    "noframes",
    "ol",
    "optgroup",
    "option",
    "p",
    "pre",
    "search",
    "section",
    "style",
    "summary",
    "table",
    "tbody",
    "td",
    "template",
    "tfoot",
    "th",
    "thead",
    "title",
    "tr",
    "ul",
];

/// Elements that sit in a line of text like one character, so that whitespace
/// counts around them and not at the edges inside them.
const INLINE_BLOCKS: &[&str] = &["button", "meter", "progress", "select"];

/// Elements whose whitespace is content.
const PREFORMATTED: &[&str] = &["pre", "textarea"];

/// Attributes whose value is a list or style sheet, where whitespace only
/// separates.
const SPACED_ATTRIBUTES: &[&str] = &["class", "style", "rel", "sizes", "srcset"];

impl LanguagePlugin for Html {
    fn name(&self) -> &'static str {
        "html"
    }

    fn label(&self) -> &'static str {
        "HTML"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["html", "htm"]
    }

    fn grammar(&self) -> &'static Grammar {
        &GRAMMAR
    }

    fn extract_entities(&self, path: &str, syntax: &Syntax, source: &str) -> Option<Vec<Entity>> {
        // `comments_above` finds the comments: by its text, the end of a
        // line such as `</div> <!-- /.page -->` would be one.
        let mut extractor = Extractor::code(path, source, None);
        extractor.walk(syntax.root()?, |node| {
            let Naming { name, nodes } = naming(node, source)?;
            Some(Found {
                start: comments_above(node, source),
                end: Some(trimmed(source, node.byte_range()).end),
                nested: node.named_children().collect(),
                ..Found::new(
                    "element",
                    Name::Composed {
                        text: name,
                        excluded: nodes,
                    },
                    &[],
                )
            })
        });
        Some(extractor.finish())
    }

    fn comments(&self) -> Comments {
        Comments {
            line: "<!--",
            inner_doc: None,
            block: Some(("<!--", "-->")),
            block_level: None,
        }
    }

    fn module_name(&self) -> &'static str {
        "page"
    }

    fn written_name<'n>(&self, name: &'n str) -> &'n str {
        let label = name.strip_suffix('"').and_then(|name| name.split_once('"'));
        label
            .or_else(|| name.split_once('#'))
            .map_or(name, |(_, written)| written)
    }

    /// The `<` of a tag opens a block when the element has an end tag: void
    /// elements and those that end where the next begins have none.
    fn leaf_kind(&self, node: Node) -> LeafKind {
        let tag = node.parent();
        let is_closed = |tag: Node| {
            tag.parent()
                .is_some_and(|element| element.children().any(|child| child.kind() == "end_tag"))
        };
        match (node.kind(), tag.map(Node::kind)) {
            ("<", Some("start_tag")) if tag.is_some_and(is_closed) => {
                LeafKind::Named(tokens::OPENING)
            }
            ("<", Some("start_tag" | "self_closing_tag")) => LeafKind::Named(tokens::LONE),
            ("</", Some("end_tag")) => LeafKind::Named(tokens::CLOSING),
            _ => LeafKind::Grammar(node.kind_id()),
        }
    }

    fn has_consumers(&self) -> bool {
        false
    }

    fn wraps_entities(&self) -> bool {
        true
    }

    fn tag_kinds(&self) -> Option<[&'static str; 2]> {
        Some(["start_tag", "end_tag"])
    }

    /// The grammar has no node for the whitespace between two nodes, nor for
    /// the edges of a text.
    fn leaves(&self, syntax: &Syntax, source: &str) -> (Vec<Leaf>, Vec<Range<usize>>) {
        let (leaves, errors) = tokens::code_leaves(self, syntax, source);
        let mut leaves = match syntax.root() {
            Some(root) => with_whitespace(leaves, root, source),
            None => leaves,
        };
        let mut names: Vec<Range<usize>> = syntax
            .nodes()
            .filter_map(|node| naming(node, source))
            .flat_map(|naming| naming.nodes)
            .map(Node::byte_range)
            .collect();
        names.sort_unstable_by_key(|name| name.start);
        for leaf in &mut leaves {
            let before = names.partition_point(|name| name.start <= leaf.bytes.start);
            leaf.is_name = before
                .checked_sub(1)
                .and_then(|at| names.get(at))
                .is_some_and(|name| leaf.bytes.end <= name.end);
        }
        (leaves, errors)
    }

    fn words(&self, node: Node, _source: &str) -> Option<Range<usize>> {
        matches!(node.kind(), "text" | "attribute_value").then(|| node.byte_range())
    }

    fn string_text_kinds(&self) -> &'static [&'static str] {
        &["raw_text"]
    }

    /// The type of a doctype (`html`) has no node.
    fn text_gap_kinds(&self) -> &'static [&'static str] {
        &["doctype"]
    }

    /// The attributes of a tag. The first of two with the same name wins, and
    /// template code between them (`{% if a %}hidden{% endif %}`) reads as
    /// attributes whose order is everything.
    fn unordered_members(&self, node: Node, source: &str) -> Vec<usize> {
        if !matches!(node.kind(), "start_tag" | "self_closing_tag") {
            return Vec::new();
        }
        let attributes: Vec<Node> = attributes(node).collect();
        let mut names: Vec<String> = attributes
            .iter()
            .filter_map(|attribute| Some(text(attribute.named_child(0)?, source).to_lowercase()))
            .collect();
        let has_template = names
            .iter()
            .any(|name| name.contains(['{', '}', '%', '<', '"', '\'']));
        names.sort_unstable();
        names.dedup();
        if has_template || names.len() < attributes.len() || attributes.len() < 2 {
            return Vec::new();
        }
        attributes.into_iter().map(Node::id).collect()
    }

    fn file_body(&self, syntax: &Syntax, source: &str) -> Body {
        let mut statements = Vec::new();
        if let Some(root) = syntax.root() {
            push_statements(root.named_children().collect(), source, &mut statements);
        }
        Body {
            collection: None,
            head_end: 0,
            statements,
        }
    }

    fn declaration_body(&self, syntax: &Syntax, span: &Range<usize>, source: &str) -> Option<Body> {
        let content = content_on_own_lines(entity_node(syntax, span, &["element"])?, source)?;
        let mut statements = Vec::new();
        push_statements(content.nodes, source, &mut statements);
        Some(Body {
            collection: None,
            head_end: content.opening.end_byte(),
            statements,
        })
    }
}

fn text<'s>(node: Node, source: &'s str) -> &'s str {
    source.get(node.byte_range()).unwrap_or_default()
}

fn start_tag(element: Node<'_>) -> Option<Node<'_>> {
    if !ELEMENT_KINDS.contains(&element.kind()) {
        return None;
    }
    element
        .children()
        .next()
        .filter(|tag| matches!(tag.kind(), "start_tag" | "self_closing_tag"))
}

/// The lower-case name of a start or end tag.
fn tag_name(tag: Node, source: &str) -> Option<String> {
    Some(text(tag.named_children().next()?, source).to_lowercase())
}

fn attributes(tag: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    tag.named_children()
        .filter(|child| child.kind() == "attribute")
}

/// The value of the attribute `name`, when it has one that is no template
/// code.
fn attribute_value<'t>(tag: Node<'t>, name: &str, source: &str) -> Option<Node<'t>> {
    let value = attributes(tag)
        .find(|attribute| {
            attribute
                .named_child(0)
                .is_some_and(|key| text(key, source).eq_ignore_ascii_case(name))
        })?
        .named_child(1)?;
    let value = match value.kind() {
        "quoted_attribute_value" => value.named_child(0)?,
        _ => value,
    };
    let written = text(value, source);
    (!written.trim().is_empty() && !has_template_code(written)).then_some(value)
}

/// Whether `text` holds a tag of a template language (`{{ … }}`, `{% … %}`,
/// `<%= … %>`).
fn has_template_code(text: &str) -> bool {
    text.contains(['{', '<'])
}

/// What names an element that is an entity, and the nodes that say it.
struct Naming<'t> {
    name: String,
    nodes: Vec<Node<'t>>,
}

fn naming<'t>(element: Node<'t>, source: &str) -> Option<Naming<'t>> {
    let tag = start_tag(element)?;
    let tag_name = tag_name(tag, source)?;
    let can_have_id = !NEVER_ENTITIES.contains(&&*tag_name) && !HEADINGS.contains(&&*tag_name);
    if let Some(id) = attribute_value(tag, "id", source).filter(|_| can_have_id) {
        return Some(Naming {
            name: format!("{tag_name}#{}", text(id, source).trim()),
            nodes: vec![id],
        });
    }
    if !LANDMARKS.contains(&&*tag_name) && !tag_name.contains('-') {
        return None;
    }
    let label = LABELLED
        .contains(&&*tag_name)
        .then(|| label(element, tag, source))
        .flatten();
    Some(match label {
        Some((label, nodes)) => Naming {
            name: format!("{tag_name} \"{label}\""),
            nodes,
        },
        None => Naming {
            name: tag_name,
            nodes: Vec::new(),
        },
    })
}

/// The label of a landmark: its `aria-label`, else the text of its own
/// heading.
fn label<'t>(element: Node<'t>, tag: Node<'t>, source: &str) -> Option<(String, Vec<Node<'t>>)> {
    let nodes = if let Some(value) = attribute_value(tag, "aria-label", source) {
        vec![value]
    } else {
        let heading = element.named_children().find(|child| {
            start_tag(*child)
                .and_then(|tag| tag_name(tag, source))
                .is_some_and(|name| HEADINGS.contains(&&*name))
        })?;
        let mut nodes = Vec::new();
        collect_text(heading, &mut nodes);
        nodes
    };
    let label = nodes
        .iter()
        .flat_map(|node| text(*node, source).split_whitespace())
        .collect::<Vec<_>>()
        .join(" ");
    (!label.is_empty() && !has_template_code(&label)).then_some((label, nodes))
}

fn collect_text<'t>(node: Node<'t>, found: &mut Vec<Node<'t>>) {
    if matches!(node.kind(), "text" | "entity") {
        found.push(node);
    }
    for child in node.named_children() {
        collect_text(child, found);
    }
}

/// Where the comments directly above `node` start, when each has lines of its
/// own and no blank line follows it.
fn comments_above(node: Node, source: &str) -> Option<usize> {
    let mut start = None;
    let mut below = node;
    while let Some(comment) = below.prev_sibling().filter(|node| {
        let line = source.get(..node.start_byte()).unwrap_or_default();
        let indent = line.rsplit('\n').next().unwrap_or_default();
        node.kind() == "comment"
            && indent.trim().is_empty()
            && gap_between(*node, below, source).matches('\n').count() == 1
    }) {
        start = Some(comment.start_byte());
        below = comment;
    }
    start
}

/// The whitespace between two nodes; one without an end tag takes in what is
/// after its content.
fn gap_between<'s>(before: Node, after: Node, source: &'s str) -> &'s str {
    source
        .get(trimmed(source, before.byte_range()).end..after.start_byte())
        .unwrap_or_default()
}

/// An element whose tags are on lines of their own.
struct Content<'t> {
    opening: Node<'t>,
    nodes: Vec<Node<'t>>,
    closing: Option<Node<'t>>,
}

fn content_on_own_lines<'t>(element: Node<'t>, source: &str) -> Option<Content<'t>> {
    let mut children = element.named_children();
    let opening = children.next().filter(|tag| tag.kind() == "start_tag")?;
    if PREFORMATTED.contains(&&*tag_name(opening, source)?) {
        return None;
    }
    let mut nodes: Vec<Node> = children.collect();
    let closing = nodes.pop_if(|last| last.kind() == "end_tag");
    let breaks = |before, after| gap_between(before, after, source).contains('\n');
    let first = nodes.first().copied().or(closing)?;
    let last = nodes.last().copied().unwrap_or(opening);
    (breaks(opening, first) && closing.is_none_or(|closing| breaks(last, closing))).then_some(
        Content {
            opening,
            nodes,
            closing,
        },
    )
}

/// The smallest pieces of `nodes` that have lines of their own: nodes that
/// share a line are one, and an element around others, or with room for
/// them, gives its tags and what is between them.
fn push_statements(nodes: Vec<Node>, source: &str, statements: &mut Vec<(Range<usize>, u16)>) {
    let runs = nodes.chunk_by(|before, after| !gap_between(*before, *after, source).contains('\n'));
    for run in runs {
        let (Some(first), Some(last)) = (run.first(), run.last()) else {
            continue;
        };
        let holds_elements = |nodes: &[Node]| nodes.iter().any(|node| start_tag(*node).is_some());
        let opened = (run.len() == 1 && first.kind() == "element")
            .then(|| content_on_own_lines(*first, source))
            .flatten()
            .filter(|content| content.nodes.is_empty() || holds_elements(&content.nodes));
        match opened {
            Some(content) => {
                let opening = content.opening;
                // A tag that nothing closes is no pair (see `tag_kinds`).
                let kind = content
                    .closing
                    .map_or(first.kind_id(), |_| opening.kind_id());
                statements.push((opening.byte_range(), kind));
                push_statements(content.nodes, source, statements);
                statements.extend(
                    content
                        .closing
                        .map(|closing| (closing.byte_range(), closing.kind_id())),
                );
            }
            None => statements.push((
                trimmed(source, first.start_byte()..last.end_byte()),
                first.kind_id(),
            )),
        }
    }
}

/// A part of the page: a tag, a text, a comment.
struct Piece {
    bytes: Range<usize>,
    /// Whether whitespace in front of it and behind it has no effect, as
    /// next to the tag of a block.
    is_block: [bool; 2],
    /// Markup, whose own whitespace is layout (outside attribute values).
    is_markup: bool,
}

#[derive(Default)]
struct Page {
    /// In document order, with nothing but whitespace between them.
    pieces: Vec<Piece>,
    /// Texts and attribute values, where spaces are content but how many
    /// there are is not.
    texts: Vec<Range<usize>>,
    /// The content of elements whose whitespace is all content.
    preformatted: Vec<Range<usize>>,
}

/// What a run of whitespace is to the page.
enum Whitespace {
    Layout,
    /// It separates two things in a line of text.
    Separator,
    /// All of it is content, from this byte on.
    Content(usize),
}

impl Page {
    fn collect(&mut self, node: Node, source: &str) {
        let is_tag = matches!(
            node.kind(),
            "start_tag" | "self_closing_tag" | "end_tag" | "erroneous_end_tag"
        );
        if node.has_children() && !is_tag && !matches!(node.kind(), "doctype" | "ERROR") {
            let preformatted = start_tag(node).filter(|tag| {
                tag_name(*tag, source).is_some_and(|name| PREFORMATTED.contains(&&*name))
            });
            if let Some(tag) = preformatted {
                let end = node
                    .children()
                    .find(|child| child.kind() == "end_tag")
                    .map_or(node.end_byte(), Node::start_byte);
                // HTML drops a line break right after the start tag.
                let content = source.get(tag.end_byte()..end).unwrap_or_default();
                let dropped = content
                    .find('\n')
                    .filter(|&at| {
                        content
                            .get(..at)
                            .is_some_and(|line| line.trim_end_matches('\r').is_empty())
                    })
                    .map_or(0, |at| at + 1);
                self.preformatted.push(tag.end_byte() + dropped..end);
            }
            for child in node.children() {
                self.collect(child, source);
            }
            return;
        }
        if node.kind() == "text" {
            self.texts.push(node.byte_range());
        }
        for attribute in attributes(node) {
            let is_spaced = attribute.named_child(0).is_some_and(|name| {
                SPACED_ATTRIBUTES.contains(&&*text(name, source).to_lowercase())
            });
            if let Some(value) = attribute.named_child(1).filter(|_| !is_spaced) {
                self.texts.push(value.byte_range());
            }
        }
        self.pieces.push(Piece {
            bytes: node.byte_range(),
            is_block: match tag_name(node, source).filter(|_| is_tag) {
                Some(name) if INLINE_BLOCKS.contains(&&*name) => {
                    [node.kind() == "end_tag", node.kind() == "start_tag"]
                }
                name => {
                    let is_block = node.kind() == "doctype"
                        || name.is_some_and(|name| BLOCKS.contains(&&*name));
                    [is_block, is_block]
                }
            },
            is_markup: is_tag || matches!(node.kind(), "doctype" | "comment"),
        });
    }

    /// What the whitespace `gap` is. `between_words`: two words need a space
    /// between them, so it says nothing that they do not.
    fn whitespace(&self, gap: &Range<usize>, between_words: bool) -> Whitespace {
        let next = self
            .pieces
            .partition_point(|piece| piece.bytes.start < gap.start);
        let Some(piece) = next.checked_sub(1).and_then(|at| self.pieces.get(at)) else {
            return Whitespace::Layout;
        };
        let inside = piece.bytes.end > gap.start;
        let content = self
            .preformatted
            .iter()
            .find(|content| content.start < gap.end && gap.start < content.end);
        if let Some(content) = content.filter(|_| !(inside && piece.is_markup)) {
            return Whitespace::Content(gap.start.max(content.start));
        }
        let separates = if inside {
            !between_words && holds(&self.texts, gap)
        } else {
            !piece.is_block[1] && self.pieces.get(next).is_some_and(|next| !next.is_block[0])
        };
        if separates {
            Whitespace::Separator
        } else {
            Whitespace::Layout
        }
    }
}

/// Whether one of the sorted, disjoint `ranges` holds `inner`.
fn holds(ranges: &[Range<usize>], inner: &Range<usize>) -> bool {
    ranges
        .partition_point(|range| range.start <= inner.start)
        .checked_sub(1)
        .and_then(|at| ranges.get(at))
        .is_some_and(|range| inner.end <= range.end)
}

/// `leaves` with one for each run of whitespace between them that shows on
/// the page: between two things in a line of text, where the amount does not
/// matter, and each space and line break in `<pre>`.
fn with_whitespace(leaves: Vec<Leaf>, root: Node, source: &str) -> Vec<Leaf> {
    let mut page = Page::default();
    page.collect(root, source);
    let lines = LineIndex::new(source);
    let mut all: Vec<Leaf> = Vec::with_capacity(leaves.len());
    let push = |all: &mut Vec<Leaf>, kind, bytes: Range<usize>, member| {
        let start = lines.point(bytes.start);
        all.push(Leaf {
            kind: LeafKind::Named(kind),
            start,
            // A line break ends its line.
            end: tree_sitter::Point::new(start.row, start.column + bytes.len()),
            bytes,
            is_name: false,
            weak: kind != "line_break",
            indent: 0,
            member,
        });
    };
    let is_word = |leaf: &Leaf| leaf.kind == LeafKind::Named("word");
    for leaf in leaves {
        let gap = all.last().map_or(0, |last| last.bytes.end)..leaf.bytes.start;
        let written = source.get(gap.clone()).unwrap_or_default();
        let between_words = is_word(&leaf) && all.last().is_some_and(is_word);
        // An empty gap, or text that the grammar gives no node.
        let whitespace = if written.trim().is_empty() && !written.is_empty() {
            page.whitespace(&gap, between_words)
        } else {
            Whitespace::Layout
        };
        let member = all
            .last()
            .and_then(|last| last.member)
            .filter(|member| leaf.member == Some(*member));
        match whitespace {
            Whitespace::Layout => {}
            // Its last space, so that it sits on the line of what it is in
            // front of: a line added below leaves the one above alone.
            Whitespace::Separator => {
                let space = usize::from(written.ends_with([' ', '\t']));
                push(
                    &mut all,
                    tokens::SEPARATOR,
                    gap.end - space..gap.end,
                    member,
                );
            }
            Whitespace::Content(mut at) => {
                let content = source.get(at..gap.end).unwrap_or_default();
                for line in content.split_inclusive('\n') {
                    let spaces = line.trim_end_matches(['\r', '\n']).len();
                    if spaces > 0 {
                        push(&mut all, "space", at..at + spaces, member);
                    }
                    at += line.len();
                    if line.ends_with('\n') {
                        push(&mut all, "line_break", at - 1..at, member);
                    }
                }
            }
        }
        all.push(leaf);
    }
    all
}

#[cfg(test)]
mod tests {
    use crate::extract::{Entity, scope};
    use crate::languages::{LanguagePlugin, Languages, statement_kind_names};
    use crate::syntax::Syntax;
    use crate::tokens::{self, LeafKind, parse_tree};

    use super::Html;

    fn extract(source: &str) -> Vec<Entity> {
        Languages::default()
            .extract_entities("page.html", source)
            .expect("entities")
    }

    fn syntax(source: &str) -> Syntax {
        Syntax::new(parse_tree(&Html, source).expect("tree"), Html.grammar())
    }

    /// The path of every entity.
    fn paths(source: &str) -> Vec<String> {
        let entities = extract(source);
        (0..entities.len())
            .map(|index| {
                scope(&entities, index)
                    .into_iter()
                    .map(|(_, name)| name)
                    .chain([entities[index].name.as_str()])
                    .collect::<Vec<_>>()
                    .join(" > ")
            })
            .collect()
    }

    /// Each token, whitespace that shows on the page as `·`, all of it in
    /// preformatted text as written.
    fn tokens(source: &str) -> Vec<String> {
        Html.leaves(&syntax(source), source)
            .0
            .into_iter()
            .map(|leaf| match leaf.kind {
                LeafKind::Named(kind) if kind == tokens::SEPARATOR => "·".to_owned(),
                _ => source[leaf.bytes].to_owned(),
            })
            .collect()
    }

    fn statements(source: &str, body: super::Body) -> Vec<(String, &'static str)> {
        let names = statement_kind_names(Html.grammar(), &body);
        let texts = body
            .statements
            .iter()
            .map(|(range, _)| source[range.clone()].to_owned());
        texts.zip(names).collect()
    }

    #[test]
    fn blocks_with_an_id_landmarks_and_custom_elements_are_entities() {
        let source = r#"<!DOCTYPE html>
<html id="page">
<head><title>Shop</title></head>
<body>
<header><h1 id="top">Shop</h1></header>
<MAIN>
  <div id="offers"><p id="first">Tea</p><input id="amount"><img id="cup"></div>
  <div class="plain"><ul id="list"><li>Tea</li></ul></div>
  <tea-cup size="2"></tea-cup>
</MAIN>
</body>
</html>
"#;
        assert_eq!(
            paths(source),
            [
                "head",
                "header",
                "main",
                "main > div#offers",
                "main > ul#list",
                "main > tea-cup",
            ]
        );
    }

    #[test]
    fn landmarks_are_told_apart_by_their_label_or_own_heading() {
        let source = r#"<section><h2>Opening <em>hours</em></h2></section>
<section aria-label="Offers"><h2>Cheap tea</h2></section>
<section id="tea" aria-label="Tea"></section>
<section><div><h2>Not its own</h2></div></section>
<footer aria-label="Links"></footer>
"#;
        assert_eq!(
            paths(source),
            [
                "section \"Opening hours\"",
                "section \"Offers\"",
                "section#tea",
                "section",
                "footer",
            ]
        );
    }

    #[test]
    fn template_code_names_nothing() {
        let source = r#"<div id="order-{{ order.id }}"></div>
<section id="{% url 'a' %}"><h2>{{ title }}</h2></section>
<nav aria-label="<%= label %>"></nav>
<div id=" "></div>
"#;
        assert_eq!(paths(source), ["section", "nav"]);
    }

    #[test]
    fn comments_directly_above_belong_to_the_element() {
        let source = r"<!-- apart -->

<!-- one -->
<!-- two -->
<main></main> <!-- end -->
<footer></footer>
";
        let starts: Vec<_> = extract(source)
            .into_iter()
            .map(|entity| source[entity.span.start_byte..entity.span.end_byte].to_owned())
            .collect();
        assert_eq!(
            starts,
            [
                "<!-- one -->\n<!-- two -->\n<main></main>",
                "<footer></footer>"
            ]
        );
    }

    #[test]
    fn an_element_without_an_end_tag_stops_at_its_content() {
        let source = "<ul id=list>\n  <li>Tea\n  <li>Coffee\n</ul>\n";
        let span = 0..source.trim_end().len();
        let body = Html
            .declaration_body(&syntax(source), &span, source)
            .expect("body");
        assert_eq!(
            statements(source, body),
            [
                ("<li>Tea".to_owned(), "element"),
                ("<li>Coffee".to_owned(), "element"),
            ]
        );
    }

    #[test]
    fn a_body_is_the_smallest_elements_on_their_own_lines() {
        let source = r#"<div id="menu">
  <ul>
    <li><a href="/">Home</a></li>
    <li>
      Tea <b>green</b>
    </li>
  </ul>
  <b>One</b> <i>line</i>
</div>"#;
        let body = Html
            .declaration_body(&syntax(source), &(0..source.len()), source)
            .expect("body");
        assert_eq!(
            statements(source, body),
            [
                ("<ul>".to_owned(), "start_tag"),
                ("<li><a href=\"/\">Home</a></li>".to_owned(), "element"),
                ("<li>".to_owned(), "start_tag"),
                ("Tea <b>green</b>".to_owned(), "text"),
                ("</li>".to_owned(), "end_tag"),
                ("</ul>".to_owned(), "end_tag"),
                ("<b>One</b> <i>line</i>".to_owned(), "element"),
            ]
        );
    }

    #[test]
    fn an_element_on_one_line_or_preformatted_has_no_body() {
        for source in [
            "<div id=\"a\"><p>Tea</p></div>",
            "<pre id=\"a\">\nTea\n</pre>",
            "<div id=\"a\"></div>",
        ] {
            let body = Html.declaration_body(&syntax(source), &(0..source.len()), source);
            assert!(body.is_none(), "{source}");
        }
    }

    #[test]
    fn whitespace_counts_between_inline_elements_only() {
        let with_space = |source: &str| tokens(source).contains(&"·".to_owned());
        for source in [
            "<b>a</b> <i>b</i>",
            "<b>a</b>\n<i>b</i>",
            "a <b>b</b>",
            "<b>a </b>b",
            "<button>a</button> <button>b</button>",
            "<my-icon></my-icon> a",
            "<p>10 %</p>",
            "<p title=\"10 %\"></p>",
        ] {
            assert!(with_space(source), "{source}");
        }
        for source in [
            "<div> a </div>",
            "<p>a</p>\n<p>b</p>",
            "a <br> b",
            "<b>a</b><i>b</i>",
            "<ul> <li>a</li> </ul>",
            "<button> a </button>",
            "<p>two words</p>",
            "<p   class=\"a\"\n  id=\"b\" ></p>",
            "<p class=\"a-b  c-d\"></p>",
        ] {
            assert!(!with_space(source), "{source}");
        }
    }

    #[test]
    fn all_whitespace_of_preformatted_text_is_content() {
        assert_eq!(
            tokens("<pre>\n  a  b\n c\n</pre>"),
            [
                "<", "pre", ">", "  ", "a", "  ", "b", "\n", " ", "c", "\n", "</", "pre", ">"
            ]
        );
        assert!(tokens("<textarea> a</textarea>").contains(&" ".to_owned()));
    }

    /// The tags whose attributes have no order.
    fn unordered(source: &str) -> usize {
        syntax(source)
            .nodes()
            .filter(|node| !Html.unordered_members(*node, source).is_empty())
            .count()
    }

    #[test]
    fn attributes_have_no_order_unless_one_repeats_or_is_template_code() {
        for source in [
            "<p id=\"a\" hidden>",
            "<img src=\"{{ a }}\" alt=\"{% b %}\">",
        ] {
            assert_eq!(unordered(source), 1, "{source}");
        }
        for source in [
            "<p hidden>",
            "<p class=\"a\" CLASS=\"b\" id=\"c\">",
            "<p {{ attrs }} class=\"a\">",
            "<p {% if a %}hidden{% endif %} class=\"a\">",
            "<p <?php a ?> class=\"a\">",
        ] {
            assert_eq!(unordered(source), 0, "{source}");
        }
    }

    #[test]
    fn the_written_name_is_the_id_or_the_label() {
        for (name, written) in [
            ("div#offers", "offers"),
            ("section \"C# and F#\"", "C# and F#"),
            ("main", "main"),
        ] {
            assert_eq!(Html.written_name(name), written);
        }
    }
}
