//! Language plugins. Everything that is specific to a language (extensions,
//! grammar, how entities are found, tokenised and split for staging, what a
//! test is) lives in `languages/<name>.rs` behind the Cargo feature
//! `lang-<name>`; the rest of the crate talks to a language only through
//! `LanguagePlugin`.
//!
//! To add a language: write `languages/<name>.rs` with a unit struct
//! implementing `LanguagePlugin`, add the `lang-<name>` feature to
//! `Cargo.toml` (and to `default`, and the CLI's list; the grammar is a
//! workspace dependency), and add one line to `PLUGINS` below.

#![cfg_attr(not(feature = "any-language"), allow(dead_code))]

use std::collections::BTreeSet;
use std::ops::Range;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use tree_sitter::{Language as Grammar, Query, Tree};

use crate::extract::{Entity, compute_hashes};
use crate::git::open::{open_options, open_repository};
use crate::languages::attributes::Attributes;
use crate::languages::data_formats::Layout;
pub(crate) use crate::languages::ir::*;
use crate::syntax::{Syntax, SyntaxNode};
use crate::tokens::{self, LeafKind, Tokens};

pub(crate) mod attributes;
#[cfg(feature = "lang-csharp")]
mod csharp;
#[cfg(feature = "lang-css")]
mod css;
pub(crate) mod data_formats;
#[cfg(feature = "lang-ferric-content")]
mod ferric_content;
#[cfg(feature = "lang-go")]
mod go;
#[cfg(feature = "lang-html")]
mod html;
mod ir;
#[cfg(feature = "lang-json")]
mod json;
#[cfg(feature = "lang-lua")]
mod lua;
#[cfg(feature = "lang-markdown")]
mod markdown;
#[cfg(feature = "lang-python")]
mod python;
#[cfg(feature = "lang-rust")]
mod rust;
#[cfg(feature = "lang-shell")]
mod shell;
#[cfg(feature = "lang-swift")]
mod swift;
#[cfg(feature = "lang-toml")]
mod toml;
#[cfg(feature = "lang-typescript")]
mod typescript;
#[cfg(feature = "lang-yaml")]
mod yaml;

/// One slice of plugins per module (TypeScript, TSX and JavaScript share
/// one). Only descriptors live here: a plugin's grammar is built the first
/// time a file of its language is parsed.
static PLUGINS: &[&[&dyn LanguagePlugin]] = &[
    #[cfg(feature = "lang-typescript")]
    typescript::PLUGINS,
    #[cfg(feature = "lang-rust")]
    rust::PLUGINS,
    #[cfg(feature = "lang-go")]
    go::PLUGINS,
    #[cfg(feature = "lang-python")]
    python::PLUGINS,
    #[cfg(feature = "lang-json")]
    json::PLUGINS,
    #[cfg(feature = "lang-yaml")]
    yaml::PLUGINS,
    #[cfg(feature = "lang-markdown")]
    markdown::PLUGINS,
    #[cfg(feature = "lang-lua")]
    lua::PLUGINS,
    #[cfg(feature = "lang-ferric-content")]
    ferric_content::PLUGINS,
    #[cfg(feature = "lang-toml")]
    toml::PLUGINS,
    #[cfg(feature = "lang-css")]
    css::PLUGINS,
    #[cfg(feature = "lang-html")]
    html::PLUGINS,
    #[cfg(feature = "lang-swift")]
    swift::PLUGINS,
    #[cfg(feature = "lang-shell")]
    shell::PLUGINS,
    #[cfg(feature = "lang-csharp")]
    csharp::PLUGINS,
];

/// Compiles `source` against `grammar`, returning `None` if the query is
/// invalid.
#[cfg(feature = "any-language")]
pub(crate) fn compile_query(grammar: &Grammar, source: &str) -> Option<Query> {
    Query::new(grammar, source).ok()
}

/// A language semdiff can diff structurally. Every method but the identity
/// ones and `extract_entities` has a default that suits a braced language.
pub(crate) trait LanguagePlugin: Sync {
    /// Lower-case id: the `language` of a file in the JSON report, and the
    /// name `Languages::set_enabled` takes.
    fn name(&self) -> &'static str;

    /// How the file header spells the language.
    fn label(&self) -> &'static str;

