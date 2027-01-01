use std::sync::LazyLock;

use tree_sitter::{Language as Grammar, Query};

use semdiff_lang_api::extract::{Entity, Extractor, Found, Name, Scope};
use semdiff_lang_api::syntax::{Syntax, SyntaxNode as Node};
use semdiff_lang_api::tokens::LeafKind;
use semdiff_lang_api::{
    Body, Chain, Comments, FileIndex, GraphRules, Import, LanguageGraph, LanguageInfo,
    LanguagePlugin, Locals, Qualifier, References, Scoping, Start, Step, TestCandidate, Visit,
    returned_values, same_line, statements, walk_scoped,
};

pub static PLUGINS: &[&dyn LanguagePlugin] = &[&Lua];

struct Lua;

static GRAMMAR: LazyLock<Grammar> = LazyLock::new(|| tree_sitter_lua::LANGUAGE.into());
static HIGHLIGHTS: LazyLock<Option<Query>> =
    LazyLock::new(|| semdiff_lang_api::compile_query(&GRAMMAR, tree_sitter_lua::HIGHLIGHTS_QUERY));

static INFO: LanguageInfo = LanguageInfo {
    qualified_name_fields: &["field", "method"],
    interpreters: &["lua", "luajit"],
    comments: Comments {
        line: "--",
        inner_doc: None,
        block: Some(("--[[", "]]")),
        block_level: Some('='),
    },
    string_text_kinds: &["string_content"],
    identifier_kinds: &["identifier"],
    bare_block_kinds: &["block"],
    ..LanguageInfo::new("lua", "Lua", &["lua"])
};

static RULES: GraphRules = GraphRules {
    // A module is the table it returns, `M.f`; its local functions are
    // private.
    exports_by_receiver: true,
    // Module-level code (`describe`/`it` blocks) is no entity, so the graph
    // misses the calls in it and would still call the callers complete.
    resolves_calls: false,
    ..GraphRules::DEFAULT
};

impl LanguagePlugin for Lua {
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

    /// Module-level locals, `M.field = value` and `return M` are not entities.
    fn extract_entities(&self, path: &str, syntax: &Syntax) -> Option<Vec<Entity>> {
        let mut extractor = Extractor::code(path, syntax.source(), self.info().comments);
        extractor.walk(syntax.root(), lua_function);
        Some(extractor.finish())
    }

    /// `item.quantity` is not a use of a variable `quantity`.
    fn leaf_kind(&self, node: Node) -> LeafKind {
        let field = node.kind() == "identifier"
            && node.parent().is_some_and(|parent| {
                matches!(
                    parent.kind(),
                    "dot_index_expression" | "method_index_expression"
                ) && parent.child_by_field_name("table") != Some(node)
            });
        if field {
            LeafKind::FieldName
        } else {
            LeafKind::Grammar(node.kind_id())
        }
    }

    fn ends_block(&self, kind: &str) -> bool {
        kind == "return_statement"
    }

    fn is_block_statement(&self, kind: &str) -> bool {
        matches!(
            kind,
            "block"
                | "do_statement"
                | "if_statement"
                | "for_statement"
                | "while_statement"
                | "repeat_statement"
        )
    }

    fn is_delimited(&self, body: Node) -> bool {
        body.kind() == "block"
    }

    /// The header ends at the parameter list (or at a comment on its line);
    /// `end` is the tail. tree-sitter-lua leaves the comments before the first
    /// statement and after the last one outside the `block`.
    fn declaration_parts(&self, body: Node) -> Option<Body> {
        let parameters =
            std::iter::successors(body.prev_sibling(), |node: &Node| node.prev_sibling())
                .find(|node| node.kind() == "parameters")?;
        let leading = comments_from(parameters.next_sibling());
        let trailing = comments_from(body.next_sibling());
        let on_header_line =
            |comment: &&Node| same_line(body.source(), parameters.end_byte(), comment.start_byte());
        let head_end = leading
            .iter()
            .take_while(on_header_line)
            .last()
            .map_or(parameters.end_byte(), |comment| comment.end_byte());
        let as_statement = |comment: &Node| (comment.byte_range(), comment.kind_id());
        let mut found: Vec<_> = leading
            .iter()
            .skip_while(on_header_line)
            .map(as_statement)
            .collect();
        found.extend(statements(body));
        found.extend(trailing.iter().map(as_statement));
        Some(Body {
            collection: None,
            head_end,
            statements: found,
        })
    }
}

