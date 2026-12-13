use std::ops::Range;
use std::sync::LazyLock;

use tree_sitter::Language as Grammar;

use super::{
    Chain, ChainSyntax, Field, FileIndex, Import, LanguagePlugin, Locals, Manifest, ModuleRules,
    Qualifier, References, Slot, Spec, Step, TestCandidate, TypeElement, bind_local, chain,
    collect_scoped, directory_of, is_braced, join, node_text, statements,
};
use crate::extract::{Entity, Extractor, Found, Owner, Scope};
use crate::syntax::{Syntax, SyntaxNode as Node};

pub(super) static PLUGINS: &[&dyn LanguagePlugin] = &[&Go];

struct Go;

static GRAMMAR: LazyLock<Grammar> = LazyLock::new(|| tree_sitter_go::LANGUAGE.into());

/// Struct and interface types have no `body` field, and an interface's braces
/// do not start its node.
fn is_braced_type(node: Node) -> bool {
    matches!(node.kind(), "field_declaration_list" | "interface_type")
}

impl LanguagePlugin for Go {
    fn name(&self) -> &'static str {
        "go"
    }

    fn label(&self) -> &'static str {
        "Go"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["go"]
    }

    fn grammar(&self) -> &'static Grammar {
        &GRAMMAR
    }

    fn extract_entities(&self, path: &str, syntax: &Syntax, source: &str) -> Option<Vec<Entity>> {
        let mut extractor = Extractor::code(path, source, self.comments());
        extractor.walk(syntax.root()?, |node| go_entity(node, source));
        Some(extractor.finish())
    }

    fn string_text_kinds(&self) -> &'static [&'static str] {
        &[
            "interpreted_string_literal_content",
            "raw_string_literal_content",
        ]
    }

    fn identifier_kinds(&self) -> &'static [&'static str] {
        &["identifier", "type_identifier"]
    }

    fn lists_members(&self, kind: &str) -> bool {
        matches!(kind, "type_declaration" | "type_spec_list")
    }

    fn own_body<'t>(&self, node: Node<'t>) -> Option<Node<'t>> {
        if is_braced_type(node) {
            Some(node)
        } else {
            node.child_by_field_name("body")
        }
    }

    fn is_delimited(&self, body: Node, text: &str) -> bool {
        if is_braced_type(body) {
            text.get(body.byte_range())
                .is_some_and(|body| body.ends_with('}'))
        } else {
            is_braced(body, text)
        }
    }

    /// A non-empty block holds its statements in a `statement_list`, but the
    /// comments before the first and after the last are the block's own.
    fn body_statements(&self, body: Node) -> Vec<(Range<usize>, u16)> {
        let mut found = statements(body);
        if let Some(list) = body
            .named_children()
            .find(|child| child.kind() == "statement_list")
            && let Some(at) = found
                .iter()
                .position(|(range, _)| *range == list.byte_range())
        {
            found.splice(at..=at, statements(list));
        }
        found
    }

    /// `analysis` classifies `TestXxx` in `_test.go` files but not
    /// benchmarks, examples and fuzz targets.
    fn is_test(&self, candidate: &TestCandidate) -> bool {
        candidate.file.ends_with("_test.go")
            && candidate.kind == "function"
            && ["Benchmark", "Example", "Fuzz"]
                .iter()
                .any(|prefix| candidate.name.starts_with(prefix))
    }

    fn references(&self, syntax: &Syntax, source: &str) -> References {
        let mut found = References::default();
        if let Some(root) = syntax.root() {
            collect(root, Slot::default(), Role::default(), source, &mut found);
        }
        found
    }

    /// An import path below the module path of the nearest `go.mod` is the
    /// directory of a package, whose scope it is.
    fn resolve_module<'a>(
        &self,
        from: &str,
        module: &str,
        files: &FileIndex<'a>,
    ) -> Option<&'a str> {
        let (directory, manifest) = files.manifest(from, "go.mod")?;
        let relative = module
            .strip_prefix(manifest.name.as_str())
            .filter(|rest| rest.is_empty() || rest.starts_with('/'))?;
        files.scope(&join(directory, relative.trim_start_matches('/')))
    }

    /// The files of a directory are one package.
    fn scope_of<'p>(&self, path: &'p str) -> &'p str {
        directory_of(path)
    }

    /// The package clause, which names the package where its import path does
    /// not (`/v2`, `gopkg.in/yaml.v3`).
    fn declared_name(&self, syntax: &Syntax, source: &str) -> Option<String> {
        let clause = syntax
            .root()?
            .named_children()
            .find(|child| child.kind() == "package_clause")?;
        Some(node_text(clause.named_child(0)?, source).to_owned())
    }

    fn is_manifest_name(&self, name: &str) -> bool {
        name == "go.mod"
    }

    fn parse_manifest(&self, _name: &str, text: &str) -> Option<Manifest> {
        let path = text
            .lines()
            .find_map(|line| line.strip_prefix("module "))?
            .trim()
            .trim_matches('"');
        Some(Manifest {
            name: path.to_owned(),
            ..Manifest::default()
        })
    }

    fn module_rules(&self) -> ModuleRules {
        ModuleRules {
            structural_interfaces: true,
            ..ModuleRules::default()
        }
    }

    fn owner_kinds(&self) -> &'static [&'static str] {
        &["type"]
    }
}

