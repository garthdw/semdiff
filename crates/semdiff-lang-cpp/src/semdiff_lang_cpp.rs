mod references;

use std::borrow::Cow;
use std::ops::Range;
use std::sync::LazyLock;

use tree_sitter::{Language as Grammar, Query, Tree};

use semdiff_lang_api::extract::{
    Entity, Extractor, Found, Name, parameter_count, without_last_group,
};
use semdiff_lang_api::syntax::{Syntax, SyntaxNode as Node, is_comment};
use semdiff_lang_api::tokens::{Tokens, code_leaves};
use semdiff_lang_api::{
    Body, Comments, GraphRules, LanguageGraph, LanguageInfo, LanguagePlugin, Mentioned, References,
    TestCandidate,
};

pub static PLUGINS: &[&dyn LanguagePlugin] = &[&Cpp];

struct Cpp;

static GRAMMAR: LazyLock<Grammar> = LazyLock::new(|| tree_sitter_cpp::LANGUAGE.into());
/// The query of C++ only adds to that of C.
static HIGHLIGHTS: LazyLock<Option<Query>> = LazyLock::new(|| {
    let source = format!(
        "{}\n{}",
        tree_sitter_c::HIGHLIGHT_QUERY,
        tree_sitter_cpp::HIGHLIGHT_QUERY
    );
    semdiff_lang_api::compile_query(&GRAMMAR, &source)
});

/// Entity kinds whose functions are methods.
const TYPES: &[&str] = &["class", "struct", "union"];

/// The kinds whose members are reached through them: types, and what groups
/// them.
const OWNERS: &[&str] = &[
    "namespace",
    "class",
    "struct",
    "union",
    "enum",
    "type",
    "concept",
];

const ANONYMOUS_NAMESPACE: &str = "(anonymous namespace)";

/// The macros of `GoogleTest` and Boost.Test that take names and a body, which
/// parse as a function without a return type.
const TEST_FUNCTIONS: &[&str] = &[
    "TEST",
    "TEST_F",
    "TEST_P",
    "TYPED_TEST",
    "TYPED_TEST_P",
    "BOOST_AUTO_TEST_CASE",
    "BOOST_FIXTURE_TEST_CASE",
];

/// The macros of Catch2 and doctest that take a string and a body, which parse
/// as a call and a block after it.
const TEST_CALLS: &[&str] = &[
    "TEST_CASE",
    "TEST_CASE_METHOD",
    "TEST_CASE_FIXTURE",
    "TEMPLATE_TEST_CASE",
    "TEST_CASE_TEMPLATE",
    "SCENARIO",
];

static INFO: LanguageInfo = LanguageInfo {
    comments: Comments::SLASH,
    string_text_kinds: &["string_content", "raw_string_content"],
    identifier_kinds: &["identifier", "type_identifier"],
    statement_block_kinds: &["compound_statement"],
    ..LanguageInfo::new(
        "cpp",
        "C++",
        &[
            "cpp", "cc", "cxx", "c", "h", "hpp", "hh", "hxx", "ipp", "tpp", "inl",
        ],
    )
};

static RULES: GraphRules = GraphRules {
    namespace_kind: Some("namespace"),
    sees_included_only: true,
    redefined_kinds: &["macro"],
    constructor_kinds: &["class", "struct", "union", "type"],
    owner_kinds: OWNERS,
    ..GraphRules::DEFAULT
};

impl LanguagePlugin for Cpp {
    fn info(&self) -> &LanguageInfo {
        &INFO
    }

    fn graph(&self) -> Option<&dyn LanguageGraph> {
        Some(self)
    }

    fn grammar(&self) -> &'static Grammar {
        &GRAMMAR
    }

    fn grammar_text<'s>(&self, source: &'s str) -> Cow<'s, str> {
        without_macros(source)
    }

    fn highlights_query(&self) -> Option<&'static Query> {
        HIGHLIGHTS.as_ref()
    }

    fn extract_entities(&self, path: &str, syntax: &Syntax) -> Option<Vec<Entity>> {
        let mut extractor =
            Extractor::code(path, syntax.source(), self.info().comments).methods_in(TYPES);
        extractor.walk(syntax.root(), cpp_entity);
        Some(extractor.finish())
    }

    fn leaves(&self, syntax: &Syntax, deferrable: &[Range<usize>]) -> Tokens {
        let mut tokens = code_leaves(self, syntax, deferrable);
        if !tokens.errors.is_empty() {
            let expected: Vec<_> = syntax
                .nodes()
                .filter(|node| (node.is_error() || node.is_missing()) && is_macro_error(*node))
                .map(Node::byte_range)
                .collect();
            tokens.errors.retain(|error| !expected.contains(error));
        }
        tokens
    }

    /// The value of a macro is one token of the grammar, and the line break
    /// that ends a directive is another.
    fn words(&self, node: Node) -> Option<Range<usize>> {
        match node.kind() {
            "preproc_arg" => Some(node.byte_range()),
            _ if !node.has_children() && !node.is_missing() && node.text().trim().is_empty() => {
                Some(node.start_byte()..node.start_byte())
            }
            _ => None,
        }
    }

    fn verbatim_text_start(&self, node: Node) -> Option<usize> {
        (node.kind() == "raw_string_content").then(|| node.start_byte())
    }

    /// The types of a function's parameters change with its signature.
    fn base_name<'n>(&self, name: &'n str) -> &'n str {
        let base = name
            .rfind(')')
            .and_then(|at| without_last_group(name.get(..=at)?, '(', ')'))
            .unwrap_or(name);
        if base.starts_with("operator") {
            return base;
        }
        without_last_group(base, '<', '>').unwrap_or(base)
    }

    fn is_block_statement(&self, kind: &str) -> bool {
        matches!(
            kind,
            "compound_statement"
                | "if_statement"
                | "for_statement"
                | "for_range_loop"
                | "while_statement"
                | "do_statement"
                | "switch_statement"
                | "try_statement"
        )
    }

    fn starts_statement(&self, token: Node) -> bool {
        token.kind().starts_with('#')
    }

    fn file_body(&self, syntax: &Syntax) -> Body {
        Body {
            collection: None,
            head_end: 0,
            statements: cpp_statements(syntax.root()),
        }
    }

    fn own_body<'t>(&self, node: Node<'t>) -> Option<Node<'t>> {
        if node.kind() == "compound_statement" && node.prev_sibling().is_some_and(opens_block) {
            return Some(node);
        }
        node.child_by_field_name("body")
    }

    fn body_statements(&self, body: Node) -> Vec<(Range<usize>, u16)> {
        cpp_statements(body)
    }

    fn has_syntax_error(&self, tree: &Tree, source: &str) -> bool {
        tree.root_node().has_error()
            && Syntax::of_errors(tree.clone(), source, self.grammar())
                .nodes()
                .any(|node| (node.is_error() || node.is_missing()) && !is_macro_error(node))
    }
}