    /// File extensions, without the dot.
    fn extensions(&self) -> &'static [&'static str];

    /// The programs that run a script of this language, as the `#!` line of
    /// a file without an extension names them, without a version (`python`
    /// for `python3`).
    fn interpreters(&self) -> &'static [&'static str] {
        &[]
    }

    fn grammar(&self) -> &'static Grammar;

    /// Tree-sitter highlight query for syntax highlighting entire new files.
    fn highlights_query(&self) -> Option<&'static Query> {
        None
    }

    /// Optional secondary grammar and highlight query injected into nodes of
    /// the returned kind (Markdown's `inline` nodes).
    fn inline_highlights(&self) -> Option<(&'static str, &'static Grammar, &'static Query)> {
        None
    }

    /// The language a file of this one's extensions is written in when its
    /// text says so (Flow in a JavaScript file); `None` keeps this one.
    fn dialect(&self, _source: &str) -> Option<Language> {
        None
    }

    // Entities

    /// Entities in document order. A code entity's hash is deferred to
    /// `syntax` (see `extract::compute_hashes`).
    fn extract_entities(&self, path: &str, syntax: &Syntax) -> Option<Vec<Entity>>;

    /// Line comments directly above an entity belong to it.
    fn comments(&self) -> Comments {
        Comments::default()
    }

    /// What the synthetic entity for text outside every entity is called.
    fn module_name(&self) -> &'static str {
        "module"
    }

    /// Config and prose: entities nest by the document's structure and are
    /// paired top-down, replaced lines are paired by likeness, and the layout
    /// in front of an entity is part of it.
    fn is_data(&self) -> bool {
        false
    }

    /// The key of a block that only holds its parent's nested entities
    /// (ferric content's `children`): breadcrumbs leave it out and mark the
    /// parent `{}` instead.
    fn container_key(&self) -> Option<&'static str> {
        None
    }

    /// Whether a later sibling overrides an earlier one, so that moving an
    /// entity among them shows where it went.
    fn siblings_override(&self) -> bool {
        false
    }

    /// The kinds of a record's fields, whose changes are drawn as rows of
    /// their parent's block, with no header of their own: the order of a
    /// record's fields rarely matters, so a block per field only splits the
    /// record up. Entities and staging are unchanged.
    fn field_kinds(&self) -> &'static [&'static str] {
        &[]
    }

    /// What joins the entries of a data format's container of grammar kind
    /// `collection` (JSON's `,`): staging composes it between whichever
    /// entries it puts together.
    fn entry_separator(&self, _collection: Option<u16>) -> Option<&'static str> {
        None
    }

    /// Whether an entity put around others, or taken away from around them,
    /// leaves them where they are (HTML's `<main>` around sections) instead of
    /// moving them into another parent.
    fn wraps_entities(&self) -> bool {
        false
    }

    /// The whitespace around an entity, for languages where layout is part
    /// of an entity (`is_data`).
    fn layout_of<'a>(&self, _syntax: &'a Syntax, _span: &Range<usize>) -> Option<Layout<'a>> {
        None
    }

    // Tokens

    /// Leaf tokens in document order, and the byte ranges of syntax errors
    /// (ERROR and MISSING nodes). Subtrees inside `deferrable` (sorted, apart)
    /// may be left out, as `Tokens::deferred`.
    fn leaves(&self, syntax: &Syntax, deferrable: &[Range<usize>]) -> Tokens {
        tokens::code_leaves(self, syntax, deferrable)
    }

    /// The text of `node` that is diffed by word and punctuation instead of as
    /// one token (docstrings, JSX text); an empty range drops the node.
    fn words(&self, _node: SyntaxNode) -> Option<Range<usize>> {
        None
    }

    /// Kinds of node holding the text of a string, which is diffed by word,
    /// so that an edit inside a string marks only what it changed.
    fn string_text_kinds(&self) -> &'static [&'static str] {
        &[]
    }

    /// Where the value of the string text `node` starts, when the spaces at
    /// the start and end of its lines are part of it (a shell heredoc's);
    /// `None` takes them as layout.
    fn verbatim_text_start(&self, _node: SyntaxNode) -> Option<usize> {
        None
    }

    /// The kind of node whose statements' first tokens carry the block depth,
    /// for languages where indentation is syntax: a dedented statement is a
    /// change, a uniformly reindented block is not.
    fn indented_block(&self) -> Option<&'static str> {
        None
    }

    /// Kinds of node whose text tree-sitter leaves (partly) in no child; the
    /// gaps become leaves of that kind.
    fn text_gap_kinds(&self) -> &'static [&'static str] {
        &[]
    }

    /// The field of a declaration of `kind` that holds its name.
    fn name_field(&self, _kind: &str) -> &'static str {
        "name"
    }

    /// Fields of a qualified name whose child names the entity too, as its
    /// last part (Lua's `M.format_price`).
    fn qualified_name_fields(&self) -> &'static [&'static str] {
        &[]
    }

    /// The part of an entity's `name` that its source spells (`cart` of HTML's
    /// `div#cart`).
    fn written_name<'n>(&self, name: &'n str) -> &'n str {
        name
    }

    /// The part of an entity's `name` that stays when its signature changes
    /// (`add` of Swift's `add(item:)`): a deleted and an added entity of one
    /// base name pair when no other is left to.
    fn base_name<'n>(&self, name: &'n str) -> &'n str {
        name
    }

    /// The kind a leaf is compared by, when it depends on where it sits
    /// (`item.quantity`'s `quantity` is not the variable `quantity`).
    fn leaf_kind(&self, node: SyntaxNode) -> LeafKind {
        LeafKind::Grammar(node.kind_id())
    }

    /// The ids of the children of `node` that may be reordered freely, when it
    /// is such a list of at least two.
    fn unordered_members(&self, _node: SyntaxNode) -> Vec<usize> {
        Vec::new()
    }

    /// Leaf kinds that name a variable, parameter or type. Property and field
    /// names after a `.` are a different kind, so `item.quantity` does not
    /// count as `quantity`.
    fn identifier_kinds(&self) -> &'static [&'static str] {
        &[]
    }

    // Staging

    /// Whether a node of `kind` lists members that keep their own change
    /// units when they have a body of their own, though the list is inside
    /// a statement (Go's `type ( … )`, an object literal). Several
    /// declarators of one statement are no such list.
    fn lists_members(&self, _kind: &str) -> bool {
        false
    }

    /// Whether the unnamed `token` starts the statement after it (the `#` of
    /// a C# directive). Any other, such as a `;`, ends the entity before it.
    fn starts_statement(&self, _token: SyntaxNode) -> bool {
        false
    }

    /// The kinds of the statements that open and close a block around others
    /// (an HTML element's tags), which stage as one. Changed neighbours in
    /// such a language are one unit: they are parts of a page, not statements.
    fn tag_kinds(&self) -> Option<[&'static str; 2]> {
        None
    }

    /// Whether a statement of `kind` has to end its block (Lua's `return`, a
    /// Rust tail expression): a statement staged after it breaks the block.
    fn ends_block(&self, _kind: &str) -> bool {
        false
    }

    /// The kinds of a braced block of statements inside a statement (an
    /// `if`'s body, a closure's). When only such a block of a statement
    /// changed, its statements are change units of their own.
    fn statement_block_kinds(&self) -> &'static [&'static str] {
        &[]
    }

    /// The statements of the whole file, which has no delimiters.
    fn file_body(&self, syntax: &Syntax) -> Body {
        Body {
            collection: None,
            head_end: 0,
            statements: statements(syntax.root()),
        }
    }

    /// The delimited body of the declaration at `span`; `None` when it has
    /// none to split.
    fn declaration_body(&self, syntax: &Syntax, span: &Range<usize>) -> Option<Body> {
        let node = syntax.descendant_for_byte_range(span.start, span.end)?;
        let body = body_within(self, node, span)?;
        self.declaration_parts(body)
    }

    /// The body of the declaration `node` itself, if it has one. It must be
    /// `node` or a descendant: `body_within` skips children outside the span.
    fn own_body<'t>(&self, node: SyntaxNode<'t>) -> Option<SyntaxNode<'t>> {
        node.child_by_field_name("body")
    }

    /// Whether `body` has delimiters whose statements can be split. An
    /// expression body (`=> x + 1`) has none, and looking further would find a
    /// nested function's body.
    fn is_delimited(&self, body: SyntaxNode) -> bool {
        is_braced(body)
    }

    /// The head and statements of the declaration owning `body`.
    fn declaration_parts(&self, body: SyntaxNode) -> Option<Body> {
        let opening = body.children().find(|child| child.kind() == "{")?;
        Some(Body {
            collection: None,
            head_end: opening.end_byte(),
            statements: self.body_statements(body),
        })
    }

    /// The statements of the braced `body`. Only the default
    /// `declaration_parts` asks.
    fn body_statements(&self, body: SyntaxNode) -> Vec<(Range<usize>, u16)> {
        statements(body)
    }

    /// Whether `source` does not parse. tree-sitter's own errors, plus what
    /// its grammar accepts but the language rejects.
    fn has_syntax_error(&self, tree: &Tree, _source: &str) -> bool {
        tree.root_node().has_error()
    }

    // Impact

    /// Whether other code can use an entity of this language, so that the
    /// impact graph reads its files and answers for its entities.
    fn has_consumers(&self) -> bool {
        !self.is_data()
    }

    /// Prose, not config: no name in it is a use of code.
    fn is_prose(&self) -> bool {
        false
    }

    /// Whether `candidate` is a test by this language's own conventions, beyond
    /// the ones `analysis` knows for every language.
    fn is_test(&self, _candidate: &TestCandidate) -> bool {
        false
    }

    /// Whether the graph finds every caller of an entity. When it does not
    /// (Lua calls from module-level code), the report is incomplete and the
    /// places that mention the name are possible callers.
    fn resolves_calls(&self) -> bool {
        true
    }

    // Graph

    /// The names the file uses, and what it imports, for the impact graph.
    /// What binds a name (a declaration, a parameter) is not a use of it.
    fn references(&self, _syntax: &Syntax) -> References {
        References::default()
    }

    /// Whether an entity of `kind` with the source `text` in an entity of
    /// `parent_kind` is only declared, without a body (an interface's
    /// member): a mention of its name there declares, it does not call.
    fn declares_only(&self, _parent_kind: &str, _kind: &str, _text: &str) -> bool {
        false
    }

    /// The scope of the module `module` names as imported from `from`, among
    /// `files`. `None` when it is not in the tree (a standard library).
    fn resolve_module<'a>(
        &self,
        _from: &str,
        _module: &str,
        _files: &FileIndex<'a>,
    ) -> Option<&'a str> {
        None
    }

    /// The scope of the module that the top-level `module` entity `name` of
    /// `file` declares, when that is a file of its own (Rust `mod cart;`), so
    /// that a path can step into it (`shop::cart`).
    fn submodule<'a>(&self, _file: &str, _name: &str, _files: &FileIndex<'a>) -> Option<&'a str> {
        None
    }

    /// The unit whose top-level symbols a file shares without importing
    /// them: the file itself, or all the files of a directory.
    fn scope_of<'p>(&self, path: &'p str) -> &'p str {
        path
    }

    /// The name other files give the module of this file when they import it
    /// without an alias, if the file declares one.
    fn declared_name(&self, _syntax: &Syntax) -> Option<String> {
        None
    }

    /// How this language's modules and imports behave.
    fn module_rules(&self) -> ModuleRules {
        ModuleRules::default()
    }

    /// Whether the file `name` says where code lives and what it is called
    /// (not code itself), to be read by `parse_manifest`.
    fn is_manifest_name(&self, _name: &str) -> bool {
        false
    }

    /// What the manifest file `name` with `text` declares, if it is valid.
    fn parse_manifest(&self, _name: &str, _text: &str) -> Option<Manifest> {
        None
    }

    /// What a use can call the entity `name` of `kind` besides its whole
    /// name.
    fn names_in_uses<'n>(&self, _kind: &str, name: &'n str) -> Vec<&'n str> {
        signature_key(name).into_iter().collect()
    }

    /// How many parameters the `name` of a function says it takes, in a
    /// language whose calls say how many arguments they pass.
    fn parameter_count(&self, _name: &str) -> Option<usize> {
        None
    }

    /// How code mentions the entity `name` of `kind`.
    fn mentioned<'n>(&self, _kind: &str, name: &'n str) -> Mentioned<'n> {
        Mentioned::Anywhere(self.base_name(name))
    }

    /// Whether `line` only brings names in or says where they belong, in a
    /// way of this language's own: a mention in it is no use.
    fn is_import_line(&self, _line: &str) -> bool {
        false
    }

    /// Kinds of entity that a call builds a value of (a class called like a
    /// function).
    fn constructor_kinds(&self) -> &'static [&'static str] {
        &[]
    }

    /// Names of the members that create or initialise a value of their
    /// owner (`__init__`): one is no override of a supertype's.
    fn constructor_members(&self) -> &'static [&'static str] {
        &[]
    }

    /// Whether `super` stands for the supertypes of the class it is written
    /// in, so a call through it names one method, rather than for what comes
    /// after that class in the method resolution order of the instance.
    fn lexical_super(&self) -> bool {
        false
    }

    /// Kinds of entity whose direct children are their members, reached
    /// through `self`/`this` or by naming the owner.
    fn owner_kinds(&self) -> &'static [&'static str] {
        &[]
    }

    /// Kinds of entity whose children are reached only through the entity,
    /// never by a bare name from a sibling. Others (a function) leave their
    /// nested functions visible to each other.
    fn member_only_kinds(&self) -> &'static [&'static str] {
        self.owner_kinds()
    }

    /// How a qualifier spells the owner `path` names (the names of the
    /// owners holding a member, outermost first, or its receiver).
    fn owner_key(&self, path: &[&str]) -> String {
        path.join(".")
    }
}