/// `Cart`, `*Cart`, `[]Cart`, `Cart[T]` and `pkg.Cart` as `Cart` or `pkg.Cart`.
fn type_path(node: Node, source: &str) -> Option<String> {
    match node.kind() {
        "type_identifier" => Some(node_text(node, source).to_owned()),
        "pointer_type" => type_path(node.named_child(0)?, source),
        "slice_type" | "array_type" => Some(format!(
            "{}[]",
            type_path(node.child_by_field_name("element")?, source)?
        )),
        "generic_type" => type_path(node.child_by_field_name("type")?, source),
        "qualified_type" => Some(format!(
            "{}.{}",
            node_text(node.child_by_field_name("package")?, source),
            node_text(node.child_by_field_name("name")?, source)
        )),
        _ => None,
    }
}

/// The type of `T{...}` and `&T{...}`.
fn built_type(value: Node, source: &str) -> Option<String> {
    match value.kind() {
        "composite_literal" => type_path(value.child_by_field_name("type")?, source),
        "unary_expression" => built_type(value.child_by_field_name("operand")?, source),
        _ => None,
    }
}

const CHAIN: ChainSyntax = ChainSyntax {
    own: &[],
    own_names: &[],
    supers: &[],
    super_calls: &[],
    names: &["identifier"],
    members: &[("selector_expression", "operand", "field")],
    calls: &["call_expression"],
    paths: &[],
    separator: "",
    through: &["parenthesized_expression", "unary_expression"],
    awaits: &[],
    elements: &["index_expression"],
    constructions: &[],
    passing: &[],
    loads: None,
};

/// The value of a local made from `value`: built by a literal, or what a call
/// or a chain of fields gives.
fn value_of(value: Node, source: &str) -> Option<Chain> {
    built_type(value, source)
        .map(Chain::typed)
        .or_else(|| chain(value, source, &CHAIN))
}

/// The names parameters, `:=`, `var`, `const` and `range` bind in `node`,
/// not those of the function literals in it.
fn bind_locals<'s>(node: Node, source: &'s str, bound: &mut Locals<'s>) {
    let value_at = |values: Option<Node>, index: usize| {
        value_of(values?.named_child(u32::try_from(index).ok()?)?, source)
    };
    match node.kind() {
        "parameter_declaration" | "variadic_parameter_declaration" | "var_spec" | "const_spec" => {
            let declared = node
                .child_by_field_name("type")
                .and_then(|node| type_path(node, source))
                .map(Chain::typed);
            for (index, name) in node.children_by_field_name("name").enumerate() {
                let value = declared
                    .clone()
                    .or_else(|| value_at(node.child_by_field_name("value"), index));
                bind_local(bound, node_text(name, source), value, 0);
            }
        }
        "short_var_declaration" | "range_clause" => {
            let is_range = node.kind() == "range_clause";
            let values = node.child_by_field_name("right");
            if let Some(left) = node.child_by_field_name("left") {
                for (index, name) in left
                    .named_children()
                    .enumerate()
                    .filter(|(_, name)| name.kind() == "identifier")
                {
                    // `for _, v := range xs`: the second name is an element.
                    let value = if is_range {
                        (index == 1)
                            .then(|| value_of(values?, source))
                            .flatten()
                            .map(|array| array.then(Step::Element))
                    } else {
                        value_at(values, index)
                    };
                    bind_local(bound, node_text(name, source), value, 0);
                }
            }
        }
        _ => {}
    }
    for child in node.named_children() {
        if child.kind() != "func_literal" {
            bind_locals(child, source, bound);
        }
    }
}

