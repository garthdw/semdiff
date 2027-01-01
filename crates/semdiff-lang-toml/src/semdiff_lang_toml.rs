use std::collections::HashMap;
use std::ops::Range;
use std::sync::LazyLock;

use tree_sitter::{Language as Grammar, Query};

use semdiff_lang_api::data_formats::{
    DataRules, Entry, Layout, entity_node, layout, named_children, push_entries, statement,
    statements, unquoted,
};
use semdiff_lang_api::extract::{Entity, Extractor, trimmed, without_comments_below, words_hash};
use semdiff_lang_api::syntax::{Syntax, SyntaxNode as Node};
use semdiff_lang_api::{Body, Comments, LanguageInfo, LanguagePlugin};

pub static PLUGINS: &[&dyn LanguagePlugin] = &[&Toml];

struct Toml;

static GRAMMAR: LazyLock<Grammar> = LazyLock::new(|| tree_sitter_toml_ng::LANGUAGE.into());
static HIGHLIGHTS: LazyLock<Option<Query>> = LazyLock::new(|| {
    semdiff_lang_api::compile_query(&GRAMMAR, tree_sitter_toml_ng::HIGHLIGHTS_QUERY)
});

static INFO: LanguageInfo = LanguageInfo {
    comments: Comments::HASH,
    module_name: "top level",
    is_data: true,
    ..LanguageInfo::new("toml", "TOML", &["toml"])
};

impl LanguagePlugin for Toml {
    fn info(&self) -> &LanguageInfo {
        &INFO
    }

    fn grammar(&self) -> &'static Grammar {
        &GRAMMAR
    }

    fn highlights_query(&self) -> Option<&'static Query> {
        HIGHLIGHTS.as_ref()
    }

    /// Every table header is one top-level entity, as the tables of a file
    /// are siblings however their dotted names nest, and may sit far apart.
    fn extract_entities(&self, path: &str, syntax: &Syntax) -> Option<Vec<Entity>> {
        let mut extractor = Extractor::data(path, syntax.source(), self.info().comments);
        let mut elements: HashMap<String, usize> = HashMap::new();
        for node in named_children(syntax.root()) {
            match node.kind() {
                "pair" => push_entries(
                    &mut extractor,
                    None,
                    pair_entry(node).into_iter().collect(),
                    value_entries,
                ),
                "table" | "table_array_element" => {
                    table_entity(&mut extractor, node, &mut elements);
                }
                _ => {}
            }
        }
        Some(extractor.finish())
    }

    /// Only an array's items are comma separated; the pairs of a table and
    /// the tables of a file have a line each.
    fn entry_separator(&self, collection: Option<u16>) -> Option<&'static str> {
        collection
            .and_then(|kind| self.grammar().node_kind_for_id(kind))
            .filter(|kind| *kind == "array")
            .map(|_| ",")
    }

    /// A table's last line is a pair, whose indentation is its own layout; an
    /// array's or inline table's closing line belongs to the value.
    fn layout_of<'a>(&self, syntax: &'a Syntax, span: &Range<usize>) -> Option<Layout<'a>> {
        let is_table = entity_node(syntax, span, &["table", "table_array_element"]).is_some();
        Some(layout(syntax.source(), span, !is_table, true))
    }

    fn data_rules(&self) -> Option<&dyn DataRules> {
        Some(self)
    }

    fn file_body(&self, syntax: &Syntax) -> Body {
        let root = syntax.root();
        Body {
            collection: Some(root.kind_id()),
            head_end: 0,
            statements: statements(root)
                .into_iter()
                .map(|(range, kind)| (without_comments_below(syntax.source(), range, "#"), kind))
                .collect(),
        }
    }

    /// A table or array-of-tables element (its head is the header line, its
    /// statements the pairs below), or a multi-line array.
    fn declaration_body(&self, syntax: &Syntax, span: &Range<usize>) -> Option<Body> {
        let source = syntax.source();
        let node = entity_node(
            syntax,
            span,
            &[
                "table",
                "table_array_element",
                "pair",
                "array",
                "inline_table",
                "string",
                "integer",
                "float",
                "boolean",
                "offset_date_time",
                "local_date_time",
                "local_date",
                "local_time",
            ],
        )?;
        if matches!(node.kind(), "table" | "table_array_element") {
            // The brackets after the key and a comment behind them are part of
            // the head.
            let key_end = key_child(node)?.end_byte();
            let header_line = source.get(key_end..span.end)?.lines().next()?;
            let head_end = key_end + header_line.trim_end().len();
            return Some(Body {
                collection: Some(node.kind_id()),
                head_end,
                statements: named_children(node)
                    .into_iter()
                    .filter(|child| child.start_byte() >= head_end)
                    .map(statement)
                    .map(|(range, kind)| (without_comments_below(source, range, "#"), kind))
                    .filter(|(range, _)| range.start < span.end)
                    .collect(),
            });
        }
        let value = if node.kind() == "pair" {
            value_child(node)?
        } else {
            node
        };
        (value.kind() == "array" && !is_inline_value_node(value)).then(|| Body {
            collection: Some(value.kind_id()),
            head_end: value.start_byte() + 1,
            statements: statements(value),
        })
    }
}

