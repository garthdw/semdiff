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

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};
use std::thread;
use std::{fs, io};

use gix::attrs::StateRef;
use gix::worktree::stack::state::attributes::Source;
use serde::{Deserialize, Serialize};
use tree_sitter::{Language as Grammar, Query, Tree};

use crate::FastMap;
use crate::data_formats::Layout;
use xxhash_rust::xxh3::xxh3_64;

use crate::extract::{Entity, compute_hashes};
use crate::git::open_options;
use crate::source_tree::SourceTree;
use crate::syntax::{Syntax, SyntaxNode};
use crate::tokens::{self, LeafKind, Tokens};

#[cfg(feature = "lang-csharp")]
mod csharp;
#[cfg(feature = "lang-css")]
mod css;
#[cfg(feature = "lang-ferric-content")]
mod ferric_content;
#[cfg(feature = "lang-go")]
mod go;
#[cfg(feature = "lang-html")]
mod html;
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

const MAX_WORKERS: usize = 8;

/// How many threads to share work between.
pub(crate) fn worker_limit() -> usize {
    thread::available_parallelism()
        .map_or(1, usize::from)
        .min(MAX_WORKERS)
}

/// `work` over `items` on a few threads, results in the order of `items`.
pub(crate) fn map_in_parallel<'a, T: Sync, R: Send>(
    items: &'a [T],
    work: impl Fn(&'a T) -> R + Sync,
) -> Vec<R> {
    let workers = worker_limit().min(items.len());
    let next = AtomicUsize::new(0);
    let mut results: Vec<(usize, R)> = thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(item) = items.get(index) else { break };
                        done.push((index, work(item)));
                    }
                    done
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect()
    });
    results.sort_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, result)| result).collect()
}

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

/// A language semdiff can diff structurally. Every method but the identity
/// ones and `extract_entities` has a default that suits a braced language.
pub(crate) trait LanguagePlugin: Sync {
    /// Lower-case id: the `language` of a file in the JSON report, and the
    /// name `Registry::disable` takes.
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

/// A use of a name at a byte offset of the file; the graph attributes it to
/// the innermost entity holding that offset.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Reference<N = String> {
    pub offset: usize,
    pub name: N,
    pub qualifier: Qualifier<N>,
    pub used_as: UsedAs,
}

/// What the syntax around a name says it is, in a language where that tells
/// entities of one name apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum UsedAs {
    Any,
    /// A function that takes this many arguments.
    Call(usize),
    /// A type, in a language of namespaces.
    Type,
}

impl<N> Reference<N> {
    pub(crate) fn map<M>(self, mut change: impl FnMut(N) -> M) -> Reference<M> {
        Reference {
            offset: self.offset,
            name: change(self.name),
            qualifier: self.qualifier.map(change),
            used_as: self.used_as,
        }
    }
}

/// How code mentions an entity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mentioned<'n> {
    /// By the word, wherever it stands.
    Anywhere(&'n str),
    /// By the word before arguments. Elsewhere it names another entity: the
    /// name of a C# constructor is that of its type.
    Called(&'n str),
    /// By no word of its own (an operator).
    Unnamed,
}

/// A name of the `Names` of the file it was found in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Name(u32);

/// The names the references of a file use. The same names recur across a
/// file's references (`new`, `len`, its types), so each is kept once.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Names(Vec<String>);

impl Names {
    pub(crate) fn get(&self, name: Name) -> &str {
        self.0.get(name.0 as usize).map_or("", String::as_str)
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Qualifier<N = String> {
    /// A bare name.
    None,
    /// Like a chain from a named start, for a path whose names are never a
    /// local's: local names are not looked up for it, and it can name a
    /// module of the tree.
    Path(N),
    /// `name` of what the chain leads to.
    Chain(Chain<N>),
}

/// Where a chain of members starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Start<N = String> {
    /// `self` or `this`: the entity's owner.
    Own,
    /// `super`: what the entity's owner inherits, without its own members;
    /// with a type (`super(T, self)`), only what comes after that type in the
    /// owner's method resolution order.
    Super(Option<N>),
    /// A name, a local or an entity, spelled as `owner_key` spells an owner,
    /// or as the path of an imported module.
    Named(N),
    /// A value of the type the path names.
    Type(N),
    /// What the function the path names returns.
    Returned(N),
    /// The module a call loads by its spelling (`require("m")`), as an
    /// import of it binds.
    Module(N),
}

/// A step from a value to one of its members.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) enum Step<N = String> {
    Field(N),
    /// The result of the method.
    Call(N),
    /// An element of an array or a slice.
    Element,
    /// What awaiting a promise or a future leaves.
    Awaited,
}

/// A value reached from a start through fields and method results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Chain<N = String> {
    pub start: Start<N>,
    pub steps: Vec<Step<N>>,
}

impl<N> Start<N> {
    pub(crate) fn map<M>(self, change: impl FnOnce(N) -> M) -> Start<M> {
        match self {
            Self::Own => Start::Own,
            Self::Super(after) => Start::Super(after.map(change)),
            Self::Named(name) => Start::Named(change(name)),
            Self::Type(name) => Start::Type(change(name)),
            Self::Returned(name) => Start::Returned(change(name)),
            Self::Module(spelled) => Start::Module(change(spelled)),
        }
    }
}

impl<N> Step<N> {
    pub(crate) fn map<M>(self, change: impl FnOnce(N) -> M) -> Step<M> {
        match self {
            Self::Field(name) => Step::Field(change(name)),
            Self::Call(name) => Step::Call(change(name)),
            Self::Element => Step::Element,
            Self::Awaited => Step::Awaited,
        }
    }
}

impl<N> Chain<N> {
    pub(crate) fn from(start: Start<N>) -> Self {
        Self {
            start,
            steps: Vec::new(),
        }
    }

    pub(crate) fn then(mut self, step: Step<N>) -> Self {
        self.steps.push(step);
        self
    }

    pub(crate) fn map<M>(self, mut change: impl FnMut(N) -> M) -> Chain<M> {
        Chain {
            start: self.start.map(&mut change),
            steps: self
                .steps
                .into_iter()
                .map(|step| step.map(&mut change))
                .collect(),
        }
    }
}

impl Chain {
    pub(crate) fn typed(path: impl Into<String>) -> Self {
        Self::from(Start::Type(path.into()))
    }
}

impl<N> Qualifier<N> {
    pub(crate) fn map<M>(self, mut change: impl FnMut(N) -> M) -> Qualifier<M> {
        match self {
            Self::None => Qualifier::None,
            Self::Path(path) => Qualifier::Path(change(path)),
            Self::Chain(chain) => Qualifier::Chain(chain.map(change)),
        }
    }
}

