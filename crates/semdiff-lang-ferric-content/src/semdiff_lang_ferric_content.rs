use std::ops::Range;
use std::sync::LazyLock;

use tree_sitter::{Language as Grammar, Query};

use semdiff_lang_api::data_formats::{
    DataRules, Layout, entity_node, layout, named_children, statement,
};
use semdiff_lang_api::extract::{Entity, Extractor, trimmed, words_hash};
use semdiff_lang_api::syntax::{Syntax, SyntaxNode as Node};
use semdiff_lang_api::{Body, Comments, LanguageInfo, LanguagePlugin, same_line};

pub static PLUGINS: &[&dyn LanguagePlugin] = &[&FerricContent];

/// The ferric content format. It has no extensions of its own (`.cfg`
/// is anyone's): a repository picks it with `semdiff=ferric-content`.
struct FerricContent;

static GRAMMAR: LazyLock<Grammar> = LazyLock::new(|| tree_sitter_ferric_content::LANGUAGE.into());
static HIGHLIGHTS: LazyLock<Option<Query>> = LazyLock::new(|| {
    semdiff_lang_api::compile_query(&GRAMMAR, tree_sitter_ferric_content::HIGHLIGHTS_QUERY)
});

/// The kinds of node with a body of statements.
const DECLARATIONS: &[&str] = &["kind_block", "definition", "block"];

static INFO: LanguageInfo = LanguageInfo {
    comments: Comments::SLASH,
    module_name: "top level",
    is_data: true,
    container_key: Some("children"),
    field_kinds: &["field", "block"],
    ..LanguageInfo::new("ferric-content", "Ferric content", &[])
};

impl LanguagePlugin for FerricContent {
    fn info(&self) -> &LanguageInfo {
        &INFO
    }

    fn grammar(&self) -> &'static Grammar {
        &GRAMMAR
    }

    fn highlights_query(&self) -> Option<&'static Query> {
        HIGHLIGHTS.as_ref()
    }

    fn extract_entities(&self, path: &str, syntax: &Syntax) -> Option<Vec<Entity>> {
        let mut extractor = Extractor::data(path, syntax.source(), self.info().comments);
        push_statements(&mut extractor, syntax.root(), None);
        Some(extractor.finish())
    }

    fn layout_of<'a>(&self, syntax: &'a Syntax, span: &Range<usize>) -> Option<Layout<'a>> {
        Some(layout(syntax.source(), span, true, true))
    }

    fn data_rules(&self) -> Option<&dyn DataRules> {
        Some(self)
    }

    fn file_body(&self, syntax: &Syntax) -> Body {
        let root = syntax.root();
        Body {
            collection: Some(root.kind_id()),
            head_end: 0,
            statements: statements(root),
        }
    }

    /// The body of a kind block, definition or block written over lines.
    fn declaration_body(&self, syntax: &Syntax, span: &Range<usize>) -> Option<Body> {
        let body = entity_node(syntax, span, DECLARATIONS)?.child_by_field_name("body")?;
        if is_one_line(body) {
            return None;
        }
        let statements = statements(body);
        Some(Body {
            // An empty kind block's body is any block's to fill.
            collection: (!statements.is_empty()).then(|| body.kind_id()),
            head_end: body.start_byte() + 1,
            statements,
        })
    }
}

impl DataRules for FerricContent {
    fn is_text(&self, node: Node) -> bool {
        matches!(node.kind(), "string_content" | "comment")
    }

    fn is_string(&self, kind: &str) -> bool {
        kind == "string_content"
    }

    /// Only the nodes that are entities have a name.
    fn name_child<'t>(&self, node: Node<'t>) -> Option<Node<'t>> {
        node.child_by_field_name("name")
    }
}

/// The entities among the statements of `container`, and below them: a
/// line's one statement (beside any comments), not several that share it.
fn push_statements(extractor: &mut Extractor, container: Node, parent: Option<usize>) {
    for line in lines(container) {
        let mut statements = line.iter().filter(|node| node.kind() != "comment");
        let (Some(statement), None) = (statements.next(), statements.next()) else {
            continue;
        };
        let Some(name) = statement.child_by_field_name("name") else {
            continue;
        };
        // An empty `name { }` at the top parses as a kind block: it is the
        // same block once it has fields.
        let kind = match statement.kind() {
            "kind_block" => "block",
            kind => kind,
        };
        let name = name.text().to_owned();
        let body = statement.child_by_field_name("body");
        // Not the name, so that a renamed one with the same content pairs.
        let hashed = body
            .or_else(|| statement.child_by_field_name("value"))
            .or_else(|| statement.child_by_field_name("edit"))
            .unwrap_or(*statement);
        let hash = Some(words_hash(hashed.text()));
        let index = extractor.push(kind, name, None, parent, statement.byte_range(), hash);
        if let Some(body) = body.filter(|body| !is_one_line(*body)) {
            push_statements(extractor, body, Some(index));
        }
    }
}

