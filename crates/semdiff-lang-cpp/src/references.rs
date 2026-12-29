//! What C++ code uses, for the impact graph.

use semdiff_lang_api::syntax::{Syntax, SyntaxNode as Node};
use semdiff_lang_api::{
    Chain, Field, Implements, Import, Locals, Qualifier, References, Scoping, Slot, Start, Step,
    UsedAs, Visit, returned_values, walk_scoped,
};

use super::{declared_function, inner_declarator, is_declared_outside_functions};

/// What binds names of its own: the uses in it are resolved against them.
const SCOPES: &[&str] = &[
    "function_definition",
    "lambda_expression",
    "template_declaration",
    "compound_statement",
];

const FUNCTIONS: &[&str] = &["function_definition", "lambda_expression"];

const CLASSES: &[&str] = &["class_specifier", "struct_specifier", "union_specifier"];

const SCOPING: Scoping = Scoping {
    within: &[
        "parameter_list",
        "parameter_declaration",
        "optional_parameter_declaration",
        "variadic_parameter_declaration",
        "variadic_declarator",
        "pointer_declarator",
        "reference_declarator",
        "array_declarator",
        "function_declarator",
        "abstract_function_declarator",
        "structured_binding_declarator",
        "init_declarator",
        "declaration",
        "condition_clause",
        "template_parameter_list",
        "type_parameter_declaration",
        "optional_type_parameter_declaration",
        "variadic_type_parameter_declaration",
    ],
    blocks: &["compound_statement", "case_statement"],
    parts: &[
        ("for_range_loop", "body"),
        ("for_statement", "body"),
        ("if_statement", "consequence"),
        ("while_statement", "body"),
    ],
    closed: &[
        ("function_declarator", "declaration"),
        ("function_declarator", "init_declarator"),
    ],
};

/// The templates of the standard library that hold or point to values of
/// their first argument.
const COLLECTIONS: &[&str] = &[
    "vector",
    "array",
    "deque",
    "list",
    "forward_list",
    "set",
    "multiset",
    "unordered_set",
    "unordered_multiset",
    "span",
    "initializer_list",
    "unique_ptr",
    "shared_ptr",
    "weak_ptr",
    "optional",
];

/// Those that hold values of their second argument by a key.
const MAPS: &[&str] = &["map", "unordered_map"];

const POINTER_MAKERS: &[&str] = &["make_unique", "make_shared"];

const CASTS: &[&str] = &[
    "static_cast",
    "dynamic_cast",
    "const_cast",
    "reinterpret_cast",
];

