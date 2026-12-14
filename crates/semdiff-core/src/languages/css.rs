use std::ops::Range;
use std::sync::LazyLock;

use tree_sitter::{Language as Grammar, Tree};

use super::{Body, Comments, LanguagePlugin, node_text, same_line, statements};
use crate::data_formats::{DataRules, leaves_of};
use crate::extract::{Entity, Extractor, Found, Name, without_layout_spaces};
use crate::syntax::{Syntax, SyntaxNode as Node};
use crate::tokens::Leaf;

pub(super) static PLUGINS: &[&dyn LanguagePlugin] = &[&Css];

struct Css;

static GRAMMAR: LazyLock<Grammar> = LazyLock::new(|| tree_sitter_css::LANGUAGE.into());

/// Not `is_data`: config pairs within one parent, and a rule moves into a
/// `@media` block and out of it.
impl LanguagePlugin for Css {
    fn name(&self) -> &'static str {
        "css"
    }

    fn label(&self) -> &'static str {
        "CSS"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["css"]
    }

    fn grammar(&self) -> &'static Grammar {
        &GRAMMAR
    }

    fn extract_entities(&self, path: &str, syntax: &Syntax, source: &str) -> Option<Vec<Entity>> {
        let mut extractor = Extractor::code(path, source, self.comments());
        extractor.walk(syntax.root()?, |node| rule(node, source));
        Some(extractor.finish())
    }

    fn comments(&self) -> Comments {
        Comments::SLASH
    }

    fn module_name(&self) -> &'static str {
        "top level"
    }

    fn siblings_override(&self) -> bool {
        true
    }

    fn leaves(&self, syntax: &Syntax, source: &str) -> (Vec<Leaf>, Vec<Range<usize>>) {
        let (leaves, mut errors) = leaves_of(self, syntax, source);
        if !errors.is_empty() {
            errors = errors_outside_heads(syntax, source);
        }
        (leaves, errors)
    }

    fn own_body<'t>(&self, node: Node<'t>) -> Option<Node<'t>> {
        node.named_children()
            .find(|child| matches!(child.kind(), "block" | "keyframe_block_list"))
    }

    /// A rule on one line is one value: its declarations share that line, so
    /// staging one alone would make a line that is on neither side. A comment
    /// after a declaration on its line (`--fast: 80ms; /* hover */`) is part of
    /// it for the same reason.
    fn declaration_parts(&self, body: Node, text: &str) -> Option<Body> {
        if body.named_child(0).is_some() && same_line(text, body.start_byte(), body.end_byte()) {
            return None;
        }
        let opening = body.children().find(|child| child.kind() == "{")?;
        let mut found: Vec<(Range<usize>, u16)> = Vec::new();
        for (range, kind) in statements(body) {
            let is_comment = text
                .get(range.clone())
                .is_some_and(|statement| statement.starts_with("/*"));
            match found.last_mut() {
                Some((last, _)) if is_comment && same_line(text, last.end, range.start) => {
                    last.end = range.end;
                }
                _ => found.push((range, kind)),
            }
        }
        Some(Body {
            collection: None,
            head_end: opening.end_byte(),
            statements: found,
        })
    }

    fn has_syntax_error(&self, tree: &Tree, source: &str) -> bool {
        tree.root_node().has_error()
            && !errors_outside_heads(&Syntax::new(tree.clone(), self.grammar()), source).is_empty()
    }

    fn has_consumers(&self) -> bool {
        false
    }
}

impl DataRules for Css {
    fn is_text(&self, node: Node) -> bool {
        matches!(node.kind(), "string_content" | "comment" | "js_comment")
    }

    /// The grammar leaves the digits of a number or a colour in no child.
    fn is_opaque(&self, node: Node, source: &str) -> bool {
        matches!(node.kind(), "integer_value" | "float_value" | "color_value")
            || is_in_head(node, source)
    }

    fn is_string(&self, kind: &str) -> bool {
        kind == "string_content"
    }

    fn name_child<'t>(&self, node: Node<'t>) -> Option<Node<'t>> {
        (node.kind() == "rule_set")
            .then(|| node.named_child(0))
            .flatten()
    }
}

/// A rule, named by its selectors, or an at-rule with a block, named by what
/// stands before the block. One without (`@import`, `@layer a, b;`) is a
/// statement.
fn rule<'t>(node: Node<'t>, source: &str) -> Option<Found<'t>> {
    let (kind, joints) = match node.kind() {
        "rule_set" => ("rule", ",>+~"),
        "at_rule"
        | "media_statement"
        | "supports_statement"
        | "scope_statement"
        | "keyframes_statement" => ("at_rule", ",:"),
        _ => return None,
    };
    let body = Css.own_body(node)?;
    let head: Vec<Node> = node
        .children()
        .take_while(|child| *child != body)
        .filter(|child| !child.kind().ends_with("comment"))
        .collect();
    // Without the comments between its parts.
    let mut text = String::new();
    let mut end = node.start_byte();
    for part in &head {
        if end < part.start_byte() {
            text.push(' ');
        }
        text.push_str(node_text(*part, source));
        end = part.end_byte();
    }
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let id = without_layout_spaces(&text, joints)
        .unwrap_or_else(|| text.clone())
        // Ids are joined by `::`, so `a::before` would be a child of `a`.
        .replace("::", ":");
    Some(Found::new(
        kind,
        Name::Spelled {
            text,
            id,
            excluded: head,
        },
        &["block"],
    ))
}

