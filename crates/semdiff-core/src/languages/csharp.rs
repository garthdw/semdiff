use std::collections::HashMap;
use std::ops::Range;
use std::sync::LazyLock;

use tree_sitter::{Language as Grammar, Query};

use super::{
    Body, Chain, Comments, Export, Field, Implements, Import, LanguagePlugin, Locals, Manifest,
    ManifestDetails, Mentioned, ModuleRules, OpenedOwner, Qualifier, References, Slot, Start, Step,
    TestCandidate, UsedAs, Visit, bind_local, is_braced, signature_key, statements, walk_scoped,
};
use crate::extract::{Entity, Extractor, Found, Name};
use crate::syntax::{Syntax, SyntaxNode as Node};
use crate::tokens::LeafKind;

pub(super) static PLUGINS: &[&dyn LanguagePlugin] = &[&CSharp];

struct CSharp;

static GRAMMAR: LazyLock<Grammar> = LazyLock::new(|| tree_sitter_c_sharp::LANGUAGE.into());
static HIGHLIGHTS: LazyLock<Option<Query>> = LazyLock::new(|| {
    crate::languages::compile_query(&GRAMMAR, tree_sitter_c_sharp::HIGHLIGHTS_QUERY)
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

/// The kinds whose members are reached through them: types, and what groups
/// types.
const OWNERS: &[&str] = &[
    "namespace",
    "enum",
    "delegate",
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
            LeafKind::FieldName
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

    fn references(&self, syntax: &Syntax) -> References {
        let mut found = References::default();
        walk_scoped(
            (syntax.root(), Slot::default()),
            &mut found,
            FUNCTIONS,
            walk,
            |(function, _), bound| bind_locals(function, bound),
            |_, _| None,
        );
        found
    }

    /// An interface's members mostly have no body: its types implement them.
    fn declares_only(&self, parent_kind: &str, kind: &str, text: &str) -> bool {
        let accessor_lists = usize::from(matches!(kind, "property" | "indexer" | "event"));
        parent_kind == "interface"
            && !text.contains("=>")
            && text.matches('{').count() <= accessor_lists
    }

    /// A namespace says what a file shares, not its path.
    fn scope_of<'p>(&self, _path: &'p str) -> &'p str {
        "namespaces of C#"
    }

    fn module_rules(&self) -> ModuleRules {
        ModuleRules {
            namespace_kind: Some("namespace"),
            ..ModuleRules::default()
        }
    }

    /// A call spells no types, and an interface's member is not called by the
    /// interface it is declared for. A constructor is kept apart from its
    /// type, which has the same name.
    fn names_in_uses<'n>(&self, kind: &str, name: &'n str) -> Vec<&'n str> {
        match kind {
            "constructor" => signature_key(name).into_iter().collect(),
            "field" | "event" if name.contains(", ") => name.split(", ").collect(),
            _ => {
                let base = self.base_name(name);
                let member = without_interface(base);
                (member != name).then_some(member).into_iter().collect()
            }
        }
    }

    /// A project's files, which can hold `using`s for all of its code.
    fn is_manifest_name(&self, name: &str) -> bool {
        name.ends_with(".csproj")
            || matches!(name, "Directory.Build.props" | "Directory.Build.targets")
    }

    fn parse_manifest(&self, _name: &str, text: &str) -> Option<Manifest> {
        Some(Manifest {
            details: ManifestDetails::Opens(project_usings(text).collect()),
            ..Manifest::default()
        })
    }

    /// `using Shop;`, `using Cash = Shop.Money;` and `namespace Shop`; not
    /// `using var file = Open();`, which declares a local.
    fn is_import_line(&self, line: &str) -> bool {
        if line.starts_with("namespace ") {
            return true;
        }
        let line = line.strip_prefix("global ").unwrap_or(line);
        line.strip_prefix("using ").is_some_and(|opened| {
            let alias = opened.split_once('=').map(|(alias, _)| alias.trim());
            opened.contains(';')
                && !opened.contains('(')
                && alias.is_none_or(|alias| !alias.contains(char::is_whitespace))
        })
    }

    fn parameter_count(&self, name: &str) -> Option<usize> {
        let head = without_last_group(name, '(', ')')?;
        let parameters = name.get(head.len() + 1..name.len() - 1)?;
        let mut depth = 0_usize;
        let mut count = usize::from(!parameters.is_empty());
        for character in parameters.chars() {
            match character {
                '<' | '(' | '[' => depth += 1,
                '>' | ')' | ']' => depth = depth.saturating_sub(1),
                ',' if depth == 0 => count += 1,
                _ => {}
            }
        }
        Some(count)
    }

    fn mentioned<'n>(&self, kind: &str, name: &'n str) -> Mentioned<'n> {
        match kind {
            "namespace" | "operator" | "indexer" | "finalizer" | "extension" => Mentioned::Unnamed,
            "field" | "event" if name.contains(", ") => Mentioned::Unnamed,
            "constructor" => Mentioned::Called(self.base_name(name)),
            _ => Mentioned::Anywhere(without_interface(self.base_name(name))),
        }
    }

    fn lexical_super(&self) -> bool {
        true
    }

    fn owner_kinds(&self) -> &'static [&'static str] {
        OWNERS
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

/// What each `<Using Include="Shop" />` of a project file opens.
fn project_usings(project: &str) -> impl Iterator<Item = OpenedOwner> {
    project
        .split("<Using")
        .skip(1)
        .filter(|rest| rest.starts_with(char::is_whitespace))
        .filter_map(|rest| rest.split_once('>'))
        .filter_map(|(attributes, _)| {
            let value = |name: &str| {
                let (_, value) = attributes.split_once(&format!("{name}=\""))?;
                Some(value.split_once('"')?.0.to_owned())
            };
            Some(OpenedOwner {
                path: value("Include")?,
                alias: value("Alias"),
            })
        })
}

/// `Add` of `ICollection<Shop.Item>.Add`.
fn without_interface(name: &str) -> &str {
    let mut depth = 0_usize;
    let mut start = 0;
    for (at, character) in name.char_indices() {
        match character {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            '.' if depth == 0 => start = at + 1,
            _ => {}
        }
    }
    name.get(start..).unwrap_or(name)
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

/// The declarations of types, which can bind the parameters of a constructor.
const TYPE_DECLARATIONS: &[&str] = &[
    "class_declaration",
    "struct_declaration",
    "record_declaration",
    "interface_declaration",
    "union_declaration",
];

/// What binds names of its own: the uses in it are resolved against them.
const FUNCTIONS: &[&str] = &[
    "class_declaration",
    "struct_declaration",
    "record_declaration",
    "interface_declaration",
    "union_declaration",
    "extension_declaration",
    "delegate_declaration",
    "method_declaration",
    "local_function_statement",
    "constructor_declaration",
    "operator_declaration",
    "conversion_operator_declaration",
    "indexer_declaration",
    "property_declaration",
    "accessor_declaration",
    "lambda_expression",
    "anonymous_method_expression",
];

/// The generic types whose elements are of their one type argument.
const COLLECTIONS: &[&str] = &[
    "IEnumerable",
    "IAsyncEnumerable",
    "ICollection",
    "IList",
    "ISet",
    "IReadOnlyCollection",
    "IReadOnlyList",
    "IReadOnlySet",
    "IQueryable",
    "List",
    "HashSet",
    "SortedSet",
    "LinkedList",
    "Queue",
    "Stack",
    "Collection",
    "ObservableCollection",
    "ReadOnlyCollection",
    "ConcurrentBag",
    "ConcurrentQueue",
    "ConcurrentStack",
    "ImmutableArray",
    "ImmutableList",
    "ImmutableHashSet",
    "Span",
    "ReadOnlySpan",
    "Memory",
    "ReadOnlyMemory",
];

fn walk<'tree>(
    (node, slot): Visit<'tree, Slot<'tree>>,
    found: &mut References,
    children: &mut Vec<Visit<'tree, Slot<'tree>>>,
) {
    let kind = node.kind();
    let offset = node.start_byte();
    // The children that `walk` takes in as part of this node.
    let mut taken = Vec::new();
    match kind {
        "using_directive" => {
            open(node, found);
            return;
        }
        "explicit_interface_specifier" => {
            if let Some(path) = node.named_child(0).and_then(type_path) {
                found.push_as(offset, &path, Qualifier::None, UsedAs::Type);
            }
            return;
        }
        "identifier" if !binds(slot) => {
            found.push_as(offset, node.text(), Qualifier::None, used_as(node, slot));
            if slot.parent == "attribute" {
                let class = format!("{}Attribute", node.text());
                found.push_as(offset, &class, Qualifier::None, UsedAs::Type);
            }
        }
        "qualified_name" => {
            if let Some(path) = named_path(node) {
                found.push_as(offset, &path, Qualifier::None, UsedAs::Type);
            }
            taken.extend(node.child_by_field_name("name"));
        }
        "member_access_expression" | "member_binding_expression" => {
            if let Some(name) = node.child_by_field_name("name") {
                if let Some(chain) = receiver(node).and_then(chain_of) {
                    found.push_as(
                        name.start_byte(),
                        simple_name(name),
                        Qualifier::Chain(chain),
                        called_as(node),
                    );
                }
                taken.push(name);
                children.extend(
                    name.named_children()
                        .filter(|child| child.kind() == "type_argument_list")
                        .map(|arguments| (arguments, Slot::default())),
                );
            }
        }
        "object_creation_expression"
        | "implicit_object_creation_expression"
        | "primary_constructor_base_type" => {
            if let Some(built) = built_type(node) {
                construct(node, &built, found);
            }
        }
        // `cart[0]` uses the indexer `this[int]`.
        "element_access_expression" | "element_binding_expression" => {
            let indexed = if kind == "element_access_expression" {
                node.child_by_field_name("expression")
            } else {
                receiver(node)
            };
            if let Some(chain) = indexed.and_then(chain_of) {
                found.push(offset, "this", Qualifier::Chain(chain));
            }
        }
        // `Price = 1` of `new Item { Price = 1 }`.
        "assignment_expression" if slot.parent == "initializer_expression" => {
            if let Some(member) = node
                .child_by_field_name("left")
                .filter(|left| left.kind() == "identifier")
            {
                let built = node.parent().and_then(Node::parent).and_then(built_type);
                if let Some(built) = built {
                    let built = Qualifier::Chain(Chain::typed(built));
                    found.push(offset, member.text(), built);
                }
                taken.push(member);
            }
        }
        // `Price = 1` of `item with { Price = 1 }`.
        "with_initializer" => {
            if let Some(member) = node.named_child(0) {
                if let Some(value) = node.parent().and_then(chain_of) {
                    found.push(offset, member.text(), Qualifier::Chain(value));
                }
                taken.push(member);
            }
        }
        // `Price: 1` of `item is Item { Price: 1 }`.
        "subpattern" => {
            if let Some(member) = node
                .named_child(0)
                .filter(|member| member.kind() == "identifier" && node.named_child(1).is_some())
            {
                let matched = node
                    .parent()
                    .and_then(Node::parent)
                    .and_then(|pattern| pattern.child_by_field_name("type"))
                    .and_then(type_path);
                if let Some(matched) = matched {
                    let matched = Qualifier::Chain(Chain::typed(matched));
                    found.push(offset, member.text(), matched);
                }
                taken.push(member);
            }
        }
        "constructor_initializer" => {
            let declaring = declaring_type(node);
            if node.children().any(|child| child.kind() == "this") {
                if let Some(own) = declaring.and_then(|own| own.child_by_field_name("name")) {
                    construct(node, own.text(), found);
                }
            } else if let Some(base) = declaring.and_then(|own| supertypes(own).next()) {
                construct(node, &base, found);
            }
        }
        "method_declaration" | "local_function_statement" => {
            if let Some(name) = node.child_by_field_name("name") {
                let returned = node
                    .child_by_field_name("returns")
                    .or_else(|| node.child_by_field_name("type"));
                if let Some((returned, is_promised)) = returned.and_then(returned_type) {
                    found.returns.push((name.start_byte(), returned));
                    if is_promised {
                        found.promised.push(name.start_byte());
                    }
                }
                if let Some(extended) = extended_type(node) {
                    found.owner_types.push((name.start_byte(), extended));
                }
            }
        }
        "extension_declaration" => {
            let extended = node
                .named_children()
                .find(|child| child.kind() == "receiver_parameter")
                .and_then(|receiver| receiver.child_by_field_name("type"))
                .and_then(type_path);
            if let Some(extended) = extended {
                found.owner_types.push((offset, extended));
            }
        }
        "property_declaration" | "event_declaration" => {
            let declared = node.child_by_field_name("type").and_then(type_path);
            found
                .value_types
                .extend(declared.map(|declared| (offset, declared)));
        }
        "field_declaration" | "event_field_declaration" => {
            let declared = node
                .named_children()
                .find(|child| child.kind() == "variable_declaration")
                .and_then(|declaration| declaration.child_by_field_name("type"))
                .and_then(type_path);
            found
                .value_types
                .extend(declared.map(|declared| (offset, declared)));
        }
        _ if TYPE_DECLARATIONS.contains(&kind) => {
            found
                .implements
                .extend(supertypes(node).map(|supertype| Implements {
                    offset,
                    supertype,
                    inherits: true,
                }));
            // The parameters of a record are properties of it.
            if kind == "record_declaration" {
                found
                    .fields
                    .extend(parameters_of(node).filter_map(|(name, declared)| {
                        Some(Field {
                            offset,
                            name: Some(name.text().to_owned()),
                            declared: type_path(declared?)?,
                        })
                    }));
            }
        }
        "base_list" => {
            // `Cart(int id) : Base(id)` calls the constructor of its base.
            let calls_base = node
                .named_children()
                .any(|child| child.kind() == "argument_list");
            if calls_base && let Some(base) = node.named_child(0).and_then(type_path) {
                construct(node, &base, found);
            }
        }
        _ => {}
    }
    children.extend(
        node.named_children()
            .filter(|child| !taken.contains(child))
            .map(|child| {
                let slot = Slot {
                    parent: kind,
                    field: child.field_name(),
                };
                (child, slot)
            }),
    );
}

/// Whether the name in `slot` declares a name, or labels an argument, rather
/// than using one. What binds a local is not told apart: no use of a local is
/// kept.
fn binds(slot: Slot) -> bool {
    match slot.field {
        Some("name") => slot.parent != "attribute",
        Some("alias" | "label") => true,
        _ => matches!(slot.parent, "labeled_statement" | "goto_statement"),
    }
}

/// `using Shop;` and `using static Shop.Money;` open what they name, and
/// `using Cash = Shop.Money;` names it; with `global`, for every file.
fn open(directive: Node, found: &mut References) {
    let alias = directive.child_by_field_name("name");
    let Some(module) = directive
        .named_children()
        .filter(|child| Some(*child) != alias)
        .find_map(type_path)
    else {
        return;
    };
    let is_global = directive.children().any(|child| child.kind() == "global");
    match (alias.map(|alias| alias.text().to_owned()), is_global) {
        (None, false) => found.globs.push((module, None)),
        (None, true) => found.exports.push(Export::All { module }),
        (Some(alias), false) => found.imports.push(Import {
            local: Some(alias),
            module,
            member: None,
            within: None,
        }),
        (Some(name), true) => found.exports.push(Export::Alias {
            name,
            module: Some(module),
            member: None,
            offset: None,
        }),
    }
}

/// The use of a constructor of the type `built` spells by `creation`.
fn construct(creation: Node, built: &str, found: &mut References) {
    let name = built.rsplit('.').next().unwrap_or(built);
    found.push_as(
        creation.start_byte(),
        &format!("{name}("),
        Qualifier::Chain(Chain::typed(built)),
        // `new Item { … }` passes none.
        UsedAs::Call(argument_count(creation).unwrap_or_default()),
    );
}

/// How many arguments the argument list of `call` has.
fn argument_count(call: Node) -> Option<usize> {
    let arguments = call
        .named_children()
        .find(|child| child.kind() == "argument_list")?;
    Some(
        arguments
            .named_children()
            .filter(|child| child.kind() == "argument")
            .count(),
    )
}

/// What the bare name `node` in `slot` is used as.
fn used_as<'tree>(node: Node<'tree>, slot: Slot<'tree>) -> UsedAs {
    let generic = node
        .parent()
        .filter(|parent| parent.kind() == "generic_name");
    let (named, slot) = match generic {
        Some(generic) => (
            generic,
            Slot {
                parent: generic.parent().map_or("", |parent| parent.kind()),
                field: generic.field_name(),
            },
        ),
        None => (node, slot),
    };
    let is_type = match slot.field {
        Some("type" | "returns") => true,
        Some("name") => slot.parent == "attribute",
        Some("right") => matches!(slot.parent, "as_expression" | "is_expression"),
        _ => matches!(slot.parent, "base_list" | "type_argument_list"),
    };
    if is_type {
        UsedAs::Type
    } else {
        called_as(named)
    }
}