impl LanguageGraph for Cpp {
    fn rules(&self) -> &GraphRules {
        &RULES
    }

    fn references(&self, syntax: &Syntax) -> References {
        references::find(syntax)
    }

    /// Includes say what a file shares, not its path.
    fn scope_of<'p>(&self, _path: &'p str) -> &'p str {
        "namespaces of C++"
    }

    /// `shop.Cart` of what is in `Cart<int>` in `shop`. The names of an
    /// anonymous namespace are those of what is around it.
    fn owner_key(&self, path: &[&str]) -> String {
        let named: Vec<String> = path
            .iter()
            .filter(|name| **name != ANONYMOUS_NAMESPACE)
            .map(|name| self.base_name(name).replace("::", "."))
            .collect();
        named.join(".")
    }

    /// A call spells no types, and a member defined apart from its class is
    /// called without it. A constructor is kept apart from its type, which
    /// has the same name.
    fn names_in_uses<'n>(&self, kind: &str, name: &'n str) -> Vec<&'n str> {
        let base = without_scope(self.base_name(name));
        match kind {
            "constructor" => constructor_key(name).into_iter().collect(),
            "variable" | "type" if name.contains(", ") => name.split(", ").collect(),
            _ => (base != name).then_some(base).into_iter().collect(),
        }
    }

    fn parameter_count(&self, name: &str) -> Option<usize> {
        let signature = name.get(..=name.rfind(')')?)?;
        // A function of a variable number of arguments takes any.
        (!signature.contains("..."))
            .then(|| parameter_count(signature))
            .flatten()
    }

    fn mentioned<'n>(&self, kind: &str, name: &'n str) -> Mentioned<'n> {
        let base = without_scope(self.base_name(name));
        match kind {
            "namespace" => Mentioned::Unnamed,
            "variable" | "type" if name.contains(", ") => Mentioned::Unnamed,
            "constructor" => Mentioned::Called(base),
            _ if base.starts_with("operator") || base.starts_with('~') => Mentioned::Unnamed,
            _ => Mentioned::Anywhere(base),
        }
    }

    /// `#include`, `using namespace shop;`, `namespace shop {` and `class
    /// Cart;`; not `using Basket = Cart;`, which uses `Cart`.
    fn is_import_line(&self, line: &str) -> bool {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words[..] {
            ["using", ..] => !line.contains('='),
            ["namespace", ..] => true,
            ["class" | "struct" | "union" | "enum", name] => name.ends_with(';'),
            _ => line.starts_with("#include"),
        }
    }

    fn is_test(&self, candidate: &TestCandidate) -> bool {
        candidate.kind == "test"
    }
}

/// `total` of `Cart::total`, `operator int` of `Cart::operator int`.
fn without_scope(name: &str) -> &str {
    let mut depth = 0_usize;
    let mut start = 0;
    for (at, character) in name.char_indices() {
        if depth == 0 && name.get(start..).is_some_and(is_operator) {
            break;
        }
        match character {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            ':' if depth == 0 => start = at + 1,
            _ => {}
        }
    }
    name.get(start..).unwrap_or(name)
}

fn is_operator(name: &str) -> bool {
    name.strip_prefix("operator").is_some_and(|rest| {
        !rest.starts_with(|character: char| character.is_alphanumeric() || character == '_')
    })
}

/// `Cart(` of the constructor `Cart::Cart(int)`.
fn constructor_key(name: &str) -> Option<&str> {
    let base = Cpp.base_name(name);
    let start = base.len() - without_scope(base).len();
    name.get(start..=base.len())
}

/// Whether `text` starts with a name in capitals, as macros have.
fn starts_with_macro(text: &str) -> bool {
    let name = text
        .split(|character: char| !character.is_alphanumeric() && character != '_')
        .next()
        .unwrap_or_default();
    name.len() > 1
        && name.contains(|character: char| character.is_ascii_uppercase())
        && !name.contains(|character: char| character.is_ascii_lowercase())
}

/// Whether the ERROR or MISSING `node` is only there because the grammar sees
/// a macro before it is expanded. The declarations around it are as they seem.
/// It reads the text of the nodes around `node`: in a `Syntax::of_errors` those
/// without an error have no children.
fn is_macro_error(node: Node) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    match parent.kind() {
        // `TEST_CASE("adds") { … }`
        "expression_statement" if node.is_missing() => {
            node.kind() == ";" && starts_with_macro(parent.text())
        }
        // `SHOP_API int total();`
        "function_definition" | "declaration" | "field_declaration" if node.is_error() => node
            .prev_sibling()
            .is_some_and(|previous| starts_with_macro(previous.text())),
        // `public slots:`, `signals:`
        "field_declaration_list" => matches!(
            node.text().trim_end_matches(':').trim_end(),
            "slots" | "signals" | "Q_SLOTS" | "Q_SIGNALS"
        ),
        _ => false,
    }
}

