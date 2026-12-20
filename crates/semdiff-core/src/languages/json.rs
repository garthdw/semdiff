use std::ops::Range;
use std::sync::LazyLock;

use tree_sitter::{Language as Grammar, Query};

use super::{Body, Comments, LanguagePlugin};
use crate::data_formats::{
    DataRules, Entry, Layout, entity_node, layout, leaves_of, named_children, push_entries,
    statements, unquoted,
};
use crate::extract::{Entity, Extractor};
use crate::syntax::{Syntax, SyntaxNode as Node};
use crate::tokens::Tokens;

pub(super) static PLUGINS: &[&dyn LanguagePlugin] = &[&Json];

struct Json;

static GRAMMAR: LazyLock<Grammar> = LazyLock::new(|| tree_sitter_json::LANGUAGE.into());
static HIGHLIGHTS: LazyLock<Option<Query>> =
    LazyLock::new(|| crate::highlight::compile_query(&GRAMMAR, tree_sitter_json::HIGHLIGHTS_QUERY));

impl LanguagePlugin for Json {
    fn name(&self) -> &'static str {
        "json"
    }

    fn label(&self) -> &'static str {
        "JSON"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["json", "jsonc"]
    }

    fn grammar(&self) -> &'static Grammar {
        &GRAMMAR
    }

    fn highlights_query(&self) -> Option<&'static Query> {
        HIGHLIGHTS.as_ref()
    }

    fn extract_entities(&self, path: &str, syntax: &Syntax) -> Option<Vec<Entity>> {
        let mut extractor = Extractor::data(path, syntax.source(), self.comments());
        if let Some(value) = json_root(syntax.root()?) {
            push_entries(&mut extractor, None, json_entries(value), json_entries);
        }
        Some(extractor.finish())
    }

    fn comments(&self) -> Comments {
        Comments::SLASH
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

    fn entry_separator(&self, _collection: Option<u16>) -> Option<&'static str> {
        Some(",")
    }

    fn layout_of<'a>(&self, syntax: &'a Syntax, span: &Range<usize>) -> Option<Layout<'a>> {
        Some(layout(syntax.source(), span, true, true))
    }

    fn leaves(&self, syntax: &Syntax, _deferrable: &[Range<usize>]) -> Tokens {
        leaves_of(self, syntax)
    }

    fn file_body(&self, syntax: &Syntax) -> Body {
        let value = syntax
            .root()
            .and_then(json_root)
            .filter(|value| matches!(value.kind(), "object" | "array"));
        Body {
            collection: value.map(Node::kind_id),
            head_end: value.map_or(0, |value| value.start_byte() + 1),
            statements: value.map_or_else(Vec::new, statements),
        }
    }

    /// An object or array value.
    fn declaration_body(&self, syntax: &Syntax, span: &Range<usize>) -> Option<Body> {
        let node = entity_node(
            syntax,
            span,
            &[
                "pair", "object", "array", "string", "number", "true", "false", "null",
            ],
        )?;
        let value = if node.kind() == "pair" {
            node.child_by_field_name("value")?
        } else {
            node
        };
        (matches!(value.kind(), "object" | "array") && !is_inline_json(value)).then(|| Body {
            collection: Some(value.kind_id()),
            head_end: value.start_byte() + 1,
            statements: statements(value),
        })
    }
}

impl DataRules for Json {
    fn is_text(&self, node: Node) -> bool {
        matches!(node.kind(), "string_content" | "comment")
    }

    fn is_string(&self, kind: &str) -> bool {
        kind == "string_content"
    }

    fn name_child<'t>(&self, node: Node<'t>) -> Option<Node<'t>> {
        (node.kind() == "pair")
            .then(|| node.child_by_field_name("key"))
            .flatten()
    }

    fn is_inline_value(&self, node: Node) -> bool {
        is_inline_json(node)
    }

    fn is_separator(&self, kind: &str) -> bool {
        kind == ","
    }
}

/// The properties of an object or the items of an array.
fn json_entries(value: Node<'_>) -> Vec<Entry<'_>> {
    if is_inline_json(value) {
        return Vec::new();
    }
    let children = named_children(value)
        .into_iter()
        .filter(|child| child.kind() != "comment");
    match value.kind() {
        "object" => children
            .filter_map(|pair| {
                let key = pair.child_by_field_name("key")?;
                let value = pair.child_by_field_name("value")?;
                Some(Entry {
                    kind: "property",
                    name: unquoted(key.text()).to_owned(),
                    range: pair.byte_range(),
                    value: Some(value),
                })
            })
            .collect(),
        "array" => children
            .enumerate()
            .map(|(position, item)| Entry {
                kind: "item",
                name: position.to_string(),
                range: item.byte_range(),
                value: Some(item),
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// A JSON object or array on one line (not the whole file): its parts are
/// one value, since they share a line with it and with each other.
fn is_inline_json(node: Node<'_>) -> bool {
    matches!(node.kind(), "object" | "array")
        && node
            .parent()
            .is_some_and(|parent| parent.kind() != "document")
        && !node.text().contains('\n')
}

fn json_root(document: Node<'_>) -> Option<Node<'_>> {
    named_children(document)
        .into_iter()
        .find(|node| node.kind() != "comment")
}

#[cfg(test)]
mod tests {
    use crate::data_formats::test_support::{breadcrumbs, entities, tokens};
    use crate::extract::ids;

    use super::Json;

    #[test]
    fn keys_nest_and_array_items_are_numbered() {
        let source = "{\n\"a\": {\n\"b\": [\n1,\n{\"c\": null}\n]\n},\n\"d\": true\n}";
        assert_eq!(
            breadcrumbs(&Json, "x.json", source),
            ["a", "a > b", "a > b > 0", "a > b > 1", "d"]
        );
    }

    #[test]
    fn a_key_that_reads_like_a_nested_one_takes_an_ordinal() {
        let source = "{\n\"a\": {\n\"b\": 1\n},\n\"a::b\": 2\n}";
        assert_eq!(
            ids(&entities(&Json, "x.json", source)),
            [
                "x.json::property::a",
                "x.json::property::a::b#1",
                "x.json::property::a::b#2"
            ]
        );
    }

    #[test]
    fn a_one_line_array_is_one_value() {
        assert_eq!(breadcrumbs(&Json, "x.json", "{\n\"a\": [1, 2]\n}"), ["a"]);
    }

    #[test]
    fn strings_split_into_words_and_punctuation_but_commas_are_not_tokens() {
        assert_eq!(
            tokens(&Json, r#"{"v": "^2.10.1", "w": 1}"#),
            [
                "{", "\"", "v", "\"", ":", "\"", "^", "2", ".", "10", ".", "1", "\"", "\"", "w",
                "\"", ":", "1", "}"
            ]
        );
    }

    /// Nested deeper than a thread's stack holds the frames of a recursive walk.
    #[test]
    fn deeply_nested_arrays_are_tokens() {
        let depth = 50_000;
        let source = format!("{}1{}", "[".repeat(depth), "]".repeat(depth));
        assert_eq!(tokens(&Json, &source).len(), 2 * depth + 1);
    }
}
