use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::LazyLock;

use tree_sitter::{Language as Grammar, Query};

use serde::Deserialize;

use semdiff_lang_api::extract::{Entity, Extractor, Found, Name};
use semdiff_lang_api::syntax::{Syntax, SyntaxNode as Node, is_comment};
use semdiff_lang_api::{
    Anchor, Body, Chain, ChainSyntax, Export, Field, FileIndex, GraphRules, Implements, Import,
    LanguageGraph, LanguageInfo, LanguagePlugin, Locals, Manifest, Qualifier, References, Scoping,
    Slot, TestCandidate, UsedAs, Visit, ancestors, chain, directory_of, is_async, join, relative,
    statements, unwrap_generic, walk_scoped,
};

pub static PLUGINS: &[&dyn LanguagePlugin] = &[&Rust];

struct Rust;

static GRAMMAR: LazyLock<Grammar> = LazyLock::new(|| tree_sitter_rust::LANGUAGE.into());
static HIGHLIGHTS: LazyLock<Option<Query>> =
    LazyLock::new(|| semdiff_lang_api::compile_query(&GRAMMAR, tree_sitter_rust::HIGHLIGHTS_QUERY));

static INFO: LanguageInfo = LanguageInfo {
    string_text_kinds: &["string_content"],
    statement_block_kinds: &["block"],
    identifier_kinds: &[
        "identifier",
        "type_identifier",
        "shorthand_field_identifier",
    ],
    ..LanguageInfo::new("rust", "Rust", &["rs"])
};

static RULES: GraphRules = GraphRules {
    owner_kinds: &["impl", "trait"],

    paths_through_modules: true,
    scope_kinds: &["module"],
    ..GraphRules::DEFAULT
};

impl LanguagePlugin for Rust {
    fn info(&self) -> &LanguageInfo {
        &INFO
    }

    fn graph(&self) -> Option<&dyn LanguageGraph> {
        Some(self)
    }

    /// An `impl` is named by its type.
    fn name_field(&self, kind: &str) -> &'static str {
        if kind == "impl_item" { "type" } else { "name" }
    }

    fn grammar(&self) -> &'static Grammar {
        &GRAMMAR
    }

    fn highlights_query(&self) -> Option<&'static Query> {
        HIGHLIGHTS.as_ref()
    }

    fn extract_entities(&self, path: &str, syntax: &Syntax) -> Option<Vec<Entity>> {
        let mut extractor = Extractor::code(path, syntax.source(), self.info().comments)
            .methods_in(&["impl", "trait"]);
        extractor.walk(syntax.root(), rust_item);
        Some(extractor.finish())
    }

    fn file_body(&self, syntax: &Syntax) -> Body {
        Body {
            collection: None,
            head_end: 0,
            statements: rust_statements(syntax.root()),
        }
    }

    fn body_statements(&self, body: Node) -> Vec<(Range<usize>, u16)> {
        rust_statements(body)
    }

    /// A block's tail expression: an expression that is not a statement. A
    /// block-like expression followed by more is an `expression_statement`.
    /// A macro call ends a block too, but tree-sitter gives the statement
    /// `m!(x);` the same kind, so it is left out.
    fn ends_block(&self, kind: &str) -> bool {
        kind.ends_with("_expression")
            || kind.ends_with("_literal")
            || kind.ends_with("_identifier")
            || matches!(
                kind,
                "identifier" | "self" | "block" | "unsafe_block" | "async_block" | "const_block"
            )
    }

    fn is_block_statement(&self, kind: &str) -> bool {
        matches!(
            kind,
            "block"
                | "unsafe_block"
                | "async_block"
                | "const_block"
                | "if_expression"
                | "for_expression"
                | "while_expression"
                | "loop_expression"
                | "match_expression"
        )
    }
}

impl LanguageGraph for Rust {
    fn rules(&self) -> &GraphRules {
        &RULES
    }

    /// A function marked `#[test]` (or `#[tokio::test]`, ...) is a test
    /// wherever it is, also beside the code it tests.
    fn is_test(&self, candidate: &TestCandidate) -> bool {
        candidate
            .declaration
            .lines()
            .map(str::trim)
            .take_while(|line| line.starts_with("#[") || line.starts_with("//"))
            .any(is_test_attribute)
    }

    fn references(&self, syntax: &Syntax) -> References {
        let mut found = References::default();
        walk_scoped(
            (syntax.root(), Context::default()),
            &mut found,
            &["function_item"],
            &SCOPING,
            walk,
            |(function, context), bound| {
                let context = context.inside(function);
                let bounds = generic_bounds(&context);
                bind_locals(function, &bounds, bound);
            },
            |_, _| None,
        );
        found
    }

    /// A path of modules (`crate.a.b`, `self.a`, `super.a`, the package name,
    /// a child of this module or another crate of the tree) to the file of
    /// the last one.
    fn resolve_module<'a>(
        &self,
        from: &str,
        module: &str,
        files: &FileIndex<'a>,
    ) -> Option<&'a str> {
        let Package {
            manifest,
            library,
            root,
        } = package_of(from, files);
        let own_root = root.unwrap_or_default();
        let first = module.split('.').next()?;
        let (mut current, root, named) = match first {
            "crate" => (root?, own_root, true),
            name if manifest.is_some_and(|(_, manifest)| manifest.name == name) => {
                (library?, library?, true)
            }
            "super" => (parent_module(from, own_root, files)?, own_root, true),
            "self" => (files.get(from)?, own_root, true),
            name => {
                let here = files.get(from)?;
                match sibling_library(name, manifest, files) {
                    // A child module shadows a crate of its name in a path.
                    Some(sibling) => match child_module(here, own_root, name, files) {
                        Some(child) => (child, own_root, true),
                        None => (sibling, sibling, true),
                    },
                    None => (here, own_root, false),
                }
            }
        };
        for segment in module.split('.').skip(usize::from(named)) {
            current = match segment {
                "super" => parent_module(current, root, files)?,
                "self" => current,
                name => child_module(current, root, name, files)?,
            };
        }
        Some(current)
    }

    fn anchor<'p>(&self, path: &'p str) -> Option<(Anchor, &'p str)> {
        let (first, rest) = path.split_once('.').unwrap_or((path, ""));
        let anchor = match first {
            "self" => Anchor::Here,
            "super" => Anchor::Outer,
            "crate" => Anchor::Root,
            _ => return None,
        };
        Some((anchor, rest))
    }

    fn submodule<'a>(&self, file: &str, path: &[&str], files: &FileIndex<'a>) -> Option<&'a str> {
        let submodule = |root: &str| match path {
            [name] => child_module(file, root, name, files),
            [inline @ .., name] => {
                let directory = join(module_directory(file, root, files), &inline.join("/"));
                module_in(&directory, name, files)
            }
            [] => None,
        };
        match package_of(file, files).root {
            Some(root) => submodule(root),
            // The file can be a module, or the root itself.
            None => submodule("").or_else(|| submodule(file)),
        }
    }

    fn is_manifest_name(&self, name: &str) -> bool {
        name == "Cargo.toml"
    }

    /// A virtual manifest (a `[workspace]` without a `[package]`) names no
    /// crate, but holds the dependencies its members inherit.
    fn parse_manifest(&self, _name: &str, text: &str) -> Option<Manifest> {
        let cargo: Cargo = toml::from_str(text).ok()?;
        if cargo.package.is_none() && cargo.workspace.is_none() {
            return None;
        }
        // A package's own dependencies come last, so they win over its
        // workspace's.
        let dependencies = cargo
            .workspace
            .and_then(|workspace| workspace.dependencies)
            .into_iter()
            .chain(
                std::iter::once(cargo.dependencies)
                    .chain(cargo.target.into_values())
                    .flat_map(CargoDependencies::tables),
            )
            .flatten()
            .filter_map(|(local, dependency)| {
                let text = |key| dependency.get(key)?.as_str();
                let dependency = CargoDependency {
                    package: text("package").map(crate_name),
                    path: text("path").map(str::to_owned),
                };
                (dependency.package.is_some() || dependency.path.is_some())
                    .then(|| (crate_name(&local), dependency))
            })
            .collect();
        let targets = [cargo.bin, cargo.example, cargo.test, cargo.bench]
            .into_iter()
            .flatten()
            .filter_map(|target| relative("", &target.path?))
            .collect();
        let (library_name, root) = cargo.lib.map_or((None, None), |lib| (lib.name, lib.path));
        Some(Manifest {
            name: library_name
                .or(cargo.package.map(|package| package.name))
                .map_or_default(|name| crate_name(&name)),
            details: Some(Box::new(CargoManifest {
                root: root.and_then(|path| relative("", &path)),
                targets,
                dependencies,
            })),
            ..Manifest::default()
        })
    }

    fn declares_only(&self, parent_kind: &str, _kind: &str, text: &str) -> bool {
        parent_kind == "trait" && text.trim_end().ends_with(';')
    }
}

