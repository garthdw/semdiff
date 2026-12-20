use std::ops::Range;
use std::sync::LazyLock;

use tree_sitter::{Language as Grammar, Query};

use super::{Comments, LanguagePlugin, TestCandidate, statements_through};
use crate::extract::{Entity, Extractor, Found, Name};
use crate::syntax::{Syntax, SyntaxNode as Node};
use crate::tokens::LeafKind;

pub(super) static PLUGINS: &[&dyn LanguagePlugin] = &[&Swift];

struct Swift;

static GRAMMAR: LazyLock<Grammar> = LazyLock::new(|| tree_sitter_swift::LANGUAGE.into());
static HIGHLIGHTS: LazyLock<Option<Query>> = LazyLock::new(|| {
    crate::highlight::compile_query(&GRAMMAR, tree_sitter_swift::HIGHLIGHTS_QUERY)
});

/// Entity kinds whose functions are methods.
const TYPES: &[&str] = &["class", "struct", "enum", "actor", "extension", "protocol"];

impl LanguagePlugin for Swift {
    fn name(&self) -> &'static str {
        "swift"
    }

    fn label(&self) -> &'static str {
        "Swift"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["swift"]
    }

    fn grammar(&self) -> &'static Grammar {
        &GRAMMAR
    }

    fn highlights_query(&self) -> Option<&'static Query> {
        HIGHLIGHTS.as_ref()
    }

    fn extract_entities(&self, path: &str, syntax: &Syntax) -> Option<Vec<Entity>> {
        let mut extractor =
            Extractor::code(path, syntax.source(), self.comments()).methods_in(TYPES);
        extractor.walk(syntax.root()?, swift_entity);
        Some(extractor.finish())
    }

    fn comments(&self) -> Comments {
        Comments::SLASH
    }

    fn string_text_kinds(&self) -> &'static [&'static str] {
        &["line_str_text", "multi_line_str_text"]
    }

    fn identifier_kinds(&self) -> &'static [&'static str] {
        &["simple_identifier", "type_identifier"]
    }

    /// `item.price` is not a use of a variable `price`.
    fn leaf_kind(&self, node: Node) -> LeafKind {
        if node.field_name() == Some("suffix")
            && node
                .parent()
                .is_some_and(|parent| parent.kind() == "navigation_suffix")
        {
            LeafKind::Named("field_name")
        } else {
            LeafKind::Grammar(node.kind_id())
        }
    }

    /// A computed property's or subscript's accessors, and a stored
    /// property's observers, are its body.
    fn own_body<'t>(&self, node: Node<'t>) -> Option<Node<'t>> {
        node.child_by_field_name("body")
            .or_else(|| node.child_by_field_name("computed_value"))
            .or_else(|| {
                matches!(
                    node.kind(),
                    "property_declaration" | "subscript_declaration"
                )
                .then(|| {
                    node.named_children().find(|child| {
                        matches!(child.kind(), "computed_property" | "willset_didset_block")
                    })
                })
                .flatten()
            })
    }

    /// A function's labels change with its parameters.
    fn base_name<'n>(&self, name: &'n str) -> &'n str {
        name.split_once('(').map_or(name, |(base, _)| base)
    }

    fn body_statements(&self, body: Node) -> Vec<(Range<usize>, u16)> {
        statements_through(body, "statements")
    }

    /// The impact graph can't read Swift's uses yet, so it would report no
    /// consumers where it doesn't know.
    fn has_consumers(&self) -> bool {
        false
    }

    /// `test*` methods of an `XCTestCase`, and functions marked `@Test`.
    fn is_test(&self, candidate: &TestCandidate) -> bool {
        let head = candidate
            .declaration
            .split_once("func ")
            .map_or("", |(head, _)| head);
        let is_xctest = candidate.kind == "method"
            && candidate.name.starts_with("test")
            && candidate.name.ends_with("()")
            && candidate.parent.is_some_and(|parent| {
                parent
                    .split_once('{')
                    .map_or(parent, |(head, _)| head)
                    .split(|character: char| !is_identifier_character(character))
                    .any(|word| word == "XCTestCase")
            });
        is_xctest || has_attribute(head, "Test")
    }
}