impl Qualifier {
    pub(crate) fn own() -> Self {
        Self::Chain(Chain::from(Start::Own))
    }

    pub(crate) fn named(path: impl Into<String>) -> Self {
        Self::Chain(Chain::from(Start::Named(path.into())))
    }
}

/// A name the file brings in from another module.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Import {
    /// `None` when the module is bound by the name it declares.
    pub local: Option<String>,
    pub module: String,
    /// The name taken from `module` (`from module import member`), which is
    /// also the module `module.member` when it is one; `None` when the local
    /// name is the module itself.
    pub member: Option<String>,
    /// The byte range of the function (or Rust inline module) the import is
    /// made in, when it binds the name there only.
    pub within: Option<Range<usize>>,
}

/// A name a module offers that it does not declare under that name.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Export {
    /// `name` is `member` of `module` (of this module when `None`), or
    /// `module` itself when there is no member.
    Alias {
        name: String,
        module: Option<String>,
        member: Option<String>,
        /// Where an entity of the file stands for the alias (a re-export
        /// specifier): it uses what the alias names, and is no declaration.
        offset: Option<usize>,
    },
    /// `name` is the file's own entity `member`, never an import of that
    /// name (`exports.a = exports.b = function () {}`: `a` is the function
    /// `b`, whatever `b` the file imports).
    Own { name: String, member: String },
    /// Every name `module` offers.
    All { module: String },
    /// This module's members are those of `local`, a declaration or import
    /// of the file (CommonJS `module.exports = local`), or of what it offers
    /// as `default` (`module.exports = require("m").a`).
    Members { local: String },
}

/// What the `return`s of a function hand back, by offset.
pub(crate) type Returned<N> = Vec<(usize, Chain<N>)>;

#[derive(Debug, Default, Serialize, Deserialize)]
#[expect(clippy::struct_field_names)]
pub(crate) struct References<N = String> {
    pub references: Vec<Reference<N>>,
    pub imports: Vec<Import>,
    /// The modules whose names the file takes all of (`use a::*`), each
    /// with the byte range it holds in, when not the whole file.
    pub globs: Vec<(String, Option<Range<usize>>)>,
    /// The modules whose file the source names (Rust's `#[path = "..."]`),
    /// each with that file's path from the directory of this one.
    pub module_files: Vec<(String, String)>,
    /// The names this module offers that it does not declare under that name.
    pub exports: Vec<Export>,
    /// The type, as a path, whose members the owner holding the offset
    /// declares, where the owner's name does not spell it (a Rust impl).
    pub owner_types: Vec<(usize, String)>,
    /// The type, as a path, a function returns, by an offset in the function.
    pub returns: Vec<(usize, String)>,
    /// Functions whose call is a promise or a future of what they return, by
    /// an offset in the function.
    pub promised: Vec<usize>,
    /// What each `return` of a function that declares no return type hands
    /// back, by offset, for the offset of its name; known only when every
    /// `return` is.
    pub returned: Vec<(usize, Returned<N>)>,
    /// The type, as a path, a variable holds, by an offset in its declaration.
    pub value_types: Vec<(usize, String)>,
    /// The fields of the types declared in the file.
    pub fields: Vec<Field>,
    /// The types the types declared in the file are subtypes of.
    pub implements: Vec<Implements>,
    /// The members of interfaces declared without an entity.
    pub specs: Vec<Spec>,
    /// The interfaces declared in the file, by an offset in each.
    pub interfaces: Vec<usize>,
    /// The type, as a path, each other type declared in the file is defined
    /// as (Go's `type Count int`), by an offset in the type.
    pub underlying: Vec<(usize, String)>,
    /// The type elements of interfaces (Go's `Circle`, `~int | Square`).
    pub type_elements: Vec<TypeElement>,
}

/// A type element of an interface, by an offset in the interface: a type
/// satisfies it when one of `terms` names it or names an interface it
/// satisfies, or when its underlying type is one of `approximations` or a
/// slice at least as deep as one of `parameter_slices`.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TypeElement {
    pub offset: usize,
    /// The types, as paths, the element unites.
    pub terms: Vec<String>,
    /// The `T` of each `~T` the element unites.
    pub approximations: Vec<String>,
    /// How many `[]` each `~[]E` the element unites has before `E`, a type
    /// parameter of the interface, which may itself be a slice.
    pub parameter_slices: Vec<usize>,
}

/// The entity holding the offset is a subtype of the type `supertype` spells
/// (a path): its members stand in for the supertype's.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Implements {
    pub offset: usize,
    pub supertype: String,
    /// The subtype has the supertype's members it does not declare: a base
    /// class, an extended interface, a trait's default methods; not an
    /// interface a class implements, which must declare them itself.
    pub inherits: bool,
}

/// A member an interface declares, which is no entity.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Spec {
    /// An offset in the interface.
    pub offset: usize,
    pub span: Range<usize>,
    pub name: String,
    /// The type, as a path, it returns.
    pub returns: Option<String>,
}

/// A field of a struct or class, by an offset in its type.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Field {
    pub offset: usize,
    /// `None` for an embedded type, whose members the type takes on.
    pub name: Option<String>,
    pub declared: String,
}

impl References {
    pub(crate) fn push(&mut self, offset: usize, name: &str, qualifier: Qualifier) {
        self.push_as(offset, name, qualifier, UsedAs::Any);
    }

    pub(crate) fn push_as(
        &mut self,
        offset: usize,
        name: &str,
        qualifier: Qualifier,
        used_as: UsedAs,
    ) {
        self.references.push(Reference {
            offset,
            name: name.to_owned(),
            qualifier,
            used_as,
        });
    }

    /// The same, with the names of the references and of the returned
    /// chains kept once each in the `Names` that comes with it.
    pub(crate) fn intern(self) -> (Names, References<Name>) {
        let mut index: FastMap<String, Name> = FastMap::default();
        let interned = self.map(|text| {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "a file has fewer names than bytes, and far fewer than 2^32"
            )]
            let next = Name(index.len() as u32);
            *index.entry(text).or_insert(next)
        });
        let mut names: Vec<_> = index.into_iter().collect();
        names.sort_unstable_by_key(|(_, name)| name.0);
        let names = names.into_iter().map(|(text, _)| text).collect();
        (Names(names), interned)
    }
}