/// What a `Cargo.toml` declares.
struct CargoManifest {
    /// The path of the library's root file below the manifest's directory,
    /// when it is not the default one.
    root: Option<String>,
    /// The paths that other targets, such as `[[bin]]`, give for their root
    /// files, below the manifest's directory.
    targets: Vec<String>,
    /// By the name code uses, the dependencies that say more than their name
    /// about which package they are, those of `[workspace.dependencies]`
    /// included.
    dependencies: HashMap<String, CargoDependency>,
}

/// Which package a dependency of a `Cargo.toml` is.
struct CargoDependency {
    /// Its name in code, with `package = "..."`.
    package: Option<String>,
    /// Its directory, from that of the manifest.
    path: Option<String>,
}

#[derive(Deserialize)]
struct Cargo {
    package: Option<CargoPackage>,
    lib: Option<CargoTarget>,
    #[serde(default)]
    bin: Vec<CargoTarget>,
    #[serde(default)]
    example: Vec<CargoTarget>,
    #[serde(default)]
    test: Vec<CargoTarget>,
    #[serde(default)]
    bench: Vec<CargoTarget>,
    workspace: Option<CargoWorkspace>,
    #[serde(flatten)]
    dependencies: CargoDependencies,
    /// By `cfg(...)` or target triple.
    #[serde(default)]
    target: HashMap<String, CargoDependencies>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct CargoDependencies {
    dependencies: Option<toml::Table>,
    #[serde(alias = "dev_dependencies")]
    dev_dependencies: Option<toml::Table>,
    #[serde(alias = "build_dependencies")]
    build_dependencies: Option<toml::Table>,
}

impl CargoDependencies {
    fn tables(self) -> impl Iterator<Item = toml::Table> {
        [
            self.dependencies,
            self.dev_dependencies,
            self.build_dependencies,
        ]
        .into_iter()
        .flatten()
    }
}

#[derive(Deserialize)]
struct CargoWorkspace {
    dependencies: Option<toml::Table>,
}

/// The name code uses for a package: Cargo turns its hyphens into
/// underscores.
fn crate_name(package: &str) -> String {
    package.replace('-', "_")
}

#[derive(Deserialize)]
struct CargoPackage {
    name: String,
}

#[derive(Deserialize)]
struct CargoTarget {
    name: Option<String>,
    path: Option<String>,
}

fn cargo(manifest: &Manifest) -> Option<&CargoManifest> {
    manifest.details_as()
}

/// The library root of the crate of the tree that the package of `manifest`
/// calls `name`: the one at the path that it or its workspace gives for that
/// dependency, else the one of the name it has there.
fn sibling_library<'a>(
    name: &str,
    manifest: Option<(&str, &Manifest)>,
    files: &FileIndex<'a>,
) -> Option<&'a str> {
    let declared = manifest.and_then(|(directory, manifest)| {
        let own = cargo(manifest)?.dependencies.get(name);
        own.map(|own| (directory, own)).or_else(|| {
            let (directory, workspace) = files.manifest(directory, "Cargo.toml")?;
            Some((directory, cargo(workspace)?.dependencies.get(name)?))
        })
    });
    let at_path = declared.and_then(|(directory, dependency)| {
        let directory = relative(directory, dependency.path.as_deref()?)?;
        let file = join(&directory, "Cargo.toml");
        let (found, sibling) = files.manifest(&file, "Cargo.toml")?;
        library_root(found, sibling, files).filter(|_| found == directory)
    });
    if at_path.is_some() {
        return at_path;
    }
    let package = declared
        .and_then(|(_, dependency)| dependency.package.as_deref())
        .unwrap_or(name);
    let (directory, sibling) = files.declaring_manifest("Cargo.toml", package)?;
    library_root(directory, sibling, files)
}

/// The library root of the package whose manifest is in `directory`.
fn library_root<'a>(
    directory: &str,
    manifest: &Manifest,
    files: &FileIndex<'a>,
) -> Option<&'a str> {
    let root = cargo(manifest)?.root.as_deref().map_or_else(
        || join(directory, "src/lib.rs"),
        |path| join(directory, path),
    );
    files.get(&root)
}

/// Whether the file is a target of its own below the package directory:
/// `src/main.rs`, `build.rs`, or a file of `src/bin`, `tests`, `benches` or
/// `examples`.
fn is_target(relative: &str) -> bool {
    matches!(relative, "src/main.rs" | "build.rs")
        || ["src/bin/", "tests/", "benches/", "examples/"]
            .iter()
            .any(|prefix| {
                relative
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.ends_with(".rs") && !rest.contains('/'))
            })
}

