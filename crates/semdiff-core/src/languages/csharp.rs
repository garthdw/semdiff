use std::collections::HashMap;
use std::ops::Range;
use std::sync::LazyLock;

use tree_sitter::{Language as Grammar, Query};

use super::{Body, Comments, LanguagePlugin, TestCandidate, is_braced, statements};
use crate::extract::{Entity, Extractor, Found, Name};
use crate::syntax::{Syntax, SyntaxNode as Node};
use crate::tokens::LeafKind;

pub(super) static PLUGINS: &[&dyn LanguagePlugin] = &[&CSharp];

struct CSharp;

static GRAMMAR: LazyLock<Grammar> = LazyLock::new(|| tree_sitter_c_sharp::LANGUAGE.into());
static HIGHLIGHTS: LazyLock<Option<Query>> = LazyLock::new(|| {
    crate::highlight::compile_query(&GRAMMAR, tree_sitter_c_sharp::HIGHLIGHTS_QUERY)
});

/// Entity kinds whose functions are methods.
const TYPES: &[&str] = &[
    "class",
    "struct",
    "record",
    "interface",
    "union",
    "extension",
];

/// The attributes that mark a test in xUnit, `NUnit` and `MSTest`.
const TEST_ATTRIBUTES: &[&str] = &[
    "Fact",
    "Theory",
    "Test",
    "TestCase",
    "TestCaseSource",
    "TestMethod",
    "DataTestMethod",
];

const FILE_SCOPED_NAMESPACE: &str = "file_scoped_namespace_declaration";

impl LanguagePlugin for CSharp {
    fn name(&self) -> &'static str {
        "csharp"
    }

    fn label(&self) -> &'static str {
        "C#"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["cs"]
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
        extractor.walk(syntax.root(), csharp_entity);
        Some(extractor.finish())
    }

    fn comments(&self) -> Comments {
        Comments::SLASH
    }

    fn string_text_kinds(&self) -> &'static [&'static str] {
        &[
            "string_literal_content",
            "raw_string_content",
            "string_content",
        ]
    }

    /// The grammar gives the format in `{price:F2}` no node.
    fn text_gap_kinds(&self) -> &'static [&'static str] {
        &["interpolation_format_clause"]
    }

    /// Everything from `#else` to its `#endif` is one token of the grammar.
    fn words(&self, node: Node) -> Option<Range<usize>> {
        (node.kind() == "preproc_else").then(|| node.byte_range())
    }

    fn identifier_kinds(&self) -> &'static [&'static str] {
        &["identifier"]
    }

    /// `item.Price` is not a use of a variable `Price`.
    fn leaf_kind(&self, node: Node) -> LeafKind {
        if node.field_name() == Some("name")
            && node.parent().is_some_and(|parent| {
                matches!(
                    parent.kind(),
                    "member_access_expression" | "member_binding_expression"
                )
            })
        {
            LeafKind::Named("field_name")
        } else {
            LeafKind::Grammar(node.kind_id())
        }
    }

    /// A method's parameter types change with its signature.
    fn base_name<'n>(&self, name: &'n str) -> &'n str {
        let without_parameters = without_last_group(name, '(', ')')
            .or_else(|| without_last_group(name, '[', ']'))
            .unwrap_or(name);
        without_last_group(without_parameters, '<', '>').unwrap_or(without_parameters)
    }

    fn starts_statement(&self, token: Node) -> bool {
        token.kind() == "#"
    }

    fn file_body(&self, syntax: &Syntax) -> Body {
        Body {
            collection: None,
            head_end: 0,
            statements: csharp_statements(syntax.root()),
        }
    }

    fn statement_block_kinds(&self) -> &'static [&'static str] {
        &["block"]
    }

    /// The accessors of a property, event or indexer are its body. One with a
    /// value (`=> …`, or the `= …` after its accessors) is never split: the
    /// value shares a line with what is before it.
    fn own_body<'t>(&self, node: Node<'t>) -> Option<Node<'t>> {
        match node.kind() {
            FILE_SCOPED_NAMESPACE => Some(node),
            "property_declaration" | "event_declaration" | "indexer_declaration" => node
                .child_by_field_name("value")
                .or_else(|| node.child_by_field_name("accessors")),
            _ => node.child_by_field_name("body"),
        }
    }

    fn is_delimited(&self, body: Node) -> bool {
        body.kind() == FILE_SCOPED_NAMESPACE || is_braced(body)
    }

    /// `namespace Shop;` holds the declarations after it, without braces.
    fn declaration_parts(&self, body: Node) -> Option<Body> {
        let opening = if body.kind() == FILE_SCOPED_NAMESPACE {
            ";"
        } else {
            "{"
        };
        let head_end = body
            .children()
            .find(|child| child.kind() == opening)?
            .end_byte();
        let mut statements = csharp_statements(body);
        statements.retain(|(range, _)| range.start >= head_end);
        Some(Body {
            collection: None,
            head_end,
            statements,
        })
    }

    fn has_consumers(&self) -> bool {
        false
    }

    fn is_test(&self, candidate: &TestCandidate) -> bool {
        candidate.kind == "method"
            && attribute_names(candidate.declaration)
                .iter()
                .any(|name| TEST_ATTRIBUTES.contains(name))
    }
}

