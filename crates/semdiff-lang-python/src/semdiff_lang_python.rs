use std::ops::Range;
use std::sync::LazyLock;

use tree_sitter::{Language as Grammar, Query, Tree};

use semdiff_lang_api::extract::{Entity, Extractor, Found, indent_before};
use semdiff_lang_api::syntax::{Syntax, SyntaxNode as Node};
use semdiff_lang_api::tokens::LeafKind;
use semdiff_lang_api::{
    Body, Chain, ChainSyntax, Comments, Export, FileIndex, GraphRules, Implements, Import,
    LanguageGraph, LanguageInfo, LanguagePlugin, Locals, Qualifier, References, Scoping, Visit,
    chain, directory_of, dotted_path as shared_path, is_async, relative, returned_values,
    same_line, statements, walk_scoped,
};

pub static PLUGINS: &[&dyn LanguagePlugin] = &[&Python];

struct Python;

static GRAMMAR: LazyLock<Grammar> = LazyLock::new(|| tree_sitter_python::LANGUAGE.into());
static HIGHLIGHTS: LazyLock<Option<Query>> = LazyLock::new(|| {
    semdiff_lang_api::compile_query(&GRAMMAR, tree_sitter_python::HIGHLIGHTS_QUERY)
});

static INFO: LanguageInfo = LanguageInfo {
    interpreters: &["python"],
    comments: Comments::SCRIPT,
    string_text_kinds: &["string_content"],
    identifier_kinds: &["identifier"],
    indented_block: Some("block"),
    bare_block_kinds: &["block"],
    // tree-sitter-python leaves the text of a string around its escape
    // sequences, and of an f-string's format spec, without a node.
    text_gap_kinds: &["string_content", "format_specifier"],
    ..LanguageInfo::new("python", "Python", &["py", "pyi"])
};

static RULES: GraphRules = GraphRules {
    owner_kinds: &["class"],
    constructor_kinds: &["class"],
    constructor_members: &["__new__", "__init__"],
    ..GraphRules::DEFAULT
};

impl LanguagePlugin for Python {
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

    /// Module constants, imports and `if __name__` blocks are not entities.
    fn extract_entities(&self, path: &str, syntax: &Syntax) -> Option<Vec<Entity>> {
        let mut extractor =
            Extractor::code(path, syntax.source(), self.info().comments).methods_in(&["class"]);
        extractor.walk(syntax.root(), python_definition);
        Some(extractor.finish())
    }

    /// A docstring (the first statement of a module, class or def) is prose:
    /// it is diffed by word like the data formats.
    fn words(&self, node: Node) -> Option<Range<usize>> {
        (node.kind() == "string_content" && is_docstring(node)).then(|| node.byte_range())
    }

    /// `item.quantity` is not a use of a variable `quantity`.
    fn leaf_kind(&self, node: Node) -> LeafKind {
        let attribute = node.kind() == "identifier"
            && node.parent().is_some_and(|parent| {
                parent.kind() == "attribute"
                    && parent.child_by_field_name("attribute") == Some(node)
            });
        if attribute {
            LeafKind::FieldName
        } else {
            LeafKind::Grammar(node.kind_id())
        }
    }

    fn is_delimited(&self, body: Node) -> bool {
        body.kind() == "block"
    }

