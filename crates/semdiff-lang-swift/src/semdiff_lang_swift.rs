use std::collections::HashSet;
use std::ops::Range;
use std::sync::LazyLock;

use tree_sitter::{Language as Grammar, Query};

use semdiff_lang_api::extract::{Entity, Extractor, Found, Name};
use semdiff_lang_api::syntax::{Syntax, SyntaxNode as Node};
use semdiff_lang_api::tokens::LeafKind;
use semdiff_lang_api::{
    Chain, Comments, FileIndex, GraphRules, Implements, LanguageGraph, LanguageInfo,
    LanguagePlugin, Locals, Manifest, Qualifier, References, Scoping, Slot, Start, Step,
    TestCandidate, Visit, directory_of, join, statements_through, walk_scoped,
};

pub static PLUGINS: &[&dyn LanguagePlugin] = &[&Swift];

struct Swift;

static GRAMMAR: LazyLock<Grammar> = LazyLock::new(|| tree_sitter_swift::LANGUAGE.into());
static HIGHLIGHTS: LazyLock<Option<Query>> = LazyLock::new(|| {
    semdiff_lang_api::compile_query(&GRAMMAR, tree_sitter_swift::HIGHLIGHTS_QUERY)
});

/// Entity kinds whose functions are methods.
const TYPES: &[&str] = &["class", "struct", "enum", "actor", "extension", "protocol"];

static INFO: LanguageInfo = LanguageInfo {
    comments: Comments::SLASH,
    string_text_kinds: &["line_str_text", "multi_line_str_text"],
    identifier_kinds: &["simple_identifier", "type_identifier"],
    bare_block_kinds: &["statements"],
    ..LanguageInfo::new("swift", "Swift", &["swift"])
};

static RULES: GraphRules = GraphRules {
    constructor_kinds: &["class", "struct", "enum", "actor"],
    owner_kinds: TYPES,
    ..GraphRules::DEFAULT
};

impl LanguagePlugin for Swift {
    fn info(&self) -> &LanguageInfo {
        &INFO
    }

    fn graph(&self) -> Option<&dyn LanguageGraph> {
        Some(self)
    }