impl<N> References<N> {
    pub(crate) fn map<M>(self, mut change: impl FnMut(N) -> M) -> References<M> {
        let Self {
            references,
            imports,
            globs,
            module_files,
            exports,
            owner_types,
            returns,
            promised,
            returned,
            value_types,
            fields,
            implements,
            specs,
            interfaces,
            underlying,
            type_elements,
        } = self;
        let references = references
            .into_iter()
            .map(|reference| reference.map(&mut change))
            .collect();
        let returned = returned
            .into_iter()
            .map(|(offset, values)| {
                let values = values
                    .into_iter()
                    .map(|(value_offset, chain)| (value_offset, chain.map(&mut change)))
                    .collect();
                (offset, values)
            })
            .collect();
        References {
            references,
            imports,
            globs,
            module_files,
            exports,
            owner_types,
            returns,
            promised,
            returned,
            value_types,
            fields,
            implements,
            specs,
            interfaces,
            underlying,
            type_elements,
        }
    }
}

/// The key a name that holds a signature (Swift's `add(item:count:)`) is also
/// kept under: its base name and the `(`, `add(`, which no entity is named. A
/// call that leaves out a defaulted argument or passes a trailing closure
/// spells no entity's name, so it names those of its base name.
pub(crate) fn signature_key(name: &str) -> Option<&str> {
    let at = name.find('(')?;
    name.get(..=at).filter(|key| key.len() < name.len())
}

/// How a language's modules and imports behave.
#[derive(Clone, Copy)]
pub(crate) struct ModuleRules {
    /// `import a.b` can name a module below the module `a`, when `b` is not
    /// one of its names.
    pub imports_submodules: bool,
    /// `use a::b` is the submodule `a.b` before it is a symbol `b` of `a`, and
    /// brings in both when a module and a symbol share a name.
    pub submodules_first: bool,
    /// `export *` offers the default export too.
    pub star_exports_default: bool,
    /// An imported module offers the functions stored in a table (entities
    /// with a receiver) rather than its top-level functions.
    pub exports_by_receiver: bool,
    /// A type has the members of an interface when it has a method of each of
    /// its names, without saying so.
    pub structural_interfaces: bool,
    /// The kind of the owners that only group names (a C# namespace), in a
    /// language that finds a name in the owners around its use, then in those
    /// the file opens, whichever files declare them. A glob or an import then
    /// spells an owner, a glob or alias that is exported holds in every file,
    /// and what several files declare under one path is one owner.
    pub namespace_kind: Option<&'static str>,
}

impl Default for ModuleRules {
    fn default() -> Self {
        Self {
            imports_submodules: true,
            submodules_first: false,
            star_exports_default: true,
            exports_by_receiver: false,
            structural_interfaces: false,
            namespace_kind: None,
        }
    }
}

/// What a manifest declares of a package.
#[derive(Default)]
pub(crate) struct Manifest {
    /// What other code imports the package as.
    pub name: String,
    /// The path of the package's root file below the manifest's directory.
    pub root: Option<String>,
    /// Set for a `tsconfig.json`: the `PathMap`s it gives, each for the files
    /// below its directory, computed on first use.
    pub aliases: Option<OnceLock<Vec<(String, PathMap)>>>,
    /// Set for a `package.json`.
    pub package: Option<Package>,
    /// Set for a `Cargo.toml`: by the name code uses, the package each
    /// dependency renamed with `package = "..."` stands for, those of
    /// `[workspace.dependencies]` included.
    pub renamed: HashMap<String, String>,
    /// The owners it opens for the files below its directory, in a language
    /// of namespaces.
    pub opened: Vec<OpenedOwner>,
}

/// The entry points of a `package.json`, as paths below its directory.
#[derive(Default)]
pub(crate) struct Package {
    /// `exports` by its keys as written (`.`, `./sub`, `./*`), with every
    /// condition's targets.
    pub exports: PathMap,
    /// `types`, `typings` and `main`, in that order.
    pub entries: Vec<String>,
}

/// An owner the files of a project name without its path, in a language of
/// namespaces.
pub(crate) struct OpenedOwner {
    pub path: String,
    /// The name it gets instead, if any.
    pub alias: Option<String>,
}

/// What a `tsconfig.json` maps to tree paths (`*` kept in the targets).
#[derive(Default)]
pub(crate) struct PathMap {
    pub base_url: Option<String>,
    pub exact: HashMap<String, Vec<String>>,
    /// `(prefix, suffix, targets)`, longest prefix first, then longest key.
    pub wildcards: Vec<(String, String, Vec<String>)>,
}

/// The files of the tree, for resolving a module path.
pub(crate) struct FileIndex<'a> {
    /// The scope of each file.
    files: HashMap<&'a str, &'a str>,
    scopes: HashSet<&'a str>,
    /// By directory and file name.
    manifests: HashMap<&'a str, HashMap<&'a str, Manifest>>,
    /// By manifest file name, the directory of each manifest by the package
    /// name it declares, `None` when several declare it.
    packages: HashMap<&'a str, HashMap<String, Option<&'a str>>>,
    sources: &'a BTreeMap<String, String>,
    /// The tree the sources come from, if any.
    tree: Option<&'a SourceTree>,
    /// What `text` read from the tree, by path.
    tree_reads: Mutex<BTreeMap<String, Option<Vec<u8>>>>,
    /// Each file by every tail of its path that starts after a `/`.
    tails: HashMap<&'a str, Vec<&'a str>>,
    /// By file and module name, the file it names for the module.
    named_modules: HashMap<(&'a str, &'a str), &'a str>,
    /// The file that names each of those files, `None` when several do.
    naming_modules: HashMap<&'a str, Option<&'a str>>,
}

impl<'a> FileIndex<'a> {
    /// `files` are paths with their scopes, `sources` the tree's texts by
    /// path, the manifests among them included.
    pub(crate) fn new(
        files: impl Iterator<Item = (&'a str, &'a str)>,
        sources: &'a BTreeMap<String, String>,
        tree: Option<&'a SourceTree>,
    ) -> Self {
        let mut index = Self {
            files: HashMap::new(),
            scopes: HashSet::new(),
            manifests: HashMap::new(),
            packages: HashMap::new(),
            sources,
            tree,
            tree_reads: Mutex::default(),
            tails: HashMap::new(),
            named_modules: HashMap::new(),
            naming_modules: HashMap::new(),
        };
        let manifests = sources
            .iter()
            .filter(|(path, _)| is_manifest(path))
            .filter_map(|(path, text)| Some((path.as_str(), parse_manifest(path, text)?)));
        for (path, manifest) in manifests {
            let directory = directory_of(path);
            if !manifest.name.is_empty() {
                index
                    .packages
                    .entry(file_name(path))
                    .or_default()
                    .entry(manifest.name.clone())
                    .and_modify(|only| *only = None)
                    .or_insert(Some(directory));
            }
            index
                .manifests
                .entry(directory)
                .or_default()
                .insert(file_name(path), manifest);
        }
        for (path, scope) in files {
            index.files.insert(path, scope);
            index.scopes.insert(scope);
            for (slash, _) in path.match_indices('/') {
                if let Some(tail) = path.get(slash + 1..) {
                    index.tails.entry(tail).or_default().push(path);
                }
            }
        }
        index
    }