/// `source` with the macros that would make the grammar misread the
/// declarations around them turned into comments, and so are the two halves of
/// an `extern "C"` block that only C++ compiles: the grammar pairs braces
/// across the directives around them.
fn without_macros(source: &str) -> Cow<'_, str> {
    let mut comments = Vec::new();
    let (mut opened, mut closed) = (Vec::new(), Vec::new());
    let mut in_comment = false;
    let mut in_cpp_only = false;
    let mut starts_declaration = true;
    let mut start = 0;
    for line in source.split_inclusive('\n') {
        let line_start = start;
        start += line.len();
        let was_in_comment = in_comment;
        in_comment = ends_in_comment(line, in_comment);
        let code = line.trim();
        // A comment put inside another would end it.
        if was_in_comment || code.is_empty() {
            continue;
        }
        let at = line_start + line.len() - line.trim_start().len();
        let below = || {
            source
                .get(start..)
                .unwrap_or_default()
                .trim_start()
                .chars()
                .next()
        };
        if in_cpp_only && code.starts_with("extern \"C\"") && code.ends_with('{') {
            opened.push(at..at + code.len());
        } else if in_cpp_only && code.starts_with('}') {
            closed.push(at);
        } else if is_macro_name(code) {
            if starts_declaration
                && below().is_some_and(|next| next.is_alphabetic() || "_~#[/".contains(next))
            {
                comments.push(at..at + code.len());
            }
        } else if let Some(range) = export_macro(code, below()) {
            comments.push(at + range.start..at + range.end);
        }
        in_cpp_only = code.starts_with("#if") && code.contains("__cplusplus");
        starts_declaration = code.starts_with(['#', '/'])
            || code.ends_with(['{', '}', ';', ':', '/'])
            || is_macro_name(code);
    }
    if opened.len() == closed.len() {
        comments.append(&mut opened);
    } else {
        closed.clear();
    }
    if comments.is_empty() && closed.is_empty() {
        return Cow::Borrowed(source);
    }
    let mut text = source.to_owned();
    for range in comments {
        let hidden = format!("/*{}*/", "_".repeat(range.len().saturating_sub(4)));
        text.replace_range(range, &hidden);
    }
    for at in closed {
        text.replace_range(at..=at, ";");
    }
    Cow::Owned(text)
}