/// What a node is in a struct literal, beyond the slot it fills.
#[derive(Clone, Copy, Default)]
struct Role {
    /// The node is the key of a struct literal element.
    key: bool,
    parent_is_key: bool,
}

/// Whether a name in `slot` names a declaration rather than using a name: a
/// declaration's name, or the key of a struct literal.
fn binds(slot: Slot, role: Role) -> bool {
    match slot.parent {
        "function_declaration" | "type_spec" | "type_alias" | "type_parameter_declaration" => {
            slot.field == Some("name")
        }
        "literal_element" => role.parent_is_key,
        _ => false,
    }
}

fn collect<'tree>(
    node: Node<'tree>,
    slot: Slot<'tree>,
    role: Role,
    source: &str,
    found: &mut References,
) {
    let kind = node.kind();
    collect_scoped(
        kind,
        found,
        &["function_declaration", "method_declaration", "func_literal"],
        |found| walk(node, kind, slot, role, source, found),
        |bound| bind_locals(node, source, bound),
    );
}

fn walk<'tree>(
    node: Node<'tree>,
    kind: &'tree str,
    slot: Slot<'tree>,
    role: Role,
    source: &str,
    found: &mut References,
) {
    match kind {
        "import_declaration" => {
            found.imports.extend(imports(node, source));
            return;
        }
        "identifier" | "type_identifier" if !binds(slot, role) => {
            found.push(node.start_byte(), node_text(node, source), Qualifier::None);
        }
        "qualified_type" => {
            if let (Some(package), Some(name)) = (
                node.child_by_field_name("package"),
                node.child_by_field_name("name"),
            ) {
                found.push(
                    node.start_byte(),
                    node_text(name, source),
                    Qualifier::named(node_text(package, source)),
                );
            }
            return;
        }
        "selector_expression" => {
            if let (Some(operand), Some(field)) = (
                node.child_by_field_name("operand"),
                node.child_by_field_name("field"),
            ) {
                if let Some(value) = chain(operand, source, &CHAIN) {
                    found.push(
                        node.start_byte(),
                        node_text(field, source),
                        Qualifier::Chain(value),
                    );
                }
                // A bare name in front is no use of its own.
                if operand.kind() == "identifier" {
                    return;
                }
            }
        }
        "function_declaration" | "method_declaration" => {
            if let (Some(name), Some(returned)) =
                (node.child_by_field_name("name"), first_result(node, source))
            {
                found.returns.push((name.start_byte(), returned));
            }
        }
        "type_spec" | "type_alias" => {
            if let Some(body) = node.child_by_field_name("type") {
                match body.kind() {
                    "struct_type" => struct_fields(body, source, found),
                    "interface_type" => {
                        interface_specs(body, &type_parameter_names(node, source), source, found)
                    }
                    _ => {
                        if let Some(underlying) = type_path(body, source) {
                            found.underlying.push((body.start_byte(), underlying));
                        }
                    }
                }
            }
        }
        _ => {}
    }
    for (named_index, child) in node.named_children().enumerate() {
        let child_slot = Slot {
            parent: kind,
            field: child.field_name(),
        };
        let child_role = Role {
            key: kind == "keyed_element" && named_index == 0,
            parent_is_key: kind == "literal_element" && role.key,
        };
        collect(child, child_slot, child_role, source, found);
    }
}