    /// Adds the `References::module_files` of the file at `path`, once the
    /// index has every file.
    pub(crate) fn name_modules(&mut self, path: &'a str, module_files: &'a [(String, String)]) {
        for (name, spelled) in module_files {
            let Some(target) =
                relative(directory_of(path), spelled).and_then(|target| self.get(&target))
            else {
                continue;
            };
            self.named_modules.entry((path, name)).or_insert(target);
            self.naming_modules
                .entry(target)
                .and_modify(|only| *only = only.filter(|naming| *naming == path))
                .or_insert(Some(path));
        }
    }

    /// The file that the one at `path` names for its module `name`.
    pub(crate) fn named_module(&self, path: &str, name: &str) -> Option<&'a str> {
        self.named_modules.get(&(path, name)).copied()
    }

    /// Whether a file names the one at `path` for a module.
    pub(crate) fn is_named_module(&self, path: &str) -> bool {
        self.naming_modules.contains_key(path)
    }

    /// The one file that names the one at `path` for a module; `None` when
    /// none or several do.
    pub(crate) fn naming_module(&self, path: &str) -> Option<&'a str> {
        *self.naming_modules.get(path)?
    }

    /// The scope of the file at `path`.
    pub(crate) fn get(&self, path: &str) -> Option<&'a str> {
        self.files.get(path).copied()
    }

    /// `scope` if some file has it.
    pub(crate) fn scope(&self, scope: &str) -> Option<&'a str> {
        self.scopes.get(scope).copied()
    }

    /// The nearest manifest called `name` in the directory of `from` or above
    /// it, with its directory.
    pub(crate) fn manifest<'f>(
        &'f self,
        from: &'f str,
        name: &'f str,
    ) -> Option<(&'f str, &'f Manifest)> {
        ancestors(directory_of(from))
            .find_map(|directory| Some((directory, self.manifests.get(directory)?.get(name)?)))
    }

    /// Every manifest in the directory of `from` and above it, nearest first.
    pub(crate) fn manifests_above(&self, from: &str) -> impl Iterator<Item = &Manifest> {
        ancestors(directory_of(from))
            .filter_map(|directory| self.manifests.get(directory))
            .flat_map(|manifests| {
                let mut manifests: Vec<_> = manifests.iter().collect();
                manifests.sort_unstable_by_key(|(name, _)| **name);
                manifests.into_iter().map(|(_, manifest)| manifest)
            })
    }

    /// The one `package.json` that declares the package `name`, with its
    /// directory; `None` when none or several do.
    pub(crate) fn package(&self, name: &str) -> Option<(&'a str, &Package)> {
        let (directory, manifest) = self.declaring_manifest("package.json", name)?;
        Some((directory, manifest.package.as_ref()?))
    }

    /// The one manifest called `file` that declares the package `name`, with
    /// its directory; `None` when none or several do.
    pub(crate) fn declaring_manifest(
        &self,
        file: &str,
        name: &str,
    ) -> Option<(&'a str, &Manifest)> {
        let directory = (*self.packages.get(file)?.get(name)?)?;
        Some((directory, self.manifests.get(directory)?.get(file)?))
    }

    /// The text of the file at the tree path `path`. A manifest may name any
    /// file (a config it extends), also one the sources leave out (hidden,
    /// ignored, or of a language turned off): that is read from the tree,
    /// once, so that what `into_tree_reads` records is what was used.
    pub(crate) fn text(&self, path: &str) -> Option<Cow<'a, str>> {
        if let Some(text) = self.sources.get(path) {
            return Some(Cow::Borrowed(text));
        }
        let tree = self.tree?;
        let mut reads = self
            .tree_reads
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let bytes = reads.entry(path.to_owned()).or_insert_with(|| {
            tree.read(path)
                .inspect_err(|error| eprintln!("semdiff: cannot read {path}: {error}"))
                .ok()
                .flatten()
        });
        String::from_utf8(bytes.clone()?).ok().map(Cow::Owned)
    }

    /// The files `text` read from the tree, each with the hash of its
    /// bytes, `None` when there was none to read.
    pub(crate) fn into_tree_reads(self) -> BTreeMap<String, Option<u64>> {
        self.tree_reads
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
            .into_iter()
            .map(|(path, bytes)| (path, bytes.as_deref().map(xxh3_64)))
            .collect()
    }

    /// The scope of the first of `candidates` beside `from`, else the first at
    /// the root, else the one file that ends with a candidate below an unnamed
    /// source root (`lua/`, `src/`): with several, the module is not known.
    pub(crate) fn find_module(&self, from: &str, candidates: &[String]) -> Option<&'a str> {
        let directory = directory_of(from);
        candidates
            .iter()
            .map(|candidate| join(directory, candidate))
            .chain(candidates.iter().cloned())
            .find_map(|path| self.get(&path))
            .or_else(|| {
                let mut tails = candidates
                    .iter()
                    .filter_map(|candidate| self.tails.get(candidate.as_str()))
                    .flatten();
                let only = tails.next()?;
                tails.next().is_none().then(|| self.get(only))?
            })
    }
}

/// The names a function binds, with the value of each when it is told and the
/// offset from which each holds.
pub(crate) type Locals<'s> = HashMap<&'s str, (Option<Chain>, usize)>;

/// Binds `name` for the uses from the offset `from` on (a `let` binds after
/// its own value), with its value if one is known and none is yet.
pub(crate) fn bind_local<'s>(
    locals: &mut Locals<'s>,
    name: &'s str,
    declared: Option<Chain>,
    from: usize,
) {
    let slot = locals.entry(name).or_insert((None, from));
    if slot.0.is_none() {
        slot.0 = declared;
    }
    slot.1 = slot.1.min(from);
}

/// Whether `name` is a local at `offset`.
fn is_local(locals: &Locals, name: &str, offset: usize) -> bool {
    locals.get(name).is_some_and(|(_, from)| *from <= offset)
}

/// What the local `name` stands for at `offset`: its value, with a start that
/// names another local replaced by that one's. `None` when it is a local of no
/// known value, or when the locals lead into each other.
fn local_value(name: &str, locals: &Locals, offset: usize, depth: usize) -> Option<Chain> {
    let (declared, _) = locals.get(name).filter(|(_, from)| *from <= offset)?;
    let declared = declared.clone()?;
    let Start::Named(root) = &declared.start else {
        return Some(declared);
    };
    let root = root.split('.').next().unwrap_or_default();
    if !is_local(locals, root, offset) {
        return Some(declared);
    }
    let mut value = local_value(root, locals, offset, depth.checked_sub(1)?)?;
    value.steps.extend(declared.steps);
    Some(value)
}

