//! What a file refers to, imports, exports and declares, as its plugin tells
//! the graph, and the steps that plugins share to find it.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::ops::Range;
use std::sync::{Mutex, OnceLock, PoisonError};

use serde::{Deserialize, Serialize};
use xxhash_rust::xxh3::xxh3_64;

use crate::FastMap;
use crate::syntax::SyntaxNode;

/// A use of a name at a byte offset of the file; the graph attributes it to
/// the innermost entity holding that offset.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reference<N = String> {
    pub offset: usize,
    pub name: N,
    pub qualifier: Qualifier<N>,
    pub used_as: UsedAs,
}

/// What the syntax around a name says it is, in a language where that tells
/// entities of one name apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UsedAs {
    Any,
    /// A function that takes this many arguments.
    Call(usize),
    /// A type, in a language of namespaces.
    Type,
    /// A value that links no entities; only a local is looked for.
    Value,
}

impl<N> Reference<N> {
    pub fn map<M>(self, mut change: impl FnMut(N) -> M) -> Reference<M> {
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
pub enum Mentioned<'n> {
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
pub struct Name(u32);

/// The names the references of a file use. The same names recur across a
/// file's references (`new`, `len`, its types), so each is kept once.
#[derive(Debug, Serialize, Deserialize)]
pub struct Names(Vec<String>);

impl Names {
    pub fn get(&self, name: Name) -> &str {
        self.0.get(name.0 as usize).map_or("", String::as_str)
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Qualifier<N = String> {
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
pub enum Start<N = String> {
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
pub enum Step<N = String> {
    Field(N),
    /// The result of the method.
    Call(N),
    /// An element of an array or a slice.
    Element,
    /// What a pointer, which is an array too, points to; what is none is left
    /// as it is.
    Pointee,
    /// What awaiting a promise or a future leaves.
    Awaited,
}

/// A value reached from a start through fields and method results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chain<N = String> {
    pub start: Start<N>,
    pub steps: Vec<Step<N>>,
}

impl<N> Start<N> {
    pub fn map<M>(self, change: impl FnOnce(N) -> M) -> Start<M> {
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
    pub fn map<M>(self, change: impl FnOnce(N) -> M) -> Step<M> {
        match self {
            Self::Field(name) => Step::Field(change(name)),
            Self::Call(name) => Step::Call(change(name)),
            Self::Element => Step::Element,
            Self::Pointee => Step::Pointee,
            Self::Awaited => Step::Awaited,
        }
    }
}

impl<N> Chain<N> {
    pub fn from(start: Start<N>) -> Self {
        Self {
            start,
            steps: Vec::new(),
        }
    }

    #[must_use]
    pub fn then(mut self, step: Step<N>) -> Self {
        self.steps.push(step);
        self
    }

    pub fn map<M>(self, mut change: impl FnMut(N) -> M) -> Chain<M> {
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
    pub fn typed(path: impl Into<String>) -> Self {
        Self::from(Start::Type(path.into()))
    }
}

impl<N> Qualifier<N> {
    pub fn map<M>(self, mut change: impl FnMut(N) -> M) -> Qualifier<M> {
        match self {
            Self::None => Qualifier::None,
            Self::Path(path) => Qualifier::Path(change(path)),
            Self::Chain(chain) => Qualifier::Chain(chain.map(change)),
        }
    }
}

impl Qualifier {
    pub fn own() -> Self {
        Self::Chain(Chain::from(Start::Own))
    }

    pub fn named(path: impl Into<String>) -> Self {
        Self::Chain(Chain::from(Start::Named(path.into())))
    }
}

/// A name the file brings in from another module.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Import {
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
pub enum Export {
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
    /// `name` is what `path` names where the export is (`import a = b.c`),
    /// and is bound there too.
    Bound { name: String, path: String },
    /// Every name `module` offers.
    All { module: String },
    /// This module's members are those of `local`, a declaration or import
    /// of the file (CommonJS `module.exports = local`), or of what it offers
    /// as `default` (`module.exports = require("m").a`).
    Members { local: String },
}

/// What the `return`s of a function hand back, by offset.
pub type Returned<N> = Vec<(usize, Chain<N>)>;

#[derive(Debug, Default, Serialize, Deserialize)]
#[expect(clippy::struct_field_names)]
pub struct References<N = String> {
    pub references: Vec<Reference<N>>,
    pub imports: Vec<Import>,
    /// The modules whose names the file takes all of (`use a::*`), each
    /// with the byte range it holds in, when not the whole file.
    pub globs: Vec<(String, Option<Range<usize>>)>,
    /// The modules whose file the source names (Rust's `#[path = "..."]`),
    /// each with that file's path from the directory of this one.
    pub module_files: Vec<(String, String)>,
    /// The names this module offers that it does not declare under that name,
    /// each by the offset of what says so.
    pub exports: Vec<(usize, Export)>,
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
    /// The files whose text is part of this one, as spelled (C's `#include`).
    pub includes: Vec<String>,
    /// The types this file only says exist (C++ `class Cart;`).
    pub forward_declared: Vec<String>,
    /// The type, as a path, that an entity declared outside of it is a member
    /// of (C++ `int Cart::total() { … }`), by an offset in the entity.
    pub defined_apart: Vec<(usize, String)>,
    /// Functions and variables whose definition is another entity, mostly of
    /// another file, by an offset in each.
    pub prototypes: Vec<usize>,
    /// Entities that no other file can use by including one that declares
    /// them (C's `static`), by an offset in each.
    pub file_local: Vec<usize>,
    /// Other names for the entity holding the offset, where it is declared
    /// (the values of a C `enum`).
    pub also_named: Vec<(usize, String)>,
    /// Where a name is surely a local's, bound or used: no entity's, though
    /// it may have the name of one.
    pub locals: Vec<usize>,
}

/// A type element of an interface, by an offset in the interface: a type
/// satisfies it when one of `terms` names it or names an interface it
/// satisfies, or when its underlying type is one of `approximations` or a
/// slice at least as deep as one of `parameter_slices`.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypeElement {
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
pub struct Implements {
    pub offset: usize,
    pub supertype: String,
    /// The subtype has the supertype's members it does not declare: a base
    /// class, an extended interface, a trait's default methods; not an
    /// interface a class implements, which must declare them itself.
    pub inherits: bool,
}

/// A member an interface declares, which is no entity.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spec {
    /// An offset in the interface.
    pub offset: usize,
    pub span: Range<usize>,
    pub name: String,
    /// The type, as a path, it returns.
    pub returns: Option<String>,
}

/// A field of a struct or class, by an offset in its type.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Field {
    pub offset: usize,
    /// `None` for an embedded type, whose members the type takes on.
    pub name: Option<String>,
    pub declared: String,
}

impl References {
    pub fn push(&mut self, offset: usize, name: &str, qualifier: Qualifier) {
        self.push_as(offset, name, qualifier, UsedAs::Any);
    }

    pub fn push_as(&mut self, offset: usize, name: &str, qualifier: Qualifier, used_as: UsedAs) {
        self.references.push(Reference {
            offset,
            name: name.to_owned(),
            qualifier,
            used_as,
        });
    }

    /// The same, with the names of the references and of the returned
    /// chains kept once each in the `Names` that comes with it.
    pub fn intern(self) -> (Names, References<Name>) {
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
    pub fn map<M>(self, mut change: impl FnMut(N) -> M) -> References<M> {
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
            includes,
            forward_declared,
            defined_apart,
            prototypes,
            file_local,
            also_named,
            locals,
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
            includes,
            forward_declared,
            defined_apart,
            prototypes,
            file_local,
            also_named,
            locals,
        }
    }
}

/// The key a name that holds a signature (Swift's `add(item:count:)`) is also
/// kept under: its base name and the `(`, `add(`, which no entity is named. A
/// call that leaves out a defaulted argument or passes a trailing closure
/// spells no entity's name, so it names those of its base name.
pub fn signature_key(name: &str) -> Option<&str> {
    let at = name.find('(')?;
    name.get(..=at).filter(|key| key.len() < name.len())
}

/// The scope that a path is relative to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Anchor {
    /// The one it is written in (Rust `self`).
    Here,
    /// The one around that (Rust `super`).
    Outer,
    /// The outermost one (Rust `crate`), when the language finds no file for it.
    Root,
}

/// How a language's modules and imports behave.
#[derive(Clone, Copy)]
pub struct GraphRules {
    /// `import a.b` can name a module below the module `a`, when `b` is not
    /// one of its names.
    pub imports_submodules: bool,
    /// A path is followed module by module, through what each re-exports or
    /// imports (`use a::b::c`). A name in it is a module before it is a
    /// symbol, and an import brings in both.
    pub paths_through_modules: bool,
    /// Kinds of entity that are a scope of their own, as a file is: what is
    /// declared in one is found through it, and paths start from it (a Rust
    /// inline module).
    pub scope_kinds: &'static [&'static str],
    /// Whether the names of a scope are seen in those inside it (a TypeScript
    /// namespace), without an import or a path.
    pub sees_outer_scopes: bool,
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
    /// Whether a file sees only the names of the files it includes, directly
    /// or through others, in a language of namespaces.
    pub sees_included_only: bool,
    /// Kinds whose name can mean another definition than the one the graph
    /// finds, as the files around it decide (C macros).
    pub redefined_kinds: &'static [&'static str],
    /// Whether the graph finds every caller of an entity. When it does not
    /// (Lua calls from module-level code), the report is incomplete and the
    /// places that mention the name are possible callers.
    pub resolves_calls: bool,
    /// Whether `super` stands for the supertypes of the class it is written
    /// in, so a call through it names one method, rather than for what comes
    /// after that class in the method resolution order of the instance.
    pub lexical_super: bool,
    /// Kinds of entity that a call builds a value of (a class called like a
    /// function).
    pub constructor_kinds: &'static [&'static str],
    /// Names of the members that create or initialise a value of their
    /// owner (`__init__`): one is no override of a supertype's.
    pub constructor_members: &'static [&'static str],
    /// Kinds of entity whose direct children are their members, reached
    /// through `self`/`this` or by naming the owner.
    pub owner_kinds: &'static [&'static str],
    /// Kinds of entity whose children are reached only through the entity,
    /// never by a bare name from a sibling. Others (a function) leave their
    /// nested functions visible to each other.
    pub member_only_kinds: Option<&'static [&'static str]>,
}