/// The package that a file is of.
struct Package<'m, 'a> {
    manifest: Option<(&'m str, &'m Manifest)>,
    library: Option<&'a str>,
    /// See `crate_root`.
    root: Option<&'a str>,
}

fn package_of<'m, 'a>(file: &'m str, files: &'m FileIndex<'a>) -> Package<'m, 'a> {
    let manifest = files.manifest(file, "Cargo.toml");
    let library =
        manifest.and_then(|(directory, manifest)| library_root(directory, manifest, files));
    Package {
        manifest,
        library,
        root: crate_root(file, manifest, library, files),
    }
}

/// The root file of the crate holding `from`: itself when it is a target, else
/// the library, else `src/main.rs`, else a target in a directory above it;
/// without a manifest, the root file in the nearest directory above it.
fn crate_root<'a>(
    from: &str,
    manifest: Option<(&str, &Manifest)>,
    library: Option<&'a str>,
    files: &FileIndex<'a>,
) -> Option<&'a str> {
    if let Some((directory, manifest)) = manifest {
        let targets = cargo(manifest).map_or(&[][..], |cargo| cargo.targets.as_slice());
        let relative = from.strip_prefix(directory).unwrap_or(from);
        let relative = relative.trim_start_matches('/');
        if is_target(relative) || targets.iter().any(|target| target == relative) {
            return files.get(from);
        }
        let holding = || {
            targets
                .iter()
                // The first of those in one directory, as binaries come first.
                .rev()
                .filter(|target| {
                    ancestors(directory_of(relative)).any(|above| above == directory_of(target))
                })
                .max_by_key(|target| directory_of(target).len())
        };
        if let Some(root) = library
            .or_else(|| files.get(&join(directory, "src/main.rs")))
            .or_else(|| files.get(&join(directory, holding()?)))
        {
            return Some(root);
        }
    }
    ancestors(directory_of(from)).find_map(|directory| {
        files
            .get(&join(directory, "lib.rs"))
            .or_else(|| files.get(&join(directory, "main.rs")))
    })
}

/// The directory that holds the files of the modules below `module`.
fn module_directory<'f>(module: &'f str, root: &str, files: &FileIndex) -> &'f str {
    let directory = directory_of(module);
    if module == root
        || module.ends_with("/mod.rs")
        || module == "mod.rs"
        || files.is_named_module(module)
    {
        return directory;
    }
    module.strip_suffix(".rs").unwrap_or(module)
}

fn child_module<'a>(
    module: &str,
    root: &str,
    name: &str,
    files: &FileIndex<'a>,
) -> Option<&'a str> {
    if let Some(named) = files.named_module(module, name) {
        return Some(named);
    }
    module_in(module_directory(module, root, files), name, files)
}

/// The file of the module `name` whose files are in `directory`.
fn module_in<'a>(directory: &str, name: &str, files: &FileIndex<'a>) -> Option<&'a str> {
    [
        join(directory, &format!("{name}.rs")),
        join(directory, &format!("{name}/mod.rs")),
    ]
    .iter()
    .find_map(|candidate| files.get(candidate))
}

fn parent_module<'a>(module: &str, root: &str, files: &FileIndex<'a>) -> Option<&'a str> {
    if module == root {
        return None;
    }
    if files.is_named_module(module) {
        return files.naming_module(module);
    }
    let mut container = directory_of(module);
    if module.ends_with("/mod.rs") {
        container = directory_of(container);
    }
    if directory_of(root) == container {
        return files.get(root);
    }
    [format!("{container}.rs"), join(container, "mod.rs")]
        .iter()
        .find_map(|candidate| files.get(candidate))
}

/// The class a type names, through references and generic arguments:
/// `&mut Cart<T>` is `Cart`, `cart::Cart` is `cart.Cart`.
fn type_path(node: Node) -> Option<String> {
    match node.kind() {
        "type_identifier" => Some(node.text().to_owned()),
        "reference_type" => type_path(node.child_by_field_name("type")?),
        "dynamic_type" | "abstract_type" => type_path(node.child_by_field_name("trait")?),
        "generic_type" => {
            match unwrap_generic(node, &["Box", "Rc", "Arc"], "type", "type_arguments") {
                Some(inner) => type_path(inner),
                None => type_path(node.child_by_field_name("type")?),
            }
        }
        "scoped_type_identifier" => Some(node.text().replace("::", ".")),
        _ => None,
    }
}

/// The type of `Cart::new(..)` and `Cart { .. }`: a path of types ends in a
/// capital letter.
fn built_type(value: Node) -> Option<String> {
    match value.kind() {
        "struct_expression" => type_path(value.child_by_field_name("name")?),
        "call_expression" => {
            let function = value.child_by_field_name("function")?;
            let path = function.child_by_field_name("path")?.text();
            let named = path.rsplit("::").next()?;
            (function.kind() == "scoped_identifier"
                && named.starts_with(|first: char| first.is_uppercase())
                && named != "Self"
                && !path.contains('<'))
            .then(|| path.replace("::", "."))
        }
        _ => None,
    }
}

/// The first bound of each type parameter of `node` and of the items around
/// it, by parameter name: what a `T: Trait` receiver calls. Markers say
/// nothing of what a value can do, so they are passed over.
fn generic_bounds(context: &Context) -> HashMap<String, String> {
    let mut bounds = HashMap::new();
    let mut bound = |name: Option<Node>, list: Option<Node>| {
        let (Some(name), Some(list)) = (name, list) else {
            return;
        };
        let found = list
            .named_children()
            .filter_map(type_path)
            .find(|path| !MARKER_TRAITS.contains(&path.as_str()));
        if let Some(found) = found {
            bounds.entry(name.text().to_owned()).or_insert(found);
        }
    };
    for item in context.enclosing() {
        if !matches!(item.kind(), "function_item" | "impl_item" | "trait_item") {
            continue;
        }
        if let Some(parameters) = item.child_by_field_name("type_parameters") {
            for parameter in parameters.named_children() {
                bound(
                    parameter
                        .child_by_field_name("name")
                        .or_else(|| parameter.child_by_field_name("left")),
                    parameter.child_by_field_name("bounds"),
                );
            }
        }
        for clause in item
            .named_children()
            .filter(|child| child.kind() == "where_clause")
        {
            for predicate in clause.named_children() {
                bound(
                    predicate.child_by_field_name("left"),
                    predicate.child_by_field_name("bounds"),
                );
            }
        }
    }
    bounds
}

/// Traits that say nothing of what a value can do.
const MARKER_TRAITS: &[&str] = &[
    "Send",
    "Sync",
    "Sized",
    "Unpin",
    "Copy",
    "Clone",
    "Debug",
    "Default",
    "Eq",
    "PartialEq",
    "Ord",
    "PartialOrd",
    "Hash",
];