/// `chain` with a start that names a local replaced by that local's value.
/// `None` when the local has no known value.
fn resolve_chain(mut chain: Chain, locals: &Locals, offset: usize) -> Option<Chain> {
    let Start::Named(path) = &chain.start else {
        return Some(chain);
    };
    let mut segments = path.split('.');
    let root = segments.next().unwrap_or_default();
    if !is_local(locals, root, offset) {
        return Some(chain);
    }
    let mut resolved = local_value(root, locals, offset, 3)?;
    resolved
        .steps
        .extend(segments.map(|name| Step::Field(name.to_owned())));
    resolved.steps.append(&mut chain.steps);
    Some(resolved)
}

/// Of the uses since `start`, drops those that name a local of no known
/// value, and replaces a local by its value at the start of a chain.
pub(crate) fn resolve_locals(found: &mut References, start: usize, locals: &Locals) {
    let uses = found.references.split_off(start);
    found
        .references
        .extend(uses.into_iter().filter_map(|mut reference| {
            let offset = reference.offset;
            match reference.qualifier {
                Qualifier::None => {
                    (!is_local(locals, &reference.name, offset)).then_some(reference)
                }
                Qualifier::Path(_) => Some(reference),
                Qualifier::Chain(chain) => {
                    reference.qualifier = Qualifier::Chain(resolve_chain(chain, locals, offset)?);
                    Some(reference)
                }
            }
        }));
}

/// Whether the function is declared `async`.
pub(crate) fn is_async(function: SyntaxNode<'_>) -> bool {
    function.children().any(|child| {
        child.kind() == "async"
            || child.kind() == "function_modifiers"
                && child.children().any(|modifier| modifier.kind() == "async")
    })
}

/// What the `return` statements of `function`, not those of the functions in
/// it, hand back, each by the chain `value` makes of its expression, with the
/// offset of the function's `name`. `None` when a return has no value or no
/// chain, when there is none, and for a generator: what its caller gets is no
/// such value.
pub(crate) fn returned_values<'t>(
    function: SyntaxNode<'t>,
    name: SyntaxNode<'t>,
    functions: &[&str],
    value: impl Fn(SyntaxNode<'t>) -> Option<Chain>,
) -> Option<(usize, Vec<(usize, Chain)>)> {
    let mut found = Vec::new();
    let mut pending = vec![function];
    while let Some(node) = pending.pop() {
        for child in node.named_children() {
            match child.kind() {
                kind if functions.contains(&kind) => {}
                "yield" | "yield_expression" => return None,
                "return_statement" => {
                    found.push((child.start_byte(), value(child.named_child(0)?)?));
                }
                _ => pending.push(child),
            }
        }
    }
    (!found.is_empty()).then_some((name.start_byte(), found))
}

/// The node and field names that make a chain of members and calls in a
/// language's syntax.
pub(crate) struct ChainSyntax {
    /// `self` or `this`.
    pub own: &'static [&'static str],
    pub names: &'static [&'static str],
    /// Names of `names` that stand for the owner (`self`).
    pub own_names: &'static [&'static str],
    /// Kinds that stand for what the owner inherits (`super`).
    pub supers: &'static [&'static str],
    /// Functions whose call stands for what the owner inherits (`super()`).
    pub super_calls: &'static [&'static str],
    /// (kind, object field, property field) of a member access.
    pub members: &'static [(&'static str, &'static str, &'static str)],
    pub calls: &'static [&'static str],
    /// Kinds of callee spelled as a path (`a::b`), and the separator.
    pub paths: &'static [&'static str],
    pub separator: &'static str,
    /// Kinds that stand for their first child (`?`, `(..)`).
    pub through: &'static [&'static str],
    /// Kinds that await their first child.
    pub awaits: &'static [&'static str],
    /// Kinds that are an element of their first child (`a[i]`).
    pub elements: &'static [&'static str],
    /// `new C(..)`: kinds of construction, whose `constructor` is the type.
    pub constructions: &'static [&'static str],
    /// Methods whose result is the receiver (`unwrap`).
    pub passing: &'static [&'static str],
    /// The spelling of the module a call loads (`require("m")`).
    pub loads: Option<for<'s> fn(SyntaxNode<'s>) -> Option<&'s str>>,
}

/// The value `node` stands for as a chain of members and calls. A loop down
/// to the start of the chain, not recursion: calls can be chained deeper than
/// a worker thread's stack has room for.
pub(crate) fn chain(node: SyntaxNode<'_>, syntax: &ChainSyntax) -> Option<Chain> {
    // What each link of the chain adds, the last link first.
    let mut steps = Vec::new();
    let mut node = node;
    let start = loop {
        let kind = node.kind();
        if syntax.own.contains(&kind) {
            break Start::Own;
        }
        if syntax.supers.contains(&kind) {
            break Start::Super(None);
        }
        if syntax.names.contains(&kind) {
            let name = node.text();
            break if syntax.own_names.contains(&name) {
                Start::Own
            } else {
                Start::Named(name.to_owned())
            };
        }
        if syntax.through.contains(&kind) {
            node = node.named_child(0)?;
            continue;
        }
        if syntax.elements.contains(&kind) {
            steps.push(Step::Element);
            node = node.named_child(0)?;
            continue;
        }
        if syntax.awaits.contains(&kind) {
            steps.push(Step::Awaited);
            node = node.named_child(0)?;
            continue;
        }
        if syntax.constructions.contains(&kind) {
            let built = node.child_by_field_name("constructor")?;
            break Start::Type(built.text().to_owned());
        }
        if let Some((_, object, property)) =
            syntax.members.iter().find(|(member, _, _)| *member == kind)
        {
            let property = node.child_by_field_name(property)?.text();
            steps.push(Step::Field(property.to_owned()));
            node = node.child_by_field_name(object)?;
            continue;
        }
        if !syntax.calls.contains(&kind) {
            return None;
        }
        if let Some(module) = syntax.loads.and_then(|loads| loads(node)) {
            break Start::Module(module.to_owned());
        }
        let function = node.child_by_field_name("function")?;
        let function_kind = function.kind();
        let spelled = function.text();
        // A local named like a super call shadows it, but that is rare and names
        // are not looked up in their scopes here: the call is taken as `super`.
        if syntax.names.contains(&function_kind) && syntax.super_calls.contains(&spelled) {
            let after = match node
                .child_by_field_name("arguments")
                .and_then(|arguments| arguments.named_child(0))
            {
                // A type that is no path (`type(self)`) cannot be followed.
                Some(after) => Some(
                    syntax
                        .members
                        .iter()
                        .find_map(|&(kind, _, property)| dotted_path(after, &[kind], property))?,
                ),
                None => None,
            };
            break Start::Super(after);
        }
        if syntax.names.contains(&function_kind) {
            break Start::Returned(spelled.to_owned());
        }
        if syntax.paths.contains(&function_kind) && !spelled.contains(['<', ' ']) {
            break Start::Returned(spelled.replace(syntax.separator, "."));
        }
        let (_, object, property) = syntax
            .members
            .iter()
            .find(|(member, _, _)| *member == function_kind)?;
        let method = function.child_by_field_name(property)?.text();
        if !syntax.passing.contains(&method) {
            steps.push(Step::Call(method.to_owned()));
        }
        node = function.child_by_field_name(object)?;
    };
    Some(
        steps
            .into_iter()
            .rev()
            .fold(Chain::from(start), Chain::then),
    )
}