impl LanguageGraph for Lua {
    fn rules(&self) -> &GraphRules {
        &RULES
    }

    /// busted's `describe`/`it` blocks are calls, not entities. Whatever a spec or test file says about an entity, in a
    /// function or at module level, is a test reaching it.
    fn is_test(&self, candidate: &TestCandidate) -> bool {
        candidate.file.ends_with("_spec.lua") || candidate.file.ends_with("_test.lua")
    }

    fn references(&self, syntax: &Syntax) -> References {
        let mut found = References::default();
        walk_scoped(
            (syntax.root(), None),
            &mut found,
            FUNCTIONS,
            &SCOPING,
            walk,
            |(function, _), locals| {
                bound_names(function, locals);
                // `function T:m` declares `self`, unless a local of its own does.
                if is_method(function) {
                    locals.bind_implicit("self", Chain::from(Start::Own));
                }
            },
            |function, _| {
                let name = function.child_by_field_name("name")?;
                returned_values(function, name, FUNCTIONS, |returned| {
                    let value = match returned.kind() {
                        "expression_list" => returned
                            .named_child(0)
                            .filter(|_| returned.named_children().count() == 1)?,
                        _ => returned,
                    };
                    value_chain(value)
                })
            },
        );
        found
    }

    /// `require("a.b")` is `a/b.lua` or `a/b/init.lua` below a source root
    /// (`lua/`) the tree does not name.
    fn resolve_module<'a>(
        &self,
        from: &str,
        module: &str,
        files: &FileIndex<'a>,
    ) -> Option<&'a str> {
        let path = module.replace('.', "/");
        files.find_module(from, &[format!("{path}.lua"), format!("{path}/init.lua")])
    }

    /// A receiver is spelled `M › sub`.
    fn owner_key(&self, path: &[&str]) -> String {
        path.join(".").replace(RECEIVER_SEPARATOR, ".")
    }
}

/// A `function_declaration`: `function f`, `local function f`,
/// How a receiver's path is spelled in `Scope::receiver` (`M › sub`).
const RECEIVER_SEPARATOR: &str = " › ";

