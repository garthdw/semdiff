use std::ops::Range;
use std::sync::LazyLock;

use tree_sitter::{Language as Grammar, Query};

use super::{Body, Comments, LanguagePlugin};
use crate::data_formats::{
    DataRules, Layout, entity_node, layout, leaves_of, named_children, statement, statements,
    unquoted,
};
use crate::extract::{Entity, Extractor, without_comments_below, words_hash};
use crate::syntax::{Syntax, SyntaxNode as Node};
use crate::tokens::Tokens;

pub(super) static PLUGINS: &[&dyn LanguagePlugin] = &[&Yaml];

struct Yaml;

static GRAMMAR: LazyLock<Grammar> = LazyLock::new(|| tree_sitter_yaml::LANGUAGE.into());
static HIGHLIGHTS: LazyLock<Option<Query>> =
    LazyLock::new(|| crate::highlight::compile_query(&GRAMMAR, tree_sitter_yaml::HIGHLIGHTS_QUERY));

impl LanguagePlugin for Yaml {
    fn name(&self) -> &'static str {
        "yaml"
    }

    fn label(&self) -> &'static str {
        "YAML"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["yml", "yaml"]
    }

    fn grammar(&self) -> &'static Grammar {
        &GRAMMAR
    }

    fn highlights_query(&self) -> Option<&'static Query> {
        HIGHLIGHTS.as_ref()
    }

    fn extract_entities(&self, path: &str, syntax: &Syntax) -> Option<Vec<Entity>> {
        let mut extractor = Extractor::data(path, syntax.source(), self.comments());
        yaml_stream(&mut extractor, syntax.root()?);
        Some(extractor.finish())
    }

    fn comments(&self) -> Comments {
        Comments::HASH
    }

    fn module_name(&self) -> &'static str {
        "top level"
    }

    fn is_data(&self) -> bool {
        true
    }

    fn field_kinds(&self) -> &'static [&'static str] {
        &["property", "item"]
    }

    /// An entry of a compact collection (`- name: a`) has no lead: the line
    /// break and indentation between its entries join them, whichever comes
    /// first.
    fn layout_of<'a>(&self, syntax: &'a Syntax, span: &Range<usize>) -> Option<Layout<'a>> {
        let source = syntax.source();
        let layout = layout(source, span, false, true);
        let compact = entity_node(syntax, span, &["block_mapping_pair", "block_sequence_item"])
            .and_then(Node::parent)
            .is_some_and(|collection| {
                let before = source.get(..collection.start_byte()).unwrap_or_default();
                !before
                    .get(before.rfind('\n').map_or(0, |at| at + 1)..)
                    .unwrap_or_default()
                    .trim()
                    .is_empty()
            });
        Some(if compact {
            Layout { lead: "", ..layout }
        } else {
            layout
        })
    }

    fn leaves(&self, syntax: &Syntax, _deferrable: &[Range<usize>]) -> Tokens {
        leaves_of(self, syntax)
    }

    fn file_body(&self, syntax: &Syntax) -> Body {
        let Some(root) = syntax.root() else {
            return Body {
                collection: None,
                head_end: 0,
                statements: Vec::new(),
            };
        };
        let documents: Vec<Node> = named_children(root)
            .into_iter()
            .filter(|node| node.kind() == "document")
            .collect();
        match documents.as_slice() {
            [document] => {
                let content = yaml_content(*document).filter(is_block_collection);
                let head_end = content.map_or(0, |content| head_end(root, content));
                Body {
                    collection: content.map(Node::kind_id),
                    head_end,
                    statements: content.map_or_else(Vec::new, |content| {
                        collection_statements(root, content, head_end)
                    }),
                }
            }
            _ => Body {
                collection: None,
                head_end: 0,
                statements: statements(root),
            },
        }
    }

    /// A block mapping or sequence value.
    fn declaration_body(&self, syntax: &Syntax, span: &Range<usize>) -> Option<Body> {
        let node = entity_node(
            syntax,
            span,
            &["block_mapping_pair", "block_sequence_item", "document"],
        )?;
        let value = match node.kind() {
            "block_mapping_pair" => node.child_by_field_name("value")?,
            _ => named_children(node)
                .into_iter()
                .find(|child| child.kind() != "comment")?,
        };
        let content = yaml_content(value).filter(is_block_collection)?;
        let head_end = head_end(node, content);
        Some(Body {
            collection: Some(content.kind_id()),
            head_end,
            // The comments that end the node lead the next entry.
            statements: collection_statements(node, content, head_end)
                .into_iter()
                .filter(|(range, _)| range.start < span.end)
                .collect(),
        })
    }
}