impl GraphRules {
    pub const DEFAULT: Self = Self {
        imports_submodules: true,
        paths_through_modules: false,
        scope_kinds: &[],
        sees_outer_scopes: false,
        star_exports_default: true,
        exports_by_receiver: false,
        structural_interfaces: false,
        namespace_kind: None,
        sees_included_only: false,
        redefined_kinds: &[],
        resolves_calls: true,
        lexical_super: false,
        constructor_kinds: &[],
        constructor_members: &[],
        owner_kinds: &[],
        member_only_kinds: None,
    };

    pub fn member_only_kinds(&self) -> &'static [&'static str] {
        self.member_only_kinds.unwrap_or(self.owner_kinds)
    }

    /// Whether a name that is both a module and a symbol is the module, where
    /// `rest` of a path follows it.
    pub fn is_module_first(&self, rest: &str) -> bool {
        self.paths_through_modules || !rest.is_empty() && !self.scope_kinds.is_empty()
    }
}

/// What a manifest declares of a package.
#[derive(Default)]
pub struct Manifest {
    /// What other code imports the package as.
    pub name: String,
    pub details: ManifestDetails,
}

/// What a manifest of each kind declares besides a name.
#[derive(Default)]
pub enum ManifestDetails {
    #[default]
    None,
    Cargo(CargoManifest),
    /// A `package.json`.
    Node(Package),
    /// A `tsconfig.json`: the `PathMap`s it gives, each for the files below
    /// its directory, computed on first use.
    TypeScriptConfig(OnceLock<Vec<(String, PathMap)>>),
    /// The owners it opens for the files below its directory, in a language
    /// of namespaces.
    Opens(Vec<OpenedOwner>),
}