/// The type argument of `node` when it is a generic of one of `wrappers`
/// (`Option<T>`, `Promise<T>`): the type that `?` or `await` leaves.
pub(crate) fn unwrap_generic<'t>(
    node: SyntaxNode<'t>,
    wrappers: &[&str],
    base_field: &str,
    arguments_field: &str,
) -> Option<SyntaxNode<'t>> {
    let base = node.child_by_field_name(base_field)?;
    wrappers
        .contains(&base.text())
        .then(|| node.child_by_field_name(arguments_field)?.named_child(0))?
}

/// The directory of a path, `""` at the root.
pub(crate) fn directory_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(directory, _)| directory)
}

pub(crate) fn join(directory: &str, name: &str) -> String {
    match (directory.is_empty(), name.is_empty()) {
        (true, _) => name.to_owned(),
        (false, true) => directory.to_owned(),
        (false, false) => format!("{directory}/{name}"),
    }
}

/// The path that `spec` (`./a`, `../b/c`) names from `directory`; `None` when
/// it leaves the tree.
pub(crate) fn relative(directory: &str, spec: &str) -> Option<String> {
    let mut segments: Vec<&str> = directory.split('/').collect();
    segments.retain(|segment| !segment.is_empty());
    for segment in spec.split('/') {
        match segment {
            "." | "" => {}
            ".." => {
                segments.pop()?;
            }
            name => segments.push(name),
        }
    }
    Some(segments.join("/"))
}

/// `a.b.c` of an expression that is a path of names: identifiers joined by
/// nodes of `member_kinds`, whose last name has the field `name_field`. A loop
/// down the path, as a path can be longer than a thread's stack has room to
/// recurse.
pub(crate) fn dotted_path(
    node: SyntaxNode<'_>,
    member_kinds: &[&str],
    name_field: &str,
) -> Option<String> {
    // The names of the path, the last first.
    let mut names = Vec::new();
    let mut node = node;
    while node.kind() != "identifier" {
        if !member_kinds.contains(&node.kind()) {
            return None;
        }
        names.push(node.child_by_field_name(name_field)?.text());
        node = node.child_by_field_name("object")?;
    }
    names.push(node.text());
    names.reverse();
    Some(names.join("."))
}

pub(crate) fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// `directory` and each directory above it, ending with the root `""`.
pub(crate) fn ancestors(directory: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(directory), |directory| {
        (!directory.is_empty()).then(|| directory_of(directory))
    })
}

/// Whether a plugin reads the file as a manifest.
pub(crate) fn is_manifest(path: &str) -> bool {
    let name = file_name(path);
    find(|plugin| plugin.is_manifest_name(name)).is_some()
}

/// What the manifest at `path` declares.
pub(crate) fn parse_manifest(path: &str, text: &str) -> Option<Manifest> {
    let name = file_name(path);
    PLUGINS
        .iter()
        .flat_map(|group| group.iter())
        .filter(|plugin| plugin.is_manifest_name(name))
        .find_map(|plugin| plugin.parse_manifest(name, text))
}

/// What a node is to its parent: the parent's kind and the field it fills.
#[derive(Clone, Copy, Default)]
pub(crate) struct Slot<'tree> {
    /// The parent's kind, not a node.
    pub parent: &'tree str,
    pub field: Option<&'tree str>,
}

/// What a node of a walk of the tree holds: the node and what the walk knows
/// of where it is.
pub(crate) type Visit<'s, Context> = (SyntaxNode<'s>, Context);