    /// An indented body starts after the `:`, or, when the body is on later
    /// lines, after the rest of that line (a trailing comment belongs to the
    /// header; the indentation belongs to the first statement, so every
    /// statement carries its own). Comments on lines of their own between the
    /// `:` and the first statement sit outside the `block` node.
    fn declaration_parts(&self, body: Node) -> Option<Body> {
        let text = body.source();
        let mut before: Vec<Node> =
            std::iter::successors(body.prev_sibling(), |node: &Node| node.prev_sibling()).collect();
        let colon_at = before.iter().position(|node| node.kind() == ":")?;
        let colon = *before.get(colon_at)?;
        before.truncate(colon_at);
        let own_line = |comment: &&Node| !same_line(text, colon.end_byte(), comment.start_byte());
        let mut found: Vec<_> = before
            .iter()
            .rev()
            .filter(own_line)
            .map(|comment| (comment.byte_range(), comment.kind_id()))
            .collect();
        found.extend(statements(body));
        let head_end = if same_line(text, colon.end_byte(), body.start_byte()) {
            colon.end_byte()
        } else {
            let rest = text.get(colon.end_byte()..)?;
            let line = rest.find('\n').map_or(rest.len(), |newline| {
                rest.get(..newline)
                    .map_or(newline, |line| line.trim_end_matches('\r').len())
            });
            colon.end_byte() + line
        };
        Some(Body {
            collection: None,
            head_end,
            statements: found,
        })
    }

    /// tree-sitter-python accepts what Python rejects (`a = 1` then a
    /// shallower `b = 2` that matches no enclosing level), and staging half of
    /// a reindent makes exactly that.
    fn has_syntax_error(&self, tree: &Tree, source: &str) -> bool {
        tree.root_node().has_error()
            || uneven_indentation(&Syntax::new(tree.clone(), source, self.grammar()))
    }
}

impl LanguageGraph for Python {
    fn rules(&self) -> &GraphRules {
        &RULES
    }

    fn references(&self, syntax: &Syntax) -> References {
        let mut found = References::default();
        walk_scoped(
            (syntax.root(), None),
            &mut found,
            FUNCTIONS,
            &SCOPING,
            walk,
            |(function, _), locals| bound_names(function, locals),
            |function, _| {
                let name = function
                    .child_by_field_name("name")
                    .filter(|_| function.child_by_field_name("return_type").is_none())?;
                returned_values(function, name, FUNCTIONS, |value| chain(value, &CHAIN))
            },
        );
        found
    }

    /// `pkg.mod` is `pkg/mod.py` or `pkg/mod/__init__.py` below a source root
    /// the tree does not name; `.mod` is relative to the importing package,
    /// one more dot for each package up.
    fn resolve_module<'a>(
        &self,
        from: &str,
        module: &str,
        files: &FileIndex<'a>,
    ) -> Option<&'a str> {
        let dots = module
            .chars()
            .take_while(|&character| character == '.')
            .count();
        let path = module.trim_start_matches('.').replace('.', "/");
        if dots == 0 {
            return files.find_module(from, &[format!("{path}.py"), format!("{path}/__init__.py")]);
        }
        let joined = relative(
            directory_of(from),
            &format!("./{}{path}", "../".repeat(dots - 1)),
        )?;
        [format!("{joined}.py"), format!("{joined}/__init__.py")]
            .iter()
            .find_map(|candidate| files.get(candidate))
    }
}

fn dotted_path(node: Node) -> Option<String> {
    shared_path(node, &["attribute"], "attribute")
}

/// Whether `node` names a parameter, a keyword argument or a definition
/// rather than using a name.
fn binds(node: Node, parent: Option<Node>) -> bool {
    let Some(parent) = parent else {
        return false;
    };
    let is_field = |field| parent.child_by_field_name(field) == Some(node);
    match parent.kind() {
        "attribute" => is_field("attribute"),
        "keyword_argument" | "function_definition" | "class_definition" => is_field("name"),
        "default_parameter" | "typed_default_parameter" => is_field("name"),
        "typed_parameter" => parent.named_child(0) == Some(node),
        "parameters" | "list_splat_pattern" | "dictionary_splat_pattern" => true,
        _ => false,
    }
}

/// The names an assignment target, loop variable or `as` target binds.
fn target_names<'s>(target: Node<'s>, names: &mut Locals<'s>) {
    match target.kind() {
        "identifier" => {
            names.bind(target, None, 0);
        }
        "pattern_list"
        | "tuple_pattern"
        | "list_pattern"
        | "list_splat_pattern"
        | "dictionary_splat_pattern"
        | "parenthesized_expression"
        | "tuple"
        | "list"
        | "as_pattern_target"
        | "typed_parameter" => {
            for child in target.named_children() {
                target_names(child, names);
            }
        }
        _ => {}
    }
}