/// The statements of a container (the file, or a declaration with a body) and
/// where its header ends (after `{`, or after the `:` of a Python `def`); the
/// text before is its head. Whatever follows the last statement is the tail:
/// a closing `}`, or nothing for an indented body.
pub(crate) struct Body {
    /// The grammar kind of a data format's collection (a JSON object or
    /// array, a YAML mapping or sequence): entries of another kind do not
    /// fit its brackets or markers.
    pub collection: Option<u16>,
    pub head_end: usize,
    /// Byte range and tree-sitter kind id of each statement.
    pub statements: Vec<(Range<usize>, u16)>,
}

/// How comments attach to the entity below them.
#[derive(Clone, Copy)]
pub(crate) struct Comments {
    pub line: &'static str,
    /// A line comment that documents the enclosing item, not the one below.
    pub inner_doc: Option<&'static str>,
    /// Opening and closing delimiter of a comment that spans lines.
    pub block: Option<(&'static str, &'static str)>,
    /// Repeated any number of times between the brackets of a block
    /// delimiter, as in Lua's `--[==[ ]==]`.
    pub block_level: Option<char>,
}

impl Comments {
    /// Whether `text` starts with the opener of a block comment, at any
    /// level (Lua's `--[==[`).
    pub(crate) fn opens_block(self, text: &str) -> bool {
        let Some((opening, _)) = self.block else {
            return false;
        };
        match (self.block_level, opening.chars().last()) {
            (Some(level), Some(bracket)) => opening.strip_suffix(bracket).is_some_and(|prefix| {
                text.strip_prefix(prefix)
                    .is_some_and(|rest| rest.trim_start_matches(level).starts_with(bracket))
            }),
            _ => text.starts_with(opening),
        }
    }