/// The type of a function that returns `node`, as a path: what `?` or
/// `unwrap` leaves of an `Option` or a `Result`.
fn returned_type(node: Node) -> Option<String> {
    match unwrap_generic(node, &["Option", "Result"], "type", "type_arguments") {
        Some(inner) => returned_type(inner),
        None => type_path(node),
    }
}

/// Methods whose result is the value they are called on.
const PASSING_THROUGH: &[&str] = &[
    "unwrap",
    "expect",
    "clone",
    "as_ref",
    "as_mut",
    "borrow",
    "borrow_mut",
];

const CHAIN: ChainSyntax = ChainSyntax {
    own: &["self"],
    own_names: &[],
    supers: &[],
    super_calls: &[],
    names: &["identifier"],
    members: &[("field_expression", "value", "field")],
    calls: &["call_expression"],
    paths: &["scoped_identifier"],
    separator: "::",
    through: &[
        "try_expression",
        "reference_expression",
        "parenthesized_expression",
    ],
    awaits: &["await_expression"],
    elements: &[],
    constructions: &[],
    passing: PASSING_THROUGH,
    loads: None,
};

const SCOPING: Scoping = Scoping {
    within: &[
        "parameters",
        "parameter",
        "let_declaration",
        "let_condition",
        "let_chain",
        "mut_pattern",
        "ref_pattern",
        "reference_pattern",
        "captured_pattern",
        "tuple_pattern",
        "tuple_struct_pattern",
        "struct_pattern",
        "field_pattern",
        "slice_pattern",
        "match_pattern",
        "closure_parameters",
    ],
    blocks: &["block"],
    parts: &[
        ("for_expression", "body"),
        ("if_expression", "consequence"),
        ("while_expression", "body"),
        ("match_arm", "value"),
        ("closure_expression", "body"),
    ],
    closed: &[],
};

/// Whether a name in a pattern is that of a constant, which it compares with,
/// not a name it binds. Only the case tells the two apart.
fn is_constant(name: Node) -> bool {
    name.text().starts_with(char::is_uppercase)
}

fn bind_identifiers<'s>(pattern: Node<'s>, from: usize, bound: &mut Locals<'s>) {
    if pattern.kind() == "identifier" && !is_constant(pattern) {
        bound.bind(pattern, None, from);
    }
    for child in pattern.named_children() {
        let is_path = child.kind() == "scoped_identifier"
            || matches!(child.field_name(), Some("type" | "condition"));
        if !is_path {
            bind_identifiers(child, from, bound);
        }
    }
}

fn bind_pattern<'s>(
    pattern: Node<'s>,
    declared: Option<Chain>,
    from: usize,
    bound: &mut Locals<'s>,
) {
    let name = if pattern.kind() == "mut_pattern" {
        pattern.named_child(0)
    } else {
        Some(pattern)
    };
    match name.filter(|name| name.kind() == "identifier") {
        Some(name) => bound.bind(name, declared, from),
        None => bind_identifiers(pattern, from, bound),
    }
}

/// The names parameters, `let`, `for`, closures and patterns bind in `node`,
/// not those of the functions in it.
fn bind_locals<'s>(function: Node<'s>, bounds: &HashMap<String, String>, bound: &mut Locals<'s>) {
    for node in function.named_descendants_without(|node| node.kind() == "function_item") {
        bind_names(node, bounds, bound);
    }
}

/// The names `node` itself binds, of those `bind_locals` lists.
fn bind_names<'s>(node: Node<'s>, bounds: &HashMap<String, String>, bound: &mut Locals<'s>) {
    let kind = node.kind();
    // A `let` or `for` binds its names after its own value.
    let value = matches!(kind, "let_declaration" | "let_condition" | "for_expression")
        .then(|| node.child_by_field_name("value"))
        .flatten();
    let from = value.map_or(0, Node::end_byte);
    match kind {
        "parameter" | "let_declaration" => {
            if let Some(pattern) = node.child_by_field_name("pattern") {
                let declared = node
                    .child_by_field_name("type")
                    .and_then(type_path)
                    .map(|declared| bounds.get(&declared).cloned().unwrap_or(declared))
                    .map(Chain::typed)
                    .or_else(|| {
                        let value = value?;
                        built_type(value)
                            .map(Chain::typed)
                            .or_else(|| chain(value, &CHAIN))
                    });
                bind_pattern(pattern, declared, from, bound);
            }
        }
        "for_expression" | "let_condition" => {
            if let Some(pattern) = node.child_by_field_name("pattern") {
                bind_pattern(pattern, None, from, bound);
            }
        }
        "closure_parameters" | "match_pattern" => bind_identifiers(node, 0, bound),
        _ => {}
    }
}

/// An item that encloses the code being walked.
struct Item<'tree> {
    node: Node<'tree>,
    outer: Option<Rc<Item<'tree>>>,
}

/// Where a node sits: the slot it fills and the items around it.
#[derive(Clone, Default)]
struct Context<'tree> {
    slot: Slot<'tree>,
    items: Option<Rc<Item<'tree>>>,
}

impl<'tree> Context<'tree> {
    fn enclosing(&self) -> impl Iterator<Item = Node<'tree>> {
        std::iter::successors(self.items.as_deref(), |item| item.outer.as_deref())
            .map(|item| item.node)
    }

    /// The context inside `node`, which encloses what is in it when it is an
    /// item.
    fn inside(self, node: Node<'tree>) -> Self {
        if !matches!(
            node.kind(),
            "function_item" | "impl_item" | "trait_item" | "mod_item"
        ) {
            return self;
        }
        Self {
            items: Some(Rc::new(Item {
                node,
                outer: self.items,
            })),
            ..self
        }
    }
}

/// Whether the identifier `node` in `slot` stands for a value, not for a
/// member, a part of a path or what a declaration introduces.
fn is_value(node: Node, slot: Slot) -> bool {
    match slot.parent {
        // The tokens of a macro have no structure: `cart.total`, `cart::total`.
        "token_tree" => node
            .prev_sibling()
            .is_none_or(|before| !matches!(before.text(), "." | "::")),
        parent => {
            !parent.ends_with("_item")
                && !parent.starts_with("use_")
                && !matches!(
                    parent,
                    "scoped_use_list"
                        | "enum_variant"
                        | "macro_definition"
                        | "macro_invocation"
                        | "attribute"
                )
        }
    }
}

/// Whether a node in `slot` is a name a declaration introduces.
fn binds(slot: Slot) -> bool {
    slot.parent == "type_parameter"
        || matches!(
            slot.parent,
            "struct_item" | "enum_item" | "union_item" | "trait_item" | "type_item"
        ) && slot.field == Some("name")
}