/// Names a function binds, not those of the functions in it: parameters,
/// assignment targets, loop and comprehension variables, `with` and `except`
/// aliases, walrus targets. What it declares `global` or `nonlocal` is bound
/// outside of it.
fn bound_names<'s>(function: Node<'s>, names: &mut Locals<'s>) {
    let mut outer = Vec::new();
    for node in function.named_descendants_without(|node| FUNCTIONS.contains(&node.kind())) {
        if matches!(node.kind(), "global_statement" | "nonlocal_statement") {
            outer.extend(node.named_children().map(Node::text));
        }
        bind_names(node, names);
    }
    for name in outer {
        names.unbind(name);
    }
}

/// The names `node` itself binds, of those `bound_names` lists.
fn bind_names<'s>(node: Node<'s>, names: &mut Locals<'s>) {
    let targets: Vec<Node> = match node.kind() {
        "parameters" | "lambda_parameters" => node.named_children().collect(),
        "default_parameter" | "typed_default_parameter" | "named_expression" => {
            node.child_by_field_name("name").into_iter().collect()
        }
        "assignment" | "augmented_assignment" | "for_statement" | "for_in_clause" => {
            node.child_by_field_name("left").into_iter().collect()
        }
        "as_pattern" | "except_clause" => node.child_by_field_name("alias").into_iter().collect(),
        _ => Vec::new(),
    };
    for target in targets {
        target_names(target, names);
    }
    bind_class(node, names);
}

/// The class a name is annotated with (`x: C`, `x: "C"`, `x: C | None`,
/// `x: Optional[C]`).
fn annotation_path(node: Node) -> Option<String> {
    match node.kind() {
        "type" => annotation_path(node.named_child(0)?),
        "identifier" | "attribute" => dotted_path(node),
        "string" => {
            let content = node
                .named_children()
                .find(|part| part.kind() == "string_content")?;
            Some(content.text().to_owned())
        }
        "generic_type" => {
            let head = node.named_child(0)?;
            let argument = node.named_child(1)?.named_child(0)?;
            (head.text() == "Optional")
                .then(|| annotation_path(argument))
                .flatten()
        }
        "binary_operator" => [
            node.child_by_field_name("left")?,
            node.child_by_field_name("right")?,
        ]
        .into_iter()
        .filter(|side| side.text() != "None")
        .find_map(annotation_path),
        _ => None,
    }
}

/// Types the name an annotation or an assignment from a call `C(...)`
/// declares as an instance of `C`.
fn bind_class<'s>(node: Node<'s>, names: &mut Locals<'s>) {
    let (name, declared) = match node.kind() {
        "typed_parameter" => (node.named_child(0), node.child_by_field_name("type")),
        "typed_default_parameter" => (
            node.child_by_field_name("name"),
            node.child_by_field_name("type"),
        ),
        "assignment" => (
            node.child_by_field_name("left"),
            node.child_by_field_name("type"),
        ),
        _ => return,
    };
    let value = declared
        .and_then(annotation_path)
        .map(Chain::typed)
        .or_else(|| chain(node.child_by_field_name("right")?, &CHAIN));
    if let (Some(name), Some(value)) = (name.filter(|name| name.kind() == "identifier"), value) {
        names.bind(name, Some(value), 0);
    }
}

const FUNCTIONS: &[&str] = &["function_definition", "lambda"];

