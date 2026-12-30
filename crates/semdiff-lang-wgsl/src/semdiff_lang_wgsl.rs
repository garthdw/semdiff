use std::ops::Range;
use std::sync::LazyLock;

use tree_sitter::{Language as Grammar, Query};

use semdiff_lang_api::extract::{Entity, Extractor, Found, trimmed};
use semdiff_lang_api::syntax::{Syntax, SyntaxNode as Node, is_comment};
use semdiff_lang_api::tokens::LeafKind;
use semdiff_lang_api::{Body, LanguageInfo, LanguagePlugin};

pub static PLUGINS: &[&dyn LanguagePlugin] = &[&Wgsl];

struct Wgsl;

/// WESL is a superset of WGSL.
static GRAMMAR: LazyLock<Grammar> = LazyLock::new(|| tree_sitter_wesl::LANGUAGE.into());
static HIGHLIGHTS: LazyLock<Option<Query>> =
    LazyLock::new(|| semdiff_lang_api::compile_query(&GRAMMAR, include_str!("highlights.scm")));

static INFO: LanguageInfo = LanguageInfo {
    identifier_kinds: &["identifier"],
    statement_block_kinds: &["compound_statement"],
    ..LanguageInfo::new("wgsl", "WGSL", &["wgsl", "wesl"])
};

impl LanguagePlugin for Wgsl {
    fn info(&self) -> &LanguageInfo {
        &INFO
    }

    fn grammar(&self) -> &'static Grammar {
        &GRAMMAR
    }

    fn highlights_query(&self) -> Option<&'static Query> {
        HIGHLIGHTS.as_ref()
    }

    /// Imports, directives and assertions are lines of the module.
    fn extract_entities(&self, path: &str, syntax: &Syntax) -> Option<Vec<Entity>> {
        let mut extractor = Extractor::code(path, syntax.source(), self.info().comments);
        extractor.walk(syntax.root(), declaration);
        Some(extractor.finish())
    }

    /// The line break that ends a preprocessor line is a token of the grammar.
    fn words(&self, node: Node) -> Option<Range<usize>> {
        (!node.has_children() && !node.is_missing() && node.text().trim().is_empty())
            .then(|| node.start_byte()..node.start_byte())
    }

    /// `light.color` is not a use of a variable `color`.
    fn leaf_kind(&self, node: Node) -> LeafKind {
        let is_component = node.kind() == "identifier"
            && node.field_name() == Some("component")
            && node
                .parent()
                .is_some_and(|parent| parent.kind() == "named_component_expression");
        if is_component {
            LeafKind::FieldName
        } else {
            LeafKind::Grammar(node.kind_id())
        }
    }

    fn is_block_statement(&self, kind: &str) -> bool {
        matches!(
            kind,
            "compound_statement"
                | "if_statement"
                | "switch_statement"
                | "loop_statement"
                | "for_statement"
                | "while_statement"
                | "continuing_statement"
        )
    }

    fn file_body(&self, syntax: &Syntax) -> Body {
        Body {
            collection: None,
            head_end: 0,
            statements: statements(syntax.root()),
        }
    }

    /// The first block of an `if` is that of its clause.
    fn own_body<'t>(&self, node: Node<'t>) -> Option<Node<'t>> {
        let owner = if node.kind() == "if_statement" {
            node.named_children()
                .find(|child| child.kind() == "if_clause")?
        } else {
            node
        };
        owner.child_by_field_name("body")
    }

    fn body_statements(&self, body: Node) -> Vec<(Range<usize>, u16)> {
        statements(body)
    }
}

fn declaration(node: Node<'_>) -> Option<Found<'_>> {
    if node.kind() != "global_decl" {
        return None;
    }
    node.named_children().find_map(|child| {
        let (kind, named) = match child.kind() {
            "function_decl" => ("function", child_of_kind(child, "function_header")?),
            "struct_decl" => ("struct", child),
            "type_alias_decl" => ("type", child),
            "global_variable_decl" => ("variable", child_of_kind(child, "variable_decl")?),
            "global_value_decl" => ("constant", child),
            _ => return None,
        };
        Some(Found::new(kind, named.child_by_field_name("name")?, &[]))
    })
}

fn child_of_kind<'t>(node: Node<'t>, kind: &str) -> Option<Node<'t>> {
    node.named_children().find(|child| child.kind() == kind)
}