impl DataRules for Yaml {
    fn is_text(&self, node: Node) -> bool {
        matches!(
            node.kind(),
            "string_scalar"
                | "double_quote_scalar"
                | "single_quote_scalar"
                | "block_scalar"
                | "comment"
        )
    }

    fn is_opaque(&self, node: Node) -> bool {
        matches!(
            node.kind(),
            "double_quote_scalar" | "single_quote_scalar" | "block_scalar"
        )
    }

    fn is_string(&self, kind: &str) -> bool {
        kind != "comment"
    }

    fn is_quoted(&self, kind: &str) -> bool {
        kind.ends_with("quote_scalar")
    }

    fn name_child<'t>(&self, node: Node<'t>) -> Option<Node<'t>> {
        matches!(node.kind(), "block_mapping_pair" | "flow_pair")
            .then(|| node.child_by_field_name("key"))
            .flatten()
    }
}

/// Where the head of `node` ends: at the end of the last line before its
/// collection `content` that holds more than comments (the key, an anchor or
/// tag, the file's `---`), so that the line break, comments and indentation
/// in front of the first entry lead it, as they lead every other entry. A
/// compact collection (`- name: a`) starts on that line; a file with nothing
/// before its collection has no head.
fn head_end(node: Node, content: Node) -> usize {
    let (start, end) = (node.start_byte(), content.start_byte());
    let mut head_end = start;
    let mut line_start = start;
    for line in node
        .source()
        .get(start..end)
        .unwrap_or_default()
        .split_inclusive('\n')
    {
        let text = line.trim();
        if !text.is_empty() && !text.starts_with('#') {
            if !line.ends_with('\n') {
                return end;
            }
            let line_break = if line.ends_with("\r\n") { 2 } else { 1 };
            head_end = line_start + line.len() - line_break;
        }
        line_start += line.len();
    }
    head_end
}

/// The statements of the collection `content`, after the comments between
/// `from` and it, which tree-sitter keeps outside the collection (in the
/// pair, item or document of `holder` that holds it): they are statements
/// of the container too, not layout in front of its first entry.
fn collection_statements(holder: Node, content: Node, from: usize) -> Vec<(Range<usize>, u16)> {
    let mut found: Vec<_> = std::iter::successors(content.parent(), |node| {
        node.parent().filter(|_| *node != holder)
    })
    .flat_map(Node::named_children)
    .filter(|child| {
        child.kind() == "comment"
            && from <= child.start_byte()
            && child.end_byte() <= content.start_byte()
    })
    .map(statement)
    .collect();
    found.sort_by_key(|(range, _)| range.start);
    found.extend(statements(content));
    // As entities do, statements end before the comments below them.
    found
        .into_iter()
        .map(|(range, kind)| {
            (
                without_comments_below(holder.source(), range, Comments::HASH.line),
                kind,
            )
        })
        .collect()
}

fn is_block_collection(content: &Node<'_>) -> bool {
    matches!(content.kind(), "block_mapping" | "block_sequence")
}

fn yaml_stream(extractor: &mut Extractor, stream: Node) {
    let documents: Vec<Node> = named_children(stream)
        .into_iter()
        .filter(|node| node.kind() == "document")
        .collect();
    if let [document] = documents.as_slice() {
        yaml_value(extractor, *document, None);
        return;
    }
    for (position, document) in documents.into_iter().enumerate() {
        let hash = Some(words_hash(document.text()));
        let index = extractor.push(
            "document",
            position.to_string(),
            None,
            None,
            document.byte_range(),
            hash,
        );
        yaml_value(extractor, document, Some(index));
    }
}