/// The statements of `container`. The grammar makes the `#` of a directive a
/// sibling of the rest of it, and ends the directive after its line break.
fn csharp_statements(container: Node) -> Vec<(Range<usize>, u16)> {
    let hashes: HashMap<usize, usize> = container
        .children()
        .filter(|child| CSharp.starts_statement(*child))
        .filter_map(|hash| Some((hash.next_sibling()?.start_byte(), hash.start_byte())))
        .collect();
    statements(container)
        .into_iter()
        .map(|(range, kind)| {
            let Some(&start) = hashes.get(&range.start) else {
                return (range, kind);
            };
            let directive = container
                .source()
                .get(range.clone())
                .unwrap_or_default()
                .trim_end();
            (start..range.start + directive.len(), kind)
        })
        .collect()
}

/// `name` without the bracketed group that ends it, nested groups included:
/// `Add` of `Add((int, int), Item)`.
fn without_last_group(name: &str, open: char, close: char) -> Option<&str> {
    if !name.ends_with(close) {
        return None;
    }
    let mut depth = 0;
    let (start, _) = name.char_indices().rev().find(|&(_, character)| {
        if character == close {
            depth += 1;
        } else if character == open {
            depth -= 1;
        }
        depth == 0
    })?;
    name.get(..start)
}

/// The names of the attributes that start `declaration`, below its comments:
/// `Fact` of `[Fact]`, `[Xunit.Fact(Skip = "…")]` and `[FactAttribute]`.
fn attribute_names(declaration: &str) -> Vec<&str> {
    let mut names = Vec::new();
    let mut rest = declaration.trim_start();
    loop {
        if let Some(comment) = rest.strip_prefix("//") {
            rest = comment.split_once('\n').map_or("", |(_, below)| below);
        } else if let Some(comment) = rest.strip_prefix("/*") {
            rest = comment.split_once("*/").map_or("", |(_, after)| after);
        } else if let Some(list) = rest.strip_prefix('[') {
            let (attributes, after) = split_attribute_list(list);
            names.extend(attributes.into_iter().map(attribute_name));
            rest = after;
        } else {
            return names;
        }
        rest = rest.trim_start();
    }
}

/// The attributes of a list, after its `[`, and what follows its `]`.
/// Brackets and commas in arguments and strings separate nothing.
fn split_attribute_list(list: &str) -> (Vec<&str>, &str) {
    let mut attributes = Vec::new();
    let mut start = 0;
    let mut depth = 0_usize;
    let mut quote = None;
    let mut escaped = false;
    for (at, character) in list.char_indices() {
        if let Some(open) = quote {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == open {
                quote = None;
            }
            continue;
        }
        match character {
            '"' | '\'' => quote = Some(character),
            '(' | '[' | '{' => depth += 1,
            ']' if depth == 0 => {
                attributes.extend(list.get(start..at));
                return (attributes, list.get(at + 1..).unwrap_or_default());
            }
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                attributes.extend(list.get(start..at));
                start = at + 1;
            }
            _ => {}
        }
    }
    (attributes, "")
}

fn attribute_name(attribute: &str) -> &str {
    let name = attribute
        .split(['(', '<'])
        .next()
        .unwrap_or_default()
        .rsplit(['.', ':'])
        .next()
        .unwrap_or_default()
        .trim();
    name.strip_suffix("Attribute").unwrap_or(name)
}