/// The fields of a struct type, and the types it embeds.
fn struct_fields(body: Node, source: &str, found: &mut References) {
    for list in body
        .named_children()
        .filter(|child| child.kind() == "field_declaration_list")
    {
        for field in list
            .named_children()
            .filter(|child| child.kind() == "field_declaration")
        {
            let Some(declared) = field
                .child_by_field_name("type")
                .and_then(|declared| type_path(declared, source))
            else {
                continue;
            };
            let names: Vec<Node> = field.children_by_field_name("name").collect();
            if names.is_empty() {
                found.fields.push(Field {
                    offset: field.start_byte(),
                    name: None,
                    declared,
                });
                continue;
            }
            for name in names {
                found.fields.push(Field {
                    offset: field.start_byte(),
                    name: Some(node_text(name, source).to_owned()),
                    declared: declared.clone(),
                });
            }
        }
    }
}

/// The names of the type parameters of a `type_spec` or `type_alias`.
fn type_parameter_names<'s>(spec: Node, source: &'s str) -> Vec<&'s str> {
    spec.child_by_field_name("type_parameters")
        .into_iter()
        .flat_map(|list| list.named_children())
        .flat_map(|declaration| {
            declaration
                .children_by_field_name("name")
                .collect::<Vec<_>>()
        })
        .map(|name| node_text(name, source))
        .collect()
}

/// How many `[]` `node` has before one of `parameters`. Only slices count:
/// `type_path` spells `[]*E` and `[4]E` alike as `E[]`.
fn parameter_slice_depth(node: Node, parameters: &[&str], source: &str) -> Option<usize> {
    match node.kind() {
        "slice_type" => {
            let element = unparenthesized(node.child_by_field_name("element")?);
            Some(1 + parameter_slice_depth(element, parameters, source)?)
        }
        "type_identifier" if parameters.contains(&node_text(node, source)) => Some(0),
        _ => None,
    }
}

/// `T` of `(T)`, the same type.
fn unparenthesized(node: Node) -> Node {
    match node.named_child(0) {
        Some(inner) if node.kind() == "parenthesized_type" => unparenthesized(inner),
        _ => node,
    }
}

/// The methods an interface lists: members that are no entity. `parameters`
/// are the names of the interface's type parameters.
fn interface_specs(body: Node, parameters: &[&str], source: &str, found: &mut References) {
    found.interfaces.push(body.start_byte());
    for element in body
        .named_children()
        .filter(|child| matches!(child.kind(), "type_elem" | "constraint_elem"))
    {
        let terms: Vec<Node> = element.named_children().map(unparenthesized).collect();
        // Only a lone `T` can embed an interface, whose members it takes on.
        if let [term] = terms.as_slice()
            && let Some(declared) = type_path(*term, source)
        {
            found.fields.push(Field {
                offset: element.start_byte(),
                name: None,
                declared,
            });
        }
        // `any` or an interface literal admits more types than it names.
        if terms.iter().any(|term| {
            term.kind() == "interface_type"
                || (term.kind() == "type_identifier" && node_text(*term, source) == "any")
        }) {
            continue;
        }
        let mut restricting = TypeElement {
            offset: element.start_byte(),
            terms: Vec::new(),
            approximations: Vec::new(),
            parameter_slices: Vec::new(),
        };
        for term in terms {
            if term.kind() == "negated_type" {
                let Some(approximated) = term.named_child(0).map(unparenthesized) else {
                    continue;
                };
                if let Some(depth) = parameter_slice_depth(approximated, parameters, source)
                    .filter(|&depth| depth > 0)
                {
                    restricting.parameter_slices.push(depth);
                } else {
                    restricting
                        .approximations
                        .extend(type_path(approximated, source));
                }
            } else {
                restricting.terms.extend(type_path(term, source));
            }
        }
        found.type_elements.push(restricting);
    }
    for spec in body
        .named_children()
        .filter(|child| matches!(child.kind(), "method_elem" | "method_spec"))
    {
        let Some(name) = spec.child_by_field_name("name") else {
            continue;
        };
        found.specs.push(Spec {
            offset: spec.start_byte(),
            span: spec.byte_range(),
            name: node_text(name, source).to_owned(),
            returns: first_result(spec, source),
        });
    }
}