const SCOPING: Scoping = Scoping {
    within: &[
        "parameters",
        "lambda_parameters",
        "default_parameter",
        "typed_default_parameter",
        "typed_parameter",
        "list_splat_pattern",
        "dictionary_splat_pattern",
        "pattern_list",
        "tuple_pattern",
        "list_pattern",
        "assignment",
        "expression_statement",
        "as_pattern_target",
        "as_pattern",
        "with_item",
        "with_clause",
    ],
    blocks: &["block"],
    parts: &[("for_statement", "body"), ("with_statement", "body")],
    closed: &[("block", "class_definition")],
};

/// What a name is bound in.
const SCOPES: &[&str] = &["module", "function_definition", "class_definition"];

const CHAIN: ChainSyntax = ChainSyntax {
    own: &[],
    own_names: &["self", "cls"],
    supers: &[],
    super_calls: &["super"],
    names: &["identifier"],
    members: &[("attribute", "object", "attribute")],
    calls: &["call"],
    paths: &[],
    separator: "",
    through: &["parenthesized_expression"],
    awaits: &["await"],
    elements: &[],
    constructions: &[],
    passing: &[],
    loads: None,
};

fn walk<'s>(
    (node, parent): Visit<'s, Option<Node<'s>>>,
    found: &mut References,
    children: &mut Vec<Visit<'s, Option<Node<'s>>>>,
) {
    if node.kind() == "function_definition"
        && let Some(name) = node.child_by_field_name("name")
    {
        if is_async(node) {
            found.promised.push(name.start_byte());
        }
        if let Some(returned) = node
            .child_by_field_name("return_type")
            .and_then(annotation_path)
        {
            found.returns.push((name.start_byte(), returned));
        }
    }
    // Keyword arguments (`metaclass=`) are no bases; a generic base
    // (`Base[int]`) is its class.
    if node.kind() == "class_definition"
        && let Some(bases) = node.child_by_field_name("superclasses")
    {
        found.implements.extend(
            bases
                .named_children()
                .filter_map(|base| match base.kind() {
                    "subscript" => base.child_by_field_name("value"),
                    _ => Some(base),
                })
                .filter_map(dotted_path)
                .map(|supertype| Implements {
                    offset: node.start_byte(),
                    supertype,
                    inherits: true,
                }),
        );
    }
    match node.kind() {
        "import_statement" | "import_from_statement" => {
            let mut brought = imports(node);
            // The last binding of a name wins: a later `def` or `class`.
            brought.retain(|import| {
                import
                    .local
                    .as_deref()
                    .is_none_or(|local| !defined_after(node, local))
            });
            found.exports.extend(
                brought
                    .iter()
                    .filter(|import| import.within.is_none())
                    .filter_map(|import| {
                        let alias = Export::Alias {
                            name: import.local.clone()?,
                            module: Some(import.module.clone()),
                            member: Some(import.member.clone()?),
                            offset: None,
                        };
                        Some((node.start_byte(), alias))
                    }),
            );
            if let Some(module) = node.child_by_field_name("module_name")
                && node
                    .named_children()
                    .any(|child| child.kind() == "wildcard_import")
            {
                let all = Export::All {
                    module: module.text().to_owned(),
                };
                found.exports.push((node.start_byte(), all));
            }
            found.imports.extend(brought);
            return;
        }
        "identifier" if !binds(node, parent) => {
            found.push(node.start_byte(), node.text(), Qualifier::None);
        }
        "attribute" => {
            let qualifier = node.child_by_field_name("object").and_then(|object| {
                dotted_path(object)
                    .map(|path| match path.as_str() {
                        "self" | "cls" => Qualifier::own(),
                        _ => Qualifier::named(path),
                    })
                    .or_else(|| chain(object, &CHAIN).map(Qualifier::Chain))
            });
            if let (Some(qualifier), Some(attribute)) =
                (qualifier, node.child_by_field_name("attribute"))
            {
                found.push(node.start_byte(), attribute.text(), qualifier);
            }
        }
        _ => {}
    }
    children.extend(node.named_children().map(|child| (child, Some(node))));
}