fn yaml_value(extractor: &mut Extractor, node: Node, parent: Option<usize>) {
    let Some(content) = yaml_content(node) else {
        return;
    };
    let children = named_children(content);
    match content.kind() {
        "block_mapping" => {
            for pair in children
                .into_iter()
                .filter(|child| child.kind() == "block_mapping_pair")
            {
                let name = pair
                    .child_by_field_name("key")
                    .map_or("", |key| unquoted(key.text()))
                    .to_owned();
                let value = pair.child_by_field_name("value");
                let hash = value.map(|value| words_hash(value.text()));
                let index = extractor.push("property", name, None, parent, pair.byte_range(), hash);
                if let Some(value) = value {
                    yaml_value(extractor, value, Some(index));
                }
            }
        }
        "block_sequence" => {
            for (position, item) in children
                .into_iter()
                .filter(|child| child.kind() == "block_sequence_item")
                .enumerate()
            {
                let value = named_children(item)
                    .into_iter()
                    .find(|child| child.kind() != "comment");
                let hash = value.map(|value| words_hash(value.text()));
                let index = extractor.push(
                    "item",
                    position.to_string(),
                    None,
                    parent,
                    item.byte_range(),
                    hash,
                );
                if let Some(value) = value {
                    yaml_value(extractor, value, Some(index));
                }
            }
        }
        _ => {}
    }
}

/// The value under `node`, past anchors, tags and comments.
fn yaml_content(node: Node<'_>) -> Option<Node<'_>> {
    let mut node = node;
    while matches!(node.kind(), "block_node" | "flow_node" | "document") {
        node = named_children(node)
            .into_iter()
            .find(|child| !matches!(child.kind(), "anchor" | "tag" | "comment" | "directive"))?;
    }
    Some(node)
}

#[cfg(test)]
mod tests {
    use crate::data_formats::test_support::{breadcrumbs, entities};

    use super::Yaml;

    #[test]
    fn a_hash_line_in_a_block_scalar_is_no_comment_above_the_next_key() {
        let source = "script: |\n  echo hi\n  # install\nnext: 1\n";
        let next = entities(&Yaml, "ci.yml", source)
            .into_iter()
            .find(|entity| entity.name == "next")
            .expect("next");
        assert_eq!(next.span.start_line, 4);
    }

    #[test]
    fn a_comment_below_a_block_scalar_is_the_next_keys() {
        let source = "script: |\n  echo hi\n  # install\n# The next step.\nnext: 2\n";
        let next = entities(&Yaml, "ci.yml", source)
            .into_iter()
            .find(|entity| entity.name == "next")
            .expect("next");
        assert_eq!(next.span.start_line, 4);
    }

    /// tree-sitter puts a comment between two keys of a nested mapping in
    /// the first one's node.
    #[test]
    fn a_comment_below_a_nested_block_is_the_next_keys() {
        let source =
            "jobs:\n  build:\n    runs: linux\n  # Ships it.\n  deploy:\n    runs: linux\n";
        let entities = entities(&Yaml, "ci.yml", source);
        let lines = |name: &str| {
            entities
                .iter()
                .find(|entity| entity.name == name)
                .map(|entity| (entity.span.start_line, entity.span.end_line))
        };
        assert_eq!(
            (lines("build"), lines("deploy")),
            (Some((2, 3)), Some((4, 6)))
        );
    }

    #[test]
    fn documents_are_indexed_only_when_there_are_several() {
        let one = "a:\n  - x: 1\n  - y\n";
        assert_eq!(
            breadcrumbs(&Yaml, "x.yml", one),
            ["a", "a > 0", "a > 0 > x", "a > 1"]
        );
        let two = "a: 1\n---\nb: 2\n";
        assert_eq!(
            breadcrumbs(&Yaml, "x.yml", two),
            ["0", "0 > a", "1", "1 > b"]
        );
    }
}