/// The statements of `container`, those of a line with several as one.
fn statements(container: Node) -> Vec<(Range<usize>, u16)> {
    lines(container)
        .into_iter()
        .flat_map(|line| {
            let mut statements = line.iter().filter(|node| node.kind() != "comment");
            match (
                statements.next(),
                statements.next(),
                line.first(),
                line.last(),
            ) {
                (Some(statement), Some(_), Some(first), Some(last)) => vec![(
                    trimmed(container.source(), first.start_byte()..last.end_byte()),
                    statement.kind_id(),
                )],
                _ => line.iter().map(|node| statement(*node)).collect(),
            }
        })
        .collect()
}

/// The statements of `container` by line. Statements that share a line are
/// one value of `container`, like a body on one line: a patch cannot take
/// one of them without the others.
fn lines<'t>(container: Node<'t>) -> Vec<Vec<Node<'t>>> {
    named_children(container)
        .chunk_by(|left, right| same_line(container.source(), left.end_byte(), right.start_byte()))
        .map(<[Node<'t>]>::to_vec)
        .collect()
}

/// A body on one line is one value: its statements share a line with it
/// and with each other.
fn is_one_line(body: Node) -> bool {
    same_line(body.source(), body.start_byte(), body.end_byte())
}

#[cfg(test)]
mod tests {
    use semdiff_lang_api::testing::{breadcrumbs, tokens};

    use super::FerricContent;

    #[test]
    fn kinds_definitions_blocks_and_fields_nest() {
        let source = "ui {\n    new Hud : Screen {\n        classes: [\"Screen\"];\n        children {\n            Top {\n                gap: 8;\n            }\n        }\n    }\n    delete Old;\n}\n";
        assert_eq!(
            breadcrumbs(&FerricContent, "screens.cfg", source),
            [
                "ui",
                "ui > Hud",
                "ui > Hud > classes",
                "ui > Hud > children",
                "ui > Hud > children > Top",
                "ui > Hud > children > Top > gap",
                "ui > Old",
            ]
        );
    }

    #[test]
    fn prefixed_abstract_and_placed_entries_are_named_by_their_id() {
        let source = "ui {\n    abstract shop.Panel : base.Panel {\n        gap: 8;\n    }\n    patch Menu {\n        Mods before Exit {\n            gap: 4;\n        }\n        shop.Ice after base.Ore: 40;\n    }\n}\n";
        assert_eq!(
            breadcrumbs(&FerricContent, "screens.cfg", source),
            [
                "ui",
                "ui > shop.Panel",
                "ui > shop.Panel > gap",
                "ui > Menu",
                "ui > Menu > Mods",
                "ui > Menu > Mods > gap",
                "ui > Menu > shop.Ice",
            ]
        );
    }

    #[test]
    fn a_one_line_body_is_one_value() {
        let source = "styles {\n    patch Screen { align: \"stretch\"; gap: 4; }\n    new Choice : Button {\n        selected { background: \"Fill\"; }\n    }\n}\n";
        assert_eq!(
            breadcrumbs(&FerricContent, "screens.cfg", source),
            [
                "styles",
                "styles > Screen",
                "styles > Choice",
                "styles > Choice > selected",
            ]
        );
    }

    #[test]
    fn fields_sharing_a_line_are_one_value_of_their_parent() {
        let source = "market {\n    Paper: 40; Envelopes: 60;\n    Food: 1; // cheap\n}\n";
        assert_eq!(
            breadcrumbs(&FerricContent, "prices.cfg", source),
            ["market", "market > Food"]
        );
    }

    #[test]
    fn statements_at_the_top_are_entities() {
        let source = "name: \"Storefront\";\nversion: 2;\n";
        assert_eq!(
            breadcrumbs(&FerricContent, "mod.cfg", source),
            ["name", "version"]
        );
    }

    #[test]
    fn strings_split_into_words() {
        assert_eq!(
            tokens(&FerricContent, "a: \"Book to buy\";"),
            ["a", ":", "\"", "Book", " ", "to", " ", "buy", "\"", ";"]
        );
    }
}