/// What the function of a call is used as: `node`, if it is one.
fn called_as(node: Node) -> UsedAs {
    node.parent()
        .filter(|parent| {
            parent.kind() == "invocation_expression"
                && parent.child_by_field_name("function") == Some(node)
        })
        .and_then(argument_count)
        .map_or(UsedAs::Any, UsedAs::Call)
}

/// The type a creation builds a value of, where the creation, or the
/// declaration it is the value of or is returned by, spells it.
fn built_type(creation: Node) -> Option<String> {
    match creation.kind() {
        "object_creation_expression" | "primary_constructor_base_type" => {
            named_path(creation.child_by_field_name("type")?)
        }
        "implicit_object_creation_expression" => {
            let holder = creation.parent()?;
            let declaration = match holder.kind() {
                "variable_declarator" => holder.parent()?,
                "property_declaration" => holder,
                "arrow_expression_clause" | "return_statement" => {
                    std::iter::successors(Some(holder), |node| node.parent())
                        .find(|node| FUNCTIONS.contains(&node.kind()))?
                }
                _ => return None,
            };
            // A lambda or an accessor spells no type here.
            let declared = declaration
                .child_by_field_name("returns")
                .or_else(|| declaration.child_by_field_name("type"))?;
            let (built, _) = returned_type(declared)?;
            Some(built)
        }
        _ => None,
    }
}