    /// Whether `text` ends with the closer of a block comment, at any level.
    pub(crate) fn closes_block(self, text: &str) -> bool {
        let Some((_, closing)) = self.block else {
            return false;
        };
        match (self.block_level, closing.chars().next()) {
            (Some(level), Some(bracket)) => closing.strip_prefix(bracket).is_some_and(|suffix| {
                text.strip_suffix(suffix)
                    .is_some_and(|rest| rest.trim_end_matches(level).ends_with(bracket))
            }),
            _ => text.ends_with(closing),
        }
    }

    /// `#` line comments only.
    pub const HASH: Self = Self {
        line: "#",
        inner_doc: None,
        block: None,
        block_level: None,
    };
    /// `#` line comments of a script, whose `#!` line is the file's, naming
    /// its interpreter.
    pub const SCRIPT: Self = Self {
        inner_doc: Some("#!"),
        ..Self::HASH
    };
    /// `//` and `/* */`, with no inner doc comments.
    pub const SLASH: Self = Self {
        line: "//",
        inner_doc: None,
        block: Some(("/*", "*/")),
        block_level: None,
    };
}

impl Default for Comments {
    fn default() -> Self {
        Self {
            inner_doc: Some("//!"),
            ..Self::SLASH
        }
    }
}

/// An entity, to decide whether it is a test.
pub(crate) struct TestCandidate<'a> {
    pub file: &'a str,
    pub kind: &'a str,
    pub name: &'a str,
    /// The entity's source text.
    pub declaration: &'a str,
    /// The source text of the entity it is declared in, if any.
    pub parent: Option<&'a str>,
}