/// Whether a `def` or `class` after `statement` in its scope binds `name`:
/// after it in its block, or after a `try`, `if` or `with` it stands in.
fn defined_after(statement: Node, name: &str) -> bool {
    std::iter::successors(Some(statement), |node| node.parent())
        .take_while(|node| !SCOPES.contains(&node.kind()))
        .flat_map(|node| std::iter::successors(node.next_sibling(), |next| next.next_sibling()))
        .filter_map(|node| match node.kind() {
            "decorated_definition" => node.child_by_field_name("definition"),
            _ => Some(node),
        })
        .filter(|node| matches!(node.kind(), "function_definition" | "class_definition"))
        .any(|definition| {
            definition
                .child_by_field_name("name")
                .is_some_and(|defined| defined.text() == name)
        })
}

/// The names `import a.b`, `import a.b as c` and `from a import b as c` bind.
fn imports(statement: Node) -> Vec<Import> {
    let module = statement.child_by_field_name("module_name").map(Node::text);
    statement
        .children_by_field_name("name")
        .filter_map(|name| {
            let (imported, local) = match name.kind() {
                "aliased_import" => (
                    name.child_by_field_name("name")?,
                    name.child_by_field_name("alias")?,
                ),
                _ => (name, name),
            };
            let imported = imported.text().to_owned();
            Some(Import {
                local: Some(local.text().to_owned()),
                module: module.map_or_else(|| imported.clone(), str::to_owned),
                member: module.map(|_| imported),
                // A class body's import is a class attribute, no module name.
                within: std::iter::successors(statement.parent(), |node| node.parent())
                    .find(|ancestor| {
                        matches!(ancestor.kind(), "function_definition" | "class_definition")
                    })
                    .map(Node::byte_range),
            })
        })
        .collect()
}