/// A use of a path (`cart::Cart::new`).
fn path_reference(path: Node, found: &mut References) {
    let (Some(qualifier), Some(name)) = (
        path.child_by_field_name("path"),
        path.child_by_field_name("name"),
    ) else {
        return;
    };
    let spelled = qualifier.text().replace("::", ".");
    let qualifier = match spelled.split('.').next().unwrap_or_default() {
        "Self" if spelled == "Self" => Qualifier::own(),
        _ if spelled.contains(['<', ' ']) => return,
        _ => Qualifier::Path(spelled),
    };
    found.push(path.start_byte(), name.text(), qualifier);
}

/// The type of the impl the code in `context` is declared in.
fn impl_type(context: &Context) -> Option<String> {
    let item = context
        .enclosing()
        .find(|ancestor| ancestor.kind() == "impl_item")?;
    type_path(item.child_by_field_name("type")?)
}

fn walk<'tree>(
    (node, context): Visit<'tree, Context<'tree>>,
    found: &mut References,
    children: &mut Vec<Visit<'tree, Context<'tree>>>,
) {
    let kind = node.kind();
    let context = context.inside(node);
    match kind {
        "use_declaration" => {
            let holder = context
                .enclosing()
                .find(|ancestor| matches!(ancestor.kind(), "function_item" | "mod_item"));
            let within = holder.map(Node::byte_range);
            let offers = holder.is_none_or(|holder| holder.kind() == "mod_item")
                && node
                    .children()
                    .any(|child| child.kind() == "visibility_modifier");
            if let Some(argument) = node.child_by_field_name("argument") {
                let mut leaves = Vec::new();
                let mut globs = Vec::new();
                use_leaves(argument, Vec::new(), &mut leaves, &mut globs);
                let brought: Vec<Import> = leaves
                    .into_iter()
                    .filter_map(|leaf| import(leaf, within.clone()))
                    .collect();
                if offers {
                    found.exports.extend(brought.iter().filter_map(|import| {
                        let alias = Export::Alias {
                            name: import.local.clone()?,
                            module: Some(import.module.clone()),
                            member: import.member.clone(),
                            offset: None,
                        };
                        Some((node.start_byte(), alias))
                    }));
                    found.exports.extend(globs.iter().map(|glob| {
                        let all = Export::All {
                            module: glob.join("."),
                        };
                        (node.start_byte(), all)
                    }));
                }
                found.globs.extend(
                    globs
                        .into_iter()
                        .map(|glob| (glob.join("."), within.clone())),
                );
                found.imports.extend(brought);
            }
            return;
        }
        "token_tree" => {
            macro_calls(node, found);
            return;
        }
        // Below an inline module, the path starts from that module's directory.
        "mod_item" if context.slot.parent == "source_file" => {
            if let (Some(name), Some(path)) = (
                node.child_by_field_name("name"),
                attributes(node).find_map(path_attribute),
            ) {
                found
                    .module_files
                    .push((name.text().to_owned(), path.to_owned()));
            }
        }
        "struct_item" => {
            if let Some(body) = node.child_by_field_name("body") {
                for field in body
                    .named_children()
                    .filter(|child| child.kind() == "field_declaration")
                {
                    if let (Some(name), Some(declared)) = (
                        field.child_by_field_name("name"),
                        field.child_by_field_name("type").and_then(returned_type),
                    ) {
                        found.fields.push(Field {
                            offset: field.start_byte(),
                            name: Some(name.text().to_owned()),
                            declared,
                        });
                    }
                }
            }
        }
        "const_item" | "static_item" => {
            if let (Some(name), Some(held)) = (
                node.child_by_field_name("name"),
                node.child_by_field_name("type").and_then(type_path),
            ) {
                found.value_types.push((name.start_byte(), held));
            }
        }
        "function_item" => {
            if let Some(name) = node.child_by_field_name("name")
                && is_async(node)
            {
                found.promised.push(name.start_byte());
            }
            if let (Some(name), Some(returned)) = (
                node.child_by_field_name("name"),
                node.child_by_field_name("return_type")
                    .and_then(returned_type),
            ) {
                let returned = if returned == "Self" {
                    impl_type(&context)
                } else {
                    Some(returned)
                };
                if let Some(returned) = returned {
                    found.returns.push((name.start_byte(), returned));
                }
            }
        }
        "type_item"
            if context.slot.parent == "source_file"
                || context.slot.parent == "declaration_list"
                    && context
                        .items
                        .as_ref()
                        .is_some_and(|item| item.node.kind() == "mod_item") =>
        {
            if let (Some(name), Some(target)) = (
                node.child_by_field_name("name"),
                node.child_by_field_name("type").and_then(type_path),
            ) {
                let (module, member) = match target.rsplit_once('.') {
                    Some((module, member)) => (Some(module.to_owned()), member.to_owned()),
                    None => (None, target),
                };
                let alias = Export::Alias {
                    name: name.text().to_owned(),
                    module,
                    member: Some(member),
                    offset: None,
                };
                found.exports.push((node.start_byte(), alias));
            }
        }
        "impl_item" => {
            if let Some(supertype) = node.child_by_field_name("trait").and_then(type_path) {
                found.implements.push(Implements {
                    offset: node.start_byte(),
                    supertype,
                    inherits: true,
                });
            }
            if let Some(self_type) = node.child_by_field_name("type").and_then(type_path) {
                found.owner_types.push((node.start_byte(), self_type));
            }
        }
        "identifier" => {
            let in_call_position = match context.slot.parent {
                "call_expression" | "generic_function" => context.slot.field == Some("function"),
                "arguments" => true,
                _ => false,
            };
            let in_pattern = context.slot.parent.ends_with("_pattern");
            if in_call_position || in_pattern && is_constant(node) {
                found.push(node.start_byte(), node.text(), Qualifier::None);
            } else if is_value(node, context.slot) {
                found.push_as(
                    node.start_byte(),
                    node.text(),
                    Qualifier::None,
                    UsedAs::Value,
                );
            }
        }
        "type_identifier" if !binds(context.slot) => {
            found.push(node.start_byte(), node.text(), Qualifier::None);
        }
        "scoped_identifier" | "scoped_type_identifier" => {
            path_reference(node, found);
            return;
        }
        "field_expression" => {
            if let (Some(value), Some(field)) = (
                node.child_by_field_name("value"),
                node.child_by_field_name("field"),
            ) {
                if let Some(chained) = chain(value, &CHAIN) {
                    found.push(node.start_byte(), field.text(), Qualifier::Chain(chained));
                }
                // A bare name in front is no use of its own.
                if value.kind() == "identifier" {
                    found.push_as(
                        value.start_byte(),
                        value.text(),
                        Qualifier::None,
                        UsedAs::Value,
                    );
                    return;
                }
                if value.kind() == "self" {
                    return;
                }
            }
        }
        _ => {}
    }
    children.extend(node.named_children().map(|child| {
        let slot = Slot {
            parent: kind,
            field: child.field_name(),
        };
        let context = Context {
            slot,
            items: context.items.clone(),
        };
        (child, context)
    }));
}