/// Whether `node` is an error in what stands before the block of a rule or
/// the `;` of a statement, both intact. The grammar lags behind CSS there
/// (`@media (width >= 600px)`, `[dir="rtl"] & {`, `12.5% {`), and where the
/// rule starts and ends is as clear as without the error.
fn is_in_head(node: Node, source: &str) -> bool {
    if !node.is_error() || node_text(node, source).contains(['{', '}', ';']) {
        return false;
    }
    let Some(owner) = std::iter::successors(node.parent(), |node| node.parent()).find(|node| {
        node.is_error()
            || matches!(
                node.kind(),
                "rule_set"
                    | "at_rule"
                    | "media_statement"
                    | "supports_statement"
                    | "scope_statement"
                    | "keyframes_statement"
                    | "keyframe_block"
                    | "import_statement"
                    | "declaration"
                    | "block"
                    | "keyframe_block_list"
            )
    }) else {
        return false;
    };
    match owner.kind() {
        "declaration" | "block" | "keyframe_block_list" => false,
        _ if owner.is_error() => false,
        _ => match Css.own_body(owner) {
            Some(body) => node.end_byte() <= body.start_byte(),
            None => node_text(owner, source).ends_with(';'),
        },
    }
}

/// The byte ranges of the syntax errors that `is_in_head` does not excuse.
fn errors_outside_heads(syntax: &Syntax, source: &str) -> Vec<Range<usize>> {
    fn collect(node: Node, source: &str, errors: &mut Vec<Range<usize>>) {
        if is_in_head(node, source) {
            return;
        }
        if node.is_error() || node.is_missing() {
            errors.push(node.byte_range());
        }
        for child in node.children() {
            collect(child, source, errors);
        }
    }
    let mut errors = Vec::new();
    if let Some(root) = syntax.root() {
        collect(root, source, &mut errors);
    }
    errors
}

#[cfg(test)]
mod tests {
    use crate::data_formats::test_support::{breadcrumbs, entities, tokens};
    use crate::extract::ids;
    use crate::languages::LanguagePlugin;
    use crate::syntax::Syntax;
    use crate::tokens::parse_tree;

    use super::Css;

    fn crumbs(source: &str) -> Vec<String> {
        breadcrumbs(&Css, "x.css", source)
    }

    fn syntax(source: &str) -> Syntax {
        Syntax::new(parse_tree(&Css, source).expect("parse"), Css.grammar())
    }

    #[test]
    fn rules_nest_in_rules_and_in_at_rules() {
        let source = "\
.cart { color: red; &:hover { color: blue; } }
@media (min-width: 600px) { .cart > .total { margin: 0; } }
@supports (display: grid) { .cart { display: grid; } }
@layer base { .cart { margin: 0; } }
@container (min-width: 400px) { .cart { margin: 0; } }";
        assert_eq!(
            crumbs(source),
            [
                ".cart",
                ".cart > &:hover",
                "@media (min-width: 600px)",
                "@media (min-width: 600px) > .cart > .total",
                "@supports (display: grid)",
                "@supports (display: grid) > .cart",
                "@layer base",
                "@layer base > .cart",
                "@container (min-width: 400px)",
                "@container (min-width: 400px) > .cart",
            ]
        );
    }

    #[test]
    fn keyframes_and_fonts_are_entities_but_statements_are_not() {
        let source = "\
@charset \"utf-8\";
@import \"a.css\";
@layer base, theme;
@font-face { font-family: Shop; }
@keyframes fade { from { opacity: 0; } to { opacity: 1; } }";
        assert_eq!(crumbs(source), ["@font-face", "@keyframes fade"]);
    }

    #[test]
    fn a_name_is_on_one_line_without_its_comments() {
        assert_eq!(
            crumbs(".a,\n.b  .c /* both */ {}\n@media /* wide */ screen\n  and (color) {}"),
            [".a, .b .c", "@media screen and (color)"]
        );
    }

    #[test]
    fn an_id_keeps_the_spaces_that_mean_something() {
        let source = ".a .b{}\n.a.b{}\n.a>.b,.c{}\n.a > .b, .c{}\na::before{}\na{}";
        assert_eq!(
            ids(&entities(&Css, "x.css", source)),
            [
                "x.css::rule::.a .b",
                "x.css::rule::.a.b",
                "x.css::rule::.a>.b,.c#1",
                "x.css::rule::.a>.b,.c#2",
                "x.css::rule::a:before",
                "x.css::rule::a",
            ]
        );
    }