impl<'a> TestCandidate<'a> {
    pub(crate) fn of(
        file: &'a str,
        entity: &'a Entity,
        parent: Option<&'a Entity>,
        source: &'a str,
    ) -> Self {
        let text = |entity: &Entity| {
            source
                .get(entity.span.start_byte..entity.span.end_byte)
                .unwrap_or_default()
        };
        Self {
            file,
            kind: &entity.kind,
            name: &entity.name,
            declaration: text(entity),
            parent: parent.map(text),
        }
    }
}

pub(crate) type Language = &'static dyn LanguagePlugin;

impl std::fmt::Debug for dyn LanguagePlugin {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.name())
    }
}

/// The grammar ids of `identifier_kinds`, resolved once per language.
pub(crate) fn identifier_kind_ids(language: Language) -> &'static [u16] {
    static IDS: Mutex<Vec<(&str, &[u16])>> = Mutex::new(Vec::new());
    let mut known = IDS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, ids)) = known.iter().find(|(name, _)| *name == language.name()) {
        return ids;
    }
    let grammar = language.grammar();
    let ids: &'static [u16] = Box::leak(
        language
            .identifier_kinds()
            .iter()
            .map(|kind| grammar.id_for_node_kind(kind, true))
            .collect(),
    );
    known.push((language.name(), ids));
    ids
}

/// The names of the grammar kinds of `body`'s statements.
#[cfg(test)]
pub(crate) fn statement_kind_names<'g>(grammar: &'g Grammar, body: &Body) -> Vec<&'g str> {
    body.statements
        .iter()
        .map(|(_, kind)| {
            grammar
                .node_kind_for_id(*kind)
                .expect("statement kind known to its grammar")
        })
        .collect()
}