    fn grammar(&self) -> &'static Grammar {
        &GRAMMAR
    }

    fn highlights_query(&self) -> Option<&'static Query> {
        HIGHLIGHTS.as_ref()
    }

    fn extract_entities(&self, path: &str, syntax: &Syntax) -> Option<Vec<Entity>> {
        let mut extractor =
            Extractor::code(path, syntax.source(), self.info().comments).methods_in(TYPES);
        extractor.walk(syntax.root(), swift_entity);
        Some(extractor.finish())
    }

    /// `item.price` is not a use of a variable `price`.
    fn leaf_kind(&self, node: Node) -> LeafKind {
        if node.field_name() == Some("suffix")
            && node
                .parent()
                .is_some_and(|parent| parent.kind() == "navigation_suffix")
        {
            LeafKind::FieldName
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

    fn is_block_statement(&self, kind: &str) -> bool {
        matches!(
            kind,
            "block"
                | "if_statement"
                | "for_statement"
                | "while_statement"
                | "repeat_while_statement"
                | "do_statement"
                | "guard_statement"
        )
    }
}

impl LanguageGraph for Swift {
    fn rules(&self) -> &GraphRules {
        &RULES
    }

    fn references(&self, syntax: &Syntax) -> References {
        let mut found = References::default();
        let mut in_types = HashSet::new();
        walk_scoped(
            (syntax.root(), Context::default()),
            &mut found,
            FUNCTIONS,
            &SCOPING,
            |visit, found, children| walk(visit, found, children, &mut in_types),
            |(function, _), bound| bind_locals(function, bound),
            |_, _| None,
        );
        // A name in a type that no local binds can be a member of the type,
        // used without `self`.
        let implicit: Vec<(usize, String)> = found
            .references
            .iter()
            .filter(|reference| {
                matches!(reference.qualifier, Qualifier::None)
                    && in_types.contains(&reference.offset)
            })
            .map(|reference| (reference.offset, reference.name.clone()))
            .collect();
        for (offset, name) in implicit {
            found.push(offset, &name, Qualifier::own());
        }
        found
    }

    /// A protocol's members have no body: its conformers implement them.
    fn declares_only(&self, parent_kind: &str, _kind: &str, _text: &str) -> bool {
        parent_kind == "protocol"
    }

    /// `import Shop` names the target `Sources/Shop` of the nearest
    /// `Package.swift`.
    fn resolve_module<'a>(
        &self,
        from: &str,
        module: &str,
        files: &FileIndex<'a>,
    ) -> Option<&'a str> {
        let (directory, _) = files.manifest(from, "Package.swift")?;
        files.scope(&join(directory, &format!("Sources/{module}")))
    }

    /// The files of a package's target (`Sources/<Target>` or
    /// `Tests/<Target>`) share their symbols without importing them, and so
    /// do those of any other directory.
    fn scope_of<'p>(&self, path: &'p str) -> &'p str {
        let directory = directory_of(path);
        let mut segments = Vec::new();
        let mut start = 0;
        for segment in directory.split('/') {
            segments.push((start, segment));
            start += segment.len() + 1;
        }
        segments
            .windows(2)
            .rev()
            .find_map(|pair| match pair {
                [(_, "Sources" | "Tests"), (start, target)] => {
                    directory.get(..start + target.len())
                }
                _ => None,
            })
            .unwrap_or(directory)
    }

    fn is_manifest_name(&self, name: &str) -> bool {
        name == "Package.swift"
    }

    fn parse_manifest(&self, _name: &str, _text: &str) -> Option<Manifest> {
        Some(Manifest::default())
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

/// What binds names of its own: the uses in it are resolved against them.
const FUNCTIONS: &[&str] = &[
    "function_declaration",
    "init_declaration",
    "deinit_declaration",
    "subscript_declaration",
    "computed_property",
    "lambda_literal",
];

const SCOPING: Scoping = Scoping {
    within: &[
        "parameter",
        "lambda_parameter",
        "lambda_function_type_parameters",
        "lambda_function_type",
        "pattern",
        "property_declaration",
        "guard_statement",
    ],
    blocks: &["statements"],
    parts: &[],
    closed: &[],
};

/// Where a node of the walk is.
#[derive(Clone, Copy, Default)]
struct Context<'tree> {
    slot: Slot<'tree>,
    /// In the body of a type, where a bare name can be a member.
    in_type: bool,
}