/// The type of the first result of a function or method.
fn first_result(declaration: Node, source: &str) -> Option<String> {
    let result = declaration.child_by_field_name("result")?;
    let first = if result.kind() == "parameter_list" {
        result.named_child(0)?.child_by_field_name("type")?
    } else {
        result
    };
    type_path(first, source)
}

/// `import "a/b"` and `import alias "a/b"`, singly or in a list; a blank or
/// dot import binds no name.
fn imports(declaration: Node, source: &str) -> Vec<Import> {
    let mut specs = Vec::new();
    let mut pending = vec![declaration];
    while let Some(node) = pending.pop() {
        for child in node.named_children() {
            if child.kind() == "import_spec" {
                specs.push(child);
            } else {
                pending.push(child);
            }
        }
    }
    specs
        .into_iter()
        .filter_map(|spec| {
            let alias = spec
                .child_by_field_name("name")
                .map(|alias| node_text(alias, source));
            (!matches!(alias, Some("_" | "."))).then_some(Import {
                local: alias.map(str::to_owned),
                module: node_text(spec.child_by_field_name("path")?, source)
                    .trim_matches(['"', '`'])
                    .to_owned(),
                member: None,
                within: None,
            })
        })
        .collect()
}

const SPEC_KINDS: [&str; 4] = ["var_spec", "const_spec", "type_spec", "type_alias"];

/// The specs of a declaration, whether they are its children or a list's.
fn specs(declaration: Node) -> impl Iterator<Item = Node> {
    declaration
        .named_children()
        .flat_map(|child| {
            let members = child
                .kind()
                .ends_with("_spec_list")
                .then(|| child.named_children())
                .into_iter()
                .flatten();
            std::iter::once(child).chain(members)
        })
        .filter(|node| SPEC_KINDS.contains(&node.kind()))
}

/// A function or method, or a declaration of a variable, constant or type.
/// A parenthesized group is an entity per spec, even of one spec, so that a
/// group keeps its shape as specs come and go; `var a = 1` is one entity
/// spanning the whole declaration.
fn go_entity<'t>(node: Node<'t>, source: &str) -> Option<Found<'t>> {
    let (kind, name, scope, owner, body_kinds): (_, _, _, _, &'static [&'static str]) =
        match node.kind() {
            "function_declaration" => (
                "function",
                node.child_by_field_name("name")?,
                None,
                None,
                &["block"],
            ),
            "method_declaration" => {
                let (scope, owner) = receiver(node, source).unzip();
                (
                    "method",
                    node.child_by_field_name("name")?,
                    scope,
                    owner,
                    &["block"],
                )
            }
            "var_declaration" | "const_declaration" | "type_declaration" | "var_spec"
            | "const_spec" | "type_spec" | "type_alias" => {
                let is_spec = SPEC_KINDS.contains(&node.kind());
                let mut declaration = node;
                if is_spec {
                    declaration = node.parent()?;
                    if declaration.kind().ends_with("_spec_list") {
                        declaration = declaration.parent()?;
                    }
                }
                let first = specs(declaration).next()?;
                let grouped = declaration
                    .children()
                    .any(|child| child.kind() == "(" || child.kind().ends_with("_spec_list"));
                if grouped != is_spec {
                    return None;
                }
                let kind = match declaration.kind() {
                    "var_declaration" => "variable",
                    "const_declaration" => "constant",
                    _ => "type",
                };
                let named = if is_spec { node } else { first };
                (kind, named.child_by_field_name("name")?, None, None, &[])
            }
            _ => return None,
        };
    Some(Found {
        scope,
        owner,
        ..Found::new(kind, name, body_kinds)
    })
}

/// `func (c *Cart[T]) Add()` is a member of `Cart`, and its id is built on it.
fn receiver(method: Node, source: &str) -> Option<(Scope, Owner)> {
    let receiver = method.child_by_field_name("receiver")?;
    let declared = receiver
        .named_children()
        .find(|child| child.kind() == "parameter_declaration")?
        .child_by_field_name("type")?;
    let type_name = type_path(declared, source)?;
    let owner = Owner {
        kind: "type",
        name: type_name.clone(),
    };
    let scope = Scope {
        receiver: type_name,
        name: node_text(method.child_by_field_name("name")?, source).to_owned(),
    };
    Some((scope, owner))
}