pub fn find(syntax: &Syntax) -> References {
    let mut found = References::default();
    walk_scoped(
        (syntax.root(), Slot::default()),
        &mut found,
        SCOPES,
        &SCOPING,
        walk,
        |(scope, _), bound| bind_locals(scope, bound),
        |function, _| {
            let is_inferred = function.kind() == "function_definition"
                && function.child_by_field_name("type").is_some_and(is_auto);
            let (_, name) = is_inferred
                .then(|| declared_function(function.child_by_field_name("declarator")?))??;
            returned_values(function, name, FUNCTIONS, chain_of)
        },
    );
    found
}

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
        "preproc_include" => {
            if let Some(path) = node.child_by_field_name("path") {
                let spelled = path.text().trim_matches(['"', '<', '>']);
                found.includes.push(spelled.to_owned());
            }
            return;
        }
        "using_declaration" => {
            open(node, found);
            return;
        }
        "namespace_alias_definition" => {
            if let Some(name) = node.child_by_field_name("name") {
                let module = node
                    .named_children()
                    .find(|child| *child != name)
                    .map(|named| path_of(named.text()));
                found.imports.extend(module.map(|module| Import {
                    local: Some(name.text().to_owned()),
                    module,
                    member: None,
                    within: None,
                }));
            }
            return;
        }
        "identifier" if !binds(node, slot) => use_name(node, node, node.text(), found),
        "type_identifier" if !binds(node, slot) => {
            if only_declares(node, slot) {
                found.forward_declared.push(node.text().to_owned());
            } else {
                found.push_as(offset, node.text(), Qualifier::None, UsedAs::Type);
            }
        }
        "template_function" => {
            if let Some(name) = node.child_by_field_name("name") {
                if !binds(node, slot) {
                    use_name(node, name, name.text(), found);
                    if let (Some(call), Some(made)) = (call_of(node), made_type(node)) {
                        construct(offset, &made, argument_count(call), found);
                    }
                }
                taken.push(name);
            }
        }
        "qualified_identifier" => {
            let last = last_name(node);
            if !binds(node, slot) {
                use_qualified(node, last, found);
            }
            // Its template arguments are uses too.
            children.extend(
                node.named_descendants_without(|inner| inner.kind() == "template_argument_list")
                    .filter(|inner| inner.kind() == "template_argument_list")
                    .map(|arguments| (arguments, Slot::default())),
            );
            return;
        }
        "field_expression" => {
            if let Some(field) = node.child_by_field_name("field") {
                let name = match field.kind() {
                    "template_method" => field.child_by_field_name("name"),
                    "qualified_identifier" => Some(last_name(field)),
                    _ => Some(field),
                };
                if let (Some(name), Some(chain)) = (name, receiver(node)) {
                    found.push_as(
                        name.start_byte(),
                        name.text(),
                        Qualifier::Chain(chain),
                        call_of(node)
                            .map_or(UsedAs::Any, |call| UsedAs::Call(argument_count(call))),
                    );
                }
                taken.push(field);
                children.extend(
                    field
                        .named_children()
                        .filter(|child| child.kind() == "template_argument_list")
                        .map(|arguments| (arguments, Slot::default())),
                );
            }
        }
        "new_expression" | "compound_literal_expression" => {
            if let Some(built) = node.child_by_field_name("type").and_then(named_path) {
                construct(offset, &built, argument_count(node), found);
            }
        }
        // `Till(int id) : Base(id) {}`
        "field_initializer" => {
            if let Some(base) = node.named_child(0) {
                construct(offset, &path_of(base.text()), argument_count(node), found);
                taken.push(base);
            }
        }
        "enum_specifier" => {
            let is_scoped = node
                .children()
                .any(|child| matches!(child.kind(), "class" | "struct"));
            // Without a name it is a statement of what is around it.
            let is_entity =
                node.child_by_field_name("name").is_some() || slot.parent == "type_definition";
            if let Some(body) = node
                .child_by_field_name("body")
                .filter(|_| is_entity && !is_scoped)
            {
                found.also_named.extend(
                    body.named_children()
                        .filter(|child| child.kind() == "enumerator")
                        .filter_map(|value| value.child_by_field_name("name"))
                        .map(|name| (body.start_byte(), name.text().to_owned())),
                );
            }
        }
        _ if CLASSES.contains(&kind) => class(node, found),
        "type_definition" | "alias_declaration" => alias(node, found),
        "function_definition" | "declaration" | "field_declaration" => {
            if !function(node, found) && kind != "function_definition" {
                variables(node, found);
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

/// Whether the name `node` in `slot` declares a name rather than using one.
fn binds(node: Node, slot: Slot) -> bool {
    match slot.parent {
        "init_declarator"
        | "function_declarator"
        | "array_declarator"
        | "pointer_declarator"
        | "declaration"
        | "field_declaration"
        | "parameter_declaration"
        | "optional_parameter_declaration"
        | "for_range_loop"
        | "type_definition" => slot.field == Some("declarator"),
        "reference_declarator"
        | "structured_binding_declarator"
        | "variadic_declarator"
        | "parenthesized_declarator"
        | "attributed_declarator"
        | "type_parameter_declaration"
        | "variadic_type_parameter_declaration"
        | "attribute"
        | "preproc_params" => true,
        "enumerator"
        | "alias_declaration"
        | "concept_definition"
        | "preproc_def"
        | "preproc_function_def"
        | "optional_type_parameter_declaration" => slot.field == Some("name"),
        // `struct cart` names the type, unless its body follows.
        "class_specifier" | "struct_specifier" | "union_specifier" | "enum_specifier" => {
            slot.field == Some("name")
                && node
                    .parent()
                    .is_some_and(|specifier| specifier.child_by_field_name("body").is_some())
        }
        _ => false,
    }
}

/// Whether the type's name `node` is that of a declaration that only says it
/// exists: `class Cart;`, `friend class Cart;`.
fn only_declares(node: Node, slot: Slot) -> bool {
    (CLASSES.contains(&slot.parent) || slot.parent == "enum_specifier")
        && node.parent().and_then(Node::parent).is_none_or(|around| {
            matches!(
                around.kind(),
                "translation_unit"
                    | "declaration_list"
                    | "template_declaration"
                    | "friend_declaration"
                    | "linkage_specification"
            ) || around.kind().starts_with("preproc_")
                || around.kind() == "field_declaration"
                    && around.child_by_field_name("declarator").is_none()
        })
}

/// The use of `name`, which `spelled` holds with its template arguments.
fn use_name(spelled: Node, name: Node, path: &str, found: &mut References) {
    let offset = name.start_byte();
    let Some(call) = call_of(spelled) else {
        found.push(offset, path, Qualifier::None);
        return;
    };
    let arguments = argument_count(call);
    found.push_as(offset, path, Qualifier::None, UsedAs::Call(arguments));
    // `Cart(1)` calls a constructor, which only the graph can tell.
    construct(offset, path, arguments, found);
}

/// The use of the last name of the path `node`, and of the type before it.
fn use_qualified(node: Node, last: Node, found: &mut References) {
    let path = path_of(node.text());
    if let Some((scope, _)) = path.rsplit_once('.') {
        found.push_as(node.start_byte(), scope, Qualifier::None, UsedAs::Type);
    }
    if last.kind() == "type_identifier" {
        found.push_as(last.start_byte(), &path, Qualifier::None, UsedAs::Type);
        return;
    }
    use_name(node, last, &path, found);
    if let (Some(call), Some(made)) = (call_of(node), made_type(node)) {
        construct(node.start_byte(), &made, argument_count(call), found);
    }
}

/// The name that ends the path `node`, without its template arguments.
fn last_name(node: Node<'_>) -> Node<'_> {
    std::iter::successors(Some(node), |node| {
        matches!(
            node.kind(),
            "qualified_identifier" | "template_function" | "template_type" | "template_method"
        )
        .then(|| node.child_by_field_name("name"))
        .flatten()
    })
    .last()
    .unwrap_or(node)
}

/// `using namespace shop;` opens a namespace, and `using shop::Cart;` brings
/// in a name; in a class it brings in what the class inherits anyway.
fn open(node: Node, found: &mut References) {
    let Some(named) = node.named_children().last() else {
        return;
    };
    let path = path_of(named.text());
    if node.children().any(|child| child.kind() == "namespace") {
        found.globs.push((path, None));
    } else if let Some((_, local)) = path.rsplit_once('.')
        && node
            .parent()
            .is_none_or(|parent| parent.kind() != "field_declaration_list")
    {
        found.imports.push(Import {
            local: Some(local.to_owned()),
            module: path.clone(),
            member: None,
            within: None,
        });
    }
}

/// The use of a constructor of the type `built` spells.
fn construct(offset: usize, built: &str, arguments: usize, found: &mut References) {
    let name = built.rsplit('.').next().unwrap_or(built);
    found.push_as(
        offset,
        &format!("{name}("),
        Qualifier::Chain(Chain::typed(built)),
        UsedAs::Call(arguments),
    );
}

/// How many arguments the argument list or the braces of `call` hold.
fn argument_count(call: Node) -> usize {
    call.named_children()
        .find(|child| matches!(child.kind(), "argument_list" | "initializer_list"))
        .map_or(0, |list| {
            list.named_children()
                .filter(|child| child.kind() != "comment")
                .count()
        })
}

/// The call whose function is `node`.
fn call_of(node: Node<'_>) -> Option<Node<'_>> {
    node.parent().filter(|parent| {
        parent.kind() == "call_expression" && parent.child_by_field_name("function") == Some(node)
    })
}

/// `Cart` of `std::make_unique<Cart>`.
fn made_type(function: Node) -> Option<String> {
    POINTER_MAKERS
        .contains(&last_name(function).text())
        .then(|| template_argument(function, 0).and_then(named_path))?
}

/// The bases, the fields and, for a class defined outside of another, the
/// owner of the class `node`.
fn class(node: Node, found: &mut References) {
    let Some(body) = node.child_by_field_name("body") else {
        return;
    };
    let offset = body.start_byte();
    if let Some(name) = node.child_by_field_name("name") {
        defined_apart(name, offset, found);
    }
    found.implements.extend(
        node.named_children()
            .filter(|child| child.kind() == "base_class_clause")
            .flat_map(Node::named_children)
            .filter_map(named_path)
            .map(|supertype| Implements {
                offset,
                supertype,
                inherits: true,
            }),
    );
}

/// `typedef struct cart cart_t;`, `using Basket = shop::Cart;`
fn alias(node: Node, found: &mut References) {
    let Some(aliased) = node.child_by_field_name("type") else {
        return;
    };
    if node.kind() == "alias_declaration" {
        if let (Some(name), Some(path)) = (node.child_by_field_name("name"), type_path(aliased)) {
            found.value_types.push((name.start_byte(), path));
        }
        return;
    }
    for declarator in node.children_by_field_name("declarator") {
        let Some((name, depth)) = declared_name(declarator) else {
            continue;
        };
        match aliased.child_by_field_name("body") {
            // The type is an entity by the name behind `struct`, if any.
            Some(body) => found
                .also_named
                .push((body.start_byte(), name.text().to_owned())),
            None => found
                .value_types
                .extend(type_path(aliased).map(|path| (name.start_byte(), pointed(path, depth)))),
        }
    }
}

/// What the graph has to know of the function that `node` declares, if it
/// declares one.
fn function(node: Node, found: &mut References) -> bool {
    let Some(declarator) = node.child_by_field_name("declarator") else {
        return false;
    };
    let Some((function, name)) = declared_function(declarator) else {
        return false;
    };
    let offset = name.start_byte();
    let trailing = function
        .named_children()
        .find(|child| child.kind() == "trailing_return_type")
        .and_then(|trailing| trailing.named_child(0));
    let returned = match trailing {
        Some(returned) => type_path(returned),
        None => node
            .child_by_field_name("type")
            .and_then(type_path)
            .map(|path| pointed(path, pointers_above(declarator, function))),
    };
    if !is_declared_outside_functions(node) {
        return true;
    }
    found
        .returns
        .extend(returned.map(|returned| (offset, returned)));
    defined_apart(name, offset, found);
    if node.kind() != "function_definition" {
        found.prototypes.push(offset);
    }
    if is_file_local(node) {
        found.file_local.push(offset);
    }
    true
}

/// `Cart` of the name `Cart::total`, as the owner of what it names.
fn defined_apart(name: Node, offset: usize, found: &mut References) {
    if name.kind() == "qualified_identifier" {
        let path = path_of(name.text());
        let owner = path.rsplit_once('.').map(|(owner, _)| owner.to_owned());
        found
            .defined_apart
            .extend(owner.map(|owner| (offset, owner)));
    }
}

/// The types of the variables or fields that `node` declares, and the
/// constructors that run for them.
fn variables(node: Node, found: &mut References) {
    let Some(declared) = node.child_by_field_name("type") else {
        return;
    };
    let is_extern = has_storage(node, "extern");
    let is_field = node.kind() == "field_declaration";
    let is_entity = !is_field && is_declared_outside_functions(node);
    let path = type_path(declared);
    for declarator in node.children_by_field_name("declarator") {
        let Some((name, depth)) = declared_name(declarator) else {
            continue;
        };
        let offset = name.start_byte();
        let path = path.clone().map(|path| pointed(path, depth));
        if is_field {
            found.fields.push(Field {
                offset,
                name: Some(name.text().to_owned()),
                declared: path.unwrap_or_else(|| declared.text().to_owned()),
            });
            continue;
        }
        if is_entity {
            found.value_types.extend(path.map(|path| (offset, path)));
            let has_value = declarator.kind() == "init_declarator";
            if is_extern && !has_value {
                found.prototypes.push(offset);
            }
            if is_file_local(node) {
                found.file_local.push(offset);
            }
        }
        let value = declarator.child_by_field_name("value");
        let is_built = !is_extern
            && depth == 0
            && value
                .is_none_or(|value| matches!(value.kind(), "argument_list" | "initializer_list"));
        if is_built && let Some(built) = named_path(declared) {
            let arguments = argument_count(declarator);
            construct(offset, &built, arguments, found);
        }
    }
}

fn has_storage(node: Node, storage: &str) -> bool {
    node.named_children()
        .any(|child| child.kind() == "storage_class_specifier" && child.text() == storage)
}

/// Whether what `node` declares, outside of any class, is of its file only.
fn is_file_local(node: Node) -> bool {
    let mut around = std::iter::successors(node.parent(), |parent| parent.parent());
    has_storage(node, "static")
        && node
            .parent()
            .is_none_or(|parent| parent.kind() != "field_declaration_list")
        || around.any(|parent| {
            parent.kind() == "namespace_definition" && parent.child_by_field_name("name").is_none()
        })
}

/// The name `declarator` declares, below its `*` and `[]`, and how many of
/// those there are. A function's is none.
fn declared_name(declarator: Node<'_>) -> Option<(Node<'_>, usize)> {
    let mut depth = 0;
    let mut node = declarator;
    loop {
        match node.kind() {
            "identifier" | "field_identifier" | "type_identifier" | "qualified_identifier" => {
                return Some((node, depth));
            }
            "pointer_declarator" | "array_declarator" => depth += 1,
            "function_declarator" | "structured_binding_declarator" => return None,
            _ => {}
        }
        node = inner_declarator(node)?;
    }
}

/// How many `*` are around `function` in `declarator`: those of the type it
/// returns.
fn pointers_above(declarator: Node, function: Node) -> usize {
    std::iter::successors(Some(declarator), |node| inner_declarator(*node))
        .take_while(|node| *node != function)
        .filter(|node| node.kind() == "pointer_declarator")
        .count()
}

fn pointed(path: String, depth: usize) -> String {
    path + &"[]".repeat(depth)
}

/// `shop.Cart.make` of `::shop::Cart<int>::make`.
fn path_of(spelled: &str) -> String {
    let mut path = String::new();
    let mut depth = 0_usize;
    for character in spelled.replace("::", ".").chars() {
        match character {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            _ if depth > 0 || character.is_whitespace() => {}
            _ => path.push(character),
        }
    }
    path.trim_start_matches('.').to_owned()
}

/// The path of the names that spell a type, without its template arguments.
fn named_path(node: Node) -> Option<String> {
    match node.kind() {
        "type_identifier" | "identifier" | "template_type" | "qualified_identifier" => {
            Some(path_of(node.text()))
        }
        "type_descriptor" => named_path(node.child_by_field_name("type")?),
        _ if CLASSES.contains(&node.kind()) => {
            Some(path_of(node.child_by_field_name("name")?.text()))
        }
        _ => None,
    }
}

/// A type as the path of what a value of it has the members of, with a `[]`
/// for each pointer or collection around that: `Cart[]` of `Cart*` and of
/// `std::vector<Cart>`.
fn type_path(node: Node) -> Option<String> {
    if node.kind() == "type_descriptor" {
        let path = type_path(node.child_by_field_name("type")?)?;
        let depth = std::iter::successors(node.child_by_field_name("declarator"), |node| {
            node.child_by_field_name("declarator")
        })
        .filter(|node| {
            matches!(
                node.kind(),
                "abstract_pointer_declarator" | "abstract_array_declarator"
            )
        })
        .count();
        return Some(pointed(path, depth));
    }
    let last = last_name(node).text();
    let held = if COLLECTIONS.contains(&last) {
        template_argument(node, 0)
    } else if MAPS.contains(&last) {
        template_argument(node, 1)
    } else {
        None
    };
    match held {
        Some(held) => Some(pointed(type_path(held)?, 1)),
        None => named_path(node),
    }
}

/// The template argument at `index` of the last name of the path `node`.
fn template_argument(node: Node<'_>, index: usize) -> Option<Node<'_>> {
    std::iter::successors(Some(node), |node| {
        (node.kind() == "qualified_identifier")
            .then(|| node.child_by_field_name("name"))
            .flatten()
    })
    .last()?
    .child_by_field_name("arguments")?
    .named_children()
    .filter(|child| child.kind() != "comment")
    .nth(index)
}

fn is_auto(node: Node) -> bool {
    node.kind() == "placeholder_type_specifier"
}

/// What the member that `access` names is a member of.
fn receiver(access: Node) -> Option<Chain> {
    let chain = chain_of(access.child_by_field_name("argument")?)?;
    Some(if follows_pointer(access) {
        chain.then(Step::Pointee)
    } else {
        chain
    })
}

/// Whether `access` is `cart->total` or `*cart`. `this` stands for the object
/// itself.
fn follows_pointer(access: Node) -> bool {
    access
        .children()
        .any(|child| matches!(child.kind(), "->" | "*"))
        && access
            .child_by_field_name("argument")
            .is_some_and(|object| object.kind() != "this")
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
            "identifier" => break Start::Named(node.text().to_owned()),
            "qualified_identifier" => break Start::Named(path_of(node.text())),
            "field_expression" => {
                let name = last_name(node.child_by_field_name("field")?);
                steps.push(Step::Field(name.text().to_owned()));
                steps.extend(follows_pointer(node).then_some(Step::Pointee));
                node = node.child_by_field_name("argument")?;
            }
            "subscript_expression" => {
                steps.push(Step::Element);
                node = node.child_by_field_name("argument")?;
            }
            "pointer_expression" => {
                steps.extend(follows_pointer(node).then_some(Step::Pointee));
                node = node.child_by_field_name("argument")?;
            }
            "parenthesized_expression" => node = node.named_child(0)?,
            "cast_expression" | "compound_literal_expression" => {
                break Start::Type(type_path(node.child_by_field_name("type")?)?);
            }
            "new_expression" => {
                let built = type_path(node.child_by_field_name("type")?)?;
                break Start::Type(pointed(built, 1));
            }
            "call_expression" => {
                let function = node.child_by_field_name("function")?;
                let name = last_name(function).text();
                if function.kind() == "field_expression" {
                    let called = last_name(function.child_by_field_name("field")?);
                    steps.push(Step::Call(called.text().to_owned()));
                    steps.extend(follows_pointer(function).then_some(Step::Pointee));
                    node = function.child_by_field_name("argument")?;
                } else if CASTS.contains(&name) {
                    break Start::Type(type_path(template_argument(function, 0)?)?);
                } else if POINTER_MAKERS.contains(&name) {
                    let made = type_path(template_argument(function, 0)?)?;
                    break Start::Type(pointed(made, 1));
                } else if matches!(
                    path_of(function.text()).as_str(),
                    "std.move" | "std.forward"
                ) {
                    node = node.child_by_field_name("arguments")?.named_child(0)?;
                } else {
                    break Start::Returned(named_path(function).or_else(|| {
                        (function.kind() == "template_function").then(|| path_of(function.text()))
                    })?);
                }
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

/// The names `scope` binds, not those of the scopes in it.
fn bind_locals<'s>(scope: Node<'s>, bound: &mut Locals<'s>) {
    let parameters = match scope.kind() {
        "function_definition" => scope
            .child_by_field_name("declarator")
            .and_then(declared_function)
            .and_then(|(function, _)| function.child_by_field_name("parameters")),
        "lambda_expression" => scope
            .child_by_field_name("declarator")
            .and_then(|declarator| declarator.child_by_field_name("parameters")),
        "template_declaration" => scope.child_by_field_name("parameters"),
        _ => {
            for node in scope.named_descendants_without(|node| SCOPES.contains(&node.kind())) {
                bind_names(node, bound);
            }
            return;
        }
    };
    for parameter in parameters.into_iter().flat_map(Node::named_children) {
        if parameter.kind().contains("type_parameter") {
            let name = parameter
                .child_by_field_name("name")
                .or_else(|| parameter.named_children().last());
            if let Some(name) = name {
                bound.bind(name, None, 0);
            }
        } else {
            bind_names(parameter, bound);
        }
    }
}

/// The names `node` itself binds.
fn bind_names<'s>(node: Node<'s>, bound: &mut Locals<'s>) {
    match node.kind() {
        "declaration"
        | "for_range_loop"
        | "parameter_declaration"
        | "optional_parameter_declaration"
        | "variadic_parameter_declaration" => {}
        _ => return,
    }
    // `extern int total;` is the `total` of the whole program.
    let is_extern = node
        .children()
        .any(|child| child.kind() == "storage_class_specifier" && child.text() == "extern");
    if is_extern {
        return;
    }
    let Some(declared) = node.child_by_field_name("type") else {
        return;
    };
    for declarator in node.children_by_field_name("declarator") {
        // `Cart cart(other);` can be read as a function, and is none here.
        let name = declared_name(declarator).or_else(|| {
            let (_, name) = declared_function(declarator)?;
            Some((name, 0))
        });
        let Some((name, depth)) = name else {
            for name in declarator
                .named_descendants_without(|_| false)
                .chain([declarator])
                .filter(|node| node.kind() == "structured_binding_declarator")
                .flat_map(Node::named_children)
            {
                bound.bind(name, None, name.start_byte());
            }
            continue;
        };
        let value = if !is_auto(declared) {
            type_path(declared).map(|path| Chain::typed(pointed(path, depth)))
        } else if node.kind() == "for_range_loop" {
            node.child_by_field_name("right")
                .and_then(chain_of)
                .map(|collection| collection.then(Step::Element))
        } else {
            declarator
                .child_by_field_name("value")
                .or_else(|| node.child_by_field_name("value"))
                .and_then(chain_of)
        };
        bound.bind(name, value, name.start_byte());
    }
}
