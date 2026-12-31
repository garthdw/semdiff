// Tests are gated by the languages they parse; a build without all of
// them leaves some helpers unused.
use std::fs;

use super::*;
use crate::analysis::PATHOLOGICAL_LIMIT;
use semdiff_test_support::every_language;

fn graph_of(files: &[(&str, &str)]) -> Graph {
    let sources = files
        .iter()
        .map(|(path, source)| ((*path).to_owned(), (*source).to_owned()))
        .collect();
    Graph::from_sources(&every_language(), &sources, &[])
}

fn dependents(graph: &Graph, id: &str) -> Vec<String> {
    graph
        .dependents(id)
        .into_iter()
        .map(|node| node.id.clone())
        .collect()
}

fn dispatchers(graph: &Graph, id: &str) -> Vec<String> {
    graph
        .by_id
        .get(id)
        .into_iter()
        .flat_map(|&index| graph.dispatchers_of(index))
        .filter_map(|dispatcher| graph.nodes.get(dispatcher))
        .map(|node| node.id.clone())
        .collect()
}

#[test]
fn a_name_is_resolved_in_its_own_file_but_never_across_the_tree() {
    let graph = graph_of(&[
        (
            "a.lua",
            "local function f() end\nlocal function g() f() end\n",
        ),
        ("b.lua", "local function h() f() end\n"),
    ]);
    assert_eq!(
        dependents(&graph, "a.lua::function::f"),
        ["a.lua::function::g"]
    );
}

#[test]
fn owner_members_are_reached_through_self_and_the_owner_name() {
    let graph = graph_of(&[(
        "m.lua",
        "local M = {}\nfunction M.a() end\nfunction M:b() self:a() end\nfunction M.c() M.a() end\n",
    )]);
    assert_eq!(
        dependents(&graph, "m.lua::function::M.a"),
        ["m.lua::function::M:b", "m.lua::function::M.c"]
    );
}

#[test]
fn the_root_of_a_qualifier_that_names_an_entity_is_a_use_of_it() {
    for (path, source, id) in [
        (
            "a.py",
            "class Config:\n    def get(self): pass\n\ndef f():\n    return Config.get(1)\n",
            "a.py::class::Config",
        ),
        (
            "a.ts",
            "export class Cart { static make() {} }\nexport function f() { return Cart.make(); }\n",
            "a.ts::class::Cart",
        ),
        (
            "a.rs",
            "const SCOPES: [&str; 1] = [\"a\"];\nfn f(kind: &str) -> bool { SCOPES.contains(&kind) }\n",
            "a.rs::constant::SCOPES",
        ),
        (
            "a.rs",
            "struct Cart;\nimpl Cart { fn new() -> Cart { Cart } }\nfn f() { Cart::new(); }\n",
            "a.rs::struct::Cart",
        ),
    ] {
        let graph = graph_of(&[(path, source)]);
        assert!(
            dependents(&graph, id)
                .iter()
                .any(|dependent| dependent.ends_with("::f")),
            "{id}"
        );
    }
}

fn reaches(graph: &Graph, id: &str, name: &str) -> bool {
    graph
        .impact_bounded(id, 0)
        .iter()
        .any(|(node, _)| node.name == name)
}

const PLUGIN: &str =
    "pub trait Plugin { fn run(&self); }\npub struct A;\nimpl Plugin for A { fn run(&self) {} }\n";

#[test]
fn a_rust_trait_method_reaches_the_methods_of_its_impls() {
    let graph = graph_of(&[(
        "a.rs",
        &format!("{PLUGIN}fn call(plugin: &dyn Plugin) {{ plugin.run(); }}\n"),
    )]);
    assert!(reaches(&graph, "a.rs::impl::Plugin for A::run", "call"));
}

#[test]
fn rust_receivers_typed_by_a_bound_or_a_trait_object_call_the_trait() {
    for call in [
        "fn call<T: Plugin>(plugin: T) { plugin.run(); }",
        "fn call<T>(plugin: &T) where T: Plugin + Send { plugin.run(); }",
        "fn call(plugin: impl Plugin) { plugin.run(); }",
        "fn call(plugin: Box<dyn Plugin>) { plugin.run(); }",
        "fn call(plugin: &'static dyn Plugin) { plugin.run(); }",
        "type Shared = &'static dyn Plugin;\nfn call(plugin: Shared) { plugin.run(); }",
    ] {
        let graph = graph_of(&[("a.rs", &format!("{PLUGIN}{call}\n"))]);
        assert!(
            reaches(&graph, "a.rs::impl::Plugin for A::run", "call"),
            "{call}"
        );
    }
}

#[test]
fn a_rust_trait_and_its_alias_are_followed_across_files() {
    let graph = graph_of(&[
        ("Cargo.toml", "[package]\nname = \"app\"\n"),
        ("src/lib.rs", "pub mod plugin;\nmod b;\nmod user;\n"),
        (
            "src/plugin.rs",
            "pub trait Plugin { fn run(&self); }\npub type Shared = &'static dyn Plugin;\n",
        ),
        (
            "src/b.rs",
            "use crate::plugin::Plugin;\npub struct B;\nimpl Plugin for B { fn run(&self) {} }\n",
        ),
        (
            "src/user.rs",
            "use crate::plugin::Shared;\nfn call(plugin: Shared) { plugin.run(); }\n",
        ),
    ]);
    assert!(reaches(&graph, "src/b.rs::impl::Plugin for B::run", "call"));
}

#[test]
fn a_bare_name_is_not_a_member() {
    let graph = graph_of(&[("m.lua", "function M.a() end\nfunction M.b() a() end\n")]);
    assert!(dependents(&graph, "m.lua::function::M.a").is_empty());
}