/// Whether `text` is a macro's name alone, long enough for a comment.
fn is_macro_name(text: &str) -> bool {
    text.len() >= 4
        && starts_with_macro(text)
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

/// Where `SHOP_API` is in a line `class SHOP_API Cart …` that starts a type's
/// definition. `below` is what the next line starts with.
fn export_macro(line: &str, below: Option<char>) -> Option<Range<usize>> {
    let is_word = |character: char| character.is_alphanumeric() || character == '_';
    ["class ", "struct ", "union "]
        .iter()
        .flat_map(|keyword| line.match_indices(keyword))
        .filter(|&(at, _)| {
            line.get(..at)
                .is_some_and(|before| !before.ends_with(is_word))
        })
        .find_map(|(at, keyword)| {
            let rest = line.get(at + keyword.len()..)?.trim_start();
            let (word, after) = rest.split_once(char::is_whitespace)?;
            let named = after.trim_start();
            let behind = named.trim_start_matches(is_word);
            let name = named.strip_suffix(behind)?;
            let behind = behind.trim_start();
            // Without a body, `struct SIZE size;` declares a variable.
            let has_body = match behind.chars().next() {
                None => matches!(below, Some('{' | ':')),
                Some(':') => !behind.starts_with("::"),
                Some(next) => matches!(next, '{' | '<') || behind.starts_with("final"),
            };
            let start = line.len() - rest.len();
            (is_macro_name(word) && !name.is_empty() && name != "final" && has_body)
                .then(|| start..start + word.len())
        })
}

/// Whether a block comment is open at the end of `line`, which starts in one
/// if `in_comment`.
fn ends_in_comment(line: &str, in_comment: bool) -> bool {
    let mut in_comment = in_comment;
    let mut rest = line;
    loop {
        if in_comment {
            let Some((_, after)) = rest.split_once("*/") else {
                return true;
            };
            rest = after;
            in_comment = false;
        }
        let Some(at) = rest.find(['/', '"']) else {
            return false;
        };
        let (_, found) = rest.split_at(at);
        if found.starts_with("//") {
            return false;
        } else if let Some(comment) = found.strip_prefix("/*") {
            in_comment = true;
            rest = comment;
        } else if let Some(string) = found.strip_prefix('"') {
            let mut escaped = false;
            let end = string.find(|character: char| {
                let ends = character == '"' && !escaped;
                escaped = character == '\\' && !escaped;
                ends
            });
            let Some(end) = end else {
                return false;
            };
            rest = string.get(end + 1..).unwrap_or_default();
        } else {
            rest = found.get(1..).unwrap_or_default();
        }
    }
}

/// Whether `node` is the call of a macro that the block after it belongs to:
/// `TEST_CASE("adds") { … }`.
fn opens_block(node: Node) -> bool {
    node.kind() == "expression_statement"
        && starts_with_macro(node.text())
        && node.children().last().is_some_and(Node::is_missing)
        && node
            .next_sibling()
            .is_some_and(|next| next.kind() == "compound_statement")
}

/// The statements of `container`, with those in a conditional directive or an
/// `extern "C"` block in its place: an include guard holds a whole header.
fn cpp_statements(container: Node) -> Vec<(Range<usize>, u16)> {
    let mut found: Vec<(Range<usize>, u16)> = Vec::new();
    let mut pending: Vec<Node> = container
        .children()
        .filter(|child| !matches!(child.kind(), "{" | "}"))
        .collect();
    pending.reverse();
    while let Some(node) = pending.pop() {
        if let Some((head_end, inside)) = transparent(node) {
            found.push((node.start_byte()..head_end, node.kind_id()));
            let before = pending.len();
            pending.extend(
                inside
                    .children()
                    .filter(|child| child.start_byte() >= head_end),
            );
            pending[before..].reverse();
            continue;
        }
        let range = node.byte_range();
        let text = node.text().trim_end();
        if text.is_empty() {
            continue;
        }
        let adjoins = found
            .last()
            .is_some_and(|(last, _)| last.end == range.start);
        match found.last_mut() {
            // The `;` of a class, the `:` of `public`.
            Some((last, _)) if adjoins && matches!(node.kind(), ";" | ":") => last.end = range.end,
            Some(last) if node.prev_sibling().is_some_and(opens_block) => {
                *last = (last.0.start..range.end, node.kind_id());
            }
            _ if node.is_named() || matches!(node.kind(), ";" | "}" | "#endif") => {
                // The grammar ends a directive after its line break.
                let end = range.start + text.len();
                found.push((range.start..end, node.kind_id()));
            }
            _ => {}
        }
    }
    found
}

/// Where the head of `node` ends and what holds its statements, when they are
/// as good as beside it.
fn transparent(node: Node<'_>) -> Option<(usize, Node<'_>)> {
    match node.kind() {
        "preproc_if" | "preproc_ifdef" | "preproc_elif" | "preproc_elifdef" | "preproc_else" => {
            let head = node
                .child_by_field_name("condition")
                .or_else(|| node.child_by_field_name("name"))
                .or_else(|| node.children().next())?;
            Some((head.end_byte(), node))
        }
        "linkage_specification" => {
            let body = node
                .child_by_field_name("body")
                .filter(|body| body.kind() == "declaration_list")?;
            Some((body.children().next()?.end_byte(), body))
        }
        _ => None,
    }
}

/// A declaration of a namespace, a type, a function, a variable or a macro. A
/// data member is a line of its class, and a declaration in a function a line
/// of that.
fn cpp_entity(node: Node<'_>) -> Option<Found<'_>> {
    match node.kind() {
        "namespace_definition" => {
            let name = node.child_by_field_name("name").map_or_else(
                || Name::Composed {
                    text: ANONYMOUS_NAMESPACE.to_owned(),
                    excluded: Vec::new(),
                },
                Name::from,
            );
            Some(Found::new("namespace", name, &["declaration_list"]))
        }
        "class_specifier" => cpp_type(node, "class", &["field_declaration_list"]),
        "struct_specifier" => cpp_type(node, "struct", &["field_declaration_list"]),
        "union_specifier" => cpp_type(node, "union", &["field_declaration_list"]),
        "enum_specifier" => cpp_type(node, "enum", &[]),
        "function_definition" => gtest(node).or_else(|| function(node)),
        "declaration" | "field_declaration" if is_declared_outside_functions(node) => {
            function(node).or_else(|| {
                (node.kind() == "declaration" && !declares_type(node))
                    .then(|| variable(node))
                    .flatten()
            })
        }
        "type_definition" if is_declared_outside_functions(node) && !declares_type(node) => {
            Some(declared("type", declared_names(node)?, node))
        }
        "alias_declaration" if is_declared_outside_functions(node) => {
            Some(declared("type", node.child_by_field_name("name")?, node))
        }
        "concept_definition" => Some(declared("concept", node.child_by_field_name("name")?, node)),
        "preproc_function_def" => macro_definition(node),
        // One without a value is a flag, or the include guard's.
        "preproc_def" if node.child_by_field_name("value").is_some() => macro_definition(node),
        "expression_statement" if opens_block(node) => catch_test(node),
        _ => None,
    }
}

/// An entity whose span is that of the template or friend declaration around
/// `node`, if any.
fn declared<'t>(kind: &'static str, name: impl Into<Name<'t>>, node: Node<'t>) -> Found<'t> {
    let mut found = Found::new(kind, name, &[]);
    found.outer = around(node, &["template_declaration", "friend_declaration"]);
    found
}

/// The outermost of the ancestors of `node` that are of `kinds`, with none of
/// another kind between.
fn around<'t>(node: Node<'t>, kinds: &[&str]) -> Option<Node<'t>> {
    std::iter::successors(node.parent(), |parent| parent.parent())
        .take_while(|parent| kinds.contains(&parent.kind()))
        .last()
}

/// A type with a body; without one it is only mentioned.
fn cpp_type<'t>(
    node: Node<'t>,
    kind: &'static str,
    body_kinds: &'static [&'static str],
) -> Option<Found<'t>> {
    node.child_by_field_name("body")?;
    let outer = around(
        node,
        &[
            "template_declaration",
            "declaration",
            "field_declaration",
            "type_definition",
        ],
    );
    let name = match node.child_by_field_name("name") {
        Some(name) => name.into(),
        None => declared_names(outer.filter(|outer| outer.kind() == "type_definition")?)?,
    };
    let mut found = Found::new(kind, name, body_kinds);
    found.outer = outer;
    Some(with_semicolon(found, outer.unwrap_or(node)))
}

/// The grammar leaves the `;` of `class Cart { … };` beside the class.
fn with_semicolon<'t>(mut found: Found<'t>, node: Node<'t>) -> Found<'t> {
    found.end = node
        .next_sibling()
        .filter(|next| next.text() == ";" && next.start_byte() == node.end_byte())
        .map(Node::end_byte);
    found
}