/// Calls inside the tokens of a macro, which tree-sitter does not parse:
/// `name(`, `a::b(` and `receiver.name(`.
fn macro_calls(tokens: Node, found: &mut References) {
    let children: Vec<Node> = tokens.children().collect();
    for (index, child) in children.iter().enumerate() {
        if child.kind() == "token_tree" {
            macro_calls(*child, found);
            continue;
        }
        let is_call = child.kind() == "identifier"
            && children
                .get(index + 1)
                .is_some_and(|next| next.kind() == "token_tree" && next.text().starts_with('('));
        if !is_call {
            continue;
        }
        let kind_before = |back: usize| index.checked_sub(back).and_then(|at| children.get(at));
        // The segments of the path that ends in the token `back` before, and
        // how far before it starts.
        let path_to = |mut back: usize| {
            let mut path: Vec<&str> = kind_before(back)
                .map(|token| token.text())
                .into_iter()
                .collect();
            while kind_before(back + 1).is_some_and(|token| token.kind() == "::")
                && let Some(segment) = kind_before(back + 2).filter(|token| {
                    matches!(token.kind(), "identifier" | "crate" | "super" | "self")
                        || token.text() == "$crate"
                })
            {
                path.insert(0, segment.text().trim_start_matches('$'));
                back += 2;
            }
            (path, back + 1)
        };
        let (mut path, back) = path_to(0);
        let name = path.pop().unwrap_or_default();
        let qualifier = if kind_before(back).is_some_and(|token| token.kind() == ".") {
            match kind_before(back + 1) {
                Some(receiver) if receiver.text() == "self" => Qualifier::own(),
                Some(receiver) if receiver.kind() == "identifier" => match &path_to(back + 1).0[..]
                {
                    [receiver] => Qualifier::named(*receiver),
                    path => Qualifier::Path(path.join(".")),
                },
                _ => continue,
            }
        } else if path.is_empty() {
            Qualifier::None
        } else if path == ["Self"] {
            Qualifier::own()
        } else {
            Qualifier::Path(path.join("."))
        };
        found.push(child.start_byte(), name, qualifier);
    }
}

/// A name a `use` brings in: the segments of its path and its alias.
struct UseLeaf {
    segments: Vec<String>,
    alias: Option<String>,
}

/// The names a `use` brings in, and the paths of the modules whose names it
/// brings in all at once (`a::*`).
fn use_leaves(
    node: Node,
    prefix: Vec<String>,
    leaves: &mut Vec<UseLeaf>,
    globs: &mut Vec<Vec<String>>,
) {
    let spelled =
        |node: Node| -> Vec<String> { node.text().split("::").map(str::to_owned).collect() };
    let extended = |path: Vec<String>| [prefix.clone(), path].concat();
    match node.kind() {
        "identifier" | "scoped_identifier" | "crate" | "super" => leaves.push(UseLeaf {
            segments: extended(spelled(node)),
            alias: None,
        }),
        "self" if !prefix.is_empty() => leaves.push(UseLeaf {
            segments: prefix,
            alias: None,
        }),
        "use_as_clause" => {
            if let (Some(path), Some(alias)) = (
                node.child_by_field_name("path"),
                node.child_by_field_name("alias"),
            ) {
                leaves.push(UseLeaf {
                    segments: extended(spelled(path)),
                    alias: Some(alias.text().to_owned()),
                });
            }
        }
        "scoped_use_list" => {
            if let (Some(path), Some(list)) = (
                node.child_by_field_name("path"),
                node.child_by_field_name("list"),
            ) {
                use_leaves(list, extended(spelled(path)), leaves, globs);
            }
        }
        "use_list" => {
            for child in node.named_children() {
                use_leaves(child, prefix.clone(), leaves, globs);
            }
        }
        "use_wildcard" => {
            // `a::{*}` spells the module before the braces.
            let module = match node.named_child(0) {
                Some(path) => extended(spelled(path)),
                None => prefix,
            };
            if !module.is_empty() {
                globs.push(module);
            }
        }
        _ => {}
    }
}

/// The import of a leaf, unless that binds no name (`use fmt::Write as _`).
fn import(leaf: UseLeaf, within: Option<Range<usize>>) -> Option<Import> {
    if leaf.alias.as_deref() == Some("_") {
        return None;
    }
    let mut segments = leaf.segments;
    let member = segments.pop()?;
    let local = Some(leaf.alias.unwrap_or_else(|| member.clone()));
    if segments.is_empty() {
        return Some(Import {
            local,
            module: member,
            member: None,
            within,
        });
    }
    Some(Import {
        local,
        module: segments.join("."),
        member: Some(member),
        within,
    })
}