    #[test]
    fn repeated_selectors_take_an_ordinal() {
        assert_eq!(
            ids(&entities(&Css, "x.css", ".a { top: 0; }\n.a { left: 0; }")),
            ["x.css::rule::.a#1", "x.css::rule::.a#2"]
        );
    }

    #[test]
    fn comments_directly_above_a_rule_belong_to_it() {
        let source = "/* Page. */\n\n/* The cart,\n   with its border. */\n.cart {}\n";
        let found = entities(&Css, "x.css", source);
        assert_eq!(found[0].span.start_line, 3);
    }

    #[test]
    fn only_a_body_over_several_lines_splits() {
        let splits = |source: &str| {
            Css.declaration_body(&syntax(source), &(0..source.len()), source)
                .is_some()
        };
        assert!(!splits(".cart { color: red; top: 0; }"));
        assert!(splits(".cart {\n  color: red; top: 0; }"));
        assert!(splits(".cart {}"));
    }

    #[test]
    fn a_body_splits_into_declarations_and_nested_rules() {
        let source = "/* Cart. */\n.cart {\n  color: red;\n  --gap: 4px;\n  &:hover { top: 0; }\n}";
        let body = Css
            .declaration_body(&syntax(source), &(0..source.len()), source)
            .expect("body");
        assert_eq!(&source[..body.head_end], "/* Cart. */\n.cart {");
        let statements: Vec<_> = body
            .statements
            .iter()
            .map(|(range, _)| &source[range.clone()])
            .collect();
        assert_eq!(
            statements,
            ["color: red;", "--gap: 4px;", "&:hover { top: 0; }"]
        );
    }

    #[test]
    fn numbers_and_colours_are_whole_tokens() {
        assert_eq!(
            tokens(&Css, "a{margin:-1.5em 10px;color:#fff}"),
            [
                "a", "{", "margin", ":", "-1.5em", "10px", ";", "color", ":", "#fff", "}"
            ]
        );
    }

    #[test]
    fn a_comment_on_the_line_of_a_declaration_is_part_of_it() {
        let source = ".a {\n  top: 0; /* pinned */\n  /* aside */\n  left: 0;\n}";
        let body = Css
            .declaration_body(&syntax(source), &(0..source.len()), source)
            .expect("body");
        let statements: Vec<_> = body
            .statements
            .iter()
            .map(|(range, _)| &source[range.clone()])
            .collect();
        assert_eq!(
            statements,
            ["top: 0; /* pinned */", "/* aside */", "left: 0;"]
        );
    }

    /// What the grammar does not read yet, in a place where the rule around
    /// it is still whole.
    #[test]
    fn an_error_in_a_head_is_no_syntax_error() {
        for (source, names) in [
            (
                "@container (width > 400px) { .a { top: 0; } }",
                &[
                    "@container (width > 400px)",
                    "@container (width > 400px) > .a",
                ][..],
            ),
            (
                "@media (width >= 600px) { .a { top: 0; } }",
                &["@media (width >= 600px)", "@media (width >= 600px) > .a"],
            ),
            (
                ".a { [dir=\"rtl\"] & { top: 0; } }",
                &[".a", ".a > [dir=\"rtl\"] &"],
            ),
            (
                "@keyframes spin { 12.5% { top: 0; } }",
                &["@keyframes spin"],
            ),
            ("@import \"a.css\" layer(base);\n.a { top: 0; }", &[".a"]),
        ] {
            let tree = parse_tree(&Css, source).expect("parse");
            assert!(tree.root_node().has_error(), "{source}");
            assert!(!Css.has_syntax_error(&tree, source), "{source}");
            assert!(Css.leaves(&syntax(source), source).1.is_empty(), "{source}");
            assert_eq!(crumbs(source), names);
        }
    }

    #[test]
    fn an_error_in_a_head_is_compared_by_its_text() {
        let query = |width: &str| tokens(&Css, &format!("@media (width >= {width}) {{}}"));
        assert_ne!(query("600px"), query("700px"));
    }

    #[test]
    fn an_error_that_hides_where_a_rule_ends_is_a_syntax_error() {
        for source in [
            ".a { top: 0;",
            ".a { top 0; }",
            ".a { top:: 1; }",
            ".a { top: 0; } }",
            "@plugin \"shop\";\n.a { top: 0; }",
        ] {
            let tree = parse_tree(&Css, source).expect("parse");
            assert!(Css.has_syntax_error(&tree, source), "{source}");
            assert!(
                !Css.leaves(&syntax(source), source).1.is_empty(),
                "{source}"
            );
        }
    }
}