pub(crate) fn statements(container: SyntaxNode) -> Vec<(Range<usize>, u16)> {
    container
        .children()
        .filter(|node| node.is_named() || is_stray_semicolon(*node))
        .map(|node| (node.byte_range(), node.kind_id()))
        .collect()
}

/// The statements of `body`, with those of its child of kind `list` in its
/// place: a grammar that wraps a non-empty block's statements in a list
/// leaves the comments before the first and after the last in the block.
pub(crate) fn statements_through(body: SyntaxNode, list: &str) -> Vec<(Range<usize>, u16)> {
    let mut found = statements(body);
    if let Some(inner) = body.named_children().find(|child| child.kind() == list)
        && let Some(at) = found
            .iter()
            .position(|(range, _)| *range == inner.byte_range())
    {
        found.splice(at..=at, statements(inner));
    }
    found
}

/// A `;` that ends nothing (a class body's empty member): left out, it would
/// be layout in front of the next item, while the diff counts it as the
/// container's own change.
fn is_stray_semicolon(node: SyntaxNode) -> bool {
    node.kind() == ";"
        && node
            .prev_sibling()
            .is_none_or(|previous| !previous.is_named() || previous.end_byte() != node.start_byte())
}

/// Whether no line break separates the bytes `from` and `to` of `text`: the
/// arena has no rows to compare.
pub(crate) fn same_line(text: &str, from: usize, to: usize) -> bool {
    text.get(from..to)
        .is_some_and(|between| !between.contains('\n'))
}

pub(crate) fn is_braced(body: SyntaxNode) -> bool {
    let text = body.text();
    text.starts_with('{') && text.ends_with('}')
}

/// The first delimited body within `span`, in document order, of `root` and
/// the nodes below it, but for those inside a node with a body of its own. A
/// loop with a stack of its own, not recursion: a chain of operators nests
/// deeper than a worker thread's stack has room for.
fn body_within<'t, L: LanguagePlugin + ?Sized>(
    language: &L,
    root: SyntaxNode<'t>,
    span: &Range<usize>,
) -> Option<SyntaxNode<'t>> {
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        // A node that starts above the span encloses the entity (comments
        // above a first Python method sit in the class, outside its block),
        // so its body is not the entity's.
        let body = if node.start_byte() < span.start {
            None
        } else {
            language.own_body(node)
        };
        if let Some(body) = body {
            let range = body.byte_range();
            if language.is_delimited(body) && span.start <= range.start && range.end <= span.end {
                return Some(body);
            }
            continue;
        }
        // A body inside the span can only sit in a child overlapping it; the
        // node enclosing a doc-comment-widened span may be the whole file.
        let before = pending.len();
        pending.extend(
            node.named_children()
                .filter(|child| child.start_byte() < span.end && span.start < child.end_byte()),
        );
        pending[before..].reverse();
    }
    None
}