/// `function M.sub.f` or `function M:m`. The id keeps the whole path; the
/// table is the scope of the function, as a Go receiver is.
fn lua_function(node: Node<'_>) -> Option<Found<'_>> {
    if node.kind() != "function_declaration" {
        return None;
    }
    let name = node.child_by_field_name("name").or_else(|| {
        node.named_children()
            .find(|child| child.kind() == "identifier")
    })?;
    let path = name.text();
    let compact = path.split_whitespace().collect::<String>();
    let scope = compact.rsplit_once(['.', ':']).map(|(table, name)| Scope {
        receiver: table.replace('.', RECEIVER_SEPARATOR),
        name: name.to_owned(),
    });
    Some(Found {
        scope,
        ..Found::new(
            "function",
            Name::Composed {
                text: path.to_owned(),
                excluded: vec![name],
            },
            &["block"],
        )
    })
}

/// `a.b.c` of a table expression; `None` when it is not a path of names. A
/// loop down the path, as a path can be longer than a thread's stack has room
/// to recurse.
fn table_path(node: Node) -> Option<String> {
    // The names of the path, the last first.
    let mut names = Vec::new();
    let mut node = node;
    while node.kind() == "dot_index_expression" {
        names.push(node.child_by_field_name("field")?.text());
        node = node.child_by_field_name("table")?;
    }
    if node.kind() != "identifier" {
        return None;
    }
    names.push(node.text());
    names.reverse();
    Some(names.join("."))
}

const FUNCTIONS: &[&str] = &["function_declaration", "function_definition"];

const SCOPING: Scoping = Scoping {
    within: &[
        "parameters",
        "variable_list",
        "assignment_statement",
        "variable_declaration",
        "for_numeric_clause",
        "for_generic_clause",
    ],
    blocks: &["block"],
    parts: &[("for_statement", "body")],
    closed: &[],
};

/// Names a function declares as parameters, loop variables or locals, not
/// those of the functions in it. A name `require` binds is an import.
fn bound_names<'s>(function: Node<'s>, names: &mut Locals<'s>) {
    for node in function.named_descendants_without(|node| FUNCTIONS.contains(&node.kind())) {
        let (variables, imports, values) = match node.kind() {
            "parameters" => (Some(node), 0, None),
            "for_numeric_clause" => {
                if let Some(name) = node.child_by_field_name("name") {
                    names.bind(name, None, 0);
                }
                (None, 0, None)
            }
            "for_generic_clause" => (node.named_child(0), 0, None),
            "variable_declaration" => match node.named_child(0) {
                Some(inner) if inner.kind() == "assignment_statement" => (
                    inner.named_child(0),
                    usize::from(required_module(inner).is_some()),
                    inner.named_child(1),
                ),
                inner => (inner, 0, None),
            },
            _ => (None, 0, None),
        };
        // `local total = total()` calls the `total` around it.
        let from = if node.kind() == "variable_declaration" {
            node.end_byte()
        } else {
            0
        };
        if let Some(variables) = variables {
            let values: Vec<Node> =
                values.map_or_default(|values| values.named_children().collect());
            for (index, name) in variables
                .named_children()
                .filter(|name| name.kind() == "identifier")
                .enumerate()
                .skip(imports)
            {
                let value = values.get(index).and_then(|&value| value_chain(value));
                names.bind(name, value, from);
            }
        }
    }
}