/// Walks the tree below `root` in document order: `walk` takes in one node and
/// pushes the children to walk next, with where each is. Once all below a node
/// of `functions` is walked, the uses found there are resolved against the
/// names `bind` collects for it, and so is what `returned` lists for it.
///
/// A loop with a stack of its own, not recursion: a chain of operators nests
/// deeper than a worker thread's stack has room for.
pub(crate) fn walk_scoped<'s, Context: Clone>(
    root: Visit<'s, Context>,
    found: &mut References,
    functions: &[&str],
    mut walk: impl FnMut(Visit<'s, Context>, &mut References, &mut Vec<Visit<'s, Context>>),
    mut bind: impl FnMut(Visit<'s, Context>, &mut Locals<'s>),
    mut returned: impl FnMut(SyntaxNode<'s>, &Locals<'s>) -> Option<(usize, Vec<(usize, Chain)>)>,
) {
    enum Step<'s, Context> {
        Enter(Visit<'s, Context>),
        /// The function's subtree is walked; its uses start at the index.
        Leave(Visit<'s, Context>, usize),
    }
    let mut pending = vec![Step::Enter(root)];
    let mut children = Vec::new();
    while let Some(step) = pending.pop() {
        match step {
            Step::Enter(visit) => {
                if functions.contains(&visit.0.kind()) {
                    pending.push(Step::Leave(visit.clone(), found.references.len()));
                }
                walk(visit, found, &mut children);
                pending.extend(children.drain(..).rev().map(Step::Enter));
            }
            Step::Leave(visit, start) => {
                let function = visit.0;
                let mut locals = Locals::new();
                bind(visit, &mut locals);
                resolve_locals(found, start, &locals);
                let resolved = returned(function, &locals).and_then(|(name, values)| {
                    let values = values
                        .into_iter()
                        .map(|(offset, value)| {
                            Some((offset, resolve_chain(value, &locals, offset)?))
                        })
                        .collect::<Option<_>>()?;
                    Some((name, values))
                });
                found.returned.extend(resolved);
            }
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

fn find(mut matches: impl FnMut(&'static dyn LanguagePlugin) -> bool) -> Option<Language> {
    PLUGINS
        .iter()
        .flat_map(|group| group.iter().copied())
        .find(|plugin| matches(*plugin))
}

/// How a run picks each file's language: by the `.gitattributes` of the
/// repository its paths are relative to, else by extension. The default
/// knows no repository.
#[derive(Clone, Default)]
pub struct Languages {
    attributes: Option<Arc<Attributes>>,
}

impl std::fmt::Debug for Languages {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Languages").finish_non_exhaustive()
    }
}

impl Languages {
    /// Those of the repository containing `directory`; outside one,
    /// extensions alone choose.
    pub fn of_directory(directory: &Path) -> Self {
        // Not being in a repository is no error here: what needs one reports it.
        crate::git::open_repository(directory)
            .map_or_default(|(repository, root)| Self::of_repository(&repository, root))
    }

    /// Those of the working tree whose top is `root`; for any other
    /// directory, extensions alone choose.
    pub(crate) fn of_root(root: &Path) -> Self {
        gix::open_opts(root, open_options())
            .ok()
            .filter(|repository| repository.workdir().is_some())
            .map_or_default(|repository| Self::of_repository(&repository, root.to_path_buf()))
    }

    /// Those of `repository`, whose working tree is `root`.
    pub(crate) fn of_repository(repository: &gix::Repository, root: PathBuf) -> Self {
        Self {
            attributes: Some(Arc::new(Attributes::new(repository, root))),
        }
    }

    /// The language of a file, enabled or not.
    pub(crate) fn lookup(&self, path: &str) -> Option<Language> {
        self.attributes
            .as_ref()
            .and_then(|attributes| attributes.language_of(path))
            .or_else(|| {
                let extension = path.rsplit_once('.')?.1;
                find(|plugin| plugin.extensions().contains(&extension))
            })
    }

    /// The enabled language of a file.
    pub(crate) fn for_path(&self, path: &str) -> Option<Language> {
        self.lookup(path)
            .filter(|plugin| Registry::is_enabled(plugin.name()))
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
            .or_else(|| has_no_extension(path).then(|| by_hashbang(text))?)
    }

    /// The language of the file at `path` in `tree`, enabled or not, by
    /// `lookup_text`: its `#!` line is read only when `needs_hashbang`. A
    /// file that is not there has none.
    pub(crate) fn lookup_file(
        &self,
        tree: &SourceTree,
        path: &str,
    ) -> io::Result<Option<Language>> {
        if !self.needs_hashbang(path) {
            return Ok(self.lookup(path));
        }
        Ok(by_hashbang(&tree.read_head(path)?))
    }

    /// The enabled language of a file, by `lookup_text`.
    pub(crate) fn for_text(&self, path: &str, text: &[u8]) -> Option<Language> {
        self.lookup_text(path, text)
            .filter(|plugin| Registry::is_enabled(plugin.name()))
    }

    /// The enabled language of a file, or the enabled dialect its `source`
    /// declares.
    pub(crate) fn for_file(&self, path: &str, source: &str) -> Option<Language> {
        let language = self.for_text(path, source.as_bytes())?;
        Some(
            language
                .dialect(source)
                .filter(|dialect| Registry::is_enabled(dialect.name()))
                .unwrap_or(language),
        )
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

/// The `.gitattributes` of the repository being diffed, which choose the
/// language of paths in it (relative to its root). Looking them up takes the
/// index, so it is only done for an attribute that a file that could apply to
/// the path names. The files are the working tree's: reading the index for a
/// `.gitattributes` deleted from it would cost most of the setup of every
/// external diff call.
struct Attributes {
    root: PathBuf,
    repository: gix::ThreadSafeRepository,
    /// What `attribute_files` name: they apply anywhere.
    everywhere: Named,
    directories: RwLock<HashMap<String, Named>>,
    asked: RwLock<HashMap<String, Option<Language>>>,
    /// One per thread asking at once, so that parallel lookups never wait on
    /// each other.
    lookups: Mutex<Vec<Lookup>>,
}

/// Finds the attributes of one path after another.
struct Lookup {
    repository: gix::Repository,
    stack: gix::worktree::Stack,
    found: gix::attrs::search::Outcome,
}

impl Lookup {
    fn new(repository: gix::Repository) -> Result<Self, gix::Error> {
        let stack = repository
            .attributes_only(
                &*repository.index_or_empty()?,
                Source::WorktreeThenIdMapping,
            )?
            .detach();
        let found = stack.selected_attribute_matches(["semdiff", "linguist-language"]);
        Ok(Self {
            repository,
            stack,
            found,
        })
    }

    /// The states of `semdiff` and `linguist-language`.
    fn states(&mut self, path: &str) -> io::Result<[StateRef<'_>; 2]> {
        self.found.reset();
        self.stack
            .at_entry(path, None, &self.repository.objects)?
            .matching_attributes(&mut self.found);
        let mut states = self
            .found
            .iter_selected()
            .map(|found| found.assignment.state);
        let mut next = || states.next().unwrap_or(StateRef::Unspecified);
        Ok([next(), next()])
    }
}

/// The unknown `semdiff` attribute values already reported.
static REPORTED: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// The attributes files outside the working tree that git reads: the
/// system-wide one, `core.attributesFile` (by default
/// `$XDG_CONFIG_HOME/git/attributes`) and `info/attributes`.
pub(crate) fn attribute_files(repository: &gix::Repository) -> Result<Vec<PathBuf>, gix::Error> {
    let mut files = repository.attribute_global_paths()?;
    files.push(repository.common_dir().join("info").join("attributes"));
    Ok(files)
}

fn cached<T: Copy>(map: &RwLock<HashMap<String, T>>, key: &str, compute: impl FnOnce() -> T) -> T {
    if let Some(value) = map.read().unwrap_or_else(PoisonError::into_inner).get(key) {
        return *value;
    }
    let value = compute();
    map.write()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(key.to_owned(), value);
    value
}

/// Which of our attributes an attributes file could set: `semdiff` at all,
/// `linguist-language` to the label of one of our languages.
#[derive(Clone, Copy, Default)]
struct Named {
    semdiff: bool,
    linguist: bool,
}

impl Named {
    fn in_text(text: &[u8]) -> Self {
        let text = String::from_utf8_lossy(text);
        Self {
            semdiff: text.contains("semdiff"),
            linguist: text
                .split("linguist-language=")
                .skip(1)
                .any(|rest| by_label(rest.split_whitespace().next().unwrap_or_default()).is_some()),
        }
    }

    fn or(self, other: Self) -> Self {
        Self {
            semdiff: self.semdiff || other.semdiff,
            linguist: self.linguist || other.linguist,
        }
    }
}

impl Attributes {
    fn new(repository: &gix::Repository, root: PathBuf) -> Self {
        let everywhere = attribute_files(repository)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|file| fs::read(file).ok())
            .fold(Named::default(), |named, text| {
                named.or(Named::in_text(&text))
            });
        Self {
            root,
            repository: repository.clone().into_sync(),
            everywhere,
            directories: RwLock::default(),
            asked: RwLock::default(),
            lookups: Mutex::default(),
        }
    }

    /// `semdiff=<name>` names a language; unset (`-semdiff`) it leaves the
    /// file to its extension. Otherwise `linguist-language`, GitHub's, counts
    /// when it is the label of one of ours: other values describe GitHub's
    /// languages, not a mistake.
    fn language_of(&self, path: &str) -> Option<Language> {
        // Only a path relative to the root has attributes here: any other
        // would read attributes files outside the repository.
        if Path::new(path)
            .components()
            .any(|component| !matches!(component, std::path::Component::Normal(_)))
        {
            return None;
        }
        let named = std::iter::once("")
            .chain(
                path.match_indices('/')
                    .filter_map(|(end, _)| path.get(..end)),
            )
            .fold(self.everywhere, |named, directory| {
                named.or(cached(&self.directories, directory, || {
                    match fs::read(self.root.join(directory).join(".gitattributes")) {
                        Ok(text) => Named::in_text(&text),
                        Err(error) if error.kind() == io::ErrorKind::NotFound => Named::default(),
                        // Unreadable here, so leave it to gix.
                        Err(_) => Named {
                            semdiff: true,
                            linguist: true,
                        },
                    }
                }))
            });
        if !named.semdiff && !named.linguist {
            return None;
        }
        cached(&self.asked, path, || {
            let lookups = || self.lookups.lock().unwrap_or_else(PoisonError::into_inner);
            let pooled = lookups().pop();
            let mut lookup = match pooled {
                Some(lookup) => lookup,
                None => Lookup::new(self.repository.to_thread_local()).ok()?,
            };
            let [semdiff, linguist] = lookup.states(path).ok()?;
            let language = match semdiff {
                StateRef::Unset => None,
                StateRef::Value(name) => {
                    let name = name.as_bstr().to_string();
                    let language = by_name(&name);
                    if language.is_none()
                        && REPORTED
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .get_or_insert_default()
                            .insert(name.clone())
                    {
                        eprintln!("semdiff: unknown language in .gitattributes: `semdiff={name}`");
                    }
                    language
                }
                _ => match linguist {
                    StateRef::Value(label) => by_label(&label.as_bstr().to_string()),
                    _ => None,
                },
            };
            lookups().push(lookup);
            language
        })
    }
}

/// Whether the name of the file at `path` has no extension (`deploy`,
/// `.envrc`): a script's often has none.
fn has_no_extension(path: &str) -> bool {
    !file_name(path).trim_start_matches('.').contains('.')
}

/// The language whose interpreter the `#!` line that starts `text` runs:
/// `bash` of `#!/bin/bash -e` or of `#!/usr/bin/env -S bash`, `python` of
/// `python3.12`.
fn by_hashbang(text: &[u8]) -> Option<Language> {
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
    let program =
        program.trim_end_matches(|character: char| character.is_ascii_digit() || character == '.');
    find(|plugin| plugin.interpreters().contains(&program))
}

/// A language by `LanguagePlugin::name`, enabled or not.
pub(crate) fn by_name(name: &str) -> Option<Language> {
    find(|plugin| plugin.name() == name)
}

/// A language by `LanguagePlugin::label`, case ignored, enabled or not.
fn by_label(label: &str) -> Option<Language> {
    find(|plugin| plugin.label().eq_ignore_ascii_case(label))
}

static DISABLED: RwLock<Vec<&'static str>> = RwLock::new(Vec::new());

/// A language name that no compiled-in plugin has.
#[derive(Debug, PartialEq, Eq)]
pub struct UnknownLanguage(pub String);

impl std::fmt::Display for UnknownLanguage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "unknown language `{}`", self.0)
    }
}

impl std::error::Error for UnknownLanguage {}

/// Which of the compiled-in languages are on. A disabled language is treated
/// like any unsupported file: no entities, a line diff. The state is
/// process-wide, set once at startup (from the config file).
pub struct Registry;

impl Registry {
    /// The names of the compiled-in languages (`typescript`, `rust`, ...).
    pub fn names() -> Vec<&'static str> {
        PLUGINS
            .iter()
            .flat_map(|group| group.iter().map(|plugin| plugin.name()))
            .collect()
    }

    pub fn disable(name: &str) -> Result<(), UnknownLanguage> {
        let plugin = by_name(name).ok_or_else(|| UnknownLanguage(name.to_owned()))?;
        let mut disabled = DISABLED.write().unwrap_or_else(PoisonError::into_inner);
        if !disabled.contains(&plugin.name()) {
            disabled.push(plugin.name());
        }
        Ok(())
    }

    pub fn enable(name: &str) -> Result<(), UnknownLanguage> {
        let plugin = by_name(name).ok_or_else(|| UnknownLanguage(name.to_owned()))?;
        DISABLED
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|disabled| *disabled != plugin.name());
        Ok(())
    }

    /// The names of the disabled languages, sorted.
    pub fn disabled() -> Vec<&'static str> {
        let mut disabled = DISABLED
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        disabled.sort_unstable();
        disabled
    }

    pub fn is_enabled(name: &str) -> bool {
        !DISABLED
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&name)
    }
}