impl DataRules for Toml {
    fn is_text(&self, node: Node) -> bool {
        matches!(node.kind(), "string" | "quoted_key" | "comment")
    }

    fn is_opaque(&self, node: Node) -> bool {
        matches!(node.kind(), "string" | "quoted_key")
    }

    fn is_string(&self, kind: &str) -> bool {
        kind == "string"
    }

    fn is_quoted(&self, kind: &str) -> bool {
        kind == "quoted_key"
    }

    fn name_child<'t>(&self, node: Node<'t>) -> Option<Node<'t>> {
        matches!(node.kind(), "pair" | "table" | "table_array_element")
            .then(|| key_child(node))
            .flatten()
    }

    fn is_inline_value(&self, node: Node) -> bool {
        is_inline_value_node(node)
    }

    fn is_separator(&self, kind: &str) -> bool {
        kind == ","
    }
}

/// A value whose parts are not entities, since they share lines with it and
/// with each other: an inline table (TOML allows a line break in one only
/// inside an array it holds) or an array on one line.
fn is_inline_value_node(node: Node) -> bool {
    node.kind() == "inline_table" || (node.kind() == "array" && !node.text().contains('\n'))
}

/// The key of a pair, or the header of a table.
fn key_child(node: Node<'_>) -> Option<Node<'_>> {
    named_children(node)
        .into_iter()
        .find(|child| matches!(child.kind(), "bare_key" | "dotted_key" | "quoted_key"))
}

/// The value of a pair: its last child past a trailing comment.
fn value_child(pair: Node<'_>) -> Option<Node<'_>> {
    named_children(pair)
        .into_iter()
        .rfind(|child| child.kind() != "comment")
        .filter(|value| key_child(pair).is_none_or(|key| key.id() != value.id()))
}

/// A key as its parts without quotes, joined by dots (`a . "b"` is `a.b`).
/// A loop with a stack of its own: tree-sitter nests a dotted key one node
/// per dot, deeper than a thread's stack holds frames.
fn key_name(key: Node) -> String {
    let mut parts = Vec::new();
    let mut pending = vec![key];
    while let Some(key) = pending.pop() {
        if key.kind() == "dotted_key" {
            pending.extend(named_children(key).into_iter().rev());
        } else {
            parts.push(unquoted(key.text()));
        }
    }
    parts.join(".")
}

/// A table or the element of an array of tables, with its pairs.
/// `elements` counts the elements seen under each header: the number is the
/// element's name, and its identity is its content, so that an element
/// inserted before others does not pair them with the wrong ones.
fn table_entity(extractor: &mut Extractor, node: Node, elements: &mut HashMap<String, usize>) {
    let source = node.source();
    let Some(header) = key_child(node) else {
        return;
    };
    let header_name = key_name(header);
    let range = without_comments_below(source, trimmed(source, node.byte_range()), "#");
    let (kind, name, hash) = if node.kind() == "table" {
        let body = source.get(header.end_byte()..range.end).unwrap_or_default();
        ("table", header_name, words_hash(body))
    } else {
        let position = elements.entry(header_name.clone()).or_default();
        let name = format!("{header_name}[{position}]");
        *position += 1;
        let text = source.get(range).unwrap_or_default();
        ("item", name, words_hash(text))
    };
    let index = extractor.push(kind, name, None, None, node.byte_range(), Some(hash));
    let pairs = named_children(node)
        .into_iter()
        .filter(|child| child.kind() == "pair")
        .filter_map(pair_entry)
        .collect();
    push_entries(extractor, Some(index), pairs, value_entries);
}

fn pair_entry(pair: Node<'_>) -> Option<Entry<'_>> {
    Some(Entry {
        kind: "property",
        name: key_name(key_child(pair)?),
        range: pair.byte_range(),
        value: Some(value_child(pair)?),
    })
}

/// The items of a multi-line array.
fn value_entries(value: Node<'_>) -> Vec<Entry<'_>> {
    if value.kind() != "array" || is_inline_value_node(value) {
        return Vec::new();
    }
    named_children(value)
        .into_iter()
        .filter(|child| child.kind() != "comment")
        .enumerate()
        .map(|(position, item)| Entry {
            kind: "item",
            name: position.to_string(),
            range: item.byte_range(),
            value: Some(item),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use semdiff_lang_api::testing::{breadcrumbs, entities, ids, tokens};

    use super::{GRAMMAR, Toml};
    use semdiff_lang_api::LanguagePlugin;

    #[test]
    fn tables_are_flat_siblings_named_by_their_header() {
        let source = "title = 1\n\n[a]\nx = 1\n\n[a.b]\ny = 2\n\n[c]\nz = 3\n";
        assert_eq!(
            breadcrumbs(&Toml, "x.toml", source),
            ["title", "a", "a > x", "a.b", "a.b > y", "c", "c > z"]
        );
    }

    #[test]
    fn dotted_and_quoted_keys_are_named_without_spaces_and_quotes() {
        let source = "a . b = 1\n\"c\".'d' = 2\n[ \"e\" . f ]\n";
        assert_eq!(breadcrumbs(&Toml, "x.toml", source), ["a.b", "c.d", "e.f"]);
    }

    #[test]
    fn array_table_elements_are_numbered_by_header() {
        let source = "[[bin]]\nn = 1\n[[test]]\nn = 2\n[[bin]]\nn = 3\n";
        assert_eq!(
            breadcrumbs(&Toml, "x.toml", source),
            [
                "bin[0]",
                "bin[0] > n",
                "test[0]",
                "test[0] > n",
                "bin[1]",
                "bin[1] > n"
            ]
        );
    }

    #[test]
    fn array_table_elements_are_identified_by_content() {
        let before = entities(&Toml, "x.toml", "[[bin]]\nn = 1\n[[bin]]\nn = 2\n");
        let after = entities(&Toml, "x.toml", "[[bin]]\nn = 0\n[[bin]]\nn = 1\n");
        let id = |entities: &[semdiff_lang_api::extract::Entity], name: &str| {
            entities
                .iter()
                .find(|entity| entity.name == name)
                .map(|entity| entity.id.clone())
        };
        assert_eq!(id(&before, "bin[0]"), id(&after, "bin[1]"));
    }

    #[test]
    fn multi_line_arrays_have_parts_and_inline_tables_and_one_line_arrays_do_not() {
        let source = "[p]\nlist = [\n  1,\n  { a = 1 },\n]\nshort = [1, 2]\ninline = { a = [\n  1,\n  2\n] }\nflat = { d = 1 }\n";
        assert_eq!(
            breadcrumbs(&Toml, "x.toml", source),
            [
                "p",
                "p > list",
                "p > list > 0",
                "p > list > 1",
                "p > short",
                "p > inline",
                "p > flat"
            ]
        );
    }

    #[test]
    fn a_comment_above_a_table_is_its_own_not_the_table_before() {
        let source = "[a]\nx = 1\n# About b.\n[b]\ny = 2\n";
        let entities = entities(&Toml, "x.toml", source);
        let lines = |name: &str| {
            entities
                .iter()
                .find(|entity| entity.name == name)
                .map(|entity| (entity.span.start_line, entity.span.end_line))
        };
        assert_eq!(lines("a"), Some((1, 2)));
        assert_eq!(lines("b"), Some((3, 5)));
    }

    #[test]
    fn a_comment_ending_the_line_of_a_pair_is_the_pairs() {
        let source = "x = 1 # one\ny = 2\n";
        let entities = entities(&Toml, "x.toml", source);
        assert_eq!(
            entities
                .first()
                .map(|entity| (entity.span.start_line, entity.span.end_line)),
            Some((1, 1))
        );
        assert_eq!(
            entities
                .first()
                .and_then(|entity| source.get(entity.span.start_byte..entity.span.end_byte)),
            Some("x = 1 # one")
        );
    }

    #[test]
    fn a_tables_head_is_its_whole_header_line() {
        for (source, head) in [
            ("[a]\nx = 1\n", "[a]"),
            ("[ a . 'b]' ]  \r\nx = 1\r\n", "[ a . 'b]' ]"),
            ("[[a]] # About a.\nx = 1\n", "[[a]] # About a."),
        ] {
            let syntax = semdiff_lang_api::testing::syntax(&Toml, source);
            let body = Toml
                .declaration_body(&syntax, &(0..source.trim_end().len()))
                .expect("a table has a body");
            assert_eq!(source.get(..body.head_end), Some(head), "{source}");
            assert_eq!(body.statements.len(), 1, "{source}");
        }
    }

    #[test]
    fn twin_tables_take_ordinals() {
        let source = "[a]\nx = 1\n[a]\nx = 1\n";
        assert_eq!(
            ids(&entities(&Toml, "x.toml", source)),
            [
                "x.toml::table::a#1",
                "x.toml::table::a#1::x",
                "x.toml::table::a#2",
                "x.toml::table::a#2::x"
            ]
        );
    }

    #[test]
    fn only_arrays_are_comma_separated() {
        let kind = |name: &str| GRAMMAR.id_for_node_kind(name, true);
        let separator = |name: &str| Toml.entry_separator(Some(kind(name)));
        assert_eq!(separator("array"), Some(","));
        assert_eq!(separator("inline_table"), None);
        assert_eq!(separator("table"), None);
        assert_eq!(separator("document"), None);
        assert_eq!(Toml.entry_separator(None), None);
    }

    #[test]
    fn separators_between_pairs_are_not_tokens_and_strings_split_into_words() {
        assert_eq!(
            tokens(&Toml, "v = \"^2.1\"\nw = [1, 2]\n"),
            [
                "v", "=", "\"", "^", "2", ".", "1", "\"", "w", "=", "[", "1", ",", "2", "]"
            ]
        );
    }
}