impl Manifest {
    pub fn cargo(&self) -> Option<&CargoManifest> {
        match &self.details {
            ManifestDetails::Cargo(package) => Some(package),
            _ => None,
        }
    }

    pub fn opened(&self) -> &[OpenedOwner] {
        match &self.details {
            ManifestDetails::Opens(owners) => owners,
            _ => &[],
        }
    }
}

/// What a `Cargo.toml` declares.
pub struct CargoManifest {
    /// The path of the library's root file below the manifest's directory,
    /// when it is not the default one.
    pub root: Option<String>,
    /// The paths that other targets, such as `[[bin]]`, give for their root
    /// files, below the manifest's directory.
    pub targets: Vec<String>,
    /// By the name code uses, the dependencies that say more than their name
    /// about which package they are, those of `[workspace.dependencies]`
    /// included.
    pub dependencies: HashMap<String, CargoDependency>,
}

/// Which package a dependency of a `Cargo.toml` is.
pub struct CargoDependency {
    /// Its name in code, with `package = "..."`.
    pub package: Option<String>,
    /// Its directory, from that of the manifest.
    pub path: Option<String>,
}

/// The entry points of a `package.json`, as paths below its directory.
#[derive(Default)]
pub struct Package {
    /// `exports` by its keys as written (`.`, `./sub`, `./*`), with every
    /// condition's targets.
    pub exports: PathMap,
    /// `types`, `typings` and `main`, in that order.
    pub entries: Vec<String>,
}