#[test]
fn a_function_depends_on_the_functions_it_declares_and_calls() {
    let graph = graph_of(&[
        (
            "m.lua",
            "local function outer()\n  local function inner() end\n  inner()\nend\n",
        ),
        (
            "a.ts",
            "export const evaluate = () => {\n  const pair = () => 1\n  return pair()\n}\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "m.lua::function::outer::inner"),
        ["m.lua::function::outer"]
    );
    assert_eq!(
        dependents(&graph, "a.ts::function::evaluate::pair"),
        ["a.ts::function::evaluate"]
    );
}

/// The dependents of `f` in the file at `path`, whose `source` stands for
/// `chain` by `{chain}`.
fn dependents_beside(path: &str, source: &str, chain: &str) -> Vec<String> {
    let source = source.replace("{chain}", chain);
    dependents(
        &graph_of(&[(path, &source)]),
        &format!("{path}::function::f"),
    )
}

/// Operators chained this long nest one node per operator, deeper than a
/// worker thread's stack holds the frames of a recursive walk.
fn operators() -> String {
    chained_operators("+")
}

fn chained_operators(operator: &str) -> String {
    vec!["1"; 50_000].join(&format!(" {operator} "))
}

/// Calls chained deeper than a worker thread's stack holds the frames of
/// a recursive walk, each `link`. Fewer than `operators`: each call in
/// the chain reads the rest of it.
fn chained_calls(link: &str) -> String {
    link.repeat(3_000)
}

#[test]
fn a_use_past_a_long_typescript_chain_is_found() {
    let source = "export function f() { return 1 }\nexport function g() { return {chain} + f() }\n";
    assert_eq!(
        dependents_beside("a.ts", source, &operators()),
        ["a.ts::function::g"]
    );
    let source = "export function f() { return 1 }\nexport function g() { return f(){chain} }\n";
    assert_eq!(
        dependents_beside("a.ts", source, &chained_calls(".y()")),
        ["a.ts::function::g"]
    );
    let source = "export function f() { return 1 }\nexport function g() { const y: {chain} = f(); return y }\n";
    assert_eq!(
        dependents_beside("a.ts", source, &chained_operators("|")),
        ["a.ts::function::g"]
    );
}

#[test]
fn a_use_past_a_long_python_chain_is_found() {
    let source = "def f():\n    return 1\n\ndef g():\n    return {chain} + f()\n";
    assert_eq!(
        dependents_beside("a.py", source, &operators()),
        ["a.py::function::g"]
    );
    let source = "def f():\n    return 1\n\ndef g():\n    return f(){chain}\n";
    assert_eq!(
        dependents_beside("a.py", source, &chained_calls(".y()")),
        ["a.py::function::g"]
    );
}

#[test]
fn a_use_past_a_long_go_chain_is_found() {
    let source =
        "package a\n\nfunc f() int { return 1 }\n\nfunc g() int { return {chain} + f() }\n";
    assert_eq!(
        dependents_beside("a.go", source, &operators()),
        ["a.go::function::g"]
    );
    let source = "package a\n\nfunc f() int { return 1 }\n\nfunc g() int { return f(){chain} }\n";
    assert_eq!(
        dependents_beside("a.go", source, &chained_calls(".y()")),
        ["a.go::function::g"]
    );
}

#[test]
fn a_use_past_a_long_rust_chain_is_found() {
    let source = "fn f() -> i32 { 1 }\n\nfn g() -> i32 { {chain} + f() }\n";
    assert_eq!(
        dependents_beside("a.rs", source, &operators()),
        ["a.rs::function::g"]
    );
    let source = "fn f() -> i32 { 1 }\n\nfn g() -> i32 { f(){chain} }\n";
    assert_eq!(
        dependents_beside("a.rs", source, &chained_calls(".y()")),
        ["a.rs::function::g"]
    );
}

#[test]
fn a_use_past_a_long_lua_chain_is_found() {
    let source = "local function f() return 1 end\nlocal function g() return {chain} + f() end\n";
    assert_eq!(
        dependents_beside("a.lua", source, &operators()),
        ["a.lua::function::g"]
    );
    let source = "local function f() return 1 end\nlocal function g() return f(){chain} end\n";
    assert_eq!(
        dependents_beside("a.lua", source, &chained_calls(":y()")),
        ["a.lua::function::g"]
    );
}

#[test]
fn an_owner_and_its_members_are_not_dependents_of_each_other() {
    let graph = graph_of(&[(
        "a.ts",
        "export class Cart {\n  make() { return new Cart() }\n}\n",
    )]);
    assert!(dependents(&graph, "a.ts::class::Cart").is_empty());
    assert!(dependents(&graph, "a.ts::class::Cart::make").is_empty());
}

#[test]
fn imports_resolve_to_their_file() {
    let graph = graph_of(&[
        (
            "lua/cart/init.lua",
            "local M = {}\nfunction M.price() end\nreturn M\n",
        ),
        (
            "app.lua",
            "local cart = require(\"cart\")\nlocal function show() cart.price() end\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "lua/cart/init.lua::function::M.price"),
        ["app.lua::function::show"]
    );
}

#[test]
fn a_lua_member_of_a_call_result_reaches_what_the_call_returns() {
    let graph = graph_of(&[(
        "cart.lua",
        "local Cart = {}\nCart.__index = Cart\nfunction Cart.new() return setmetatable({}, Cart) end\nfunction Cart.price() end\nfunction Cart:add() return self end\nfunction Cart:total() end\nlocal Other = {}\nfunction Other.price() end\nfunction Other:total() end\nlocal function make() return Cart end\nlocal function show() make().price() end\nlocal function sum() Cart.new():add():total() end\n",
    )]);
    assert_dependents(
        &graph,
        &[
            (
                "cart.lua::function::Cart.price",
                &["cart.lua::function::show"],
            ),
            (
                "cart.lua::function::Cart:total",
                &["cart.lua::function::sum"],
            ),
            ("cart.lua::function::Other.price", &[]),
            ("cart.lua::function::Other:total", &[]),
        ],
    );
}

#[test]
fn a_lua_require_of_a_computed_name_reaches_no_module() {
    let graph = graph_of(&[(
        "app.lua",
        "local M = {}\nfunction M.price() end\nlocal function require(name) return M end\nlocal function show(name) require(name).price() end\n",
    )]);
    assert_dependents(&graph, &[("app.lua::function::M.price", &[])]);
}

#[test]
fn a_lua_chain_starting_at_an_inline_require_reaches_the_module() {
    let graph = graph_of(&[
        (
            "lua/cart/init.lua",
            "local M = {}\nfunction M.price() end\nfunction M.total() end\nfunction M.tax() end\nreturn M\n",
        ),
        (
            "lua/other.lua",
            "local M = {}\nfunction M.price() end\nreturn M\n",
        ),
        (
            "app.lua",
            "local function show() require(\"cart\").price() end\nlocal function sum() (require(\"cart\")).total() end\nlocal function tax() require \"cart\".tax() end\n",
        ),
    ]);
    assert_dependents(
        &graph,
        &[
            (
                "lua/cart/init.lua::function::M.price",
                &["app.lua::function::show"],
            ),
            (
                "lua/cart/init.lua::function::M.total",
                &["app.lua::function::sum"],
            ),
            (
                "lua/cart/init.lua::function::M.tax",
                &["app.lua::function::tax"],
            ),
            ("lua/other.lua::function::M.price", &[]),
        ],
    );
}

#[test]
fn a_require_in_a_function_binds_the_name_there_only() {
    let graph = graph_of(&[
        ("a.lua", "local M = {}\nfunction M.run() end\nreturn M\n"),
        ("b.lua", "local M = {}\nfunction M.run() end\nreturn M\n"),
        (
            "app.lua",
            "local function one()\n  local m = require(\"a\")\n  m.run()\nend\nlocal function two()\n  local m = require(\"b\")\n  m.run()\nend\nlocal function three() m.run() end\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "a.lua::function::M.run"),
        ["app.lua::function::one"]
    );
    assert_eq!(
        dependents(&graph, "b.lua::function::M.run"),
        ["app.lua::function::two"]
    );
}

#[test]
fn a_plain_assignment_of_require_binds_the_name_file_wide() {
    let graph = graph_of(&[
        ("a.lua", "local M = {}\nfunction M.run() end\nreturn M\n"),
        (
            "app.lua",
            "local m\nlocal function init() m = require(\"a\") end\nlocal function run() m.run() end\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "a.lua::function::M.run"),
        ["app.lua::function::run"]
    );
}

#[test]
fn a_local_require_holds_from_its_declaration_to_the_end_of_its_block() {
    let graph = graph_of(&[
        ("a.lua", "local M = {}\nfunction M.run() end\nreturn M\n"),
        (
            "app.lua",
            "local function early() m.run() end\nlocal function branch(x)\n  if x then local m = require(\"a\") end\n  m.run()\nend\nlocal function before()\n  m.run()\n  local m = require(\"a\")\nend\nlocal function inside(x)\n  if x then\n    local m = require(\"a\")\n    m.run()\n  end\nend\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "a.lua::function::M.run"),
        ["app.lua::function::inside"]
    );
}

#[test]
fn a_require_binds_only_the_first_name_of_its_declaration() {
    let graph = graph_of(&[
        ("a.lua", "local M = {}\nfunction M.run() end\nreturn M\n"),
        (
            "app.lua",
            "local function make() end\nlocal function go()\n  local m, make = require(\"a\"), nil\n  m.run()\n  make()\nend\n",
        ),
    ]);
    assert!(dependents(&graph, "app.lua::function::make").is_empty());
}

#[test]
fn the_innermost_function_import_of_a_name_wins() {
    let graph = graph_of(&[
        ("a.ts", "export function run() {}\n"),
        ("b.ts", "export function run() {}\n"),
        (
            "app.ts",
            "export function outer() {\n  function inner() {\n    const m = require(\"./b\")\n    m.run()\n  }\n  const m = require(\"./a\")\n  m.run()\n}\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "b.ts::function::run"),
        ["app.ts::function::outer::inner"]
    );
}

#[test]
fn dependents_are_followed_breadth_first_with_their_depth() {
    let graph = graph_of(&[(
        "a.lua",
        "local function a() end\nlocal function b() a() end\nlocal function c() b() end\nlocal function d() c() end\n",
    )]);
    let ids = |depth| {
        graph
            .impact_bounded("a.lua::function::a", depth)
            .into_iter()
            .map(|(node, depth)| (node.name.clone(), depth))
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(1), [("b".to_owned(), 1)]);
    assert_eq!(ids(2), [("b".to_owned(), 1), ("c".to_owned(), 2)]);
    assert_eq!(ids(0).len(), 3);
}

#[test]
fn tests_are_found_by_name_path_and_content() {
    let graph = graph_of(&[
        ("src/a.py", "def test_a(): pass\ndef helper(): pass\n"),
        ("tests/b.py", "def check():\n    # @pytest\n    pass\n"),
        ("tests/c.py", "def check(): pass\n"),
        ("src/d.py", "# @pytest\ndef run(): pass\n"),
    ]);
    let flags: Vec<_> = graph
        .entities()
        .iter()
        .map(|node| (node.id.as_str(), node.is_test))
        .collect();
    assert_eq!(
        flags,
        [
            ("src/a.py::function::test_a", true),
            ("src/a.py::function::helper", false),
            ("src/d.py::function::run", false),
            ("tests/b.py::function::check", true),
            ("tests/c.py::function::check", false),
        ]
    );
}

#[test]
fn custom_test_directories_make_a_path_a_test_path() {
    let sources = BTreeMap::from([(
        "qa/a.py".to_owned(),
        "def check():\n    # @pytest\n    pass\n".to_owned(),
    )]);
    let graph = Graph::from_sources(&every_language(), &sources, &["QA".to_owned()]);
    assert!(graph.entities().iter().all(|node| node.is_test));
}

#[test]
fn a_file_over_the_size_limit_with_a_line_over_it_is_skipped() {
    let long_line = "x".repeat(PATHOLOGICAL_LIMIT + 1);
    let graph = graph_of(&[("long.py", &format!("def f(): pass\n# {long_line}\n"))]);
    assert!(graph.entities().is_empty());
    let many_lines = format!(
        "def h(): pass\n{}",
        "# x\n".repeat(PATHOLOGICAL_LIMIT / 4 + 1)
    );
    assert_eq!(graph_of(&[("many.py", &many_lines)]).entities().len(), 1);
}

#[test]
fn python_self_calls_reach_the_methods_of_the_class_only() {
    let graph = graph_of(&[(
        "c.py",
        "class C:\n    def a(self): pass\n    def b(self):\n        self.a()\n    def c(self):\n        a()\n",
    )]);
    assert_eq!(
        dependents(&graph, "c.py::class::C::a"),
        ["c.py::class::C::b"]
    );
}

#[test]
fn python_imports_name_a_symbol_or_a_module() {
    let graph = graph_of(&[
        ("pkg/__init__.py", ""),
        (
            "pkg/mod.py",
            "def f(): pass\nclass K:\n    def m(self): pass\n",
        ),
        ("pkg/sub.py", "def g(): pass\n"),
        (
            "use.py",
            "from pkg.mod import f, K\nimport pkg.sub\nimport pkg.mod as pm\nfrom pkg import sub as s\n\ndef a():\n    f()\ndef b():\n    pkg.sub.g()\ndef c():\n    pm.f()\ndef d():\n    s.g()\ndef e():\n    K.m()\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "pkg/mod.py::function::f"),
        ["use.py::function::a", "use.py::function::c"]
    );
    assert_eq!(
        dependents(&graph, "pkg/sub.py::function::g"),
        ["use.py::function::b", "use.py::function::d"]
    );
    assert_eq!(
        dependents(&graph, "pkg/mod.py::class::K::m"),
        ["use.py::function::e"]
    );
}

#[test]
fn python_the_last_binding_of_a_module_name_wins() {
    let graph = graph_of(&[
        ("x.py", "def f(): pass\n"),
        (
            "a.py",
            "def f(): pass\nfrom x import f\ndef g():\n    f()\n",
        ),
        (
            "b.py",
            "from x import f\ndef f(): pass\ndef g():\n    f()\n",
        ),
        (
            "use.py",
            "import a\nimport b\nfrom a import f as af\nfrom b import f as bf\n\ndef u():\n    a.f()\ndef v():\n    b.f()\ndef w():\n    af()\ndef y():\n    bf()\n",
        ),
    ]);
    assert_dependents(
        &graph,
        &[
            (
                "x.py::function::f",
                &[
                    "a.py::function::g",
                    "use.py::function::u",
                    "use.py::function::w",
                ],
            ),
            ("a.py::function::f", &[]),
            (
                "b.py::function::f",
                &[
                    "b.py::function::g",
                    "use.py::function::v",
                    "use.py::function::y",
                ],
            ),
        ],
    );
}

#[test]
fn python_imports_in_blocks_and_class_bodies_bind_where_they_stand() {
    let graph = graph_of(&[
        ("x.py", "def f(): pass\n"),
        (
            "c.py",
            "try:\n    from x import f\nexcept ImportError:\n    pass\ndef f(): pass\n",
        ),
        ("d.py", "class C:\n    from x import f\n"),
        (
            "use.py",
            "import c\nfrom d import f as df\n\ndef u():\n    c.f()\ndef v():\n    df()\n",
        ),
    ]);
    assert_dependents(
        &graph,
        &[
            ("x.py::function::f", &[]),
            ("c.py::function::f", &["use.py::function::u"]),
        ],
    );
}

#[test]
fn python_relative_imports_start_at_the_importing_package() {
    let graph = graph_of(&[
        ("pkg/a.py", "def f(): pass\n"),
        ("pkg/b.py", "from .a import f\ndef g():\n    f()\n"),
        ("other/a.py", "def f(): pass\n"),
    ]);
    assert_eq!(
        dependents(&graph, "pkg/a.py::function::f"),
        ["pkg/b.py::function::g"]
    );
    assert!(dependents(&graph, "other/a.py::function::f").is_empty());
}

#[test]
fn python_parameters_and_keyword_names_are_not_uses() {
    let graph = graph_of(&[(
        "a.py",
        "def f(): pass\ndef g(f): pass\ndef h():\n    g(f=1)\n",
    )]);
    assert!(dependents(&graph, "a.py::function::f").is_empty());
}

#[test]
fn go_type_aliases_are_reached_by_their_readers() {
    let graph = graph_of(&[(
        "a.go",
        "package a\n\ntype ID = int\n\ntype List[T any] = []T\n\nfunc F(id ID, ids List[ID]) {}\n",
    )]);
    assert_eq!(dependents(&graph, "a.go::type::ID"), ["a.go::function::F"]);
    assert_eq!(
        dependents(&graph, "a.go::type::List"),
        ["a.go::function::F"]
    );
}

#[test]
fn go_symbols_are_shared_by_the_files_of_a_package() {
    let graph = graph_of(&[
        (
            "cart/a.go",
            "package cart\n\nfunc Price() {}\n\ntype Cart struct{}\n\nfunc (c *Cart) Total() {}\n",
        ),
        (
            "cart/b.go",
            "package cart\n\nfunc Show(c *Cart) {\n\tPrice()\n\tc.Total()\n}\n",
        ),
        (
            "other/c.go",
            "package other\n\nfunc Show() {\n\tPrice()\n}\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "cart/a.go::function::Price"),
        ["cart/b.go::function::Show"]
    );
    assert_eq!(
        dependents(&graph, "cart/a.go::type::Cart::Total"),
        ["cart/b.go::function::Show"]
    );
}

#[test]
fn a_go_method_is_owned_by_its_type_in_another_file_of_the_package() {
    let graph = graph_of(&[
        ("p/a.go", "package p\n\ntype Cart[T any] struct{}\n"),
        ("p/b.go", "package p\n\nfunc (c **Cart[T]) Add() {}\n"),
    ]);
    let method = graph.entity("p/b.go::type::Cart::Add").expect("method");
    assert_eq!(
        graph.parent(method).map(|owner| owner.id.as_str()),
        Some("p/a.go::type::Cart")
    );
}

#[test]
fn go_imports_resolve_to_the_package_directory_through_go_mod() {
    let graph = graph_of(&[
        ("go.mod", "module example.com/shop\n\ngo 1.22\n"),
        (
            "cart/cart.go",
            "package cart\n\nfunc Price() {}\n\ntype Cart struct{}\n\nfunc (c *Cart) Total() {}\n",
        ),
        ("net/http/h.go", "package http\n\nfunc Get() {}\n"),
        (
            "app/app.go",
            "package app\n\nimport (\n\t\"net/http\"\n\tc \"example.com/shop/cart\"\n)\n\nfunc Run(x *c.Cart) {\n\tc.Price()\n\tx.Total()\n\thttp.Get()\n}\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "cart/cart.go::function::Price"),
        ["app/app.go::function::Run"]
    );
    assert_eq!(
        dependents(&graph, "cart/cart.go::type::Cart::Total"),
        ["app/app.go::function::Run"]
    );
    assert!(dependents(&graph, "net/http/h.go::function::Get").is_empty());
}

fn swift_package(files: &[(&str, &str)]) -> Graph {
    let manifest = (
        "Package.swift",
        "// swift-tools-version:5.9\nimport PackageDescription\n\nlet package = Package(name: \"Shop\")\n",
    );
    graph_of(&[&[manifest], files].concat())
}

#[test]
fn swift_symbols_are_shared_by_a_target_and_imported_by_its_name() {
    let graph = swift_package(&[
        (
            "Sources/Shop/Cart.swift",
            "public struct Cart {\n    public init(id: Int) {}\n    public func add(item: Int, count: Int = 1) {}\n    public func total() -> Int { 0 }\n    public static func make() -> Cart { Cart(id: 0) }\n}\n\nfunc price() -> Int { 1 }\n",
        ),
        (
            "Sources/Shop/Checkout.swift",
            "func checkout(cart: Cart) {\n    cart.add(item: 1, count: 2)\n    _ = price()\n}\n",
        ),
        (
            "Sources/App/main.swift",
            "import Shop\n\nfunc run() {\n    let cart = Cart(id: 1)\n    cart.add(item: 2)\n    _ = cart.total()\n    _ = Cart.make().total()\n}\n",
        ),
        (
            "Sources/Other/other.swift",
            "func other() { _ = price() }\n",
        ),
    ]);
    let cart = "Sources/Shop/Cart.swift";
    assert_eq!(
        dependents(&graph, &format!("{cart}::function::price()")),
        ["Sources/Shop/Checkout.swift::function::checkout(cart:)"]
    );
    let add = format!("{cart}::struct::Cart::add(item:count:)");
    assert!(calls(&graph, &add, "checkout(cart:)"));
    assert!(
        calls(&graph, &add, "run()"),
        "a defaulted argument left out"
    );
    assert!(calls(
        &graph,
        &format!("{cart}::struct::Cart::init(id:)"),
        "run()"
    ));
    assert!(calls(
        &graph,
        &format!("{cart}::struct::Cart::total()"),
        "run()"
    ));
    assert!(calls(
        &graph,
        &format!("{cart}::struct::Cart::make().static"),
        "run()"
    ));
    assert!(calls(
        &graph,
        &format!("{cart}::struct::Cart"),
        "checkout(cart:)"
    ));
}

#[test]
fn a_swift_path_through_a_target_name_reaches_that_target() {
    let graph = swift_package(&[
        (
            "Sources/Shop/Cart.swift",
            "public struct Cart {\n    public init(id: Int) {}\n    public func total() -> Int { 0 }\n}\n\npublic func price() -> Int { 1 }\n",
        ),
        (
            "Sources/Other/Other.swift",
            "public func price() -> Int { 2 }\n",
        ),
        (
            "Sources/App/main.swift",
            "import Shop\nimport Other\n\nstruct Cart {\n    func total() -> Int { 3 }\n}\n\nfunc run() {\n    _ = Shop.price()\n    let cart = Shop.Cart(id: 1)\n    _ = cart.total()\n}\n\nfunc sum(of cart: Shop.Cart) -> Int {\n    cart.total()\n}\n",
        ),
    ]);
    let cart = "Sources/Shop/Cart.swift";
    assert_eq!(
        dependents(&graph, &format!("{cart}::function::price()")),
        ["Sources/App/main.swift::function::run()"]
    );
    assert!(dependents(&graph, "Sources/Other/Other.swift::function::price()").is_empty());
    assert!(calls(
        &graph,
        &format!("{cart}::struct::Cart::init(id:)"),
        "run()"
    ));
    let total = format!("{cart}::struct::Cart::total()");
    assert!(calls(&graph, &total, "run()"));
    assert!(calls(&graph, &total, "sum(of:)"));
    assert!(
        dependents(&graph, "Sources/App/main.swift::struct::Cart::total()").is_empty(),
        "the local Cart is not the one the path names"
    );
}

#[test]
fn a_swift_call_of_a_selector_no_entity_has_reaches_its_overloads() {
    let graph = graph_of(&[(
        "a.swift",
        "struct Cart {\n    func add(item: Int, count: Int = 1) {}\n    func add(items: [Int]) {}\n    func remove(item: Int) {}\n}\n\nfunc fill(cart: Cart) {\n    cart.add(item: 1)\n    cart.add(items: [])\n}\n\nfunc sort(cart: Cart) {\n    cart.remove { $0 }\n}\n",
    )]);
    assert!(calls(
        &graph,
        "a.swift::struct::Cart::add(item:count:)",
        "fill(cart:)"
    ));
    assert!(calls(
        &graph,
        "a.swift::struct::Cart::add(items:)",
        "fill(cart:)"
    ));
    assert!(calls(
        &graph,
        "a.swift::struct::Cart::remove(item:)",
        "sort(cart:)"
    ));
}

#[test]
fn swift_members_are_reached_without_self_and_from_extensions() {
    let graph = graph_of(&[
        (
            "Cart.swift",
            "struct Cart {\n    var items: [Int] = []\n    func total() -> Int {\n        let items = 0\n        return items\n    }\n    func count() -> Int { items.count }\n}\n",
        ),
        (
            "Cart+Show.swift",
            "extension Cart {\n    func show() -> Int { total() + self.count() }\n}\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "Cart.swift::struct::Cart::items"),
        ["Cart.swift::struct::Cart::count()"]
    );
    assert!(calls(&graph, "Cart.swift::struct::Cart::total()", "show()"));
    assert!(calls(&graph, "Cart.swift::struct::Cart::count()", "show()"));
}

#[test]
fn a_swift_call_on_a_protocol_reaches_its_conformers() {
    let graph = graph_of(&[(
        "a.swift",
        "protocol Priced {\n    func price() -> Int\n}\n\nclass Base {\n    func name() -> String { \"\" }\n}\n\nfinal class Item: Base, Priced {\n    func price() -> Int { 1 }\n}\n\nfunc sum(of item: Priced) -> Int { item.price() }\n\nfunc label(of item: Item) -> String { item.name() }\n",
    )]);
    assert!(calls(
        &graph,
        "a.swift::protocol::Priced::price()",
        "sum(of:)"
    ));
    assert_eq!(
        dispatchers(&graph, "a.swift::class::Item::price()"),
        ["a.swift::protocol::Priced::price()"]
    );
    assert!(calls(&graph, "a.swift::class::Base::name()", "label(of:)"));
}

#[test]
fn csharp_names_are_found_in_the_namespaces_around_and_those_a_file_opens() {
    let graph = graph_of(&[
        (
            "src/Cart.cs",
            "namespace Shop.Billing;\n\npublic class Cart\n{\n    public Cart(int id) { }\n    public void Add(int item, int count = 1) { }\n    public static Cart Make() => new Cart(1);\n}\n",
        ),
        (
            "src/Money.cs",
            "namespace Shop\n{\n    public static class Money\n    {\n        public static int Zero = 0;\n        public static int Round(int amount) => amount;\n    }\n}\n",
        ),
        (
            "other/Cart.cs",
            "namespace Other;\n\npublic class Cart\n{\n    public void Add(int item) { }\n}\n",
        ),
        (
            "src/Same.cs",
            "namespace Shop.Billing { class Same { void Run(Cart cart) { cart.Add(1); Money.Round(2); } } }\n",
        ),
        (
            "app/Opens.cs",
            "using System;\nusing Shop.Billing;\nusing static Shop.Money;\n\nclass Opens\n{\n    void Run()\n    {\n        var cart = new Cart(1);\n        cart.Add(2);\n        Round(3);\n    }\n}\n",
        ),
        (
            "app/Spells.cs",
            "class Spells\n{\n    void Run(global::Shop.Billing.Cart cart)\n    {\n        cart.Add(1);\n        Shop.Billing.Cart.Make().Add(Shop.Money.Zero);\n    }\n}\n",
        ),
        (
            "app/Renames.cs",
            "using Basket = Shop.Billing.Cart;\nusing Bills = Shop.Billing;\n\nclass Renames\n{\n    void Run(Basket basket) => basket.Add(1);\n    void Walk(Bills.Cart basket) => basket.Add(1);\n}\n",
        ),
        (
            "app/Neither.cs",
            "class Neither\n{\n    void Run(Cart cart) => cart.Add(1);\n}\n",
        ),
    ]);
    let cart = "src/Cart.cs::namespace::Shop.Billing::Cart";
    assert_eq!(
        dependents(&graph, &format!("{cart}::Add(int,int)")),
        [
            "app/Opens.cs::class::Opens::Run()",
            "app/Renames.cs::class::Renames::Run(Basket)",
            "app/Renames.cs::class::Renames::Walk(Bills.Cart)",
            "app/Spells.cs::class::Spells::Run(global::Shop.Billing.Cart)",
            "src/Same.cs::namespace::Shop.Billing::Same::Run(Cart)",
        ]
    );
    assert_eq!(
        dependents(&graph, cart),
        [
            "app/Opens.cs::class::Opens::Run()",
            "app/Renames.cs::class::Renames::Run(Basket)",
            "app/Renames.cs::class::Renames::Walk(Bills.Cart)",
            "app/Spells.cs::class::Spells::Run(global::Shop.Billing.Cart)",
            "src/Same.cs::namespace::Shop.Billing::Same::Run(Cart)",
        ]
    );
    assert_eq!(
        dependents(&graph, &format!("{cart}::Cart(int)")),
        [
            "app/Opens.cs::class::Opens::Run()",
            &format!("{cart}::Make()"),
        ]
    );
    assert_eq!(
        dependents(&graph, "src/Money.cs::namespace::Shop::Money::Round(int)"),
        [
            "app/Opens.cs::class::Opens::Run()",
            "src/Same.cs::namespace::Shop.Billing::Same::Run(Cart)",
        ]
    );
    assert_eq!(
        dependents(&graph, "src/Money.cs::namespace::Shop::Money::Zero"),
        ["app/Spells.cs::class::Spells::Run(global::Shop.Billing.Cart)"]
    );
    assert!(dependents(&graph, "src/Money.cs::namespace::Shop").is_empty());
    assert!(dependents(&graph, "other/Cart.cs::namespace::Other::Cart").is_empty());
}

#[test]
fn a_csharp_global_using_opens_a_namespace_for_every_file() {
    let graph = graph_of(&[
        (
            "Usings.cs",
            "global using Shop;\nglobal using Cash = Shop.Money;\n",
        ),
        (
            "Shop.cs",
            "namespace Shop;\n\nclass Cart { public void Clear() { } }\nclass Money { public static void Round() { } }\n",
        ),
        (
            "App.cs",
            "class App\n{\n    void Run(Cart cart) { cart.Clear(); Cash.Round(); }\n}\n",
        ),
    ]);
    for id in ["Cart::Clear()", "Money::Round()"] {
        assert!(
            calls(
                &graph,
                &format!("Shop.cs::namespace::Shop::{id}"),
                "Run(Cart)"
            ),
            "{id}"
        );
    }
}

#[test]
fn the_parts_of_a_partial_csharp_class_share_members_and_supertypes() {
    let graph = graph_of(&[
        (
            "Cart.cs",
            "namespace Shop;\n\ninterface IPriced { int Price(); }\n\npartial class Cart : IPriced\n{\n    private int count, tax;\n    public int Total() => Price() + this.tax;\n}\n",
        ),
        (
            "Cart.Price.cs",
            "namespace Shop;\n\npartial class Cart\n{\n    public int Price() => count;\n}\n",
        ),
        (
            "App.cs",
            "using Shop;\n\nclass App\n{\n    int Run(Cart cart) => cart.Total() + cart.Price();\n    int Sum(IPriced priced) => priced.Price();\n}\n",
        ),
    ]);
    let price = "Cart.Price.cs::namespace::Shop::Cart::Price()";
    assert_eq!(
        dependents(&graph, price),
        [
            "App.cs::class::App::Run(Cart)",
            "Cart.cs::namespace::Shop::Cart::Total()"
        ]
    );
    assert_eq!(
        dispatchers(&graph, price),
        ["Cart.cs::namespace::Shop::IPriced::Price()"]
    );
    assert_eq!(
        dependents(&graph, "Cart.cs::namespace::Shop::Cart::count,tax"),
        [price, "Cart.cs::namespace::Shop::Cart::Total()"]
    );
    assert!(calls(&graph, "Cart.cs::namespace::Shop::Cart", "Run(Cart)"));
}

#[test]
fn csharp_members_are_inherited_implemented_and_constructed() {
    let graph = graph_of(&[(
        "a.cs",
        "interface IHandler<T> { void Handle(T item); }\nabstract class Base\n{\n    protected Base(int id) { }\n    public virtual void Run() { }\n    protected void Log() { }\n}\nclass Order : Base, IHandler<int>\n{\n    public Order() : base(1) { }\n    public Order(int id) : this() { }\n    public override void Run() { base.Run(); Log(); }\n    void IHandler<int>.Handle(int item) { }\n}\nclass Small(int id) : Base(id);\nclass App\n{\n    void Go(Order order, IHandler<int> handler) { order.Log(); handler.Handle(1); }\n    Order order = new(1);\n}\n",
    )]);
    assert_eq!(
        dependents(&graph, "a.cs::class::Base::Base(int)"),
        ["a.cs::class::Order::Order()", "a.cs::class::Small"]
    );
    assert_eq!(
        dependents(&graph, "a.cs::class::Order::Order(int)"),
        ["a.cs::class::App::order"]
    );
    assert_eq!(
        dependents(&graph, "a.cs::class::Base::Log()"),
        [
            "a.cs::class::Order::Run()",
            "a.cs::class::App::Go(Order,IHandler<int>)"
        ]
    );
    assert_eq!(
        dependents(&graph, "a.cs::class::Base::Run()"),
        ["a.cs::class::Order::Run()"]
    );
    assert_eq!(
        dispatchers(&graph, "a.cs::class::Order::Run()"),
        ["a.cs::class::Base::Run()"]
    );
    assert_eq!(
        dispatchers(&graph, "a.cs::class::Order::IHandler<int>.Handle(int)"),
        ["a.cs::interface::IHandler::Handle(T)"]
    );
}

#[test]
fn csharp_locals_take_the_type_they_are_declared_built_or_matched_with() {
    let graph = graph_of(&[(
        "a.cs",
        r#"
class Item
{
    public int Price { get; set; }
    public void Save() { }
}
class Repo
{
    public Task<Item> Find(string id) => null;
    public List<Item> All() => null;
}
class App(Repo repo)
{
    Item[] items;
    async Task Awaits() { var item = await repo.Find("a").ConfigureAwait(false); item.Save(); }
    void Loops() { foreach (var item in repo.All()) item.Save(); }
    void Indexes() { items[0].Save(); }
    void Matches(object value) { if (value is Item item) item?.Save(); }
    void Casts(object value) { ((Item)value).Save(); (value as Item)!.Save(); }
    void Writes() { var item = new Item { Price = 1 }; }
    void Copies(Item item) { var copy = item with { Price = 2 }; }
    bool Tests(object value) => value is Item { Price: 1 };
    void Waits() { repo.Find("a").Result.Save(); }
    void Shadows(int Price) { int Save = Price; }
}
"#,
    )]);
    let users = |id| -> Vec<String> {
        dependents(&graph, id)
            .iter()
            .filter_map(|user| user.strip_prefix("a.cs::class::App::"))
            .map(str::to_owned)
            .collect()
    };
    assert_eq!(
        users("a.cs::class::Item::Save()"),
        [
            "Awaits()",
            "Loops()",
            "Indexes()",
            "Matches(object)",
            "Casts(object)",
            "Waits()"
        ]
    );
    assert_eq!(
        users("a.cs::class::Item::Price"),
        ["Writes()", "Copies(Item)", "Tests(object)"]
    );
}

#[test]
fn csharp_extensions_are_members_of_the_type_they_extend() {
    let graph = graph_of(&[
        (
            "Extensions.cs",
            "namespace Shop;\n\nstatic class Carts\n{\n    public static void Show(this Cart cart) { }\n    public static void AddShop(this IServiceCollection services) { }\n    extension(Cart cart)\n    {\n        public void Hide() { }\n    }\n}\nclass Cart { }\n",
        ),
        (
            "App.cs",
            "using Shop;\n\nclass App\n{\n    void Run(Cart cart, IServiceCollection services) { cart.Show(); cart.Hide(); services.AddShop(); }\n    void Call(Cart cart) => Carts.Show(cart);\n}\n",
        ),
    ]);
    let carts = "Extensions.cs::namespace::Shop::Carts";
    assert_eq!(
        dependents(&graph, &format!("{carts}::Show(Cart)")),
        [
            "App.cs::class::App::Run(Cart,IServiceCollection)",
            "App.cs::class::App::Call(Cart)"
        ]
    );
    for id in ["AddShop(IServiceCollection)", "extension(Cart)::Hide()"] {
        assert_eq!(
            dependents(&graph, &format!("{carts}::{id}")),
            ["App.cs::class::App::Run(Cart,IServiceCollection)"],
            "{id}"
        );
    }
}

#[test]
fn a_csharp_project_opens_namespaces_for_the_files_below_it() {
    let run = "class App\n{\n    void Run(Cart cart) { cart.Clear(); Cash.Round(); }\n}\n";
    let graph = graph_of(&[
        (
            "src/Directory.Build.props",
            "<Project><ItemGroup><Using Include=\"Shop\" /></ItemGroup></Project>",
        ),
        (
            "src/App/App.csproj",
            "<Project>\n  <Using Remove=\"System\" />\n  <Using Include=\"Shop.Money\" Alias=\"Cash\" />\n</Project>",
        ),
        (
            "src/Shop/Shop.cs",
            "namespace Shop;\n\nclass Cart { public void Clear() { } }\nclass Money { public static void Round() { } }\n",
        ),
        ("src/App/App.cs", run),
        ("tools/App.cs", run),
    ]);
    for id in ["Cart::Clear()", "Money::Round()"] {
        assert_eq!(
            dependents(&graph, &format!("src/Shop/Shop.cs::namespace::Shop::{id}")),
            ["src/App/App.cs::class::App::Run(Cart)"],
            "{id}"
        );
    }
}

#[test]
fn a_csharp_call_reaches_the_overloads_that_take_its_arguments() {
    let graph = graph_of(&[(
        "a.cs",
        "class Log\n{\n    public Log() { }\n    public Log(int level) { }\n    public void Write(string text) { }\n    public void Write(string text, params object[] values) { }\n    public void Write<T>(Dictionary<string, T> all, int level, T last) { }\n    public int this[int line] => 0;\n}\nclass App\n{\n    void One(Log log) => log.Write(\"\");\n    void Three(Log log) => log.Write<int>(null, 1, 2);\n    void Five(Log log) => log.Write(\"\", 1, 2, 3, 4);\n    void Group(Log log) => Each(log.Write);\n    int Line(Log log) => log[1];\n    Log Make() => new(1);\n    Log Fresh() { return new Log { }; }\n}\n",
    )]);
    for (member, callers) in [
        (
            "Write(string)",
            &["One(Log)", "Five(Log)", "Group(Log)"][..],
        ),
        ("Write(string,object[])", &["Five(Log)", "Group(Log)"]),
        (
            "Write<T>(Dictionary<string,T>,int,T)",
            &["Three(Log)", "Five(Log)", "Group(Log)"],
        ),
        ("this[int]", &["Line(Log)"]),
        ("Log(int)", &["Make()"]),
        ("Log()", &["Fresh()"]),
    ] {
        let callers: Vec<_> = callers
            .iter()
            .map(|caller| format!("a.cs::class::App::{caller}"))
            .collect();
        assert_eq!(
            dependents(&graph, &format!("a.cs::class::Log::{member}")),
            callers,
            "{member}"
        );
    }
}

#[test]
fn a_csharp_member_shadows_a_type_of_its_name_only_as_a_value() {
    let graph = graph_of(&[(
        "a.cs",
        "namespace Shop;\n\nclass Order { public void Send() { } public static void All() { } }\nclass Draft { public void Edit() { } }\nenum Size { Small }\n[Kind(Size.Small)]\nclass App\n{\n    Draft Order { get; }\n    void Edits() => Order.Edit();\n    void Sends(Order order) => order.Send();\n    void Registers(Action callback) => Registers(Edits);\n    class Line { }\n    Line Makes() => new Line();\n    Draft Grade { get; }\n    List<Grade> Grades() => null;\n    void Flips(Turn turn) => turn.Flip();\n}\nclass KindAttribute { }\nenum Grade { Best }\nenum Turn { Left }\nstatic class Turns { public static void Flip(this Turn turn) { } }\n",
    )]);
    let shop = "a.cs::namespace::Shop";
    assert!(calls(&graph, &format!("{shop}::Draft::Edit()"), "Edits()"));
    assert!(calls(
        &graph,
        &format!("{shop}::Order::Send()"),
        "Sends(Order)"
    ));
    assert!(calls(
        &graph,
        &format!("{shop}::App::Edits()"),
        "Registers(Action)"
    ));
    assert!(calls(&graph, &format!("{shop}::App::Line"), "Makes()"));
    assert!(calls(&graph, &format!("{shop}::Size"), "App"));
    assert!(calls(&graph, &format!("{shop}::KindAttribute"), "App"));
    assert_eq!(
        dependents(&graph, &format!("{shop}::Order")),
        [format!("{shop}::App::Sends(Order)")]
    );
    assert!(calls(&graph, &format!("{shop}::Grade"), "Grades()"));
    assert!(!calls(&graph, &format!("{shop}::App::Grade"), "Grades()"));
    assert!(calls(
        &graph,
        &format!("{shop}::Turns::Flip(Turn)"),
        "Flips(Turn)"
    ));
}

#[test]
fn go_locals_take_the_type_they_are_declared_or_built_with() {
    let graph = graph_of(&[(
        "a.go",
        "package p\n\ntype A struct{}\n\nfunc (a A) M() {}\n\ntype B struct{}\n\nfunc (b B) M() {}\n\nfunc f() {\n\tvar x A\n\tx.M()\n}\n\nfunc g() {\n\ty := &B{}\n\ty.M()\n}\n\nfunc h(z int) {\n\tz.M()\n}\n",
    )]);
    assert_eq!(
        dependents(&graph, "a.go::type::A::M"),
        ["a.go::function::f"]
    );
    assert_eq!(
        dependents(&graph, "a.go::type::B::M"),
        ["a.go::function::g"]
    );
}

#[test]
fn go_names_bound_in_a_function_are_not_uses() {
    let graph = graph_of(&[(
        "a.go",
        "package p\n\nfunc price() {}\n\nfunc a(price int) { price() }\n\nfunc b() {\n\tprice := 1\n\tprice()\n}\n\nfunc c() { price() }\n",
    )]);
    assert_eq!(
        dependents(&graph, "a.go::function::price"),
        ["a.go::function::c"]
    );
}

#[test]
fn a_go_receiver_type_is_a_use_of_the_type() {
    let graph = graph_of(&[(
        "a.go",
        "package p\n\ntype Cart struct{}\n\nfunc (c *Cart) Add() {}\n",
    )]);
    assert_eq!(
        dependents(&graph, "a.go::type::Cart"),
        ["a.go::type::Cart::Add"]
    );
}

#[test]
fn python_locals_take_the_type_they_are_annotated_or_built_with() {
    let graph = graph_of(&[
        (
            "cart.py",
            "class Cart:\n    def total(self): pass\n    def add(self): pass\n",
        ),
        (
            "use.py",
            "from cart import Cart\nimport cart as c\n\ndef a(x: Cart):\n    x.total()\ndef b(x: Optional[Cart] = None):\n    x.total()\ndef d(x: \"Cart\"):\n    x.total()\ndef e():\n    x = Cart()\n    x.add()\ndef f(x: c.Cart):\n    x.add()\ndef g(x: Cart | None):\n    x.total()\ndef h(x: int):\n    x.total()\ndef i(x):\n    x.add()\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "cart.py::class::Cart::total"),
        [
            "use.py::function::a",
            "use.py::function::b",
            "use.py::function::d",
            "use.py::function::g"
        ]
    );
    assert_eq!(
        dependents(&graph, "cart.py::class::Cart::add"),
        ["use.py::function::e", "use.py::function::f"]
    );
}

#[test]
fn python_locals_take_the_type_a_function_returns_and_the_local_they_copy() {
    let graph = graph_of(&[
        (
            "cart.py",
            "class Cart:\n    def add(self): pass\nclass Other:\n    def add(self): pass\n",
        ),
        (
            "use.py",
            "from cart import Cart, Other\n\ndef make():\n    return Cart()\ndef build():\n    cart = Cart()\n    return cart\ndef mixed(flag):\n    if flag:\n        return Cart()\n    return None\ndef split(flag):\n    if flag:\n        return Cart()\n    return Other()\ndef nested():\n    def inner():\n        return Cart()\n    return 1\ndef a():\n    x = make()\n    x.add()\ndef b():\n    x = build()\n    x.add()\ndef c():\n    x = mixed(1)\n    x.add()\ndef d():\n    x = split(1)\n    x.add()\ndef e():\n    x = Cart()\n    y = x\n    y.add()\ndef f():\n    x = nested()\n    x.add()\ndef g(x):\n    y = x\n    y.add()\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "cart.py::class::Cart::add"),
        [
            "use.py::function::a",
            "use.py::function::b",
            "use.py::function::e"
        ]
    );
}

#[test]
fn a_function_returns_what_its_own_file_names() {
    let graph = graph_of(&[
        ("cart.py", "class Cart:\n    def add(self): pass\n"),
        (
            "make.py",
            "from cart import Cart\n\ndef make():\n    return Cart()\n",
        ),
        (
            "use.py",
            "from make import make\n\ndef a():\n    other.thing()\n    x = make()\n    x.add()\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "cart.py::class::Cart::add"),
        ["use.py::function::a"]
    );
}

#[test]
fn a_python_call_on_a_value_that_is_no_name_is_typed_by_it() {
    let graph = graph_of(&[(
        "a.py",
        "class Cart:\n    def add(self): pass\n    def me(self):\n        return self\ndef make():\n    return Cart()\nasync def later():\n    return Cart()\ndef a():\n    make().add()\ndef b():\n    (Cart()).add()\ndef c(x: Cart):\n    x.me().add()\nasync def d():\n    (await later()).add()\nasync def e():\n    later().add()\n",
    )]);
    assert_eq!(
        dependents(&graph, "a.py::class::Cart::add"),
        [
            "a.py::function::a",
            "a.py::function::b",
            "a.py::function::c",
            "a.py::function::d"
        ]
    );
}

#[test]
fn a_python_function_returns_the_type_it_is_annotated_with() {
    let graph = graph_of(&[
        ("cart.py", "class Cart:\n    def add(self): pass\n"),
        (
            "use.py",
            "from typing import Optional\nfrom cart import Cart\n\ndef make() -> Cart:\n    return fetch()\ndef quoted() -> 'Cart':\n    return fetch()\ndef maybe() -> Optional[Cart]:\n    return fetch()\nasync def later() -> Cart:\n    return fetch()\ndef count() -> int:\n    return 1\nclass Shop:\n    def cart(self) -> Cart:\n        return fetch()\ndef a():\n    make().add()\ndef b():\n    x = quoted()\n    x.add()\ndef c():\n    maybe().add()\nasync def d():\n    x = await later()\n    x.add()\ndef e():\n    later().add()\ndef f():\n    count().add()\ndef g(shop: Shop):\n    shop.cart().add()\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "cart.py::class::Cart::add"),
        [
            "use.py::function::a",
            "use.py::function::b",
            "use.py::function::c",
            "use.py::function::d",
            "use.py::function::g"
        ]
    );
}

#[test]
fn javascript_locals_take_the_type_a_function_returns() {
    let graph = graph_of(&[
        ("a.js", "export class Cart { add() {} }\n"),
        (
            "b.js",
            "import { Cart } from './a'\nfunction make() { return new Cart() }\nfunction build() { const cart = new Cart(); return cart }\nfunction a() { const x = make(); x.add() }\nfunction b() { const x = build(); x.add() }\nfunction c() { const x = make(); const y = x; y.add() }\nfunction unknown(z) { return z }\nfunction d() { const x = unknown(1); x.add() }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "a.js::class::Cart::add"),
        [
            "b.js::function::a",
            "b.js::function::b",
            "b.js::function::c"
        ]
    );
}

#[test]
fn lua_locals_take_the_type_a_function_returns() {
    let graph = graph_of(&[(
        "cart.lua",
        "local Cart = {}\nfunction Cart.new()\n  local self = setmetatable({}, Cart)\n  return self\nend\nfunction Cart:add() end\nlocal function make() return Cart.new() end\nlocal function a()\n  local x = Cart.new()\n  x:add()\nend\nlocal function b()\n  local x = make()\n  local y = x\n  y:add()\nend\nlocal function c(z)\n  local y = z\n  y:add()\nend\n",
    )]);
    assert_eq!(
        dependents(&graph, "cart.lua::function::Cart:add"),
        ["cart.lua::function::a", "cart.lua::function::b"]
    );
}

#[test]
fn a_lua_local_called_self_is_not_the_owner() {
    let graph = graph_of(&[(
        "m.lua",
        "local Product = {}\nfunction Product:sell() end\nlocal Factory = {}\nfunction Factory:sell() end\nfunction Factory.make()\n  local self = setmetatable({}, Product)\n  return self\nend\nlocal function a()\n  local x = Factory.make()\n  x:sell()\nend\n",
    )]);
    assert_eq!(
        dependents(&graph, "m.lua::function::Product:sell"),
        ["m.lua::function::a"]
    );
    assert!(dependents(&graph, "m.lua::function::Factory:sell").is_empty());
}

#[test]
fn a_lua_metatable_of_self_makes_an_instance_of_the_owner() {
    let graph = graph_of(&[(
        "m.lua",
        "local Account = {}\nfunction Account:new()\n  local o = setmetatable({}, self)\n  return o\nend\nfunction Account:deposit() end\nlocal function f()\n  local a = Account:new()\n  a:deposit()\nend\n",
    )]);
    assert_eq!(
        dependents(&graph, "m.lua::function::Account:deposit"),
        ["m.lua::function::f"]
    );
}

#[test]
fn the_returns_of_an_anonymous_function_are_not_the_enclosing_functions() {
    let graph = graph_of(&[
        ("a.js", "export class Cart { add() {} }\n"),
        (
            "b.js",
            "import { Cart } from './a'\nfunction init() { register(function () { return new Cart() }) }\nfunction u() { const x = init(); x.add() }\n",
        ),
        (
            "c.lua",
            "local Cart = {}\nfunction Cart:add() end\nlocal function init()\n  register(function() return setmetatable({}, Cart) end)\nend\nlocal function u()\n  local x = init()\n  x:add()\nend\n",
        ),
    ]);
    assert!(dependents(&graph, "a.js::class::Cart::add").is_empty());
    assert!(dependents(&graph, "c.lua::function::Cart:add").is_empty());
}

#[test]
fn an_async_function_returns_a_promise_its_await_unwraps() {
    let graph = graph_of(&[
        ("a.js", "export class Cart { add() {} }\n"),
        (
            "b.js",
            "import { Cart } from './a'\nasync function make() { return new Cart() }\nfunction u() { const x = make(); x.add() }\nasync function w() { const x = await make(); x.add() }\n",
        ),
        (
            "c.ts",
            "import { Cart } from './a'\nconst build = async () => new Cart()\nfunction load(): Promise<Cart> { return build() }\nasync function again() { return build() }\nfunction ut() { build().add(); load().add(); again().add() }\nasync function wt() { (await build()).add(); const x = await load(); x.add(); (await again()).add() }\n",
        ),
        (
            "d.py",
            "class Cart:\n    def add(self): pass\nasync def make():\n    return Cart()\ndef u():\n    x = make()\n    x.add()\nasync def w():\n    x = await make()\n    x.add()\nasync def again():\n    return make()\nasync def once():\n    x = await again()\n    x.add()\nasync def twice():\n    x = await (await again())\n    x.add()\n",
        ),
    ]);
    let mut javascript = dependents(&graph, "a.js::class::Cart::add");
    javascript.sort();
    assert_eq!(javascript, ["b.js::function::w", "c.ts::function::wt"]);
    let mut python = dependents(&graph, "d.py::class::Cart::add");
    python.sort();
    assert_eq!(python, ["d.py::function::twice", "d.py::function::w"]);
}

#[test]
fn a_rust_async_function_returns_a_future_its_await_unwraps() {
    let graph = graph_of(&[(
        "a.rs",
        "struct Cart;\nimpl Cart { fn add(&self) {} }\nasync fn make() -> Cart { Cart }\nfn u() { let x = make(); x.add(); }\nasync fn w() { let x = make().await; x.add(); }\n",
    )]);
    assert_eq!(
        dependents(&graph, "a.rs::impl::Cart::add"),
        ["a.rs::function::w"]
    );
}

#[test]
fn python_methods_returning_self_and_arrow_expressions_are_inferred() {
    let graph = graph_of(&[
        (
            "c.py",
            "class C:\n    def me(self):\n        return self\n    def go(self): pass\ndef f(c: C):\n    x = c.me()\n    x.go()\n",
        ),
        ("a.js", "export class Cart { add() {} }\n"),
        (
            "b.js",
            "import { Cart } from './a'\nconst make = () => new Cart()\nfunction u() { const x = make(); x.add() }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "c.py::class::C::go"),
        ["c.py::function::f"]
    );
    assert_eq!(
        dependents(&graph, "a.js::class::Cart::add"),
        ["b.js::function::u"]
    );
}

#[test]
fn inferred_returns_follow_calls_of_any_depth_and_stop_at_cycles() {
    let graph = graph_of(&[(
        "c.py",
        "class Cart:\n    def add(self): pass\ndef h():\n    return Cart()\ndef g():\n    return h()\ndef f():\n    return g()\ndef loop_a():\n    return loop_b()\ndef loop_b():\n    return loop_a()\ndef u():\n    x = f()\n    x.add()\ndef v():\n    x = loop_a()\n    x.add()\n",
    )]);
    assert_eq!(
        dependents(&graph, "c.py::class::Cart::add"),
        ["c.py::function::u"]
    );
}

#[test]
fn python_classes_called_through_an_alias_or_a_module_type_their_locals() {
    let graph = graph_of(&[
        ("cart.py", "class Cart:\n    def add(self): pass\n"),
        (
            "use.py",
            "from cart import Cart as C\nimport cart\n\ndef a():\n    x = C()\n    x.add()\ndef b():\n    x = cart.Cart()\n    x.add()\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "cart.py::class::Cart::add"),
        ["use.py::function::a", "use.py::function::b"]
    );
}

#[test]
fn a_cycle_of_returns_gives_no_type_whichever_function_is_resolved_first() {
    for (first, second) in [("a", "b"), ("b", "a")] {
        let source = format!(
            "class Cart:\n    def add(self): pass\ndef a(flag):\n    if flag:\n        return Cart()\n    return b(flag)\ndef b(flag):\n    return a(flag)\ndef {first}_user():\n    x = {first}(1)\n    x.add()\ndef {second}_user():\n    x = {second}(1)\n    x.add()\n"
        );
        let graph = graph_of(&[("c.py", source.as_str())]);
        assert!(
            dependents(&graph, "c.py::class::Cart::add").is_empty(),
            "{first} first"
        );
    }
}

#[test]
fn a_lua_local_called_self_types_the_member_uses_of_self() {
    let graph = graph_of(&[(
        "m.lua",
        "local Other = {}\nfunction Other:go() end\nlocal M = {}\nfunction M:go() end\nfunction M.f()\n  local self = setmetatable({}, Other)\n  self:go()\nend\nfunction M:g()\n  self:go()\nend\n",
    )]);
    assert_eq!(
        dependents(&graph, "m.lua::function::Other:go"),
        ["m.lua::function::M.f"]
    );
    assert_eq!(
        dependents(&graph, "m.lua::function::M:go"),
        ["m.lua::function::M:g"]
    );
}

#[test]
fn a_closure_in_a_lua_method_reads_self_as_the_owner() {
    let graph = graph_of(&[(
        "m.lua",
        "local M = {}\nfunction M:go() end\nfunction M:g()\n  run(function() self:go() end)\nend\n",
    )]);
    assert_eq!(
        dependents(&graph, "m.lua::function::M:go"),
        ["m.lua::function::M:g"]
    );
}

#[test]
fn rust_paths_and_imports_resolve_through_the_module_files() {
    let graph = graph_of(&[
        ("src/lib.rs", "pub mod cart;\npub mod checkout;\n"),
        (
            "src/cart.rs",
            "pub fn price() {}\npub struct Cart;\nimpl Cart {\n    pub fn new() -> Self { Cart }\n    pub fn total(&self) {}\n}\n",
        ),
        (
            "src/checkout.rs",
            "use crate::cart::{self, price as p, Cart};\n\nfn a() { p() }\nfn b() { cart::price() }\nfn c() { Cart::new() }\nfn d(x: &Cart) { x.total() }\nfn e() {\n    let x = Cart::new();\n    x.total()\n}\nfn f(x: i32) { x.total() }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/cart.rs::function::price"),
        [
            "src/checkout.rs::function::a",
            "src/checkout.rs::function::b"
        ]
    );
    assert_eq!(
        dependents(&graph, "src/cart.rs::impl::Cart::new"),
        [
            "src/checkout.rs::function::c",
            "src/checkout.rs::function::e"
        ]
    );
    assert_eq!(
        dependents(&graph, "src/cart.rs::impl::Cart::total"),
        [
            "src/checkout.rs::function::d",
            "src/checkout.rs::function::e"
        ]
    );
}

#[test]
fn a_rust_path_attribute_says_which_file_a_module_is() {
    let graph = graph_of(&[
        ("core/Cargo.toml", "[package]\nname = \"core\"\n"),
        (
            "core/src/lib.rs",
            "/// Prices.\n#[cfg(unix)]\n#[path = \"unix/money.rs\"]\npub mod price;\nmod shop;\n",
        ),
        ("core/src/price.rs", "pub fn vat() {}\n"),
        (
            "core/src/unix/money.rs",
            "mod rate;\npub fn vat() { rate::of() }\n",
        ),
        ("core/src/unix/rate.rs", "pub fn of() {}\n"),
        ("core/src/shop.rs", "fn buy() { crate::price::vat() }\n"),
        ("app/Cargo.toml", "[package]\nname = \"app\"\n"),
        (
            "app/tests/cart.rs",
            "#[path = \"../../core/tests/support/harness.rs\"]\nmod harness;\nuse harness::setup;\n#[path = \"support/cli.rs\"]\nmod cli;\nfn a() { setup() }\nfn b() { cli::run() }\n",
        ),
        (
            "app/tests/order.rs",
            "#[path = \"support/cli.rs\"]\nmod cli;\nfn c() { cli::run() }\n",
        ),
        ("app/tests/support/cli.rs", "pub fn run() {}\n"),
        ("core/tests/support/harness.rs", "pub fn setup() {}\n"),
    ]);
    for (used, users) in [
        (
            "core/src/unix/money.rs::function::vat",
            &["core/src/shop.rs::function::buy"][..],
        ),
        ("core/src/price.rs::function::vat", &[]),
        (
            "core/src/unix/rate.rs::function::of",
            &["core/src/unix/money.rs::function::vat"],
        ),
        (
            "core/tests/support/harness.rs::function::setup",
            &["app/tests/cart.rs::function::a"],
        ),
        (
            "app/tests/support/cli.rs::function::run",
            &[
                "app/tests/cart.rs::function::b",
                "app/tests/order.rs::function::c",
            ],
        ),
    ] {
        assert_eq!(dependents(&graph, used), users, "{used}");
    }
}

#[test]
fn super_in_a_rust_file_named_by_a_path_attribute_is_the_module_that_names_it() {
    let graph = graph_of(&[
        ("src/lib.rs", "mod cart;\npub fn price() {}\n"),
        (
            "src/cart.rs",
            "pub fn price() {}\n#[path = \"cart_tests.rs\"]\nmod tests;\n",
        ),
        (
            "src/cart_tests.rs",
            "use super::*;\nfn a() { price() }\nfn b() { super::price() }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/cart.rs::function::price"),
        [
            "src/cart_tests.rs::function::a",
            "src/cart_tests.rs::function::b"
        ]
    );
    assert!(dependents(&graph, "src/lib.rs::function::price").is_empty());
}

#[test]
fn rust_paths_resolve_into_sibling_workspace_crates() {
    let graph = graph_of(&[
        ("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n"),
        (
            "crates/core/Cargo.toml",
            "[package]\nname = \"my-core\"\n\n[lib]\npath = \"src/my_core.rs\"\n",
        ),
        (
            "crates/core/src/my_core.rs",
            "pub mod cart;\npub fn helper() {}\n",
        ),
        (
            "crates/core/src/cart.rs",
            "pub struct Cart;\nimpl Cart { pub fn total(&self) {} }\n",
        ),
        (
            "crates/app/Cargo.toml",
            "[package]\nname = \"app\"\n\n[dependencies]\nmy-core = { path = \"../core\" }\nshop = { package = \"my-core\", path = \"../core\" }\n",
        ),
        (
            "crates/app/src/main.rs",
            "use my_core::cart::Cart;\nuse shop::helper;\nfn main() { helper(); my_core::helper(); }\nfn f(cart: &Cart) { cart.total(); }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "crates/core/src/my_core.rs::function::helper"),
        ["crates/app/src/main.rs::function::main"]
    );
    assert_eq!(
        dependents(&graph, "crates/core/src/cart.rs::impl::Cart::total"),
        ["crates/app/src/main.rs::function::f"]
    );
}

#[test]
fn rust_dependency_renames_come_from_targets_and_the_workspace() {
    let graph = graph_of(&[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/*\"]\n\n[workspace.dependencies]\nshop = { package = \"my-core\", path = \"crates/core\" }\n",
        ),
        ("crates/core/Cargo.toml", "[package]\nname = \"my-core\"\n"),
        ("crates/core/src/lib.rs", "pub fn helper() {}\n"),
        (
            "crates/app/Cargo.toml",
            "[package]\nname = \"app\"\n\n[dependencies]\nshop.workspace = true\n\n[target.'cfg(unix)'.dependencies]\nstore = { package = \"my-core\", path = \"../core\" }\n\n[dev_dependencies]\nfake = { package = \"my-core\", path = \"../core\" }\n",
        ),
        (
            "crates/app/src/lib.rs",
            "fn f() { shop::helper(); }\nfn g() { store::helper(); }\nfn h() { fake::helper(); }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "crates/core/src/lib.rs::function::helper"),
        [
            "crates/app/src/lib.rs::function::f",
            "crates/app/src/lib.rs::function::g",
            "crates/app/src/lib.rs::function::h"
        ]
    );
}

#[test]
fn a_rust_dependency_is_the_crate_at_its_path_when_several_have_its_name() {
    let graph = graph_of(&[
        (
            "Cargo.toml",
            "[workspace]\n\n[workspace.dependencies]\nshop = { path = \"crates/shop\" }\n",
        ),
        ("crates/shop/Cargo.toml", "[package]\nname = \"shop\"\n"),
        ("crates/shop/src/lib.rs", "pub fn helper() {}\n"),
        ("fixtures/shop/Cargo.toml", "[package]\nname = \"shop\"\n"),
        ("fixtures/shop/src/lib.rs", "pub fn helper() {}\n"),
        (
            "crates/app/Cargo.toml",
            "[package]\nname = \"app\"\n\n[dependencies]\nshop.workspace = true\n",
        ),
        ("crates/app/src/lib.rs", "fn f() { shop::helper(); }\n"),
        (
            "fixtures/app/Cargo.toml",
            "[package]\nname = \"app-fixture\"\n\n[dependencies]\nshop = { path = \"../shop\" }\n",
        ),
        ("fixtures/app/src/lib.rs", "fn g() { shop::helper(); }\n"),
    ]);
    assert_eq!(
        dependents(&graph, "crates/shop/src/lib.rs::function::helper"),
        ["crates/app/src/lib.rs::function::f"]
    );
    assert_eq!(
        dependents(&graph, "fixtures/shop/src/lib.rs::function::helper"),
        ["fixtures/app/src/lib.rs::function::g"]
    );
}

#[test]
fn a_rust_crate_is_named_by_its_library() {
    let graph = graph_of(&[
        (
            "crates/core/Cargo.toml",
            "[package]\nname = \"my-core\"\n\n[lib]\nname = \"core_impl\"\n",
        ),
        ("crates/core/src/lib.rs", "pub fn helper() {}\n"),
        (
            "crates/core/src/main.rs",
            "fn main() { core_impl::helper(); }\n",
        ),
        ("crates/app/Cargo.toml", "[package]\nname = \"app\"\n"),
        ("crates/app/src/lib.rs", "fn f() { core_impl::helper(); }\n"),
    ]);
    assert_eq!(
        dependents(&graph, "crates/core/src/lib.rs::function::helper"),
        [
            "crates/app/src/lib.rs::function::f",
            "crates/core/src/main.rs::function::main"
        ]
    );
}

#[test]
fn a_rust_child_module_comes_before_a_sibling_crate_of_its_name() {
    let graph = graph_of(&[
        ("crates/core/Cargo.toml", "[package]\nname = \"core\"\n"),
        ("crates/core/src/lib.rs", "pub fn helper() {}\n"),
        ("crates/app/Cargo.toml", "[package]\nname = \"app\"\n"),
        (
            "crates/app/src/lib.rs",
            "mod core;\nfn f() { core::helper(); }\n",
        ),
        ("crates/app/src/core.rs", "pub fn helper() {}\n"),
    ]);
    assert!(dependents(&graph, "crates/core/src/lib.rs::function::helper").is_empty());
    assert_eq!(
        dependents(&graph, "crates/app/src/core.rs::function::helper"),
        ["crates/app/src/lib.rs::function::f"]
    );
}

#[test]
fn rust_paths_resolve_without_a_use_through_modules_and_the_package_name() {
    let graph = graph_of(&[
        ("Cargo.toml", "[package]\nname = \"my-app\"\n"),
        (
            "src/lib.rs",
            "pub mod cart;\nmod run;\npub fn go() {\n    cart::price();\n    crate::cart::price2();\n    cart::Cart::new();\n}\n",
        ),
        (
            "src/cart.rs",
            "pub fn price() {}\npub fn price2() {}\npub struct Cart;\nimpl Cart {\n    pub fn new() -> Cart { Cart }\n}\n",
        ),
        ("src/run.rs", "fn r() { super::cart::price() }\n"),
        (
            "tests/it.rs",
            "fn t() { my_app::go(); my_app::cart::price2(); }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/cart.rs::function::price"),
        ["src/lib.rs::function::go", "src/run.rs::function::r"]
    );
    assert_eq!(
        dependents(&graph, "src/cart.rs::function::price2"),
        ["src/lib.rs::function::go", "tests/it.rs::function::t"]
    );
    assert_eq!(
        dependents(&graph, "src/cart.rs::struct::Cart"),
        [
            "src/cart.rs::impl::Cart",
            "src/cart.rs::impl::Cart::new",
            "src/lib.rs::function::go"
        ]
    );
    assert_eq!(
        dependents(&graph, "src/cart.rs::impl::Cart::new"),
        ["src/lib.rs::function::go"]
    );
    assert_eq!(
        dependents(&graph, "src/lib.rs::function::go"),
        ["tests/it.rs::function::t"]
    );
}

#[test]
fn a_rust_local_has_the_type_its_function_returns() {
    let graph = graph_of(&[
        ("Cargo.toml", "[package]\nname = \"app\"\n"),
        ("src/lib.rs", "mod a;\nmod b;\n"),
        (
            "src/a.rs",
            "pub trait Plugin { fn run(&self); }\npub struct A;\nimpl Plugin for A { fn run(&self) {} }\npub type Shared = &'static dyn Plugin;\npub fn find(name: &str) -> Option<Shared> { None }\npub fn make() -> Box<A> { Box::new(A) }\nfn same() -> Option<()> { let plugin = find(\"x\")?; plugin.run(); Some(()) }\n",
        ),
        (
            "src/b.rs",
            "use crate::a::find;\nfn call() -> Option<()> { let plugin = find(\"x\")?; plugin.run(); Some(()) }\nfn path() { let plugin = crate::a::find(\"x\").unwrap(); plugin.run(); }\nfn boxed() { let plugin = crate::a::make(); plugin.run(); }\n",
        ),
    ]);
    let run = "src/a.rs::impl::Plugin for A::run";
    for caller in ["same", "call", "path", "boxed"] {
        assert!(reaches(&graph, run, caller), "{caller}");
    }
}

#[test]
fn a_rust_use_brings_in_the_module_and_the_function_of_a_name() {
    let graph = graph_of(&[
        ("Cargo.toml", "[package]\nname = \"app\"\n"),
        (
            "src/lib.rs",
            "mod diff;\npub fn diff() { diff::inner(); }\n",
        ),
        ("src/diff.rs", "pub fn inner() {}\n"),
        ("tests/it.rs", "use app::diff;\nfn t() { diff(); }\n"),
    ]);
    assert_eq!(
        dependents(&graph, "src/lib.rs::function::diff"),
        ["tests/it.rs::function::t"]
    );
}

#[test]
fn a_rust_let_binds_its_name_after_its_own_value() {
    let graph = graph_of(&[(
        "m.rs",
        "fn moved() -> Vec<u8> { Vec::new() }\nfn a() { let moved = moved(); moved.len(); }\nfn b() { let moved = 1; moved(); }\n",
    )]);
    assert_eq!(
        dependents(&graph, "m.rs::function::moved"),
        ["m.rs::function::a"]
    );
}

#[test]
fn a_rust_static_has_its_declared_type() {
    let graph = graph_of(&[(
        "m.rs",
        "struct S;\nimpl S { fn m(&self) {} }\nstatic X: S = S;\nfn f() { X.m() }\n",
    )]);
    assert_eq!(
        dependents(&graph, "m.rs::impl::S::m"),
        ["m.rs::function::f"]
    );
}

#[test]
fn go_calls_resolve_through_fields_method_results_and_embedded_types() {
    let graph = graph_of(&[
        ("go.mod", "module m\n"),
        (
            "common/common.go",
            "package common\n\ntype Common struct{ g *Git }\n\nfunc (c *Common) Git() *Git { return c.g }\n\ntype Git struct{ Status *Status; Items []*Item }\n\ntype Status struct{}\n\nfunc (s *Status) InRebase() bool { return false }\n\ntype Item struct{}\n\nfunc (i *Item) Name() string { return \"\" }\n\ntype Base struct{}\n\nfunc (b *Base) Hello() {}\n\nfunc New() *Common { return nil }\n",
        ),
        (
            "app/app.go",
            "package app\n\nimport \"m/common\"\n\ntype Child struct{ *common.Base }\n\ntype Ctl struct{ c *common.Common }\n\nfunc (self *Ctl) f() bool { return self.c.Git().Status.InRebase() }\n\nfunc (self *Ctl) g() bool {\n\tgit := self.c.Git()\n\treturn git.Status.InRebase()\n}\n\nfunc h() bool { return common.New().Git().Status.InRebase() }\n\nfunc k(c *Child) { c.Hello() }\n\nfunc l(c *Ctl) { for _, item := range c.c.Git().Items { item.Name() } }\n",
        ),
    ]);
    let rebase = "common/common.go::type::Status::InRebase";
    for caller in ["f", "g", "h"] {
        assert!(reaches(&graph, rebase, caller), "{caller}");
    }
    assert!(reaches(&graph, "common/common.go::type::Base::Hello", "k"));
}

#[test]
fn rust_calls_resolve_through_fields_and_method_results() {
    let graph = graph_of(&[(
        "m.rs",
        "struct Status;\nimpl Status { fn rebase(&self) -> bool { false } }\nstruct Git { status: Status }\nstruct Common { git: Git }\nimpl Common { fn git(&self) -> &Git { &self.git } fn make() -> Self { Common { git: Git { status: Status } } } }\nstruct Ctl { c: Common }\nimpl Ctl {\n    fn f(&self) -> bool { self.c.git().status.rebase() }\n    fn g(&self) -> bool { let git = self.c.git(); git.status.rebase() }\n    fn h(&self) -> bool { Common::make().git().status.rebase() }\n}\n",
    )]);
    for caller in ["f", "g", "h"] {
        assert!(
            reaches(&graph, "m.rs::impl::Status::rebase", caller),
            "{caller}"
        );
    }
}

#[test]
fn typescript_calls_resolve_through_fields_and_method_results() {
    let graph = graph_of(&[(
        "a.ts",
        "export class Status { rebase(): boolean { return false } }\nexport class Git { status: Status = new Status() }\nexport class Common { git(): Git { return new Git() } }\nexport function make(): Common { return new Common() }\nexport class Ctl {\n  constructor(private c: Common) {}\n  f() { return this.c.git().status.rebase() }\n  g() { const git = this.c.git(); return git.status.rebase() }\n}\nexport function h() { return make().git().status.rebase() }\nexport async function k(): Promise<Common> { return new Common() }\nexport async function m() { const c = await k(); return c.git() }\n",
    )]);
    for caller in ["f", "g", "h"] {
        assert!(
            reaches(&graph, "a.ts::class::Status::rebase", caller),
            "{caller}"
        );
    }
    assert!(reaches(&graph, "a.ts::class::Common::git", "m"));
}

#[test]
fn a_go_call_on_a_field_or_an_element_is_typed_by_it() {
    let graph = graph_of(&[(
        "a.go",
        "package a\n\ntype Priced interface{ Total() int }\n\ntype Cart struct{}\n\nfunc (c *Cart) Total() int { return 1 }\n\ntype T struct{ p Priced }\n\nfunc (t *T) g() int { return t.p.Total() }\n\ntype S struct{ carts []*Cart }\n\nfunc (s *S) f() int { return s.carts[0].Total() }\n",
    )]);
    assert!(reaches(&graph, "a.go::type::Priced::Total", "g"));
    assert!(reaches(&graph, "a.go::type::Cart::Total", "g"));
    assert!(reaches(&graph, "a.go::type::Cart::Total", "f"));
}

#[test]
fn a_go_interface_method_result_types_a_chain() {
    let graph = graph_of(&[(
        "a.go",
        "package a\n\ntype Model struct{ State State }\n\ntype State struct{}\n\nfunc (s State) CanShow() bool { return true }\n\ntype Common interface{ Model() *Model }\n\nfunc f(c Common) bool { return c.Model().State.CanShow() }\n",
    )]);
    assert!(reaches(&graph, "a.go::type::State::CanShow", "f"));
}

#[test]
fn a_go_call_on_an_interface_reaches_the_types_that_have_all_its_methods() {
    let graph = graph_of(&[(
        "a.go",
        "package a\n\ntype Priced interface{ Total() int }\n\ntype Cart struct{}\n\nfunc (c *Cart) Total() int { return 1 }\n\ntype Other struct{}\n\nfunc (o *Other) Name() string { return \"\" }\n\nfunc f(p Priced) int { return p.Total() }\n",
    )]);
    assert!(reaches(&graph, "a.go::type::Priced::Total", "f"));
    assert!(reaches(&graph, "a.go::type::Cart::Total", "f"));
    assert!(!reaches(&graph, "a.go::type::Other::Name", "f"));
}

#[test]
fn rust_macro_arguments_resolve_crate_relative_paths() {
    let graph = graph_of(&[
        ("Cargo.toml", "[package]\nname = \"app\"\n"),
        ("src/lib.rs", "mod cart;\nmod t;\n"),
        ("src/cart.rs", "pub fn price() -> i32 { 1 }\n"),
        (
            "src/t.rs",
            "fn x() { assert_eq!(super::cart::price(), 1) }\nfn y() { assert_eq!(crate::cart::price(), 1) }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/cart.rs::function::price"),
        ["src/t.rs::function::x", "src/t.rs::function::y"]
    );
}

#[test]
fn rust_self_paths_are_members_of_the_impl_type() {
    let graph = graph_of(&[(
        "m.rs",
        "struct Cart;\nimpl Cart {\n    fn make() -> Self { Cart }\n    fn run(&self) {}\n    fn go() { Self::make().run(); }\n}\n",
    )]);
    assert!(reaches(&graph, "m.rs::impl::Cart::run", "go"));
}

#[test]
fn a_function_valued_local_shadows_a_top_level_name() {
    let graph = graph_of(&[(
        "a.ts",
        "export function format(x: number) { return x }\nexport function f() {\n  const format = (x: number) => x\n  return format(1)\n}\n",
    )]);
    assert!(dependents(&graph, "a.ts::function::format").is_empty());
    assert_eq!(
        dependents(&graph, "a.ts::function::f::format"),
        ["a.ts::function::f"]
    );
}

#[test]
fn a_class_name_is_the_holder_of_its_static_members() {
    let graph = graph_of(&[(
        "a.ts",
        "export class Config {\n  static instance(): Config { return new Config() }\n  load() {}\n}\nexport function g() { return Config.instance().load() }\n",
    )]);
    assert!(reaches(&graph, "a.ts::class::Config::load", "g"));
    assert!(reaches(&graph, "a.ts::class::Config::instance.static", "g"));
}

#[test]
fn loop_variables_have_the_type_of_the_elements() {
    let graph = graph_of(&[
        (
            "a.go",
            "package a\n\ntype Cart struct{}\n\nfunc (c *Cart) Total() int { return 1 }\n\nfunc f(xs []*Cart) int {\n\tfor _, c := range xs {\n\t\tc.Total()\n\t}\n\treturn 0\n}\n",
        ),
        (
            "b.ts",
            "export class Cart { total() {} }\nexport function g(xs: Cart[]) { for (const c of xs) { c.total() } }\n",
        ),
    ]);
    assert!(reaches(&graph, "a.go::type::Cart::Total", "f"));
    assert!(reaches(&graph, "b.ts::class::Cart::total", "g"));
}

#[test]
fn a_variable_is_no_function_result_and_a_function_holds_no_value() {
    let graph = graph_of(&[(
        "a.ts",
        "export class Cart { total() {} }\nexport const factory: Cart = new Cart()\nexport function makeCart(): Cart { return new Cart() }\nexport function g() { return factory().total() }\nexport function h() { return makeCart.total() }\nexport function k() { return makeCart().total() }\nexport function m() { return factory.total() }\n",
    )]);
    let total = "a.ts::class::Cart::total";
    assert!(!reaches(&graph, total, "g"));
    assert!(!reaches(&graph, total, "h"));
    assert!(reaches(&graph, total, "k"));
    assert!(reaches(&graph, total, "m"));
}

#[test]
fn a_class_that_extends_another_is_a_subtype_in_javascript_too() {
    for path in ["a.js", "a.ts"] {
        let graph = graph_of(&[(
            path,
            "export class A { m() {} }\nexport class B extends A { m() {} }\n",
        )]);
        let id = format!("{path}::class::B::m");
        assert_eq!(
            dispatchers(&graph, &id),
            [format!("{path}::class::A::m")],
            "{path}"
        );
    }
}

fn calls(graph: &Graph, id: &str, caller: &str) -> bool {
    dependents(graph, id)
        .iter()
        .any(|dependent| dependent.ends_with(&format!("::{caller}")))
}

#[test]
fn typescript_members_are_inherited_through_extends_and_overridden() {
    let graph = graph_of(&[(
        "a.ts",
        "export class Reader { insert() {} remove() {} }\nexport class Historical extends Reader { remove() {} }\nexport class Alike extends Historical { go() { this.insert(); } }\nexport function f(r: Alike) { r.insert(); r.remove(); }\n",
    )]);
    assert!(calls(&graph, "a.ts::class::Reader::insert", "f"));
    assert!(calls(&graph, "a.ts::class::Reader::insert", "go"));
    assert!(calls(&graph, "a.ts::class::Historical::remove", "f"));
    assert!(!calls(&graph, "a.ts::class::Reader::remove", "f"));
}

#[test]
fn typescript_supertypes_are_inherited_through_imports() {
    let graph = graph_of(&[
        ("a.ts", "export class Reader { insert() {} }\n"),
        (
            "b.ts",
            "import { Reader } from \"./a\";\nexport class Alike extends Reader {}\nexport function f(r: Alike) { r.insert(); }\n",
        ),
        (
            "c.ts",
            "import { Alike } from \"./b\";\nexport function g() { new Alike().insert(); }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "a.ts::class::Reader::insert"),
        ["b.ts::function::f", "c.ts::function::g"]
    );
}

#[test]
fn typescript_interfaces_inherit_through_extends_but_classes_not_through_implements() {
    let graph = graph_of(&[(
        "a.ts",
        "export interface Shape { area(): number }\nexport interface Square extends Shape {}\nexport class Box implements Shape { area() { return 1; } }\nexport class Empty implements Shape {}\nexport function f(s: Square) { s.area(); }\nexport function g(e: Empty) { e.area(); }\n",
    )]);
    assert!(calls(&graph, "a.ts::interface::Shape::area", "f"));
    assert!(!calls(&graph, "a.ts::interface::Shape::area", "g"));
}

#[test]
fn python_members_are_inherited_through_base_classes_and_overridden() {
    let graph = graph_of(&[(
        "a.py",
        "class Reader:\n    def insert(self): pass\n    def remove(self): pass\n\nclass Historical(Reader):\n    def remove(self): pass\n\nclass Alike(Historical):\n    def go(self):\n        self.insert()\n\ndef make() -> Alike:\n    return Alike()\n\ndef f(r: Alike):\n    r.insert()\n    r.remove()\n    make().insert()\n",
    )]);
    assert_eq!(
        dependents(&graph, "a.py::class::Reader::insert"),
        ["a.py::class::Alike::go", "a.py::function::f"]
    );
    assert!(calls(&graph, "a.py::class::Historical::remove", "f"));
    assert!(!calls(&graph, "a.py::class::Reader::remove", "f"));
}

#[test]
fn python_multiple_bases_are_searched_in_order_through_imports() {
    let graph = graph_of(&[
        (
            "base.py",
            "class A:\n    def m(self): pass\n    def n(self): pass\n",
        ),
        (
            "mix.py",
            "class B:\n    def m(self): pass\n    def k(self): pass\n",
        ),
        (
            "c.py",
            "from base import A\nimport mix\n\nclass C(A, mix.B, metaclass=type):\n    def n(self): pass\n\ndef f(c: C):\n    c.m()\n    c.k()\n    c.n()\n",
        ),
    ]);
    assert!(calls(&graph, "base.py::class::A::m", "f"));
    assert!(!calls(&graph, "mix.py::class::B::m", "f"));
    assert!(calls(&graph, "mix.py::class::B::k", "f"));
    assert!(calls(&graph, "c.py::class::C::n", "f"));
    assert!(!calls(&graph, "base.py::class::A::n", "f"));
}

#[test]
fn a_rust_type_inherits_the_default_methods_of_the_traits_it_implements() {
    let graph = graph_of(&[(
        "a.rs",
        "pub trait Plugin { fn run(&self); fn skip(&self) {} fn stop(&self) {} }\npub struct A;\nimpl Plugin for A { fn run(&self) {} fn stop(&self) {} }\nfn call(a: &A) { a.skip(); a.stop(); }\n",
    )]);
    assert!(calls(&graph, "a.rs::trait::Plugin::skip", "call"));
    assert!(calls(&graph, "a.rs::impl::Plugin for A::stop", "call"));
    assert!(!calls(&graph, "a.rs::trait::Plugin::stop", "call"));
}

#[test]
fn python_bases_are_searched_in_method_resolution_order() {
    let graph = graph_of(&[(
        "a.py",
        "class Base:\n    def m(self): pass\n\nclass A(Base): pass\n\nclass B(Base):\n    def m(self): pass\n\nclass C(A, B): pass\n\ndef f(c: C):\n    c.m()\n",
    )]);
    assert!(calls(&graph, "a.py::class::B::m", "f"));
    assert!(!calls(&graph, "a.py::class::Base::m", "f"));
}

#[test]
fn members_are_inherited_through_any_number_of_levels() {
    let graph = graph_of(&[(
        "a.py",
        "class L1:\n    def m(self): pass\n\nclass L2(L1): pass\n\nclass L3(L2): pass\n\nclass L4(L3): pass\n\nclass L5(L4): pass\n\nclass L6(L5): pass\n\ndef f(c: L6):\n    c.m()\n",
    )]);
    assert!(calls(&graph, "a.py::class::L1::m", "f"));
}

#[test]
fn a_call_on_a_supertype_dispatches_to_overrides_below_a_level_that_has_none() {
    let graph = graph_of(&[(
        "a.py",
        "class Reader:\n    def remove(self): pass\n\nclass Historical(Reader): pass\n\nclass Alike(Historical):\n    def remove(self): pass\n\ndef g(r: Reader):\n    r.remove()\n",
    )]);
    assert!(reaches(&graph, "a.py::class::Alike::remove", "g"));
}

#[test]
fn a_cycle_of_bases_still_inherits_what_the_cycle_declares() {
    let graph = graph_of(&[(
        "a.py",
        "class A(B):\n    def m(self): pass\n\nclass B(A): pass\n\ndef f(b: B):\n    b.m()\n    b.n()\n",
    )]);
    assert!(calls(&graph, "a.py::class::A::m", "f"));
}

#[test]
fn python_generic_bases_are_inherited() {
    let graph = graph_of(&[(
        "a.py",
        "from typing import Generic, TypeVar\nT = TypeVar('T')\n\nclass Base(Generic[T]):\n    def m(self): pass\n\nclass C(Base[int]): pass\n\ndef f(c: C):\n    c.m()\n",
    )]);
    assert!(calls(&graph, "a.py::class::Base::m", "f"));
}

fn callers(graph: &Graph, id: &str) -> Vec<String> {
    graph
        .callers(id)
        .into_iter()
        .map(|node| node.id.clone())
        .collect()
}

#[test]
fn the_callers_of_an_override_include_those_of_every_level_above_it() {
    let graph = graph_of(&[(
        "a.py",
        "class A:\n    def m(self): pass\n\nclass B(A):\n    def m(self): pass\n\nclass D(B):\n    def m(self): pass\n\ndef g(a: A):\n    a.m()\n",
    )]);
    assert_eq!(callers(&graph, "a.py::class::D::m"), ["a.py::function::g"]);
}

#[test]
fn a_base_member_that_calls_its_own_name_calls_the_overrides() {
    let graph = graph_of(&[(
        "a.py",
        "class A:\n    def m(self, n):\n        self.m(n - 1)\n\nclass B(A):\n    def m(self, n): pass\n",
    )]);
    assert_eq!(callers(&graph, "a.py::class::B::m"), ["a.py::class::A::m"]);
}

#[test]
fn a_base_member_that_names_itself_statically_calls_no_override() {
    let graph = graph_of(&[(
        "a.py",
        "class A:\n    def m(self, n):\n        A.m(self, n - 1)\n        A().m(n)\n\nclass B(A):\n    def m(self, n): pass\n",
    )]);
    assert!(callers(&graph, "a.py::class::B::m").is_empty());
}

#[test]
fn a_super_call_into_a_recursive_base_member_reaches_no_sibling_override() {
    let graph = graph_of(&[(
        "a.ts",
        "export class A { m(n: number) { this.m(n - 1); } }\nexport class B extends A { m() {} }\nexport class C extends A { m() { super.m(1); } }\n",
    )]);
    assert_eq!(callers(&graph, "a.ts::class::B::m"), ["a.ts::class::A::m"]);
    assert_eq!(
        impact_ids(&graph, "a.ts::class::B::m"),
        ["a.ts::class::A::m"]
    );
}

#[test]
fn the_impact_of_an_override_passes_through_the_members_that_dispatch_to_it() {
    let graph = graph_of(&[(
        "a.py",
        "class A:\n    def m(self): pass\n\nclass B(A):\n    def m(self): pass\n\nclass D(B):\n    def m(self): pass\n\ndef g(a: A):\n    a.m()\n\ndef h():\n    g(A())\n",
    )]);
    assert_eq!(
        impact_depths(&graph, "a.py::class::D::m"),
        [("a.py::function::g", 1), ("a.py::function::h", 2)]
    );
}

#[test]
fn impact_gives_each_entity_its_shortest_depth_through_dispatchers() {
    let graph = graph_of(&[(
        "a.py",
        "class A:\n    def m(self): pass\n\nclass B(A):\n    def m(self): pass\n\ndef y(b: B):\n    b.m()\n\ndef w(a: A):\n    a.m()\n    y(B())\n",
    )]);
    assert_eq!(
        impact_depths(&graph, "a.py::class::B::m"),
        [("a.py::function::y", 1), ("a.py::function::w", 1)]
    );
}

#[test]
fn a_dispatcher_that_also_uses_the_override_passes_its_callers_on_at_its_depth() {
    let graph = graph_of(&[(
        "a.py",
        "class A:\n    def m(self):\n        B().m()\n\nclass B(A):\n    def m(self): pass\n\ndef g(a: A):\n    a.m()\n",
    )]);
    assert_eq!(
        impact_depths(&graph, "a.py::class::B::m"),
        [("a.py::class::A::m", 1), ("a.py::function::g", 1)]
    );
}

#[test]
fn a_recursive_dispatcher_reached_again_by_a_use_is_reported_once() {
    let graph = graph_of(&[(
        "a.py",
        "class A:\n    def m(self):\n        self.m()\n        h()\n\nclass B(A):\n    def m(self): pass\n\nclass C(B):\n    def m(self): pass\n\ndef h():\n    C().m()\n",
    )]);
    assert_eq!(
        impact_depths(&graph, "a.py::class::C::m"),
        [("a.py::function::h", 1), ("a.py::class::A::m", 1)]
    );
}

#[test]
fn a_python_constructor_is_no_override_of_its_bases() {
    let graph = graph_of(&[(
        "a.py",
        "class A:\n    def __new__(cls): pass\n    def __init__(self): pass\n    def m(self): pass\n\nclass B(A):\n    def __new__(cls): pass\n    def __init__(self): pass\n    def m(self): pass\n",
    )]);
    assert!(dependents(&graph, "a.py::class::B::__new__").is_empty());
    assert!(dependents(&graph, "a.py::class::B::__init__").is_empty());
    assert!(dispatchers(&graph, "a.py::class::B::__new__").is_empty());
    assert!(dispatchers(&graph, "a.py::class::B::__init__").is_empty());
    assert!(dependents(&graph, "a.py::class::B::m").is_empty());
    assert_eq!(
        dispatchers(&graph, "a.py::class::B::m"),
        ["a.py::class::A::m"]
    );
}

#[test]
fn a_typescript_constructor_is_no_override_of_its_bases() {
    let graph = graph_of(&[(
        "a.ts",
        "export class A { constructor() {} m() {} }\nexport class B extends A { constructor() { super(); } m() {} }\nexport function f(a: A) { a.m(); }\n",
    )]);
    assert!(dependents(&graph, "a.ts::class::B::constructor").is_empty());
    assert!(callers(&graph, "a.ts::class::B::constructor").is_empty());
    assert_eq!(callers(&graph, "a.ts::class::B::m"), ["a.ts::function::f"]);
}

fn impact_ids(graph: &Graph, id: &str) -> Vec<String> {
    graph
        .impact_bounded(id, 0)
        .into_iter()
        .map(|(node, _)| node.id.clone())
        .collect()
}

fn impact_depths<'graph>(graph: &'graph Graph, id: &str) -> Vec<(&'graph str, usize)> {
    graph
        .impact_bounded(id, 0)
        .into_iter()
        .map(|(node, depth)| (node.id.as_str(), depth))
        .collect()
}

#[test]
fn python_super_reaches_the_nearest_base_that_declares_the_member() {
    let graph = graph_of(&[(
        "a.py",
        "class A:\n    def __init__(self): pass\n    def m(self): pass\n\nclass B(A):\n    def m(self): pass\n\nclass C(B): pass\n\nclass D(C):\n    def __init__(self):\n        super().__init__()\n    def m(self):\n        super().m()\n\nclass E(D):\n    def __init__(self):\n        super(E, self).__init__()\n",
    )]);
    assert_eq!(
        dependents(&graph, "a.py::class::B::m"),
        ["a.py::class::D::m"]
    );
    assert_eq!(
        dispatchers(&graph, "a.py::class::B::m"),
        ["a.py::class::A::m"]
    );
    assert!(dependents(&graph, "a.py::class::A::m").is_empty());
    assert_eq!(
        dependents(&graph, "a.py::class::A::__init__"),
        ["a.py::class::D::__init__"]
    );
    assert_eq!(
        dependents(&graph, "a.py::class::D::__init__"),
        ["a.py::class::E::__init__"]
    );
}

#[test]
fn python_super_searches_the_bases_in_method_resolution_order() {
    let graph = graph_of(&[(
        "a.py",
        "class Base:\n    def m(self): pass\n\nclass A(Base): pass\n\nclass B(Base):\n    def m(self): pass\n\nclass C(A, B):\n    def m(self):\n        super().m()\n",
    )]);
    assert_eq!(
        dependents(&graph, "a.py::class::B::m"),
        ["a.py::class::C::m"]
    );
    assert_eq!(
        dispatchers(&graph, "a.py::class::B::m"),
        ["a.py::class::Base::m"]
    );
    assert!(dependents(&graph, "a.py::class::Base::m").is_empty());
}

#[test]
fn python_super_of_a_named_type_searches_after_it() {
    let graph = graph_of(&[(
        "a.py",
        "class A:\n    def m(self): pass\n\nclass B(A):\n    def m(self): pass\n\nclass D(B):\n    def m(self):\n        super(B, self).m()\n    def n(self):\n        super(D, self).m()\n    def o(self):\n        super(Unknown, self).m()\n        super(type(self), self).m()\n",
    )]);
    assert_eq!(
        dependents(&graph, "a.py::class::A::m"),
        ["a.py::class::D::m"]
    );
    assert_eq!(
        dependents(&graph, "a.py::class::B::m"),
        ["a.py::class::D::n"]
    );
    assert_eq!(
        dispatchers(&graph, "a.py::class::B::m"),
        ["a.py::class::A::m"]
    );
}

#[test]
fn a_python_super_call_dispatches_but_is_no_caller_of_itself() {
    let graph = graph_of(&[(
        "a.py",
        "class B:\n    def m(self): pass\n\nclass D(B):\n    def m(self):\n        super().m()\n\nclass Y(B):\n    def m(self): pass\n\nclass X(D, Y): pass\n\ndef f(b: B):\n    b.m()\n",
    )]);
    assert_eq!(callers(&graph, "a.py::class::D::m"), ["a.py::function::f"]);
    assert_eq!(
        callers(&graph, "a.py::class::Y::m"),
        ["a.py::class::D::m", "a.py::function::f"]
    );
}

#[test]
fn typescript_super_reaches_the_nearest_base_that_declares_the_member() {
    let graph = graph_of(&[(
        "a.ts",
        "export class A { m() {} n() {} }\nexport class B extends A { m() {} }\nexport class C extends B {\n  m() { super.m(); }\n  n() { return super.n(); }\n}\n",
    )]);
    assert_eq!(
        dependents(&graph, "a.ts::class::B::m"),
        ["a.ts::class::C::m"]
    );
    assert_eq!(
        dispatchers(&graph, "a.ts::class::B::m"),
        ["a.ts::class::A::m"]
    );
    assert!(dependents(&graph, "a.ts::class::A::m").is_empty());
    assert_eq!(
        dependents(&graph, "a.ts::class::A::n"),
        ["a.ts::class::C::n"]
    );
}

#[test]
fn a_typescript_super_call_does_not_dispatch_to_overrides() {
    let graph = graph_of(&[(
        "a.ts",
        "export class B { m() {} }\nexport class C extends B { m() { super.m(); } }\nexport class F extends B { m() {} }\nexport function f(b: B) { b.m(); }\n",
    )]);
    assert_eq!(
        callers(&graph, "a.ts::class::B::m"),
        ["a.ts::class::C::m", "a.ts::function::f"]
    );
    assert_eq!(callers(&graph, "a.ts::class::F::m"), ["a.ts::function::f"]);
    assert_eq!(callers(&graph, "a.ts::class::C::m"), ["a.ts::function::f"]);
    assert!(!impact_ids(&graph, "a.ts::class::F::m").contains(&"a.ts::class::C::m".to_owned()));
}

#[test]
fn a_super_caller_is_reached_through_any_direct_path_to_its_method() {
    let graph = graph_of(&[
        (
            "a.ts",
            "import { g, s } from \"./b\";\nexport class B { m() { g(); } }\nexport class C extends B { m() { super.m(); } }\nexport class F extends B { m() { s(); } }\n",
        ),
        (
            "b.ts",
            "export function s() {}\nexport function g() { s(); }\n",
        ),
    ]);
    assert!(impact_ids(&graph, "b.ts::function::s").contains(&"a.ts::class::C::m".to_owned()));
}

#[test]
fn a_typescript_super_call_in_a_constructor_uses_the_base_constructor() {
    let graph = graph_of(&[(
        "a.ts",
        "export class A { constructor() {} }\nexport class B extends A {}\nexport class C extends B { constructor() { super(); } }\n",
    )]);
    assert_eq!(
        dependents(&graph, "a.ts::class::A::constructor"),
        ["a.ts::class::C::constructor"]
    );
    assert!(callers(&graph, "a.ts::class::C::constructor").is_empty());
}

#[test]
fn the_members_of_an_object_are_not_reached_by_bare_name_from_inside_it() {
    let graph = graph_of(&[(
        "a.ts",
        "export function save() {}\nexport const api = { save() { return save() } }\n",
    )]);
    assert_eq!(
        dependents(&graph, "a.ts::function::save"),
        ["a.ts::variable::api::save"]
    );
}

#[test]
fn a_trait_imported_inside_a_function_is_the_supertype_of_an_impl_there() {
    let graph = graph_of(&[
        ("Cargo.toml", "[package]\nname = \"app\"\n"),
        (
            "src/lib.rs",
            "mod plugin;\nfn f() {\n    use crate::plugin::Plugin;\n    struct A;\n    impl Plugin for A { fn run(&self) {} }\n}\n",
        ),
        ("src/plugin.rs", "pub trait Plugin { fn run(&self); }\n"),
    ]);
    let id = "src/lib.rs::function::f::Plugin for A::run";
    assert_eq!(
        dispatchers(&graph, id),
        ["src/plugin.rs::trait::Plugin::run"]
    );
}

#[test]
fn a_method_of_an_array_or_a_slice_is_not_a_method_of_its_elements() {
    let graph = graph_of(&[
        (
            "a.ts",
            "export class Cart { find() {} total() {} }\nexport function f(xs: Cart[]) { return xs.find() }\nexport function g(xs: Cart[]) { return xs[0].total() }\n",
        ),
        (
            "a.go",
            "package a\n\ntype Cart struct{}\n\nfunc (c *Cart) Find() {}\n\nfunc (c *Cart) Total() int { return 1 }\n\nfunc f(xs []*Cart) { xs.Find() }\n\nfunc g(xs []*Cart) int { return xs[0].Total() }\n",
        ),
    ]);
    assert!(!reaches(&graph, "a.ts::class::Cart::find", "f"));
    assert!(reaches(&graph, "a.ts::class::Cart::total", "g"));
    assert!(!reaches(&graph, "a.go::type::Cart::Find", "f"));
    assert!(reaches(&graph, "a.go::type::Cart::Total", "g"));
}

#[test]
fn embedded_interfaces_add_their_methods_to_the_ones_a_type_must_have() {
    let graph = graph_of(&[(
        "a.go",
        "package a\n\nimport \"io\"\n\ntype Reader interface{ Read() int }\n\ntype ReadCloser interface {\n\tReader\n\tClose() int\n}\n\ntype Outside interface {\n\tio.Reader\n\tClose() int\n}\n\ntype T1 struct{}\n\nfunc (t *T1) Close() int { return 1 }\n\ntype T2 struct{}\n\nfunc (t *T2) Close() int { return 1 }\n\nfunc (t *T2) Read() int { return 1 }\n\nfunc use(r ReadCloser) int { return r.Close() }\n",
    )]);
    assert!(reaches(&graph, "a.go::type::T2::Close", "use"));
    assert!(!reaches(&graph, "a.go::type::T1::Close", "use"));
    // An interface that embeds one outside the tree matches no type.
    assert!(!reaches(&graph, "a.go::type::T2::Close", "Outside"));
}

#[test]
fn go_members_are_promoted_through_any_number_of_embeddings() {
    let graph = graph_of(&[(
        "a.go",
        "package a\n\ntype L1 struct{}\n\nfunc (l *L1) M() {}\n\ntype L2 struct{ *L1 }\n\ntype L3 struct{ *L2 }\n\ntype L4 struct{ *L3 }\n\ntype L5 struct{ *L4 }\n\ntype L6 struct{ *L5 }\n\nfunc f(c *L6) { c.M() }\n",
    )]);
    assert!(calls(&graph, "a.go::type::L1::M", "f"));
}

#[test]
fn go_interfaces_embed_through_any_number_of_levels() {
    let graph = graph_of(&[(
        "a.go",
        "package a\n\ntype I1 interface{ Read() int }\n\ntype I2 interface{ I1 }\n\ntype I3 interface{ I2 }\n\ntype I4 interface{ I3 }\n\ntype I5 interface{ I4 }\n\ntype I6 interface {\n\tI5\n\tClose() int\n}\n\ntype T struct{}\n\nfunc (t *T) Close() int { return 1 }\n\nfunc (t *T) Read() int { return 1 }\n\nfunc use(r I6) int { return r.Close() }\n",
    )]);
    assert!(reaches(&graph, "a.go::type::T::Close", "use"));
}

#[test]
fn go_promotes_the_shallowest_embedded_member() {
    let graph = graph_of(&[(
        "a.go",
        "package a\n\ntype Deep struct{}\n\nfunc (d *Deep) M() {}\n\ntype A struct{ *Deep }\n\ntype B struct{}\n\nfunc (b *B) M() {}\n\ntype S struct {\n\t*A\n\t*B\n}\n\ntype Node struct {\n\t*Node\n\t*S\n}\n\nfunc f(s *S) { s.M() }\n\nfunc g(n *Node) { n.M() }\n",
    )]);
    assert!(calls(&graph, "a.go::type::B::M", "f"));
    assert!(!calls(&graph, "a.go::type::Deep::M", "f"));
    assert!(calls(&graph, "a.go::type::B::M", "g"));
}

#[test]
fn go_interfaces_of_one_depth_each_list_a_method() {
    let graph = graph_of(&[(
        "a.go",
        "package a\n\ntype A interface{ Close() int }\n\ntype B interface {\n\tClose() int\n\tFlush()\n}\n\ntype X interface {\n\tA\n\tB\n}\n\nfunc use(x X) int { return x.Close() }\n",
    )]);
    assert!(calls(&graph, "a.go::type::A::Close", "use"));
    assert!(calls(&graph, "a.go::type::B::Close", "use"));
}

#[test]
fn go_interfaces_that_embed_an_empty_one_are_matched() {
    let graph = graph_of(&[(
        "a.go",
        "package a\n\ntype Marker interface{}\n\ntype I interface {\n\tMarker\n\tClose() int\n}\n\ntype T struct{}\n\nfunc (t *T) Close() int { return 1 }\n\nfunc use(i I) int { return i.Close() }\n",
    )]);
    assert!(reaches(&graph, "a.go::type::T::Close", "use"));
}

#[test]
fn go_constraints_match_only_the_types_they_name() {
    let graph = graph_of(&[(
        "a.go",
        "package a\n\ntype Circle struct{}\n\nfunc (c Circle) Area() int { return 1 }\n\ntype Square struct{}\n\nfunc (s Square) Area() int { return 1 }\n\ntype Tri struct{}\n\nfunc (t Tri) Area() int { return 1 }\n\ntype Marker interface{}\n\ntype One interface {\n\tCircle\n\tArea() int\n}\n\ntype Either interface {\n\tCircle | Square\n\tArea() int\n}\n\ntype Approx interface {\n\t~int | Square\n\tArea() int\n}\n\ntype Both interface {\n\tMarker\n\tEither\n\tSquare\n\tArea() int\n}\n\nfunc one(t One) int { return t.Area() }\n\nfunc either(t Either) int { return t.Area() }\n\nfunc approx(t Approx) int { return t.Area() }\n\nfunc both(t Both) int { return t.Area() }\n",
    )]);
    let reached = |shape: &str| {
        ["Circle", "Square", "Tri"]
            .into_iter()
            .filter(|owner| reaches(&graph, &format!("a.go::type::{owner}::Area"), shape))
            .collect::<Vec<_>>()
    };
    assert_eq!(reached("one"), ["Circle"]);
    assert_eq!(reached("either"), ["Circle", "Square"]);
    assert_eq!(reached("approx"), ["Square"]);
    assert_eq!(reached("both"), ["Square"]);
}

#[test]
fn go_approximate_constraints_match_types_of_their_underlying_type() {
    let graph = graph_of(&[(
        "a.go",
        "package a\n\ntype Count int\n\nfunc (c Count) Area() int { return 1 }\n\ntype Total Count\n\nfunc (t Total) Area() int { return 1 }\n\ntype Label string\n\nfunc (l Label) Area() int { return 1 }\n\ntype Ints interface {\n\t~int\n\tArea() int\n}\n\nfunc ints(t Ints) int { return t.Area() }\n",
    )]);
    assert!(reaches(&graph, "a.go::type::Count::Area", "ints"));
    assert!(reaches(&graph, "a.go::type::Total::Area", "ints"));
    assert!(!reaches(&graph, "a.go::type::Label::Area", "ints"));
}

#[test]
fn go_constraints_of_an_interface_or_any_admit_more_than_they_name() {
    let graph = graph_of(&[(
        "a.go",
        "package a\n\ntype Shape interface{ Area() int }\n\ntype Figure Shape\n\ntype Sized interface {\n\tFigure\n\tSize() int\n}\n\ntype Loose interface {\n\tany | int\n\tSize() int\n}\n\ntype Grouped interface {\n\t(T) | int\n\tSize() int\n}\n\ntype T struct{}\n\nfunc (t T) Area() int { return 1 }\n\nfunc (t T) Size() int { return 1 }\n\nfunc sized(s Sized) int { return s.Size() }\n\nfunc loose(s Loose) int { return s.Size() }\n\nfunc grouped(s Grouped) int { return s.Size() }\n",
    )]);
    let shapes = ["sized", "loose", "grouped"];
    let reached: Vec<&str> = shapes
        .into_iter()
        .filter(|shape| reaches(&graph, "a.go::type::T::Size", shape))
        .collect();
    assert_eq!(reached, shapes);
}

#[test]
fn a_go_interface_method_is_no_caller_of_its_implementations() {
    let graph = graph_of(&[(
        "a.go",
        "package a\n\ntype Shape interface{ Area() int }\n\ntype T struct{}\n\nfunc (t T) Area() int { return 1 }\n\nfunc total(s Shape) int { return s.Area() }\n",
    )]);
    assert!(dependents(&graph, "a.go::type::T::Area").is_empty());
    assert_eq!(
        dispatchers(&graph, "a.go::type::T::Area"),
        ["a.go::type::Shape::Area"]
    );
    assert_eq!(
        callers(&graph, "a.go::type::T::Area"),
        ["a.go::function::total"]
    );
}

#[test]
fn go_types_satisfy_interfaces_through_promoted_methods() {
    let graph = graph_of(&[(
        "a.go",
        "package a\n\ntype Base struct{}\n\nfunc (b *Base) Close() int { return 1 }\n\nfunc (b *Base) Read() int { return 1 }\n\ntype Wrapper struct{ *Base }\n\nfunc (w *Wrapper) Read() int { return 2 }\n\ntype Reader interface{ Read() int }\n\ntype Holder struct{ Reader }\n\nfunc (h *Holder) Close() int { return 3 }\n\ntype Other struct{}\n\nfunc (o *Other) Close() int { return 4 }\n\ntype ReadCloser interface {\n\tRead() int\n\tClose() int\n}\n\ntype Wrapped interface {\n\tWrapper\n\tRead() int\n\tClose() int\n}\n\nfunc use(r ReadCloser) int { return r.Close() }\n\nfunc wrapped(w Wrapped) int { return w.Close() }\n",
    )]);
    let dispatched = |method: &str, shape: &str| {
        dispatchers(&graph, &format!("a.go::type::{method}"))
            .contains(&format!("a.go::type::{shape}"))
    };
    assert!(dispatched("Wrapper::Read", "ReadCloser::Read"));
    assert!(dispatched("Base::Close", "ReadCloser::Close"));
    // `Wrapper`'s own `Read` hides the one `Base` would give it.
    assert!(dispatched("Wrapper::Read", "Wrapped::Read"));
    assert!(!dispatched("Base::Read", "Wrapped::Read"));
    // `Holder` has `Read` from the interface it embeds, so its `Close` is
    // used through `ReadCloser`.
    assert!(dispatched("Holder::Close", "ReadCloser::Close"));
    assert!(!dispatched("Other::Close", "ReadCloser::Close"));
    assert!(dispatched("Base::Close", "Wrapped::Close"));
    assert!(!dispatched("Holder::Close", "Wrapped::Close"));
    assert!(!dispatched("Other::Close", "Wrapped::Close"));
}

#[test]
fn go_embedded_interfaces_give_all_their_methods_at_their_own_depth() {
    let graph = graph_of(&[(
        "a.go",
        "package a\n\ntype Reader interface{ Read() int }\n\ntype Closer interface{ Close() int }\n\ntype RC interface {\n\tReader\n\tCloser\n}\n\ntype File struct{}\n\nfunc (f *File) Close() int { return 1 }\n\ntype Inner struct{ *File }\n\ntype Both struct {\n\tRC\n\t*File\n}\n\ntype Deeper struct {\n\tRC\n\tInner\n}\n\nfunc (d *Deeper) Size() int { return 2 }\n\ntype Closing interface {\n\tRead() int\n\tClose() int\n}\n\ntype Sized interface {\n\tRead() int\n\tClose() int\n\tSize() int\n}\n",
    )]);
    let dispatched = |method: &str, shape: &str| {
        dispatchers(&graph, &format!("a.go::type::{method}"))
            .contains(&format!("a.go::type::{shape}"))
    };
    // `RC` gives `Close` at the depth of `File`, so `Both` has neither.
    assert!(!dispatched("File::Close", "Closing::Close"));
    // `RC`'s `Close` hides the deeper one `Inner` gives.
    assert!(dispatched("Deeper::Size", "Sized::Size"));
}

#[test]
fn go_methods_two_embedded_types_of_one_depth_or_a_field_have_are_not_promoted() {
    let graph = graph_of(&[(
        "a.go",
        "package a\n\ntype A struct{}\n\nfunc (a *A) Close() int { return 1 }\n\nfunc (a *A) Read() int { return 1 }\n\ntype B struct{}\n\nfunc (b *B) Close() int { return 2 }\n\ntype Deep struct{}\n\nfunc (d *Deep) Close() int { return 3 }\n\ntype Inner struct{ *Deep }\n\ntype Both struct {\n\t*A\n\t*B\n\tInner\n}\n\ntype Fielded struct {\n\tClose int\n\t*A\n}\n\ntype Shallow struct{ Close int }\n\ntype Hidden struct {\n\tShallow\n\tInner\n}\n\ntype Closer interface {\n\tBoth | Fielded | Hidden\n\tClose() int\n}\n\ntype Reader interface {\n\tBoth\n\tRead() int\n}\n\nfunc closer(c Closer) int { return c.Close() }\n\nfunc reader(r Reader) int { return r.Read() }\n",
    )]);
    let dispatched = |method: &str, shape: &str| {
        dispatchers(&graph, &format!("a.go::type::{method}"))
            .contains(&format!("a.go::type::{shape}"))
    };
    assert!(dispatched("A::Read", "Reader::Read"));
    for owner in ["A", "B", "Deep"] {
        assert!(!dispatched(&format!("{owner}::Close"), "Closer::Close"));
    }
}

#[test]
fn go_constraints_admit_a_struct_that_embeds_a_type_outside_the_tree() {
    let graph = graph_of(&[(
        "a.go",
        "package a\n\nimport \"sync\"\n\ntype Reader interface{ Read() int }\n\ntype S struct {\n\tsync.Mutex\n\tReader\n}\n\nfunc (s *S) Area() int { return 1 }\n\ntype T struct{}\n\nfunc (t *T) Area() int { return 2 }\n\nfunc (t *T) Lock() {}\n\nfunc (t *T) Read() int { return 3 }\n\ntype One interface {\n\tS\n\tArea() int\n}\n\ntype Locker interface {\n\tS\n\tLock()\n\tArea() int\n}\n\ntype Reading interface {\n\tS\n\tRead() int\n\tArea() int\n}\n\nfunc one(o One) int { return o.Area() }\n",
    )]);
    let dispatched = |method: &str, shape: &str| {
        dispatchers(&graph, &format!("a.go::type::{method}"))
            .contains(&format!("a.go::type::{shape}"))
    };
    assert!(dispatched("S::Area", "One::Area"));
    assert!(!dispatched("T::Area", "One::Area"));
    // The term's own embeddings are not the interface's: `S` embeds
    // `Reader`, yet `Reading` lists `Read` itself and `S` has it.
    assert!(dispatched("S::Area", "Reading::Area"));
    assert!(!dispatched("T::Area", "Reading::Area"));
    // What `sync.Mutex` gives `S` is unknown, so `S` lacks `Lock`.
    assert!(!dispatched("S::Area", "Locker::Area"));
}

#[test]
fn go_constraints_over_slices_of_a_type_parameter_match_slice_types() {
    let graph = graph_of(&[(
        "a.go",
        "package a\n\ntype Ints []int\n\nfunc (i Ints) Len() int { return 1 }\n\ntype Grid [][]int\n\nfunc (g Grid) Len() int { return 2 }\n\ntype Count int\n\nfunc (c Count) Len() int { return 3 }\n\ntype Slice[E any] interface {\n\t~[]E\n\tLen() int\n}\n\ntype Nested[E any] interface {\n\t~[][]E\n\tLen() int\n}\n\ntype Pointers[E any] interface {\n\t~[]*E\n\tLen() int\n}\n\ntype Array[E any] interface {\n\t~[4]E\n\tLen() int\n}\n",
    )]);
    let reached = |shape: &str| {
        ["Ints", "Grid", "Count"]
            .into_iter()
            .filter(|owner| {
                dispatchers(&graph, &format!("a.go::type::{owner}::Len"))
                    .contains(&format!("a.go::type::{shape}::Len"))
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(reached("Slice"), ["Ints", "Grid"]);
    assert_eq!(reached("Nested"), ["Grid"]);
    // A slice of pointers or an array is no `[]E` of a slice of values.
    assert!(reached("Pointers").is_empty());
    assert!(reached("Array").is_empty());
}

#[test]
fn declarations_without_a_body_are_transparent_in_impact() {
    let graph = graph_of(&[
        (
            "a.rs",
            "pub trait Plugin { fn run(&self); fn skip(&self) {} }\npub struct A;\nimpl Plugin for A { fn run(&self) {} }\nfn call(plugin: &dyn Plugin) { plugin.run(); }\nfn outer() { call(todo!()) }\n",
        ),
        (
            "a.go",
            "package a\n\ntype Priced interface{ Total() int }\n\ntype Cart struct{}\n\nfunc (c *Cart) Total() int { return 1 }\n\nfunc f(p Priced) int { return p.Total() }\n\nfunc g() int { return f(nil) }\n",
        ),
    ]);
    let names = |id: &str, depth| {
        graph
            .impact_bounded(id, depth)
            .into_iter()
            .map(|(node, depth)| (node.name.clone(), depth))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names("a.rs::impl::Plugin for A::run", 0),
        [("call".to_owned(), 1), ("outer".to_owned(), 2)]
    );
    assert_eq!(
        names("a.go::type::Cart::Total", 0),
        [("f".to_owned(), 1), ("g".to_owned(), 2)]
    );
    assert_eq!(names("a.go::type::Cart::Total", 1), [("f".to_owned(), 1)]);
}

#[test]
fn a_rust_match_guard_binds_nothing() {
    let graph = graph_of(&[(
        "m.rs",
        "const K: &[&str] = &[\"a\"];\nfn f(x: &str) -> bool { match x { k if K.contains(&k) => true, _ => false } }\n",
    )]);
    assert_eq!(
        dependents(&graph, "m.rs::constant::K"),
        ["m.rs::function::f"]
    );
}

#[test]
fn rust_impl_blocks_of_a_type_share_its_members() {
    let graph = graph_of(&[(
        "m.rs",
        "struct Cart<T>(T);\nimpl<T> Cart<T> {\n    fn a(&self) {}\n}\nimpl std::fmt::Display for Cart<u8> {\n    fn fmt(&self) {\n        self.a();\n        Self::a(self);\n    }\n}\nimpl Cart<u8> {\n    fn b(&self) { self.a() }\n}\n",
    )]);
    assert_eq!(
        dependents(&graph, &id_of(&graph, "a")),
        [
            "m.rs::impl::std::fmt::Display for Cart<u8>::fmt",
            "m.rs::impl::Cart<u8>::b"
        ]
    );
}

#[test]
fn a_rust_inherent_impl_in_a_sibling_module_holds_the_types_members() {
    let graph = graph_of(&[
        ("Cargo.toml", "[package]\nname = \"app\"\n"),
        (
            "src/lib.rs",
            "mod cart;\nmod imported;\nmod spelled;\nuse cart::Cart;\nfn f(cart: &Cart) { cart.total(); Cart::new(); }\n",
        ),
        ("src/cart.rs", "pub struct Cart;\n"),
        (
            "src/imported.rs",
            "use crate::cart::Cart as Basket;\nimpl Basket {\n    pub fn total(&self) {}\n    fn g(&self) { self.total() }\n}\n",
        ),
        (
            "src/spelled.rs",
            "impl crate::cart::Cart {\n    pub fn new() -> Self { Self }\n    fn h() { Self::new(); }\n}\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/imported.rs::impl::Basket::total"),
        [
            "src/imported.rs::impl::Basket::g",
            "src/lib.rs::function::f"
        ]
    );
    assert_eq!(
        dependents(&graph, "src/spelled.rs::impl::crate::cart::Cart::new"),
        [
            "src/lib.rs::function::f",
            "src/spelled.rs::impl::crate::cart::Cart::h"
        ]
    );
}

#[test]
fn a_rust_trait_impl_in_a_sibling_module_gives_the_type_the_traits_methods() {
    let graph = graph_of(&[
        ("Cargo.toml", "[package]\nname = \"app\"\n"),
        (
            "src/lib.rs",
            "mod a;\nmod b;\nmod plugin;\nuse a::A;\nfn call(a: &A) { a.run(); a.skip(); }\n",
        ),
        (
            "src/plugin.rs",
            "pub trait Plugin { fn run(&self); fn skip(&self) {} }\n",
        ),
        ("src/a.rs", "pub struct A;\n"),
        (
            "src/b.rs",
            "use crate::a::A;\nuse crate::plugin::Plugin;\nimpl Plugin for A { fn run(&self) {} }\n",
        ),
    ]);
    assert!(calls(&graph, "src/b.rs::impl::Plugin for A::run", "call"));
    assert!(calls(&graph, "src/plugin.rs::trait::Plugin::skip", "call"));
}

#[test]
fn a_rust_impl_of_a_type_its_file_declares_is_not_taken_by_an_inline_modules_import() {
    let graph = graph_of(&[
        ("Cargo.toml", "[package]\nname = \"app\"\n"),
        (
            "src/lib.rs",
            "mod cart;\nmod other;\nuse cart::Cart;\nfn f(cart: &Cart) { cart.total(); }\n",
        ),
        ("src/other.rs", "pub struct Cart;\n"),
        (
            "src/cart.rs",
            "pub struct Cart;\nimpl Cart { pub fn total(&self) {} }\nmod tests { use crate::other::Cart; }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/cart.rs::impl::Cart::total"),
        ["src/lib.rs::function::f"]
    );
}

#[test]
fn a_rust_impl_of_super_in_an_inline_module_is_of_the_files_type() {
    let graph = graph_of(&[
        ("Cargo.toml", "[package]\nname = \"app\"\n"),
        (
            "src/lib.rs",
            "mod cart;\npub struct Cart;\nfn f(cart: &Cart) { cart.total(); }\n",
        ),
        (
            "src/cart.rs",
            "pub struct Cart;\nmod tests { impl super::Cart { pub fn total(&self) {} } }\n",
        ),
    ]);
    assert!(dependents(&graph, "src/cart.rs::module::tests::super::Cart::total").is_empty());
}

#[test]
fn a_rust_path_below_an_imported_module_goes_through_its_child_modules() {
    let graph = graph_of(&[
        ("Cargo.toml", "[package]\nname = \"app\"\n"),
        ("src/lib.rs", "mod shop;\nmod checkout;\nmod user;\n"),
        ("src/shop.rs", "pub mod cart;\n"),
        ("src/shop/cart.rs", "pub struct Cart;\n"),
        (
            "src/checkout.rs",
            "use crate::shop;\nimpl shop::cart::Cart { pub fn total(&self) {} }\n",
        ),
        (
            "src/user.rs",
            "use crate::shop;\nfn f(cart: &shop::cart::Cart) { cart.total(); }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/checkout.rs::impl::shop::cart::Cart::total"),
        ["src/user.rs::function::f"]
    );
}

#[test]
fn a_rust_parameter_type_spelled_as_a_module_path_resolves() {
    let graph = graph_of(&[
        ("Cargo.toml", "[package]\nname = \"app\"\n"),
        ("src/lib.rs", "mod cart;\nmod user;\n"),
        (
            "src/cart.rs",
            "pub struct Cart;\nimpl Cart { pub fn total(&self) {} }\n",
        ),
        (
            "src/user.rs",
            "fn f(cart: &crate::cart::Cart) { cart.total(); }\nfn g(cart: &app::cart::Cart) { cart.total(); }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/cart.rs::impl::Cart::total"),
        ["src/user.rs::function::f", "src/user.rs::function::g"]
    );
}

#[test]
fn a_rust_type_brought_in_by_a_private_glob_resolves() {
    let graph = graph_of(&[
        ("Cargo.toml", "[package]\nname = \"app\"\n"),
        ("src/lib.rs", "mod cart;\nmod checkout;\nmod user;\n"),
        ("src/cart.rs", "pub struct Cart;\n"),
        (
            "src/checkout.rs",
            "use crate::cart::*;\nimpl Cart { pub fn total(&self) {} }\n",
        ),
        (
            "src/user.rs",
            "use crate::{cart::*};\nfn f(cart: &Cart) { cart.total(); }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/checkout.rs::impl::Cart::total"),
        ["src/user.rs::function::f"]
    );
}

#[test]
fn a_rust_use_in_an_inline_module_holds_only_in_that_module() {
    let graph = graph_of(&[
        ("Cargo.toml", "[package]\nname = \"app\"\n"),
        ("src/lib.rs", "mod a;\nmod cart;\nmod other;\n"),
        ("src/other.rs", "pub fn helper() {}\n"),
        (
            "src/cart.rs",
            "pub struct Cart;\nimpl Cart { pub fn total(&self) {} }\n",
        ),
        (
            "src/a.rs",
            "fn f(cart: &Cart) { helper(); cart.total(); }\nmod tests {\n    use crate::other::helper;\n    use crate::cart::*;\n    fn t(cart: &Cart) { helper(); cart.total(); }\n}\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/other.rs::function::helper"),
        ["src/a.rs::module::tests::t"]
    );
    assert_eq!(
        dependents(&graph, "src/cart.rs::impl::Cart::total"),
        ["src/a.rs::module::tests::t"]
    );
}

/// The uses of `id` in a crate `app` of the modules `src/lib.rs` and
/// `src/user.rs`, which uses the crate `rules`.
fn uses_with_inline_modules(lib: &str, user: &str, id: &str) -> Vec<String> {
    let graph = graph_of(&[
        ("rules/Cargo.toml", "[package]\nname = \"rules\"\n"),
        (
            "rules/src/lib.rs",
            "pub struct Table;\nimpl Table { pub fn put(&self) {} }\npub fn make() {}\n",
        ),
        ("Cargo.toml", "[package]\nname = \"app\"\n"),
        ("src/lib.rs", lib),
        ("src/user.rs", user),
        ("src/outer/inner.rs", "pub struct Chair;\n"),
    ]);
    assert!(graph.entity(id).is_some(), "no entity {id}");
    dependents(&graph, id)
}

#[test]
fn a_rust_inline_module_that_takes_all_of_its_file_sees_what_is_private() {
    for (lib, id) in [
        (
            "fn build() {}\nmod tests { use super::*; fn t() { build(); } }\n",
            "src/lib.rs::function::build",
        ),
        (
            "mod user;\nuse user::build;\nmod tests { use super::*; fn t() { build(); } }\n",
            "src/user.rs::function::build",
        ),
        (
            "mod user;\nuse user::*;\nmod tests { use super::*; fn t() { build(); } }\n",
            "src/user.rs::function::build",
        ),
        (
            "mod user;\nmod tests { use super::*; fn t() { user::build(); } }\n",
            "src/user.rs::function::build",
        ),
        (
            "mod user;\nmod tests { use super::user::build; fn t() { build(); } }\n",
            "src/user.rs::function::build",
        ),
    ] {
        assert_eq!(
            uses_with_inline_modules(lib, "pub fn build() {}\n", id),
            ["src/lib.rs::module::tests::t"],
            "{lib}"
        );
    }
}

#[test]
fn a_rust_path_leaves_an_inline_module_through_super() {
    for lib in [
        "mod user;\npub struct Chair;\n",
        "mod user;\npub mod real { pub struct Chair; }\npub use real::Chair;\n",
    ] {
        for user in [
            "mod tests { use super::super::Chair; struct Uses(Chair); }\n",
            "mod tests { struct Uses(super::super::Chair); }\n",
            "mod tests { mod deep { use super::super::super::*; } use super::super::*; struct Uses(Chair); }\n",
        ] {
            let id = if lib.contains("real") {
                "src/lib.rs::module::real::Chair"
            } else {
                "src/lib.rs::struct::Chair"
            };
            assert_eq!(
                uses_with_inline_modules(lib, user, id),
                ["src/user.rs::module::tests::Uses"],
                "{lib}{user}"
            );
        }
    }
}

#[test]
fn a_rust_type_alias_in_an_inline_module_can_name_what_the_file_does() {
    for lib in [
        "struct Table;\nimpl Table { fn put(&self) {} }\nmod tests { use super::*; type Desk = Table; fn f(desk: &Desk) { desk.put(); } }\n",
        "use rules::Table;\nmod tests { use super::*; type Desk = Table; fn f(desk: &Desk) { desk.put(); } }\n",
    ] {
        let id = if lib.starts_with("use") {
            "rules/src/lib.rs::impl::Table::put"
        } else {
            "src/lib.rs::impl::Table::put"
        };
        assert_eq!(
            uses_with_inline_modules(lib, "", id),
            ["src/lib.rs::module::tests::f"],
            "{lib}"
        );
    }
}

#[test]
fn a_rust_impl_of_another_crates_type_holds_in_the_inline_modules_of_its_file() {
    let lib = "impl Priced for String { fn price() {} }\nmod tests { use super::*; fn t() { String::price(); } }\n";
    assert_eq!(
        uses_with_inline_modules(lib, "", "src/lib.rs::impl::Priced for String::price"),
        ["src/lib.rs::module::tests::t"]
    );
}

#[test]
fn rust_modules_of_one_name_that_cfg_picks_between_are_all_found() {
    let stub = "#[cfg(windows)]\npub mod inner { pub struct Stub; }\n";
    // The module of the file is declared in a macro.
    let lib = format!(
        "mod user;\nmod outer {{ cfg_if! {{ if #[cfg(unix)] {{ pub mod inner; }} }}\n{stub} }}\n"
    );
    assert_eq!(
        uses_with_inline_modules(
            &lib,
            "struct Uses(crate::outer::inner::Chair);\n",
            "src/outer/inner.rs::struct::Chair"
        ),
        ["src/user.rs::struct::Uses"]
    );
    let lib = "mod user;\n#[cfg(unix)]\nmod imp { pub fn build() {} }\n#[cfg(windows)]\nmod imp { pub fn build() {} }\n";
    for id in [
        "src/lib.rs::module::imp#1::build",
        "src/lib.rs::module::imp#2::build",
    ] {
        assert_eq!(
            uses_with_inline_modules(lib, "fn f() { crate::imp::build(); }\n", id),
            ["src/user.rs::function::f"],
            "{id}"
        );
    }
}

#[test]
fn a_rust_inline_module_is_found_in_a_file_of_no_crate() {
    for path in ["prices", "self::prices"] {
        let source =
            format!("pub mod prices {{ pub fn total() {{}} }}\nfn f() {{ {path}::total(); }}\n");
        let graph = graph_of(&[("cart.rs", &source)]);
        assert_eq!(
            dependents(&graph, "cart.rs::module::prices::total"),
            ["cart.rs::function::f"],
            "{path}"
        );
    }
}

#[test]
fn what_a_rust_module_imports_for_itself_is_seen_in_the_modules_inside_it() {
    for (lib, user) in [
        (
            "mod user;\nuse rules::make;\n",
            "use super::*;\nfn f() { make(); }\n",
        ),
        (
            "mod user;\nuse rules::*;\n",
            "use super::*;\nfn f() { make(); }\n",
        ),
        (
            "mod user;\nuse rules::make;\n",
            "fn f() { super::make(); }\n",
        ),
        (
            "mod user;\nuse rules::make;\n",
            "use crate::make;\nfn f() { make(); }\n",
        ),
        (
            "mod user;\nuse rules as all;\n",
            "use super::*;\nfn f() { all::make(); }\n",
        ),
        (
            "mod user;\nuse rules as all;\n",
            "fn f() { super::all::make(); }\n",
        ),
    ] {
        assert_eq!(
            uses_with_inline_modules(lib, user, "rules/src/lib.rs::function::make"),
            ["src/user.rs::function::f"],
            "{lib}{user}"
        );
    }
    // A module beside it does not see it.
    assert!(
        uses_with_inline_modules(
            "mod user;\nmod real { use rules::make; }\n",
            "fn f() { crate::real::make(); }\n",
            "rules/src/lib.rs::function::make"
        )
        .is_empty()
    );
}

#[test]
fn a_rust_impl_does_not_hide_the_type_its_file_imports() {
    let lib = "use rules::Table;\nimpl Table { fn take(&self) {} }\nmod tests { use super::*; struct Uses(Table); }\n";
    assert!(
        uses_with_inline_modules(lib, "", "rules/src/lib.rs::struct::Table")
            .contains(&"src/lib.rs::module::tests::Uses".to_owned())
    );
}

#[test]
fn a_rust_path_through_an_imported_module_uses_the_type_in_it() {
    for user in [
        "use super::*;\nfn f() { all::Table::new(); }\n",
        "use rules as all;\nfn f() { all::Table::new(); }\n",
    ] {
        assert!(
            uses_with_inline_modules(
                "mod user;\nuse rules as all;\n",
                user,
                "rules/src/lib.rs::struct::Table"
            )
            .contains(&"src/user.rs::function::f".to_owned()),
            "{user}"
        );
    }
}

#[test]
fn a_use_of_a_rust_type_alias_is_of_the_alias() {
    let lib = "mod user;\npub type Desk = rules::Table;\nmod tests { use super::*; fn f(desk: &Desk) { desk.put(); } }\n";
    let user = "use crate::Desk;\nfn g(desk: &Desk) { desk.put(); }\n";
    for id in [
        "src/lib.rs::type::Desk",
        "rules/src/lib.rs::impl::Table::put",
    ] {
        assert_eq!(
            uses_with_inline_modules(lib, user, id),
            ["src/lib.rs::module::tests::f", "src/user.rs::function::g"],
            "{id}"
        );
    }
}

#[test]
fn a_rust_receiver_in_a_macro_can_be_a_path() {
    for value in [
        "super::SIZES.len()",
        "crate::SIZES.len()",
        "$crate::SIZES.len()",
    ] {
        let lib = format!(
            "static SIZES: &[u8] = &[];\nmod tests {{ fn t() {{ assert!({value} == 0); }} }}\n"
        );
        assert_eq!(
            uses_with_inline_modules(&lib, "", "src/lib.rs::static::SIZES"),
            ["src/lib.rs::module::tests::t"],
            "{value}"
        );
    }
}

#[test]
fn a_rust_type_in_a_function_can_use_what_that_imports() {
    let lib = "mod user;\nfn f() {\n    use rules::Table;\n    struct Uses { table: Table }\n    impl Uses { fn g(&self) { self.table.put(); } }\n}\n";
    assert_eq!(
        uses_with_inline_modules(lib, "", "rules/src/lib.rs::impl::Table::put"),
        ["src/lib.rs::function::f::Uses#2::g"]
    );
}

#[test]
fn a_crate_of_a_rust_file_without_a_known_root_is_that_file() {
    let graph = graph_of(&[
        ("Cargo.toml", "[package]\nname = \"app\"\n"),
        (
            "src/app.rs",
            "mod real { pub fn build() {} }\nmod tests { use crate::real::build; fn t() { build(); } }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/app.rs::module::real::build"),
        ["src/app.rs::module::tests::t"]
    );
}

#[test]
fn a_rust_path_through_a_crate_is_not_taken_by_an_imported_function_of_its_name() {
    let lib = "mod user;\nuse user::rules;\nmod tests { use super::*; fn f() { rules::Table::new(); } }\n";
    assert!(
        uses_with_inline_modules(
            lib,
            "pub fn rules() {}\n",
            "rules/src/lib.rs::struct::Table"
        )
        .contains(&"src/lib.rs::module::tests::f".to_owned())
    );
}

#[test]
fn a_rust_import_of_another_crate_hides_what_a_glob_brings_in() {
    for lib in [
        "mod user;\nuse user::*;\nuse std::fmt::Table;\nfn f(table: &Table) {}\n",
        "mod user;\nuse user::*;\nuse std::fmt::Table;\nmod tests { use super::*; fn f(table: &Table) {} }\n",
    ] {
        assert_eq!(
            uses_with_inline_modules(lib, "pub struct Table;\n", "src/user.rs::struct::Table"),
            [""; 0],
            "{lib}"
        );
    }
}

#[test]
fn an_underscore_in_rust_is_no_use_of_what_is_imported_as_one() {
    let lib = "mod user;\nuse user::Trait as _;\nfn f() { let all: Vec<_> = go(); }\nmod tests { use super::*; fn g() { let all: Vec<_> = go(); } }\n";
    assert_eq!(
        uses_with_inline_modules(lib, "pub trait Trait {}\n", "src/user.rs::trait::Trait"),
        [""; 0]
    );
}

#[test]
fn a_rust_type_alias_is_the_one_used_through_a_re_export() {
    let user = "pub type Desk = rules::Table;\n";
    for exported in ["pub use user::*;", "pub use user::Desk;"] {
        let lib = format!(
            "mod user;\n{exported}\nmod tests {{ use crate::Desk; fn f(desk: &Desk) {{ desk.put(); }} }}\n"
        );
        for id in [
            "src/user.rs::type::Desk",
            "rules/src/lib.rs::impl::Table::put",
        ] {
            assert_eq!(
                uses_with_inline_modules(&lib, user, id),
                ["src/lib.rs::module::tests::f"],
                "{exported} {id}"
            );
        }
    }
}

#[test]
fn a_rust_re_export_wins_over_the_stub_that_replaces_it_elsewhere() {
    let lib = "mod user;\n#[cfg(unix)]\npub use user::warn;\n#[cfg(not(unix))]\npub fn warn() {}\nmod tests { fn f() { crate::warn(); } }\n";
    assert_eq!(
        uses_with_inline_modules(lib, "pub fn warn() {}\n", "src/user.rs::function::warn"),
        ["src/lib.rs::module::tests::f"]
    );
}

#[test]
fn a_rust_glob_finds_the_type_before_an_impl_of_it() {
    let lib = "mod user;\npub use user::*;\npub use rules::*;\nmod tests { use crate::Table; fn f(table: &Table) { table.put(); } }\n";
    let user = "use crate::Table;\nimpl Table { fn take(&self) {} }\n";
    assert_eq!(
        uses_with_inline_modules(lib, user, "rules/src/lib.rs::struct::Table"),
        [
            "rules/src/lib.rs::impl::Table",
            "src/lib.rs::module::tests::f",
            "src/user.rs::impl::Table",
        ]
    );
}

#[test]
fn a_rust_module_does_not_hide_the_function_of_its_name_that_is_re_exported() {
    assert_eq!(
        uses_with_inline_modules(
            "pub mod user;\npub use user::user;\nmod tests { use super::user; fn f() { user(); } }\n",
            "pub fn user() {}\n",
            "src/user.rs::function::user"
        ),
        ["src/lib.rs::module::tests::f"]
    );
}

#[test]
fn a_rust_function_a_glob_brings_in_is_not_hidden_by_a_module_of_its_name() {
    assert_eq!(
        uses_with_inline_modules(
            "mod user;\nuse rules as build;\nfn build() {}\n",
            "use super::*;\nfn f() { build(); }\n",
            "src/lib.rs::function::build"
        ),
        ["src/user.rs::function::f"]
    );
}

#[test]
fn an_import_of_a_rust_inline_module_wins_over_a_type_of_its_file() {
    let lib = "struct Table;\nimpl Table { fn put(&self) {} }\nmod real { use rules::Table; fn f(table: &Table) { table.put(); } }\n";
    assert!(uses_with_inline_modules(lib, "", "src/lib.rs::impl::Table::put").is_empty());
    assert_eq!(
        uses_with_inline_modules(lib, "", "rules/src/lib.rs::impl::Table::put"),
        ["src/lib.rs::module::real::f"]
    );
}

#[test]
fn a_path_through_a_rust_inline_module_uses_the_module() {
    for user in [
        "fn f() { crate::real::make(); }\n",
        "struct Uses(crate::real::Table);\n",
    ] {
        let lib = "mod user;\npub mod real { pub use rules::*; }\n";
        assert_eq!(
            uses_with_inline_modules(lib, user, "src/lib.rs::module::real").len(),
            1,
            "{user}"
        );
    }
}

#[test]
fn what_a_rust_inline_module_re_exports_is_found() {
    for (lib, user) in [
        (
            "mod user;\npub mod real { pub use rules::Table; }\n",
            "use crate::real::Table;\nstruct Uses(Table);\n",
        ),
        (
            "mod user;\npub mod real { pub use rules::*; }\n",
            "use crate::real::Table;\nstruct Uses(Table);\n",
        ),
        (
            "mod user;\npub mod real { pub use rules::*; }\n",
            "use crate::real::*;\nstruct Uses(Table);\n",
        ),
        (
            "mod user;\npub mod real { pub use rules as all; }\n",
            "use crate::real::all::Table;\nstruct Uses(Table);\n",
        ),
        (
            "mod user;\npub mod real { pub mod below { pub use rules::Table; } }\n",
            "use crate::real::below::Table;\nstruct Uses(Table);\n",
        ),
        (
            "mod user;\npub mod real { pub use rules::Table; }\n",
            "struct Uses(crate::real::Table);\n",
        ),
        (
            "mod user;\npub mod real { pub use rules::Table; }\npub use real::Table;\n",
            "use crate::Table;\nstruct Uses(Table);\n",
        ),
    ] {
        assert!(
            uses_with_inline_modules(lib, user, "rules/src/lib.rs::struct::Table")
                .contains(&"src/user.rs::struct::Uses".to_owned()),
            "{lib}{user}"
        );
    }
    for (lib, user, id) in [
        (
            "mod user;\npub mod real { pub use rules::Table; }\n",
            "use crate::real::Table;\nfn f(table: &Table) { table.put(); }\n",
            "rules/src/lib.rs::impl::Table::put",
        ),
        (
            "mod user;\npub mod real { pub type Desk = rules::Table; }\n",
            "fn f(desk: &crate::real::Desk) { desk.put(); }\n",
            "rules/src/lib.rs::impl::Table::put",
        ),
        (
            "mod user;\npub mod real { pub use rules::make; }\n",
            "fn f() { crate::real::make(); }\n",
            "rules/src/lib.rs::function::make",
        ),
    ] {
        assert_eq!(
            uses_with_inline_modules(lib, user, id),
            ["src/user.rs::function::f"],
            "{lib}{user}"
        );
    }
}

#[test]
fn what_a_rust_inline_module_declares_is_found_from_outside() {
    for (lib, user, id, used_by) in [
        (
            "mod user;\npub mod real { pub struct Chair; }\n",
            "use crate::real::Chair;\nstruct Uses(Chair);\n",
            "src/lib.rs::module::real::Chair",
            "src/user.rs::struct::Uses",
        ),
        (
            "mod user;\npub mod real { pub struct Chair; }\n",
            "use crate::real::*;\nstruct Uses(Chair);\n",
            "src/lib.rs::module::real::Chair",
            "src/user.rs::struct::Uses",
        ),
        (
            "mod user;\npub mod real { pub struct Chair; }\n",
            "struct Uses(crate::real::Chair);\n",
            "src/lib.rs::module::real::Chair",
            "src/user.rs::struct::Uses",
        ),
        (
            "mod user;\npub mod real { pub fn build() {} }\n",
            "use crate::real;\nfn f() { real::build(); }\n",
            "src/lib.rs::module::real::build",
            "src/user.rs::function::f",
        ),
        (
            "mod user;\nmod real { pub fn build() {} }\npub use real::build;\n",
            "use crate::build;\nfn f() { build(); }\n",
            "src/lib.rs::module::real::build",
            "src/user.rs::function::f",
        ),
        (
            "mod user;\nmod outer { pub mod inner; }\n",
            "use crate::outer::inner::Chair;\nstruct Uses(Chair);\n",
            "src/outer/inner.rs::struct::Chair",
            "src/user.rs::struct::Uses",
        ),
        (
            "mod real { pub fn build() {} }\nmod other { use super::real::build; fn f() { build(); } }\n",
            "",
            "src/lib.rs::module::real::build",
            "src/lib.rs::module::other::f",
        ),
        (
            "mod user;\npub mod real { pub struct Chair; impl Chair { pub fn sit(&self) {} } }\n",
            "use crate::real::Chair;\nfn f(chair: &Chair) { chair.sit(); }\n",
            "src/lib.rs::module::real::Chair#2::sit",
            "src/user.rs::function::f",
        ),
    ] {
        assert_eq!(
            uses_with_inline_modules(lib, user, id),
            [used_by],
            "{lib}{user}"
        );
    }
}

#[test]
fn a_rust_inline_module_does_not_see_the_names_of_its_file() {
    for (lib, user, id) in [
        (
            "fn make() {}\nmod real { use rules::*; fn f() { make(); } }\n",
            "",
            "src/lib.rs::function::make",
        ),
        (
            "mod user;\nuse user::make;\nmod real { use rules::*; fn f() { make(); } }\n",
            "pub fn make() {}\n",
            "src/user.rs::function::make",
        ),
    ] {
        assert!(uses_with_inline_modules(lib, user, id).is_empty(), "{lib}");
    }
}

#[test]
fn rust_types_of_one_name_in_the_inline_modules_of_a_file_are_apart() {
    const CHAIR: &str = "pub struct Chair; impl Chair { pub fn sit(&self) {} }";
    let lib = format!(
        "mod user;\n{CHAIR}\npub mod a {{ {CHAIR} fn f(chair: &Chair) {{ chair.sit(); }} }}\npub mod b {{ {CHAIR} }}\n"
    );
    let user = "use crate::b::Chair;\nfn g(chair: &Chair) { chair.sit(); }\n";
    for (id, used_by) in [
        ("src/lib.rs::impl::Chair::sit", None),
        (
            "src/lib.rs::module::a::Chair#2::sit",
            Some("src/lib.rs::module::a::f"),
        ),
        (
            "src/lib.rs::module::b::Chair#2::sit",
            Some("src/user.rs::function::g"),
        ),
    ] {
        assert_eq!(
            uses_with_inline_modules(&lib, user, id),
            Vec::from_iter(used_by),
            "{id}"
        );
    }
}

#[test]
fn a_rust_private_glob_holds_only_where_it_is_written() {
    let graph = graph_of(&[
        ("Cargo.toml", "[package]\nname = \"app\"\n"),
        (
            "src/lib.rs",
            "mod cart;\nmod checkout;\nmod shop;\nmod user;\n",
        ),
        (
            "src/cart.rs",
            "pub struct Cart;\nimpl Cart { pub fn total(&self) {} }\n",
        ),
        (
            "src/checkout.rs",
            "use crate::cart::*;\nfn g(cart: &Cart) { cart.total(); }\n",
        ),
        (
            "src/user.rs",
            "use crate::checkout::Cart;\nfn h(cart: &Cart) { cart.total(); }\n",
        ),
        (
            "src/shop.rs",
            "fn k() { use crate::cart::*; }\nfn m(cart: &Cart) { cart.total(); }\nfn n() { use crate::cart::*; Cart::total(&Cart); }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/cart.rs::impl::Cart::total"),
        ["src/checkout.rs::function::g", "src/shop.rs::function::n"]
    );
}

#[test]
fn a_rust_path_through_an_imported_module_is_not_taken_by_its_mod_item() {
    let graph = graph_of(&[
        ("Cargo.toml", "[package]\nname = \"app\"\n"),
        ("src/lib.rs", "mod cart;\nmod user;\n"),
        (
            "src/cart.rs",
            "pub struct Cart;\nimpl Cart { pub fn total(&self) {} pub fn new() {} }\n",
        ),
        (
            "src/user.rs",
            "use crate::cart;\nfn f(cart: &cart::Cart) { cart.total(); }\nfn g() { cart::Cart::new(); }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/cart.rs::impl::Cart::total"),
        ["src/user.rs::function::f"]
    );
    assert_eq!(
        dependents(&graph, "src/cart.rs::impl::Cart::new"),
        ["src/user.rs::function::g"]
    );
}

#[test]
fn a_rust_path_through_a_glob_goes_into_a_child_module_it_offers() {
    let graph = graph_of(&[
        ("Cargo.toml", "[package]\nname = \"app\"\n"),
        ("src/lib.rs", "mod shop;\nmod user;\n"),
        ("src/shop.rs", "pub mod cart;\n"),
        (
            "src/shop/cart.rs",
            "pub struct Cart;\nimpl Cart { pub fn total(&self) {} }\n",
        ),
        (
            "src/user.rs",
            "use crate::shop::*;\nfn f(cart: &cart::Cart) { cart.total(); }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/shop/cart.rs::impl::Cart::total"),
        ["src/user.rs::function::f"]
    );
}

#[test]
fn a_rust_glob_in_a_function_shadows_one_of_the_whole_file() {
    let graph = graph_of(&[
        ("Cargo.toml", "[package]\nname = \"app\"\n"),
        ("src/lib.rs", "mod a;\nmod b;\nmod user;\n"),
        (
            "src/a.rs",
            "pub struct Cart;\nimpl Cart { pub fn total(&self) {} }\n",
        ),
        (
            "src/b.rs",
            "pub struct Cart;\nimpl Cart { pub fn total(&self) {} }\n",
        ),
        (
            "src/user.rs",
            "use crate::a::*;\nfn f() { use crate::b::*; Cart::total(&Cart); }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/b.rs::impl::Cart::total"),
        ["src/user.rs::function::f"]
    );
    assert_eq!(
        dependents(&graph, "src/a.rs::impl::Cart::total"),
        Vec::<String>::new()
    );
}

#[test]
fn a_rust_glob_in_braces_takes_the_module_before_them() {
    let graph = graph_of(&[
        ("Cargo.toml", "[package]\nname = \"app\"\n"),
        ("src/lib.rs", "mod cart;\nmod user;\n"),
        (
            "src/cart.rs",
            "pub struct Cart;\nimpl Cart { pub fn total(&self) {} }\n",
        ),
        (
            "src/user.rs",
            "use crate::cart::{*};\nfn f(cart: &Cart) { cart.total(); }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/cart.rs::impl::Cart::total"),
        ["src/user.rs::function::f"]
    );
}

#[test]
fn a_rust_impl_in_an_inline_module_is_of_the_type_it_imports_there() {
    let graph = graph_of(&[
        ("Cargo.toml", "[package]\nname = \"app\"\n"),
        ("src/lib.rs", "mod a;\nmod user;\n"),
        ("src/a.rs", "pub struct Cart;\n"),
        (
            "src/user.rs",
            "pub struct Cart;\nmod tests {\n    use crate::a::Cart;\n    impl Cart { pub fn total(&self) {} }\n}\nfn f(cart: &crate::a::Cart) { cart.total(); }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/user.rs::module::tests::Cart::total"),
        ["src/user.rs::function::f"]
    );
}

#[test]
fn a_rust_type_path_in_an_inline_module_starts_at_that_module() {
    let graph = graph_of(&[
        ("Cargo.toml", "[package]\nname = \"app\"\n"),
        (
            "src/lib.rs",
            "mod cart;\npub struct Cart;\nimpl Cart { pub fn total(&self) {} }\n",
        ),
        (
            "src/cart.rs",
            "pub struct Cart;\nimpl Cart { pub fn total(&self) {} }\nmod tests {\n    struct Line { cart: super::Cart }\n    fn t(cart: &super::Cart) { cart.total(); }\n    fn u(line: Line) { line.cart.total(); }\n}\n",
        ),
    ]);
    assert!(dependents(&graph, "src/lib.rs::impl::Cart::total").is_empty());
    assert_eq!(
        dependents(&graph, "src/cart.rs::impl::Cart::total"),
        [
            "src/cart.rs::module::tests::t",
            "src/cart.rs::module::tests::u"
        ]
    );
}

#[test]
fn a_rust_call_path_in_an_inline_module_starts_at_that_module() {
    let graph = graph_of(&[
        ("Cargo.toml", "[package]\nname = \"app\"\n"),
        ("src/lib.rs", "mod cart;\npub fn helper() {}\n"),
        (
            "src/cart.rs",
            "pub fn helper() {}\nmod tests {\n    fn t() { super::helper(); }\n}\n",
        ),
    ]);
    assert!(dependents(&graph, "src/lib.rs::function::helper").is_empty());
    assert_eq!(
        dependents(&graph, "src/cart.rs::function::helper"),
        ["src/cart.rs::module::tests::t"]
    );
}

#[test]
fn a_rust_bare_name_brought_in_by_a_glob_resolves() {
    let graph = graph_of(&[
        ("Cargo.toml", "[package]\nname = \"app\"\n"),
        ("src/lib.rs", "mod a;\nmod user;\n"),
        ("src/a.rs", "pub fn helper() {}\n"),
        ("src/user.rs", "use crate::a::*;\nfn f() { helper(); }\n"),
    ]);
    assert_eq!(
        dependents(&graph, "src/a.rs::function::helper"),
        ["src/user.rs::function::f"]
    );
}

#[test]
fn rust_super_and_self_imports_start_at_the_module_of_the_file() {
    let graph = graph_of(&[
        ("src/lib.rs", "mod a;\nmod b;\n"),
        (
            "src/a.rs",
            "use self::d::h;\npub fn f() {}\npub fn g() {}\nfn w() { h() }\nmod tests {\n    use super::g;\n    fn t() { g() }\n}\n",
        ),
        (
            "src/a/c.rs",
            "use super::f;\nuse super::d::h;\nfn u() { f(); h() }\n",
        ),
        ("src/a/d.rs", "pub fn h() {}\n"),
        ("src/b.rs", "use super::a::f;\nfn v() { f() }\n"),
    ]);
    assert_eq!(
        dependents(&graph, "src/a.rs::function::f"),
        ["src/a/c.rs::function::u", "src/b.rs::function::v"]
    );
    assert_eq!(
        dependents(&graph, "src/a.rs::function::g"),
        ["src/a.rs::module::tests::t"]
    );
    assert_eq!(
        dependents(&graph, "src/a/d.rs::function::h"),
        ["src/a.rs::function::w", "src/a/c.rs::function::u"]
    );
}

#[test]
fn a_rust_crate_is_named_by_its_package_and_rooted_at_its_lib_path() {
    let graph = graph_of(&[
        (
            "Cargo.toml",
            "[package]\nname = \"my-shop\"\n\n[lib]\npath = \"src/root.rs\"\n",
        ),
        ("src/root.rs", "pub mod cart;\n"),
        ("src/cart.rs", "pub fn price() {}\n"),
        (
            "tests/t.rs",
            "use my_shop::cart::price;\nfn t() { price() }\n",
        ),
        (
            "src/other.rs",
            "use serde::cart::price;\nfn o() { price() }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/cart.rs::function::price"),
        ["tests/t.rs::function::t"]
    );
}

#[test]
fn rust_macro_arguments_are_uses_and_locals_are_not() {
    let graph = graph_of(&[(
        "m.rs",
        "fn price() {}\nfn a() { println!(\"{}\", price()); }\nfn b(price: i32) { let _ = price; }\nfn c() {\n    let price = || 1;\n    price();\n}\n",
    )]);
    assert_eq!(
        dependents(&graph, "m.rs::function::price"),
        ["m.rs::function::a"]
    );
}

#[test]
fn a_rust_use_binds_a_module_only_when_the_whole_path_is_one() {
    let graph = graph_of(&[
        (
            "src/lib.rs",
            "mod cart;\nuse cart::Cart;\nuse cart::sub::thing;\nfn f() { Cart::new() }\nfn g() { thing() }\n",
        ),
        (
            "src/cart.rs",
            "pub mod sub;\npub struct Cart;\nimpl Cart {\n    pub fn new() {}\n}\n",
        ),
        ("src/cart/sub.rs", "pub fn thing() {}\n"),
    ]);
    assert_eq!(
        dependents(&graph, "src/cart.rs::impl::Cart::new"),
        ["src/lib.rs::function::f"]
    );
    assert_eq!(
        dependents(&graph, "src/cart/sub.rs::function::thing"),
        ["src/lib.rs::function::g"]
    );
}

#[test]
fn a_rust_path_is_not_a_local() {
    let graph = graph_of(&[
        ("src/lib.rs", "mod cart;\n"),
        ("src/cart.rs", "pub fn price() {}\n"),
        (
            "src/checkout.rs",
            "use crate::cart;\nfn f() {\n    let cart = cart::price();\n}\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/cart.rs::function::price"),
        ["src/checkout.rs::function::f"]
    );
}

#[test]
fn every_rust_binary_test_and_example_is_a_crate_root_of_its_own() {
    let graph = graph_of(&[
        ("Cargo.toml", "[package]\nname = \"shop\"\n"),
        ("src/lib.rs", "pub mod cart;\n"),
        ("src/cart.rs", "pub fn price() {}\n"),
        (
            "src/main.rs",
            "mod util;\nuse crate::util::h;\nfn m() { h() }\n",
        ),
        ("src/util.rs", "pub fn h() {}\n"),
        (
            "src/bin/tool.rs",
            "mod helper;\nuse crate::helper::g;\nuse shop::cart::price;\nfn t() { g(); price() }\n",
        ),
        ("src/bin/helper.rs", "pub fn g() {}\n"),
        (
            "examples/e.rs",
            "mod local;\nuse crate::local::k;\nfn e() { k() }\n",
        ),
        ("examples/local.rs", "pub fn k() {}\n"),
    ]);
    assert_eq!(
        dependents(&graph, "src/util.rs::function::h"),
        ["src/main.rs::function::m"]
    );
    assert_eq!(
        dependents(&graph, "src/bin/helper.rs::function::g"),
        ["src/bin/tool.rs::function::t"]
    );
    assert_eq!(
        dependents(&graph, "src/cart.rs::function::price"),
        ["src/bin/tool.rs::function::t"]
    );
    assert_eq!(
        dependents(&graph, "examples/local.rs::function::k"),
        ["examples/e.rs::function::e"]
    );
}

#[test]
fn an_impl_for_a_reference_type_is_a_member_list_of_the_type() {
    let graph = graph_of(&[(
        "m.rs",
        "struct Cart;\nimpl Cart {\n    fn a(&self) {}\n}\nimpl<'a> Show for &'a Cart {\n    fn show(&self) { self.a() }\n}\n",
    )]);
    assert_eq!(
        dependents(&graph, &id_of(&graph, "a")),
        ["m.rs::impl::Show for &'a Cart::show"]
    );
}

#[test]
fn a_go_module_path_alone_names_the_package_at_the_module_root() {
    let graph = graph_of(&[
        ("svc/go.mod", "module example.com/svc\n"),
        ("svc/root.go", "package svc\n\nfunc R() {}\n"),
        (
            "svc/app/app.go",
            "package app\n\nimport \"example.com/svc\"\n\nfunc A() { svc.R() }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "svc/root.go::function::R"),
        ["svc/app/app.go::function::A"]
    );
}

#[test]
fn a_go_package_is_the_files_of_go_in_its_directory() {
    let graph = graph_of(&[
        ("go.mod", "module example.com/shop\n"),
        ("cart/a.py", "def f(): pass\n"),
        ("cart/cart.go", "package cart\n\nfunc Price() {}\n"),
        (
            "app/app.go",
            "package app\n\nimport \"example.com/shop/cart\"\n\nfunc A() { cart.Price() }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "cart/cart.go::function::Price"),
        ["app/app.go::function::A"]
    );
}

#[test]
fn an_unaliased_go_import_is_named_by_the_package_clause() {
    let graph = graph_of(&[
        ("go.mod", "module example.com/shop\n"),
        ("cart/v2/f.go", "package cart\n\nfunc F() {}\n"),
        ("utils/u.go", "package helpers\n\nfunc G() {}\n"),
        (
            "app/app.go",
            "package app\n\nimport (\n\t\"example.com/shop/cart/v2\"\n\t\"example.com/shop/utils\"\n)\n\nfunc A() {\n\tcart.F()\n\thelpers.G()\n}\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "cart/v2/f.go::function::F"),
        ["app/app.go::function::A"]
    );
    assert_eq!(
        dependents(&graph, "utils/u.go::function::G"),
        ["app/app.go::function::A"]
    );
}

#[test]
fn a_python_annotation_in_a_nested_function_does_not_type_the_outer_name() {
    let graph = graph_of(&[(
        "a.py",
        "class Cart:\n    def total(self): pass\n\ndef f(x):\n    def g(x: Cart): pass\n    x.total()\n",
    )]);
    assert!(dependents(&graph, "a.py::class::Cart::total").is_empty());
}

#[test]
fn a_python_from_import_binds_the_symbol_before_a_submodule_of_its_name() {
    let graph = graph_of(&[
        ("pkg/__init__.py", "def name(): pass\n"),
        ("pkg/name.py", "def other(): pass\n"),
        ("use.py", "from pkg import name\n\ndef f():\n    name()\n"),
    ]);
    assert_eq!(
        dependents(&graph, "pkg/__init__.py::function::name"),
        ["use.py::function::f"]
    );
}

fn id_of(graph: &Graph, name: &str) -> String {
    graph
        .entities()
        .iter()
        .find(|node| node.name == name)
        .map_or_default(|node| node.id.clone())
}

#[test]
fn a_use_after_a_receiver_function_nested_in_a_function_is_still_the_functions() {
    let graph = graph_of(&[(
        "m.lua",
        "local function helper() end\nlocal function setup()\n  function M.x() end\n  helper()\nend\n",
    )]);
    assert_eq!(
        dependents(&graph, "m.lua::function::helper"),
        ["m.lua::function::setup"]
    );
}

#[test]
fn a_module_suffix_binds_only_when_one_file_matches() {
    let used = "import config\ndef f():\n    config.x()\n";
    let ambiguous = graph_of(&[
        ("a/config.py", "def x(): pass\n"),
        ("b/config.py", "def x(): pass\n"),
        ("use.py", used),
    ]);
    assert!(dependents(&ambiguous, "a/config.py::function::x").is_empty());
    assert!(dependents(&ambiguous, "b/config.py::function::x").is_empty());
    let unique = graph_of(&[("src/config.py", "def x(): pass\n"), ("use.py", used)]);
    assert_eq!(
        dependents(&unique, "src/config.py::function::x"),
        ["use.py::function::f"]
    );
}

#[test]
fn a_module_beside_the_importer_wins_over_a_suffix_match() {
    let graph = graph_of(&[
        ("app/config.py", "def x(): pass\n"),
        ("lib/config.py", "def x(): pass\n"),
        ("app/main.py", "import config\ndef f():\n    config.x()\n"),
    ]);
    assert_eq!(
        dependents(&graph, "app/config.py::function::x"),
        ["app/main.py::function::f"]
    );
}

#[test]
fn python_names_bound_in_a_function_are_not_uses() {
    let graph = graph_of(&[(
        "a.py",
        "def h(): pass\ndef a():\n    h = 1\n    h()\ndef b():\n    for h in []:\n        h()\ndef c():\n    with x as h:\n        h()\ndef d():\n    try:\n        pass\n    except E as h:\n        h()\ndef e():\n    return [h() for h in []]\ndef f():\n    return lambda h: h()\ndef g(h):\n    h()\ndef k():\n    h()\n",
    )]);
    assert_eq!(
        dependents(&graph, "a.py::function::h"),
        ["a.py::function::k"]
    );
}

#[test]
fn lua_names_bound_in_a_function_are_not_uses() {
    let graph = graph_of(&[(
        "a.lua",
        "local function price() end\nlocal function a(price) price() end\nlocal function b() for price in x do price() end end\nlocal function c() local price = 1 price() end\nlocal function d() return { price = 1 } end\nlocal function e() return function(price) price() end end\nlocal function f() for price = 1, 2 do price() end end\nlocal function k() price() end\n",
    )]);
    assert_eq!(
        dependents(&graph, "a.lua::function::price"),
        ["a.lua::function::k"]
    );
}

#[test]
fn only_direct_children_are_members_of_their_owner() {
    let graph = graph_of(&[(
        "c.py",
        "class C:\n    def m(self):\n        def inner(): pass\n    def n(self):\n        self.inner()\n",
    )]);
    assert!(dependents(&graph, &id_of(&graph, "inner")).is_empty());
}

#[test]
fn a_module_qualifier_reaches_the_tables_members_not_private_functions() {
    let graph = graph_of(&[
        (
            "lua/cart.lua",
            "local M = {}\nlocal function price() end\nfunction M.total() end\nreturn M\n",
        ),
        (
            "app.lua",
            "local cart = require(\"cart\")\nlocal function f() cart.price() cart.total() end\n",
        ),
    ]);
    assert!(dependents(&graph, "lua/cart.lua::function::price").is_empty());
    assert_eq!(
        dependents(&graph, &id_of(&graph, "total")),
        ["app.lua::function::f"]
    );
}

#[test]
fn nested_owners_are_named_by_their_whole_path() {
    let python = graph_of(&[(
        "a.py",
        "class Outer:\n    class Inner:\n        def m(self): pass\n\ndef f():\n    Outer.Inner.m()\n",
    )]);
    assert_eq!(
        dependents(&python, &id_of(&python, "m")),
        ["a.py::function::f"]
    );
    let lua = graph_of(&[(
        "a.lua",
        "function M.sub.f() end\nfunction M.g() M.sub.f() end\n",
    )]);
    assert_eq!(dependents(&lua, &id_of(&lua, "f")), [id_of(&lua, "g")]);
}

#[test]
fn a_marker_must_start_a_word() {
    let graph = graph_of(&[
        ("tests/a.py", "def check():\n    submit()\n"),
        ("tests/b.py", "def check():\n    it(x)\n"),
    ]);
    let flags: Vec<_> = graph.entities().iter().map(|node| node.is_test).collect();
    assert_eq!(flags, [false, true]);
}

const CART_TS: &str = "export function price() {}\nexport class Cart {\n  total() {}\n  static make() {}\n}\nexport default class Main {}\n";

#[test]
fn typescript_named_default_and_namespace_imports_resolve_to_their_file() {
    let graph = graph_of(&[
        ("src/cart.ts", CART_TS),
        (
            "src/app.ts",
            "import { price as p } from './cart';\nimport Shop from './cart';\nimport * as cart from './cart';\nexport function a() { p() }\nexport function b() { new Shop() }\nexport function c() { cart.price() }\nexport function d() { cart.Cart.make() }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/cart.ts::function::price"),
        ["src/app.ts::function::a", "src/app.ts::function::c"]
    );
    assert_eq!(
        dependents(&graph, "src/cart.ts::class::Main"),
        ["src/app.ts::function::b"]
    );
    assert_eq!(
        dependents(&graph, "src/cart.ts::class::Cart::make.static"),
        ["src/app.ts::function::d"]
    );
}

#[test]
fn typescript_specifiers_resolve_with_extensions_index_files_and_js_for_ts() {
    let graph = graph_of(&[
        ("src/a.ts", "export function a() {}\n"),
        ("src/b/index.tsx", "export function b() {}\n"),
        ("src/c.mts", "export function c() {}\n"),
        ("src/d.js", "export function d() {}\n"),
        ("lib/e.ts", "export function e() {}\n"),
        (
            "src/use.ts",
            "import { a } from './a.js';\nimport { b } from './b';\nimport { c } from './c.mjs';\nimport { d } from './d';\nimport { e } from '../lib/e';\nimport { f } from 'pkg';\nexport function u() { a(); b(); c(); d(); e(); f() }\n",
        ),
    ]);
    for id in ["a", "b", "c", "d", "e"] {
        assert_eq!(
            dependents(&graph, &id_of(&graph, id)),
            ["src/use.ts::function::u"],
            "{id}"
        );
    }
}

#[test]
fn typescript_paths_and_base_url_resolve_bare_specifiers() {
    let graph = graph_of(&[
        (
            "tsconfig.json",
            "{\n  // aliases\n  \"compilerOptions\": {\n    \"baseUrl\": \"src\",\n    \"paths\": { \"@/*\": [\"./*\"], \"~/util\": [\"lib/util\",], },\n  },\n}\n",
        ),
        ("src/lib/cart.ts", "export function cart() {}\n"),
        ("src/lib/util.ts", "export function util() {}\n"),
        ("src/lib/other.ts", "export function other() {}\n"),
        (
            "src/use.ts",
            "import { cart } from '@/lib/cart';\nimport { util } from '~/util';\nimport { other } from 'lib/other';\nexport function u() { cart(); util(); other() }\n",
        ),
    ]);
    for id in ["cart", "util", "other"] {
        assert_eq!(
            dependents(&graph, &id_of(&graph, id)),
            ["src/use.ts::function::u"],
            "{id}"
        );
    }
}

/// `files` plus `target` declaring `a` and `user` importing it as `@/a`.
fn aliased(files: &[(&str, &str)], target: &str, user: &str) -> Graph {
    let mut files = files.to_vec();
    files.push((target, "export function a() {}\n"));
    files.push((
        user,
        "import { a } from '@/a';\nexport function u() { a() }\n",
    ));
    graph_of(&files)
}

#[test]
fn typescript_paths_without_base_url_start_at_their_config() {
    let graph = aliased(
        &[(
            "app/tsconfig.json",
            "{\"compilerOptions\": {\"paths\": {\"@/*\": [\"./src/*\"]}}}",
        )],
        "app/src/a.ts",
        "app/src/use.ts",
    );
    assert_eq!(
        dependents(&graph, "app/src/a.ts::function::a"),
        ["app/src/use.ts::function::u"]
    );
}

#[test]
fn typescript_extends_inherits_paths_relative_to_the_declaring_config() {
    let graph = aliased(
        &[
            (
                "tsconfig.base.json",
                "{\"compilerOptions\": {\"baseUrl\": \".\", \"paths\": {\"@/*\": [\"lib/*\"]}}}",
            ),
            ("app/tsconfig.json", "{\"extends\": \"../tsconfig.base\"}"),
        ],
        "lib/a.ts",
        "app/use.ts",
    );
    assert_eq!(
        dependents(&graph, "lib/a.ts::function::a"),
        ["app/use.ts::function::u"]
    );
}

#[test]
fn the_nearest_tsconfig_decides_the_aliases() {
    let graph = aliased(
        &[
            (
                "tsconfig.json",
                "{\"compilerOptions\": {\"paths\": {\"@/*\": [\"./root/*\"]}}}",
            ),
            (
                "pkg/tsconfig.json",
                "{\"compilerOptions\": {\"paths\": {\"@/*\": [\"./inner/*\"]}}}",
            ),
            ("root/a.ts", "export function a() {}\n"),
        ],
        "pkg/inner/a.ts",
        "pkg/use.ts",
    );
    assert_eq!(
        dependents(&graph, "pkg/inner/a.ts::function::a"),
        ["pkg/use.ts::function::u"]
    );
    assert!(dependents(&graph, "root/a.ts::function::a").is_empty());
}

#[test]
fn any_tsconfig_name_can_be_extended() {
    let graph = aliased(
        &[
            ("tsconfig.json", "{\"extends\": \"./tsconfig.app.json\"}"),
            (
                "tsconfig.app.json",
                "{\"compilerOptions\": {\"paths\": {\"@/*\": [\"./src/*\"]}}}",
            ),
        ],
        "src/a.ts",
        "src/use.ts",
    );
    assert_eq!(
        dependents(&graph, "src/a.ts::function::a"),
        ["src/use.ts::function::u"]
    );
}

#[test]
fn a_json_file_of_any_name_can_be_extended_and_its_paths_start_there() {
    for extends in ["../configs/base.json", "../configs/base"] {
        let graph = aliased(
            &[
                (
                    "configs/base.json",
                    "{\"compilerOptions\": {\"paths\": {\"@/*\": [\"../lib/*\"]}}}",
                ),
                (
                    "app/tsconfig.json",
                    &format!("{{\"extends\": \"{extends}\"}}"),
                ),
            ],
            "lib/a.ts",
            "app/use.ts",
        );
        assert_eq!(
            dependents(&graph, "lib/a.ts::function::a"),
            ["app/use.ts::function::u"],
            "{extends}"
        );
    }
}

#[test]
fn a_chain_of_extends_reaches_the_base_url_of_the_last_config() {
    let graph = aliased(
        &[
            (
                "shared/root.json",
                "{\"compilerOptions\": {\"baseUrl\": \"../src\", \"paths\": {\"@/*\": [\"./*\"]}}}",
            ),
            ("shared/strict.json", "{\"extends\": \"./root.json\"}"),
            ("tsconfig.json", "{\"extends\": \"./shared/strict.json\"}"),
        ],
        "src/a.ts",
        "use.ts",
    );
    assert_eq!(
        dependents(&graph, "src/a.ts::function::a"),
        ["use.ts::function::u"]
    );
}

#[test]
fn array_extends_read_json_files_of_any_name() {
    let graph = aliased(
        &[
            (
                "configs/one.json",
                "{\"compilerOptions\": {\"paths\": {\"@/*\": [\"../one/*\"]}}}",
            ),
            (
                "configs/two.json",
                "{\"compilerOptions\": {\"paths\": {\"@/*\": [\"../two/*\"]}}}",
            ),
            (
                "tsconfig.json",
                "{\"extends\": [\"./configs/one.json\", \"./configs/missing.json\", \"./configs/two.json\"]}",
            ),
            ("one/a.ts", "export function a() {}\n"),
        ],
        "two/a.ts",
        "use.ts",
    );
    assert_eq!(
        dependents(&graph, "two/a.ts::function::a"),
        ["use.ts::function::u"]
    );
    assert!(dependents(&graph, "one/a.ts::function::a").is_empty());
}

#[test]
fn a_missing_extends_target_leaves_the_config_its_own_options() {
    let graph = aliased(
        &[(
            "tsconfig.json",
            "{\"extends\": \"./configs/missing.json\", \"compilerOptions\": {\"paths\": {\"@/*\": [\"./src/*\"]}}}",
        )],
        "src/a.ts",
        "use.ts",
    );
    assert_eq!(
        dependents(&graph, "src/a.ts::function::a"),
        ["use.ts::function::u"]
    );
}

#[test]
fn an_extends_cycle_ends() {
    let graph = aliased(
        &[
            (
                "configs/a.json",
                "{\"extends\": \"./b.json\", \"compilerOptions\": {\"paths\": {\"@/*\": [\"../src/*\"]}}}",
            ),
            ("configs/b.json", "{\"extends\": \"./a.json\"}"),
            ("tsconfig.json", "{\"extends\": \"./configs/b.json\"}"),
        ],
        "src/a.ts",
        "use.ts",
    );
    assert_eq!(
        dependents(&graph, "src/a.ts::function::a"),
        ["use.ts::function::u"]
    );
}

#[test]
fn a_base_url_outside_the_tree_still_overrides_an_inherited_one() {
    let graph = graph_of(&[
        (
            "base.json",
            "{\"compilerOptions\": {\"baseUrl\": \"./src\"}}",
        ),
        (
            "tsconfig.json",
            "{\"extends\": \"./base.json\", \"compilerOptions\": {\"baseUrl\": \"..\"}}",
        ),
        ("src/a.ts", "export function a() {}\n"),
        (
            "use.ts",
            "import { a } from 'a';\nexport function u() { a() }\n",
        ),
    ]);
    assert!(dependents(&graph, "src/a.ts::function::a").is_empty());
}

#[test]
fn a_referenced_config_of_any_name_is_read() {
    let graph = aliased(
        &[
            (
                "tsconfig.json",
                "{\"files\": [], \"references\": [{\"path\": \"./app/app.json\"}]}",
            ),
            (
                "app/app.json",
                "{\"compilerOptions\": {\"paths\": {\"@/*\": [\"./src/*\"]}}}",
            ),
        ],
        "app/src/a.ts",
        "app/use.ts",
    );
    assert_eq!(
        dependents(&graph, "app/src/a.ts::function::a"),
        ["app/use.ts::function::u"]
    );
}

#[test]
fn jsconfig_json_is_read() {
    let graph = graph_of(&[
        (
            "js/jsconfig.json",
            "{\"compilerOptions\": {\"baseUrl\": \".\"}}",
        ),
        ("js/lib/b.js", "export function b() {}\n"),
        (
            "js/use.js",
            "import { b } from 'lib/b';\nexport function v() { b() }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "js/lib/b.js::function::b"),
        ["js/use.js::function::v"]
    );
}

#[test]
fn array_extends_let_later_entries_override_earlier_ones() {
    let graph = aliased(
        &[
            (
                "tsconfig.one.json",
                "{\"compilerOptions\": {\"paths\": {\"@/*\": [\"./one/*\"], \"~/*\": [\"./one/*\"]}}}",
            ),
            (
                "tsconfig.two.json",
                "{\"compilerOptions\": {\"paths\": {\"@/*\": [\"./two/*\"]}}}",
            ),
            (
                "tsconfig.json",
                "{\"extends\": [\"./tsconfig.one.json\", \"./tsconfig.two.json\"]}",
            ),
            ("one/a.ts", "export function a() {}\n"),
        ],
        "two/a.ts",
        "use.ts",
    );
    assert_eq!(
        dependents(&graph, "two/a.ts::function::a"),
        ["use.ts::function::u"]
    );
    assert!(dependents(&graph, "one/a.ts::function::a").is_empty());
}

#[test]
fn a_solution_style_root_hands_a_file_to_the_referenced_config_that_holds_it() {
    let graph = graph_of(&[
        (
            "tsconfig.json",
            "{\"files\": [], \"references\": [{\"path\": \"./tsconfig.node.json\"}, {\"path\": \"./a/tsconfig.app.json\"}, {\"path\": \"./b/tsconfig.app.json\"}]}",
        ),
        ("tsconfig.node.json", "{\"compilerOptions\": {}}"),
        (
            "a/tsconfig.app.json",
            "{\"compilerOptions\": {\"paths\": {\"@/*\": [\"./a-src/*\"]}}}",
        ),
        (
            "b/tsconfig.app.json",
            "{\"compilerOptions\": {\"paths\": {\"@/*\": [\"./b-src/*\"]}}}",
        ),
        ("a/a-src/x.ts", "export function x() {}\n"),
        ("b/b-src/x.ts", "export function x() {}\n"),
        (
            "a/use.ts",
            "import { x } from '@/x';\nexport function ua() { x() }\n",
        ),
        (
            "b/use.ts",
            "import { x } from '@/x';\nexport function ub() { x() }\n",
        ),
        (
            "c/use.ts",
            "import { x } from '@/x';\nexport function uc() { x() }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "a/a-src/x.ts::function::x"),
        ["a/use.ts::function::ua"]
    );
    assert_eq!(
        dependents(&graph, "b/b-src/x.ts::function::x"),
        ["b/use.ts::function::ub"]
    );
}

#[test]
fn exact_paths_patterns_beat_wildcards_and_longer_prefixes_win() {
    let graph = graph_of(&[
        (
            "tsconfig.json",
            "{\"compilerOptions\": {\"paths\": {\"@/*\": [\"src/*\"], \"*.css\": [\"types/css\"], \"foo\": [\"vendor/foo\"], \"foo*\": [\"x/*\"]}}}",
        ),
        ("src/styles/a.css.ts", "export function a() {}\n"),
        ("types/css.ts", "export function css() {}\n"),
        ("vendor/foo.ts", "export function foo() {}\n"),
        ("x/foo.ts", "export function xfoo() {}\n"),
        (
            "use.ts",
            "import { a } from '@/styles/a.css';\nimport { foo } from 'foo';\nexport function u() { a(); foo() }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/styles/a.css.ts::function::a"),
        ["use.ts::function::u"]
    );
    assert_eq!(
        dependents(&graph, "vendor/foo.ts::function::foo"),
        ["use.ts::function::u"]
    );
    assert!(dependents(&graph, "x/foo.ts::function::xfoo").is_empty());
}

#[test]
fn empty_paths_override_inherited_ones() {
    let graph = aliased(
        &[
            (
                "tsconfig.base.json",
                "{\"compilerOptions\": {\"paths\": {\"@/*\": [\"./src/*\"]}}}",
            ),
            (
                "tsconfig.json",
                "{\"extends\": \"./tsconfig.base.json\", \"compilerOptions\": {\"paths\": {}}}",
            ),
        ],
        "src/a.ts",
        "use.ts",
    );
    assert!(dependents(&graph, "src/a.ts::function::a").is_empty());
}

/// `packages/ui` with `manifest` as its `package.json` and `x` declared
/// in `target`, and `apps/web/use.ts` importing `x` from `module`.
fn workspace(manifest: &str, target: &str, module: &str) -> Graph {
    graph_of(&[
        ("packages/ui/package.json", manifest),
        (target, "export function x() {}\n"),
        (
            "apps/web/use.ts",
            &format!("import {{ x }} from '{module}';\nexport function u() {{ x() }}\n"),
        ),
    ])
}

#[test]
fn a_workspace_package_resolves_through_its_entry_points() {
    for manifest in [
        r#"{"name": "@acme/ui", "exports": "./src/main.ts"}"#,
        r#"{"name": "@acme/ui", "exports": {".": "./src/main.ts"}}"#,
        r#"{"name": "@acme/ui", "exports": {".": {"types": "./dist/main.d.ts", "import": "./src/main.js"}}}"#,
        r#"{"name": "@acme/ui", "exports": {"require": ["./dist/main.cjs", "./src/main.ts"]}}"#,
        r#"{"name": "@acme/ui", "exports": {".": {"node": {"default": "./src/main.ts"}}}}"#,
        r#"{"name": "@acme/ui", "exports": {".": "./dist/main.js"}, "main": "./src/main.js"}"#,
        r#"{"name": "@acme/ui", "types": "./dist/main.d.ts", "main": "src/main.ts"}"#,
        r#"{"name": "@acme/ui", "typings": "./src/main.ts"}"#,
    ] {
        let graph = workspace(manifest, "packages/ui/src/main.ts", "@acme/ui");
        assert_eq!(
            dependents(&graph, "packages/ui/src/main.ts::function::x"),
            ["apps/web/use.ts::function::u"],
            "{manifest}"
        );
    }
}

#[test]
fn a_workspace_package_root_is_not_resolved_by_subpath_patterns_or_folder_keys() {
    for manifest in [
        r#"{"name": "@acme/ui", "exports": {"./*": "./src/*"}, "main": "./src/main.ts"}"#,
        r#"{"name": "@acme/ui", "exports": {".": "./src/main.ts", "./": "./"}}"#,
    ] {
        let graph = graph_of(&[
            ("packages/ui/package.json", manifest),
            ("packages/ui/src/main.ts", "export function x() {}\n"),
            ("packages/ui/src/index.ts", "export function x() {}\n"),
            ("packages/ui/index.ts", "export function x() {}\n"),
            (
                "use.ts",
                "import { x } from '@acme/ui';\nexport function u() { x() }\n",
            ),
        ]);
        assert_eq!(
            dependents(&graph, "packages/ui/src/main.ts::function::x"),
            ["use.ts::function::u"],
            "{manifest}"
        );
    }
}

#[test]
fn a_default_export_condition_comes_after_the_named_ones() {
    let graph = graph_of(&[
        (
            "packages/ui/package.json",
            r#"{"name": "@acme/ui", "exports": {".": {"source": "./src/index.ts", "default": "./lib/index.js"}}}"#,
        ),
        ("packages/ui/src/index.ts", "export function x() {}\n"),
        ("packages/ui/lib/index.js", "export function x() {}\n"),
        (
            "use.ts",
            "import { x } from '@acme/ui';\nexport function u() { x() }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "packages/ui/src/index.ts::function::x"),
        ["use.ts::function::u"]
    );
}

#[test]
fn a_workspace_package_index_is_inside_its_directory() {
    let graph = graph_of(&[
        ("packages/ui/package.json", "\u{feff}{\"name\": \"ui\"}"),
        ("packages/ui/index.ts", "export function x() {}\n"),
        ("packages/ui.ts", "export function x() {}\n"),
        (
            "use.ts",
            "import { x } from 'ui';\nexport function u() { x() }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "packages/ui/index.ts::function::x"),
        ["use.ts::function::u"]
    );
}

#[test]
fn built_entry_points_resolve_to_their_sources() {
    for (manifest, target, module) in [
        (
            r#"{"name": "@acme/ui", "main": "./dist/main.js", "types": "./dist/main.d.ts"}"#,
            "packages/ui/src/main.ts",
            "@acme/ui",
        ),
        (
            r#"{"name": "@acme/ui", "exports": {".": {"import": "./lib/esm/main.mjs"}}}"#,
            "packages/ui/src/main.ts",
            "@acme/ui",
        ),
        (
            r#"{"name": "@acme/ui", "exports": {"./button": {"import": "./dist/button.mjs", "require": "./dist/button.cjs"}}}"#,
            "packages/ui/src/button.ts",
            "@acme/ui/button",
        ),
        (
            r#"{"name": "@acme/ui", "exports": {"./button": "./dist/src/button.js"}}"#,
            "packages/ui/src/button.ts",
            "@acme/ui/button",
        ),
        (
            r#"{"name": "@acme/ui", "main": "./dist/cjs/index.cjs"}"#,
            "packages/ui/src/index.ts",
            "@acme/ui",
        ),
        (
            r#"{"name": "@acme/ui", "exports": {"./button": "./build/button.js"}}"#,
            "packages/ui/src/button.ts",
            "@acme/ui/button",
        ),
        (
            r#"{"name": "@acme/ui", "exports": {"./*": {"types": "./dist/*.d.ts"}}}"#,
            "packages/ui/src/forms/input.tsx",
            "@acme/ui/forms/input",
        ),
    ] {
        let graph = workspace(manifest, target, module);
        assert_eq!(
            dependents(&graph, &format!("{target}::function::x")),
            ["apps/web/use.ts::function::u"],
            "{manifest}"
        );
    }
}

#[test]
fn an_export_pattern_star_matches_at_least_one_character() {
    let graph = graph_of(&[
        (
            "packages/ui/package.json",
            r#"{"name": "@acme/ui", "exports": {"./features/*": "./src/features/*.ts"}}"#,
        ),
        ("packages/ui/src/features/.ts", "export function x() {}\n"),
        (
            "use.ts",
            "import { x } from '@acme/ui/features/';\nexport function u() { x() }\n",
        ),
    ]);
    assert!(dependents(&graph, "packages/ui/src/features/.ts::function::x").is_empty());
}

#[test]
fn a_null_export_blocks_its_subpath() {
    let graph = graph_of(&[
        (
            "packages/ui/package.json",
            r#"{"name": "@acme/ui", "exports": {"./*": "./src/*.ts", "./internal/*": null}}"#,
        ),
        ("packages/ui/src/internal/x.ts", "export function x() {}\n"),
        ("packages/ui/internal/x.ts", "export function x() {}\n"),
        (
            "use.ts",
            "import { x } from '@acme/ui/internal/x';\nexport function u() { x() }\n",
        ),
    ]);
    assert!(dependents(&graph, "packages/ui/src/internal/x.ts::function::x").is_empty());
    assert!(dependents(&graph, "packages/ui/internal/x.ts::function::x").is_empty());
}

#[test]
fn every_star_of_an_export_target_is_replaced() {
    let graph = workspace(
        r#"{"name": "@acme/ui", "exports": {"./*": "./src/*/*.ts"}}"#,
        "packages/ui/src/button/button.ts",
        "@acme/ui/button",
    );
    assert_eq!(
        dependents(&graph, "packages/ui/src/button/button.ts::function::x"),
        ["apps/web/use.ts::function::u"]
    );
}

#[test]
fn export_patterns_with_one_prefix_prefer_the_longer_key() {
    let graph = graph_of(&[
        (
            "packages/ui/package.json",
            r#"{"name": "@acme/ui", "exports": {"./a/*": "./one/*", "./a/*.js": "./two/*.ts"}}"#,
        ),
        ("packages/ui/one/x.ts", "export function x() {}\n"),
        ("packages/ui/two/x.ts", "export function x() {}\n"),
        (
            "use.ts",
            "import { x } from '@acme/ui/a/x.js';\nexport function u() { x() }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "packages/ui/two/x.ts::function::x"),
        ["use.ts::function::u"]
    );
    assert!(dependents(&graph, "packages/ui/one/x.ts::function::x").is_empty());
}

#[test]
fn a_workspace_package_without_entry_points_resolves_to_its_index() {
    let graph = workspace(
        r#"{"name": "@acme/ui", "main": "./dist/index.js"}"#,
        "packages/ui/index.ts",
        "@acme/ui",
    );
    assert_eq!(
        dependents(&graph, "packages/ui/index.ts::function::x"),
        ["apps/web/use.ts::function::u"]
    );
}

#[test]
fn a_workspace_package_subpath_resolves_through_exports_or_the_path() {
    for (manifest, target) in [
        (
            r#"{"name": "@acme/ui", "exports": {"./button": "./src/button.ts"}}"#,
            "packages/ui/src/button.ts",
        ),
        (
            r#"{"name": "@acme/ui", "exports": {"./*": {"import": "./src/*.ts"}}}"#,
            "packages/ui/src/button.ts",
        ),
        (
            r#"{"name": "@acme/ui", "exports": {"./b*": "./src/b*.js", "./*": "./wrong/*.ts"}}"#,
            "packages/ui/src/button.ts",
        ),
        (r#"{"name": "@acme/ui"}"#, "packages/ui/button.ts"),
        (r#"{"name": "@acme/ui"}"#, "packages/ui/button/index.ts"),
    ] {
        let graph = workspace(manifest, target, "@acme/ui/button");
        assert_eq!(
            dependents(&graph, &format!("{target}::function::x")),
            ["apps/web/use.ts::function::u"],
            "{manifest} {target}"
        );
    }
}

#[test]
fn an_unscoped_workspace_package_resolves() {
    for (module, target) in [
        ("ui", "packages/ui/src/main.ts"),
        ("ui/src/deep", "packages/ui/src/deep.ts"),
    ] {
        let graph = workspace(r#"{"name": "ui", "main": "src/main.ts"}"#, target, module);
        assert_eq!(
            dependents(&graph, &format!("{target}::function::x")),
            ["apps/web/use.ts::function::u"],
            "{module}"
        );
    }
}

#[test]
fn a_name_no_workspace_package_has_stays_unresolved() {
    for module in ["@acme/other", "@acme", "@acme/uikit", "uikit", "@acme/ui-x"] {
        let graph = workspace(
            r#"{"name": "@acme/ui", "main": "./index.ts"}"#,
            "packages/ui/index.ts",
            module,
        );
        assert!(
            dependents(&graph, "packages/ui/index.ts::function::x").is_empty(),
            "{module}"
        );
    }
}

#[test]
fn a_name_two_workspace_packages_have_stays_unresolved() {
    let graph = graph_of(&[
        ("a/package.json", r#"{"name": "dup", "main": "./index.ts"}"#),
        ("b/package.json", r#"{"name": "dup", "main": "./index.ts"}"#),
        ("a/index.ts", "export function x() {}\n"),
        ("b/index.ts", "export function x() {}\n"),
        (
            "use.ts",
            "import { x } from 'dup';\nexport function u() { x() }\n",
        ),
    ]);
    assert!(dependents(&graph, "a/index.ts::function::x").is_empty());
    assert!(dependents(&graph, "b/index.ts::function::x").is_empty());
}

#[test]
fn tsconfig_paths_win_over_a_workspace_package() {
    let graph = graph_of(&[
        (
            "tsconfig.json",
            r#"{"compilerOptions": {"paths": {"@acme/ui": ["./local/ui.ts"]}}}"#,
        ),
        ("local/ui.ts", "export function x() {}\n"),
        (
            "packages/ui/package.json",
            r#"{"name": "@acme/ui", "main": "./index.ts"}"#,
        ),
        ("packages/ui/index.ts", "export function x() {}\n"),
        (
            "use.ts",
            "import { x } from '@acme/ui';\nexport function u() { x() }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "local/ui.ts::function::x"),
        ["use.ts::function::u"]
    );
    assert!(dependents(&graph, "packages/ui/index.ts::function::x").is_empty());
}

#[test]
fn tsconfig_extends_can_name_a_workspace_package() {
    for (extends, manifest) in [
        ("@acme/tsconfig/base.json", r#"{"name": "@acme/tsconfig"}"#),
        ("@acme/tsconfig/base", r#"{"name": "@acme/tsconfig"}"#),
        (
            "@acme/tsconfig/web",
            r#"{"name": "@acme/tsconfig", "exports": {"./web": "./base.json"}}"#,
        ),
        (
            "@acme/tsconfig",
            r#"{"name": "@acme/tsconfig", "exports": {".": "./base.json"}}"#,
        ),
    ] {
        let graph = aliased(
            &[
                ("packages/tsconfig/package.json", manifest),
                (
                    "packages/tsconfig/base.json",
                    r#"{"compilerOptions": {"paths": {"@/*": ["../../app/src/*"]}}}"#,
                ),
                (
                    "app/tsconfig.json",
                    &format!("{{\"extends\": \"{extends}\"}}"),
                ),
            ],
            "app/src/a.ts",
            "app/use.ts",
        );
        assert_eq!(
            dependents(&graph, "app/src/a.ts::function::a"),
            ["app/use.ts::function::u"],
            "{extends} {manifest}"
        );
    }
}

#[test]
fn tsconfig_extends_of_a_bare_package_name_reads_its_tsconfig_json() {
    let graph = aliased(
        &[
            (
                "packages/tsconfig/package.json",
                r#"{"name": "@acme/tsconfig"}"#,
            ),
            (
                "packages/tsconfig/tsconfig.json",
                r#"{"compilerOptions": {"paths": {"@/*": ["../../app/src/*"]}}}"#,
            ),
            ("app/tsconfig.json", r#"{"extends": "@acme/tsconfig"}"#),
        ],
        "app/src/a.ts",
        "app/use.ts",
    );
    assert_eq!(
        dependents(&graph, "app/src/a.ts::function::a"),
        ["app/use.ts::function::u"]
    );
}

#[test]
fn typescript_re_exports_are_followed_through_barrels() {
    let graph = graph_of(&[
        ("src/cart.ts", CART_TS),
        (
            "src/mid.ts",
            "export { price as cost, Cart } from './cart';\n",
        ),
        (
            "src/index.ts",
            "export * from './mid';\nexport * from './index';\n",
        ),
        (
            "src/app.ts",
            "import { cost, Cart } from './index';\nexport function a() { cost() }\nexport function b(x: Cart) { x.total() }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/cart.ts::function::price"),
        ["src/app.ts::function::a", "src/mid.ts::export::cost"]
    );
    assert_eq!(
        dependents(&graph, "src/cart.ts::class::Cart::total"),
        ["src/app.ts::function::b"]
    );
}

#[test]
fn typescript_exports_name_local_declarations_under_other_names() {
    let graph = graph_of(&[
        (
            "src/m.ts",
            "function inner() {}\nconst value = 1;\nexport { inner as outer };\nexport default value;\n",
        ),
        (
            "src/use.ts",
            "import { outer } from './m';\nimport v from './m';\nexport function a() { outer(); v }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/m.ts::function::inner"),
        ["src/use.ts::function::a"]
    );
    assert!(
        dependents(&graph, "src/m.ts::variable::value")
            .contains(&"src/use.ts::function::a".to_owned())
    );
}

fn assert_dependents(graph: &Graph, expected: &[(&str, &[&str])]) {
    for (id, users) in expected {
        assert_eq!(dependents(graph, id), *users, "{id}");
    }
}

#[test]
fn commonjs_exports_name_local_declarations() {
    let graph = graph_of(&[
        (
            "lib/m.cjs",
            "function a() {}\nfunction b() {}\nfunction c() {}\nfunction d() {}\nmodule.exports = { a, renamed: b };\nexports.c = c;\nmodule.exports.d = d;\n",
        ),
        (
            "lib/use.js",
            "const m = require('./m.cjs');\nconst { a } = require('./m.cjs');\nfunction u() { m.renamed(); m.c(); m.d() }\nfunction v() { a() }\n",
        ),
    ]);
    assert_dependents(
        &graph,
        &[
            ("lib/m.cjs::function::a", &["lib/use.js::function::v"]),
            ("lib/m.cjs::function::b", &["lib/use.js::function::u"]),
            ("lib/m.cjs::function::c", &["lib/use.js::function::u"]),
            ("lib/m.cjs::function::d", &["lib/use.js::function::u"]),
        ],
    );
}

#[test]
fn a_commonjs_module_exports_assignment_is_the_default_export() {
    let graph = graph_of(&[
        ("lib/m.js", "function run() {}\nmodule.exports = run;\n"),
        (
            "lib/use.js",
            "import run from './m';\nfunction u() { run() }\n",
        ),
    ]);
    assert_dependents(
        &graph,
        &[("lib/m.js::function::run", &["lib/use.js::function::u"])],
    );
}

#[test]
fn a_call_of_a_require_binding_reaches_the_default_export_wherever_it_is_required() {
    let graph = graph_of(&[
        (
            "lib/m.js",
            "function run() {}\nfunction price() {}\nmodule.exports = run;\nmodule.exports.price = price;\n",
        ),
        ("lib/n.js", "module.exports = function () {};\n"),
        ("lib/s.js", "module.exports = class {};\n"),
        (
            "lib/use.js",
            "const m = require('./m');\nfunction u() { m() }\nfunction v() { m.price() }\nfunction w() { n() }\nfunction x() { new Store() }\nvar n = require('./n');\nconst Store = require('./s');\n",
        ),
    ]);
    assert_dependents(
        &graph,
        &[
            ("lib/m.js::function::run", &["lib/use.js::function::u"]),
            ("lib/m.js::function::price", &["lib/use.js::function::v"]),
            ("lib/n.js::function::default", &["lib/use.js::function::w"]),
            ("lib/s.js::class::default", &["lib/use.js::function::x"]),
        ],
    );
}

#[test]
fn anonymous_commonjs_functions_are_exports_of_their_own() {
    let graph = graph_of(&[
        (
            "lib/m.js",
            "exports.a = function () {};\nexports.b = () => {};\nmodule.exports = { c() {}, d: () => {} };\n",
        ),
        (
            "lib/use.js",
            "const m = require('./m');\nfunction u() { m.a(); m.b(); m.c(); m.d() }\n",
        ),
    ]);
    let users: &[&str] = &["lib/use.js::function::u"];
    assert_dependents(
        &graph,
        &[
            ("lib/m.js::function::a", users),
            ("lib/m.js::function::b", users),
            ("lib/m.js::method::c", users),
            ("lib/m.js::method::d", users),
        ],
    );
}

#[test]
fn a_module_exporting_a_local_offers_its_members() {
    let graph = graph_of(&[
        (
            "lib/m.js",
            "const api = { get() {} };\nmodule.exports = api;\n",
        ),
        (
            "lib/r.js",
            "class Router { get() {} }\nmodule.exports = Router;\n",
        ),
        (
            "lib/use.js",
            "const m = require('./m');\nconst r = require('./r');\nfunction u() { m.get() }\nfunction v() { r.get() }\n",
        ),
    ]);
    assert_dependents(
        &graph,
        &[
            ("lib/m.js::variable::api::get", &["lib/use.js::function::u"]),
            ("lib/r.js::class::Router::get", &["lib/use.js::function::v"]),
        ],
    );
}

#[test]
fn a_namespace_does_not_reach_the_members_of_a_default_export() {
    let graph = graph_of(&[
        (
            "src/m.ts",
            "const api = { get() {} };\nexport default api;\n",
        ),
        (
            "src/use.ts",
            "import * as ns from './m';\nfunction u() { ns.get() }\n",
        ),
    ]);
    assert_dependents(&graph, &[("src/m.ts::variable::api::get", &[])]);
}

#[test]
fn commonjs_barrels_forward_required_modules() {
    let graph = graph_of(&[
        ("lib/impl.js", "exports.f = function () {};\n"),
        ("lib/utils.js", "exports.g = function () {};\n"),
        (
            "lib/index.js",
            "module.exports = require('./impl');\nexports.utils = require('./utils');\n",
        ),
        (
            "lib/use.js",
            "const m = require('./index');\nfunction u() { m.f() }\nfunction v() { m.utils.g() }\n",
        ),
    ]);
    assert_dependents(
        &graph,
        &[
            ("lib/impl.js::function::f", &["lib/use.js::function::u"]),
            ("lib/utils.js::function::g", &["lib/use.js::function::v"]),
        ],
    );
}

#[test]
fn a_field_of_a_module_steps_into_the_module_it_offers() {
    let graph = graph_of(&[
        ("lib/utils.js", "exports.g = function () {};\n"),
        ("lib/index.js", "exports.utils = require('./utils');\n"),
        (
            "lib/use.js",
            "const m = require('./index');\nfunction v() { const u = m.utils; u.g() }\n",
        ),
    ]);
    assert_dependents(
        &graph,
        &[("lib/utils.js::function::g", &["lib/use.js::function::v"])],
    );
}

#[test]
fn a_destructured_require_imports_its_keys_and_binds_the_rest_as_locals() {
    let graph = graph_of(&[
        (
            "lib/m.js",
            "exports.get = function () {};\nexports.put = function () {};\nexports.list = function () {};\n",
        ),
        (
            "lib/use.js",
            "function get() {}\nfunction put() {}\nfunction list() {}\nfunction u() { const { get = null } = require('./m'); get() }\nfunction v() { const { ...put } = require('./m'); put() }\nfunction w() { const [list] = require('./m'); list() }\nfunction x() { const { a: { put } } = require('./m'); put() }\nfunction y() { const { list: [get] } = require('./m'); get() }\n",
        ),
    ]);
    assert_dependents(
        &graph,
        &[
            ("lib/m.js::function::get", &["lib/use.js::function::u"]),
            ("lib/m.js::function::put", &[]),
            ("lib/m.js::function::list", &[]),
            ("lib/use.js::function::get", &[]),
            ("lib/use.js::function::put", &[]),
            ("lib/use.js::function::list", &[]),
        ],
    );
}

#[test]
fn a_require_binding_uses_its_type_and_defaults_not_its_value() {
    let graph = graph_of(&[
        ("lib/m.js", "exports.get = function () {};\n"),
        (
            "lib/use.js",
            "function fallback() {}\nfunction u() { const { get = fallback() } = require('./m'); const g = require('./m').get; g() }\n",
        ),
        (
            "src/use.ts",
            "interface Api {}\nfunction t() { const api: Api = require('./m'); }\nfunction k() { const api = require<Api>('./m'); }\n",
        ),
    ]);
    assert_dependents(
        &graph,
        &[
            (
                "src/use.ts::interface::Api",
                &["src/use.ts::function::t", "src/use.ts::function::k"],
            ),
            (
                "lib/use.js::function::fallback",
                &["lib/use.js::function::u"],
            ),
            ("lib/m.js::function::get", &["lib/use.js::function::u"]),
        ],
    );
}

#[test]
fn a_chain_starting_at_an_inline_require_reaches_the_module() {
    let graph = graph_of(&[
        ("lib/impl.js", "exports.get = function () {};\n"),
        ("lib/utils.js", "exports.g = function () {};\n"),
        (
            "lib/index.js",
            "module.exports = require('./impl');\nexports.utils = require('./utils');\n",
        ),
        ("lib/other.js", "exports.get = function () {};\n"),
        (
            "lib/use.js",
            "function u() { require('./impl').get() }\nfunction v() { require('./index').utils.g() }\nfunction w() { (require('./index')).get() }\nfunction x() { require('./missing').get() }\n",
        ),
    ]);
    assert_dependents(
        &graph,
        &[
            (
                "lib/impl.js::function::get",
                &["lib/use.js::function::u", "lib/use.js::function::w"],
            ),
            ("lib/utils.js::function::g", &["lib/use.js::function::v"]),
            ("lib/other.js::function::get", &[]),
        ],
    );
}

#[test]
fn a_chain_starting_at_an_awaited_import_reaches_the_module() {
    let graph = graph_of(&[
        (
            "lib/m.ts",
            "export function get() {}\nexport class Cart {\n  add() {}\n}\n",
        ),
        ("lib/other.ts", "export function get() {}\n"),
        (
            "lib/use.ts",
            "async function u() { return (await import('./m')).get() }\nasync function v() { new (await import('./m')).Cart() }\nfunction w() { import('./m').get() }\nasync function x() { (await import('./missing')).get() }\nasync function y() { const get = (await import('./m')).get; get() }\n",
        ),
    ]);
    assert_dependents(
        &graph,
        &[
            (
                "lib/m.ts::function::get",
                &["lib/use.ts::function::u", "lib/use.ts::function::y"],
            ),
            ("lib/m.ts::class::Cart", &["lib/use.ts::function::v"]),
            ("lib/other.ts::function::get", &[]),
        ],
    );
}

#[test]
fn a_path_through_a_module_reaches_the_members_of_a_value_it_exports() {
    let graph = graph_of(&[
        (
            "lib/cart.ts",
            "export class Cart {\n  lines = new Lines()\n  add() {}\n}\nexport class Lines {\n  clear() {}\n}\n",
        ),
        (
            "lib/shop.ts",
            "import { Cart } from './cart'\nexport const cart = new Cart()\n",
        ),
        (
            "lib/use.ts",
            "import * as shop from './shop'\nfunction f() { shop.cart.add() }\nfunction g() { const s = shop; s.cart.add() }\nfunction h() { shop.cart.lines.clear() }\nfunction i() { shop.basket.add() }\n",
        ),
    ]);
    assert_dependents(
        &graph,
        &[
            (
                "lib/cart.ts::class::Cart::add",
                &["lib/use.ts::function::f", "lib/use.ts::function::g"],
            ),
            (
                "lib/cart.ts::class::Lines::clear",
                &["lib/use.ts::function::h"],
            ),
        ],
    );
}

#[test]
fn a_module_exporting_an_imported_module_offers_its_names() {
    let graph = graph_of(&[
        ("lib/impl.js", "exports.get = function () {};\n"),
        (
            "lib/m.js",
            "const impl = require('./impl');\nmodule.exports = impl;\n",
        ),
        (
            "lib/n.js",
            "import * as impl from './impl';\nmodule.exports = impl;\n",
        ),
        (
            "lib/api.js",
            "const api = { find() {} };\nmodule.exports = api;\n",
        ),
        ("lib/k.js", "module.exports = require('./api');\n"),
        (
            "lib/l.js",
            "const api = require('./api');\nmodule.exports = api;\n",
        ),
        (
            "lib/use.js",
            "const m = require('./m');\nconst n = require('./n');\nconst k = require('./k');\nconst l = require('./l');\nfunction u() { m.get() }\nfunction v() { n.get() }\nfunction w() { k.find(); l.find() }\n",
        ),
    ]);
    assert_dependents(
        &graph,
        &[
            (
                "lib/impl.js::function::get",
                &["lib/use.js::function::u", "lib/use.js::function::v"],
            ),
            (
                "lib/api.js::variable::api::find",
                &["lib/use.js::function::w"],
            ),
        ],
    );
}

#[test]
fn a_module_exporting_an_imported_member_offers_its_members() {
    let graph = graph_of(&[
        (
            "lib/impl.js",
            "const api = { get() {} };\nclass Router { route() {} }\nconst store = { put() {} };\nfunction helper() {}\nexport default store;\nmodule.exports.api = api;\nmodule.exports.Router = Router;\nmodule.exports.helper = helper;\nmodule.exports.ns = require('./ns');\n",
        ),
        ("lib/ns.js", "exports.list = function () {};\n"),
        (
            "lib/b.js",
            "const { ns } = require('./impl');\nmodule.exports = ns;\n",
        ),
        ("lib/h.js", "exports.help = require('./impl').helper;\n"),
        ("lib/q.js", "module.exports = require('./impl').Router;\n"),
        ("lib/p.js", "module.exports = require('./impl').ns;\n"),
        (
            "lib/a.js",
            "const { api } = require('./impl');\nmodule.exports = api;\n",
        ),
        (
            "lib/r.js",
            "const Router = require('./impl').Router;\nmodule.exports = Router;\n",
        ),
        (
            "lib/s.js",
            "import store from './impl';\nmodule.exports = store;\n",
        ),
        (
            "lib/use.js",
            "const a = require('./a');\nconst r = require('./r');\nconst s = require('./s');\nfunction u() { a.get() }\nfunction v() { r.route() }\nfunction w() { s.put() }\nconst b = require('./b');\nconst h = require('./h');\nfunction x() { b.list() }\nfunction y() { h.help() }\nconst q = require('./q');\nfunction z() { q.route() }\nconst p = require('./p');\nfunction t() { p.list() }\n",
        ),
    ]);
    assert_dependents(
        &graph,
        &[
            (
                "lib/impl.js::variable::api::get",
                &["lib/use.js::function::u"],
            ),
            (
                "lib/impl.js::class::Router::route",
                &["lib/use.js::function::v", "lib/use.js::function::z"],
            ),
            (
                "lib/impl.js::variable::store::put",
                &["lib/use.js::function::w"],
            ),
            (
                "lib/ns.js::function::list",
                &["lib/use.js::function::x", "lib/use.js::function::t"],
            ),
            (
                "lib/impl.js::function::helper",
                &["lib/use.js::function::y"],
            ),
        ],
    );
}

#[test]
fn chained_commonjs_exports_offer_every_name() {
    let graph = graph_of(&[
        (
            "lib/m.js",
            "function run() {}\nexports.a = exports.b = run;\nexports.c = exports.d = () => {};\n",
        ),
        (
            "lib/n.js",
            "const api = { get() {} };\nmodule.exports = exports = api;\n",
        ),
        ("lib/o.js", "module.exports = exports = function () {};\n"),
        (
            "lib/p.js",
            "module.exports = exports = { put: () => {} };\n",
        ),
        (
            "lib/q.js",
            "const helper = require('./m');\nexports.run = exports.helper = function () {};\n",
        ),
        ("lib/x.js", "exports.helper = function () {};\n"),
        (
            "lib/v.js",
            "var helper = require('./x').helper;\nfunction helper() {}\nexports.a = helper;\n",
        ),
        (
            "lib/use.js",
            "const m = require('./m');\nconst n = require('./n');\nconst o = require('./o');\nconst p = require('./p');\nconst q = require('./q');\nconst v = require('./v');\nfunction u() { m.a(); m.b() }\nfunction v() { m.c(); m.d() }\nfunction w() { n.get() }\nfunction x() { o() }\nfunction y() { p.put() }\nfunction z() { q.run() }\nfunction s() { v.a() }\n",
        ),
    ]);
    assert_dependents(
        &graph,
        &[
            ("lib/x.js::function::helper", &["lib/use.js::function::s"]),
            ("lib/v.js::function::helper", &[]),
            ("lib/m.js::function::run", &["lib/use.js::function::u"]),
            ("lib/m.js::function::d", &["lib/use.js::function::v"]),
            ("lib/n.js::variable::api::get", &["lib/use.js::function::w"]),
            ("lib/o.js::function::default", &["lib/use.js::function::x"]),
            ("lib/p.js::method::put", &["lib/use.js::function::y"]),
            ("lib/q.js::function::helper", &["lib/use.js::function::z"]),
        ],
    );
}

#[test]
fn namespace_cycles_between_commonjs_modules_end() {
    let graph = graph_of(&[
        (
            "lib/a.js",
            "exports.b = require('./b');\nexports.x = function () {};\n",
        ),
        ("lib/b.js", "exports.a = require('./a');\n"),
        (
            "lib/use.js",
            "const m = require('./a');\nfunction u() { m.b.a.b.a.x(); m.b.a.missing() }\n",
        ),
    ]);
    assert_dependents(
        &graph,
        &[("lib/a.js::function::x", &["lib/use.js::function::u"])],
    );
}

#[test]
fn commonjs_objects_re_export_required_names_and_quoted_keys() {
    let graph = graph_of(&[
        ("lib/y.js", "exports.x = function () {};\n"),
        (
            "lib/m.js",
            "const { x } = require('./y');\nfunction run() {}\nmodule.exports = { x, 'go': run, [key]: run };\n",
        ),
        (
            "lib/use.js",
            "const m = require('./m');\nfunction u() { m.x() }\nfunction v() { m.go() }\n",
        ),
    ]);
    assert_dependents(
        &graph,
        &[
            ("lib/y.js::function::x", &["lib/use.js::function::u"]),
            ("lib/m.js::function::run", &["lib/use.js::function::v"]),
        ],
    );
}

#[test]
fn commonjs_exports_inside_a_function_are_no_exports() {
    let graph = graph_of(&[
        (
            "lib/m.js",
            "function y() {}\nfunction setup() { exports.x = y; module.exports = y }\n",
        ),
        (
            "lib/use.js",
            "const m = require('./m');\nfunction u() { m.x(); m() }\n",
        ),
    ]);
    assert_dependents(
        &graph,
        &[("lib/m.js::function::y", &["lib/m.js::function::setup"])],
    );
}

#[test]
fn an_explicit_export_alias_wins_over_an_internal_declaration() {
    let graph = graph_of(&[
        (
            "lib/m.js",
            "function parse() {}\nfunction parseStrict() {}\nexports.parse = parseStrict;\n",
        ),
        (
            "src/n.ts",
            "function parse() {}\nfunction parseStrict() {}\nexport { parseStrict as parse };\n",
        ),
        (
            "lib/use.js",
            "const m = require('./m');\nfunction u() { m.parse() }\n",
        ),
        (
            "src/use.ts",
            "import { parse } from './n';\nfunction v() { parse() }\n",
        ),
    ]);
    assert_dependents(
        &graph,
        &[
            ("lib/m.js::function::parse", &[]),
            (
                "lib/m.js::function::parseStrict",
                &["lib/use.js::function::u"],
            ),
            ("src/n.ts::function::parse", &[]),
            (
                "src/n.ts::function::parseStrict",
                &["src/use.ts::function::v"],
            ),
        ],
    );
}

#[test]
fn typescript_require_and_dynamic_imports_bind_modules_and_members() {
    let graph = graph_of(&[
        ("src/cart.ts", CART_TS),
        (
            "src/use.js",
            "const cart = require('./cart');\nconst { price } = require('./cart');\nfunction a() { cart.price() }\nfunction b() { price() }\nasync function c() {\n  const { price: p } = await import('./cart');\n  p();\n}\nconst q = require('./cart').price;\nfunction d() { q() }\nfunction e() {\n  const r = require('./cart').price;\n  r();\n}\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/cart.ts::function::price"),
        [
            "src/use.js::function::a",
            "src/use.js::function::b",
            "src/use.js::function::c",
            "src/use.js::function::d",
            "src/use.js::function::e"
        ]
    );
}

#[test]
fn typescript_this_and_typed_receivers_reach_the_members_of_their_class() {
    let graph = graph_of(&[
        ("src/cart.ts", CART_TS),
        (
            "src/a.ts",
            "import { Cart } from './cart';\nexport class A {\n  field: Cart;\n  constructor(private cart: Cart) {}\n  own() { this.helper(); }\n  helper() {}\n  viaCtor() { this.cart.total(); }\n  viaField() { this.field.total(); }\n}\nexport function local() {\n  const c = new Cart();\n  c.total();\n}\nexport function param(c: Cart | null) { c?.total() }\nexport function shadow(total: number) { total }\nexport function bare() { total() }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/cart.ts::class::Cart::total"),
        [
            "src/a.ts::class::A::viaCtor",
            "src/a.ts::class::A::viaField",
            "src/a.ts::function::local",
            "src/a.ts::function::param"
        ]
    );
    assert_eq!(
        dependents(&graph, "src/a.ts::class::A::helper"),
        ["src/a.ts::class::A::own"]
    );
}

#[test]
fn typescript_new_expressions_and_module_instances_type_their_receivers() {
    let graph = graph_of(&[
        ("a.ts", "export class Cart { add() {} }\n"),
        (
            "b.ts",
            "import { Cart } from './a'\nconst cart = new Cart()\nexport function g() { cart.add() }\nexport function f() { return new Cart().add() }\n",
        ),
        (
            "c.ts",
            "import { Cart } from './a'\nexport const cart2: Cart = make()\nexport function h() { cart2.add() }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "a.ts::class::Cart::add"),
        [
            "b.ts::function::g",
            "b.ts::function::f",
            "c.ts::function::h"
        ]
    );
}

#[test]
fn typescript_types_and_jsx_elements_are_uses() {
    let graph = graph_of(&[(
        "src/t.tsx",
        "export interface Shape {}\nexport class Base {}\nexport function Card() { return <div />; }\nexport type Alias = Shape;\nexport class K extends Base implements Shape {}\nexport function f(x: Array<Shape>) { return <Card />; }\n",
    )]);
    assert_eq!(
        dependents(&graph, "src/t.tsx::interface::Shape"),
        [
            "src/t.tsx::type::Alias",
            "src/t.tsx::class::K",
            "src/t.tsx::function::f"
        ]
    );
    assert_eq!(
        dependents(&graph, "src/t.tsx::class::Base"),
        ["src/t.tsx::class::K"]
    );
    assert_eq!(
        dependents(&graph, "src/t.tsx::function::Card"),
        ["src/t.tsx::function::f"]
    );
}

#[test]
fn typescript_names_bound_in_a_function_are_not_uses() {
    let graph = graph_of(&[(
        "a.ts",
        "function h() {}\nfunction a(h: number) { h() }\nfunction b() { const { h } = o; h() }\nfunction c() { for (const h of xs) h() }\nfunction d() { try {} catch (h) { h() } }\nfunction e() { return (h) => h() }\nfunction f() { const [h] = o; h() }\nfunction g() { return { h: 1, h() {} } }\nfunction k(o) { return o.h() }\nfunction m() { h() }\nfunction n() { const { h } = require('./o').p; h() }\nfunction p() { const h = import('./o').then; h() }\n",
    )]);
    assert_eq!(
        dependents(&graph, "a.ts::function::h"),
        ["a.ts::function::m"]
    );
}

#[test]
fn typescript_test_blocks_use_what_they_call() {
    let graph = graph_of(&[
        ("src/cart.ts", CART_TS),
        (
            "src/cart.spec.ts",
            "import { price } from './cart';\ndescribe('cart', () => {\n  it('prices', () => { price(); });\n});\n",
        ),
    ]);
    let tests: Vec<_> = graph
        .impact_bounded("src/cart.ts::function::price", 0)
        .into_iter()
        .filter(|(node, _)| node.is_test)
        .map(|(node, _)| node.id.clone())
        .collect();
    assert_eq!(tests, ["src/cart.spec.ts::test_suite::cart::prices"]);
}

#[test]
fn an_import_inside_a_function_applies_to_that_function_only() {
    let graph = graph_of(&[
        ("x.ts", "export function p() {}\n"),
        ("y.ts", "export function p() {}\n"),
        (
            "use.ts",
            "export async function a() {\n  const { p } = await import('./x');\n  p();\n}\nexport function b() {\n  const { p } = require('./y');\n  p();\n}\nexport function c() { p() }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "x.ts::function::p"),
        ["use.ts::function::a"]
    );
    assert_eq!(
        dependents(&graph, "y.ts::function::p"),
        ["use.ts::function::b"]
    );
}

#[test]
fn a_python_import_inside_a_function_applies_to_that_function_only() {
    let graph = graph_of(&[
        ("m.py", "def p(): pass\n"),
        (
            "use.py",
            "def a():\n    from m import p\n    p()\n\ndef b():\n    p()\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "m.py::function::p"),
        ["use.py::function::a"]
    );
}

#[test]
fn a_rust_use_inside_a_function_applies_to_that_function_only() {
    let graph = graph_of(&[
        (
            "src/lib.rs",
            "mod m;\nfn a() {\n    use crate::m::p;\n    p()\n}\nfn b() { p() }\n",
        ),
        ("src/m.rs", "pub fn p() {}\n"),
    ]);
    assert_eq!(
        dependents(&graph, "src/m.rs::function::p"),
        ["src/lib.rs::function::a"]
    );
}

#[test]
fn typescript_import_equals_require_binds_a_module() {
    let graph = graph_of(&[
        ("src/cart.ts", CART_TS),
        (
            "src/use.ts",
            "import cart = require('./cart');\nexport function a() { cart.price() }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/cart.ts::function::price"),
        ["src/use.ts::function::a"]
    );
}

#[test]
fn export_star_never_forwards_the_default_export() {
    let graph = graph_of(&[
        ("src/cart.ts", CART_TS),
        ("src/index.ts", "export * from './cart';\n"),
        (
            "src/use.ts",
            "import Main from './index';\nimport { price } from './index';\nexport function a() { new Main(); price() }\n",
        ),
    ]);
    assert!(dependents(&graph, "src/cart.ts::class::Main").is_empty());
    assert_eq!(
        dependents(&graph, "src/cart.ts::function::price"),
        ["src/use.ts::function::a"]
    );
}

#[test]
fn typescript_re_exports_of_imported_bindings_are_followed() {
    let graph = graph_of(&[
        ("src/cart.ts", CART_TS),
        (
            "src/mid.ts",
            "import { price, Cart } from './cart';\nimport Main from './cart';\nexport { price, Cart as Basket };\nexport default Main;\n",
        ),
        (
            "src/use.ts",
            "import Entry, { price, Basket } from './mid';\nexport function a() { price(); new Entry(); Basket.make() }\n",
        ),
    ]);
    for id in [
        "src/cart.ts::function::price",
        "src/cart.ts::class::Cart::make.static",
    ] {
        assert_eq!(dependents(&graph, id), ["src/use.ts::function::a"], "{id}");
    }
    assert_eq!(
        dependents(&graph, "src/cart.ts::class::Main"),
        ["src/mid.ts::export::Main", "src/use.ts::function::a"]
    );
}

#[test]
fn a_namespace_member_path_follows_barrels() {
    let graph = graph_of(&[
        ("src/cart.ts", CART_TS),
        ("src/index.ts", "export * from './cart';\n"),
        (
            "src/use.ts",
            "import * as api from './index';\nexport function a() { api.Cart.make() }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/cart.ts::class::Cart::make.static"),
        ["src/use.ts::function::a"]
    );
}

#[test]
fn typescript_namespace_re_exports_bind_a_module() {
    let graph = graph_of(&[
        ("src/cart.ts", CART_TS),
        ("src/index.ts", "export * as shop from './cart';\n"),
        (
            "src/use.ts",
            "import { shop } from './index';\nexport function a() { shop.price() }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/cart.ts::function::price"),
        ["src/use.ts::function::a"]
    );
}

#[test]
fn a_re_export_specifier_depends_on_its_target() {
    let graph = graph_of(&[
        ("src/cart.ts", CART_TS),
        ("src/mid.ts", "export { price as cost } from './cart';\n"),
        (
            "src/use.ts",
            "import { cost } from './mid';\nexport function a() { cost() }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/cart.ts::function::price"),
        ["src/mid.ts::export::cost", "src/use.ts::function::a"]
    );
}

#[test]
fn typescript_qualified_type_names_are_uses() {
    let graph = graph_of(&[
        (
            "src/m.ts",
            "export namespace Outer {\n  export namespace Mid {\n    export class Inner { total() {} }\n  }\n}\n",
        ),
        (
            "src/use.ts",
            "import { Outer } from './m';\nexport function a(x: Outer.Mid.Inner) { x.total() }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, &id_of(&graph, "Inner")),
        ["src/use.ts::function::a"]
    );
}

#[test]
fn a_loop_variable_without_a_declaration_is_a_use() {
    let graph = graph_of(&[(
        "a.ts",
        "function h() {}\nfunction a(xs) { for (h of xs) {} }\nfunction b(xs) { for (const h of xs) {} }\n",
    )]);
    assert_eq!(
        dependents(&graph, "a.ts::function::h"),
        ["a.ts::function::a"]
    );
}

#[test]
fn typescript_unions_with_a_leading_pipe_type_their_one_class() {
    let graph = graph_of(&[
        ("src/cart.ts", CART_TS),
        (
            "src/use.ts",
            "import { Cart } from './cart';\nexport function a(c: | Cart | null | undefined) { c.total() }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "src/cart.ts::class::Cart::total"),
        ["src/use.ts::function::a"]
    );
}

#[test]
fn a_variable_holding_a_function_does_not_hide_its_inner_functions() {
    let graph = graph_of(&[(
        "a.ts",
        "let g = () => {\n  function inner() {}\n  function other() { inner() }\n};\n",
    )]);
    assert_eq!(
        dependents(&graph, "a.ts::variable::g::inner"),
        ["a.ts::variable::g::other"]
    );
}

#[test]
fn a_using_declaration_is_reached_by_its_readers() {
    let graph = graph_of(&[(
        "a.js",
        "using res = open();\nexport function f() { return res; }\n",
    )]);
    assert_eq!(
        dependents(&graph, "a.js::variable::res"),
        ["a.js::function::f"]
    );
}

#[test]
fn python_names_imported_by_a_package_are_reached_through_it() {
    let graph = graph_of(&[
        ("pkg/__init__.py", "from .x import y\nfrom .z import *\n"),
        ("pkg/x.py", "def y(): pass\n"),
        ("pkg/z.py", "def w(): pass\n"),
        (
            "use.py",
            "from pkg import y, w\ndef f():\n    y()\n    w()\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "pkg/x.py::function::y"),
        ["use.py::function::f"]
    );
    assert_eq!(
        dependents(&graph, "pkg/z.py::function::w"),
        ["use.py::function::f"]
    );
}

#[test]
fn a_typescript_star_export_offers_a_namespace_unless_it_is_the_default() {
    let graph = graph_of(&[
        (
            "cart.ts",
            "export function total() {}\nexport function count() {}\n",
        ),
        (
            "shop.ts",
            "import * as cart from './cart';\nexport { cart, cart as default };\n",
        ),
        ("index.ts", "export * from './shop';\n"),
        (
            "named.ts",
            "import { cart } from './index';\nfunction f() { cart.total(); }\n",
        ),
        (
            "default.ts",
            "import cart from './index';\nfunction g() { cart.count(); }\n",
        ),
        (
            "direct.ts",
            "import cart from './shop';\nfunction h() { cart.count(); }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "cart.ts::function::total"),
        ["named.ts::function::f"]
    );
    assert_eq!(
        dependents(&graph, "cart.ts::function::count"),
        ["direct.ts::function::h"]
    );
}

#[test]
fn rust_pub_use_re_exports_names_and_modules() {
    let graph = graph_of(&[
        (
            "src/lib.rs",
            "mod a;\nmod b;\npub use a::f;\npub use b::*;\nuse a::hidden;\n",
        ),
        ("src/a.rs", "pub fn f() {}\npub fn hidden() {}\n"),
        ("src/b.rs", "pub fn g() {}\n"),
        (
            "tests/t.rs",
            "use shop::{f, g, hidden};\nfn t() { f(); g(); hidden() }\n",
        ),
        ("Cargo.toml", "[package]\nname = \"shop\"\n"),
    ]);
    assert_eq!(
        dependents(&graph, "src/a.rs::function::f"),
        ["tests/t.rs::function::t"]
    );
    assert_eq!(
        dependents(&graph, "src/b.rs::function::g"),
        ["tests/t.rs::function::t"]
    );
    assert!(dependents(&graph, "src/a.rs::function::hidden").is_empty());
}

/// The uses of `Table`, a type of the crate `rules_crate`, in a crate `game`
/// of the source `game`, past the crates `app` and `facade`.
fn uses_past_a_facade(app: &str, facade: &str, game: &str) -> Vec<String> {
    let graph = graph_of(&[
        ("rules/Cargo.toml", "[package]\nname = \"rules_crate\"\n"),
        ("rules/src/lib.rs", "mod table;\npub use table::Table;\n"),
        ("rules/src/table.rs", "pub struct Table;\n"),
        ("app/Cargo.toml", "[package]\nname = \"app\"\n"),
        ("app/src/lib.rs", app),
        ("app/src/tables.rs", "pub use rules_crate::Table;\n"),
        ("facade/Cargo.toml", "[package]\nname = \"facade\"\n"),
        ("facade/src/lib.rs", facade),
        ("game/Cargo.toml", "[package]\nname = \"game\"\n"),
        ("game/src/lib.rs", game),
    ]);
    dependents(&graph, "rules/src/table.rs::struct::Table")
}

#[test]
fn a_rust_crate_re_exported_whole_offers_its_names() {
    for (app, game) in [
        (
            "pub use rules_crate as rules;\n",
            "use app::rules::Table;\nstruct Uses(Table);\n",
        ),
        (
            "pub use rules_crate;\n",
            "use app::rules_crate::Table;\nstruct Uses(Table);\n",
        ),
        (
            "pub use rules_crate as rules;\n",
            "use app::rules::*;\nstruct Uses(Table);\n",
        ),
        (
            "pub use rules_crate as rules;\n",
            "use app::rules;\nstruct Uses(rules::Table);\n",
        ),
        (
            "pub use rules_crate as rules;\n",
            "struct Uses(app::rules::Table);\n",
        ),
    ] {
        assert_eq!(
            uses_past_a_facade(app, "", game),
            ["game/src/lib.rs::struct::Uses"],
            "{app}{game}"
        );
    }
}

#[test]
fn a_rust_module_is_found_through_the_re_exports_of_another_crate() {
    for (app, facade, game) in [
        (
            "pub use rules_crate as rules;\n",
            "pub use app::*;\n",
            "use facade::rules::Table;\nstruct Uses(Table);\n",
        ),
        (
            "pub mod tables;\n",
            "pub use app::*;\n",
            "use facade::tables::Table;\nstruct Uses(Table);\n",
        ),
        (
            "pub mod tables;\n",
            "pub use app::tables as offered;\n",
            "use facade::offered::Table;\nstruct Uses(Table);\n",
        ),
        (
            "pub use rules_crate as rules;\n",
            "pub use app::rules::Table;\n",
            "use facade::Table;\nstruct Uses(Table);\n",
        ),
        (
            "pub use rules_crate as rules;\n",
            "pub use app::rules::*;\n",
            "use facade::Table;\nstruct Uses(Table);\n",
        ),
    ] {
        assert_eq!(
            uses_past_a_facade(app, facade, game),
            ["game/src/lib.rs::struct::Uses"],
            "{app}{facade}{game}"
        );
    }
}

#[test]
fn rust_crates_that_re_export_each_other_end_the_search_for_a_module() {
    assert!(
        uses_past_a_facade(
            "pub use facade::*;\n",
            "pub use app::*;\n",
            "use facade::rules::Table;\nstruct Uses(Table);\n",
        )
        .is_empty()
    );
}

#[cfg(unix)]
#[test]
fn a_file_that_is_not_text_or_cannot_be_read_is_skipped() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::TempDir::new()?;
    fs::write(directory.path().join("good.py"), "def f(): pass\n")?;
    fs::write(directory.path().join("binary.py"), [0xff, 0xfe, 0x00])?;
    assert_eq!(
        Graph::build(&every_language(), directory.path())?
            .entities()
            .len(),
        1
    );
    let blocked = directory.path().join("blocked.py");
    fs::write(&blocked, "def g(): pass\n")?;
    fs::set_permissions(&blocked, fs::Permissions::from_mode(0o000))?;
    let built = Graph::build(&every_language(), directory.path());
    fs::set_permissions(&blocked, fs::Permissions::from_mode(0o644))?;
    assert_eq!(built?.entities().len(), 1);
    Ok(())
}

#[test]
fn an_extended_config_the_walk_skips_is_read_from_the_worktree() -> Result<()> {
    let directory = tempfile::TempDir::new()?;
    let root = directory.path();
    fs::create_dir_all(root.join(".config"))?;
    fs::create_dir_all(root.join("src"))?;
    fs::write(
        root.join(".config/base.json"),
        "{\"compilerOptions\": {\"paths\": {\"@/*\": [\"../src/*\"]}}}",
    )?;
    fs::write(
        root.join("tsconfig.json"),
        "{\"extends\": [\"./.config/missing.json\", \"./.config/base.json\"]}",
    )?;
    fs::write(root.join("src/a.ts"), "export function a() {}\n")?;
    fs::write(
        root.join("use.ts"),
        "import { a } from '@/a';\nexport function u() { a() }\n",
    )?;
    let graph = Graph::build(&every_language(), root)?;
    assert_eq!(
        dependents(&graph, "src/a.ts::function::a"),
        ["use.ts::function::u"]
    );
    assert_eq!(
        graph.tree_reads().keys().collect::<Vec<_>>(),
        [".config/base.json", ".config/missing.json"]
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn an_extended_pipe_is_not_read() -> Result<()> {
    let directory = tempfile::TempDir::new()?;
    let root = directory.path();
    let made = std::process::Command::new("mkfifo")
        .arg(root.join("pipe.json"))
        .status()?;
    assert!(made.success());
    fs::write(root.join("tsconfig.json"), "{\"extends\": \"./pipe.json\"}")?;
    fs::write(root.join("a.ts"), "import { x } from 'x';\n")?;
    let graph = Graph::build(&every_language(), root)?;
    assert_eq!(graph.tree_reads().get("pipe.json"), Some(&None));
    Ok(())
}

#[test]
fn data_formats_have_no_entities_in_the_graph() {
    let graph = graph_of(&[
        ("a.json", "{\"a\": 1}\n"),
        ("b.md", "# Title\n"),
        ("c.py", "def f(): pass\n"),
    ]);
    assert_eq!(graph.entities().len(), 1);
}

#[test]
fn a_graph_lists_the_entities_of_a_file() {
    let graph = graph_of(&[
        ("a.py", "def a(): pass\ndef b(): pass\n"),
        ("b.py", "def c(): pass\n"),
    ]);
    let names = |file| {
        graph
            .file_entities(file)
            .iter()
            .map(|node| node.name.as_str())
            .collect::<Vec<_>>()
    };
    assert_eq!(names("a.py"), ["a", "b"]);
    assert_eq!(names("b.py"), ["c"]);
    assert!(names("c.py").is_empty());
}

const CART_H: &str = "#pragma once\n#include <vector>\n#include \"item.h\"\nnamespace shop {\nclass Cart {\npublic:\n    explicit Cart(int id);\n    void add(const Item& item);\n    void add(const Item& item, int count);\n    int total() const;\n    int size() const { return total(); }\n    static Cart* make();\nprivate:\n    std::vector<Item> items_;\n};\nint round(int amount);\n}\n";
const ITEM_H: &str = "#pragma once\nnamespace shop {\nstruct Item {\n    int price() const { return cents; }\n    int cents;\n};\n}\n";
const CART_CPP: &str = "#include \"cart.h\"\nnamespace shop {\nnamespace {\nint tax(int amount) { return amount; }\n}\nCart::Cart(int id) {}\nvoid Cart::add(const Item& item) { items_.push_back(item); }\nvoid Cart::add(const Item& item, int count) { add(item); }\nint Cart::total() const {\n    int sum = 0;\n    for (const auto& item : items_) sum += item.price();\n    return round(tax(sum));\n}\nCart* Cart::make() { return new Cart(1); }\n}\nint shop::round(int amount) { return amount; }\n";

#[test]
fn cpp_callers_reach_the_declaration_and_the_definition() {
    let graph = graph_of(&[
        ("src/cart.h", CART_H),
        ("src/item.h", ITEM_H),
        ("src/cart.cpp", CART_CPP),
        (
            "app/main.cpp",
            "#include \"cart.h\"\n#include <memory>\nusing namespace shop;\nint run(const Cart& cart) { return cart.total(); }\nint walk(Cart* cart) { return cart->total(); }\nint own(std::unique_ptr<shop::Cart> cart) { return (*cart).total() + cart->size(); }\nint built() { Cart cart(1); return cart.total(); }\nint made() { auto cart = Cart::make(); return cart->total(); }\nint many(const std::vector<Cart*>& carts) { return carts[0]->total(); }\nint shared() { return std::make_shared<Cart>(2)->total(); }\nint rounded() { return shop::round(1); }\n",
        ),
    ]);
    let callers = [
        "app/main.cpp::function::run(const Cart&)",
        "app/main.cpp::function::walk(Cart*)",
        "app/main.cpp::function::own(std::unique_ptr<shop::Cart>)",
        "app/main.cpp::function::built()",
        "app/main.cpp::function::made()",
        "app/main.cpp::function::many(const std::vector<Cart*>&)",
        "app/main.cpp::function::shared()",
        "src/cart.h::namespace::shop::Cart::size()const",
    ];
    assert_eq!(
        dependents(&graph, "src/cart.h::namespace::shop::Cart::total()const"),
        callers
    );
    assert_eq!(
        dependents(&graph, "src/cart.cpp::namespace::shop::Cart::total()const"),
        callers
    );
    let total = "src/cart.cpp::namespace::shop::Cart::total()const";
    for used in [
        "src/item.h::namespace::shop::Item::price()const",
        "src/cart.h::namespace::shop::round(int)",
        "src/cart.cpp::method::shop::round(int)",
        "src/cart.cpp::namespace::shop::(anonymous namespace)::tax(int)",
    ] {
        assert!(
            dependents(&graph, used).contains(&total.to_owned()),
            "{used}"
        );
    }
    assert_eq!(
        dependents(&graph, "src/cart.h::namespace::shop::Cart::Cart(int)"),
        [
            "app/main.cpp::function::built()",
            "app/main.cpp::function::shared()",
            "src/cart.cpp::namespace::shop::Cart::make()",
        ]
    );
    assert_eq!(
        dependents(
            &graph,
            "src/cart.h::namespace::shop::Cart::add(const Item&)"
        ),
        ["src/cart.cpp::namespace::shop::Cart::add(const Item&,int)"]
    );
}

#[test]
fn a_cpp_name_means_only_what_the_file_includes() {
    let graph = graph_of(&[
        ("a.h", "int parse(int text);\nextern int limit;\n"),
        (
            "a.c",
            "#include \"a.h\"\nint limit = 3;\nstatic int next(void) { return 1; }\nint parse(int text) { return next(); }\n",
        ),
        (
            "b.c",
            "static int next(void) { return 2; }\nstatic int parse(int text) { return next(); }\nint run(void) { return parse(1); }\n",
        ),
        (
            "c.c",
            "#include \"a.h\"\nint walk(void) { return parse(limit); }\nint stray(void) { return next(); }\n",
        ),
        ("d.c", "int lost(void) { return parse(1); }\n"),
        (
            "e.c",
            "int parse(int text);\nint found(void) { return parse(1); }\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "a.c::function::parse(int)"),
        ["c.c::function::walk()", "e.c::function::found()"]
    );
    assert_eq!(
        dependents(&graph, "b.c::function::parse(int)"),
        ["b.c::function::run()"]
    );
    assert_eq!(
        dependents(&graph, "a.c::function::next()"),
        ["a.c::function::parse(int)"]
    );
    assert_eq!(
        dependents(&graph, "a.c::variable::limit"),
        ["c.c::function::walk()"]
    );
}

#[test]
fn cpp_overrides_are_reached_through_their_base() {
    let graph = graph_of(&[
        (
            "shape.h",
            "#pragma once\nstruct Shape {\n    virtual int area() const = 0;\n    int twice() const { return area() * 2; }\n};\nstruct Square : public Shape {\n    int area() const override;\n    int side;\n};\n",
        ),
        (
            "shape.cpp",
            "#include \"shape.h\"\nint Square::area() const { return side; }\n",
        ),
        (
            "main.cpp",
            "#include \"shape.h\"\nint run(const Shape& shape) { return shape.area(); }\nint walk(Square square) { return square.twice(); }\n",
        ),
    ]);
    assert_eq!(
        dispatchers(&graph, "shape.cpp::method::Square::area()const"),
        ["shape.h::struct::Shape::area()const"]
    );
    assert!(calls(
        &graph,
        "shape.h::struct::Shape::area()const",
        "run(const Shape&)"
    ));
    assert!(calls(
        &graph,
        "shape.h::struct::Shape::twice()const",
        "walk(Square)"
    ));
}

#[test]
fn c_types_are_found_by_their_tag_their_alias_and_their_values() {
    let graph = graph_of(&[
        (
            "cart.h",
            "#ifndef CART_H\n#define CART_H\n#define CART_MAX 10\ntypedef struct cart { int total; } cart_t;\ntypedef struct { int cents; } money_t;\nenum state { OPEN, CLOSED };\ntypedef struct cart *cart_ref;\nstruct hidden;\n#endif\n",
        ),
        ("hidden.h", "struct hidden { int secret; };\n"),
        (
            "main.c",
            "#include \"cart.h\"\nint a(struct cart *cart) { return cart->total; }\nint b(cart_t cart) { return cart.total; }\nint c(void) { return CLOSED; }\nint d(void) { return CART_MAX; }\nint e(money_t money) { return money.cents; }\nint f(cart_ref cart) { return cart->total; }\nint g(struct hidden *hidden) { return 1; }\n",
        ),
    ]);
    let named = |id: &str| -> Vec<String> {
        dependents(&graph, id)
            .into_iter()
            .filter_map(|id| Some(id.rsplit_once("::")?.1.chars().take(1).collect()))
            .collect()
    };
    assert_eq!(named("cart.h::struct::cart"), ["c", "a", "b", "f"]);
    assert_eq!(named("cart.h::enum::state"), ["c"]);
    assert_eq!(named("cart.h::macro::CART_MAX"), ["d"]);
    assert_eq!(named("cart.h::struct::money_t"), ["e"]);
    assert_eq!(named("hidden.h::struct::hidden"), ["g"]);
}

#[test]
fn a_cpp_class_can_be_defined_apart_from_the_one_around_it() {
    let graph = graph_of(&[
        (
            "cart.h",
            "#pragma once\nnamespace shop {\nclass Cart {\npublic:\n    void load();\n    template <typename T> T as();\nprivate:\n    struct Impl;\n    Impl* impl_;\n};\n}\n#include \"cart.inl\"\n",
        ),
        (
            "cart.inl",
            "namespace shop {\ntemplate <typename T> T Cart::as() { load(); return T(); }\n}\n",
        ),
        (
            "cart.cpp",
            "#include \"cart.h\"\nusing namespace shop;\nnamespace shop {\nstruct Cart::Impl {\n    void read();\n    int rows;\n};\nvoid Cart::Impl::read() { rows = 1; }\nvoid Cart::load() { impl_->read(); }\n}\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "cart.cpp::namespace::shop::Cart::Impl::read()#2"),
        ["cart.cpp::namespace::shop::Cart::load()"]
    );
    assert_eq!(
        dependents(&graph, "cart.cpp::namespace::shop::Cart::load()"),
        ["cart.inl::namespace::shop::Cart::as()"]
    );
}

#[test]
fn naming_what_is_in_a_nested_namespace_is_no_use_of_it() {
    let graph = graph_of(&[(
        "a.cpp",
        "namespace shop {\nnamespace detail {\nint tax(int amount) { return amount; }\n}\nint total() { return detail::tax(1); }\n}\n",
    )]);
    assert!(calls(
        &graph,
        "a.cpp::namespace::shop::detail::tax(int)",
        "total()"
    ));
    assert!(dependents(&graph, "a.cpp::namespace::shop::detail").is_empty());
}

#[test]
fn c_aliases_that_lead_to_themselves_end() {
    let graph = graph_of(&[(
        "cart.c",
        "typedef struct cart cart;\nstruct cart { int total; };\ntypedef there here;\ntypedef here there;\nusing loop = loop::next;\nint turn(loop *loop) { return loop->total; }\nint run(cart *cart) { return cart->total; }\nint walk(here *here) { return here->total; }\n",
    )]);
    assert!(calls(&graph, "cart.c::struct::cart", "run(cart*)"));
    assert!(!calls(&graph, "cart.c::struct::cart", "walk(here*)"));
}

#[test]
fn the_values_of_a_c_enum_without_a_name_are_not_the_class_around_it() {
    let graph = graph_of(&[(
        "a.cpp",
        "class Buffer {\npublic:\n    enum { size = 8 };\n};\ntypedef enum { OPEN, CLOSED } state;\nint size = 3;\nint run() { return size; }\nint walk() { return Buffer::size; }\nstate next() { return CLOSED; }\nint is_open(int now) { return now == OPEN; }\n",
    )]);
    assert_eq!(
        dependents(&graph, "a.cpp::class::Buffer"),
        ["a.cpp::function::walk()"]
    );
    assert_eq!(
        dependents(&graph, "a.cpp::enum::state"),
        ["a.cpp::function::next()", "a.cpp::function::is_open(int)"]
    );
}

#[test]
fn a_local_that_takes_the_name_of_what_it_is_given_uses_it() {
    for (file, source, used, user) in [
        (
            "a.go",
            "package a\n\nfunc total() int { return 1 }\n\nfunc run() int {\n\ttotal := total()\n\treturn total\n}\n",
            "a.go::function::total",
            "run",
        ),
        (
            "c.go",
            "package c\n\nfunc items() []int { return nil }\n\nfunc run() {\n\tfor _, items := range items() {\n\t\tprintln(items)\n\t}\n}\n",
            "c.go::function::items",
            "run",
        ),
        (
            "a.lua",
            "local function total() return 1 end\nlocal function run()\n  local total = total()\n  return total\nend\n",
            "a.lua::function::total",
            "run",
        ),
    ] {
        let graph = graph_of(&[(file, source)]);
        assert!(calls(&graph, used, user), "{file}");
    }
}

#[test]
fn a_name_declared_to_be_of_the_whole_program_is_no_local() {
    let graph = graph_of(&[
        (
            "a.c",
            "int total = 1;\nint run(void) {\n    extern int total;\n    return total;\n}\nint walk(void) {\n    int total = 2;\n    return total;\n}\n",
        ),
        (
            "a.py",
            "def total():\n    return 1\n\n\ndef run():\n    global total\n    print(total())\n    total = None\n\n\ndef walk():\n    total = 2\n    return total\n",
        ),
    ]);
    assert_eq!(
        dependents(&graph, "a.c::variable::total"),
        ["a.c::function::run()"]
    );
    assert_eq!(
        dependents(&graph, "a.py::function::total"),
        ["a.py::function::run"]
    );
}

#[test]
fn a_constant_in_a_rust_pattern_is_a_use_of_it() {
    let graph = graph_of(&[(
        "a.rs",
        "const MAX: u32 = 3;\nfn run(count: u32) -> u32 {\n    match count {\n        MAX => 0,\n        other => other,\n    }\n}\nfn walk(count: Option<u32>) -> bool {\n    matches!(count, None) || if let Some(MAX) = count { true } else { false }\n}\n",
    )]);
    assert_eq!(
        dependents(&graph, "a.rs::constant::MAX"),
        ["a.rs::function::run", "a.rs::function::walk"]
    );
}

#[test]
fn a_typescript_namespace_is_a_scope() {
    let rules = "export function total() {}\nexport class Table { put() {} }\n";
    for (case, shop, cart, id, expected) in [
        (
            "an exported alias",
            "import * as rules from './rules';\nexport namespace Shop { export import total = rules.total; }\n",
            "import { Shop } from './shop';\nfunction f() { Shop.total(); }\n",
            "rules.ts::function::total",
            &["cart.ts::function::f", "shop.ts::internal_module::Shop"][..],
        ),
        (
            "an alias of a namespace",
            "import * as rules from './rules';\nexport namespace Shop { export import all = rules; }\n",
            "import { Shop } from './shop';\nfunction f() { Shop.all.total(); }\n",
            "rules.ts::function::total",
            &["cart.ts::function::f"][..],
        ),
        (
            "an alias used in its namespace",
            "import * as rules from './rules';\nnamespace Shop { import total = rules.total; function f() { total(); } }\n",
            "",
            "rules.ts::function::total",
            &[
                "shop.ts::internal_module::Shop",
                "shop.ts::internal_module::Shop::f",
            ][..],
        ),
        (
            "an alias of a type",
            "import * as rules from './rules';\nexport namespace Shop { export import Desk = rules.Table; }\n",
            "import { Shop } from './shop';\nfunction f(desk: Shop.Desk) { desk.put(); }\n",
            "rules.ts::class::Table::put",
            &["cart.ts::function::f"][..],
        ),
        (
            "an alias in a file",
            "import * as rules from './rules';\nimport total = rules.total;\nfunction f() { total(); }\n",
            "",
            "rules.ts::function::total",
            &["shop.ts::function::f"][..],
        ),
        (
            "an alias of a sibling",
            "namespace Shop { export function pay() {} }\nimport pay = Shop.pay;\nfunction f() { pay(); }\n",
            "",
            "shop.ts::internal_module::Shop::pay",
            &["shop.ts::function::f"][..],
        ),
        (
            "a name of the file",
            "function pay() {}\nnamespace Shop { function f() { pay(); } }\n",
            "",
            "shop.ts::function::pay",
            &["shop.ts::internal_module::Shop::f"][..],
        ),
        (
            "an import of the file",
            "import { total } from './rules';\nnamespace Shop { function f() { total(); } }\n",
            "",
            "rules.ts::function::total",
            &["shop.ts::internal_module::Shop::f"][..],
        ),
        (
            "a sibling",
            "namespace Shop { export function pay() {}\nfunction f() { pay(); } }\n",
            "",
            "shop.ts::internal_module::Shop::pay",
            &["shop.ts::internal_module::Shop::f"][..],
        ),
        (
            "a sibling type",
            "namespace Shop { export class Cart { add() {} }\nfunction f(cart: Cart) { cart.add(); } }\n",
            "",
            "shop.ts::internal_module::Shop::Cart::add",
            &["shop.ts::internal_module::Shop::f"][..],
        ),
        (
            "a sibling in another part",
            "namespace Shop { export function pay() {} }\nnamespace Shop { function f() { pay(); } }\n",
            "",
            "shop.ts::internal_module::Shop#1::pay",
            &["shop.ts::internal_module::Shop#2::f"][..],
        ),
        (
            "a member",
            "export namespace Shop { export function pay() {} }\n",
            "import { Shop } from './shop';\nfunction f() { Shop.pay(); }\n",
            "shop.ts::internal_module::Shop::pay",
            &["cart.ts::function::f"][..],
        ),
        (
            "a member of a class of that name",
            "export class Shop { static open() {} }\nexport namespace Shop { export function pay() {} }\n",
            "import { Shop } from './shop';\nfunction f() { Shop.open(); Shop.pay(); }\n",
            "shop.ts::class::Shop::open.static",
            &["cart.ts::function::f"][..],
        ),
        (
            "a member beside a class of that name",
            "export class Shop { static open() {} }\nexport namespace Shop { export function pay() {} }\n",
            "import { Shop } from './shop';\nfunction f() { Shop.open(); Shop.pay(); }\n",
            "shop.ts::internal_module::Shop::pay",
            &["cart.ts::function::f"][..],
        ),
        (
            "a type",
            "export namespace Shop { export class Cart { add() {} } }\n",
            "import { Shop } from './shop';\nfunction f(cart: Shop.Cart) { cart.add(); }\n",
            "shop.ts::internal_module::Shop::Cart::add",
            &["cart.ts::function::f"][..],
        ),
        (
            "a type of the file around it",
            "class Cart { add() {} }\nnamespace Shop { export namespace Till { function f(cart: Cart) { cart.add(); } } }\n",
            "",
            "shop.ts::class::Cart::add",
            &["shop.ts::internal_module::Shop::Till::f"][..],
        ),
        (
            "an array of a type of the file around it",
            "interface Cart { add(): void }\nnamespace Shop { function f() { const carts: Cart[] = [];\nfor (const cart of carts) cart.add(); } }\n",
            "",
            "shop.ts::interface::Cart::add",
            &["shop.ts::internal_module::Shop::f"][..],
        ),
        (
            "an array that a namespace holds",
            "interface Cart { add(): void }\nnamespace Shop { const carts: Cart[] = [];\nfunction f() { for (const cart of carts) cart.add(); } }\n",
            "",
            "shop.ts::interface::Cart::add",
            &["shop.ts::internal_module::Shop::f"][..],
        ),
        (
            "a type that shares its name",
            "interface Cart { add(): void }\nnamespace Cart { export function f(cart: Cart) { cart.add(); } }\n",
            "",
            "shop.ts::interface::Cart::add",
            &["shop.ts::internal_module::Cart::f"][..],
        ),
        (
            "a name of the ambient module around it",
            "declare module 'shop' { interface Cart {}\nnamespace Till { function f(cart: Cart): void; } }\n",
            "",
            "shop.ts::module::'shop'::Cart",
            &["shop.ts::module::'shop'::Till::f"][..],
        ),
        (
            "a type that shares its name, through an import of all",
            "export interface Cart { add(): void }\nexport namespace Cart { export function make() {} }\n",
            "import * as all from './shop';\nfunction f(cart: all.Cart) { cart.add(); all.Cart.make(); }\n",
            "shop.ts::interface::Cart::add",
            &["cart.ts::function::f"][..],
        ),
        (
            "a member beside a type of its name, through an import of all",
            "export interface Cart { add(): void }\nexport namespace Cart { export function make() {} }\n",
            "import * as all from './shop';\nfunction f(cart: all.Cart) { cart.add(); all.Cart.make(); }\n",
            "shop.ts::internal_module::Cart::make",
            &["cart.ts::function::f"][..],
        ),
        (
            "a type in another ambient module",
            "declare module 'shop' { namespace Till { interface Cart {} } }\ndeclare module 'shop/all' { import { Till } from 'shop';\nfunction f(cart: Till.Cart): void; }\n",
            "",
            "shop.ts::module::'shop'::Till::Cart",
            &["shop.ts::module::'shop/all'::f"][..],
        ),
        (
            "a type of the same file",
            "export namespace Shop { export class Cart { add() {} } }\nfunction f(cart: Shop.Cart) { cart.add(); }\n",
            "",
            "shop.ts::internal_module::Shop::Cart::add",
            &["shop.ts::function::f"][..],
        ),
        (
            "a supertype",
            "export namespace Shop { export class Cart { add() {} } }\n",
            "import { Shop } from './shop';\nclass Big extends Shop.Cart { f() { this.add(); } }\n",
            "shop.ts::internal_module::Shop::Cart::add",
            &["cart.ts::class::Big::f"][..],
        ),
        (
            "a new value",
            "export namespace Shop { export class Cart { add() {} } }\n",
            "import { Shop } from './shop';\nfunction f() { new Shop.Cart().add(); }\n",
            "shop.ts::internal_module::Shop::Cart::add",
            &["cart.ts::function::f"][..],
        ),
        (
            "a dotted one",
            "export namespace Shop.Till { export function pay() {} }\n",
            "import { Shop } from './shop';\nfunction f() { Shop.Till.pay(); }\n",
            "shop.ts::internal_module::Shop.Till::pay",
            &["cart.ts::function::f"][..],
        ),
        (
            "a constant",
            "export namespace Shop { export const pay = () => 1; }\n",
            "import { Shop } from './shop';\nfunction f() { Shop.pay(); }\n",
            "shop.ts::internal_module::Shop::pay",
            &["cart.ts::function::f"][..],
        ),
        (
            "a type through an import of all",
            "export namespace Shop { export class Cart { add() {} } }\n",
            "import * as all from './shop';\nfunction f(cart: all.Shop.Cart) { cart.add(); }\n",
            "shop.ts::internal_module::Shop::Cart::add",
            &["cart.ts::function::f"][..],
        ),
        (
            "a nested one",
            "export namespace Shop { export namespace Till { export function pay() {} } }\n",
            "import { Shop } from './shop';\nfunction f() { Shop.Till.pay(); }\n",
            "shop.ts::internal_module::Shop::Till::pay",
            &["cart.ts::function::f"][..],
        ),
    ] {
        let graph = graph_of(&[("rules.ts", rules), ("shop.ts", shop), ("cart.ts", cart)]);
        assert!(graph.entity(id).is_some(), "no entity {id}");
        assert_eq!(dependents(&graph, id), expected, "{case}");
    }
}

#[test]
fn what_is_in_one_typescript_namespace_is_not_seen_from_another() {
    for (shop, id) in [
        (
            "namespace Shop { export function pay() {} }\nnamespace Till { function pay() {}\nfunction f() { pay(); } }\n",
            "shop.ts::internal_module::Shop::pay",
        ),
        (
            "function pay() {}\nnamespace Till { function pay() {}\nfunction f() { pay(); } }\n",
            "shop.ts::function::pay",
        ),
        (
            "namespace Shop { export class Cart { add() {} } }\nnamespace Till { class Cart { add() {} }\nfunction f(cart: Cart) { cart.add(); } }\n",
            "shop.ts::internal_module::Shop::Cart::add",
        ),
        (
            "namespace Shop { export function pay() {} }\nfunction f() { pay(); }\n",
            "shop.ts::internal_module::Shop::pay",
        ),
    ] {
        let graph = graph_of(&[("shop.ts", shop)]);
        assert!(graph.entity(id).is_some(), "no entity {id}");
        assert_eq!(dependents(&graph, id), [""; 0], "{shop}");
    }
}

#[test]
fn a_method_of_an_impl_for_an_alias_is_one_of_the_type() {
    let shapes = "pub struct Table;\npub type Desk = Table;\npub type Shelf = Desk;\n";
    for uses in ["Desk", "Shelf", "Table"] {
        let desk =
            format!("use crate::shapes::{uses};\nimpl {uses} {{ pub fn take(&self) {{}} }}\n");
        for taken in ["Desk", "Shelf", "Table"] {
            let user =
                format!("use crate::shapes::{taken};\nfn f(table: &{taken}) {{ table.take(); }}\n");
            let graph = graph_of(&[
                ("lib.rs", "mod shapes;\nmod desk;\nmod user;\n"),
                ("shapes.rs", shapes),
                ("desk.rs", &desk),
                ("user.rs", &user),
            ]);
            assert_eq!(
                dependents(&graph, &format!("desk.rs::impl::{uses}::take")),
                ["user.rs::function::f"],
                "impl {uses}, used as {taken}"
            );
        }
    }
}

#[test]
fn a_rust_module_can_re_export_its_own_name() {
    let graph = graph_of(&[
        (
            "lib.rs",
            "mod rules;\nmod user;\npub mod make { pub use crate::rules::make; }\n",
        ),
        ("rules.rs", "pub fn make() {}\n"),
        ("user.rs", "use crate::make::make;\nfn f() { make(); }\n"),
    ]);
    assert!(
        dependents(&graph, "rules.rs::function::make").contains(&"user.rs::function::f".to_owned())
    );
}

#[test]
fn a_rust_target_with_a_path_of_its_own_is_a_crate_root() {
    let app = "mod cart;\npub fn build() {}\n";
    let cart = "mod item;\nfn build() {}\nfn f() { crate::build(); item::add(); }\n";
    for manifest in [
        "[package]\nname = \"app\"\n\n[[bin]]\nname = \"app\"\npath = \"src/app.rs\"\n",
        "[package]\nname = \"app\"\n\n[[bin]]\nname = \"app\"\npath = \"./src/app.rs\"\n",
        "[package]\nname = \"app\"\n\n[[example]]\nname = \"app\"\npath = \"src/app.rs\"\n",
    ] {
        let graph = graph_of(&[
            ("Cargo.toml", manifest),
            ("src/app.rs", app),
            ("src/cart.rs", cart),
            ("src/cart/item.rs", "pub fn add() {}\n"),
            ("src/item.rs", "pub fn add() {}\n"),
        ]);
        for (id, expected) in [
            (
                "src/app.rs::function::build",
                &["src/cart.rs::function::f"][..],
            ),
            ("src/cart.rs::function::build", &[]),
            (
                "src/cart/item.rs::function::add",
                &["src/cart.rs::function::f"],
            ),
            ("src/item.rs::function::add", &[]),
        ] {
            assert_eq!(dependents(&graph, id), expected, "{id}");
        }
    }
}

#[test]
fn a_rust_crate_without_a_known_root_does_not_take_a_module_for_it() {
    let graph = graph_of(&[
        ("src/app.rs", "mod cart;\npub fn build() {}\n"),
        (
            "src/cart.rs",
            "mod item;\nfn build() {}\nfn f() { crate::build(); item::add(); }\n",
        ),
        ("src/cart/item.rs", "pub fn add() {}\n"),
        ("src/item.rs", "pub fn add() {}\n"),
    ]);
    for (id, expected) in [
        (
            "src/app.rs::function::build",
            &["src/cart.rs::function::f"][..],
        ),
        ("src/cart.rs::function::build", &[]),
        (
            "src/cart/item.rs::function::add",
            &["src/cart.rs::function::f"],
        ),
        ("src/item.rs::function::add", &[]),
    ] {
        assert_eq!(dependents(&graph, id), expected, "{id}");
    }
}

#[test]
fn a_typescript_alias_is_found_whatever_the_order_of_the_files() {
    let app = "import * as lib from './lib';\nimport Cart = lib.shop.Cart;\nfunction f(cart: Cart) { cart.add(); }\n";
    for name in ["app", "main"] {
        let graph = graph_of(&[
            (&format!("{name}.ts"), app),
            ("lib.ts", "export * as shop from './shop';\n"),
            ("shop.ts", "export class Cart { add() {} }\n"),
        ]);
        assert_eq!(
            dependents(&graph, "shop.ts::class::Cart::add"),
            [format!("{name}.ts::function::f")]
        );
    }
    let graph = graph_of(&[(
        "shop.ts",
        "namespace Shop { export namespace Till { export function pay() {} } }\nimport pay = Tills.pay;\nimport Tills = Shop.Till;\nfunction f() { pay(); }\n",
    )]);
    assert_eq!(
        dependents(&graph, "shop.ts::internal_module::Shop::Till::pay"),
        ["shop.ts::function::f"]
    );
}

#[test]
fn a_module_that_a_typescript_namespace_imports_hides_the_name_outside() {
    let graph = graph_of(&[
        ("rules.ts", "export function total() {}\n"),
        (
            "shop.ts",
            "import * as rules from './rules';\nfunction util() {}\nnamespace Shop { import util = rules;\nexport function f() { util.total(); } }\n",
        ),
    ]);
    assert_eq!(dependents(&graph, "shop.ts::function::util"), [""; 0]);
    assert_eq!(
        dependents(&graph, "rules.ts::function::total"),
        ["shop.ts::internal_module::Shop::f"]
    );
}

#[test]
fn the_files_of_a_rust_package_reach_other_crates_whatever_its_root_is_called() {
    let tool = "[package]\nname = \"tool\"\n\n[lib]\npath = \"./tool.rs\"\n";
    let user = "fn f() { tool::run(); }\n";
    for (manifest, file) in [
        (
            "[[bin]]\nname = \"app\"\npath = \"src/app.rs\"\n",
            "app/build.rs",
        ),
        ("", "app/other.rs"),
    ] {
        let graph = graph_of(&[
            ("tool/Cargo.toml", tool),
            ("tool/tool.rs", "pub fn run() {}\n"),
            (
                "app/Cargo.toml",
                &format!("[package]\nname = \"app\"\n\n{manifest}"),
            ),
            (file, user),
        ]);
        assert_eq!(
            dependents(&graph, "tool/tool.rs::function::run"),
            [format!("{file}::function::f")]
        );
    }
}

#[test]
fn a_rust_module_beside_several_targets_is_of_the_binary() {
    let graph = graph_of(&[
        (
            "Cargo.toml",
            "[package]\nname = \"app\"\n\n[[bin]]\nname = \"app\"\npath = \"main.rs\"\n\n[[test]]\nname = \"all\"\npath = \"runner.rs\"\n",
        ),
        ("main.rs", "mod cart;\nfn build() {}\n"),
        ("runner.rs", "fn build() {}\n"),
        ("cart.rs", "fn f() { crate::build(); }\n"),
    ]);
    assert_eq!(
        dependents(&graph, "main.rs::function::build"),
        ["cart.rs::function::f"]
    );
}

#[test]
fn a_typescript_alias_of_a_global_uses_it() {
    for (source, id, expected) in [
        (
            "declare module 'buffer' {\n  export import atob = globalThis.atob;\n  global { function atob(data: string): string; }\n}\n",
            "buffer.d.ts::module::'buffer'::atob",
            "buffer.d.ts::module::'buffer'",
        ),
        (
            "declare function atob(data: string): string;\nimport decode = globalThis.atob;\nfunction f() { decode(''); }\n",
            "buffer.d.ts::function::atob",
            "buffer.d.ts::function::f",
        ),
    ] {
        let graph = graph_of(&[("buffer.d.ts", source)]);
        assert_eq!(dependents(&graph, id), [expected]);
    }
}