/// A `def` or `class`, methods included. A decorated one spans its
/// decorators too; `@property`, `@x.setter`, `@x.deleter` make it an accessor
/// and `@staticmethod` a static member.
fn python_definition(node: Node<'_>) -> Option<Found<'_>> {
    let mut kind = match node.kind() {
        "function_definition" => "function",
        "class_definition" => "class",
        _ => return None,
    };
    let name = node.child_by_field_name("name")?;
    let name_text = name.text();
    let outer = node
        .parent()
        .filter(|parent| parent.kind() == "decorated_definition");
    let mut is_static = false;
    if let Some(decorated) = outer {
        for decorator in decorated
            .named_children()
            .filter(|child| child.kind() == "decorator")
        {
            let written = decorator.text().trim_start_matches('@').trim();
            match written {
                "staticmethod" => is_static = true,
                "property" => kind = "getter",
                _ => match written
                    .strip_prefix(name_text)
                    .and_then(|rest| rest.strip_prefix('.'))
                {
                    Some("setter") => kind = "setter",
                    Some("deleter") => kind = "deleter",
                    _ => {}
                },
            }
        }
    }
    Some(Found {
        outer,
        is_static,
        ..Found::new(kind, name, &["block"])
    })
}

/// The text of a string that is the first statement of a module, class or
/// function body.
fn is_docstring(content: Node) -> bool {
    let statement = content.parent().and_then(Node::parent);
    let Some(statement) = statement.filter(|node| node.kind() == "expression_statement") else {
        return false;
    };
    let Some(container) = statement.parent() else {
        return false;
    };
    matches!(container.kind(), "module" | "block")
        && statement.named_children().count() == 1
        && container
            .named_children()
            .find(|child| child.kind() != "comment")
            == Some(statement)
}

/// Statements sharing a block start at one column, and a block is indented
/// further than the statement that owns it.
fn uneven_indentation(syntax: &Syntax) -> bool {
    let column = |node: Node| indent_before(syntax.source(), node.start_byte()).map(str::len);
    syntax
        .nodes()
        .filter(|node| matches!(node.kind(), "module" | "block"))
        .any(|node| {
            let mut columns = node
                .named_children()
                .filter(|child| child.kind() != "comment")
                .filter_map(column);
            columns.next().is_some_and(|first| {
                columns.any(|column| column != first)
                    || node.kind() == "block"
                        && node
                            .parent()
                            .and_then(column)
                            .is_some_and(|owner| owner >= first)
            })
        })
}

#[cfg(test)]
mod tests {
    use semdiff_lang_api::LanguagePlugin;
    use semdiff_lang_api::extract::{Entity, comment_start};
    use semdiff_lang_api::syntax::Syntax;
    use semdiff_lang_api::testing::{entities, ids, statement_kind_names};
    use semdiff_lang_api::tokens::parse_tree;

    use super::Python;

    fn extract(source: &str) -> Vec<Entity> {
        entities(&Python, "m.py", source)
    }

    #[test]
    fn a_comment_above_a_function_is_its_own_after_one_that_ends_the_function_before() {
        let source = "def f():\n    pass\n    # end of f\n# about g\ndef g():\n    pass\n";
        let entities = extract(source);
        let g = entities
            .iter()
            .find(|entity| entity.name == "g")
            .expect("g");
        assert_eq!(g.span.start_line, 4);
    }

    #[test]
    fn functions_classes_and_methods_are_entities() {
        let source = "class C(Base):\n    def m(self): pass\n    class Inner:\n        async def n(self): pass\n\ndef f():\n    def local(): pass\n";
        let entities = extract(source);
        assert_eq!(
            ids(&entities),
            [
                "m.py::class::C",
                "m.py::class::C::m",
                "m.py::class::C::Inner",
                "m.py::class::C::Inner::n",
                "m.py::function::f",
                "m.py::function::f::local",
            ]
        );
        let kinds: Vec<_> = entities.iter().map(|entity| entity.kind.as_str()).collect();
        assert_eq!(
            kinds,
            ["class", "method", "class", "method", "function", "function"]
        );
        let parents: Vec<_> = entities.iter().map(|entity| entity.parent).collect();
        assert_eq!(parents, [None, Some(0), Some(0), Some(2), None, Some(4)]);
    }

    #[test]
    fn assignments_imports_and_main_guards_are_not_entities() {
        let source = "import os\nX = 1\nf = lambda: 1\nif __name__ == \"__main__\":\n    main()\n";
        assert!(extract(source).is_empty());
    }

    #[test]
    fn definitions_in_control_flow_keep_the_enclosing_parent() {
        let source = "try:\n    import x\nexcept ImportError:\n    def f(): pass\nclass C:\n    if flag:\n        def m(self): pass\n    with a:\n        def n(self): pass\n";
        let entities = extract(source);
        assert_eq!(
            ids(&entities),
            [
                "m.py::function::f",
                "m.py::class::C",
                "m.py::class::C::m",
                "m.py::class::C::n",
            ]
        );
        assert_eq!(entities[2].parent, Some(1));
    }

    #[test]
    fn a_def_under_control_flow_in_a_class_is_a_method() {
        let source = "class C:\n    if flag:\n        def m(self): pass\n    def f(self):\n        def inner(): pass\n";
        let kinds: Vec<_> = extract(source).iter().map(|e| e.kind.clone()).collect();
        assert_eq!(kinds, ["class", "method", "method", "function"]);
    }

    #[test]
    fn accessors_have_the_kinds_typescript_gives_theirs() {
        let source = "class C:\n    @property\n    def x(self): pass\n    @x.setter\n    def x(self, v): pass\n    @x.deleter\n    def x(self): pass\n";
        let kinds: Vec<_> = extract(source).iter().map(|e| e.kind.clone()).collect();
        assert_eq!(kinds, ["class", "getter", "setter", "deleter"]);
    }

    #[test]
    fn a_static_method_and_an_instance_method_of_one_name_differ() {
        let source = "class C:\n    @staticmethod\n    def x(): pass\n    def x(self): pass\n";
        assert_eq!(
            ids(&extract(source)),
            [
                "m.py::class::C",
                "m.py::class::C::x.static",
                "m.py::class::C::x"
            ]
        );
    }

    #[test]
    fn a_decorated_definition_is_one_entity_named_by_the_definition() {
        let source = "@route(\"/\")\n@other\nclass C:\n    @property\n    def p(self): pass\n\n@deco\ndef f(): pass\n";
        let entities = extract(source);
        assert_eq!(
            ids(&entities),
            ["m.py::class::C", "m.py::class::C::p", "m.py::function::f"]
        );
        assert_eq!(entities[0].name, "C");
        assert_eq!(entities[0].span.start_byte, 0);
        assert_eq!(entities[0].span.start_line, 1);
        assert_eq!(entities[1].parent, Some(0));
        let start = source.find("@property").expect("decorator");
        assert_eq!(entities[1].span.start_byte, start);
        assert_eq!(
            entities[1].span.end_byte,
            source.find("\n\n@deco").expect("end")
        );
    }

    #[test]
    fn nested_definitions_under_a_decorated_function_nest_under_it() {
        let source = "@deco\ndef f():\n    def g(): pass\n    @d\n    class K: pass\n";
        let entities = extract(source);
        assert_eq!(
            ids(&entities),
            [
                "m.py::function::f",
                "m.py::function::f::g",
                "m.py::function::f::K"
            ]
        );
        assert_eq!(entities[2].kind, "class");
        assert_eq!(entities[2].parent, Some(0));
    }

    #[test]
    fn colliding_ids_take_ordinals() {
        let source = "if x:\n    def f(): pass\nelse:\n    def f(): pass\ndef g(): pass\n";
        assert_eq!(
            ids(&extract(source)),
            [
                "m.py::function::f#1",
                "m.py::function::f#2",
                "m.py::function::g"
            ]
        );
    }

    #[test]
    fn property_setters_and_deleters_carry_their_role() {
        let source = "class C:\n    @property\n    def x(self): pass\n    @x.setter\n    def x(self, v): pass\n    @x.deleter\n    def x(self): pass\n";
        let entities = extract(source);
        assert_eq!(
            ids(&entities),
            [
                "m.py::class::C",
                "m.py::class::C::x",
                "m.py::class::C::x.setter",
                "m.py::class::C::x.deleter"
            ]
        );
        assert_eq!(entities[2].name, "x");
    }

    #[test]
    fn redefinitions_collide() {
        let source = "class C:\n    def x(self): pass\n    def x(self, v): pass\n";
        assert_eq!(
            ids(&extract(source)),
            [
                "m.py::class::C",
                "m.py::class::C::x#1",
                "m.py::class::C::x#2"
            ]
        );
    }

    #[test]
    fn spans_start_at_the_comments_above_and_lines_follow() {
        let source = "x = 1\n\n# doc\n# more\n@deco\ndef f():\n    pass\n";
        let entity = &extract(source)[0];
        assert_eq!(entity.span.start_byte, source.find("# doc").expect("doc"));
        assert_eq!(entity.span.end_byte, source.trim_end().len());
        assert_eq!((entity.span.start_line, entity.span.end_line), (3, 7));
    }

    #[test]
    fn the_hashbang_line_is_the_files_not_the_first_functions() {
        let source = "#!/usr/bin/env python3\n# doc\ndef f():\n    pass\n";
        let entity = &extract(source)[0];
        assert_eq!(entity.span.start_byte, source.find("# doc").expect("doc"));
    }

    #[test]
    fn the_structural_hash_ignores_the_name_comments_and_layout() {
        let hash = |source: &str| extract(source)[0].computed_hash().map(str::to_owned);
        let original = hash("@d\ndef f(a):\n    return a + 1\n");
        assert!(original.is_some());
        assert_eq!(original, hash("@d\ndef g(a):  # hi\n    return   a+1\n"));
        assert_ne!(original, hash("@d\ndef f(a):\n    return a + 2\n"));
        assert_ne!(original, hash("def f(a):\n    return a + 1\n"));
    }

    #[test]
    fn declarations_split_after_the_colon_that_ends_the_header() {
        let cases = [
            (
                "def f(a, b):\n    x = 1\n    return x\n",
                "def f(a, b):",
                ["expression_statement", "return_statement"].as_slice(),
            ),
            (
                "class C(Base):  # note\n    \"\"\"doc\"\"\"\n    def m(self): pass\n",
                "class C(Base):  # note",
                ["expression_statement", "function_definition"].as_slice(),
            ),
            (
                "@route(\"/\")\n@other\nasync def f(): return 1\n",
                "@route(\"/\")\n@other\nasync def f():",
                ["return_statement"].as_slice(),
            ),
            (
                "def f():  # c\r\n    return 1\r\n",
                "def f():  # c",
                ["return_statement"].as_slice(),
            ),
            (
                "def f(\n    a,\n) -> int:\n    # first\n    return a\n",
                "def f(\n    a,\n) -> int:",
                ["comment", "return_statement"].as_slice(),
            ),
        ];
        for (source, head, kinds) in cases {
            let tree = parse_tree(&Python, source).expect("parse");
            let span = 0..source.trim_end().len();
            let body = Python
                .declaration_body(&Syntax::new(tree.clone(), source, Python.grammar()), &span)
                .expect("body");
            assert_eq!(source.get(..body.head_end), Some(head), "{source}");
            let grammar = tree.language();
            let found = statement_kind_names(&grammar, &body);
            assert_eq!(found, kinds, "{source}");
        }
    }

    #[test]
    fn hashes_directly_above_an_item_belong_to_it() {
        let source = "x = 1\n\n# one\n  # two\n@deco\ndef b(): pass\n#! shebang-like\n\n# apart\n\ndef c(): pass\n";
        let start = |text: &str| source.find(text).expect("text");
        let found = |text: &str| comment_start(source, start(text), Python.info().comments);
        assert_eq!(found("@deco"), start("# one"));
        assert_eq!(found("def c"), start("def c"));
    }

    #[test]
    fn a_method_with_a_comment_above_it_is_split_at_its_own_body() {
        let source = "class B:\n    # c\n    def g(x):\n        return 1\n";
        let tree = parse_tree(&Python, source).expect("parse");
        let start = source.find("# c").expect("comment");
        let span = start..source.trim_end().len();
        let body = Python
            .declaration_body(&Syntax::new(tree.clone(), source, Python.grammar()), &span)
            .expect("body");
        assert_eq!(source.get(start..body.head_end), Some("# c\n    def g(x):"));
    }

    #[test]
    fn indentation_that_python_would_reject_is_a_syntax_error() {
        let cases = [
            ("def f():\n    a = 1\n    b = 2\n", false),
            ("def f():\n    a = 1\n  b = 2\n", true),
            (
                "def f():\n    if a:\n        b = 1\n      c = 2\n    return 1\n",
                true,
            ),
            (
                "def f():\n  a = 1\n  for x in y:\n    b = 2\n  return a\n",
                false,
            ),
            (
                "class C:\n    def f(self): pass\n\n    def g(self):\n        return 1\n",
                false,
            ),
            (
                "def f():\n    a = 1\n  for x in y:\n    b = 2\n    return a\n",
                true,
            ),
            ("x = 1\n  y = 2\n", true),
            ("if a:\n    b = 1\nelse:\n    b = 2\n", false),
            ("x = (1,\n  2)\ny = 3\n", false),
            ("def f():\n    a = 1\n# note\n    b = 2\n  # odd\n", false),
        ];
        for (source, rejected) in cases {
            let tree = parse_tree(&Python, source).expect("parse");
            assert_eq!(Python.has_syntax_error(&tree, source), rejected, "{source}");
        }
    }
}