fn walk<'tree>(
    (node, context): Visit<'tree, Context<'tree>>,
    found: &mut References,
    children: &mut Vec<Visit<'tree, Context<'tree>>>,
    in_types: &mut HashSet<usize>,
) {
    let kind = node.kind();
    let mut bare = |found: &mut References, offset: usize, name: &str| {
        found.push(offset, name, Qualifier::None);
        if context.in_type {
            in_types.insert(offset);
        }
    };
    let mut walked: Vec<Node> = node.named_children().collect();
    match kind {
        "import_declaration" => {
            let module = node
                .named_children()
                .find(|child| child.kind() == "identifier")
                .and_then(|path| path.named_child(0));
            if let Some(module) = module {
                found.globs.push((module.text().to_owned(), None));
            }
            return;
        }
        "value_argument_label" => return,
        "simple_identifier" | "type_identifier" if !binds(node, context.slot) => {
            bare(found, node.start_byte(), node.text());
        }
        "navigation_expression" => {
            if let (Some(target), Some(member)) =
                (node.child_by_field_name("target"), member_name(node))
            {
                if let Some(qualifier) = qualifier_of(target) {
                    found.push(node.start_byte(), member, qualifier);
                }
                walked.retain(|child| *child == target);
            }
        }
        "call_expression" => {
            if let Some(callee) = node.named_child(0).map(called) {
                // The rest of an operator expression a trailing closure
                // follows is walked with the callee.
                let is_whole = node.named_child(0) == Some(callee);
                match callee.kind() {
                    "simple_identifier" if starts_upper(callee.text()) => {
                        bare(found, callee.start_byte(), callee.text());
                        let built = Qualifier::Chain(Chain::typed(callee.text()));
                        found.push(node.start_byte(), &call_name(node, "init"), built);
                        walked.retain(|child| *child != callee);
                    }
                    "simple_identifier" => {
                        bare(found, callee.start_byte(), &call_name(node, callee.text()));
                        walked.retain(|child| *child != callee);
                    }
                    "navigation_expression" => {
                        if let (Some(target), Some(member)) =
                            (callee.child_by_field_name("target"), member_name(callee))
                        {
                            if let (Some(owner), Some(built)) =
                                (type_path_of(target), type_path_of(callee))
                            {
                                found.push(callee.start_byte(), member, Qualifier::Path(owner));
                                let built = Qualifier::Chain(Chain::typed(built));
                                found.push(node.start_byte(), &call_name(node, "init"), built);
                            } else if let Some(qualifier) = qualifier_of(target) {
                                let name = call_name(node, member);
                                found.push(callee.start_byte(), &name, qualifier);
                            }
                            if is_whole {
                                walked.retain(|child| *child != callee);
                                walked.push(target);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        "class_declaration" | "protocol_declaration" => {
            let is_extension = node
                .child_by_field_name("declaration_kind")
                .is_some_and(|declared| declared.text() == "extension");
            if is_extension && let Some(extended) = node.child_by_field_name("name") {
                found
                    .owner_types
                    .push((node.start_byte(), type_path(extended)));
            }
            for supertype in node
                .named_children()
                .filter(|child| child.kind() == "inheritance_specifier")
                .filter_map(|specifier| specifier.child_by_field_name("inherits_from"))
            {
                found.implements.push(Implements {
                    offset: node.start_byte(),
                    supertype: type_path(supertype),
                    inherits: true,
                });
            }
        }
        "function_declaration" | "protocol_function_declaration" => {
            let mut names = node.children_by_field_name("name");
            if let (Some(name), Some(returned)) = (names.next(), names.next()) {
                found.returns.push((name.start_byte(), type_path(returned)));
            }
        }
        "property_declaration" | "protocol_property_declaration" => {
            if let Some(declared) = declared_type(node) {
                found.value_types.push((node.start_byte(), declared));
            }
        }
        _ => {}
    }
    let in_type = context.in_type || matches!(kind, "class_body" | "enum_class_body");
    children.extend(walked.into_iter().map(|child| {
        let slot = Slot {
            parent: kind,
            field: child.field_name(),
        };
        (child, Context { slot, in_type })
    }));
}

/// Whether the name `node` in `slot` declares a name rather than using one.
fn binds(node: Node, slot: Slot) -> bool {
    let is_name = slot.field == Some("name");
    match slot.parent {
        _ if slot.field == Some("bound_identifier") => true,
        "pattern" => slot.field.is_none(),
        "parameter" | "lambda_parameter" => {
            slot.field == Some("external_name") || is_name && node.kind() == "simple_identifier"
        }
        "function_declaration" | "protocol_function_declaration" => {
            is_name && node.kind() == "simple_identifier"
        }
        "class_declaration" | "protocol_declaration" | "typealias_declaration" => {
            is_name && node.kind() == "type_identifier"
        }
        "enum_entry" => is_name,
        "type_parameter" => true,
        _ => false,
    }
}

/// What a call applies to: the grammar puts a trailing closure after a whole
/// operator expression (`a + b.map { c }` as `(a + b.map) { c }`), whose last
/// operand is the callee.
fn called(callee: Node<'_>) -> Node<'_> {
    let mut callee = callee;
    while let Some(operand) = callee.child_by_field_name("rhs") {
        callee = operand;
    }
    callee
}

fn starts_upper(name: &str) -> bool {
    name.chars().next().is_some_and(char::is_uppercase)
}

/// `price` of `item.price`.
fn member_name(navigation: Node<'_>) -> Option<&str> {
    Some(
        navigation
            .child_by_field_name("suffix")?
            .child_by_field_name("suffix")?
            .text(),
    )
}

/// The selector a call spells: `add(item:_:)`. With a trailing closure, whose
/// label it does not spell, only `add(`, for every function of that base name.
fn call_name(call: Node, base: &str) -> String {
    let suffix = call
        .named_children()
        .find(|child| child.kind() == "call_suffix");
    let parts: Vec<Node> = suffix.into_iter().flat_map(Node::named_children).collect();
    if parts.iter().any(|part| part.kind() == "lambda_literal") {
        return format!("{base}(");
    }
    let mut name = format!("{base}(");
    for argument in parts
        .iter()
        .copied()
        .find(|part| part.kind() == "value_arguments")
        .into_iter()
        .flat_map(Node::named_children)
        .filter(|argument| argument.kind() == "value_argument")
    {
        let label = argument
            .child_by_field_name("name")
            .and_then(|label| label.named_child(0));
        name.push_str(label.map_or("_", Node::text));
        name.push(':');
    }
    name.push(')');
    name
}

/// A type as a path: `Cart`, `Shop.Cart`; `Cart?` as `Cart`, `[Cart]` as
/// `Cart[]`, and generic arguments left out.
fn type_path(node: Node) -> String {
    match node.kind() {
        "optional_type" | "implicitly_unwrapped_type" | "type_annotation" => node
            .named_children()
            .last()
            .map_or_else(|| node.text().to_owned(), type_path),
        "array_type" => node.named_child(0).map_or_else(
            || node.text().to_owned(),
            |element| format!("{}[]", type_path(element)),
        ),
        "user_type" => node
            .named_children()
            .filter(|child| child.kind() == "type_identifier")
            .map(Node::text)
            .collect::<Vec<_>>()
            .join("."),
        _ => node.text().to_owned(),
    }
}

/// The type a property or a local is annotated with.
fn declared_type(declaration: Node) -> Option<String> {
    let annotation = declaration
        .named_children()
        .find(|child| child.kind() == "type_annotation")?;
    Some(type_path(annotation.child_by_field_name("name")?))
}

/// What a member of `target` is read through: a path when `target` spells a
/// type or a module, such as `Shop.Cart`, else the value it stands for.
fn qualifier_of(target: Node) -> Option<Qualifier> {
    type_path_of(target)
        .map(Qualifier::Path)
        .or_else(|| chain_of(target).map(Qualifier::Chain))
}

/// `Shop.Cart` of a navigation whose every name is capitalised, as Swift
/// spells types and modules.
fn type_path_of(node: Node) -> Option<String> {
    match node.kind() {
        "simple_identifier" => starts_upper(node.text()).then(|| node.text().to_owned()),
        "navigation_expression" => {
            let member = member_name(node).filter(|member| starts_upper(member))?;
            let owner = type_path_of(node.child_by_field_name("target")?)?;
            Some(format!("{owner}.{member}"))
        }
        _ => None,
    }
}

/// The value `node` stands for as a chain of members and calls. A loop down
/// to the start of the chain, as calls can be chained deeper than a thread's
/// stack has room to recurse.
fn chain_of(node: Node) -> Option<Chain> {
    let mut steps = Vec::new();
    let mut node = node;
    let start = loop {
        match node.kind() {
            "self_expression" => break Start::Own,
            "super_expression" => break Start::Super(None),
            "simple_identifier" => break Start::Named(node.text().to_owned()),
            "navigation_expression" => {
                steps.push(Step::Field(member_name(node)?.to_owned()));
                node = node.child_by_field_name("target")?;
            }
            "call_expression" => {
                let callee = node.named_child(0)?;
                if let Some(built) = type_path_of(callee) {
                    break Start::Type(built);
                }
                match callee.kind() {
                    "simple_identifier" => {
                        break Start::Returned(call_name(node, callee.text()));
                    }
                    "navigation_expression" => {
                        steps.push(Step::Call(call_name(node, member_name(callee)?)));
                        node = callee.child_by_field_name("target")?;
                    }
                    _ => return None,
                }
            }
            "postfix_expression" | "tuple_expression" | "await_expression" | "try_expression" => {
                node = node.named_children().last()?;
            }
            _ => return None,
        }
    };
    Some(
        steps
            .into_iter()
            .rev()
            .fold(Chain::from(start), Chain::then),
    )
}

/// The names parameters, `let`, `var`, `for` and patterns bind in
/// `function`, not those of the functions in it.
fn bind_locals<'s>(function: Node<'s>, bound: &mut Locals<'s>) {
    for node in function.named_descendants_without(|node| FUNCTIONS.contains(&node.kind())) {
        bind_names(node, bound);
    }
}

/// The names `node` itself binds, of those `bind_locals` lists.
fn bind_names<'s>(node: Node<'s>, bound: &mut Locals<'s>) {
    match node.kind() {
        "parameter" | "lambda_parameter" => {
            let mut names = node.children_by_field_name("name");
            if let Some(name) = names.next() {
                let declared = names
                    .next()
                    .map(|declared| Chain::typed(type_path(declared)));
                bound.bind(name, declared, 0);
            }
        }
        "property_declaration" => {
            let value = declared_type(node)
                .map(Chain::typed)
                .or_else(|| chain_of(node.child_by_field_name("value")?));
            if let Some(pattern) = node.child_by_field_name("name") {
                let mut names = pattern_names(pattern);
                if let &[name] = names.as_slice() {
                    bound.bind(name, value, 0);
                } else {
                    for name in names.drain(..) {
                        bound.bind(name, None, 0);
                    }
                }
            }
        }
        "for_statement" => {
            let element = node
                .child_by_field_name("collection")
                .and_then(chain_of)
                .map(|collection| collection.then(Step::Element));
            if let Some(item) = node.child_by_field_name("item") {
                let names = pattern_names(item);
                let only = names.len() == 1;
                for name in names {
                    bound.bind(name, element.clone().filter(|_| only), 0);
                }
            }
        }
        _ => {
            for name in node.children_by_field_name("bound_identifier") {
                bound.bind(name, None, 0);
            }
        }
    }
}

/// The names a pattern binds: `a` of `a`, `a` and `b` of `(a, b)`.
fn pattern_names(pattern: Node<'_>) -> Vec<Node<'_>> {
    let mut names = Vec::new();
    let mut pending = vec![pattern];
    while let Some(node) = pending.pop() {
        match node.kind() {
            "simple_identifier" => names.push(node),
            "pattern" => {
                pending.extend(node.named_children().collect::<Vec<_>>().into_iter().rev());
            }
            _ => {}
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::Swift;
    use semdiff_lang_api::extract::Entity;
    use semdiff_lang_api::syntax::Syntax;
    use semdiff_lang_api::testing::{entities, ids, statement_kind_names};
    use semdiff_lang_api::tokens::parse_tree;
    use semdiff_lang_api::{LanguageGraph, LanguagePlugin, TestCandidate};

    fn extract(source: &str) -> Vec<Entity> {
        entities(&Swift, "a.swift", source)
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
    fn the_files_of_a_swiftpm_target_share_a_scope() {
        for (path, scope) in [
            ("Sources/Shop/Cart.swift", "Sources/Shop"),
            ("Sources/Shop/Models/Item.swift", "Sources/Shop"),
            ("Tests/ShopTests/CartTests.swift", "Tests/ShopTests"),
            (
                "Packages/Core/Sources/Core/A.swift",
                "Packages/Core/Sources/Core",
            ),
            ("App/Views/Cart.swift", "App/Views"),
            ("Sources/main.swift", "Sources"),
            ("main.swift", ""),
        ] {
            assert_eq!(Swift.scope_of(path), scope, "{path}");
        }
    }

    #[test]
    fn an_unclosed_parameter_list_is_a_syntax_error() {
        let source = "class Broken {\n    func f( {\n}\n";
        let tree = parse_tree(&Swift, source).expect("parse");
        assert!(Swift.has_syntax_error(&tree, source));
    }
}