/// An item, its members (of an `impl`, `trait` or `mod`, or declared in a
/// function body) included. The attributes above an item are part of its span
/// but not of its hash.
fn rust_item(node: Node<'_>) -> Option<Found<'_>> {
    let kind = match node.kind() {
        "function_item" | "function_signature_item" => "function",
        "struct_item" => "struct",
        "enum_item" => "enum",
        "impl_item" => "impl",
        "trait_item" => "trait",
        "mod_item" => "module",
        "const_item" => "constant",
        "static_item" => "static",
        "type_item" => "type",
        "macro_definition" => "macro_definition",
        _ => return None,
    };
    let name = if node.kind() == "impl_item" {
        let text = |field: &str| node.child_by_field_name(field).map(Node::text);
        let self_type = text("type")?;
        Name::Composed {
            text: match text("trait") {
                Some(trait_name) => format!("{trait_name} for {self_type}"),
                None => self_type.to_owned(),
            },
            excluded: ["trait", "type"]
                .into_iter()
                .filter_map(|field| node.child_by_field_name(field))
                .collect(),
        }
    } else {
        node.child_by_field_name("name")?.into()
    };
    Some(Found {
        start: attributes_start(node),
        ..Found::new(kind, name, &["declaration_list", "block"])
    })
}

/// Where the attributes that apply to `node` begin, with any comments between
/// them and `node`.
fn attributes_start(node: Node) -> Option<usize> {
    attributes(node).last().map(Node::start_byte)
}

/// The attributes that apply to `node`, the nearest first: the run of them
/// above it, past any comments (not inner doc comments, which document the
/// enclosing item).
fn attributes(node: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    let is_outer_comment = |sibling: &Node| {
        is_comment(sibling.kind())
            && !sibling
                .children()
                .any(|child| child.kind() == "inner_doc_comment_marker")
    };
    std::iter::successors(node.prev_named_sibling(), |sibling| {
        sibling.prev_named_sibling()
    })
    .take_while(move |sibling| sibling.kind() == "attribute_item" || is_outer_comment(sibling))
    .filter(|sibling| sibling.kind() == "attribute_item")
}

/// The file that the attribute `item` gives a module: `#[path = "a.rs"]`.
fn path_attribute(item: Node<'_>) -> Option<&str> {
    let attribute = item
        .named_children()
        .find(|child| child.kind() == "attribute")?;
    if attribute.named_child(0)?.text() != "path" {
        return None;
    }
    let content = attribute
        .child_by_field_name("value")?
        .named_children()
        .find(|child| child.kind() == "string_content")?;
    Some(content.text())
}

/// The statements of `container`, each with the attributes that apply to
/// it: staged alone, `#[cfg(...)]` would apply to the statement after it.
fn rust_statements(container: Node) -> Vec<(Range<usize>, u16)> {
    let starts: HashMap<usize, usize> = container
        .named_children()
        .filter_map(|child| Some((child.start_byte(), attributes_start(child)?)))
        .collect();
    let mut found = Vec::new();
    // Where the last statement kept, attributes included, starts.
    let mut kept_from = usize::MAX;
    for (range, kind) in statements(container).into_iter().rev() {
        if range.start >= kept_from {
            continue;
        }
        let start = starts.get(&range.start).copied().unwrap_or(range.start);
        kept_from = start;
        found.push((start..range.end, kind));
    }
    found.reverse();
    found
}

fn is_test_attribute(line: &str) -> bool {
    let attribute = line.strip_prefix("#[").unwrap_or_default();
    let name = attribute
        .split(['(', ']'])
        .next()
        .unwrap_or_default()
        .trim();
    name == "test" || name.ends_with("::test")
}

#[cfg(test)]
mod tests {
    use semdiff_lang_api::syntax::Syntax;
    use semdiff_lang_api::testing::{entities, ids, statement_kind_names};

    use super::Rust;
    use semdiff_lang_api::LanguagePlugin;
    use semdiff_lang_api::extract::{Entity, comment_start};
    use semdiff_lang_api::tokens::parse_tree;

    fn extract(source: &str) -> Vec<Entity> {
        entities(&Rust, "m.rs", source)
    }

    #[test]
    fn items_and_their_members_nest_by_declaration() {
        let source = "mod m {\n    pub struct S { a: i32 }\n    enum E { A }\n    const C: i32 = 1;\n    static ST: i32 = 2;\n    type T = i32;\n    macro_rules! mac { () => {} }\n}\ntrait Tr { fn sig(); fn body() {} }\nfn f() { fn local() {} }\nmod decl;\n";
        let entities = extract(source);
        assert_eq!(
            ids(&entities),
            [
                "m.rs::module::m",
                "m.rs::module::m::S",
                "m.rs::module::m::E",
                "m.rs::module::m::C",
                "m.rs::module::m::ST",
                "m.rs::module::m::T",
                "m.rs::module::m::mac",
                "m.rs::trait::Tr",
                "m.rs::trait::Tr::sig",
                "m.rs::trait::Tr::body",
                "m.rs::function::f",
                "m.rs::function::f::local",
                "m.rs::module::decl",
            ]
        );
        let kinds: Vec<_> = entities.iter().map(|entity| entity.kind.as_str()).collect();
        assert_eq!(kinds[8], "method");
        assert_eq!(kinds[9], "method");
        let parents: Vec<_> = entities.iter().map(|entity| entity.parent).collect();
        assert_eq!(parents[1], Some(0));
        assert_eq!(parents[8], Some(7));
        assert_eq!(parents[11], Some(10));
        assert_eq!(parents[12], None);
    }

    #[test]
    fn an_impl_is_named_by_its_type_and_trait() {
        let source = "impl<T> Cart<T> { fn new() {} }\nimpl std::fmt::Display for Cart<u8> { fn fmt(&self) {} }\nimpl Cart<u8> {}\n";
        let entities = extract(source);
        assert_eq!(
            entities
                .iter()
                .map(|entity| entity.name.as_str())
                .collect::<Vec<_>>(),
            [
                "Cart<T>",
                "new",
                "std::fmt::Display for Cart<u8>",
                "fmt",
                "Cart<u8>"
            ]
        );
        assert_eq!(
            ids(&entities),
            [
                "m.rs::impl::Cart<T>",
                "m.rs::impl::Cart<T>::new",
                "m.rs::impl::std::fmt::Display for Cart<u8>",
                "m.rs::impl::std::fmt::Display for Cart<u8>::fmt",
                "m.rs::impl::Cart<u8>",
            ]
        );
        assert_eq!(entities[1].parent, Some(0));
    }

    #[test]
    fn impls_of_one_trait_and_type_under_different_cfgs_take_ordinals() {
        let source =
            "#[cfg(a)]\nimpl T for S { fn m() {} }\n#[cfg(b)]\nimpl T for S { fn m() {} }\n";
        assert_eq!(
            ids(&extract(source)),
            [
                "m.rs::impl::T for S#1",
                "m.rs::impl::T for S#1::m",
                "m.rs::impl::T for S#2",
                "m.rs::impl::T for S#2::m",
            ]
        );
    }

    #[test]
    fn an_impl_hash_leaves_out_its_type_whatever_the_type_looks_like() {
        let hash = |source: &str| extract(source)[0].computed_hash().map(str::to_owned);
        assert_eq!(hash("impl A { fn f() {} }"), hash("impl B { fn f() {} }"));
        assert_eq!(
            hash("impl Foo<A> { fn f() {} }"),
            hash("impl Foo<B> { fn f() {} }")
        );
        assert_eq!(
            hash("impl T for A { fn f() {} }"),
            hash("impl U for B { fn f() {} }")
        );
        assert_ne!(hash("impl A { fn f() {} }"), hash("impl A { fn g() {} }"));
    }

    #[test]
    fn spacing_inside_an_impl_name_does_not_change_the_id() {
        let spaced = extract("impl T for Foo<A, B> { fn f() {} }");
        let tight = extract("impl T for Foo<A,B> { fn f() {} }");
        assert_eq!(ids(&spaced), ids(&tight));
        assert_eq!(ids(&spaced)[0], "m.rs::impl::T for Foo<A,B>");
        assert_eq!(spaced[0].name, "T for Foo<A, B>");
    }

    #[test]
    fn impl_methods_and_trait_functions_are_methods_but_nested_functions_are_not() {
        let source = "impl A { fn m() { fn inner() {} } }\ntrait T { fn sig(); fn body() {} }\n";
        let kinds: Vec<_> = extract(source)
            .iter()
            .map(|entity| entity.kind.clone())
            .collect();
        assert_eq!(
            kinds,
            ["impl", "method", "function", "trait", "method", "method"]
        );
    }

    #[test]
    fn items_inside_expressions_and_extern_blocks_are_found() {
        let source = "extern \"C\" { fn ext(); }\nfn f() { let g = || { fn inner() {} }; }\n";
        assert_eq!(
            ids(&extract(source)),
            [
                "m.rs::function::ext",
                "m.rs::function::f",
                "m.rs::function::f::inner"
            ]
        );
    }

    #[test]
    fn attributes_above_an_item_belong_to_its_span_not_its_hash() {
        let source = "fn before() {}\n/// doc\n#[derive(Debug)]\n#[cfg(x)]\nstruct S;\n\n#[a]\n/// between\nstruct T;\n#[b]\n// plain\nstruct U;\n";
        let entities = extract(source);
        let first = &entities[1];
        assert_eq!(first.span.start_byte, source.find("/// doc").expect("doc"));
        assert_eq!(first.span.start_line, 2);
        assert_eq!(
            entities[2].span.start_byte,
            source.find("#[a]").expect("attribute")
        );
        assert_eq!(
            entities[3].span.start_byte,
            source.find("#[b]").expect("attribute")
        );
        let hash = |source: &str| extract(source)[0].computed_hash().map(str::to_owned);
        assert_eq!(hash("#[a]\nstruct S;"), hash("struct S;"));
        assert_ne!(hash("struct S;"), hash("struct S(i32);"));
    }

    #[test]
    fn the_structural_hash_ignores_the_name() {
        let hash = |source: &str| extract(source)[0].computed_hash().map(str::to_owned);
        assert_eq!(hash("fn f(a: i32) {}"), hash("fn g(a: i32) {}"));
    }

    #[test]
    fn an_unsafe_extern_block_does_not_end_the_items_around_it() {
        let source = r#"impl Trait for S {
    fn first(&self) {
        unsafe extern "C" {
            fn foreign() -> u64;
        }
        static TIMEBASE: u32 = 1;
    }

    fn second(&self) {}
}
"#;
        assert_eq!(
            ids(&extract(source)),
            [
                "m.rs::impl::Trait for S",
                "m.rs::impl::Trait for S::first",
                "m.rs::impl::Trait for S::first::foreign",
                "m.rs::impl::Trait for S::first::TIMEBASE",
                "m.rs::impl::Trait for S::second",
            ]
        );
    }

    #[test]
    fn colliding_ids_take_ordinals() {
        let source = "#[cfg(a)]\nfn f() {}\n#[cfg(b)]\nfn f() {}\nfn g() {}\n";
        assert_eq!(
            ids(&extract(source)),
            [
                "m.rs::function::f#1",
                "m.rs::function::f#2",
                "m.rs::function::g"
            ]
        );
    }

    /// The head and statement kinds of `source`'s delimited body, when it has one.
    fn body_kinds(source: &str, span_of: &str) -> Option<(String, Vec<&'static str>)> {
        let tree = parse_tree(&Rust, source).expect("parse");
        let start = source.find(span_of)?;
        let span = start..start + span_of.len();
        let body =
            Rust.declaration_body(&Syntax::new(tree.clone(), source, Rust.grammar()), &span)?;
        let head = source.get(span.start..body.head_end)?.to_owned();
        let kinds = statement_kind_names(Rust.grammar(), &body);
        Some((head, kinds))
    }

    #[test]
    fn declarations_split_into_their_members() {
        let cases = [
            (
                "impl A { fn a() {} fn b() {} }",
                "impl A {",
                ["function_item"; 2].as_slice(),
            ),
            (
                "trait T { fn a(); fn b() {} }",
                "trait T {",
                ["function_signature_item", "function_item"].as_slice(),
            ),
            (
                "mod m { const X: i32 = 1; }",
                "mod m {",
                ["const_item"].as_slice(),
            ),
            (
                "struct S { a: i32, b: i32 }",
                "struct S {",
                ["field_declaration"; 2].as_slice(),
            ),
            (
                "enum E { A, B(i32) }",
                "enum E {",
                ["enum_variant"; 2].as_slice(),
            ),
            (
                "fn f() { let x = 1; x }",
                "fn f() {",
                ["let_declaration", "identifier"].as_slice(),
            ),
        ];
        for (source, head, kinds) in cases {
            let found = body_kinds(source, source);
            assert_eq!(found, Some((head.to_owned(), kinds.to_vec())), "{source}");
        }
    }

    #[test]
    fn comments_directly_above_an_item_belong_to_it() {
        let source = "fn a() {}\n\n/// one\n  // two\n  /* three\n  four */\n  fn b() {}\n//! inner\nfn c() {}\n\n// apart\n\nfn d() {}\nx(); // trailing\nfn e() {}\n";
        let start = |text: &str| source.find(text).expect("text");
        let found = |text: &str| comment_start(source, start(text), Rust.info().comments);
        assert_eq!(found("  fn b"), start("/// one"));
        assert_eq!(found("fn b"), start("/// one"));
        assert_eq!(found("fn c"), start("fn c"));
        assert_eq!(found("fn d"), start("fn d"));
        assert_eq!(found("fn e"), start("fn e"));
        assert_eq!(found("fn a"), start("fn a"));
    }

    #[test]
    fn only_a_tail_expression_ends_its_block() {
        let source = "fn f() -> u8 {\n    // c\n    #[allow(unused)]\n    let x = g();\n    fn i() {}\n    if x > 0 { h(); }\n    m!(x);\n    x\n}";
        let (_, kinds) = body_kinds(source, source).expect("a body");
        let ends: Vec<bool> = kinds.iter().map(|kind| Rust.ends_block(kind)).collect();
        assert_eq!(ends.iter().filter(|ends| **ends).count(), 1, "{kinds:?}");
        assert_eq!(ends.last(), Some(&true), "{kinds:?}");
    }

    #[test]
    fn declarations_without_a_braced_body_are_not_split() {
        for source in [
            "struct S(i32, i32);",
            "fn f();",
            "mod m;",
            "macro_rules! m { () => {} }",
        ] {
            assert_eq!(body_kinds(source, source), None, "{source}");
        }
    }

    #[test]
    fn a_declaration_with_attributes_is_split_at_its_own_body() {
        let source = "fn before() {}\n#[derive(Debug)]\nstruct S { a: i32 }\n";
        let (head, kinds) =
            body_kinds(source, "#[derive(Debug)]\nstruct S { a: i32 }").expect("body");
        assert_eq!(
            (head.as_str(), kinds),
            ("#[derive(Debug)]\nstruct S {", vec!["field_declaration"])
        );
    }

    #[test]
    fn a_doc_comment_widening_the_span_leaves_the_body_unchanged() {
        let earlier: String = (0..20)
            .map(|n| format!("fn earlier{n}() {{ {n}; }}\n"))
            .collect();
        let entity = "/// Docs.\nfn target() {\n    first();\n}";
        let source = format!("{earlier}{entity}\nfn later() {{ 1; }}\n");
        let (head, kinds) = body_kinds(&source, entity).expect("body");
        assert_eq!(
            (head.as_str(), kinds),
            ("/// Docs.\nfn target() {", vec!["expression_statement"])
        );
    }
}