/// The value of an expression: a name, a member of one, the result of a call,
/// or the table `setmetatable` gives the metatable `T` (an instance of `T`).
/// A loop down to the start of the chain, not recursion: calls can be chained
/// deeper than a worker thread's stack has room for.
fn value_chain(node: Node) -> Option<Chain> {
    // What each link of the chain adds, the last link first.
    let mut steps = Vec::new();
    let mut node = node;
    let start = loop {
        match node.kind() {
            "identifier" => break Start::Named(node.text().to_owned()),
            "dot_index_expression" => {
                let field = node.child_by_field_name("field")?.text();
                steps.push(Step::Field(field.to_owned()));
                node = node.child_by_field_name("table")?;
            }
            "parenthesized_expression" => node = node.named_child(0)?,
            "function_call" => {
                if let Some(module) = required(node) {
                    break Start::Module(module.to_owned());
                }
                let callee = node.child_by_field_name("name")?;
                if callee.kind() == "method_index_expression" {
                    let method = callee.child_by_field_name("method")?.text();
                    steps.push(Step::Call(method.to_owned()));
                    node = callee.child_by_field_name("table")?;
                    continue;
                }
                match table_path(callee)?.as_str() {
                    "setmetatable" => {
                        let metatable = node.child_by_field_name("arguments")?.named_child(1)?;
                        match table_path(metatable)? {
                            path if path == "self" => node = metatable,
                            path => break Start::Type(path),
                        }
                    }
                    // A module whose name is computed is unknown.
                    "require" => return None,
                    path => break Start::Returned(path.to_owned()),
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

/// `function T:m`.
fn is_method(function: Node) -> bool {
    function
        .child_by_field_name("name")
        .is_some_and(|name| name.kind() == "method_index_expression")
}

fn walk<'s>(
    (node, parent): Visit<'s, Option<Node<'s>>>,
    found: &mut References,
    children: &mut Vec<Visit<'s, Option<Node<'s>>>>,
) {
    let member = match node.kind() {
        // The declaration's own name and parameters bind, they do not use.
        "function_declaration" => {
            if let Some(body) = node.child_by_field_name("body") {
                children.push((body, Some(node)));
            }
            return;
        }
        "assignment_statement" => {
            found.imports.extend(require(node));
            None
        }
        "dot_index_expression" => node.child_by_field_name("field"),
        "method_index_expression" => node.child_by_field_name("method"),
        "identifier" => {
            let is_member = parent.is_some_and(|parent| match parent.kind() {
                "dot_index_expression" | "method_index_expression" => {
                    parent.child_by_field_name("table") != Some(node)
                }
                "field" => parent.child_by_field_name("name") == Some(node),
                _ => false,
            });
            if !is_member {
                found.push(node.start_byte(), node.text(), Qualifier::None);
            }
            None
        }
        _ => None,
    };
    if let (Some(member), Some(table)) = (member, node.child_by_field_name("table")) {
        let qualifier = table_path(table)
            .map(Qualifier::named)
            .or_else(|| value_chain(table).map(Qualifier::Chain));
        if let Some(qualifier) = qualifier {
            found.push(node.start_byte(), member.text(), qualifier);
        }
    }
    children.extend(node.named_children().map(|child| (child, Some(node))));
}

/// The module `require("a.b")` loads in the first value of an assignment.
fn required_module(assignment: Node<'_>) -> Option<&str> {
    required(assignment.named_child(1)?.named_child(0)?)
}

/// The module the call `require("a.b")` loads. Decided by spelling: a file
/// that defines its own `require` is taken to load modules with it too.
fn required(call: Node<'_>) -> Option<&str> {
    if call.kind() != "function_call" {
        return None;
    }
    let callee = call.child_by_field_name("name")?;
    let module = call
        .child_by_field_name("arguments")?
        .named_child(0)
        .filter(|argument| argument.kind() == "string")?
        .child_by_field_name("content")?;
    (callee.text() == "require").then(|| module.text())
}

/// `local x = require("a.b")`, which holds from its declaration to the end of
/// its block. A plain `x = require("a.b")` binds the name file-wide.
fn require(assignment: Node) -> Option<Import> {
    let module = required_module(assignment)?;
    let local = assignment.named_child(0)?.named_child(0)?;
    let declaration = assignment
        .parent()
        .filter(|declaration| declaration.kind() == "variable_declaration");
    let block = declaration
        .and_then(Node::parent)
        .filter(|block| block.kind() == "block");
    let within = declaration
        .zip(block)
        .map(|(declaration, block)| declaration.start_byte()..block.end_byte());
    Some(Import {
        local: Some(local.text().to_owned()),
        module: module.to_owned(),
        member: None,
        within,
    })
}

fn comments_from(start: Option<Node>) -> Vec<Node> {
    std::iter::successors(start, |node: &Node| node.next_sibling())
        .take_while(|node| node.kind() == "comment")
        .collect()
}

#[cfg(test)]
mod tests {
    use semdiff_lang_api::extract::{Entity, comment_start, scope};
    use semdiff_lang_api::syntax::Syntax;
    use semdiff_lang_api::testing::{entities, ids, statement_kind_names};
    use semdiff_lang_api::tokens::parse_tree;
    use semdiff_lang_api::{LanguageGraph, LanguagePlugin, TestCandidate};

    use super::Lua;

    #[test]
    fn comments_directly_above_a_function_belong_to_it() {
        let source = "local M = {}\n\n--- doc\n-- two\n--[[ three ]]\n--[[\n four\n]]\nfunction M.a() end\n\n-- apart\n\nfunction M.b() end\n";
        let start = |text: &str| source.find(text).expect("text");
        let found = |text: &str| comment_start(source, start(text), Lua.info().comments);
        assert_eq!(found("function M.a"), start("--- doc"));
        assert_eq!(found("function M.b"), start("function M.b"));
    }

    #[test]
    fn leveled_block_comments_belong_to_the_function_below() {
        let source = "--[==[\n a ]] b\n]==]\nfunction f() end\n";
        let found = comment_start(
            source,
            source.find("function").expect("f"),
            Lua.info().comments,
        );
        assert_eq!(found, 0);
    }

    fn extract(source: &str) -> Vec<Entity> {
        entities(&Lua, "m.lua", source)
    }

    #[test]
    fn functions_are_scoped_by_the_module_table_they_are_stored_in() {
        let source = "local M = {}\nlocal function a() local function inner() end end\nfunction M.b() end\nfunction M:c() end\nfunction M.sub.d() end\nfunction M.sub:e() end\n";
        let entities = extract(source);
        let found: Vec<_> = (0..entities.len())
            .map(|index| {
                let names: Vec<_> = scope(&entities, index)
                    .into_iter()
                    .map(|(_, name)| name)
                    .collect();
                (names.join(" > "), entities[index].name.as_str())
            })
            .collect();
        assert_eq!(
            found,
            [
                (String::new(), "a"),
                ("a".to_owned(), "inner"),
                ("M".to_owned(), "b"),
                ("M".to_owned(), "c"),
                ("M › sub".to_owned(), "d"),
                ("M › sub".to_owned(), "e"),
            ]
        );
    }

    #[test]
    fn ids_carry_the_whole_path_and_nest_under_the_enclosing_function() {
        let source =
            "local function a()\n  local function inner() end\nend\nfunction M.sub:e() end\n";
        let entities = extract(source);
        assert_eq!(
            ids(&entities),
            [
                "m.lua::function::a",
                "m.lua::function::a::inner",
                "m.lua::function::M.sub:e",
            ]
        );
        let kinds: Vec<_> = entities.iter().map(|entity| entity.kind.as_str()).collect();
        assert_eq!(kinds, ["function", "function", "function"]);
        assert_eq!(entities[1].parent, Some(0));
        assert_eq!(entities[2].parent, None);
        assert_eq!(entities[2].receiver.as_deref(), Some("M › sub"));
    }

    #[test]
    fn a_qualified_function_has_no_parent_even_inside_another_function() {
        let entities = extract("local function a()\n  function M.x() end\nend\n");
        assert_eq!(entities[1].id, "m.lua::function::a::M.x");
        assert_eq!(entities[1].parent, None);
        assert_eq!(entities[1].receiver.as_deref(), Some("M"));
    }

    #[test]
    fn only_function_declarations_are_entities() {
        let source = "local x = 1\nlocal f = function() function inner() end end\nM.g = function() end\nreturn M\n";
        assert_eq!(ids(&extract(source)), ["m.lua::function::inner"]);
    }

    #[test]
    fn functions_in_control_flow_are_found_and_keep_the_enclosing_parent() {
        let source = "local function a()\n  if x then\n    local function b() end\n  end\nend\n";
        let entities = extract(source);
        assert_eq!(
            ids(&entities),
            ["m.lua::function::a", "m.lua::function::a::b"]
        );
        assert_eq!(entities[1].parent, Some(0));
    }

    #[test]
    fn colliding_ids_take_ordinals() {
        let source =
            "if x then\n  function f() end\nelse\n  function f() end\nend\nfunction g() end\n";
        let entities = extract(source);
        assert_eq!(
            ids(&entities),
            [
                "m.lua::function::f#1",
                "m.lua::function::f#2",
                "m.lua::function::g",
            ]
        );
    }

    #[test]
    fn spacing_inside_a_qualified_name_does_not_change_the_id() {
        assert_eq!(
            ids(&extract("function M . sub : e() end\nfunction M.f() end\n")),
            ["m.lua::function::M.sub:e", "m.lua::function::M.f"]
        );
    }

    #[test]
    fn colliding_ids_on_one_line_count_on() {
        let source = "do function f() end function f() end function f() end end\n";
        assert_eq!(
            ids(&extract(source)),
            [
                "m.lua::function::f#1",
                "m.lua::function::f#2",
                "m.lua::function::f#3"
            ]
        );
    }

    #[test]
    fn repeats_and_their_children_do_not_move_with_an_edit_above() {
        let source = "if x then\n  function f() end\nelse\n  function f()\n    function g() end\n  end\nend\n";
        let moved = format!("-- more\n-- lines\n{source}");
        assert_eq!(ids(&extract(source)), ids(&extract(&moved)));
    }

    #[test]
    fn children_follow_the_colliding_parent_they_sit_in() {
        let source = "if x then\n  function f()\n    function g() end\n  end\nelse\n  function f()\n    function g() end\n  end\nend\n";
        let entities = extract(source);
        assert_eq!(
            ids(&entities),
            [
                "m.lua::function::f#1",
                "m.lua::function::f#1::g",
                "m.lua::function::f#2",
                "m.lua::function::f#2::g",
            ]
        );
        assert_eq!(entities[1].parent, Some(0));
        assert_eq!(entities[3].parent, Some(2));
    }

    #[test]
    fn spans_start_at_the_doc_comments_and_lines_follow() {
        let source = "local x = 1\n\n--- doc\n-- more\nfunction f()\nend\n";
        let entity = &extract(source)[0];
        assert_eq!(entity.span.start_byte, source.find("--- doc").expect("doc"));
        assert_eq!(entity.span.end_byte, source.trim_end().len());
        assert_eq!((entity.span.start_line, entity.span.end_line), (3, 6));
    }

    #[test]
    fn the_structural_hash_ignores_the_name_comments_and_layout() {
        let hash = |source: &str| extract(source)[0].computed_hash().map(str::to_owned);
        let original = hash("function f(a)\n  return a + 1\nend\n");
        assert!(original.is_some());
        assert_eq!(original, hash("function g(a) -- hi\n  return   a+1\nend\n"));
        assert_ne!(original, hash("function f(a)\n  return a + 2\nend\n"));
    }

    fn parse(source: &str) -> tree_sitter::Tree {
        parse_tree(&Lua, source).expect("parse")
    }

    #[test]
    fn declarations_split_after_the_parameter_list() {
        let cases = [
            (
                "function f(a, b)\n  local x = 1\n  return x\nend\n",
                "function f(a, b)",
                ["variable_declaration", "return_statement"].as_slice(),
            ),
            (
                "local function f() return 1 end\n",
                "local function f()",
                ["return_statement"].as_slice(),
            ),
            (
                "function M:f(a) -- note\n  -- first\n  x()\n  -- last\nend\n",
                "function M:f(a) -- note",
                ["comment", "function_call", "comment"].as_slice(),
            ),
            (
                "function f(\n  a,\n  b\n)\n  if a then b() end\n  for i = 1, 2 do b() end\nend\n",
                "function f(\n  a,\n  b\n)",
                ["if_statement", "for_statement"].as_slice(),
            ),
        ];
        for (source, head, kinds) in cases {
            let tree = parse(source);
            let span = 0..source.trim_end().len();
            let body = Lua
                .declaration_body(&Syntax::new(tree.clone(), source, Lua.grammar()), &span)
                .expect("body");
            assert_eq!(source.get(..body.head_end), Some(head), "{source}");
            let grammar = tree.language();
            let found = statement_kind_names(&grammar, &body);
            assert_eq!(found, kinds, "{source}");
        }
    }

    #[test]
    fn a_function_without_statements_is_not_split() {
        let source = "function f()\n  -- todo\nend\n";
        let tree = parse(source);
        assert!(
            Lua.declaration_body(
                &Syntax::new(tree.clone(), source, Lua.grammar()),
                &(0..source.len())
            )
            .is_none()
        );
    }

    #[test]
    fn functions_declared_in_a_spec_file_are_tests() {
        let candidate = |file| TestCandidate {
            file,
            kind: "function",
            name: "helper",
            declaration: "",
            parent: None,
        };
        assert!(Lua.is_test(&candidate("spec/cart_spec.lua")));
        assert!(Lua.is_test(&candidate("test/cart_test.lua")));
        assert!(!Lua.is_test(&candidate("lua/cart.lua")));
        assert!(Lua.is_test(&TestCandidate {
            kind: "module",
            ..candidate("spec/cart_spec.lua")
        }));
    }
}