/// The declaration of the type around `node`.
fn declaring_type(node: Node<'_>) -> Option<Node<'_>> {
    std::iter::successors(node.parent(), |node| node.parent())
        .find(|node| TYPE_DECLARATIONS.contains(&node.kind()))
}

/// The types in the base list of the type `declaration`, base class first.
fn supertypes(declaration: Node<'_>) -> impl Iterator<Item = String> {
    declaration
        .named_children()
        .filter(|child| child.kind() == "base_list")
        .flat_map(Node::named_children)
        .filter_map(|supertype| {
            named_path(if supertype.kind() == "primary_constructor_base_type" {
                supertype.child_by_field_name("type")?
            } else {
                supertype
            })
        })
}

/// The name and the type of each parameter of `function`.
fn parameters_of(function: Node<'_>) -> impl Iterator<Item = (Node<'_>, Option<Node<'_>>)> {
    function
        .named_children()
        .filter(|child| {
            matches!(
                child.kind(),
                "parameter_list" | "bracketed_parameter_list" | "receiver_parameter"
            )
        })
        .flat_map(|list| {
            // The grammar gives a `params` parameter no node of its own.
            std::iter::once(list).chain(
                list.named_children()
                    .filter(|child| child.kind() == "parameter"),
            )
        })
        .filter_map(|parameter| {
            Some((
                parameter.child_by_field_name("name")?,
                parameter.child_by_field_name("type"),
            ))
        })
}

/// `Item` of `static void Show(this Item item)`.
fn extended_type(method: Node) -> Option<String> {
    let first = method
        .child_by_field_name("parameters")?
        .named_children()
        .find(|child| child.kind() == "parameter")?;
    first
        .named_children()
        .any(|child| child.kind() == "modifier" && child.text() == "this")
        .then(|| type_path(first.child_by_field_name("type")?))?
}

/// The type a function returns, and whether its call has to be awaited for it.
fn returned_type(declared: Node) -> Option<(String, bool)> {
    let is_task =
        declared.kind() == "generic_name" && matches!(simple_name(declared), "Task" | "ValueTask");
    if is_task {
        Some((type_path(only_argument(declared)?)?, true))
    } else {
        Some((type_path(declared)?, false))
    }
}

/// `Item` of `List<Item>`.
fn only_argument(generic: Node<'_>) -> Option<Node<'_>> {
    let arguments = generic
        .named_children()
        .find(|child| child.kind() == "type_argument_list")?;
    arguments
        .named_child(1)
        .is_none()
        .then(|| arguments.named_child(0))?
}

/// `Get` of `Get<Item>`.
fn simple_name(name: Node<'_>) -> &str {
    if name.kind() == "generic_name" {
        name.named_child(0).unwrap_or(name).text()
    } else {
        name.text()
    }
}

/// A type as the path of what a value of it has the members of: `Item[]` for a
/// collection of `Item`, `Item` for `Item?`.
fn type_path(node: Node) -> Option<String> {
    match node.kind() {
        "nullable_type" | "ref_type" | "scoped_type" => {
            type_path(node.child_by_field_name("type")?)
        }
        "array_type" => {
            let element = type_path(node.child_by_field_name("type")?)?;
            Some(format!("{element}[]"))
        }
        "generic_name" if COLLECTIONS.contains(&simple_name(node)) => {
            let element = type_path(only_argument(node)?)?;
            Some(format!("{element}[]"))
        }
        "predefined_type" => Some(node.text().to_owned()),
        _ => named_path(node),
    }
}

/// The path of the names that spell a type or a namespace, without its type
/// arguments: `Shop.Cart` of `global::Shop.Cart<Item>`.
fn named_path(node: Node) -> Option<String> {
    match node.kind() {
        "identifier" | "generic_name" => Some(simple_name(node).to_owned()),
        "qualified_name" => {
            let qualifier = named_path(node.child_by_field_name("qualifier")?)?;
            let name = simple_name(node.child_by_field_name("name")?);
            Some(format!("{qualifier}.{name}"))
        }
        "alias_qualified_name" => Some(simple_name(node.child_by_field_name("name")?).to_owned()),
        _ => None,
    }
}

/// What the member `node` names is a member of: `cart` of `cart.Total`, and of
/// the `.Total` in `cart?.Total`.
fn receiver(node: Node<'_>) -> Option<Node<'_>> {
    if node.kind() == "member_access_expression" {
        return node.child_by_field_name("expression");
    }
    std::iter::successors(node.parent(), |node| node.parent())
        .filter(|outer| outer.kind() == "conditional_access_expression")
        .filter_map(|access| access.child_by_field_name("condition"))
        .find(|condition| condition.end_byte() <= node.start_byte())
}

/// The value `node` stands for as a chain of members and calls. A loop down
/// to the start of the chain, as calls can be chained deeper than a thread's
/// stack has room to recurse.
fn chain_of(node: Node) -> Option<Chain> {
    let mut steps = Vec::new();
    let mut node = node;
    let start = loop {
        match node.kind() {
            "this" => break Start::Own,
            "base" => break Start::Super(None),
            "identifier" | "generic_name" => break Start::Named(simple_name(node).to_owned()),
            "alias_qualified_name" => break Start::Named(named_path(node)?),
            "member_access_expression" | "member_binding_expression" => {
                let name = simple_name(node.child_by_field_name("name")?);
                // The value of a finished task.
                steps.push(if name == "Result" {
                    Step::Awaited
                } else {
                    Step::Field(name.to_owned())
                });
                node = receiver(node)?;
            }
            "element_access_expression" => {
                steps.push(Step::Element);
                node = node.child_by_field_name("expression")?;
            }
            "element_binding_expression" => {
                steps.push(Step::Element);
                node = receiver(node)?;
            }
            "invocation_expression" => {
                let function = node.child_by_field_name("function")?;
                match function.kind() {
                    "identifier" | "generic_name" => {
                        break Start::Returned(simple_name(function).to_owned());
                    }
                    "member_access_expression" | "member_binding_expression" => {
                        let name = simple_name(function.child_by_field_name("name")?);
                        if name != "ConfigureAwait" {
                            steps.push(Step::Call(name.to_owned()));
                        }
                        node = receiver(function)?;
                    }
                    _ => return None,
                }
            }
            "object_creation_expression" | "implicit_object_creation_expression" => {
                break Start::Type(built_type(node)?);
            }
            "cast_expression" => break Start::Type(type_path(node.child_by_field_name("type")?)?),
            "as_expression" => break Start::Type(type_path(node.child_by_field_name("right")?)?),
            "await_expression" => {
                steps.push(Step::Awaited);
                node = node.named_child(0)?;
            }
            // `a?.b` stands for its `.b`, whose receiver is `a`.
            "conditional_access_expression" => node = node.named_children().last()?,
            "parenthesized_expression" | "postfix_unary_expression" | "with_expression" => {
                node = node.named_child(0)?;
            }
            _ => return None,
        }
    };
    let mut steps = steps.into_iter().rev().peekable();
    let start = match start {
        // A path can go through a namespace, which has a name of its own only
        // as a whole.
        Start::Named(mut path) => {
            while let Some(Step::Field(name)) = steps.next_if(|step| matches!(step, Step::Field(_)))
            {
                path.push('.');
                path.push_str(&name);
            }
            Start::Named(path)
        }
        other => other,
    };
    Some(steps.fold(Chain::from(start), Chain::then))
}

/// The names `function` binds, not those of the functions in it.
fn bind_locals<'s>(function: Node<'s>, bound: &mut Locals<'s>) {
    for (name, declared) in parameters_of(function) {
        bind_local(bound, name.text(), typed(declared), 0);
    }
    for parameter in function
        .named_children()
        .filter(|child| child.kind() == "type_parameter_list")
        .flat_map(Node::named_children)
        .filter_map(|parameter| parameter.child_by_field_name("name"))
    {
        bind_local(bound, parameter.text(), None, 0);
    }
    // The fields of a type are no locals.
    if TYPE_DECLARATIONS.contains(&function.kind()) || function.kind() == "extension_declaration" {
        return;
    }
    for node in function.named_descendants_without(|node| FUNCTIONS.contains(&node.kind())) {
        bind_names(node, bound);
    }
}

/// The type `declared` spells, unless it is `var`.
fn typed(declared: Option<Node>) -> Option<Chain> {
    declared.and_then(type_path).map(Chain::typed)
}

/// The names `node` itself binds.
fn bind_names<'s>(node: Node<'s>, bound: &mut Locals<'s>) {
    let declared = || typed(node.child_by_field_name("type"));
    match node.kind() {
        "implicit_parameter" => bind_local(bound, node.text(), None, 0),
        "variable_declaration" => {
            for declarator in node
                .named_children()
                .filter(|child| child.kind() == "variable_declarator")
            {
                if let Some(name) = declarator.child_by_field_name("name") {
                    let value = declared().or_else(|| {
                        let value = declarator.named_children().last()?;
                        (value != name).then(|| chain_of(value))?
                    });
                    bind_local(bound, name.text(), value, 0);
                }
            }
        }
        "foreach_statement" => {
            if let Some(name) = node
                .child_by_field_name("left")
                .filter(|left| left.kind() == "identifier")
            {
                let element = declared().or_else(|| {
                    let collection = chain_of(node.child_by_field_name("right")?)?;
                    Some(collection.then(Step::Element))
                });
                bind_local(bound, name.text(), element, 0);
            }
        }
        "declaration_pattern"
        | "declaration_expression"
        | "recursive_pattern"
        | "catch_declaration"
        | "from_clause"
        | "join_clause"
        | "join_into_clause"
        | "let_clause"
        | "query_expression"
        | "list_pattern"
        | "var_pattern"
        | "parenthesized_variable_designation" => {
            for name in node.children_by_field_name("name") {
                bind_local(bound, name.text(), declared(), 0);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::{CSharp, GRAMMAR, csharp_statements, project_usings};
    use crate::extract::{Entity, ids};
    use crate::languages::{
        LanguagePlugin, Languages, Mentioned, TestCandidate, statement_kind_names,
    };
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
    fn a_use_spells_an_entity_without_its_types_or_interface() {
        for (kind, name, names, mentioned) in [
            (
                "method",
                "Get<T>(string)",
                &["Get"][..],
                Mentioned::Anywhere("Get"),
            ),
            (
                "method",
                "ICollection<Shop.Item>.Add(Item)",
                &["Add"],
                Mentioned::Anywhere("Add"),
            ),
            (
                "constructor",
                "Cart(int)",
                &["Cart("],
                Mentioned::Called("Cart"),
            ),
            ("indexer", "this[int]", &["this"], Mentioned::Unnamed),
            ("field", "x, y", &["x", "y"], Mentioned::Unnamed),
            ("class", "Cart", &[], Mentioned::Anywhere("Cart")),
        ] {
            assert_eq!(CSharp.names_in_uses(kind, name), names, "{name}");
            assert_eq!(CSharp.mentioned(kind, name), mentioned, "{name}");
        }
    }

    #[test]
    fn the_parameters_of_a_name_are_counted_past_its_generic_types() {
        for (name, count) in [
            ("Clear()", Some(0)),
            ("Add(Item)", Some(1)),
            ("Get<T, U>((int, int), Dictionary<T, U>, int[,])", Some(3)),
            ("Count", None),
        ] {
            assert_eq!(CSharp.parameter_count(name), count, "{name}");
        }
    }

    #[test]
    fn a_using_directive_is_told_from_a_using_statement() {
        for line in [
            "using Shop.Text;",
            "global using static Shop.Money;",
            "using Cash = Shop.Money;",
            "namespace Shop.Text;",
            "namespace Shop.Text {",
        ] {
            assert!(CSharp.is_import_line(line), "{line}");
        }
        for line in [
            "using var text = file;",
            "using Reader text = file;",
            "using (text)",
            "text.Clear();",
        ] {
            assert!(!CSharp.is_import_line(line), "{line}");
        }
    }

    #[test]
    fn a_project_file_opens_what_its_usings_include() {
        let project = "<Using Include=\"Shop\" Static=\"true\" />\n<Using Remove=\"System\" />\n<Using\n  Alias=\"Cash\"\n  Include=\"Shop.Money\"></Using>";
        let opened: Vec<_> = project_usings(project)
            .map(|owner| (owner.path, owner.alias))
            .collect();
        assert_eq!(
            opened,
            [
                ("Shop".to_owned(), None),
                ("Shop.Money".to_owned(), Some("Cash".to_owned())),
            ]
        );
    }

    #[test]
    fn an_interface_member_without_a_body_only_declares() {
        for (kind, text, declares) in [
            ("method", "int Cost(int count);", true),
            ("property", "int Price { get; }", true),
            ("property", "int Price { get { return 1; } }", false),
            ("method", "int Cost() { Log(); }", false),
            ("method", "int Cost() => 1;", false),
        ] {
            assert_eq!(
                CSharp.declares_only("interface", kind, text),
                declares,
                "{text}"
            );
        }
        assert!(!CSharp.declares_only("class", "method", "abstract int Cost();"));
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