/// An owner the files of a project name without its path, in a language of
/// namespaces.
pub struct OpenedOwner {
    pub path: String,
    /// The name it gets instead, if any.
    pub alias: Option<String>,
}

/// What a `tsconfig.json` maps to tree paths (`*` kept in the targets).
#[derive(Default)]
pub struct PathMap {
    pub base_url: Option<String>,
    pub exact: HashMap<String, Vec<String>>,
    /// `(prefix, suffix, targets)`, longest prefix first, then longest key.
    pub wildcards: Vec<(String, String, Vec<String>)>,
}

/// The tree a `FileIndex` reads the files that its sources leave out from.
pub trait ReadFile: Sync {
    /// The bytes of the regular file at `path`, `None` when there is none.
    fn read(&self, path: &str) -> io::Result<Option<Vec<u8>>>;
}

/// The files of the tree, for resolving a module path.
pub struct FileIndex<'a> {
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
    tree: Option<&'a dyn ReadFile>,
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
    /// path, `manifests` what the manifests among them declare.
    pub fn new(
        manifests: impl Iterator<Item = (&'a str, Manifest)>,
        files: impl Iterator<Item = (&'a str, &'a str)>,
        sources: &'a BTreeMap<String, String>,
        tree: Option<&'a dyn ReadFile>,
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
    pub fn name_modules(&mut self, path: &'a str, module_files: &'a [(String, String)]) {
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
    pub fn named_module(&self, path: &str, name: &str) -> Option<&'a str> {
        self.named_modules.get(&(path, name)).copied()
    }

    /// Whether a file names the one at `path` for a module.
    pub fn is_named_module(&self, path: &str) -> bool {
        self.naming_modules.contains_key(path)
    }

    /// The one file that names the one at `path` for a module; `None` when
    /// none or several do.
    pub fn naming_module(&self, path: &str) -> Option<&'a str> {
        *self.naming_modules.get(path)?
    }

    /// The scope of the file at `path`.
    pub fn get(&self, path: &str) -> Option<&'a str> {
        self.files.get(path).copied()
    }

    /// `scope` if some file has it.
    pub fn scope(&self, scope: &str) -> Option<&'a str> {
        self.scopes.get(scope).copied()
    }

    /// The nearest manifest called `name` in the directory of `from` or above
    /// it, with its directory.
    pub fn manifest<'f>(&'f self, from: &'f str, name: &'f str) -> Option<(&'f str, &'f Manifest)> {
        ancestors(directory_of(from))
            .find_map(|directory| Some((directory, self.manifests.get(directory)?.get(name)?)))
    }

    /// Every manifest in the directory of `from` and above it, nearest first.
    pub fn manifests_above(&self, from: &str) -> impl Iterator<Item = &Manifest> {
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
    pub fn package(&self, name: &str) -> Option<(&'a str, &Package)> {
        let (directory, manifest) = self.declaring_manifest("package.json", name)?;
        match &manifest.details {
            ManifestDetails::Node(package) => Some((directory, package)),
            _ => None,
        }
    }

    /// The one manifest called `file` that declares the package `name`, with
    /// its directory; `None` when none or several do.
    pub fn declaring_manifest(&self, file: &str, name: &str) -> Option<(&'a str, &Manifest)> {
        let directory = (*self.packages.get(file)?.get(name)?)?;
        Some((directory, self.manifests.get(directory)?.get(file)?))
    }

    /// The text of the file at the tree path `path`. A manifest may name any
    /// file (a config it extends), also one the sources leave out (hidden,
    /// ignored, or of a language turned off): that is read from the tree,
    /// once, so that what `into_tree_reads` records is what was used.
    pub fn text(&self, path: &str) -> Option<Cow<'a, str>> {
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
    pub fn into_tree_reads(self) -> BTreeMap<String, Option<u64>> {
        self.tree_reads
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
            .into_iter()
            .map(|(path, bytes)| (path, bytes.as_deref().map(xxh3_64)))
            .collect()
    }

    /// The scope of the file `find_file` finds.
    pub fn find_module(&self, from: &str, candidates: &[String]) -> Option<&'a str> {
        self.get(self.find_file(from, candidates)?)
    }

    /// The first of `candidates` beside `from`, else the first at the root,
    /// else the one file that ends with a candidate below an unnamed source
    /// root (`lua/`, `src/`): with several, the file is not known.
    pub fn find_file(&self, from: &str, candidates: &[String]) -> Option<&'a str> {
        let directory = directory_of(from);
        candidates
            .iter()
            .filter_map(|candidate| relative(directory, candidate))
            .chain(candidates.iter().cloned())
            .find_map(|path| Some(*self.files.get_key_value(path.as_str())?.0))
            .or_else(|| {
                let mut tails = candidates
                    .iter()
                    .filter_map(|candidate| self.tails.get(candidate.as_str()))
                    .flatten();
                let only = tails.next()?;
                tails.next().is_none().then_some(*only)
            })
    }
}