fn is_identifier_character(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

/// Whether `head` carries `@name`, with or without arguments.
fn has_attribute(head: &str, name: &str) -> bool {
    let marker = format!("@{name}");
    head.match_indices(&marker).any(|(at, _)| {
        !head
            .get(at + marker.len()..)
            .and_then(|after| after.chars().next())
            .is_some_and(is_identifier_character)
    })
}

/// A declaration of a type, extension, function, initialiser, subscript,
/// property or type alias. A local variable is no entity: in a function body
/// it is a statement.
fn swift_entity(node: Node<'_>) -> Option<Found<'_>> {
    let mut found = match node.kind() {
        "class_declaration" => {
            let kind = match node.child_by_field_name("declaration_kind")?.text() {
                "class" => "class",
                "struct" => "struct",
                "enum" => "enum",
                "actor" => "actor",
                "extension" => "extension",
                _ => return None,
            };
            let name = if kind == "extension" {
                extension_name(node)?
            } else {
                node.child_by_field_name("name")?.into()
            };
            Found::new(kind, name, &["class_body", "enum_class_body"])
        }
        "protocol_declaration" => Found::new(
            "protocol",
            node.child_by_field_name("name")?,
            &["protocol_body"],
        ),
        "function_declaration" | "protocol_function_declaration" => {
            let name = node.child_by_field_name("name")?;
            // An operator's operands take no labels.
            let labels = if name.kind() == "simple_identifier" {
                Labels::Named
            } else {
                Labels::Unnamed
            };
            Found::new(
                "function",
                selector(node, name.text(), Some(name), labels),
                &["function_body"],
            )
        }
        "init_declaration" => Found::new(
            "initializer",
            selector(node, "init", None, Labels::Named),
            &["function_body"],
        ),
        "deinit_declaration" => Found::new(
            "deinitializer",
            Name::Composed {
                text: "deinit".to_owned(),
                excluded: Vec::new(),
            },
            &["function_body"],
        ),
        "subscript_declaration" => Found::new(
            "subscript",
            selector(node, "subscript", None, Labels::Unnamed),
            &[],
        ),
        "property_declaration" | "protocol_property_declaration" => {
            let in_type = node.parent().is_some_and(|parent| {
                matches!(
                    parent.kind(),
                    "class_body" | "enum_class_body" | "protocol_body"
                )
            });
            let kind = if in_type {
                "property"
            } else if node.parent()?.kind() == "source_file" {
                "variable"
            } else {
                return None;
            };
            let pattern = node.child_by_field_name("name")?;
            let name = pattern
                .child_by_field_name("bound_identifier")
                .unwrap_or(pattern);
            Found::new(kind, name, &[])
        }
        "typealias_declaration" => Found::new("type", node.child_by_field_name("name")?, &[]),
        _ => return None,
    };
    found.is_static = is_static(node);
    Some(found)
}

/// `extension Cart` is `Cart`, `extension Cart: Codable, Sendable` is
/// `Cart: Codable, Sendable`, so that several extensions of a type in a file
/// keep names of their own.
fn extension_name(node: Node<'_>) -> Option<Name<'_>> {
    let extended = node.child_by_field_name("name")?;
    let conformances: Vec<Node> = node
        .named_children()
        .filter(|child| child.kind() == "inheritance_specifier")
        .collect();
    let mut text = extended.text().to_owned();
    if !conformances.is_empty() {
        let listed: Vec<&str> = conformances.iter().map(|node| node.text()).collect();
        text = format!("{text}: {}", listed.join(", "));
    }
    let mut excluded = conformances;
    excluded.push(extended);
    Some(Name::Composed { text, excluded })
}

/// What a parameter's label is when it has no separate argument label.
#[derive(Clone, Copy)]
enum Labels {
    /// The parameter's name (a function's or initialiser's parameter).
    Named,
    /// None, `_` (a subscript's parameter, an operator's operand).
    Unnamed,
}

/// `add(item:)`, `add(contentsOf:)`, `init(_:and:)`: the base name and the
/// argument labels, as Swift spells a function's full name. The labels are
/// left out of the hash with the base name, so that renaming one pairs the
/// function by its body.
fn selector<'t>(node: Node<'t>, base: &str, name: Option<Node<'t>>, labels: Labels) -> Name<'t> {
    let mut excluded: Vec<Node> = name.into_iter().collect();
    let mut text = format!("{base}(");
    for parameter in node
        .named_children()
        .filter(|child| child.kind() == "parameter")
    {
        let external = parameter.child_by_field_name("external_name");
        excluded.extend(external);
        let label = match (external, labels) {
            (Some(external), _) => Some(external),
            (None, Labels::Named) => parameter.child_by_field_name("name"),
            (None, Labels::Unnamed) => None,
        };
        text.push_str(label.map_or("_", Node::text));
        text.push(':');
    }
    text.push(')');
    Name::Composed { text, excluded }
}

/// `static` and `class` members sit beside instance members of their name.
fn is_static(node: Node) -> bool {
    node.named_children()
        .filter(|child| child.kind() == "modifiers")
        .flat_map(Node::named_children)
        .any(|modifier| {
            modifier.kind() == "property_modifier" && matches!(modifier.text(), "static" | "class")
        })
}

#[cfg(test)]
mod tests {
    use super::Swift;
    use crate::extract::{Entity, ids};
    use crate::languages::{LanguagePlugin, Languages, TestCandidate, statement_kind_names};
    use crate::syntax::Syntax;
    use crate::tokens::parse_tree;

    fn extract(source: &str) -> Vec<Entity> {
        Languages::default()
            .extract_entities("a.swift", source)
            .expect("entities")
    }

    fn kinds_and_names(entities: &[Entity]) -> Vec<(&str, &str)> {
        entities
            .iter()
            .map(|entity| (entity.kind.as_str(), entity.name.as_str()))
            .collect()
    }

    #[test]
    fn declarations_are_types_functions_properties_and_aliases() {
        let source = "\
import Foundation

let shared = Cart()

final class Cart {
    var items: [Item] = []
    var total: Int { items.count }
    init(id: Int) {}
    deinit {}
    func clear() {}
    subscript(index: Int) -> Item { items[index] }
}

struct Item {}
enum Size { case small }
actor Store {}
protocol Priced {
    var price: Int { get }
    func cost(for count: Int) -> Int
}
typealias Items = [Item]
func helper() {}
";
        assert_eq!(
            kinds_and_names(&extract(source)),
            [
                ("variable", "shared"),
                ("class", "Cart"),
                ("property", "items"),
                ("property", "total"),
                ("initializer", "init(id:)"),
                ("deinitializer", "deinit"),
                ("method", "clear()"),
                ("subscript", "subscript(_:)"),
                ("struct", "Item"),
                ("enum", "Size"),
                ("actor", "Store"),
                ("protocol", "Priced"),
                ("property", "price"),
                ("method", "cost(for:)"),
                ("type", "Items"),
                ("function", "helper()"),
            ]
        );
    }

    #[test]
    fn argument_labels_are_part_of_a_function_name() {
        let source = "\
struct Cart {
    func add(item: Item) {}
    func add(contentsOf items: [Item]) {}
    func add(_ item: Item, times: Int) {}
    init?(raw: String) {}
    init(_ value: Int, and other: Int) {}
    subscript(key key: String) -> Int { 0 }
    func map<U>(_ transform: (Int) -> U) -> U {}
    static func + (lhs: Cart, rhs: Cart) -> Cart { lhs }
}
";
        let entities = extract(source);
        assert_eq!(
            ids(&entities)[1..],
            [
                "a.swift::struct::Cart::add(item:)",
                "a.swift::struct::Cart::add(contentsOf:)",
                "a.swift::struct::Cart::add(_:times:)",
                "a.swift::struct::Cart::init(raw:)",
                "a.swift::struct::Cart::init(_:and:)",
                "a.swift::struct::Cart::subscript(key:)",
                "a.swift::struct::Cart::map(_:)",
                "a.swift::struct::Cart::+(_:_:).static",
            ]
        );
    }

    #[test]
    fn extensions_are_named_by_their_type_and_conformances() {
        let source = "\
extension Cart: Codable {
    func encode(to encoder: Encoder) throws {}
}
extension Cart {
    func clear() {}
}
extension Cart: CustomStringConvertible, Sendable {}
extension Cart {}
";
        let entities = extract(source);
        assert_eq!(
            ids(&entities),
            [
                "a.swift::extension::Cart:Codable",
                "a.swift::extension::Cart:Codable::encode(to:)",
                "a.swift::extension::Cart#1",
                "a.swift::extension::Cart#1::clear()",
                "a.swift::extension::Cart:CustomStringConvertible,Sendable",
                "a.swift::extension::Cart#2",
            ]
        );
        assert_eq!(entities[0].name, "Cart: Codable");
    }

    #[test]
    fn a_static_member_sits_beside_an_instance_member_of_its_name() {
        let source = "\
class Cart {
    static func make() {}
    func make() {}
    class var shared: Cart { Cart() }
}
";
        assert_eq!(
            ids(&extract(source)),
            [
                "a.swift::class::Cart",
                "a.swift::class::Cart::make().static",
                "a.swift::class::Cart::make()",
                "a.swift::class::Cart::shared.static",
            ]
        );
    }

    #[test]
    fn locals_are_statements_but_local_functions_and_types_nest() {
        let source = "\
func outer() {
    let count = 1
    var total = 0
    func inner() {}
    struct Local {}
}
";
        assert_eq!(
            ids(&extract(source)),
            [
                "a.swift::function::outer()",
                "a.swift::function::outer()::inner()",
                "a.swift::function::outer()::Local",
            ]
        );
    }

    #[test]
    fn comments_and_attributes_belong_to_the_declaration_below() {
        let source = "import UIKit\n\n/// A cart.\n/// Twice.\n@MainActor\nfinal class Cart {}\n";
        let entities = extract(source);
        assert_eq!(entities[0].span.start_line, 3);
        assert_eq!(
            source.get(entities[0].span.start_byte..),
            Some("/// A cart.\n/// Twice.\n@MainActor\nfinal class Cart {}\n")
        );
    }

    #[test]
    fn declarations_split_into_their_members() {
        let cases = [
            (
                "struct S { let a: Int\n let b: Int }",
                "struct S {",
                ["property_declaration"; 2].as_slice(),
            ),
            (
                "func f() {\n    // a\n    let x = 1\n    print(x)\n}",
                "func f() {",
                ["comment", "property_declaration", "call_expression"].as_slice(),
            ),
            (
                "var name: String {\n    get { n }\n    set { n = newValue }\n}",
                "var name: String {",
                ["computed_getter", "computed_setter"].as_slice(),
            ),
            (
                "var body: some View {\n    Text(a)\n    Text(b)\n}",
                "var body: some View {",
                ["call_expression"; 2].as_slice(),
            ),
            (
                "var count = 0 {\n    willSet { a() }\n    didSet { b() }\n}",
                "var count = 0 {",
                ["willset_clause", "didset_clause"].as_slice(),
            ),
            (
                "enum E { case a\n case b }",
                "enum E {",
                ["enum_entry"; 2].as_slice(),
            ),
        ];
        for (source, head, kinds) in cases {
            let tree = parse_tree(&Swift, source).expect("parse");
            let span = 0..source.len();
            let body = Swift
                .declaration_body(&Syntax::new(tree.clone(), source, Swift.grammar()), &span)
                .expect("body");
            assert_eq!(source.get(..body.head_end), Some(head), "{source}");
            let grammar = tree.language();
            let found = statement_kind_names(&grammar, &body);
            assert_eq!(found, kinds, "{source}");
        }
    }

    #[test]
    fn xctest_methods_and_test_functions_are_tests() {
        let case = "final class CartTests: XCTestCase {\n}";
        let candidate = |kind, name, declaration, parent| TestCandidate {
            file: "Tests/CartTests.swift",
            kind,
            name,
            declaration,
            parent,
        };
        assert!(Swift.is_test(&candidate(
            "method",
            "testAdd()",
            "func testAdd() {}",
            Some(case)
        )));
        assert!(!Swift.is_test(&candidate(
            "method",
            "testAdd()",
            "func testAdd() {}",
            Some("final class Cart {\n}")
        )));
        assert!(!Swift.is_test(&candidate(
            "method",
            "makeTest()",
            "func makeTest() {}",
            Some(case)
        )));
        assert!(Swift.is_test(&candidate(
            "function",
            "addsItem()",
            "@Test(\"adds an item\") func addsItem() {}",
            None
        )));
        assert!(Swift.is_test(&candidate(
            "method",
            "adds()",
            "@Test\n    func adds() {}",
            Some("struct Suite {}")
        )));
        assert!(!Swift.is_test(&candidate(
            "function",
            "f()",
            "@Testable func f() { \"@Test\" }",
            None
        )));
    }

    #[test]
    fn an_unclosed_parameter_list_is_a_syntax_error() {
        let source = "class Broken {\n    func f( {\n}\n";
        let tree = parse_tree(&Swift, source).expect("parse");
        assert!(Swift.has_syntax_error(&tree, source));
    }
}