#[cfg(test)]
mod tests {
    use super::Go;
    use crate::extract::{Entity, ids};
    use crate::languages::{LanguagePlugin, Languages, statement_kind_names};
    use crate::syntax::Syntax;
    use crate::tokens::parse_tree;

    #[test]
    fn declarations_split_into_their_members() {
        let cases = [
            (
                "type S struct { A int; B string }",
                "type S struct {",
                ["field_declaration"; 2].as_slice(),
            ),
            (
                "type I interface { M() error; fmt.Stringer }",
                "type I interface {",
                ["method_elem", "type_elem"].as_slice(),
            ),
            (
                "func (c *C) F() { x := 1; return }",
                "func (c *C) F() {",
                ["short_var_declaration", "return_statement"].as_slice(),
            ),
            (
                "func F() {\n\t// a\n\tx := 1\n\t// b\n}",
                "func F() {",
                ["comment", "short_var_declaration", "comment"].as_slice(),
            ),
        ];
        for (source, head, kinds) in cases {
            let tree = parse_tree(&Go, source).expect("parse");
            let span = 0..source.len();
            let body = Go
                .declaration_body(&Syntax::new(tree.clone(), Go.grammar()), &span, source)
                .expect("body");
            assert_eq!(source.get(..body.head_end), Some(head), "{source}");
            let grammar = tree.language();
            let found = statement_kind_names(&grammar, &body);
            assert_eq!(found, kinds, "{source}");
        }
    }

    fn extract(source: &str) -> Vec<Entity> {
        Languages::default()
            .extract_entities("a.go", source)
            .expect("entities")
    }

    #[test]
    fn declarations_are_functions_methods_types_variables_and_constants() {
        let entities = extract(
            "package p\n\nfunc F() {}\n\ntype T struct{}\n\nvar V = 1\n\nconst C = 2\n\ntype A = T\n\ntype G[E any] = []E\n",
        );
        let found: Vec<_> = entities
            .iter()
            .map(|entity| (entity.kind.as_str(), entity.name.as_str()))
            .collect();
        assert_eq!(
            found,
            [
                ("function", "F"),
                ("type", "T"),
                ("variable", "V"),
                ("constant", "C"),
                ("type", "A"),
                ("type", "G")
            ]
        );
    }

    #[test]
    fn a_parenthesized_group_is_one_entity_per_spec() {
        let entities = extract(
            "package p\n\nvar (\n\ta = 1\n\tb = 2\n)\n\nconst (\n\tc = 1\n)\n\ntype (\n\tX int\n\tY = X\n)\n\ntype (\n\tP int\n\tQ int\n)\n",
        );
        let found: Vec<_> = entities
            .iter()
            .map(|entity| {
                (
                    entity.name.as_str(),
                    entity.span.start_line,
                    entity.span.end_line,
                )
            })
            .collect();
        assert_eq!(
            found,
            [
                ("a", 4, 4),
                ("b", 5, 5),
                ("c", 9, 9),
                ("X", 13, 13),
                ("Y", 14, 14),
                ("P", 18, 18),
                ("Q", 19, 19)
            ]
        );
    }

    #[test]
    fn a_const_spec_with_several_names_is_named_by_the_first() {
        assert_eq!(
            ids(&extract("package p\n\nconst a, b = 1, 2\n")),
            ["a.go::constant::a"]
        );
    }

    #[test]
    fn declarations_in_a_function_body_nest_under_it_even_in_closures() {
        let source = "package p\n\nfunc F() {\n\tvar x int\n\ttype L struct{}\n\tg := func() {\n\t\tconst k = 1\n\t}\n\t_ = g\n}\n\nvar V = func() { var hidden int }\n";
        assert_eq!(
            ids(&extract(source)),
            [
                "a.go::function::F",
                "a.go::function::F::x",
                "a.go::function::F::L",
                "a.go::function::F::k",
                "a.go::variable::V",
            ]
        );
    }