/// Where the names that a language's functions bind hold, by node kind. What
/// these don't list, a name is not sure to hold in.
pub struct Scoping {
    /// What can stand between a name and the statement or the function that
    /// binds it: patterns, declarators and lists of parameters.
    pub within: &'static [&'static str],
    /// Lists of statements: a name holds after its statement.
    pub blocks: &'static [&'static str],
    /// The statements that bind names for a part of them, with its field.
    pub parts: &'static [(&'static str, &'static str)],
    /// Kinds, with the parent's, that names in them hold nowhere outside of.
    pub closed: &'static [(&'static str, &'static str)],
}

impl Scoping {
    /// Where the local bound at `name` surely holds. `functions` hold their
    /// parameters.
    fn extent(&self, name: SyntaxNode<'_>, functions: &[&str]) -> Option<Range<usize>> {
        let is_closed = |node: SyntaxNode<'_>, parent: SyntaxNode<'_>| {
            self.closed.contains(&(node.kind(), parent.kind()))
        };
        let mut node = name;
        loop {
            let parent = node.parent()?;
            let kind = parent.kind();
            if is_closed(node, parent) {
                return None;
            }
            if self.blocks.contains(&kind) {
                let is_open = parent
                    .parent()
                    .is_none_or(|outer| !is_closed(parent, outer));
                return is_open.then(|| node.end_byte()..parent.end_byte());
            }
            if functions.contains(&kind) {
                return Some(node.end_byte()..parent.end_byte());
            }
            if let Some((_, part)) = self.parts.iter().find(|(whole, _)| *whole == kind) {
                // `for (int i = 0; i < n; i++)`: `i` holds in all that follows.
                return if node.field_name() == Some("initializer") {
                    Some(node.end_byte()..parent.end_byte())
                } else {
                    Some(parent.child_by_field_name(part)?.byte_range())
                };
            }
            if !self.within.contains(&kind) {
                return None;
            }
            node = parent;
        }
    }
}