/// The plugins to choose from, by default the compiled-in ones.
#[derive(Clone, Copy)]
struct Plugins(&'static [&'static [&'static dyn LanguagePlugin]]);

impl Default for Plugins {
    fn default() -> Self {
        Self(PLUGINS)
    }
}

impl Plugins {
    fn iter(self) -> impl Iterator<Item = Language> {
        self.0.iter().flat_map(|group| group.iter().copied())
    }

    fn by_name(self, name: &str) -> Option<Language> {
        self.iter().find(|plugin| plugin.name() == name)
    }

    /// A language by `LanguagePlugin::label`, case ignored.
    fn by_label(self, label: &str) -> Option<Language> {
        self.iter()
            .find(|plugin| plugin.label().eq_ignore_ascii_case(label))
    }

    /// The language whose interpreter the `#!` line that starts `text` runs:
    /// `bash` of `#!/bin/bash -e` or of `#!/usr/bin/env -S bash`, `python` of
    /// `python3.12`.
    fn by_hashbang(self, text: &[u8]) -> Option<Language> {
        let line = text
            .strip_prefix(b"#!")?
            .split(|&byte| byte == b'\n')
            .next()?;
        let mut words = std::str::from_utf8(line).ok()?.split_whitespace();
        let mut program = words.next()?.rsplit('/').next()?;
        if program == "env" {
            // `env` takes its options and variables before the program.
            program = words.find(|word| !word.starts_with('-') && !word.contains('='))?;
        }
        let program = program
            .trim_end_matches(|character: char| character.is_ascii_digit() || character == '.');
        self.iter()
            .find(|plugin| plugin.interpreters().contains(&program))
    }
}

/// The languages of a run, and how it picks each file's: by the
/// `.gitattributes` of the repository its paths are relative to, else by
/// extension. The default has every compiled-in language on and knows no
/// repository. A disabled language is treated like any unsupported file: no
/// entities, a line diff.
#[derive(Clone, Default)]
pub struct Languages {
    plugins: Plugins,
    disabled: BTreeSet<&'static str>,
    attributes: Option<Arc<Attributes>>,
}

impl std::fmt::Debug for Languages {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Languages").finish_non_exhaustive()
    }
}

impl Languages {
    /// The name of every language (`typescript`, `rust`, ...), enabled or not.
    pub fn names(&self) -> Vec<&'static str> {
        self.plugins.iter().map(LanguagePlugin::name).collect()
    }

    pub fn set_enabled(&mut self, name: &str, enabled: bool) -> Result<(), UnknownLanguage> {
        let name = self
            .plugins
            .by_name(name)
            .ok_or_else(|| UnknownLanguage(name.to_owned()))?
            .name();
        if enabled {
            self.disabled.remove(name);
        } else {
            self.disabled.insert(name);
        }
        Ok(())
    }

    pub(crate) fn is_enabled(&self, language: Language) -> bool {
        !self.disabled.contains(language.name())
    }

    /// The names of the disabled languages, sorted.
    pub(crate) fn disabled(&self) -> impl Iterator<Item = &'static str> {
        self.disabled.iter().copied()
    }

    /// These, by the attributes of the repository containing `directory`;
    /// outside one, extensions alone choose.
    #[must_use]
    pub fn in_directory(&self, directory: &Path) -> Self {
        match open_repository(directory) {
            Ok((repository, root)) => self.in_repository(&repository, &root),
            // Not being in a repository is no error here: what needs one reports it.
            Err(_) => self.outside_repositories(),
        }
    }

    /// These, by the attributes of the working tree whose top is `root`; for
    /// any other directory, extensions alone choose.
    pub(crate) fn in_root(&self, root: &Path) -> Self {
        gix::open_opts(root, open_options())
            .ok()
            .filter(|repository| repository.workdir().is_some())
            .map_or_else(
                || self.outside_repositories(),
                |repository| self.in_repository(&repository, root),
            )
    }

    /// These, by the attributes of `repository`, whose working tree is `root`.
    pub(crate) fn in_repository(&self, repository: &gix::Repository, root: &Path) -> Self {
        // What has been looked up in the same repository stays known.
        if self
            .attributes
            .as_ref()
            .is_some_and(|attributes| attributes.root == root)
        {
            return self.clone();
        }
        Self {
            attributes: Some(Arc::new(Attributes::new(
                self.plugins,
                repository,
                root.to_path_buf(),
            ))),
            ..self.clone()
        }
    }

    fn outside_repositories(&self) -> Self {
        Self {
            attributes: None,
            ..self.clone()
        }
    }

    /// The language of a file, enabled or not.
    pub(crate) fn lookup(&self, path: &str) -> Option<Language> {
        self.attributes
            .as_ref()
            .and_then(|attributes| attributes.language_of(path))
            .or_else(|| {
                let extension = path.rsplit_once('.')?.1;
                self.plugins
                    .iter()
                    .find(|plugin| plugin.extensions().contains(&extension))
            })
    }

    /// The enabled language of a file.
    pub(crate) fn for_path(&self, path: &str) -> Option<Language> {
        self.lookup(path)
            .filter(|language| self.is_enabled(*language))
    }

    /// Whether only the `#!` line of the file at `path` can name its
    /// language: neither its attributes nor an extension do.
    pub(crate) fn needs_hashbang(&self, path: &str) -> bool {
        has_no_extension(path) && self.lookup(path).is_none()
    }

    /// The language of a file, enabled or not, by `lookup`, else by the
    /// `#!` line that starts `text` (`needs_hashbang`).
    pub(crate) fn lookup_text(&self, path: &str, text: &[u8]) -> Option<Language> {
        self.lookup(path)
            .or_else(|| has_no_extension(path).then(|| self.plugins.by_hashbang(text))?)
    }

    /// The enabled language of a file, by `lookup_text`.
    pub(crate) fn for_text(&self, path: &str, text: &[u8]) -> Option<Language> {
        self.lookup_text(path, text)
            .filter(|language| self.is_enabled(*language))
    }

    /// The enabled language of a file, or the enabled dialect its `source`
    /// declares.
    pub(crate) fn for_file(&self, path: &str, source: &str) -> Option<Language> {
        let language = self.for_text(path, source.as_bytes())?;
        Some(
            language
                .dialect(source)
                .filter(|dialect| self.is_enabled(*dialect))
                .unwrap_or(language),
        )
    }

    /// Whether a language reads the file as a manifest.
    pub(crate) fn is_manifest(&self, path: &str) -> bool {
        self.manifest_plugins(file_name(path)).next().is_some()
    }

    /// What the manifest at `path` declares, `None` when it is not one.
    fn parse_manifest(&self, path: &str, text: &str) -> Option<Manifest> {
        let name = file_name(path);
        self.manifest_plugins(name)
            .find_map(|plugin| plugin.parse_manifest(name, text))
    }

    /// The languages that read a file called `name` as a manifest, enabled or
    /// not.
    fn manifest_plugins(&self, name: &str) -> impl Iterator<Item = Language> {
        self.plugins
            .iter()
            .filter(move |plugin| plugin.is_manifest_name(name))
    }

    /// The entities of a file in document order; `None` when no enabled
    /// language takes the file or it does not parse.
    pub(crate) fn extract_entities(&self, path: &str, source: &str) -> Option<Vec<Entity>> {
        let language = self.for_file(path, source)?;
        let syntax = Syntax::new(
            tokens::parse_tree_in_full(language, source)?,
            source,
            language.grammar(),
        );
        let mut entities = language.extract_entities(path, &syntax)?;
        compute_hashes(&mut entities, &syntax);
        Some(entities)
    }
}