#[cfg(test)]
mod tests {
    use super::{Chain, LanguagePlugin, Languages, Qualifier, References, Registry, Step, by_name};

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
        assert_eq!(name(Languages::of_root(&below)), None);
        assert_eq!(name(Languages::of_root(directory.path())), Some("json"));
        Ok(())
    }

    #[test]
    fn interned_names_read_back() {
        let file = || {
            let mut found = References::default();
            found.push(0, "new", Qualifier::None);
            found.push(1, "len", Qualifier::named("new"));
            found.push(2, "new", Qualifier::Path("len".to_owned()));
            let chain = Chain::typed("len").then(Step::Call("new".to_owned()));
            found.returned.push((3, vec![(4, chain)]));
            found
        };
        let (names, interned) = file().intern();
        assert_eq!(names.0.len(), 2, "each name once");
        let read = interned.map(|name| names.get(name).to_owned());
        let expected = file();
        assert_eq!(read.references, expected.references);
        assert_eq!(read.returned, expected.returned);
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
        let names = Registry::names();
        for name in &names {
            assert_eq!(names.iter().filter(|other| *other == name).count(), 1);
            let plugin = by_name(name).expect("by name");
            for extension in plugin.extensions() {
                let found = Languages::default()
                    .for_path(&format!("a.{extension}"))
                    .expect("by path");
                assert_eq!(found.name(), *name, "{extension}");
            }
        }
    }
}