/// The names a function binds.
#[derive(Default)]
pub struct Locals<'s> {
    /// The value of each, when it is told, and the offset from which it holds.
    names: HashMap<&'s str, (Option<Chain>, usize)>,
    /// Where they are bound.
    sites: HashMap<usize, SyntaxNode<'s>>,
}

impl<'s> Locals<'s> {
    /// Binds `name` for the uses from the offset `from` on (a `let` binds
    /// after its own value), with its value if one is known and none is yet.
    pub fn bind(&mut self, name: SyntaxNode<'s>, declared: Option<Chain>, from: usize) {
        self.sites.insert(name.start_byte(), name);
        let slot = self.names.entry(name.text()).or_insert((None, from));
        if slot.0.is_none() {
            slot.0 = declared;
        }
        slot.1 = slot.1.min(from);
    }

    /// Binds a name that is not spelled where it is bound, unless one that is
    /// has it.
    pub fn bind_implicit(&mut self, name: &'s str, value: Chain) {
        self.names.entry(name).or_insert((Some(value), 0));
    }

    /// Takes back what binds `name`, which is declared to be another's.
    pub fn unbind(&mut self, name: &str) {
        self.names.remove(name);
    }

    /// Whether `name` is a local at `offset`.
    fn has(&self, name: &str, offset: usize) -> bool {
        self.names
            .get(name)
            .is_some_and(|(_, from)| *from <= offset || self.sites.contains_key(&offset))
    }
}