/// A declaration of a namespace, a type or a member of one, or a local
/// function. A local variable is no entity: it is a statement.
fn csharp_entity(node: Node<'_>) -> Option<Found<'_>> {
    let name = || node.child_by_field_name("name");
    Some(match node.kind() {
        "namespace_declaration" => Found::new("namespace", name()?, &["declaration_list"]),
        FILE_SCOPED_NAMESPACE => {
            let name = name()?;
            let mut found = Found::new("namespace", name, &[]);
            found.nested = node
                .named_children()
                .filter(|child| *child != name)
                .collect();
            found
        }
        "class_declaration" => Found::new("class", name()?, &["declaration_list"]),
        "struct_declaration" => Found::new("struct", name()?, &["declaration_list"]),
        "record_declaration" => Found::new("record", name()?, &["declaration_list"]),
        "interface_declaration" => Found::new("interface", name()?, &["declaration_list"]),
        "union_declaration" => Found::new("union", name()?, &["declaration_list"]),
        "enum_declaration" => Found::new("enum", name()?, &[]),
        "delegate_declaration" => Found::new("delegate", name()?, &[]),
        "extension_declaration" => {
            Found::new("extension", extension_name(node)?, &["extension_body"])
        }
        "method_declaration" | "local_function_statement" => Found::new(
            "function",
            signature(node, String::new(), name()?),
            &["block"],
        ),
        "constructor_declaration" => Found::new(
            "constructor",
            signature(node, String::new(), name()?),
            &["block"],
        ),
        "destructor_declaration" => Found::new(
            "finalizer",
            signature(node, "~".to_owned(), name()?),
            &["block"],
        ),
        "operator_declaration" => {
            let operator = node.child_by_field_name("operator")?;
            Found::new(
                "operator",
                signature(node, "operator ".to_owned(), operator),
                &["block"],
            )
        }
        "conversion_operator_declaration" => {
            let conversion = node
                .children()
                .find(|child| matches!(child.kind(), "implicit" | "explicit"))?
                .kind();
            let target = node.child_by_field_name("type")?;
            Found::new(
                "operator",
                signature(node, format!("{conversion} operator "), target),
                &["block"],
            )
        }
        "indexer_declaration" => {
            let this = node.children().find(|child| child.kind() == "this")?;
            Found::new(
                "indexer",
                signature(node, String::new(), this),
                &["accessor_list"],
            )
        }
        "property_declaration" => Found::new("property", member_name(node)?, &["accessor_list"]),
        "event_declaration" => Found::new("event", member_name(node)?, &["accessor_list"]),
        "event_field_declaration" => Found::new("event", declared_names(node)?, &[]),
        "field_declaration" => Found::new("field", declared_names(node)?, &[]),
        _ => return None,
    })
}

/// `IShop.` of a member that implements an interface explicitly.
fn explicit_interface(node: Node<'_>) -> Option<Node<'_>> {
    node.named_children()
        .find(|child| child.kind() == "explicit_interface_specifier")
}

/// `Add(Item, ref int)`, `Get<T>(string)`, `this[int]`: the name with its
/// type parameters and the types of its parameters, as C# doc comments refer
/// to a method, so that overloads have names of their own. The hash leaves out
/// what the name says, so that a method pairs by its body when only a type
/// in its signature changed.
fn signature<'t>(node: Node<'t>, prefix: String, base: Node<'t>) -> Name<'t> {
    let mut excluded = vec![base];
    let mut text = prefix;
    if let Some(interface) = explicit_interface(node) {
        text.insert_str(0, interface.text());
        excluded.push(interface);
    }
    text.push_str(base.text());
    if let Some(parameters) = node.child_by_field_name("type_parameters") {
        text.push_str(parameters.text());
        excluded.push(parameters);
    }
    if let Some(parameters) = node.child_by_field_name("parameters") {
        let (open, close) = if parameters.kind() == "bracketed_parameter_list" {
            ('[', ']')
        } else {
            ('(', ')')
        };
        let types = parameter_types(parameters);
        let spelled: Vec<String> = types
            .iter()
            .map(|(passing, declared)| format!("{passing}{}", declared.text()))
            .collect();
        text.push(open);
        text.push_str(&spelled.join(", "));
        text.push(close);
        excluded.extend(types.into_iter().map(|(_, declared)| declared));
    }
    Name::Composed { text, excluded }
}

/// The type of each parameter, with the `ref`, `out` or `in` it is passed by:
/// overloads can differ by that alone.
fn parameter_types(parameters: Node<'_>) -> Vec<(&'static str, Node<'_>)> {
    parameters
        .named_children()
        .filter_map(|child| {
            if child.kind() == "parameter" {
                Some((passing(child), child.child_by_field_name("type")?))
            } else {
                // The grammar gives a `params` parameter no node of its own.
                (child.field_name() == Some("type")).then_some(("", child))
            }
        })
        .collect()
}

fn passing(parameter: Node) -> &'static str {
    parameter
        .named_children()
        .filter(|child| child.kind() == "modifier")
        .find_map(|modifier| match modifier.text() {
            "ref" => Some("ref "),
            "out" => Some("out "),
            "in" => Some("in "),
            _ => None,
        })
        .unwrap_or_default()
}

/// `extension(Cart)` of the block `extension(Cart cart) { … }`.
fn extension_name(node: Node<'_>) -> Option<Name<'_>> {
    let extended = node
        .named_children()
        .find(|child| child.kind() == "receiver_parameter")?
        .child_by_field_name("type")?;
    Some(Name::Composed {
        text: format!("extension({})", extended.text()),
        excluded: vec![extended],
    })
}

fn member_name(node: Node<'_>) -> Option<Name<'_>> {
    let name = node.child_by_field_name("name")?;
    Some(match explicit_interface(node) {
        Some(interface) => Name::Composed {
            text: format!("{}{}", interface.text(), name.text()),
            excluded: vec![interface, name],
        },
        None => name.into(),
    })
}

/// `x, y` of `int x, y;`: one declaration is one entity.
fn declared_names(node: Node<'_>) -> Option<Name<'_>> {
    let names: Vec<Node> = node
        .named_children()
        .find(|child| child.kind() == "variable_declaration")?
        .named_children()
        .filter(|child| child.kind() == "variable_declarator")
        .filter_map(|declarator| declarator.child_by_field_name("name"))
        .collect();
    if let [name] = names[..] {
        return Some(name.into());
    }
    let listed: Vec<&str> = names.iter().map(|name| name.text()).collect();
    Some(Name::Composed {
        text: listed.join(", "),
        excluded: names,
    })
}

#[cfg(test)]
mod tests {
    use super::{CSharp, GRAMMAR, csharp_statements};
    use crate::extract::{Entity, ids};
    use crate::languages::{LanguagePlugin, Languages, TestCandidate, statement_kind_names};
    use crate::syntax::Syntax;
    use crate::tokens::parse_tree;

    fn extract(source: &str) -> Vec<Entity> {
        Languages::default()
            .extract_entities("a.cs", source)
            .expect("entities")
    }

    fn kinds_and_names(entities: &[Entity]) -> Vec<(&str, &str)> {
        entities
            .iter()
            .map(|entity| (entity.kind.as_str(), entity.name.as_str()))
            .collect()
    }

    #[test]
    fn declarations_are_namespaces_types_and_members() {
        let source = "\
using System;

namespace Shop.Billing
{
    public class Cart : IDisposable
    {
        private readonly List<Item> items = new();
        private int x, y;
        public event EventHandler Changed;
        public event EventHandler Closed { add { } remove { } }
        public int Count => items.Count;
        public string Name { get; set; } = \"\";
        public Cart(int id) { }
        ~Cart() { }
        public Item this[int index] => items[index];
        public void Clear() { }
        public static Cart operator +(Cart left, Cart right) => left;
        public static implicit operator int(Cart cart) => cart.Count;
        class Line { }
    }
    struct Money { }
    record Item(string Name, int Price);
    interface IPriced { int Price { get; } int Cost(int count); }
    enum Size { Small, Large }
    delegate int Pricing(Item item);
}
";
        assert_eq!(
            kinds_and_names(&extract(source)),
            [
                ("namespace", "Shop.Billing"),
                ("class", "Cart"),
                ("field", "items"),
                ("field", "x, y"),
                ("event", "Changed"),
                ("event", "Closed"),
                ("property", "Count"),
                ("property", "Name"),
                ("constructor", "Cart(int)"),
                ("finalizer", "~Cart()"),
                ("indexer", "this[int]"),
                ("method", "Clear()"),
                ("operator", "operator +(Cart, Cart)"),
                ("operator", "implicit operator int(Cart)"),
                ("class", "Line"),
                ("struct", "Money"),
                ("record", "Item"),
                ("interface", "IPriced"),
                ("property", "Price"),
                ("method", "Cost(int)"),
                ("enum", "Size"),
                ("delegate", "Pricing"),
            ]
        );
    }

    #[test]
    fn overloads_are_told_apart_by_their_parameter_types() {
        let source = "\
class Cart
{
    void Add(Item item) { }
    void Add(Item item, int count = 1) { }
    void Add(Dictionary<string, int> counts) { }
    void Add(ref int count) { }
    void Add(params Item[] items) { }
    void Add<T>(T item) { }
    void ICollection<Item>.Add(Item item) { }
}
static class Carts
{
    static int Total(this Cart cart) => 0;
}
";
        let entities = extract(source);
        assert_eq!(
            ids(&entities),
            [
                "a.cs::class::Cart",
                "a.cs::class::Cart::Add(Item)",
                "a.cs::class::Cart::Add(Item,int)",
                "a.cs::class::Cart::Add(Dictionary<string,int>)",
                "a.cs::class::Cart::Add(ref int)",
                "a.cs::class::Cart::Add(Item[])",
                "a.cs::class::Cart::Add<T>(T)",
                "a.cs::class::Cart::ICollection<Item>.Add(Item)",
                "a.cs::class::Carts",
                "a.cs::class::Carts::Total(Cart)",
            ]
        );
    }

    #[test]
    fn the_base_name_of_a_method_has_no_types() {
        for (name, base) in [
            ("Add(Item, int)", "Add"),
            ("Add((int, int), Item)", "Add"),
            ("Get<T>(string)", "Get"),
            ("this[int]", "this"),
            ("ICollection<Item>.Add(Item)", "ICollection<Item>.Add"),
            ("operator >(Cart, Cart)", "operator >"),
            ("operator <(Cart, Cart)", "operator <"),
            ("Cart", "Cart"),
        ] {
            assert_eq!(CSharp.base_name(name), base, "{name}");
        }
    }

    #[test]
    fn both_forms_of_namespace_hold_their_types() {
        let types = "class Cart { int count; }\nenum Size { Small }\n";
        let expected = [
            "a.cs::namespace::Shop",
            "a.cs::namespace::Shop::Cart",
            "a.cs::namespace::Shop::Cart::count",
            "a.cs::namespace::Shop::Size",
        ];
        for source in [
            format!("namespace Shop\n{{\n{types}}}\n"),
            format!("namespace Shop;\n\nusing System;\n\n{types}"),
        ] {
            assert_eq!(ids(&extract(&source)), expected, "{source}");
        }
    }

    #[test]
    fn locals_are_statements_but_local_functions_nest() {
        let source = "\
class Cart
{
    int Total()
    {
        var total = 0;
        int Price(Item item) => item.Price;
        return total;
    }
}
";
        assert_eq!(
            ids(&extract(source)),
            [
                "a.cs::class::Cart",
                "a.cs::class::Cart::Total()",
                "a.cs::class::Cart::Total()::Price(Item)",
            ]
        );
    }

    #[test]
    fn comments_and_attributes_belong_to_the_declaration_below() {
        let entity = "/// <summary>A cart.</summary>\n[Serializable]\n// Kept small.\n[Obsolete(\"no\")]\npublic class Cart { }";
        let source = format!("using System;\n\n{entity}\n");
        let entities = extract(&source);
        assert_eq!(
            source.get(entities[0].span.start_byte..entities[0].span.end_byte),
            Some(entity)
        );
    }

    #[test]
    fn directives_leave_the_declaration_around_them_whole() {
        let source = "\
class Cart
{
    #region Totals
    int Total(
#if TAXED
        int tax,
#endif
        int count)
    {
#if DEBUG
        Log();
#else
        Skip();
#endif
        return 0;
    }
    #endregion
    void Clear() { }
}
";
        let tree = parse_tree(&CSharp, source).expect("parse");
        assert!(!CSharp.has_syntax_error(&tree, source));
        assert_eq!(
            ids(&extract(source)),
            [
                "a.cs::class::Cart",
                "a.cs::class::Cart::Total(int,int)",
                "a.cs::class::Cart::Clear()",
            ]
        );
    }

    #[test]
    fn a_directive_is_a_statement_from_its_hash_to_the_end_of_its_line() {
        let source = "#if DEBUG\nusing A;\n#else\nusing B;\n#endif\n# pragma warning restore\n";
        let tree = parse_tree(&CSharp, source).expect("parse");
        let syntax = Syntax::new(tree, source, &GRAMMAR);
        let statements: Vec<_> = csharp_statements(syntax.root())
            .into_iter()
            .filter_map(|(range, _)| source.get(range))
            .collect();
        assert_eq!(
            statements,
            [
                "#if DEBUG",
                "using A;",
                "#else\nusing B;\n",
                "#endif",
                "# pragma warning restore",
            ]
        );
    }

    #[test]
    fn declarations_split_into_their_members() {
        let cases = [
            (
                "namespace Shop;\n\nusing System;\n\nclass A { }\n\nclass B { int b; }",
                "namespace Shop;",
                ["using_directive", "class_declaration", "class_declaration"].as_slice(),
            ),
            (
                "namespace Shop { class A { } }",
                "namespace Shop {",
                ["class_declaration"].as_slice(),
            ),
            (
                "class A { int a; int b; }",
                "class A {",
                ["field_declaration"; 2].as_slice(),
            ),
            (
                "enum E { A, B }",
                "enum E {",
                ["enum_member_declaration"; 2].as_slice(),
            ),
        ];
        for (source, head, kinds) in cases {
            let tree = parse_tree(&CSharp, source).expect("parse");
            let span = 0..source.len();
            let body = CSharp
                .declaration_body(&Syntax::new(tree.clone(), source, CSharp.grammar()), &span)
                .expect("body");
            assert_eq!(source.get(..body.head_end), Some(head), "{source}");
            let found = statement_kind_names(CSharp.grammar(), &body);
            assert_eq!(found, kinds, "{source}");
        }
    }

    /// The body of a member of a class, by the text of its head.
    #[test]
    fn members_split_into_statements_or_accessors() {
        let cases = [
            (
                "int F()\n{\n    // a\n    var x = 1;\n    return x;\n}",
                Some((
                    "int F()\n{",
                    ["comment", "local_declaration_statement", "return_statement"].as_slice(),
                )),
            ),
            (
                "int Name { get { return n; } set { n = value; } }",
                Some(("int Name {", ["accessor_declaration"; 2].as_slice())),
            ),
            ("Func<int> F => () => { return 1; };", None),
            ("Func<int> F() => () => { return 1; };", None),
        ];
        for (member, expected) in cases {
            let source = format!("class A\n{{\n{member}\n}}\n");
            let start = source.find(member).expect("member");
            let tree = parse_tree(&CSharp, &source).expect("parse");
            let body = CSharp.declaration_body(
                &Syntax::new(tree, source.as_str(), CSharp.grammar()),
                &(start..start + member.len()),
            );
            let found = body.as_ref().map(|body| {
                (
                    source.get(start..body.head_end).expect("head"),
                    statement_kind_names(CSharp.grammar(), body),
                )
            });
            let found = found
                .as_ref()
                .map(|(head, kinds)| (*head, kinds.as_slice()));
            assert_eq!(found, expected, "{member}");
        }
    }

    #[test]
    fn methods_with_a_test_attribute_are_tests() {
        let is_test = |kind, declaration| {
            CSharp.is_test(&TestCandidate {
                file: "CartTests.cs",
                kind,
                name: "Adds()",
                declaration,
                parent: None,
            })
        };
        for declaration in [
            "[Fact]\npublic void Adds() { }",
            "[Theory, InlineData(\"a]\", 1)]\npublic void Adds() { }",
            "[Trait(\"a\", \"b, [c\")]\n[Fact(Skip = \"later\")]\npublic void Adds() { }",
            "/// <summary>[no]</summary>\n[Test]\npublic void Adds() { }",
            "/* a */ [TestMethodAttribute] public void Adds() { }",
            "[NUnit.Framework.TestCase(1)]\npublic void Adds() { }",
        ] {
            assert!(is_test("method", declaration), "{declaration}");
        }
        for declaration in [
            "public void Adds() { }",
            "[Obsolete(\"Fact\")]\npublic void Adds() { }",
            "// [Fact]\npublic void Adds() { }",
            "public void Adds([Test] int count) { }",
            "[TestFixture] public void Adds() { }",
        ] {
            assert!(!is_test("method", declaration), "{declaration}");
        }
        assert!(!is_test("class", "[Test]\nclass Cart { }"));
    }

    #[test]
    fn an_unclosed_parameter_list_is_a_syntax_error() {
        let source = "class Broken\n{\n    void F( { }\n}\n";
        let tree = parse_tree(&CSharp, source).expect("parse");
        assert!(CSharp.has_syntax_error(&tree, source));
    }
}