    #[test]
    fn a_method_takes_its_receiver_type_as_the_owner_in_its_id() {
        let source = "package p\n\nfunc (c *Cart[T]) Add() {}\n\ntype Cart[T any] struct{}\n\nfunc (c Cart[T]) Del() {}\n\nfunc (Other) Name() {}\n\nfunc (**Cart) Odd() {}\n";
        let entities = extract(source);
        let found: Vec<_> = entities
            .iter()
            .map(|entity| {
                (
                    entity.id.as_str(),
                    entity.receiver.as_deref(),
                    entity.parent,
                )
            })
            .collect();
        assert_eq!(
            found,
            [
                ("a.go::type::Cart::Add", Some("Cart"), None),
                ("a.go::type::Cart", None, None),
                ("a.go::type::Cart::Del", Some("Cart"), None),
                ("a.go::type::Other::Name", Some("Other"), None),
                ("a.go::type::Cart::Odd", Some("Cart"), None),
            ]
        );
    }

    #[test]
    fn a_method_of_a_type_declared_in_a_function_is_its_child() {
        let source = "package p\n\nfunc F() {\n\ttype L struct{}\n}\n\nfunc (l L) M() {}\n";
        let entities = extract(source);
        let found: Vec<_> = entities
            .iter()
            .map(|entity| {
                (
                    entity.id.as_str(),
                    entity.receiver.as_deref(),
                    entity.parent,
                )
            })
            .collect();
        assert_eq!(
            found,
            [
                ("a.go::function::F", None, None),
                ("a.go::function::F::L", None, Some(0)),
                ("a.go::function::F::L::M", None, Some(1)),
            ]
        );
    }

    #[test]
    fn colliding_ids_take_ordinals() {
        let source = "package p\n\nfunc init() {}\n\nfunc init() {}\n\nfunc (a A) M() {}\n\nfunc (a A) M() {}\n";
        assert_eq!(
            ids(&extract(source)),
            [
                "a.go::function::init#1",
                "a.go::function::init#2",
                "a.go::type::A::M#1",
                "a.go::type::A::M#2",
            ]
        );
    }

    #[test]
    fn a_method_nests_under_the_first_of_several_types_of_its_name() {
        let source =
            "package p\n\ntype Cart struct{}\n\ntype Cart struct{}\n\nfunc (c Cart) M() {}\n";
        assert_eq!(
            ids(&extract(source)),
            [
                "a.go::type::Cart#1",
                "a.go::type::Cart#2",
                "a.go::type::Cart#1::M"
            ]
        );
    }

    #[test]
    fn a_method_declared_first_nests_under_the_first_type_of_its_name() {
        let source =
            "package p\n\nfunc (c Cart) M() {}\n\ntype Cart struct{}\n\ntype Cart struct{}\n";
        assert_eq!(
            ids(&extract(source)),
            [
                "a.go::type::Cart#1::M",
                "a.go::type::Cart#1",
                "a.go::type::Cart#2"
            ]
        );
    }

    #[test]
    fn doc_comments_belong_to_the_declaration_below() {
        let source = "package p\n\n// F does.\n// Twice.\nfunc F() {}\n";
        let entities = extract(source);
        assert_eq!(entities[0].span.start_line, 3);
        assert_eq!(entities[0].span.start_byte, 11);
    }

    #[test]
    fn methods_are_scoped_by_their_receiver_whether_or_not_the_type_is_here() {
        use crate::extract::scope;
        let source =
            "package p\n\ntype A struct{}\n\nfunc (a *A) One() {}\n\nfunc (b Other[T]) Two() {}\n";
        let entities = Languages::default()
            .extract_entities("p.go", source)
            .expect("entities");
        let scopes: Vec<_> = (0..entities.len())
            .map(|index| (entities[index].name.as_str(), scope(&entities, index)))
            .collect();
        assert_eq!(
            scopes,
            [
                ("A", vec![]),
                ("One", vec![("type", "A")]),
                ("Two", vec![("type", "Other")]),
            ]
        );
        assert!(entities.iter().all(|entity| entity.parent.is_none()));
    }
}