/// The statements, members or declarations of `container`. The grammar puts
/// the attributes of a statement beside it, and wraps the statement in a node
/// that hides its kind.
fn statements(container: Node) -> Vec<(Range<usize>, u16)> {
    let mut found = Vec::new();
    let mut attributes_start = None;
    for node in container.children() {
        match node.kind() {
            "attribute" => {
                attributes_start.get_or_insert(node.start_byte());
            }
            // Attributes above the brace are of the block.
            "{" => attributes_start = None,
            kind if node.is_named() && !(is_comment(kind) && attributes_start.is_some()) => {
                let own = (kind == "statement")
                    .then(|| {
                        node.named_children()
                            .find(|child| !is_comment(child.kind()))
                    })
                    .flatten()
                    .unwrap_or(node);
                let start = attributes_start.take().unwrap_or(node.start_byte());
                let range = trimmed(container.source(), start..node.end_byte());
                found.push((range, own.kind_id()));
            }
            _ => {}
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use semdiff_lang_api::LanguagePlugin;
    use semdiff_lang_api::testing::{entities, ids, statement_kind_names, syntax, tokens};
    use semdiff_lang_api::tokens::parse_tree;

    use super::Wgsl;

    const LIGHT: &str = "\
enable f16;
const_assert LIGHTS < 8;

const LIGHTS: u32 = 4u;
@id(1) override gamma: f32 = 2.2;
alias Color = vec4<f32>;

/// A lamp.
struct Light {
    @align(16) position: vec3<f32>,
    color: Color,
}

@group(0) @binding(0)
var<storage, read> lights: array<Light>;

// Shades a pixel.
@fragment
fn shade(@location(0) normal: vec3<f32>) -> @location(0) vec4<f32> {
    _ = gamma;
    // Darkest first.
    var sum = vec4<f32>();
    @diagnostic(off, derivative_uniformity)
    if normal.x < 0.0 {
        discard;
    }
    return sum;
}
";

    #[test]
    fn declarations_are_entities_and_directives_are_not() {
        assert_eq!(
            ids(&entities(&Wgsl, "light.wgsl", LIGHT)),
            [
                "light.wgsl::constant::LIGHTS",
                "light.wgsl::constant::gamma",
                "light.wgsl::type::Color",
                "light.wgsl::struct::Light",
                "light.wgsl::variable::lights",
                "light.wgsl::function::shade",
            ]
        );
    }

    #[test]
    fn an_entity_takes_the_comments_and_attributes_above() {
        let found = entities(&Wgsl, "light.wgsl", LIGHT);
        let text = |index: usize| {
            let span = &found[index].span;
            &LIGHT[span.start_byte..span.end_byte]
        };
        assert_eq!(text(1), "@id(1) override gamma: f32 = 2.2;");
        assert!(text(3).starts_with("/// A lamp.\nstruct Light"));
        assert!(text(4).starts_with("@group(0) @binding(0)\nvar"));
        assert!(text(5).starts_with("// Shades a pixel.\n@fragment\nfn shade"));
    }

    #[test]
    fn a_body_splits_into_statements_with_their_attributes() {
        let start = LIGHT.find("// Shades").expect("function");
        let syntax = syntax(&Wgsl, LIGHT);
        let body = Wgsl
            .declaration_body(&syntax, &(start..LIGHT.trim_end().len()))
            .expect("body");
        assert!(LIGHT[..body.head_end].ends_with("vec4<f32> {"));
        let statements: Vec<_> = body
            .statements
            .iter()
            .map(|(range, _)| LIGHT[range.clone()].lines().next().unwrap_or_default())
            .collect();
        assert_eq!(
            statements,
            [
                "_ = gamma;",
                "// Darkest first.",
                "var sum = vec4<f32>();",
                "@diagnostic(off, derivative_uniformity)",
                "return sum;",
            ]
        );
        assert_eq!(
            statement_kind_names(Wgsl.grammar(), &body),
            [
                "assignment_statement",
                "line_comment",
                "variable_or_value_statement",
                "if_statement",
                "return_statement",
            ]
        );
    }

    #[test]
    fn a_struct_splits_into_members() {
        let source = "struct Light {\n    @size(16) color: Color,\n    range: f32,\n}";
        let body = Wgsl
            .declaration_body(&syntax(&Wgsl, source), &(0..source.len()))
            .expect("body");
        let members: Vec<_> = body
            .statements
            .iter()
            .map(|(range, _)| &source[range.clone()])
            .collect();
        assert_eq!(members, ["@size(16) color: Color", "range: f32"]);
    }

    #[test]
    fn declarations_of_both_branches_are_entities() {
        let source = "\
#ifdef SHADOWS
fn shadow() -> f32 { return 0.5; }
#else
fn shadow() -> f32 { return 1.0; }
#endif
@if(FOG) const DENSITY = 0.1;
@else const DENSITY = 0.0;
";
        assert_eq!(
            ids(&entities(&Wgsl, "light.wgsl", source)),
            [
                "light.wgsl::function::shadow#1",
                "light.wgsl::function::shadow#2",
                "light.wgsl::constant::DENSITY#1",
                "light.wgsl::constant::DENSITY#2",
            ]
        );
    }

    #[test]
    fn a_preprocessor_line_ends_before_its_line_break() {
        let source = "#ifdef FOG\nconst a = 1;\n#endif\n";
        assert_eq!(
            tokens(&Wgsl, source),
            ["#ifdef", "FOG", "const", "a", "=", "1", ";", "#endif"]
        );
        let lines: Vec<_> = Wgsl
            .file_body(&syntax(&Wgsl, source))
            .statements
            .into_iter()
            .map(|(range, _)| &source[range])
            .collect();
        assert_eq!(lines, ["#ifdef FOG", "const a = 1;", "#endif"]);
    }

    #[test]
    fn imports_of_wesl_are_no_syntax_error() {
        let source = "import package::light::{Light, shade as shade_light};\n";
        let tree = parse_tree(&Wgsl, source).expect("parse");
        assert!(!Wgsl.has_syntax_error(&tree, source));
        assert!(entities(&Wgsl, "light.wesl", source).is_empty());
    }

    /// Each took the rest of the file as a comment, or aborted the process,
    /// in the grammar that ours is a fork of.
    #[test]
    fn the_scanner_reads_starred_comments_and_long_open_templates() {
        let starred = "/** Light. **/\n/***/\nconst LIGHTS = 4;\n";
        assert_eq!(
            ids(&entities(&Wgsl, "light.wgsl", starred)),
            ["light.wgsl::constant::LIGHTS"]
        );
        let open = format!(
            "const TABLE = array<vec2<f32>, 9(\n{});",
            "vec2<f32>(1.0),\n".repeat(100)
        );
        let tree = parse_tree(&Wgsl, &open).expect("parse");
        assert!(Wgsl.has_syntax_error(&tree, &open));
    }
}