/// Whether `declaration` declares a type that is an entity of its own.
fn declares_type(declaration: Node) -> bool {
    declaration.child_by_field_name("type").is_some_and(|node| {
        node.child_by_field_name("body").is_some()
            && (node.child_by_field_name("name").is_some()
                || declaration.kind() == "type_definition")
    })
}

/// Whether the declaration `node` is of the file, a namespace or a type, and
/// not a local in a block that the grammar found outside every function.
fn is_declared_outside_functions(node: Node) -> bool {
    std::iter::successors(node.parent(), |parent| parent.parent())
        .all(|parent| parent.kind() != "compound_statement")
}

fn macro_definition(node: Node<'_>) -> Option<Found<'_>> {
    let mut found = Found::new("macro", node.child_by_field_name("name")?, &[]);
    // The grammar ends a directive after its line break.
    found.end = Some(node.start_byte() + node.text().trim_end().len());
    Some(found)
}

/// `CartTest.Adds` of `TEST(CartTest, Adds) { … }`, as `GoogleTest` prints it.
fn gtest(node: Node<'_>) -> Option<Found<'_>> {
    let (function, name) = declared_function(node.child_by_field_name("declarator")?)?;
    if !TEST_FUNCTIONS.contains(&name.text()) {
        return None;
    }
    let parts: Vec<Node> = function
        .child_by_field_name("parameters")?
        .named_children()
        .filter(|part| !is_comment(part.kind()))
        .collect();
    let names: Vec<&str> = parts.iter().map(|part| part.text()).collect();
    Some(Found::new(
        "test",
        Name::Composed {
            text: names.join("."),
            excluded: parts,
        },
        &[],
    ))
}

/// `adds items` of `TEST_CASE("adds items", "[cart]") { … }`.
fn catch_test(node: Node<'_>) -> Option<Found<'_>> {
    let call = node.named_child(0)?;
    let called = call.child_by_field_name("function")?;
    if !TEST_CALLS.contains(&called.text()) || !is_declared_outside_functions(node) {
        return None;
    }
    let name = call
        .child_by_field_name("arguments")?
        .named_children()
        .find(|argument| argument.kind() == "string_literal")?
        .named_child(0)?;
    let mut found = Found::new("test", name, &[]);
    found.end = node.next_sibling().map(Node::end_byte);
    Some(found)
}

fn function(node: Node<'_>) -> Option<Found<'_>> {
    let (function, name) = declared_function(node.child_by_field_name("declarator")?)?;
    let last = std::iter::successors(Some(name), |name| {
        (name.kind() == "qualified_identifier")
            .then(|| name.child_by_field_name("name"))
            .flatten()
    })
    .last()?;
    let mut excluded = vec![name];
    // `operator int() const` is one node, with its parameters inside.
    let conversion = (last.kind() == "operator_cast")
        .then(|| last.child_by_field_name("declarator"))
        .flatten();
    let mut text = match conversion {
        Some(parameters) => {
            spelled(leaves(last).take_while(|leaf| leaf.start_byte() < parameters.start_byte()))
        }
        None => spelled(leaves(last)),
    };
    let function = conversion.unwrap_or(function);
    let mut signature = Vec::new();
    if let Some(parameters) = function.child_by_field_name("parameters") {
        let types: Vec<Vec<Node>> = parameters
            .children()
            .filter(|child| child.is_named() || child.kind() == "...")
            .filter(|child| !is_comment(child.kind()))
            .map(parameter_type)
            .collect();
        let mut listed: Vec<String> = types
            .iter()
            .map(|leaves| spelled(leaves.iter().copied()))
            .collect();
        // `total(void)` is how C spells `total()`.
        listed.retain(|declared| declared != "void");
        text.push_str(&format!("({})", listed.join(", ")));
        signature.extend(types.into_iter().flatten());
    }
    for qualifier in function
        .named_children()
        .filter(|child| matches!(child.kind(), "type_qualifier" | "ref_qualifier"))
    {
        text.push(' ');
        text.push_str(qualifier.text());
        signature.push(qualifier);
    }
    excluded.extend(signature);
    // `Cart::total` keeps its class in its name: that is declared elsewhere,
    // mostly in a header.
    let scope = spelled(leaves(name).take_while(|leaf| leaf.start_byte() < last.start_byte()));
    let class = if scope.is_empty() {
        class_around(node)
    } else {
        Some(without_scope(Cpp.base_name(scope.trim_end_matches(':'))))
    };
    let kind = if class == Some(last.text()) {
        "constructor"
    } else if scope.is_empty() {
        "function"
    } else {
        "method"
    };
    text.insert_str(0, &scope);
    Some(declared(kind, Name::Composed { text, excluded }, node))
}

/// The name of the class whose member `node` is.
fn class_around(node: Node<'_>) -> Option<&str> {
    let class = std::iter::successors(node.parent(), |parent| parent.parent())
        .find(|parent| parent.kind() == "field_declaration_list")?
        .parent()?;
    let name = class.child_by_field_name("name")?;
    Some(without_scope(Cpp.base_name(name.text())))
}

/// The declarator of a function below the `*` and `&` of what it returns, and
/// the function's name. A pointer to a function is none: `(*hook)(int)`.
fn declared_function(declarator: Node<'_>) -> Option<(Node<'_>, Node<'_>)> {
    std::iter::successors(Some(declarator), |node| inner_declarator(*node)).find_map(|node| {
        let name = match node.kind() {
            "function_declarator" => node.child_by_field_name("declarator")?,
            "operator_cast" | "qualified_identifier" => node,
            _ => return None,
        };
        let is_name = match name.kind() {
            "identifier" | "field_identifier" | "destructor_name" | "operator_name"
            | "template_function" | "template_method" | "operator_cast" => true,
            "qualified_identifier" => {
                node.kind() == "function_declarator"
                    || leaves(name).any(|leaf| {
                        leaf.parent()
                            .is_some_and(|parent| parent.kind() == "operator_cast")
                    })
            }
            _ => false,
        };
        is_name.then_some((node, name))
    })
}

/// What `declarator` wraps: some of them give it no field.
fn inner_declarator(declarator: Node<'_>) -> Option<Node<'_>> {
    declarator.child_by_field_name("declarator").or_else(|| {
        declarator.named_children().find(|child| {
            child.kind().ends_with("_declarator")
                || matches!(child.kind(), "identifier" | "field_identifier")
        })
    })
}

/// The leaves of `parameter` without its name and default value, nor the
/// names in the parameters of a function it points to.
fn parameter_type(parameter: Node<'_>) -> Vec<Node<'_>> {
    let names: Vec<Node> = parameter
        .named_descendants_without(|_| false)
        .filter(|node| node.kind().ends_with("parameter_declaration"))
        .filter_map(|node| {
            std::iter::successors(node.child_by_field_name("declarator"), |node| {
                inner_declarator(*node)
            })
            .find(|node| node.kind() == "identifier")
        })
        .collect();
    let default = parameter.child_by_field_name("default_value");
    leaves(parameter)
        .filter(|leaf| !names.contains(leaf))
        .take_while(|leaf| {
            default.is_none_or(|default| {
                leaf.start_byte() < default.start_byte() && leaf.kind() != "="
            })
        })
        .collect()
}

/// The tokens of `node`, without comments.
fn leaves(node: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    let mut pending = vec![node];
    std::iter::from_fn(move || {
        while let Some(node) = pending.pop() {
            if is_comment(node.kind()) {
                continue;
            }
            if !node.has_children() {
                return Some(node);
            }
            let before = pending.len();
            pending.extend(node.children());
            pending[before..].reverse();
        }
        None
    })
}

/// The text of `tokens` with the same spaces however the source lays them
/// out: `const char*` of `const char *`.
fn spelled<'t>(tokens: impl Iterator<Item = Node<'t>>) -> String {
    let is_word = |character: char| character.is_alphanumeric() || character == '_';
    let mut text = String::new();
    for token in tokens.map(Node::text) {
        let previous = text.chars().next_back();
        let separates = token.starts_with(is_word)
            && previous
                .is_some_and(|previous| is_word(previous) || matches!(previous, '*' | '&' | '>'));
        if separates || previous == Some(',') {
            text.push(' ');
        }
        text.push_str(token);
    }
    text
}

fn variable(node: Node<'_>) -> Option<Found<'_>> {
    Some(declared("variable", declared_names(node)?, node))
}

/// `x, y` of `int x, *y;`: one declaration is one entity.
fn declared_names(node: Node<'_>) -> Option<Name<'_>> {
    let names: Vec<Node> = node
        .children_by_field_name("declarator")
        .filter_map(|declarator| {
            std::iter::successors(Some(declarator), |node| inner_declarator(*node))
                .last()
                .filter(|name| {
                    matches!(
                        name.kind(),
                        "identifier" | "type_identifier" | "qualified_identifier"
                    )
                })
        })
        .collect();
    match names[..] {
        [] => None,
        [name] => Some(name.into()),
        _ => {
            let listed: Vec<&str> = names.iter().map(|name| name.text()).collect();
            Some(Name::Composed {
                text: listed.join(", "),
                excluded: names,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Cpp, GRAMMAR, HIGHLIGHTS, cpp_statements};
    use semdiff_lang_api::LanguagePlugin;
    use semdiff_lang_api::extract::Entity;
    use semdiff_lang_api::syntax::Syntax;
    use semdiff_lang_api::testing::{breadcrumbs, entities, statement_kind_names, syntax, tokens};
    use semdiff_lang_api::tokens::parse_tree;

    fn extract(source: &str) -> Vec<Entity> {
        entities(&Cpp, "a.cpp", source)
    }

    fn kinds_and_names(entities: &[Entity]) -> Vec<(&str, &str)> {
        entities
            .iter()
            .map(|entity| (entity.kind.as_str(), entity.name.as_str()))
            .collect()
    }

    fn names(source: &str) -> Vec<String> {
        extract(source)
            .into_iter()
            .map(|entity| entity.name)
            .collect()
    }

    fn text_of<'s>(source: &'s str, entity: &Entity) -> &'s str {
        &source[entity.span.start_byte..entity.span.end_byte]
    }

    fn statements_of(source: &str) -> Vec<&str> {
        cpp_statements(syntax(&Cpp, source).root())
            .into_iter()
            .map(|(range, _)| &source[range])
            .collect()
    }

    fn has_error(source: &str) -> bool {
        let tree = parse_tree(&Cpp, source).expect("parse");
        let has_error = Cpp.has_syntax_error(&tree, source);
        let errors = Cpp.leaves(&Syntax::new(tree, source, &GRAMMAR), &[]).errors;
        assert_eq!(has_error, !errors.is_empty(), "{source}");
        has_error
    }

    #[test]
    fn the_highlight_queries_fit_the_grammar() {
        assert!(HIGHLIGHTS.is_some());
    }

    #[test]
    fn declarations_are_namespaces_types_functions_variables_and_macros() {
        let source = "\
#ifndef CART_H
#define CART_H
#define LIMIT 10
#define TWICE(x) ((x) * 2)
#include <vector>
namespace shop::billing {
class Item;
template <typename T>
class Cart : public Base<T> {
public:
    explicit Cart(int id);
    ~Cart();
    virtual int total(const std::vector<Item>& items, int count = 1) const = 0;
    Cart& operator+=(const Cart& other);
    operator bool() const { return true; }
    int count, *next = nullptr;
    void (*hook)(int);
    struct Line { int a; };
    template <class U> void add(U&& item) { }
    friend bool same(Cart a, Cart b) { return true; }
};
enum class Size { Small, Large };
union Value { int a; float b; };
typedef struct { int x; } Point;
typedef int (*Pricing)(int);
using Carts = std::vector<Cart<int>>;
template <typename T> concept Small = sizeof(T) < 4;
constexpr int limit = 3;
int x, *y;
struct Money { int amount; } zero;
}
namespace {
const char *find(const char *text);
}
using std::vector;
#endif
";
        assert_eq!(
            kinds_and_names(&extract(source)),
            [
                ("macro", "LIMIT"),
                ("macro", "TWICE"),
                ("namespace", "shop::billing"),
                ("class", "Cart"),
                ("constructor", "Cart(int)"),
                ("method", "~Cart()"),
                ("method", "total(const std::vector<Item>&, int) const"),
                ("method", "operator+=(const Cart&)"),
                ("method", "operator bool() const"),
                ("struct", "Line"),
                ("method", "add(U&&)"),
                ("method", "same(Cart, Cart)"),
                ("enum", "Size"),
                ("union", "Value"),
                ("struct", "Point"),
                ("type", "Pricing"),
                ("type", "Carts"),
                ("concept", "Small"),
                ("variable", "limit"),
                ("variable", "x, y"),
                ("struct", "Money"),
                ("namespace", "(anonymous namespace)"),
                ("function", "find(const char*)"),
            ]
        );
    }

    #[test]
    fn a_member_defined_outside_its_class_keeps_the_class_in_its_name() {
        let source = "\
namespace shop {
Cart::Cart(int id) : id(id) { }
Cart::~Cart() { }
int shop::Cart::total() const { return 1; }
template <typename T> void Basket<T>::add(T item) { }
bool Cart::operator==(const Cart& other) const { return true; }
Cart::operator int() const { return 1; }
}
";
        assert_eq!(
            kinds_and_names(&extract(source)),
            [
                ("namespace", "shop"),
                ("constructor", "Cart::Cart(int)"),
                ("method", "Cart::~Cart()"),
                ("method", "shop::Cart::total() const"),
                ("method", "Basket<T>::add(T)"),
                ("method", "Cart::operator==(const Cart&) const"),
                ("method", "Cart::operator int() const"),
            ]
        );
    }

    #[test]
    fn a_signature_has_the_types_of_the_parameters_without_layout() {
        for (source, name) in [
            ("int f(const char *text);", "f(const char*)"),
            ("int f(const char* text);", "f(const char*)"),
            (
                "int f(const char *const text = \"\");",
                "f(const char* const)",
            ),
            (
                "int f(std::map<int,\n  Item> items);",
                "f(std::map<int, Item>)",
            ),
            ("int f(int /* a */ count, ...);", "f(int, ...)"),
            (
                "int f(void (*hook)(int count), int);",
                "f(void(*)(int), int)",
            ),
            ("int f(int counts[3]);", "f(int[3])"),
            ("int f(void);", "f()"),
            ("template <typename... A> int f(A&&... args);", "f(A&&...)"),
            ("auto f(int a) -> int { return a; }", "f(int)"),
            ("template <> int f<int>(int a) { return a; }", "f<int>(int)"),
        ] {
            assert_eq!(names(source), [name], "{source}");
        }
    }

    #[test]
    fn the_base_name_of_a_function_has_no_types() {
        for (name, base) in [
            ("add(Item, int)", "add"),
            ("Cart<T>::total() const", "Cart<T>::total"),
            ("f(void(*)(int), int)", "f"),
            ("pick<int>(int)", "pick"),
            ("operator()(int) const", "operator()"),
            ("operator<(const Cart&) const", "operator<"),
            ("operator>>(Cart&)", "operator>>"),
            ("operator int() const", "operator int"),
            ("Cart", "Cart"),
        ] {
            assert_eq!(Cpp.base_name(name), base, "{name}");
        }
    }

    #[test]
    fn an_entity_has_its_comments_template_and_semicolon() {
        for entity in [
            "/// A cart.\n// Kept small.\ntemplate <typename T>\nclass Cart { };",
            "/** A point. */\ntypedef struct { int x; } Point;",
            "struct Cart { } cart;",
            "#define TWICE(x) \\\n    ((x) * 2)",
            "TEST_CASE(\"adds\") {\n    CHECK(1);\n}",
        ] {
            let source = format!("#include <a>\n\n{entity}\n\nint after;\n");
            assert_eq!(text_of(&source, &extract(&source)[0]), entity);
        }
    }

    #[test]
    fn a_type_without_a_body_is_a_statement() {
        assert!(extract("class Cart;\nstruct Item;\nenum class Size : int;\n").is_empty());
        assert_eq!(
            names("struct cart *find(struct item *item);"),
            ["find(struct item*)"]
        );
    }

    #[test]
    fn locals_are_statements_of_their_function() {
        let source = "\
int total() {
    int count = 0;
    struct Line { int a; };
    Item item(count);
    auto add = [](int a) { return a; };
    return count;
}
";
        assert_eq!(names(source), ["total()"]);
    }

    #[test]
    fn tests_are_named_as_their_framework_prints_them() {
        let source = "\
TEST(CartTest, Adds) { int a = 1; }
TEST_F(CartTest, Clears) { }
TEST_CASE(\"adds items\", \"[cart]\") {
    int a = 1;
    SECTION(\"twice\") { int b = 1; }
}
SCENARIO(\"a full cart\") { }
CHECK_ALL(\"no\") { int a = 1; }
";
        assert_eq!(
            kinds_and_names(&extract(source)),
            [
                ("test", "CartTest.Adds"),
                ("test", "CartTest.Clears"),
                ("test", "adds items"),
                ("test", "a full cart"),
            ]
        );
    }

    #[test]
    fn what_an_export_macro_hides_is_found() {
        let source = "\
#include <a.h>
SHOP_BEGIN
namespace detail {
class SHOP_API Cart : public Base {
    Q_OBJECT
public:
    explicit Cart(int id);
    ~Cart();
    int total() const { return count; }
public slots:
    void clear();
signals:
    void cleared();
private:
    int count;
};
struct SHOP_API Item final
{
    int price;
};
SHOP_API int total(int count);
SHOP_INLINE int one() { return 1; }
}
SHOP_END
";
        assert!(!has_error(source));
        assert_eq!(
            breadcrumbs(&Cpp, "a.h", source),
            [
                "detail",
                "detail > Cart",
                "detail > Cart > Cart(int)",
                "detail > Cart > ~Cart()",
                "detail > Cart > total() const",
                "detail > Cart > clear()",
                "detail > Cart > cleared()",
                "detail > Item",
                "detail > total(int)",
                "detail > one()",
            ]
        );
        let tokens = tokens(&Cpp, source);
        for hidden in ["SHOP_BEGIN", "Q_OBJECT", "SHOP_END"] {
            assert!(tokens.iter().any(|token| token == hidden), "{hidden}");
        }
    }

    #[test]
    fn only_macros_are_hidden_from_the_grammar() {
        for (source, text) in [
            ("class SHOP_API Cart {", "class /*____*/ Cart {"),
            (
                "template <class T> class SHOP_API Cart\n{",
                "template <class T> class /*____*/ Cart\n{",
            ),
            ("int a;\nSHOP_END\nint b;", "int a;\n/*____*/\nint b;"),
            (
                "#ifdef __cplusplus\nextern \"C\" {\n#endif\n#if defined(__cplusplus)\n} // extern \"C\"\n#endif",
                "#ifdef __cplusplus\n/*________*/\n#endif\n#if defined(__cplusplus)\n; // extern \"C\"\n#endif",
            ),
        ] {
            assert_eq!(Cpp.grammar_text(source), text);
        }
        for source in [
            "struct SIZE size;",
            "struct SIZE size = make();",
            "class SIZE final {",
            "class SHOP {",
            "class Cart {",
            "enum Size {\n    SMALL,\n    LARGE\n};",
            "enum Size {\n    ONLY\n};",
            "int size =\n    LIMIT\n    + 1;",
            "/*\nclass SHOP_API Cart {\nSHOP_END\n*/",
            "extern \"C\" {\nint a;\n}",
            // One half alone is a mistake.
            "#ifdef __cplusplus\nextern \"C\" {\n#endif\nint a;",
        ] {
            assert_eq!(Cpp.grammar_text(source), source);
        }
    }

    #[test]
    fn a_macro_is_no_syntax_error_but_a_mistake_is() {
        for source in [
            "TEST_CASE(\"adds\") { SECTION(\"one\") { CHECK(1); } }",
            "#ifdef __cplusplus\nextern \"C\" {\n#endif\nint a(void);\n#ifdef __cplusplus\n}\n#endif\n",
        ] {
            assert!(!has_error(source), "{source}");
        }
        for source in [
            "int total( { }",
            "int total() { add() return 1; }",
            "class Cart { int a }",
            "int total() {",
            "#ifdef DEBUG\nint a;\n",
        ] {
            assert!(has_error(source), "{source}");
        }
    }

    #[test]
    fn an_include_guard_and_extern_c_leave_their_statements_apart() {
        let source = "\
#ifndef CART_H
#define CART_H
#include <a.h>
class Cart { };
extern \"C\" {
int one(void);
}
#if A
int two(void);
#elif B
int three(void);
#else
int four(void);
#endif
#endif
";
        assert_eq!(
            statements_of(source),
            [
                "#ifndef CART_H",
                "#define CART_H",
                "#include <a.h>",
                "class Cart { };",
                "extern \"C\" {",
                "int one(void);",
                "}",
                "#if A",
                "int two(void);",
                "#elif B",
                "int three(void);",
                "#else",
                "int four(void);",
                "#endif",
                "#endif",
            ]
        );
    }

    #[test]
    fn declarations_split_into_their_statements() {
        for (source, head, kinds) in [
            (
                "class A {\npublic:\n    int a;\n    void b();\n};",
                "class A {",
                &["access_specifier", "field_declaration", "field_declaration"][..],
            ),
            (
                "template <typename T>\nint f(T a) {\n    // a\n    return a;\n}",
                "template <typename T>\nint f(T a) {",
                &["comment", "return_statement"],
            ),
            ("namespace a { int b; }", "namespace a {", &["declaration"]),
            (
                "enum A { B, C };",
                "enum A {",
                &["enumerator", "enumerator"],
            ),
            (
                "TEST_CASE(\"a\") { int b; }",
                "TEST_CASE(\"a\") {",
                &["declaration"],
            ),
        ] {
            let syntax = syntax(&Cpp, source);
            let body = Cpp
                .declaration_body(&syntax, &(0..source.len()))
                .expect("body");
            assert_eq!(&source[..body.head_end], head);
            assert_eq!(statement_kind_names(&GRAMMAR, &body), kinds, "{source}");
        }
        let prototype = "int f(int a);";
        assert!(
            Cpp.declaration_body(&syntax(&Cpp, prototype), &(0..prototype.len()))
                .is_none()
        );
    }

    #[test]
    fn a_macro_is_compared_by_word_and_line_breaks_are_layout() {
        assert_eq!(
            tokens(&Cpp, "#define TWICE(x) (x * 2)\n#include <a>\n"),
            [
                "#define", "TWICE", "(", "x", ")", "(", "x", "*", "2", ")", "#include", "<a>"
            ]
        );
    }
}