/// What the local `name` stands for at `offset`: its value, with a start that
/// names another local replaced by that one's. `None` when it is a local of no
/// known value, or when the locals lead into each other.
fn local_value(name: &str, locals: &Locals, offset: usize, depth: usize) -> Option<Chain> {
    let (declared, _) = locals.names.get(name).filter(|(_, from)| *from <= offset)?;
    let declared = declared.clone()?;
    let Start::Named(root) = &declared.start else {
        return Some(declared);
    };
    let root = root.split('.').next().unwrap_or_default();
    if !locals.has(root, offset) {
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
    if !locals.has(root, offset) {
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
/// value, and replaces a local by its value at the start of a chain. Lists
/// where a name is surely one of `locals`.
fn resolve_locals(
    found: &mut References,
    start: usize,
    locals: &Locals,
    scoping: &Scoping,
    functions: &[&str],
) {
    let mut extents: HashMap<&str, Vec<Range<usize>>> = HashMap::new();
    for (&offset, &site) in &locals.sites {
        if locals.names.contains_key(site.text())
            && let Some(extent) = scoping.extent(site, functions)
        {
            extents.entry(site.text()).or_default().push(extent);
            // `const { total } = cart` reads a member of that name.
            if !site.kind().starts_with("shorthand_") {
                found.locals.push(offset);
            }
        }
    }
    let uses = found.references.split_off(start);
    found.locals.extend(
        uses.iter()
            .filter(|reference| matches!(reference.qualifier, Qualifier::None))
            .filter(|reference| {
                extents.get(reference.name.as_str()).is_some_and(|extents| {
                    extents
                        .iter()
                        .any(|extent| extent.contains(&reference.offset))
                })
            })
            .map(|reference| reference.offset),
    );
    found
        .references
        .extend(uses.into_iter().filter_map(|mut reference| {
            let offset = reference.offset;
            match reference.qualifier {
                Qualifier::None => (!locals.has(&reference.name, offset)).then_some(reference),
                Qualifier::Path(_) => Some(reference),
                Qualifier::Chain(chain) => {
                    reference.qualifier = Qualifier::Chain(resolve_chain(chain, locals, offset)?);
                    Some(reference)
                }
            }
        }));
}

/// Whether the function is declared `async`.
pub fn is_async(function: SyntaxNode<'_>) -> bool {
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
pub fn returned_values<'t>(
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
pub struct ChainSyntax {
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
    /// The spelling of the module that a node loads (`require("m")`,
    /// `await import("m")`).
    pub loads: Option<for<'s> fn(SyntaxNode<'s>) -> Option<&'s str>>,
}

/// The value `node` stands for as a chain of members and calls. A loop down
/// to the start of the chain, not recursion: calls can be chained deeper than
/// a worker thread's stack has room for.
pub fn chain(node: SyntaxNode<'_>, syntax: &ChainSyntax) -> Option<Chain> {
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
        if let Some(module) = syntax.loads.and_then(|loads| loads(node)) {
            break Start::Module(module.to_owned());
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
pub fn unwrap_generic<'t>(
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
pub fn directory_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(directory, _)| directory)
}

pub fn join(directory: &str, name: &str) -> String {
    match (directory.is_empty(), name.is_empty()) {
        (true, _) => name.to_owned(),
        (false, true) => directory.to_owned(),
        (false, false) => format!("{directory}/{name}"),
    }
}

/// The path that `spec` (`./a`, `../b/c`) names from `directory`; `None` when
/// it leaves the tree.
pub fn relative(directory: &str, spec: &str) -> Option<String> {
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
pub fn dotted_path(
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

pub fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// `directory` and each directory above it, ending with the root `""`.
pub fn ancestors(directory: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(directory), |directory| {
        (!directory.is_empty()).then(|| directory_of(directory))
    })
}

/// What a node is to its parent: the parent's kind and the field it fills.
#[derive(Clone, Copy, Default)]
pub struct Slot<'tree> {
    /// The parent's kind, not a node.
    pub parent: &'tree str,
    pub field: Option<&'tree str>,
}

/// What a node of a walk of the tree holds: the node and what the walk knows
/// of where it is.
pub type Visit<'s, Context> = (SyntaxNode<'s>, Context);

/// Walks the tree below `root` in document order: `walk` takes in one node and
/// pushes the children to walk next, with where each is. Once all below a node
/// of `functions` is walked, the uses found there are resolved against the
/// names `bind` collects for it, which hold as `scoping` says, and so is what
/// `returned` lists for it.
///
/// A loop with a stack of its own, not recursion: a chain of operators nests
/// deeper than a worker thread's stack has room for.
pub fn walk_scoped<'s, Context: Clone>(
    root: Visit<'s, Context>,
    found: &mut References,
    functions: &[&str],
    scoping: &Scoping,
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
                let mut locals = Locals::default();
                bind(visit, &mut locals);
                resolve_locals(found, start, &locals, scoping, functions);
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
    found
        .references
        .retain(|reference| reference.used_as != UsedAs::Value);
    found.locals.sort_unstable();
    found.locals.dedup();
}

#[cfg(test)]
mod tests {
    use super::{Chain, Qualifier, References, Step};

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
}