/// Whether the name of the file at `path` has no extension (`deploy`,
/// `.envrc`): a script's often has none.
fn has_no_extension(path: &str) -> bool {
    !file_name(path).trim_start_matches('.').contains('.')
}

/// A compiled-in language by its name.
#[cfg(test)]
pub(crate) fn by_name(name: &str) -> Option<Language> {
    Plugins::default().by_name(name)
}

/// A language name that no plugin has.
#[derive(Debug, PartialEq, Eq)]
pub struct UnknownLanguage(pub String);

impl std::fmt::Display for UnknownLanguage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "unknown language `{}`", self.0)
    }
}

impl std::error::Error for UnknownLanguage {}

#[cfg(test)]
mod tests {
    use super::{LanguagePlugin, Languages};

    /// `Repository::open` and `Graph::build` take paths relative to their
    /// root, so a root below the working tree's top has no attributes.
    #[cfg(feature = "lang-json")]
    #[test]
    fn a_root_below_the_working_tree_has_no_attributes() -> anyhow::Result<()> {
        let directory = tempfile::TempDir::new()?;
        git2::Repository::init(directory.path())?;
        std::fs::write(
            directory.path().join(".gitattributes"),
            "/a.conf semdiff=json\n",
        )?;
        let below = directory.path().join("below");
        std::fs::create_dir(&below)?;
        let name = |languages: Languages| languages.lookup("a.conf").map(LanguagePlugin::name);
        let languages = Languages::default();
        assert_eq!(name(languages.in_root(&below)), None);
        assert_eq!(name(languages.in_root(directory.path())), Some("json"));
        Ok(())
    }

    #[cfg(all(
        feature = "lang-shell",
        feature = "lang-python",
        feature = "lang-typescript",
        feature = "lang-lua"
    ))]
    #[test]
    fn a_file_without_an_extension_takes_the_language_its_hashbang_runs() {
        let name = |path: &str, text: &str| {
            Languages::default()
                .lookup_text(path, text.as_bytes())
                .map(LanguagePlugin::name)
        };
        assert_eq!(
            name("bin/deploy", "#!/bin/bash -e\nset -u\n"),
            Some("shell")
        );
        assert_eq!(name("deploy", "#!/usr/bin/env sh\n"), Some("shell"));
        assert_eq!(name(".envrc", "#!/usr/bin/env bash\n"), Some("shell"));
        assert_eq!(
            name("serve", "#!/usr/bin/env -S node --flag\n"),
            Some("javascript")
        );
        assert_eq!(name("manage", "#!/usr/bin/python3.12\n"), Some("python"));
        assert_eq!(
            name("build", "#!/usr/bin/env LUA_PATH=x luajit\n"),
            Some("lua")
        );
        assert_eq!(name("setup", "#!/bin/zsh\n"), None);
        assert_eq!(name("notes", "# bash\n"), None);
        assert_eq!(name("bin/deploy.cgi", "#!/bin/bash\n"), None);
        assert_eq!(name("run.py", "#!/bin/bash\n"), Some("python"));
    }

    #[test]
    fn names_and_extensions_are_unique_and_resolve_to_their_plugin() {
        let languages = Languages::default();
        let names = languages.names();
        for name in &names {
            assert_eq!(names.iter().filter(|other| *other == name).count(), 1);
            let plugin = languages.plugins.by_name(name).expect("by name");
            for extension in plugin.extensions() {
                let found = languages
                    .for_path(&format!("a.{extension}"))
                    .expect("by path");
                assert_eq!(found.name(), *name, "{extension}");
            }
        }
    }
}
