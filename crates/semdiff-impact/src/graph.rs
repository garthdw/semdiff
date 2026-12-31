//! The impact graph of a working tree: entities from our extraction, and an
//! edge from an entity to each entity its own source (without its children's)
//! uses. A use is resolved through what the file declares (its owner's
//! members, its imports, its own symbols), never by a bare name across the
//! tree: an unresolved use is no edge.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::ops::{Deref, Range};
use std::path::Path;

use anyhow::Result;

use crate::analysis::{Analysed, analyse};
use crate::analysis_cache::analyse_cached;
use crate::completeness::Words;
use crate::source_tree::SourceTree;
use semdiff_core::Languages;
use semdiff_core::parallel::map_in_parallel;
use semdiff_lang_api::extract::Entity;
use semdiff_lang_api::{
    Anchor, Chain, Export, FileIndex, GraphLanguage, GraphRules, Implements, Import, Name, Names,
    Qualifier, ReadFile, Reference, Returned, Start, Step, TypeElement, UsedAs, signature_key,
};
use semdiff_lang_api::{FastMap, FastSet};

/// The most entities `Graph::impact_bounded` returns.
const IMPACT_CAP: usize = 10_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub file: String,
    pub start_line: usize,
    pub end_line: usize,
    pub receiver: Option<String>,
    /// Index into `Graph::entities`: the entity it is declared in.
    pub parent: Option<usize>,
    /// Index into `Graph::entities`: the entity it is a member of. That is
    /// `parent`, or for a method declared apart from its type (Go) the type of
    /// its package.
    pub owner: Option<usize>,
    pub is_test: bool,
    /// A member declared without a body (an interface's), whose mentions
    /// declare it and are no calls.
    pub declared_only: bool,
    /// Made by the graph for a member that is no entity of the extraction.
    pub is_spec: bool,
}

/// Where a file uses a name that is known to be no other entity's of that
/// name, by sorted byte offset.
#[derive(Default)]
struct KnownNames {
    /// A local, bound or used.
    locals: Vec<usize>,
    /// An entity the name alone leads to.
    entities: Vec<usize>,
    /// See `GraphRules::owner_kinds`.
    owner_kinds: &'static [&'static str],
    /// See `GraphRules::scope_kinds`.
    scope_kinds: &'static [&'static str],
}

pub struct Graph {
    /// By file, then in document order.
    nodes: Vec<Node>,
    by_id: HashMap<String, usize>,
    /// Where each file's entities are among `nodes`.
    files: HashMap<String, Range<usize>>,
    /// Indices of the entities that use the entity, by the entity's index.
    dependents: Vec<Vec<usize>>,
    /// The members of supertypes that dispatch to the entity, sorted, by its
    /// index: the callers of those reach it too. Not among `dependents`, as
    /// dispatching to it is no use of it.
    dispatchers: Vec<Vec<usize>>,
    /// The dependents that call the entity through a lexical `super` only,
    /// sorted, by its index: such a call names the entity statically and
    /// reaches none of its overrides.
    statics: Vec<Vec<usize>>,
    /// The entities that call their own name on their own receiver, sorted:
    /// as a supertype member, one calls the overrides it dispatches to. Its
    /// callers through `super` still reach none of them, since the receiver
    /// is theirs.
    recursive: Vec<usize>,
    /// What is known of the names in each file.
    known_names: HashMap<String, KnownNames>,
    tree_reads: BTreeMap<String, Option<u64>>,
}

/// The edges between entities, by entity index, as `Graph` keeps them.
struct Edges {
    dependents: Vec<Vec<usize>>,
    dispatchers: Vec<Vec<usize>>,
    statics: Vec<Vec<usize>>,
    recursive: Vec<usize>,
    /// See `KnownNames::entities`, by file.
    known: Vec<(String, Vec<usize>)>,
}

/// A name that a file offers without declaring it.
struct Offered {
    /// Of what says so in the file.
    offset: usize,
    export: Export,
    /// The entity that stands for it, if any.
    holder: Option<usize>,
}

/// What a file contributes, until every file's entities are known.
struct Parsed {
    path: String,
    language: GraphLanguage,
    imports: Vec<Import>,
    /// The modules whose names the file takes all of, each with the range
    /// it holds in.
    globs: Vec<(String, Option<Range<usize>>)>,
    /// See `References::module_files`.
    module_files: Vec<(String, String)>,
    exports: Vec<Offered>,
    includes: Vec<String>,
    /// See `References::forward_declared`.
    forward_declared: Vec<String>,
    declared_name: Option<String>,
    /// Its entities among the graph's.
    range: Range<usize>,
    extents: Extents,
    references: Vec<Reference<Name>>,
    /// See `References::locals`.
    locals: Vec<usize>,
    /// The names of its references and of what its functions return.
    names: Names,
}

impl Graph {
    /// The graph of the working tree at `root`. See `SourceTree::sources` for
    /// the files it reads.
    pub fn build(languages: &Languages, root: &Path) -> Result<Self> {
        let tree = SourceTree::Worktree(root.to_path_buf());
        Ok(Self::of_tree(&tree, &languages.in_root(root))?.0)
    }

    /// The graph of `tree`, with the sources it read and the words of each.
    pub(crate) fn of_tree(
        tree: &SourceTree,
        languages: &Languages,
    ) -> Result<(Self, BTreeMap<String, String>, Vec<Words>)> {
        let sources = tree.sources(languages)?;
        let (analysed, words) = analyse_cached(tree.root(), &sources, &tree.test_dirs(), languages)
            .into_iter()
            .map(|facts| (facts.analysed, facts.words))
            .unzip();
        let graph = Self::from_analysed(&sources, analysed, Some(tree), languages);
        Ok((graph, sources, words))
    }

    /// The graph of files given as path and text, their languages by
    /// extension; `test_dirs` are directory names that mark a path as a test
    /// path.
    pub fn from_sources(
        languages: &Languages,
        sources: &BTreeMap<String, String>,
        test_dirs: &[String],
    ) -> Self {
        let items: Vec<_> = sources.iter().collect();
        let analysed = map_in_parallel(&items, |(path, source)| {
            analyse(path, source, test_dirs, languages)
        });
        Self::from_analysed(sources, analysed, None, languages)
    }

    /// The graph of `sources` from what `analyse` found in each, in order;
    /// `tree` is where they come from, if anywhere.
    pub(crate) fn from_analysed(
        sources: &BTreeMap<String, String>,
        analysed: Vec<Option<Analysed>>,
        tree: Option<&SourceTree>,
        languages: &Languages,
    ) -> Self {
        let mut nodes = Vec::new();
        let mut parsed = Vec::new();
        let mut types = Types::default();
        for (path, language, analysed) in
            sources
                .iter()
                .zip(analysed)
                .filter_map(|((path, source), analysed)| {
                    Some((path, languages.for_file(path, source)?.graph()?, analysed?))
                })
        {
            let Analysed {
                entities,
                tests,
                declared,
                names,
                found,
                declared_name,
                spec_lines,
            } = analysed;
            let first = nodes.len();
            for ((entity, is_test), declared_only) in entities.iter().zip(tests).zip(declared) {
                nodes.push(Node {
                    id: entity.id.clone(),
                    kind: entity.kind.clone(),
                    name: entity.name.clone(),
                    file: (*path).clone(),
                    start_line: entity.span.start_line,
                    end_line: entity.span.end_line,
                    receiver: entity.receiver.clone(),
                    parent: entity.parent.map(|parent| first + parent),
                    owner: entity.parent.map(|parent| first + parent),
                    is_test,
                    declared_only,
                    is_spec: false,
                });
            }
            let extents = Extents::new(&entities, first);
            let at = |offset: usize| extents.holder(offset);
            for (spec, (start_line, end_line)) in found.specs.into_iter().zip(spec_lines) {
                let Some(owner) = at(spec.offset) else {
                    continue;
                };
                let Some(holder) = nodes.get(owner) else {
                    continue;
                };
                let id = format!("{}::{}", holder.id, spec.name);
                nodes.push(Node {
                    id,
                    kind: "method".to_owned(),
                    name: spec.name,
                    file: (*path).clone(),
                    start_line,
                    end_line,
                    receiver: None,
                    parent: Some(owner),
                    owner: Some(owner),
                    is_test: false,
                    declared_only: true,
                    is_spec: true,
                });
                if let Some(returns) = spec.returns {
                    types.returns.insert(nodes.len() - 1, returns);
                }
            }
            types.owners.extend(
                found
                    .owner_types
                    .into_iter()
                    .filter_map(|(offset, path)| Some((at(offset)?, (offset, path)))),
            );
            types.returned.extend(
                found
                    .returned
                    .into_iter()
                    .filter_map(|(offset, values)| Some((at(offset)?, values))),
            );
            types.returns.extend(
                found
                    .returns
                    .into_iter()
                    .filter_map(|(offset, name)| Some((at(offset)?, name))),
            );
            types
                .promised
                .extend(found.promised.into_iter().filter_map(at));
            types.holds.extend(
                found
                    .value_types
                    .into_iter()
                    .filter_map(|(offset, name)| Some((at(offset)?, name))),
            );
            types
                .fields
                .extend(found.fields.into_iter().filter_map(|field| {
                    Some(FieldDecl {
                        owner: at(field.offset)?,
                        offset: field.offset,
                        name: field.name,
                        declared: field.declared,
                    })
                }));
            types.implements.extend(
                found
                    .implements
                    .into_iter()
                    .filter_map(|implements| Some((at(implements.offset)?, implements))),
            );
            types
                .interfaces
                .extend(found.interfaces.into_iter().filter_map(at));
            types.underlying.extend(
                found
                    .underlying
                    .into_iter()
                    .filter_map(|(offset, spelled)| Some((at(offset)?, spelled))),
            );
            types.type_elements.extend(
                found
                    .type_elements
                    .into_iter()
                    .filter_map(|element| Some((at(element.offset)?, element))),
            );
            types.defined_apart.extend(
                found
                    .defined_apart
                    .into_iter()
                    .filter_map(|(offset, path)| Some((at(offset)?, path))),
            );
            types
                .prototypes
                .extend(found.prototypes.into_iter().filter_map(at));
            types
                .file_local
                .extend(found.file_local.into_iter().filter_map(at));
            for (offset, name) in found.also_named {
                if let Some(entity) = at(offset) {
                    types.also_named.entry(entity).or_default().push(name);
                }
            }
            parsed.push(Parsed {
                path: (*path).clone(),
                language,
                imports: found.imports,
                globs: found.globs,
                module_files: found.module_files,
                exports: found
                    .exports
                    .into_iter()
                    .map(|(offset, export)| {
                        let holder = match &export {
                            Export::Alias {
                                offset: Some(offset),
                                ..
                            } => at(*offset),
                            _ => None,
                        };
                        Offered {
                            offset,
                            export,
                            holder,
                        }
                    })
                    .collect(),
                includes: found.includes,
                forward_declared: found.forward_declared,
                declared_name,
                range: first..nodes.len(),
                extents,
                references: found.references,
                locals: found.locals,
                names,
            });
        }
        let mut files = FileIndex::new(
            sources.iter().filter_map(|(path, text)| {
                Some((path.as_str(), languages.parse_manifest(path, text)?))
            }),
            parsed
                .iter()
                .map(|file| (file.path.as_str(), file.language.scope_of(&file.path))),
            sources,
            tree.map(|tree| tree as &dyn ReadFile),
        );
        for file in &parsed {
            files.name_modules(&file.path, &file.module_files);
        }
        let keys = keys(&nodes, &parsed, &types.owners);
        let resolver = Resolver::new(&nodes, &parsed, &keys, &types, &files);
        let Edges {
            dependents,
            dispatchers,
            statics,
            recursive,
            known,
        } = resolver.dependents(&parsed);
        let mut known: HashMap<String, Vec<usize>> = known.into_iter().collect();
        let owners: Vec<_> = (0..nodes.len())
            .map(|index| resolver.owner(index))
            .collect();
        for (node, owner) in nodes.iter_mut().zip(owners) {
            node.owner = owner;
        }
        let tree_reads = files.into_tree_reads();
        let known_names = parsed
            .iter_mut()
            .map(|file| {
                let names = KnownNames {
                    locals: std::mem::take(&mut file.locals),
                    entities: known.remove(&file.path).unwrap_or_default(),
                    owner_kinds: file.language.rules().owner_kinds,
                    scope_kinds: file.language.rules().scope_kinds,
                };
                (file.path.clone(), names)
            })
            .collect();
        let files = parsed
            .into_iter()
            .map(|file| (file.path, file.range))
            .collect();
        let mut by_id = HashMap::new();
        for (index, node) in nodes.iter().enumerate() {
            by_id.entry(node.id.clone()).or_insert(index);
        }
        Self {
            nodes,
            by_id,
            files,
            dependents,
            dispatchers,
            statics,
            recursive,
            known_names,
            tree_reads,
        }
    }

    /// The files besides the sources that the graph read from its tree
    /// (a config a manifest extends), each with the hash of its bytes,
    /// `None` when there was none to read.
    pub(crate) fn tree_reads(&self) -> &BTreeMap<String, Option<u64>> {
        &self.tree_reads
    }

    /// Every entity, by file then in document order.
    pub fn entities(&self) -> &[Node] {
        &self.nodes
    }

    /// The entities of `file`, in document order.
    pub fn file_entities(&self, file: &str) -> &[Node] {
        self.files
            .get(file)
            .and_then(|range| self.nodes.get(range.clone()))
            .unwrap_or_default()
    }

    pub fn entity(&self, id: &str) -> Option<&Node> {
        self.nodes.get(*self.by_id.get(id)?)
    }

    /// Whether the name at `offset` of `file` is known to be a local's, or of
    /// an entity it alone leads to: no use of `node`, unless that is one of
    /// its dependents.
    pub(crate) fn is_known_elsewhere(&self, node: &Node, file: &str, offset: usize) -> bool {
        let Some(known) = self.known_names.get(file) else {
            return false;
        };
        // The uses of an entity declared in a function look like a local's.
        let can_be_local = node.file == file
            && self.parent(node).is_some_and(|parent| {
                let kind = parent.kind.as_str();
                !known.owner_kinds.contains(&kind) && !known.scope_kinds.contains(&kind)
            });
        known.entities.binary_search(&offset).is_ok()
            || !can_be_local && known.locals.binary_search(&offset).is_ok()
    }

    pub fn parent(&self, node: &Node) -> Option<&Node> {
        self.nodes.get(node.owner?)
    }

    /// The entities that use `id` directly.
    pub fn dependents(&self, id: &str) -> Vec<&Node> {
        let Some(&index) = self.by_id.get(id) else {
            return Vec::new();
        };
        self.dependents_of(index)
            .filter_map(|dependent| self.nodes.get(dependent))
            .collect()
    }

    /// The entities other than `id` that call it: those that use it
    /// directly, and those that use a member of a supertype that dispatches
    /// to it, at any level, but not through a lexical `super`. A supertype
    /// member is no caller for dispatching alone, only when it calls itself.
    pub fn callers(&self, id: &str) -> Vec<&Node> {
        let Some(&index) = self.by_id.get(id) else {
            return Vec::new();
        };
        let mut callers: BTreeSet<usize> = self.dependents_of(index).collect();
        let mut sources = HashSet::from([index]);
        let mut pending = vec![index];
        while let Some(source) = pending.pop() {
            for dispatcher in self.dispatchers_of(source) {
                if sources.insert(dispatcher) {
                    pending.push(dispatcher);
                    if self.calls_itself(dispatcher) {
                        callers.insert(dispatcher);
                    }
                    let statics = self.statics_of(dispatcher);
                    callers.extend(
                        self.dependents_of(dispatcher)
                            .filter(|caller| statics.binary_search(caller).is_err()),
                    );
                }
            }
        }
        callers.remove(&index);
        callers
            .into_iter()
            .filter_map(|caller| self.nodes.get(caller))
            .collect()
    }

    /// Each entity with one that uses it directly, or that is a member of a
    /// supertype and dispatches to it.
    pub(crate) fn edges(&self) -> impl Iterator<Item = (&Node, &Node)> {
        self.nodes
            .iter()
            .enumerate()
            .flat_map(move |(index, node)| {
                self.dependents_of(index)
                    .chain(self.dispatchers_of(index))
                    .filter_map(move |user| Some((node, self.nodes.get(user)?)))
            })
    }

    fn dependents_of(&self, index: usize) -> impl Iterator<Item = usize> {
        self.dependents.get(index).into_iter().flatten().copied()
    }

    fn dispatchers_of(&self, index: usize) -> impl Iterator<Item = usize> {
        self.dispatchers.get(index).into_iter().flatten().copied()
    }

    fn calls_itself(&self, index: usize) -> bool {
        self.recursive.binary_search(&index).is_ok()
    }

    fn statics_of(&self, index: usize) -> &[usize] {
        self.statics.get(index).map_or(&[], Vec::as_slice)
    }

    /// The entities that use `id` directly or through others up to `depth`
    /// steps (0 is unlimited), breadth first, each with its depth.
    pub fn impact_bounded(&self, id: &str, depth: usize) -> Vec<(&Node, usize)> {
        let Some(&start) = self.by_id.get(id) else {
            return Vec::new();
        };
        // Each entity seen, with whether every path to it so far ends in a
        // dispatch from a supertype member, whose callers through `super`
        // reach none of the overrides, so they are followed only once
        // another path reaches it.
        let mut seen = HashMap::from([(start, false)]);
        // Each entity to follow, with the depth of its dependents.
        let mut queue = VecDeque::from([(start, 1, false)]);
        let mut reached = Vec::new();
        while let Some((current, dependent_depth, dispatched)) = queue.pop_front() {
            if depth > 0 && dependent_depth > depth {
                continue;
            }
            let skipped = if dispatched {
                self.statics_of(current)
            } else {
                &[]
            };
            let dependents = self
                .dependents_of(current)
                .filter(|dependent| skipped.binary_search(dependent).is_err())
                .map(|dependent| (dependent, false));
            let dispatchers = self
                .dispatchers_of(current)
                .map(|dispatcher| (dispatcher, true));
            // Dispatchers first: one that also uses `current` passes its
            // dependents on at this depth before the use queues it deeper.
            for (next, by_dispatch) in dispatchers.chain(dependents) {
                let Some(node) = self.nodes.get(next) else {
                    continue;
                };
                // A dispatcher, like a declaration without a body, only passes
                // its dependents on: they call `current` through it, as
                // directly as its own dependents do.
                let next_depth = if by_dispatch || node.declared_only {
                    dependent_depth
                } else {
                    dependent_depth + 1
                };
                let revisit = match seen.get(&next) {
                    None => false,
                    Some(&true) if !by_dispatch => true,
                    Some(_) => continue,
                };
                seen.insert(next, by_dispatch);
                // A dispatcher calls `current` itself only when it calls its
                // own name on its own receiver; then it is reported on the
                // dispatch that first reaches it.
                let calls = !node.declared_only
                    && match (by_dispatch, revisit) {
                        (true, _) => self.calls_itself(next),
                        (false, true) => !self.calls_itself(next),
                        (false, false) => true,
                    };
                if calls {
                    reached.push((node, dependent_depth));
                }
                // What passes its dependents on at this depth goes first, so
                // the queue stays in depth order and each entity is reached
                // at its shortest depth.
                if next_depth == dependent_depth {
                    queue.push_front((next, next_depth, by_dispatch));
                } else {
                    queue.push_back((next, next_depth, by_dispatch));
                }
            }
            if reached.len() >= IMPACT_CAP {
                reached.truncate(IMPACT_CAP);
                break;
            }
        }
        reached
    }
}

/// Where a file's entities lie, in document order.
struct Extents {
    /// The graph index of the first.
    first: usize,
    spans: Vec<Range<usize>>,
    /// The entity each entity sits in by its span. Not `Entity::parent`: a
    /// method of a table or a Go type has none, though it can sit in a
    /// function.
    enclosing: Vec<Option<usize>>,
}

impl Extents {
    fn new(entities: &[Entity], first: usize) -> Self {
        let spans: Vec<_> = entities
            .iter()
            .map(|entity| entity.span.start_byte..entity.span.end_byte)
            .collect();
        let mut open: Vec<usize> = Vec::new();
        let enclosing = spans
            .iter()
            .enumerate()
            .map(|(index, span)| {
                while open
                    .last()
                    .and_then(|&last| spans.get(last))
                    .is_some_and(|outer| outer.end <= span.start)
                {
                    open.pop();
                }
                let parent = open.last().copied();
                open.push(index);
                parent
            })
            .collect();
        Self {
            first,
            spans,
            enclosing,
        }
    }

    /// The graph index of the innermost entity whose source holds `offset`.
    /// The last one starting at or before the offset either holds it or sits
    /// in one that does.
    fn holder(&self, offset: usize) -> Option<usize> {
        let mut candidate = self
            .spans
            .partition_point(|span| span.start <= offset)
            .checked_sub(1)?;
        loop {
            if offset < self.spans.get(candidate)?.end {
                return Some(self.first + candidate);
            }
            candidate = (*self.enclosing.get(candidate)?)?;
        }
    }
}

/// How a qualifier spells an owner, per entity.
struct Keys {
    /// The owner a function declared apart from it is a member of (Go).
    receiver: Vec<Option<String>>,
    /// The entity as an owner, when its kind holds members.
    owner: Vec<Option<String>>,
}

/// `owner_types` spell an owner, by entity, where its name does not.
fn keys(nodes: &[Node], parsed: &[Parsed], owner_types: &FastMap<usize, (usize, String)>) -> Keys {
    let mut keys = Keys {
        receiver: vec![None; nodes.len()],
        owner: vec![None; nodes.len()],
    };
    fn spelled<'n>(
        owner_types: &'n FastMap<usize, (usize, String)>,
        index: usize,
        node: &'n Node,
    ) -> &'n str {
        match owner_types.get(&index) {
            Some((_, path)) => path.rsplit('.').next().unwrap_or(path),
            None => &node.name,
        }
    }
    for file in parsed {
        let kinds = file.language.rules().owner_kinds;
        for index in file.range.clone() {
            let Some(node) = nodes.get(index) else {
                continue;
            };
            // The entity itself, then the owners holding it.
            let mut path = vec![spelled(owner_types, index, node)];
            let mut at = node.parent;
            while let Some((holder, entity)) = at
                .and_then(|at| Some((at, nodes.get(at)?)))
                .filter(|(_, entity)| kinds.contains(&entity.kind.as_str()))
            {
                path.push(spelled(owner_types, holder, entity));
                at = entity.parent;
            }
            path.reverse();
            if let Some(key) = keys.owner.get_mut(index) {
                *key = Some(file.language.owner_key(&path));
            }
            if let (Some(receiver), Some(key)) = (&node.receiver, keys.receiver.get_mut(index)) {
                *key = Some(file.language.owner_key(&[receiver.as_str()]));
            }
        }
    }
    keys
}

/// Chunks of files per parallel resolution, of about as many references
/// each: enough to balance the workers, few enough for each chunk's memo to
/// keep hitting.
const RESOLVE_CHUNKS: usize = 32;

/// What resolving has found out so far, kept by one chunk of references.
#[derive(Default)]
struct Memo<'a> {
    /// What a step leads to, by holder and step.
    steps: FastMap<(Holder<'a>, Step<&'a str>), Vec<Holder<'a>>>,
    /// The functions a callee path names, by entity it is called from.
    callees: FastMap<(usize, &'a str, usize), Vec<usize>>,
    /// What the `return`s of a function that declares no type agree on.
    inferred: FastMap<usize, Vec<Holder<'a>>>,
    /// The module a spelling loads, by file, scope and spelling.
    loaded: FastMap<(&'a str, Scope<'a>, &'a str), Option<Scope<'a>>>,
    /// What the file last asked about sees.
    seen: Option<(&'a str, Seen<'a>)>,
}

/// What a file sees in a language where that is what it includes.
#[derive(Default)]
struct Seen<'a> {
    files: HashSet<&'a str>,
    /// The types those files only say exist.
    forward_declared: HashSet<&'a str>,
}

/// One worker's resolving: the resolver and what it has found out so far.
struct Session<'resolver, 'a> {
    resolver: &'resolver Resolver<'a>,
    memo: Memo<'a>,
}

impl<'resolver, 'a> Session<'resolver, 'a> {
    fn new(resolver: &'resolver Resolver<'a>) -> Self {
        Self {
            resolver,
            memo: Memo::default(),
        }
    }
}

/// What a reference can name: the members of an owner, the file's imports
/// and the symbols of the file's scope.
struct Resolver<'a> {
    nodes: &'a [Node],
    index: &'a FileIndex<'a>,
    files: FastMap<&'a str, FileState<'a>>,
    /// The files that include each file.
    includers: FastMap<&'a str, Vec<&'a str>>,
    /// The entity each entity is declared in, or is a member of when it is
    /// defined apart from its type.
    parents: Vec<Option<usize>>,
    /// The scope each entity is declared in.
    scopes: Vec<Scope<'a>>,
    /// The scope that an entity of `GraphRules::scope_kinds` is, where the
    /// file holds what is in it.
    inline: FastMap<usize, Scope<'a>>,
    /// The scope around each inline one and around that of each file which
    /// another declares as a module, with the entity that declares it.
    outer: FastMap<Scope<'a>, (Scope<'a>, usize)>,
    keys: &'a Keys,
    types: &'a Types,
    /// Entities directly in a scope and of no receiver that declare their
    /// name, by scope and name.
    top_level: FastMap<(Scope<'a>, &'a str), Vec<usize>>,
    /// Entities of no parent that are stored in a table, by scope and name.
    by_receiver: FastMap<(Scope<'a>, &'a str), Vec<usize>>,
    /// By scope, owner key and name.
    members: FastMap<(Scope<'a>, &'a str, &'a str), Vec<usize>>,
    /// The fields of a type, by scope, owner key and name (empty for an
    /// embedded type, whose members the type takes on).
    fields: FastMap<(Scope<'a>, &'a str, &'a str), Vec<&'a FieldDecl>>,
    /// Entities of a parent and no receiver, by parent and name.
    children: FastMap<(usize, &'a str), Vec<usize>>,
    /// The scope and name a scope offers a name as, by scope and name.
    aliases: FastMap<(Scope<'a>, &'a str), Vec<(Scope<'a>, &'a str)>>,
    /// The aliases that an entity of that name declares (`type Desk = Table`):
    /// a use is one of the entity, not of what it stands for.
    declared_aliases: FastSet<(Scope<'a>, &'a str)>,
    /// The names in `namespaces` and `aliases`, once the exports are known: no
    /// other can lead to a module, whichever modules offer it.
    module_names: Option<FastSet<&'a str>>,
    /// The modules a scope offers under a name.
    namespaces: FastMap<(Scope<'a>, &'a str), Scope<'a>>,
    /// The scope and name of the declaration whose members a scope offers as
    /// its own.
    module_members: FastMap<Scope<'a>, (Scope<'a>, &'a str)>,
    /// The scopes whose names a scope offers whole.
    stars: FastMap<Scope<'a>, Vec<(Scope<'a>, GraphLanguage)>>,
    /// The entities that stand for an alias, with what it names.
    alias_entities: Vec<(usize, (Scope<'a>, &'a str))>,
    /// Each subtype entity with an entity its supertype path names.
    supertypes: Vec<(usize, usize)>,
    /// The types declared as interfaces.
    interface_types: HashSet<Holder<'a>>,
    /// The supertypes whose members a type has, nearest first, in tiers
    /// whose types do not hide each other's members: one tier per supertype
    /// in method resolution order, then one per depth of the types it embeds.
    inherited: Tiers<'a>,
    /// The scope and name of the type an owner declares members of, by
    /// owner, where the type is declared in the tree: a Rust impl may be in
    /// another module than its type.
    owner_types: FastMap<usize, (Scope<'a>, &'a str)>,
    /// The types that embed, directly or through what they embed, a type
    /// the tree does not declare: what members they have is unknown.
    embeds_outside: HashSet<Holder<'a>>,
}

/// Supertypes by type.
type Lineages<'a> = FastMap<Holder<'a>, Vec<Holder<'a>>>;

/// Supertypes by type, in tiers whose types do not hide each other's members.
type Tiers<'a> = FastMap<Holder<'a>, Vec<Vec<Holder<'a>>>>;

/// The supertypes of `holder` in C3 method resolution order (Python's: a
/// base before the bases they share), given each type's direct `bases`. A
/// cycle or an order C3 cannot settle still lists every supertype once.
fn linearise<'a>(
    holder: &Holder<'a>,
    bases: &Lineages<'a>,
    done: &mut Lineages<'a>,
    visiting: &mut HashSet<Holder<'a>>,
) -> Vec<Holder<'a>> {
    if let Some(known) = done.get(holder) {
        return known.clone();
    }
    let Some(direct) = bases.get(holder) else {
        return Vec::new();
    };
    if !visiting.insert(holder.clone()) {
        return Vec::new();
    }
    let mut sequences: Vec<VecDeque<Holder<'a>>> = direct
        .iter()
        .map(|base| {
            let mut sequence = VecDeque::from([base.clone()]);
            sequence.extend(linearise(base, bases, done, visiting));
            sequence
        })
        .collect();
    sequences.push(direct.iter().cloned().collect());
    let mut order: Vec<Holder<'a>> = Vec::new();
    loop {
        sequences.retain(|sequence| !sequence.is_empty());
        let in_a_tail = |candidate: &Holder<'a>| {
            sequences
                .iter()
                .any(|sequence| sequence.iter().skip(1).any(|other| other == candidate))
        };
        let next = sequences
            .iter()
            .filter_map(VecDeque::front)
            .find(|head| !in_a_tail(head))
            .or_else(|| sequences.first().and_then(VecDeque::front))
            .cloned();
        let Some(next) = next else {
            break;
        };
        for sequence in &mut sequences {
            sequence.retain(|other| *other != next);
        }
        if next != *holder {
            order.push(next);
        }
    }
    visiting.remove(holder);
    done.insert(holder.clone(), order.clone());
    order
}

/// The types the files declare.
#[derive(Default)]
struct Types {
    /// The type each function returns.
    returns: HashMap<usize, String>,
    /// The functions whose call is a promise or a future of what they return.
    promised: HashSet<usize>,
    /// What each `return` of a function that declares no type hands back, by
    /// offset.
    returned: HashMap<usize, Returned<Name>>,
    /// The type each variable holds.
    holds: HashMap<usize, String>,
    fields: Vec<FieldDecl>,
    /// Entities that are subtypes of the type a path spells.
    implements: Vec<(usize, Implements)>,
    /// The type, as a path, whose members an owner declares where its name
    /// does not spell it, with an offset in the owner.
    owners: FastMap<usize, (usize, String)>,
    /// The entities that are interfaces.
    interfaces: HashSet<usize>,
    /// The type, as a path, each other type entity is defined as.
    underlying: HashMap<usize, String>,
    /// The type elements, by the interface each is in.
    type_elements: Vec<(usize, TypeElement)>,
    /// Entities declared outside of the type, as a path, they are members of.
    defined_apart: BTreeMap<usize, String>,
    /// The functions and variables defined by another entity.
    prototypes: HashSet<usize>,
    /// The entities no other file can declare and use.
    file_local: HashSet<usize>,
    /// Other names for an entity, where it is declared.
    also_named: HashMap<usize, Vec<String>>,
}

impl Types {
    fn other_names(&self, entity: usize) -> impl Iterator<Item = &str> {
        self.also_named
            .get(&entity)
            .into_iter()
            .flatten()
            .map(String::as_str)
    }
}

/// The types a type element of a Go constraint admits.
struct Admitted<'a> {
    /// The types its terms name.
    named: Vec<Holder<'a>>,
    /// The element, whose `~T` terms admit each type defined as `T`.
    element: &'a TypeElement,
}

impl Admitted<'_> {
    fn admits(&self, holder: &Holder, defined_as: Option<&str>) -> bool {
        self.named.contains(holder)
            || defined_as.is_some_and(|spelled| {
                // `int[][]` is `int` two slices deep.
                let element = spelled.trim_end_matches("[]");
                let depth = (spelled.len() - element.len()) / "[]".len();
                self.element
                    .approximations
                    .iter()
                    .any(|approximated| approximated == spelled)
                    || (!element.is_empty()
                        && self
                            .element
                            .parameter_slices
                            .iter()
                            .any(|&slices| slices <= depth))
            })
    }
}

/// A field of a type, or the type it embeds when `name` is `None`.
struct FieldDecl {
    owner: usize,
    offset: usize,
    name: Option<String>,
    declared: String,
}

/// What a value belongs to: a type, by scope and owner key, a module, by
/// scope, and whether it offers its functions by receiver, or a promise or a
/// future, which offers none of its value's members until awaited, or the
/// `super` of a type, which offers what the type inherits but not its own,
/// from the tiers of its lineage after the number it skips.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Holder<'a> {
    Type(Scope<'a>, Cow<'a, str>),
    Module(Scope<'a>, bool),
    Promise(Box<Holder<'a>>),
    Super(Box<Holder<'a>>, usize),
}

/// What a path of names leads to.
enum PathTarget<'a, 'p> {
    Module(Scope<'a>),
    /// What `scope` declares as `name`, then the `rest` of the path below it.
    Declared {
        scope: Scope<'a>,
        name: &'a str,
        rest: &'p str,
    },
    /// A path below the module `scope` that it declares nothing of.
    Spelled {
        scope: Scope<'a>,
        path: &'p str,
    },
}

impl<'a> PathTarget<'a, '_> {
    fn holder(self, by_receiver: bool) -> Holder<'a> {
        match self {
            Self::Module(scope) => Holder::Module(scope, by_receiver),
            Self::Declared {
                scope,
                name,
                rest: "",
            } => Holder::Type(scope, Cow::Borrowed(name)),
            Self::Declared { scope, name, rest } => {
                Holder::Type(scope, Cow::Owned(format!("{name}.{rest}")))
            }
            Self::Spelled { scope, path } => Holder::Type(scope, Cow::Owned(path.to_owned())),
        }
    }
}

/// The members and fields of a holder that have a name.
#[derive(Default)]
struct Hits<'a> {
    entities: Vec<usize>,
    fields: Vec<&'a FieldDecl>,
}

impl Hits<'_> {
    fn is_empty(&self) -> bool {
        self.entities.is_empty() && self.fields.is_empty()
    }
}

/// The owners a file names without their path, in a language of namespaces.
#[derive(Clone, Default)]
struct Opened<'a> {
    /// Those whose members it names so.
    owners: Vec<&'a str>,
    /// Those it gives another name, by that name.
    renamed: FastMap<&'a str, &'a str>,
}

struct FileState<'a> {
    language: GraphLanguage,
    scope: Scope<'a>,
    imports: FileImports<'a>,
    opened: Opened<'a>,
    names: &'a Names,
    /// The files it includes, of those in the tree.
    includes: Vec<&'a str>,
    forward_declared: &'a [String],
}

impl FileState<'_> {
    fn exports_by_receiver(&self) -> bool {
        self.language.rules().exports_by_receiver
    }

    fn has_namespaces(&self) -> bool {
        self.language.rules().namespace_kind.is_some()
    }

    /// Whether `node` only groups names: naming what is in it is no use of it.
    fn is_namespace(&self, node: &Node) -> bool {
        self.language.rules().namespace_kind == Some(node.kind.as_str())
    }

    /// The keys an entity of the file is kept under.
    fn names_of<'n>(&self, node: &'n Node) -> impl Iterator<Item = &'n str> {
        std::iter::once(node.name.as_str())
            .chain(self.language.names_in_uses(&node.kind, &node.name))
    }
}

/// What names are declared in and offered by.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope<'a> {
    /// A module, by the path of its file, or the files that share their names,
    /// as the `scope_of` of their language says.
    Files(&'a str),
    /// Entities of `GraphRules::scope_kinds` that share their names, by a
    /// number, which leaves the keys of the graph's maps small.
    Inline(usize),
}

impl Scope<'_> {
    /// The scope of what is in no file of the graph.
    const NONE: Self = Self::Files("");

    fn is_inline(self) -> bool {
        matches!(self, Self::Inline(_))
    }
}

impl Hash for Scope<'_> {
    /// Leaves out which kind it is, as the graph looks up scopes for each
    /// reference and the two are rarely alike.
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            Self::Files(path) => path.hash(state),
            Self::Inline(number) => number.hash(state),
        }
    }
}

/// A name that holds in a function or, without a range, in the whole of its
/// scope.
struct Scoped<'a, T> {
    scope: Scope<'a>,
    within: Option<Range<usize>>,
    value: T,
}

impl<T> Scoped<'_, T> {
    fn holds(&self, scope: Scope, offset: usize) -> bool {
        self.scope == scope
            && self
                .within
                .as_ref()
                .is_none_or(|within| within.contains(&offset))
    }

    /// How much of the file the entry holds in: a whole scope is the most.
    fn span(&self) -> usize {
        self.within
            .as_ref()
            .map_or(usize::MAX, ExactSizeIterator::len)
    }
}

/// What the names of a file are bound to.
type Imported<'a, T> = FastMap<&'a str, Vec<Scoped<'a, T>>>;

#[derive(Default)]
struct FileImports<'a> {
    /// Local name to the scope and name it was imported as.
    names: Imported<'a, (Scope<'a>, &'a str)>,
    /// Local name to the scope of the module.
    modules: Imported<'a, Scope<'a>>,
    /// Local names of what the file imports from outside of the tree, which
    /// hide what a glob brings in.
    outside: Imported<'a, ()>,
    /// Local names, once for each import that binds one to a name, a module or
    /// both.
    sources: Imported<'a, ()>,
    /// The scopes of the modules whose names the file takes all of.
    globs: Vec<Scoped<'a, Scope<'a>>>,
}

/// Binds `local` to `value` in a scope, or in a part of it only.
fn bind<'a, T>(
    names: &mut Imported<'a, T>,
    local: &'a str,
    (scope, within): (Scope<'a>, Option<Range<usize>>),
    value: T,
) {
    names.entry(local).or_default().push(Scoped {
        scope,
        within,
        value,
    });
}

/// What the whole of `scope` binds `local` to.
fn bound<T: Copy>(names: &Imported<T>, local: &str, scope: Scope) -> Option<T> {
    whole(names.get(local)?, scope).last()
}

/// The entry that holds at `offset` in `scope`, preferring the innermost
/// function and, among equals, the last one made.
fn pick<T: Copy>(entries: Option<&Vec<Scoped<T>>>, scope: Scope, offset: usize) -> Option<T> {
    let entries = entries?;
    entries
        .iter()
        .filter(|entry| entry.holds(scope, offset))
        .rev()
        .min_by_key(|entry| entry.span())
        .map(|entry| entry.value)
}

/// What holds in the whole of `scope`, not in a function of it only.
fn whole<T: Copy>(entries: &[Scoped<T>], scope: Scope) -> impl Iterator<Item = T> {
    entries
        .iter()
        .filter(move |entry| entry.scope == scope && entry.within.is_none())
        .map(|entry| entry.value)
}

impl<'a> FileImports<'a> {
    fn has_scoped(&self) -> bool {
        self.names
            .values()
            .flatten()
            .any(|entry| entry.within.is_some())
            || self
                .modules
                .values()
                .flatten()
                .any(|entry| entry.within.is_some())
            || self.globs.iter().any(|entry| entry.within.is_some())
    }

    fn name(&self, local: &str, scope: Scope, offset: usize) -> Option<(Scope<'a>, &'a str)> {
        pick(self.names.get(local), scope, offset)
    }

    /// Whether the whole of `scope` imports `local` from outside of the tree.
    fn is_outside(&self, local: &str, scope: Scope) -> bool {
        bound(&self.outside, local, scope).is_some()
    }

    /// The other modules whose names the whole of `scope` takes all of.
    fn whole_globs(&self, scope: Scope<'a>) -> impl Iterator<Item = Scope<'a>> {
        whole(&self.globs, scope).filter(move |&module| module != scope)
    }

    fn module(&self, local: &str, scope: Scope, offset: usize) -> Option<Scope<'a>> {
        pick(self.modules.get(local), scope, offset)
    }

    /// The modules whose names the file takes all of at `offset` in `scope`,
    /// innermost first: a glob in a function shadows one of the whole scope.
    fn globs(&self, scope: Scope, offset: usize) -> Vec<&Scoped<'a, Scope<'a>>> {
        let mut holding: Vec<_> = self
            .globs
            .iter()
            .filter(|entry| entry.holds(scope, offset))
            .collect();
        holding.sort_by_key(|entry| entry.span());
        holding
    }
}

/// What `map` keeps under the key of `name`, else under that of its
/// signature key.
fn by_name<'m, 'n, K: Eq + Hash>(
    map: &'m FastMap<K, Vec<usize>>,
    name: &'n str,
    key: impl Fn(&'n str) -> K,
) -> Option<&'m Vec<usize>> {
    map.get(&key(name))
        .or_else(|| map.get(&key(signature_key(name)?)))
}

fn add(found: &mut Vec<usize>, indices: Option<impl AsRef<[usize]>>) -> bool {
    let indices = indices.as_ref().map_or(&[][..], AsRef::as_ref);
    found.extend_from_slice(indices);
    !indices.is_empty()
}

/// The owners that a file of a language of namespaces opens or renames for
/// every file, by scope.
fn opened_everywhere<'a>(
    parsed: &'a [Parsed],
    index: &FileIndex<'a>,
) -> FastMap<Scope<'a>, Opened<'a>> {
    let mut opened: FastMap<Scope, Opened> = FastMap::default();
    for file in parsed
        .iter()
        .filter(|file| file.language.rules().namespace_kind.is_some())
    {
        let Some(scope) = index.get(&file.path).map(Scope::Files) else {
            continue;
        };
        let everywhere = opened.entry(scope).or_default();
        for offered in &file.exports {
            match &offered.export {
                Export::All { module } => everywhere.owners.push(module),
                Export::Alias {
                    name,
                    module: Some(module),
                    ..
                } => {
                    everywhere.renamed.insert(name, module);
                }
                _ => {}
            }
        }
    }
    opened
}

/// The owners `file` opens or renames, with those its project and
/// `everywhere` do.
fn opened_in<'a>(
    file: &'a Parsed,
    everywhere: Option<&Opened<'a>>,
    index: &'a FileIndex<'a>,
) -> Opened<'a> {
    let Some(everywhere) = everywhere else {
        return Opened::default();
    };
    let mut opened = everywhere.clone();
    opened
        .owners
        .splice(0..0, file.globs.iter().map(|(module, _)| module.as_str()));
    for owner in index
        .manifests_above(&file.path)
        .flat_map(|manifest| &manifest.opened)
    {
        match &owner.alias {
            Some(alias) => {
                opened.renamed.insert(alias, &owner.path);
            }
            None => opened.owners.push(&owner.path),
        }
    }
    opened.renamed.extend(
        file.imports
            .iter()
            .filter_map(|import| Some((import.local.as_deref()?, import.module.as_str()))),
    );
    opened
}

impl<'a> Resolver<'a> {
    fn new(
        nodes: &'a [Node],
        parsed: &'a [Parsed],
        keys: &'a Keys,
        types: &'a Types,
        index: &'a FileIndex<'a>,
    ) -> Self {
        let opened = opened_everywhere(parsed, index);
        let included = map_in_parallel(parsed, |file| {
            file.includes
                .iter()
                .filter_map(|spelled| index.find_file(&file.path, std::slice::from_ref(spelled)))
                .collect::<Vec<_>>()
        });
        let mut includers: FastMap<&str, Vec<&str>> = FastMap::default();
        for (file, included) in parsed.iter().zip(&included) {
            for included in included {
                includers.entry(included).or_default().push(&file.path);
            }
        }
        let mut resolver = Self {
            nodes,
            index,
            files: parsed
                .iter()
                .zip(included)
                .filter_map(|(file, includes)| {
                    let scope = Scope::Files(index.get(&file.path)?);
                    let state = FileState {
                        language: file.language,
                        scope,
                        imports: FileImports::default(),
                        opened: opened_in(file, opened.get(&scope), index),
                        names: &file.names,
                        includes,
                        forward_declared: &file.forward_declared,
                    };
                    Some((file.path.as_str(), state))
                })
                .collect(),
            includers,
            parents: nodes.iter().map(|node| node.parent).collect(),
            scopes: Vec::with_capacity(nodes.len()),
            inline: FastMap::default(),
            outer: FastMap::default(),
            keys,
            types,
            top_level: FastMap::default(),
            by_receiver: FastMap::default(),
            members: FastMap::default(),
            fields: FastMap::default(),
            children: FastMap::default(),
            aliases: FastMap::default(),
            declared_aliases: FastSet::default(),
            module_names: None,
            namespaces: FastMap::default(),
            module_members: FastMap::default(),
            stars: FastMap::default(),
            alias_entities: Vec::new(),
            supertypes: Vec::new(),
            interface_types: HashSet::new(),
            inherited: FastMap::default(),
            owner_types: FastMap::default(),
            embeds_outside: HashSet::new(),
        };
        resolver.add_scopes();
        let mut alias_holders = HashSet::new();
        // A path can go through what another file offers, which may only be
        // known once that file's own exports are.
        let mut pending: Vec<_> = parsed
            .iter()
            .flat_map(|file| file.exports.iter().map(move |offered| (file, offered)))
            .collect();
        loop {
            let before = pending.len();
            pending.retain(|(file, offered)| {
                resolver
                    .add_export(file, offered, &mut alias_holders)
                    .is_none()
                    && (file.language.rules().paths_through_modules
                        || matches!(offered.export, Export::Bound { .. }))
            });
            if pending.len() == before {
                break;
            }
        }
        for (position, node) in nodes.iter().enumerate() {
            let Some(state) = resolver.files.get(node.file.as_str()) else {
                continue;
            };
            if state.is_namespace(node) || types.defined_apart.contains_key(&position) {
                continue;
            }
            let scope = resolver.scope_of(position);
            for name in state.names_of(node).chain(types.other_names(position)) {
                match (node.parent, &node.receiver) {
                    (None, None) if alias_holders.contains(&position) => {}
                    (None, None) => resolver
                        .top_level
                        .entry((scope, name))
                        .or_default()
                        .push(position),
                    (None, Some(_)) => resolver
                        .by_receiver
                        .entry((scope, name))
                        .or_default()
                        .push(position),
                    (Some(parent), None) => {
                        resolver
                            .children
                            .entry((parent, name))
                            .or_default()
                            .push(position);
                        if resolver.inline.contains_key(&parent) {
                            resolver
                                .top_level
                                .entry((scope, name))
                                .or_default()
                                .push(position);
                        }
                    }
                    (Some(_), Some(_)) => {}
                }
            }
        }
        let mut declared_names = HashMap::new();
        for file in parsed {
            if let Some(name) = &file.declared_name {
                declared_names
                    .entry(resolver.scope(&file.path))
                    .or_insert(name.as_str());
            }
        }
        resolver.import(parsed, &declared_names);
        // What a module imports for itself is visible in those inside it, so
        // the paths they import can go through it.
        let nested: Vec<_> = parsed
            .iter()
            .filter(|file| file.language.rules().paths_through_modules)
            .collect();
        resolver.add_private_aliases(&nested);
        resolver.import(nested, &declared_names);
        resolver.owner_types = types
            .owners
            .iter()
            .filter_map(|(&owner, (offset, path))| {
                let (scope, name) = resolver.declaring_type(owner, path, *offset)?;
                Some((owner, resolver.type_behind(scope, name)))
            })
            .collect();
        for position in 0..nodes.len() {
            if !types.defined_apart.contains_key(&position)
                && let Some((scope, key)) = resolver.member_of(position)
            {
                resolver.add_member(scope, key, position);
            }
        }
        resolver.add_defined_apart();
        resolver.add_extensions();
        for field in &types.fields {
            if let Some((scope, key)) = resolver.owner_of(field.owner) {
                resolver
                    .fields
                    .entry((scope, key, field.name.as_deref().unwrap_or("")))
                    .or_default()
                    .push(field);
            }
        }
        resolver.interface_types = types
            .interfaces
            .iter()
            .flat_map(|&interface| resolver.entity_holders(interface))
            .collect();
        (
            resolver.supertypes,
            resolver.inherited,
            resolver.embeds_outside,
        ) = resolver.resolve_supertypes();
        resolver
    }

    /// Adds what is declared for a type outside of it to the members of that
    /// type, in the languages of namespaces, where a type is found through the
    /// members of the namespaces: the methods of an owner that extends the
    /// type, or a method that does so itself.
    fn add_extensions(&mut self) {
        let mut extensions = Vec::new();
        for (&extending, (offset, path)) in &self.types.owners {
            let Some(node) = self.nodes.get(extending) else {
                continue;
            };
            let Some(state) = self
                .files
                .get(node.file.as_str())
                .filter(|state| state.has_namespaces())
            else {
                continue;
            };
            let extended: Vec<_> = self
                .type_holders(extending, path, *offset)
                .into_iter()
                .filter_map(|holder| match holder {
                    Holder::Type(scope, Cow::Borrowed(key)) => Some((scope, key)),
                    _ => None,
                })
                .collect();
            let (scope, key) = match extended.first() {
                Some(&declared) => declared,
                None => (state.scope, path.as_str()),
            };
            let members = if self.is_kind_of(node, |rules| rules.owner_kinds) {
                (extending + 1..self.nodes.len())
                    .take_while(|&index| self.ancestors(index).any(|outer| outer == extending))
                    .filter(|&index| {
                        self.nodes.get(index).and_then(|node| node.parent) == Some(extending)
                    })
                    .collect()
            } else {
                vec![extending]
            };
            for member in members {
                if let Some(node) = self.nodes.get(member) {
                    extensions.extend(
                        state
                            .names_of(node)
                            .map(|name| ((scope, key, name), member)),
                    );
                }
            }
        }
        for (key, member) in extensions {
            self.members.entry(key).or_default().push(member);
        }
    }

    /// Adds an entity to the members of the owner `key`, or to what is
    /// declared in none, where the key is empty: that of an owner without a
    /// name (a C++ anonymous namespace).
    fn add_member(&mut self, scope: Scope<'a>, key: &'a str, member: usize) {
        let Some(node) = self.nodes.get(member) else {
            return;
        };
        let Some(state) = self.files.get(node.file.as_str()) else {
            return;
        };
        for name in state.names_of(node).chain(self.types.other_names(member)) {
            let members = if key.is_empty() {
                self.top_level.entry((scope, name)).or_default()
            } else {
                self.members.entry((scope, key, name)).or_default()
            };
            members.push(member);
        }
    }

    /// Makes what is defined apart from its type a member of it. The types go
    /// first, as others can be members of those.
    fn add_defined_apart(&mut self) {
        let known = self.types;
        let (types, others): (Vec<_>, Vec<_>) =
            known.defined_apart.iter().partition(|&(&entity, _)| {
                self.nodes
                    .get(entity)
                    .is_some_and(|node| self.is_kind_of(node, |rules| rules.owner_kinds))
            });
        for apart in [types, others] {
            let mut session = Session::new(self);
            let owners: Vec<_> = apart
                .into_iter()
                .map(|(&entity, path)| {
                    let mut owners = self.entities_at(entity, path, true);
                    session.keep_seen(entity, &mut owners);
                    (entity, path, owners.first().copied())
                })
                .collect();
            for (entity, path, owner) in owners {
                if let Some(parent) = self.parents.get_mut(entity)
                    && owner.is_some()
                {
                    *parent = owner;
                }
                if let Some((scope, key)) = owner.and_then(|owner| self.owner_of(owner)) {
                    self.add_member(scope, key, entity);
                } else {
                    // A function of a namespace: `int shop::round(int n)`.
                    self.add_member(self.scope_of(entity), path, entity);
                }
            }
        }
    }

    /// What `file` sees: the files it includes, directly or through others.
    /// One that includes nothing is read as part of those that include it.
    fn seen_by(&self, file: &'a str) -> Seen<'a> {
        let mut seen = Seen::default();
        let mut pending = vec![file];
        if self
            .files
            .get(file)
            .is_some_and(|state| state.includes.is_empty())
        {
            pending.extend(self.includers.get(file).into_iter().flatten());
        }
        while let Some(file) = pending.pop() {
            if seen.files.insert(file)
                && let Some(state) = self.files.get(file)
            {
                pending.extend(&state.includes);
                seen.forward_declared
                    .extend(state.forward_declared.iter().map(String::as_str));
            }
        }
        seen
    }

    /// Whether `definition` can be what `prototype` declares: they are
    /// members of the same owner, or of none, with as many parameters.
    fn defines(&self, definition: usize, prototype: usize) -> bool {
        let parameters = |entity: usize| {
            let node = self.nodes.get(entity)?;
            let language = self.files.get(node.file.as_str())?.language;
            language.parameter_count(&node.name)
        };
        self.types.prototypes.contains(&prototype)
            && !self.types.file_local.contains(&prototype)
            && !self.types.file_local.contains(&definition)
            && self.member_of(definition) == self.member_of(prototype)
            && parameters(definition) == parameters(prototype)
    }

    fn resolve_supertypes(&self) -> (Vec<(usize, usize)>, Tiers<'a>, HashSet<Holder<'a>>) {
        let mut session = Session::new(self);
        let mut supertypes = Vec::new();
        let mut bases: Lineages<'a> = FastMap::default();
        for (subtype, implements) in &self.types.implements {
            let named = if self.has_namespaces(*subtype) {
                let mut named = self.entities_at(*subtype, &implements.supertype, true);
                session.keep_seen(*subtype, &mut named);
                named
            } else {
                session.entities_named(*subtype, &implements.supertype, implements.offset)
            };
            if implements.inherits
                && let Some((scope, key)) = self.owner_of(*subtype)
            {
                bases
                    .entry(Holder::Type(scope, Cow::Borrowed(key)))
                    .or_default()
                    .extend(
                        named
                            .iter()
                            .flat_map(|&supertype| self.entity_holders(supertype)),
                    );
            }
            supertypes.extend(named.into_iter().map(|supertype| (*subtype, supertype)));
        }
        let mut linearised = FastMap::default();
        for holder in bases.keys() {
            linearise(holder, &bases, &mut linearised, &mut HashSet::new());
        }
        let mut inherited: Tiers<'a> = linearised
            .into_iter()
            .map(|(holder, order)| (holder, order.into_iter().map(|base| vec![base]).collect()))
            .collect();
        let declared: HashSet<(Scope, &str)> = self
            .nodes
            .iter()
            .zip(&self.scopes)
            .zip(&self.keys.owner)
            .filter(|((node, _), _)| self.is_kind_of(node, |rules| rules.owner_kinds))
            .filter_map(|((_, &scope), key)| Some((scope, key.as_deref()?)))
            .collect();
        let mut embeds_outside = HashSet::new();
        for &(scope, key, _) in self.fields.keys().filter(|(_, _, name)| name.is_empty()) {
            let holder = Holder::Type(scope, Cow::Borrowed(key));
            let (embedded, complete) = self.embedded_lineage(&holder, &declared);
            if !complete {
                embeds_outside.insert(holder.clone());
            }
            if !embedded.is_empty() {
                inherited.entry(holder).or_default().extend(embedded);
            }
        }
        (supertypes, inherited, embeds_outside)
    }

    fn import(
        &mut self,
        files: impl IntoIterator<Item = &'a Parsed>,
        declared_names: &HashMap<Scope<'a>, &'a str>,
    ) {
        self.module_names = Some(
            self.namespaces
                .keys()
                .chain(self.aliases.keys())
                .map(|&(_, name)| name)
                .collect(),
        );
        let files: Vec<_> = files.into_iter().collect();
        let resolved = map_in_parallel(&files, |file| self.resolve_imports(file, declared_names));
        for (file, imports) in files.into_iter().zip(resolved) {
            if let Some(state) = self.files.get_mut(file.path.as_str()) {
                state.imports = imports;
            }
        }
    }

    /// Adds the aliases of what their scope takes with a glob of its own.
    fn add_private_aliases(&mut self, files: &[&'a Parsed]) {
        let mut aliases = Vec::new();
        for file in files {
            for offered in &file.exports {
                if let Export::Alias {
                    name,
                    module: None,
                    member: Some(member),
                    ..
                } = &offered.export
                {
                    let scope = self.scope_at(file, offered.offset);
                    if !self.declares(scope, member)
                        && let Some(target) = self.private_name(scope, member, scope)
                    {
                        aliases.push(((scope, name.as_str()), target));
                    }
                }
            }
        }
        for (alias, target) in aliases {
            self.aliases.entry(alias).or_default().push(target);
        }
    }

    /// Finds the scope of each entity, and those that are scopes themselves.
    fn add_scopes(&mut self) {
        for (position, node) in self.nodes.iter().enumerate() {
            let Some(state) = self.files.get(node.file.as_str()) else {
                self.scopes.push(Scope::NONE);
                continue;
            };
            let scope = node
                .parent
                .map_or(state.scope, |parent| self.scope_inside(parent));
            self.scopes.push(scope);
            let rules = state.language.rules();
            if !rules.scope_kinds.contains(&node.kind.as_str()) {
                continue;
            }
            let (scope, name) = self.outer_parts(position, node, scope);
            // One in a function is found only there, by no path. Where outer
            // names are seen, one in any other entity is found by its name.
            let is_offered = rules.sees_outer_scopes
                || node
                    .parent
                    .is_none_or(|parent| self.inline.contains_key(&parent));
            if is_offered && let Some(module) = self.module_declared(position, name) {
                self.namespaces.entry((scope, name)).or_insert(module);
                // `#[path]` can declare a module around itself.
                if self.scopes_around(scope).all(|outer| outer != module) {
                    self.outer.entry(module).or_insert((scope, position));
                }
                let is_empty = self
                    .nodes
                    .get(position + 1)
                    .is_none_or(|next| next.parent != Some(position));
                if is_empty {
                    continue;
                }
            }
            // `#[cfg]` picks between modules of one name. Inline ones are taken
            // as one, and a file goes before them.
            let namesake = self
                .namespaces
                .get(&(scope, name))
                .copied()
                .filter(|&namesake| is_offered && namesake.is_inline());
            let inside = namesake.unwrap_or_else(|| self.next_inline());
            self.inline.insert(position, inside);
            self.outer.entry(inside).or_insert((scope, position));
            if is_offered {
                self.namespaces.entry((scope, name)).or_insert(inside);
            }
        }
    }

    /// The file of the module `name` that the entity at `position` declares.
    fn module_declared(&self, position: usize, name: &str) -> Option<Scope<'a>> {
        let file = &self.nodes.get(position)?.file;
        let mut path: Vec<&str> = self
            .ancestors(position)
            .filter_map(|outer| Some(self.nodes.get(outer)?.name.as_str()))
            .collect();
        path.reverse();
        path.push(name);
        let language = self.files.get(file.as_str())?.language;
        language
            .submodule(file, &path, self.index)
            .map(Scope::Files)
    }

    /// The scope that `node`, at `position` in `scope`, is in by its name, and
    /// its name there: `namespace Shop.Till` is `Till` in `Shop`.
    fn outer_parts(
        &mut self,
        position: usize,
        node: &'a Node,
        mut scope: Scope<'a>,
    ) -> (Scope<'a>, &'a str) {
        let mut name = node.name.as_str();
        while let Some((part, rest)) = name.split_once('.') {
            let inside = self.next_inline();
            let inside = *self.namespaces.entry((scope, part)).or_insert(inside);
            self.outer.entry(inside).or_insert((scope, position));
            scope = inside;
            name = rest;
        }
        (scope, name)
    }

    /// An inline scope that no entity has, until it is in `outer`.
    fn next_inline(&self) -> Scope<'a> {
        Scope::Inline(self.outer.len())
    }

    /// The scope `entity` is declared in.
    fn scope_of(&self, entity: usize) -> Scope<'a> {
        self.scopes.get(entity).copied().unwrap_or(Scope::NONE)
    }

    /// The scope of the code in `entity`.
    fn scope_inside(&self, entity: usize) -> Scope<'a> {
        self.inline
            .get(&entity)
            .copied()
            .unwrap_or_else(|| self.scope_of(entity))
    }

    /// The scope of the code at `offset` of `file`.
    fn scope_at(&self, file: &Parsed, offset: usize) -> Scope<'a> {
        match file.extents.holder(offset) {
            Some(entity) => self.scope_inside(entity),
            None => self.scope(&file.path),
        }
    }

    /// The scope that what is imported `within` a part of `file` holds in, and
    /// the function when it holds in that only.
    fn binding(
        &self,
        file: &Parsed,
        within: Option<&Range<usize>>,
    ) -> (Scope<'a>, Option<Range<usize>>) {
        let Some(within) = within else {
            return (self.scope(&file.path), None);
        };
        let inline = file
            .extents
            .holder(within.start)
            .and_then(|entity| self.inline.get(&entity));
        match inline {
            Some(&scope) => (scope, None),
            None => (self.scope_at(file, within.start), Some(within.clone())),
        }
    }

    /// `scope`, then those around it whose names are seen in it.
    fn scopes_seen(
        &self,
        language: GraphLanguage,
        scope: Scope<'a>,
    ) -> impl Iterator<Item = Scope<'a>> {
        let sees_outer = language.rules().sees_outer_scopes;
        self.scopes_around(scope)
            .take(if sees_outer { usize::MAX } else { 1 })
    }

    /// `scope`, then those around it.
    fn scopes_around(&self, scope: Scope<'a>) -> impl Iterator<Item = Scope<'a>> {
        std::iter::successors(Some(scope), |scope| Some(self.outer.get(scope)?.0))
    }

    /// What `scope` imports, when code in `viewer` can use it: what a module
    /// imports without offering it is visible in the module and those inside.
    fn private_imports(&self, scope: Scope<'a>, viewer: Scope<'a>) -> Option<&FileImports<'a>> {
        if !self.scopes_around(viewer).any(|outer| outer == scope) {
            return None;
        }
        Some(&self.nesting_file(scope)?.imports)
    }

    /// The file that holds `scope`, in a language where scopes nest.
    fn nesting_file(&self, scope: Scope) -> Option<&FileState<'a>> {
        let own = match scope {
            Scope::Files(path) => self.files.get(path),
            Scope::Inline(_) => None,
        };
        own.or_else(|| {
            let &(_, module) = self.outer.get(&scope)?;
            self.files.get(self.nodes.get(module)?.file.as_str())
        })
        .filter(|state| !state.language.rules().scope_kinds.is_empty())
    }

    /// The scope and name that declare what `scope` imports as `name`, for
    /// code in `viewer`.
    fn private_name(
        &self,
        scope: Scope<'a>,
        name: &str,
        viewer: Scope<'a>,
    ) -> Option<(Scope<'a>, &'a str)> {
        let imports = self.private_imports(scope, viewer)?;
        let named = bound(&imports.names, name, scope);
        if named.is_none() && imports.is_outside(name, scope) {
            return None;
        }
        named.or_else(|| {
            imports
                .whole_globs(scope)
                .find_map(|module| self.visible_name(module, name, scope))
        })
    }

    /// The entities that `scope` imports as `name`, for code in `viewer`.
    fn imported_entities(
        &self,
        scope: Scope<'a>,
        name: &str,
        viewer: Scope<'a>,
    ) -> Option<&Vec<usize>> {
        self.top_level.get(&self.private_name(scope, name, viewer)?)
    }

    /// The module that `scope` imports as `name`, for code in `viewer`.
    fn private_module(&self, scope: Scope<'a>, name: &str, viewer: Scope<'a>) -> Option<Scope<'a>> {
        let imports = self.private_imports(scope, viewer)?;
        bound(&imports.modules, name, scope).or_else(|| {
            imports
                .whole_globs(scope)
                .find_map(|module| self.visible_module(module, name, scope))
        })
    }

    /// `declaring`, else what `scope` imports, for code in `viewer`.
    fn visible_name(
        &self,
        scope: Scope<'a>,
        name: &str,
        viewer: Scope<'a>,
    ) -> Option<(Scope<'a>, &'a str)> {
        let declaring = self.declaring(scope, name);
        if declaring.is_some_and(|(owner, _)| owner != scope) || self.declares_item(scope, name) {
            return declaring;
        }
        self.private_name(scope, name, viewer).or(declaring)
    }

    /// Whether `scope` declares `name` as something other than a module.
    fn declares_item(&self, scope: Scope, name: &str) -> bool {
        self.own_declarations(scope, name)
            .any(|own| !self.is_kind_of(own, |rules| rules.scope_kinds))
    }

    /// `offered`, else what `scope` imports, for code in `viewer`.
    fn visible_module(&self, scope: Scope<'a>, name: &str, viewer: Scope<'a>) -> Option<Scope<'a>> {
        self.offered(scope, name)
            .or_else(|| self.private_module(scope, name, viewer))
    }

    /// The types that `path` can spell in `scope`: that of the nearest scope
    /// seen there which declares it, or else its own and those of other
    /// crates, whose impls hold in the whole file wherever they are.
    fn spelled_types(&self, scope: Scope<'a>, path: &str) -> Vec<Holder<'a>> {
        let root = path.split('.').next().unwrap_or(path);
        let spelled = |scope| Holder::Type(scope, Cow::Owned(path.to_owned()));
        if let Some(state) = self.nesting_file(scope)
            && let Some(declaring) = self
                .scopes_seen(state.language, scope)
                .find(|&scope| self.declares(scope, root))
        {
            return vec![spelled(declaring)];
        }
        let outwards = self
            .scopes_around(scope)
            .zip(self.scopes_around(scope).skip(1))
            .take_while(|&(inner, outer)| inner.is_inline() && !self.declares(outer, root))
            .map(|(_, outer)| outer);
        std::iter::once(scope)
            .chain(outwards)
            .map(spelled)
            .collect()
    }

    /// Whether `scope` declares `name` itself, which an impl of it does not.
    fn declares(&self, scope: Scope, name: &str) -> bool {
        self.own_declarations(scope, name).next().is_some()
    }

    fn own_declarations<'x>(
        &'x self,
        scope: Scope<'x>,
        name: &'x str,
    ) -> impl Iterator<Item = &'x Node> {
        self.top_level
            .get(&(scope, name))
            .into_iter()
            .flatten()
            .filter(|&&entity| self.is_declaration(entity))
            .filter_map(|&entity| self.nodes.get(entity))
    }

    /// Whether `entity` declares its name. An impl has the name of its type,
    /// which can be declared elsewhere.
    fn is_declaration(&self, entity: usize) -> bool {
        !self.types.owners.contains_key(&entity)
    }

    /// The scope of `file` itself.
    fn scope(&self, file: &str) -> Scope<'a> {
        self.files
            .get(file)
            .map_or(Scope::NONE, |state| state.scope)
    }

    /// Offers `member` of `target`, or `target` itself, as `name` of `scope`.
    /// Whether that is an alias, which a name is not of itself.
    fn offer(
        &mut self,
        scope: Scope<'a>,
        name: &'a str,
        target: Scope<'a>,
        member: Option<&'a str>,
    ) -> bool {
        let Some(member) = member else {
            self.namespaces.insert((scope, name), target);
            return false;
        };
        let is_alias = (target, member) != (scope, name);
        if is_alias {
            self.aliases
                .entry((scope, name))
                .or_default()
                .push((target, member));
        }
        is_alias
    }

    /// Where `file` offers names it does not declare. A name it imports and
    /// offers under the same name is offered from where it was imported.
    /// `None` when the module that `offered` names is not found.
    fn add_export(
        &mut self,
        file: &'a Parsed,
        offered: &'a Offered,
        alias_holders: &mut HashSet<usize>,
    ) -> Option<()> {
        let scope = self.scope_at(file, offered.offset);
        let resolve = |module: &str| self.module_from(&file.path, scope, module);
        // The module and member that a name of the file is imported as.
        let imported = |scope: Scope<'a>, local: &str| {
            let import = file.imports.iter().find(|import| {
                import.local.as_deref() == Some(local)
                    && self.binding(file, import.within.as_ref()) == (scope, None)
            })?;
            Some((resolve(&import.module), import.member.as_deref()))
        };
        match &offered.export {
            Export::Alias {
                name,
                module,
                member,
                ..
            } => {
                let name = name.as_str();
                let imported = member
                    .as_deref()
                    .filter(|_| module.is_none())
                    .and_then(|local| imported(scope, local));
                let (target, member) = match (module, imported) {
                    (_, Some(imported)) => imported,
                    (Some(module), None) => (resolve(module), member.as_deref()),
                    (None, None) => (Some(scope), member.as_deref()),
                };
                let target = target?;
                if self.offer(scope, name, target, member)
                    && let Some(member) = member
                {
                    // `mod make { pub use rules::make; }` is not the alias.
                    let declares = |entity: usize| {
                        self.scope_of(entity) == scope
                            && self.nodes.get(entity).is_some_and(|node| node.name == name)
                    };
                    if file.extents.holder(offered.offset).is_some_and(declares) {
                        self.declared_aliases.insert((scope, name));
                    }
                    if let Some(holder) = offered.holder {
                        alias_holders.insert(holder);
                        self.alias_entities.push((holder, (target, member)));
                    }
                }
            }
            // An imported `local` offers the members of what it names:
            // a whole module's names, or a member's own members.
            Export::Members { local } => {
                let (target, member) = match imported(scope, local) {
                    Some(imported) => imported,
                    None => (Some(scope), Some(local.as_str())),
                };
                let target = target?;
                match member {
                    Some(member) => {
                        self.module_members.insert(scope, (target, member));
                    }
                    None => self
                        .stars
                        .entry(scope)
                        .or_default()
                        .push((target, file.language)),
                }
            }
            Export::Own { name, member } => {
                self.offer(scope, name, scope, Some(member));
            }
            Export::Bound { name, path } => {
                let (root, below) = path.split_once('.').unwrap_or((path, ""));
                let (target, mut member) = self
                    .scopes_seen(file.language, scope)
                    .find_map(|scope| {
                        imported(scope, root).or_else(|| {
                            self.offered(scope, root).map(|module| (Some(module), None))
                        })
                    })
                    .unwrap_or((Some(scope), Some(root)));
                let mut target = target?;
                for name in below.split('.').filter(|name| !name.is_empty()) {
                    if let Some(module) = member {
                        target = self.offered(target, module)?;
                    }
                    member = Some(name);
                }
                self.offer(scope, name, target, member);
            }
            Export::All { module } => {
                let target = resolve(module)?;
                self.stars
                    .entry(scope)
                    .or_default()
                    .push((target, file.language));
            }
        }
        Some(())
    }

    fn resolve_imports(
        &self,
        file: &'a Parsed,
        declared_names: &HashMap<Scope<'a>, &'a str>,
    ) -> FileImports<'a> {
        // A file names the same few modules over and over, and resolving one
        // walks directories for the manifest and the crate root each time.
        let mut resolved = FastMap::default();
        let mut resolve = |scope: Scope<'a>, module: &'a str| {
            *resolved
                .entry((scope, module))
                .or_insert_with(|| self.module_from(&file.path, scope, module))
        };
        let mut imports = FileImports {
            globs: file
                .globs
                .iter()
                .filter_map(|(module, within)| {
                    let (scope, within) = self.binding(file, within.as_ref());
                    Some(Scoped {
                        scope,
                        within,
                        value: resolve(scope, module)?,
                    })
                })
                .collect(),
            ..FileImports::default()
        };
        for offered in &file.exports {
            let Export::Bound { name, .. } = &offered.export else {
                continue;
            };
            let scope = self.scope_at(file, offered.offset);
            bind(&mut imports.sources, name, (scope, None), ());
            if let Some(&module) = self.namespaces.get(&(scope, name.as_str())) {
                bind(&mut imports.modules, name, (scope, None), module);
            } else if let Some(declared) = self.declaring(scope, name) {
                bind(&mut imports.names, name, (scope, None), declared);
            }
        }
        for import in &file.imports {
            let binding = self.binding(file, import.within.as_ref());
            let scope = binding.0;
            let module = resolve(scope, &import.module);
            let local = |target: Scope| {
                import
                    .local
                    .as_deref()
                    .or_else(|| declared_names.get(&target).copied())
            };
            let Some(member) = import.member.as_deref() else {
                if let Some(target) = module
                    && let Some(local) = local(target)
                {
                    bind(&mut imports.sources, local, binding.clone(), ());
                    bind(&mut imports.modules, local, binding, target);
                }
                continue;
            };
            let Some(local) = import.local.as_deref() else {
                continue;
            };
            // A module spelling that ends in the separator (`.` of a relative
            // import) takes the member without one.
            let separator = if import.module.ends_with('.') {
                ""
            } else {
                "."
            };
            let as_module = || {
                let offered = module.and_then(|module| self.visible_module(module, member, scope));
                offered.or_else(|| {
                    file.language
                        .rules()
                        .imports_submodules
                        .then(|| {
                            let module = format!("{}{separator}{member}", import.module);
                            self.module_from(&file.path, scope, &module)
                        })
                        .flatten()
                })
            };
            let declared = module.and_then(|module| self.visible_name(module, member, scope));
            // An entity that is a scope is a module and a symbol.
            let can_be_both = !file.language.rules().scope_kinds.is_empty();
            let target = (declared.is_none() || can_be_both)
                .then(as_module)
                .flatten();
            let is_outside = target.is_none() && declared.is_none();
            let kept = if is_outside {
                &mut imports.outside
            } else {
                &mut imports.sources
            };
            bind(kept, local, binding.clone(), ());
            if let Some(target) = target {
                bind(&mut imports.modules, local, binding.clone(), target);
            }
            if let Some(declared) = declared {
                bind(&mut imports.names, local, binding, declared);
            }
        }
        imports
    }

    /// The scope and name of the first entity that declares what `scope`
    /// offers as `name`.
    fn declaring<'x>(&'x self, scope: Scope<'x>, name: &'x str) -> Option<(Scope<'a>, &'a str)> {
        let first = *self.declared(scope, name)?.first()?;
        Some((self.scope_of(first), self.nodes.get(first)?.name.as_str()))
    }

    /// The entities that declare what `scope` offers as `name`: its own
    /// declarations, else the names it offers under an alias, else those of
    /// the modules it offers whole.
    fn declared<'x>(&'x self, scope: Scope<'x>, name: &'x str) -> Option<&'x [usize]> {
        self.declared_through(scope, name, &mut Vec::new())
    }

    fn declared_through<'x>(
        &'x self,
        scope: Scope<'x>,
        name: &'x str,
        seen: &mut Vec<(Scope<'x>, &'x str)>,
    ) -> Option<&'x [usize]> {
        let declared = by_name(&self.top_level, name, |name| (scope, name)).map(Vec::as_slice);
        let is_type = |found: &&[usize]| found.iter().any(|&entity| self.is_declaration(entity));
        let is_aliased = self.aliases.contains_key(&(scope, name))
            && !self.declared_aliases.contains(&(scope, name));
        if !is_aliased
            && (declared.is_some_and(|own| is_type(&own)) || !self.stars.contains_key(&scope))
        {
            return declared;
        }
        if seen.contains(&(scope, name)) {
            return None;
        }
        seen.push((scope, name));
        let aliased = self
            .aliases
            .get(&(scope, name))
            .into_iter()
            .flatten()
            .find_map(|&(target, member)| self.declared_through(target, member, seen));
        // What a module offers under a name wins over a declaration of that
        // name it keeps to itself.
        let mut found = aliased.or(declared);
        for target in self.offered_whole(scope, name) {
            if found.as_ref().is_some_and(is_type) {
                break;
            }
            let offered = self.declared_through(target, name, seen);
            found = offered.filter(is_type).or(found).or(offered);
        }
        found
    }

    /// The modules `scope` offers whole, when that offers their `name` too.
    fn offered_whole<'x>(
        &'x self,
        scope: Scope<'x>,
        name: &'x str,
    ) -> impl Iterator<Item = Scope<'a>> {
        self.stars
            .get(&scope)
            .into_iter()
            .flatten()
            .filter(move |(_, language)| name != "default" || language.rules().star_exports_default)
            .map(|&(target, _)| target)
    }

    /// The entity `position` sits in, or for a method declared apart from its
    /// type (Go), the type of its package.
    fn owner(&self, position: usize) -> Option<usize> {
        let node = self.nodes.get(position)?;
        if let Some(parent) = self.parent(position) {
            return Some(parent);
        }
        let receiver = node.receiver.as_deref()?;
        let kinds = self
            .files
            .get(node.file.as_str())?
            .language
            .rules()
            .owner_kinds;
        self.top_level
            .get(&(self.scope_of(position), receiver))?
            .iter()
            .copied()
            .find(|&candidate| {
                self.nodes
                    .get(candidate)
                    .is_some_and(|owner| kinds.contains(&owner.kind.as_str()))
            })
    }

    fn parent(&self, index: usize) -> Option<usize> {
        *self.parents.get(index)?
    }

    fn ancestors(&self, index: usize) -> impl Iterator<Item = usize> {
        std::iter::successors(self.parent(index), |&parent| self.parent(parent))
    }

    /// Whether `inner` is declared in `outer` and `outer` holds members (a
    /// class, an impl) rather than code: a member naming its owner, or an
    /// owner naming its member, is no use.
    fn contains_owner(&self, inner: usize, outer: usize) -> bool {
        self.ancestors(inner).any(|ancestor| ancestor == outer)
            && self.nodes.get(outer).is_some_and(|node| {
                self.files.get(node.file.as_str()).is_some_and(|state| {
                    state
                        .language
                        .rules()
                        .member_only_kinds()
                        .contains(&node.kind.as_str())
                })
            })
    }

    /// The scope and key of the type `entity` is, when it is an owner.
    fn owner_of(&self, entity: usize) -> Option<(Scope<'a>, &'a str)> {
        if let Some(&declared) = self.owner_types.get(&entity) {
            return Some(declared);
        }
        let key = self.keys.owner.get(entity)?.as_deref()?;
        Some((self.scope_of(entity), key))
    }

    /// The scope and key of the type `entity` is a member of.
    fn member_of(&self, entity: usize) -> Option<(Scope<'a>, &'a str)> {
        if let Some(key) = self.keys.receiver.get(entity)?.as_deref() {
            return Some((self.scope_of(entity), key));
        }
        let parent = self.parent(entity)?;
        self.is_kind_of(self.nodes.get(parent)?, |rules| rules.owner_kinds)
            .then(|| self.owner_of(parent))?
    }

    /// The scope and name of the type `path` names at `offset`, in `entity`,
    /// when the tree declares it: imported, or through its modules.
    fn declaring_type(
        &self,
        entity: usize,
        path: &str,
        offset: usize,
    ) -> Option<(Scope<'a>, &'a str)> {
        match self.path_target(entity, path, offset)? {
            PathTarget::Declared {
                scope,
                name,
                rest: "",
            } => Some((scope, name)),
            _ => None,
        }
    }

    /// The type that `name` of `scope` stands for, past aliases that entities
    /// declare (Rust's `type Desk = Table`): an impl of one is an impl of it.
    fn type_behind(&self, scope: Scope<'a>, name: &'a str) -> (Scope<'a>, &'a str) {
        let mut seen = vec![(scope, name)];
        let mut found = (scope, name);
        while self.declared_aliases.contains(&found)
            && let Some(next) = self
                .aliases
                .get(&found)
                .into_iter()
                .flatten()
                .find_map(|&(target, member)| self.declaring(target, member))
            && !seen.contains(&next)
        {
            seen.push(next);
            found = next;
        }
        found
    }

    /// The type of the nearest entity around `from` that is a member.
    fn own_type(&self, from: usize) -> Option<(Scope<'a>, &'a str)> {
        std::iter::once(from)
            .chain(self.ancestors(from))
            .find_map(|index| self.member_of(index))
    }

    /// What `path` names below the module `scope`, for code in `viewer`: the
    /// module itself, a module it offers or holds, or what it declares as the
    /// path's first name.
    fn module_path<'p>(
        &self,
        scope: Scope<'a>,
        path: &'p str,
        viewer: Scope<'a>,
    ) -> PathTarget<'a, 'p> {
        if path.is_empty() {
            return PathTarget::Module(scope);
        }
        let (first, rest) = path.split_once('.').unwrap_or((path, ""));
        // A type can share its name with a namespace, which is reached through
        // the entities of that name too.
        if self
            .nesting_file(scope)
            .is_some_and(|state| !state.language.rules().is_module_first(rest))
            && let Some((scope, name)) = self.visible_name(scope, first, viewer)
            && self.declares_item(scope, name)
        {
            return PathTarget::Declared { scope, name, rest };
        }
        if let Some(target) = self.visible_module(scope, first, viewer) {
            return self.module_path(target, rest, viewer);
        }
        match self.visible_name(scope, first, viewer) {
            Some((scope, name)) => PathTarget::Declared { scope, name, rest },
            None => PathTarget::Spelled { scope, path },
        }
    }

    /// The module `scope` offers or holds as `name`: its own, else what it
    /// offers under an alias, else one of the modules it offers whole.
    fn offered(&self, scope: Scope, name: &str) -> Option<Scope<'a>> {
        if let Some(names) = &self.module_names
            && !names.contains(name)
        {
            return None;
        }
        self.offered_through(scope, name, &mut Vec::new())
    }

    fn offered_through<'x>(
        &'x self,
        scope: Scope<'x>,
        name: &'x str,
        seen: &mut Vec<(Scope<'x>, &'x str)>,
    ) -> Option<Scope<'a>> {
        if let Some(&module) = self.namespaces.get(&(scope, name)) {
            return Some(module);
        }
        if !self.aliases.contains_key(&(scope, name)) && !self.stars.contains_key(&scope) {
            return None;
        }
        if seen.contains(&(scope, name)) {
            return None;
        }
        seen.push((scope, name));
        let aliased = self
            .aliases
            .get(&(scope, name))
            .into_iter()
            .flatten()
            .find_map(|&(target, member)| self.offered_through(target, member, seen));
        aliased.or_else(|| {
            self.offered_whole(scope, name)
                .find_map(|target| self.offered_through(target, name, seen))
        })
    }

    /// The module that `spelled` names in `file` itself, as its language
    /// finds it.
    fn module_of_file(&self, file: &str, spelled: &str) -> Option<Scope<'a>> {
        self.files
            .get(file)?
            .language
            .resolve_module(file, spelled, self.index)
            .map(Scope::Files)
    }

    /// The module of the tree that `spelled` names in `scope` of `file`: the
    /// one that the modules along the path offer, where paths go through
    /// those, else what `module_of_file` finds.
    fn module_from(&self, file: &str, scope: Scope<'a>, spelled: &str) -> Option<Scope<'a>> {
        let state = self.files.get(file)?;
        if !state.language.rules().paths_through_modules {
            return self.module_of_file(file, spelled);
        }
        let offered = |module: Scope<'a>, path: &str| {
            path.split('.').try_fold(module, |module, name| {
                self.visible_module(module, name, scope)
            })
        };
        let (start, path) = self.anchored(state.language, scope, spelled);
        if path.is_empty() {
            return Some(start);
        }
        let from_file = || {
            // A file can also be asked for a module that a macro declares.
            let (file, path) = if scope.is_inline() {
                if path.len() < spelled.len() && state.language.anchor(path).is_none() {
                    return None;
                }
                match start {
                    Scope::Files(outer) => (outer, path),
                    Scope::Inline(_) => (file, path),
                }
            } else {
                (file, spelled)
            };
            self.module_of_file(file, path).or_else(|| {
                let (module, rest) =
                    through_modules(path, |module| self.module_of_file(file, module))?;
                offered(module, rest)
            })
        };
        let from_root = || {
            let (Anchor::Root, path) = state.language.anchor(spelled)? else {
                return None;
            };
            let root = spelled.split('.').next()?;
            if self.module_of_file(file, root).is_some() {
                return None;
            }
            let outermost = self.scopes_around(scope).last()?;
            if path.is_empty() {
                return Some(outermost);
            }
            offered(outermost, path)
        };
        offered(start, path).or_else(from_file).or_else(from_root)
    }

    /// The scope that `path` starts from where `scope` is, with the rest of
    /// it. What is around a file is left to `module_of_file`, unless an inline
    /// module declares the module of the file.
    fn anchored<'p>(
        &self,
        language: GraphLanguage,
        mut scope: Scope<'a>,
        mut path: &'p str,
    ) -> (Scope<'a>, &'p str) {
        while let Some((anchor, rest)) = language.anchor(path) {
            scope = match (anchor, self.outer.get(&scope)) {
                (Anchor::Here, _) => scope,
                (Anchor::Outer, Some(&(outer, _))) => outer,
                (Anchor::Outer, None) | (Anchor::Root, _) => break,
            };
            path = rest;
        }
        (scope, path)
    }

    /// What `path` names at `offset` in `scope` of a file through its imports,
    /// or through those of the nearest scope seen there that has its first
    /// name.
    fn imported_path<'p>(
        &self,
        state: &FileState<'a>,
        path: &'p str,
        scope: Scope<'a>,
        offset: usize,
    ) -> Option<PathTarget<'a, 'p>> {
        let root = path.split('.').next()?;
        for scope in self.scopes_seen(state.language, scope) {
            let found = self.imported_path_in(state, path, scope, offset);
            if found.is_some() || self.declares(scope, root) {
                return found;
            }
        }
        None
    }

    /// `imported_path` through the imports of `scope` itself: an imported
    /// name, what an imported module offers, or a name of a module the file
    /// takes all the names of.
    fn imported_path_in<'p>(
        &self,
        state: &FileState<'a>,
        path: &'p str,
        scope: Scope<'a>,
        offset: usize,
    ) -> Option<PathTarget<'a, 'p>> {
        let (root, rest) = path.split_once('.').unwrap_or((path, ""));
        let as_module = || {
            let module = state.imports.module(root, scope, offset)?;
            Some(self.module_path(module, rest, scope))
        };
        let as_name = || {
            let (scope, name) = state.imports.name(root, scope, offset)?;
            Some(PathTarget::Declared { scope, name, rest })
        };
        // `use crate::cart` brings in the module and its `mod cart` item, and
        // a path names what is below the module.
        let rules = state.language.rules();
        let named = if rules.is_module_first(rest) {
            as_module().or_else(as_name)
        } else {
            as_name().or_else(as_module)
        };
        named
            .or_else(|| self.glob_path(state, path, scope, offset))
            .filter(|target| match *target {
                // A path can't go through a function, so one that seems to
                // starts at a module of that name instead.
                PathTarget::Declared { scope, name, rest } => {
                    rest.is_empty()
                        || !rules.paths_through_modules
                        || !self.is_function(scope, name)
                }
                _ => true,
            })
    }

    /// What `path` names at `offset` in `scope` of a file through a module it
    /// takes all the names of there.
    fn glob_path<'p>(
        &self,
        state: &FileState<'a>,
        path: &'p str,
        scope: Scope<'a>,
        offset: usize,
    ) -> Option<PathTarget<'a, 'p>> {
        let root = path.split('.').next()?;
        self.open_globs(state, root, scope, offset)
            .find_map(|module| match self.module_path(module, path, scope) {
                PathTarget::Spelled { .. } => None,
                target => Some(target),
            })
    }

    /// The modules that `scope` of a file takes all the names of at `offset`,
    /// where one of those can be `name`.
    fn open_globs(
        &self,
        state: &FileState<'a>,
        name: &str,
        scope: Scope<'a>,
        offset: usize,
    ) -> impl Iterator<Item = Scope<'a>> {
        // A name the scope declares or imports itself shadows one that a glob of the
        // whole scope brings in.
        let globs = state.imports.globs(scope, offset);
        let declared_here = !globs.is_empty()
            && (self.declares(scope, name) || state.imports.is_outside(name, scope));
        globs
            .into_iter()
            .filter(move |glob| !declared_here || glob.within.is_some())
            .map(|glob| glob.value)
    }

    /// What `path` names at `offset`, in `from`: through the imports of its
    /// file, else through the modules of the tree.
    fn path_target<'p>(
        &self,
        from: usize,
        path: &'p str,
        offset: usize,
    ) -> Option<PathTarget<'a, 'p>> {
        let file = self.nodes.get(from)?.file.as_str();
        let state = self.files.get(file)?;
        let scope = self.scope_inside(from);
        self.imported_path(state, path, scope, offset).or_else(|| {
            let root = path.split('.').next()?;
            let mut seen = self.scopes_seen(state.language, scope);
            if let Some(holding) = seen.find(|&scope| self.offered(scope, root).is_some()) {
                return Some(self.module_path(holding, path, scope));
            }
            let (target, rest) =
                through_modules(path, |module| self.module_from(file, scope, module))?;
            Some(self.module_path(target, rest, scope))
        })
    }

    fn is_function(&self, scope: Scope, name: &str) -> bool {
        self.own_declarations(scope, name)
            .any(|own| own.kind == "function")
    }

    /// Whether the entity is of one of the kinds its language lists.
    fn is_kind_of(&self, node: &Node, kinds: fn(&GraphRules) -> &'static [&'static str]) -> bool {
        self.files
            .get(node.file.as_str())
            .is_some_and(|state| kinds(state.language.rules()).contains(&node.kind.as_str()))
    }

    /// The holders an entity stands for: itself when it is a type, and the
    /// type of its value.
    fn entity_holders(&self, entity: usize) -> Vec<Holder<'a>> {
        self.holders_past(entity, &mut Vec::new())
    }

    /// `entity_holders`, without what the values and aliases in `followed`
    /// lead to: they can lead in a circle (`typedef struct cart cart;`).
    fn holders_past(&self, entity: usize, followed: &mut Vec<usize>) -> Vec<Holder<'a>> {
        let Some(node) = self.nodes.get(entity) else {
            return Vec::new();
        };
        let mut holders = Vec::new();
        if self.is_kind_of(node, |rules| rules.owner_kinds)
            && let Some((scope, key)) = self.owner_of(entity)
        {
            holders.push(Holder::Type(scope, Cow::Borrowed(key)));
        }
        if let Some(&inside) = self.inline.get(&entity) {
            holders.push(Holder::Module(inside, false));
        }
        if let Some(spelled) = self.types.holds.get(&entity)
            && !followed.contains(&entity)
        {
            followed.push(entity);
            holders.extend(self.spelled_holders(entity, spelled, 0, followed));
        }
        holders
    }

    /// The owners the type `spelled` names where `from` is: as spelled, or
    /// through the imports of its file or the modules of the tree.
    fn type_holders(&self, from: usize, spelled: &str, offset: usize) -> Vec<Holder<'a>> {
        self.spelled_holders(from, spelled, offset, &mut Vec::new())
    }

    /// `type_holders`, without what those in `followed` lead to.
    fn spelled_holders(
        &self,
        from: usize,
        spelled: &str,
        offset: usize,
        followed: &mut Vec<usize>,
    ) -> Vec<Holder<'a>> {
        // An array of a type is a holder of its own, whose members are not
        // the type's; its elements are.
        if let Some(element) = spelled.strip_suffix("[]") {
            return self
                .spelled_holders(from, element, offset, followed)
                .into_iter()
                .filter_map(|holder| match holder {
                    Holder::Type(scope, key) => {
                        Some(Holder::Type(scope, Cow::Owned(format!("{key}[]"))))
                    }
                    Holder::Module(..) | Holder::Promise(_) | Holder::Super(..) => None,
                })
                .collect();
        }
        if self.has_namespaces(from) {
            let declared: Vec<_> = self
                .entities_past(from, spelled, true, followed)
                .into_iter()
                // `typedef struct cart cart;` names the other `cart`.
                .filter(|&entity| entity != from)
                .flat_map(|entity| self.holders_past(entity, followed))
                .collect();
            if !declared.is_empty() {
                return declared;
            }
        }
        let mut holders = self.spelled_types(self.scope_inside(from), spelled);
        holders.extend(
            self.path_target(from, spelled, offset)
                .map(|target| target.holder(false)),
        );
        holders
    }

    /// The type the function `callee` declares it returns; calling a type
    /// builds a value of it.
    fn declared_holders(&self, callee: usize) -> Option<Vec<Holder<'a>>> {
        let node = self.nodes.get(callee)?;
        if let Some(spelled) = self.types.returns.get(&callee) {
            return Some(self.type_holders(callee, spelled, 0));
        }
        self.is_kind_of(node, |rules| rules.constructor_kinds)
            .then(|| self.entity_holders(callee))
    }

    fn has_namespaces(&self, entity: usize) -> bool {
        self.nodes
            .get(entity)
            .and_then(|node| self.files.get(node.file.as_str()))
            .is_some_and(FileState::has_namespaces)
    }

    /// The keys of the owners around `from`, innermost first, down to the
    /// empty one of what has no owner.
    fn owners_around(&self, from: usize) -> impl Iterator<Item = &'a str> {
        let innermost = std::iter::once(from)
            .chain(self.ancestors(from))
            .find(|&entity| {
                self.nodes
                    .get(entity)
                    .is_some_and(|node| self.is_kind_of(node, |rules| rules.owner_kinds))
            })
            .and_then(|owner| self.keys.owner.get(owner)?.as_deref())
            .unwrap_or_default();
        std::iter::successors(Some(innermost), |key| {
            (!key.is_empty()).then(|| key.rsplit_once('.').map_or("", |(outer, _)| outer))
        })
    }

    /// What the owner `key` has as `name`; with an empty key, what is declared
    /// in no owner. Only the types, if `types_only`.
    fn members_at(
        &self,
        scope: Scope<'a>,
        key: &'a str,
        name: &str,
        types_only: bool,
    ) -> Vec<usize> {
        let mut hits = Hits::default();
        if key.is_empty() {
            add(&mut hits.entities, self.top_level.get(&(scope, name)));
        } else {
            let owner = Holder::Type(scope, Cow::Borrowed(key));
            self.members(&owner, name, &mut hits, 0);
        }
        if types_only {
            hits.entities.retain(|&entity| {
                self.nodes
                    .get(entity)
                    .is_some_and(|node| self.is_kind_of(node, |rules| rules.owner_kinds))
            });
        }
        hits.entities
    }

    /// What the first names of `path` name where `from` is, in a language of
    /// namespaces, and the rest of the path below it: its first name in the
    /// nearest owner around `from` that has it, else in an owner the file
    /// opens, else as much of the path as starts with a namespace.
    fn found_outward<'p>(
        &self,
        from: usize,
        path: &'p str,
        types_only: bool,
    ) -> (Vec<usize>, &'p str) {
        let Some(state) = self
            .nodes
            .get(from)
            .and_then(|node| self.files.get(node.file.as_str()))
        else {
            return (Vec::new(), "");
        };
        let scope = state.scope;
        let (root, rest) = path.split_once('.').unwrap_or((path, ""));
        let opened = state.opened.owners.iter().copied();
        if let Some(found) = self
            .owners_around(from)
            .chain(opened)
            .map(|key| self.members_at(scope, key, root, types_only))
            .find(|found| !found.is_empty())
        {
            return (found, rest);
        }
        let renamed = state.opened.renamed.get(root).copied();
        // An alias of a type leaves the rest of the path to its members.
        if let Some(target) = renamed {
            let found = self.declared_at(scope, target);
            if !found.is_empty() {
                return (found, rest);
            }
        }
        path.match_indices('.')
            .map(|(at, _)| at)
            .chain([path.len()])
            .skip(1)
            .find_map(|end| {
                let below = path.get(root.len()..end)?;
                let rest = path.get(end + 1..).unwrap_or_default();
                let found = match renamed {
                    Some(target) => self.declared_at(scope, &format!("{target}{below}")),
                    None => self.owners_around(from).find_map(|key| {
                        let separator = if key.is_empty() { "" } else { "." };
                        let found =
                            self.declared_at(scope, &format!("{key}{separator}{root}{below}"));
                        (!found.is_empty()).then_some(found)
                    })?,
                };
                (!found.is_empty()).then_some((found, rest))
            })
            .unwrap_or_default()
    }

    /// The entities whose whole path is `path`.
    fn declared_at(&self, scope: Scope, path: &str) -> Vec<usize> {
        match path.rsplit_once('.') {
            Some((owner, name)) => self.members.get(&(scope, owner, name)),
            None => self.top_level.get(&(scope, path)),
        }
        .cloned()
        .unwrap_or_default()
    }

    /// What the whole `path` names where `from` is, in a language of
    /// namespaces.
    fn entities_at(&self, from: usize, path: &str, types_only: bool) -> Vec<usize> {
        self.entities_past(from, path, types_only, &mut Vec::new())
    }

    /// `entities_at`, without what those in `followed` lead to.
    fn entities_past(
        &self,
        from: usize,
        path: &str,
        types_only: bool,
        followed: &mut Vec<usize>,
    ) -> Vec<usize> {
        let (mut found, rest) = self.found_outward(from, path, types_only);
        for name in rest.split('.').filter(|name| !name.is_empty()) {
            let mut hits = Hits::default();
            for holder in found
                .iter()
                .flat_map(|&entity| self.holders_past(entity, followed))
            {
                self.members(&holder, name, &mut hits, 0);
            }
            found = hits.entities;
        }
        found
    }

    /// The entities that declare the type `entity` is a part of, itself
    /// included.
    fn parts_of(&self, entity: usize) -> Vec<usize> {
        if self.has_namespaces(entity)
            && let Some((scope, key)) = self.owner_of(entity)
        {
            self.declared_at(scope, key)
        } else {
            vec![entity]
        }
    }

    /// What a field leads to, and the methods whose results a call leads to.
    fn step_of(&self, holder: &Holder<'a>, step: Step<&str>) -> (Vec<Holder<'a>>, Vec<usize>) {
        let (name, is_call) = match step {
            Step::Field(name) => {
                if let Holder::Module(scope, by_receiver) = holder
                    && let Some(offered) = self.offered(*scope, name)
                {
                    return (vec![Holder::Module(offered, *by_receiver)], Vec::new());
                }
                (name, false)
            }
            Step::Call(name) => (name, true),
            Step::Element => {
                let element = match holder {
                    Holder::Type(scope, key) => key
                        .strip_suffix("[]")
                        .map(|element| Holder::Type(*scope, Cow::Owned(element.to_owned())))
                        .into_iter()
                        .collect(),
                    Holder::Module(..) | Holder::Promise(_) | Holder::Super(..) => Vec::new(),
                };
                return (element, Vec::new());
            }
            Step::Pointee => {
                let pointee = match holder {
                    Holder::Type(scope, key) => {
                        let element = key.strip_suffix("[]").map(ToOwned::to_owned);
                        Holder::Type(*scope, element.map_or_else(|| key.clone(), Cow::Owned))
                    }
                    other => other.clone(),
                };
                return (vec![pointee], Vec::new());
            }
            // Awaiting what is no promise leaves it as it is.
            Step::Awaited => {
                let awaited = match holder {
                    Holder::Promise(value) => value.as_ref().clone(),
                    other => other.clone(),
                };
                return (vec![awaited], Vec::new());
            }
        };
        let mut hits = Hits::default();
        self.members(holder, name, &mut hits, 0);
        if is_call {
            return (Vec::new(), hits.entities);
        }
        let mut next = Vec::new();
        for entity in hits.entities {
            next.extend(self.entity_holders(entity));
        }
        for field in hits.fields {
            next.extend(self.type_holders(field.owner, &field.declared, field.offset));
        }
        (next, Vec::new())
    }

    /// The members and fields called `name` of `holder`: its own, those it
    /// inherits or takes on from the types it embeds, and those of the type
    /// a type alias names.
    fn members(&self, holder: &Holder<'a>, name: &str, hits: &mut Hits<'a>, depth: usize) {
        match holder {
            Holder::Module(scope, true) => {
                add(&mut hits.entities, self.by_receiver.get(&(*scope, name)));
            }
            Holder::Module(scope, false) => {
                add(&mut hits.entities, self.declared(*scope, name));
                if !hits.entities.is_empty() || depth >= 4 {
                    return;
                }
                if let Some(&(declaring, local)) = self.module_members.get(scope) {
                    let exported = Holder::Type(declaring, Cow::Borrowed(local));
                    self.members(&exported, name, hits, depth + 1);
                }
                // A module offered whole may offer the members of its export.
                for &(target, _) in self.stars.get(scope).into_iter().flatten() {
                    if hits.entities.is_empty() {
                        self.members(&Holder::Module(target, false), name, hits, depth + 1);
                    }
                }
            }
            Holder::Type(scope, key) => {
                self.own_members(*scope, key, name, hits);
                self.inherited_members(holder, 0, name, hits);
                if !hits.is_empty() || depth >= 4 {
                    return;
                }
                // A name the module offers as a module: its names.
                if let Some(namespace) = self.offered(*scope, key) {
                    self.members(&Holder::Module(namespace, false), name, hits, depth + 1);
                }
                for &(target, member) in self
                    .aliases
                    .get(&(*scope, key.as_ref()))
                    .into_iter()
                    .flatten()
                {
                    let (target, member) = self
                        .visible_name(target, member, target)
                        .unwrap_or((target, member));
                    let aliased = Holder::Type(target, Cow::Borrowed(member));
                    self.members(&aliased, name, hits, depth + 1);
                }
            }
            Holder::Super(own, skipped) => self.inherited_members(own, *skipped, name, hits),
            Holder::Promise(_) => {}
        }
    }

    /// The members and fields called `name` that `holder` inherits: the
    /// nearest supertypes that have the name hide the rest. The first
    /// `skipped` tiers are passed over.
    fn inherited_members(
        &self,
        holder: &Holder<'a>,
        skipped: usize,
        name: &str,
        hits: &mut Hits<'a>,
    ) {
        for tier in self.lineage(holder).iter().skip(skipped) {
            if !hits.is_empty() {
                return;
            }
            self.tier_members(tier, name, hits);
        }
    }

    /// The members and fields called `name` that one tier of supertypes declares.
    fn tier_members(&self, tier: &[Holder<'a>], name: &str, hits: &mut Hits<'a>) {
        for supertype in tier {
            if let Holder::Type(scope, key) = supertype {
                self.own_members(*scope, key, name, hits);
            }
        }
    }

    /// The supertypes whose members `holder` has, nearest tier first.
    fn lineage(&self, holder: &Holder<'a>) -> &[Vec<Holder<'a>>] {
        self.inherited.get(holder).map_or(&[], Vec::as_slice)
    }

    /// The types whose members `holder` takes on by embedding them, one
    /// tier per depth, shallowest first: Go promotes a member from the
    /// shallowest depth that has it, and the interfaces of one depth may
    /// each list it. With whether each embedding names a type of `declared`.
    fn embedded_lineage(
        &self,
        holder: &Holder<'a>,
        declared: &HashSet<(Scope, &str)>,
    ) -> (Vec<Vec<Holder<'a>>>, bool) {
        let mut tiers: Vec<Vec<Holder<'a>>> = Vec::new();
        let mut complete = true;
        let mut seen = HashSet::from([holder.clone()]);
        let start = [holder.clone()];
        let in_interface = self.interface_types.contains(holder);
        loop {
            let mut next = Vec::new();
            for current in tiers.last().map_or(&start[..], Vec::as_slice) {
                let Holder::Type(scope, key) = current else {
                    continue;
                };
                // A constraint's lone type term only restricts which types
                // match; what that type embeds is not part of the interface.
                if in_interface && !self.interface_types.contains(current) {
                    continue;
                }
                for field in self
                    .fields
                    .get(&(*scope, key.as_ref(), ""))
                    .into_iter()
                    .flatten()
                {
                    let named = self.type_holders(field.owner, &field.declared, 0);
                    complete &= named.iter().any(|named| match named {
                        Holder::Type(scope, key) => declared.contains(&(*scope, key.as_ref())),
                        Holder::Module(..) | Holder::Promise(_) | Holder::Super(..) => false,
                    });
                    for inner in named {
                        if seen.insert(inner.clone()) {
                            next.push(inner);
                        }
                    }
                }
            }
            if next.is_empty() {
                break;
            }
            tiers.push(next);
        }
        (tiers, complete)
    }

    /// The members and fields called `name` that a type declares itself.
    fn own_members(&self, scope: Scope, key: &str, name: &str, hits: &mut Hits<'a>) {
        add(
            &mut hits.entities,
            by_name(&self.members, name, |name| (scope, key, name)),
        );
        if let Some(fields) = self.fields.get(&(scope, key, name)) {
            hits.fields.extend(fields);
        }
    }

    /// The members called `name` of the nearest supertype of `entity`, itself
    /// included, that declares any.
    fn nearest_declared(&self, entity: usize, name: &str) -> Vec<usize> {
        if let Some(declared) = by_name(&self.children, name, |name| (entity, name)) {
            return declared.clone();
        }
        for holder in self.entity_holders(entity) {
            for tier in self.lineage(&holder) {
                let mut hits = Hits::default();
                self.tier_members(tier, name, &mut hits);
                if !hits.entities.is_empty() {
                    return hits.entities;
                }
            }
        }
        Vec::new()
    }

    /// Of the functions among `entities`, keeps those that take `arguments`
    /// arguments, if any does: a call can also leave out those with a default
    /// or spread several over one parameter.
    fn keep_taking(&self, arguments: usize, entities: &mut Vec<usize>) {
        let takes = |entity: usize| -> Option<bool> {
            let node = self.nodes.get(entity)?;
            let language = self.files.get(node.file.as_str())?.language;
            let parameters = language.parameter_count(&node.name)?;
            // What a function declared for a type is called on can be its
            // first argument.
            let is_extension = self.types.owners.contains_key(&entity);
            Some(parameters == arguments || is_extension && parameters == arguments + 1)
        };
        if entities.iter().any(|&entity| takes(entity) == Some(true)) {
            entities.retain(|&entity| takes(entity) != Some(false));
        }
    }

    /// The members of the nearest supertype of `supertype`, itself included,
    /// that `member` of a subtype stands in for: those of its name, else of
    /// what a use calls it.
    fn dispatching(&self, supertype: usize, member: usize) -> Vec<usize> {
        let Some(node) = self.nodes.get(member) else {
            return Vec::new();
        };
        let Some(state) = self.files.get(node.file.as_str()) else {
            return Vec::new();
        };
        let mut declared = state
            .names_of(node)
            .map(|name| self.nearest_declared(supertype, name))
            .find(|declared| !declared.is_empty())
            .unwrap_or_default();
        if let Some(parameters) = state.language.parameter_count(&node.name) {
            self.keep_taking(parameters, &mut declared);
        }
        declared
    }

    /// What the bare `name` names at `offset` of the file of `from`.
    fn bare(&self, from: usize, name: &str, offset: usize, found: &mut Vec<usize>) {
        let Some(node) = self.nodes.get(from) else {
            return;
        };
        let Some(state) = self.files.get(node.file.as_str()) else {
            return;
        };
        if state.has_namespaces() {
            if !self.in_functions(from, name, found) {
                found.extend(self.entities_at(from, name, false));
            }
            return;
        }
        let mut from = from;
        for scope in self.scopes_seen(state.language, self.scope_inside(from)) {
            let imported = state.imports.name(name, scope, offset);
            if let Some((target, imported)) = imported {
                add(found, self.top_level.get(&(target, imported)));
                return;
            }
            if self.in_file(from, scope, name, found) {
                return;
            }
            let declared = self
                .open_globs(state, name, scope, offset)
                .find_map(|module| self.visible_name(module, name, scope));
            if let Some(declared) = declared {
                add(found, self.top_level.get(&declared));
                return;
            }
            if state.imports.module(name, scope, offset).is_some() {
                return;
            }
            // The next scope is seen from where this one is declared.
            if let Some(&(_, declaration)) = self.outer.get(&scope) {
                from = self.parent(declaration).unwrap_or(declaration);
            }
        }
    }

    /// Whether code of `file` in `scope` gets `name` from one place only: with
    /// two imports of it, or an import and a declaration, only one of which can
    /// hold at a time, what the name leads to is not all it can mean. The
    /// nearest scope that has the name decides, as its names are seen inside
    /// or brought in by a glob.
    fn has_one_source(&self, file: &str, scope: Scope<'a>, name: &str) -> bool {
        let Some(state) = self.files.get(file) else {
            return false;
        };
        for scope in self.scopes_around(scope) {
            let state = self.nesting_file(scope).unwrap_or(state);
            let imports = state.imports.sources.get(name).map_or(0, |sources| {
                sources.iter().filter(|entry| entry.scope == scope).count()
            });
            let is_declared = self.top_level.contains_key(&(scope, name));
            if imports > 0 || is_declared {
                return imports == 0 || imports == 1 && !is_declared;
            }
        }
        true
    }

    /// What `name` names in the functions around `from`, else among what
    /// `scope` declares. Whether anything declares it.
    fn in_file(&self, from: usize, scope: Scope, name: &str, found: &mut Vec<usize>) -> bool {
        self.in_functions(from, name, found)
            || add(found, by_name(&self.top_level, name, |name| (scope, name)))
    }

    /// What `name` names in the functions around `from` (members of an owner
    /// are not reached by bare name): the nearest function that declares it
    /// shadows the others. Whether any declares it.
    fn in_functions(&self, from: usize, name: &str, found: &mut Vec<usize>) -> bool {
        let kinds = self
            .nodes
            .get(from)
            .and_then(|node| self.files.get(node.file.as_str()))
            .map_or(&[][..], |state| state.language.rules().member_only_kinds());
        for enclosing in std::iter::once(from)
            .chain(self.ancestors(from))
            .take_while(|enclosing| !self.inline.contains_key(enclosing))
        {
            let is_owner = self
                .nodes
                .get(enclosing)
                .is_some_and(|node| kinds.contains(&node.kind.as_str()));
            if is_owner {
                continue;
            }
            // A method of an object is reached through it, not by its name.
            let declared: Vec<usize> = by_name(&self.children, name, |name| (enclosing, name))
                .into_iter()
                .flatten()
                .copied()
                .filter(|&child| {
                    self.nodes
                        .get(child)
                        .is_some_and(|node| node.kind != "method")
                })
                .collect();
            if add(found, Some(declared)) {
                return true;
            }
        }
        false
    }

    /// The specs of an interface and of the interfaces it embeds that the
    /// tree declares.
    fn all_specs(
        &self,
        interface: &Holder<'a>,
        interfaces: &HashMap<(Scope, &str), Vec<usize>>,
    ) -> Vec<usize> {
        let mut specs = Vec::new();
        for holder in std::iter::once(interface).chain(self.lineage(interface).iter().flatten()) {
            if let Holder::Type(scope, key) = holder {
                specs.extend(
                    interfaces
                        .get(&(*scope, key.as_ref()))
                        .into_iter()
                        .flatten(),
                );
            }
        }
        specs
    }

    /// The type each declared type is defined as, past the declared types
    /// that is defined as in turn (Go's `type Total Count` and
    /// `type Count int` as `int`), with the entity that spells it.
    fn underlying_types(&self) -> FastMap<Holder<'a>, (usize, &'a str)> {
        let defined: FastMap<Holder<'a>, (usize, &'a str)> = self
            .types
            .underlying
            .iter()
            .flat_map(|(&entity, spelled)| {
                self.entity_holders(entity)
                    .into_iter()
                    .map(move |holder| (holder, (entity, spelled.as_str())))
            })
            .collect();
        defined
            .iter()
            .map(|(holder, &(mut entity, mut spelled))| {
                // Bounded, as a cycle of definitions would never end.
                for _ in 0..defined.len() {
                    let Some(&next) = self
                        .type_holders(entity, spelled, 0)
                        .iter()
                        .find_map(|named| defined.get(named))
                    else {
                        break;
                    };
                    (entity, spelled) = next;
                }
                (holder.clone(), (entity, spelled))
            })
            .collect()
    }

    /// The type elements that restrict the interface they are in to the
    /// types their terms name (Go constraints), each as those types and the
    /// underlying types it approximates: the ones none of whose terms is an
    /// interface, which would let in more.
    fn restricting_elements(
        &self,
        underlying: &FastMap<Holder<'a>, (usize, &'a str)>,
    ) -> FastMap<Holder<'a>, Vec<Admitted<'a>>> {
        let is_interface = |holder: &Holder<'a>| {
            self.interface_types.contains(holder)
                || underlying.get(holder).is_some_and(|&(entity, spelled)| {
                    self.type_holders(entity, spelled, 0)
                        .iter()
                        .any(|named| self.interface_types.contains(named))
                })
        };
        let mut restricting: FastMap<Holder<'a>, Vec<Admitted<'a>>> = FastMap::default();
        for (owner, element) in &self.types.type_elements {
            let named: Vec<Holder<'a>> = element
                .terms
                .iter()
                .flat_map(|term| self.type_holders(*owner, term, 0))
                .collect();
            if named.iter().any(is_interface) {
                continue;
            }
            for holder in self.entity_holders(*owner) {
                restricting.entry(holder).or_default().push(Admitted {
                    named: named.clone(),
                    element,
                });
            }
        }
        restricting
    }

    /// A type has the members of an interface when it has a method of each
    /// of its names (Go): the interface's members dispatch to them.
    fn structural_dispatch(&self, dispatchers: &mut [BTreeSet<usize>]) {
        type Owner<'k> = (Scope<'k>, &'k str);
        let mut interfaces: HashMap<Owner, Vec<usize>> = HashMap::new();
        let mut methods: HashMap<Owner, HashMap<&str, Vec<usize>>> = HashMap::new();
        for (&(scope, key, name), indices) in &self.members {
            for &index in indices {
                let Some(node) = self.nodes.get(index) else {
                    continue;
                };
                let structural = self
                    .files
                    .get(node.file.as_str())
                    .is_some_and(|state| state.language.rules().structural_interfaces);
                if !structural {
                    continue;
                }
                if node.declared_only {
                    interfaces.entry((scope, key)).or_default().push(index);
                } else {
                    methods
                        .entry((scope, key))
                        .or_default()
                        .entry(name)
                        .or_default()
                        .push(index);
                }
            }
        }
        // Kept apart until all are known, as each reads only the methods the
        // types it embeds declare themselves.
        let mut promoted_sets = Vec::new();
        for &(scope, key, _) in self.fields.keys().filter(|(_, _, name)| name.is_empty()) {
            let holder = Holder::Type(scope, Cow::Borrowed(key));
            if self.interface_types.contains(&holder) {
                continue;
            }
            let mut settled: HashSet<&str> = methods
                .get(&(scope, key))
                .into_iter()
                .flat_map(HashMap::keys)
                .copied()
                .collect();
            let mut shallower = vec![&holder];
            let mut promoted: HashMap<&str, Vec<usize>> = HashMap::new();
            // Go promotes each method from the shallowest depth that has it,
            // unless two types or a field of that depth or above have it. An
            // embedded interface gives the names of all its specs, those of
            // the interfaces it embeds too, with no method to link.
            for tier in self.lineage(&holder) {
                let mut given: HashMap<&str, Option<Vec<usize>>> = HashMap::new();
                for supertype in tier {
                    let Holder::Type(scope, key) = supertype else {
                        continue;
                    };
                    let declared = methods
                        .get(&(*scope, key.as_ref()))
                        .into_iter()
                        .flatten()
                        .map(|(&name, found)| (name, found.clone()));
                    let specs = self
                        .interface_types
                        .contains(supertype)
                        .then(|| self.all_specs(supertype, &interfaces))
                        .into_iter()
                        .flatten()
                        .filter_map(|spec| self.nodes.get(spec))
                        .map(|spec| (spec.name.as_str(), Vec::new()));
                    for (name, found) in declared.chain(specs) {
                        if !settled.contains(name) {
                            given
                                .entry(name)
                                .and_modify(|given| *given = None)
                                .or_insert(Some(found));
                        }
                    }
                }
                shallower.extend(tier);
                for (name, found) in given {
                    settled.insert(name);
                    if let Some(found) = found
                        && !shallower.iter().any(|holder| {
                            matches!(holder, Holder::Type(scope, key)
                                if self.fields.contains_key(&(*scope, key.as_ref(), name)))
                        })
                    {
                        promoted.insert(name, found);
                    }
                }
            }
            promoted_sets.push(((scope, key), promoted));
        }
        for (owner, promoted) in promoted_sets {
            methods.entry(owner).or_default().extend(promoted);
        }
        let mut having: HashMap<&str, Vec<Owner>> = HashMap::new();
        for (&owner, named) in &methods {
            for &name in named.keys() {
                having.entry(name).or_default().push(owner);
            }
        }
        let underlying = self.underlying_types();
        let restricting = self.restricting_elements(&underlying);
        for &(scope, key) in interfaces.keys() {
            let interface = Holder::Type(scope, Cow::Borrowed(key));
            // What a type must have is unknown when it embeds a type outside
            // the tree.
            if self.embeds_outside.contains(&interface) {
                continue;
            }
            let specs = &self.all_specs(&interface, &interfaces);
            let elements: Vec<&Admitted> = std::iter::once(&interface)
                .chain(self.lineage(&interface).iter().flatten())
                .filter_map(|holder| restricting.get(holder))
                .flatten()
                .collect();
            let names: Vec<&str> = specs
                .iter()
                .filter_map(|&spec| self.nodes.get(spec).map(|node| node.name.as_str()))
                .collect();
            let Some(candidates) = names
                .iter()
                .filter_map(|name| having.get(name))
                .min_by_key(|owners| owners.len())
            else {
                continue;
            };
            for owner in candidates {
                let Some(named) = methods.get(owner) else {
                    continue;
                };
                let holder = Holder::Type(owner.0, Cow::Borrowed(owner.1));
                let defined_as = underlying.get(&holder).map(|&(_, spelled)| spelled);
                if !names.iter().all(|name| named.contains_key(name))
                    || !elements
                        .iter()
                        .all(|element| element.admits(&holder, defined_as))
                {
                    continue;
                }
                for &spec in specs {
                    let name = self.nodes.get(spec).map_or("", |node| node.name.as_str());
                    for &method in named.get(name).into_iter().flatten() {
                        // A promoted method is reached through each type that
                        // embeds it as well as its own.
                        if let Some(method_dispatchers) = dispatchers.get_mut(method) {
                            method_dispatchers.insert(spec);
                        }
                    }
                }
            }
        }
    }

    fn dependents(&self, parsed: &'a [Parsed]) -> Edges {
        let mut dependents = vec![BTreeSet::new(); self.nodes.len()];
        let mut dispatchers = vec![BTreeSet::new(); self.nodes.len()];
        let can_use = |from: usize, target: usize| {
            target != from
                && !self.contains_owner(from, target)
                && !self.contains_owner(target, from)
        };
        let links = |from: usize,
                     targets: &[usize],
                     is_static: bool,
                     edges: &mut Vec<(usize, usize, bool)>| {
            edges.extend(
                targets
                    .iter()
                    .copied()
                    .filter(|&target| can_use(from, target))
                    .map(|target| (target, from, is_static)),
            );
        };
        // Whole files, so that each file's references share a memo.
        let chunk_size = parsed
            .iter()
            .map(|file| file.references.len())
            .sum::<usize>()
            .div_ceil(RESOLVE_CHUNKS)
            .max(1);
        let mut in_chunk = 0;
        let chunks: Vec<_> = parsed
            .split_inclusive(|file| {
                in_chunk += file.references.len();
                let is_full = in_chunk >= chunk_size;
                if is_full {
                    in_chunk = 0;
                }
                is_full
            })
            .collect();
        let resolved = map_in_parallel(&chunks, |chunk| {
            let mut session = Session::new(self);
            let mut found = Vec::new();
            let mut edges = Vec::new();
            let mut recursive = Vec::new();
            let mut known = Vec::new();
            for file in *chunk {
                let mut known_here = Vec::new();
                for reference in &file.references {
                    let Some(from) = file.extents.holder(reference.offset) else {
                        continue;
                    };
                    found.clear();
                    session.resolve(from, reference, &file.names, &mut found);
                    // Only a call on its own receiver can dispatch to an
                    // override.
                    if matches!(
                        &reference.qualifier,
                        Qualifier::Chain(Chain { start: Start::Own, steps }) if steps.is_empty()
                    ) && found.contains(&from)
                    {
                        recursive.push(from);
                    }
                    // A lexical `super` names one method; Python's follows the
                    // instance's method resolution order and can reach an
                    // override in a sibling class, so it dispatches.
                    let is_static = matches!(
                        &reference.qualifier,
                        Qualifier::Chain(Chain { start: Start::Super(_), steps }) if steps.is_empty()
                    ) && file.language.rules().lexical_super;
                    links(from, &found, is_static, &mut edges);
                    let name = file.names.get(reference.name);
                    if matches!(reference.qualifier, Qualifier::None)
                        && file.language.rules().resolves_calls
                        && !found.is_empty()
                        && found.iter().all(|&target| {
                            can_use(from, target)
                                && self.nodes.get(target).is_some_and(|node| {
                                    !self.is_kind_of(node, |rules| rules.redefined_kinds)
                                })
                        })
                        && self.has_one_source(&file.path, self.scope_inside(from), name)
                    {
                        known_here.push(reference.offset);
                    }
                }
                known_here.sort_unstable();
                known.push((file.path.clone(), known_here));
            }
            (edges, recursive, known)
        });
        let mut known = Vec::new();
        let (resolved, recursive): (Vec<_>, Vec<_>) = resolved
            .into_iter()
            .map(|(edges, recursive, known_here)| {
                known.extend(known_here);
                (edges, recursive)
            })
            .unzip();
        let mut recursive: Vec<usize> = recursive.into_iter().flatten().collect();
        recursive.sort_unstable();
        recursive.dedup();
        let mut alias_edges = Vec::new();
        for &(holder, (scope, member)) in &self.alias_entities {
            links(
                holder,
                self.declared(scope, member).unwrap_or_default(),
                false,
                &mut alias_edges,
            );
        }
        let mut statics = vec![BTreeSet::new(); self.nodes.len()];
        for (target, from, is_static) in resolved.into_iter().flatten().chain(alias_edges) {
            let (Some(set), Some(static_set)) =
                (dependents.get_mut(target), statics.get_mut(target))
            else {
                continue;
            };
            let is_new = set.insert(from);
            if !is_static {
                static_set.remove(&from);
            } else if is_new {
                static_set.insert(from);
            }
        }
        // A member of a supertype dispatches to the members of its subtypes
        // that have its name: a call of it can reach them. A constructor
        // initialises a value of its own type only.
        let mut members_of_parent: HashMap<usize, Vec<usize>> = HashMap::new();
        for (index, node) in self.nodes.iter().enumerate() {
            if let Some(parent) = self.parent(index)
                && !self.files.get(node.file.as_str()).is_some_and(|state| {
                    state
                        .language
                        .rules()
                        .constructor_members
                        .contains(&node.name.as_str())
                })
            {
                members_of_parent.entry(parent).or_default().push(index);
            }
        }
        for (subtype, supertype) in &self.supertypes {
            for member in self
                .parts_of(*subtype)
                .iter()
                .filter_map(|part| members_of_parent.get(part))
                .flatten()
                .copied()
            {
                for declared in self.dispatching(*supertype, member) {
                    if let Some(member_dispatchers) = dispatchers.get_mut(member) {
                        member_dispatchers.insert(declared);
                    }
                }
            }
        }
        self.structural_dispatch(&mut dispatchers);
        let listed = |sets: Vec<BTreeSet<usize>>| -> Vec<Vec<usize>> {
            sets.into_iter()
                .map(|set| set.into_iter().collect())
                .collect()
        };
        Edges {
            dependents: listed(dependents),
            dispatchers: listed(dispatchers),
            statics: listed(statics),
            recursive,
            known,
        }
    }
}

impl<'a> Deref for Session<'_, 'a> {
    type Target = Resolver<'a>;

    fn deref(&self) -> &Resolver<'a> {
        self.resolver
    }
}

impl<'a> Session<'_, 'a> {
    /// Of `entities`, which the file of `from` names, keeps those it can mean:
    /// what it sees, and what defines a function or a variable that it sees
    /// declared or is of a type that it is told exists.
    fn keep_seen(&mut self, from: usize, entities: &mut Vec<usize>) {
        let resolver = self.resolver;
        let nodes = resolver.nodes;
        let Some(file) = nodes.get(from).map(|node| node.file.as_str()) else {
            return;
        };
        let file_of = |entity: usize| nodes.get(entity).map_or("", |node| node.file.as_str());
        if entities.iter().all(|&entity| file_of(entity) == file)
            || !resolver
                .files
                .get(file)
                .is_some_and(|state| state.language.rules().sees_included_only)
        {
            return;
        }
        let seen = match &mut self.memo.seen {
            Some((of, seen)) if *of == file => &*seen,
            stale => &stale.insert((file, resolver.seen_by(file))).1,
        };
        let visible: Vec<usize> = entities
            .iter()
            .copied()
            .filter(|&entity| seen.files.contains(file_of(entity)))
            .collect();
        let is_only = entities.len() == 1;
        entities.retain(|&entity| {
            seen.files.contains(file_of(entity))
                || visible
                    .iter()
                    .any(|&prototype| resolver.defines(entity, prototype))
                || is_only
                    && nodes.get(entity).is_some_and(|node| {
                        seen.forward_declared.contains(node.name.as_str())
                            && resolver.is_kind_of(node, |rules| rules.owner_kinds)
                    })
        });
    }

    /// The types the functions `callees` return: as declared, else the one
    /// their `return`s agree on.
    fn returned_holders(&mut self, callees: &[usize]) -> Vec<Holder<'a>> {
        let mut found = Vec::new();
        for &callee in callees {
            let returned = match self.resolver.declared_holders(callee) {
                Some(declared) => declared,
                None => self.inferred_holders(callee),
            };
            if self.types.promised.contains(&callee) {
                found.extend(
                    returned
                        .into_iter()
                        .map(|holder| Holder::Promise(Box::new(holder))),
                );
            } else {
                found.extend(returned);
            }
        }
        found
    }

    /// What the `return`s of `function` agree on. A function that, through
    /// its returns, leads back to itself has no type, so what it and the
    /// functions in the cycle are told does not depend on which is asked
    /// first.
    fn inferred_holders(&mut self, function: usize) -> Vec<Holder<'a>> {
        if let Some(known) = self.memo.inferred.get(&function) {
            return known.clone();
        }
        let resolver = self.resolver;
        let Some(values) = resolver.types.returned.get(&function) else {
            return Vec::new();
        };
        self.memo.inferred.insert(function, Vec::new());
        let holders = self.agreed_holders(function, values).unwrap_or_default();
        self.memo.inferred.insert(function, holders.clone());
        holders
    }

    /// What every one of `values`, the returns of `function`, leads to.
    fn agreed_holders(
        &mut self,
        function: usize,
        values: &[(usize, Chain<Name>)],
    ) -> Option<Vec<Holder<'a>>> {
        let mut agreed: Option<Vec<Holder<'a>>> = None;
        let names = self
            .nodes
            .get(function)
            .and_then(|node| self.files.get(node.file.as_str()))?
            .names;
        for (offset, value) in values {
            let start = value.start.map(|name| names.get(name));
            let steps = value
                .steps
                .iter()
                .map(|step| step.map(|name| names.get(name)));
            let (mut holders, _) = self.follow(function, start, steps, *offset, false);
            if let Some(previous) = &agreed {
                holders.retain(|holder| previous.contains(holder));
            }
            if holders.is_empty() {
                return None;
            }
            agreed = Some(holders);
        }
        agreed
    }

    fn resolve(
        &mut self,
        from: usize,
        reference: &Reference<Name>,
        names: &'a Names,
        found: &mut Vec<usize>,
    ) {
        let (name, offset) = (names.get(reference.name), reference.offset);
        match &reference.qualifier {
            // A member called like a type is none.
            Qualifier::None if reference.used_as == UsedAs::Type => {
                found.extend(self.entities_at(from, name, true));
            }
            Qualifier::None => self.bare(from, name, offset, found),
            Qualifier::Path(path) => {
                let start = Start::Named(names.get(*path));
                self.through(from, start, [], offset, name, true, found);
            }
            Qualifier::Chain(Chain { start, steps }) => {
                let start = start.map(|name| names.get(name));
                let steps = steps.iter().map(|step| step.map(|name| names.get(name)));
                self.through(from, start, steps, offset, name, false, found);
            }
        }
        self.keep_seen(from, found);
        found.retain(|&entity| {
            self.nodes.get(entity).is_some_and(|node| {
                self.files
                    .get(node.file.as_str())
                    .is_some_and(|state| !state.is_namespace(node))
            })
        });
        if let UsedAs::Call(arguments) = reference.used_as {
            self.keep_taking(arguments, found);
        }
    }

    /// `name` of what the value `start` and its `steps` lead to.
    #[expect(clippy::too_many_arguments)]
    fn through(
        &mut self,
        from: usize,
        start: Start<&'a str>,
        steps: impl IntoIterator<Item = Step<&'a str>>,
        offset: usize,
        name: &str,
        is_path: bool,
        found: &mut Vec<usize>,
    ) {
        let (holders, used) = self.follow(from, start, steps, offset, is_path);
        found.extend(used);
        for holder in &holders {
            let mut hits = Hits::default();
            self.members(holder, name, &mut hits, 0);
            if is_path
                && hits.is_empty()
                && let Holder::Module(scope, _) = holder
            {
                let imported = self.imported_entities(*scope, name, self.scope_inside(from));
                add(&mut hits.entities, imported);
            }
            if !hits.entities.is_empty() {
                found.extend(hits.entities);
                return;
            }
            // A field is read through the type that declares it.
            if !hits.fields.is_empty() {
                found.extend(hits.fields.iter().map(|field| field.owner));
                return;
            }
        }
    }

    /// What the value `start` and its `steps` lead to, and the entities its
    /// start names.
    fn follow(
        &mut self,
        from: usize,
        start: Start<&'a str>,
        steps: impl IntoIterator<Item = Step<&'a str>>,
        offset: usize,
        is_path: bool,
    ) -> (Vec<Holder<'a>>, Vec<usize>) {
        let Some(node) = self.nodes.get(from) else {
            return (Vec::new(), Vec::new());
        };
        let (mut holders, used) = self.start_holders(from, node, start, offset, is_path);
        for step in steps {
            holders = self.step(&holders, step);
        }
        (holders, used)
    }

    /// What a chain starts from, and the entities its start names.
    fn start_holders(
        &mut self,
        from: usize,
        node: &Node,
        start: Start<&'a str>,
        offset: usize,
        is_path: bool,
    ) -> (Vec<Holder<'a>>, Vec<usize>) {
        let file = node.file.as_str();
        let own = || {
            self.own_type(from)
                .map(|(scope, key)| Holder::Type(scope, Cow::Borrowed(key)))
        };
        match start {
            Start::Own => (own().into_iter().collect(), Vec::new()),
            // `super(T, self)` searches the owner's lineage after `T`; a `T`
            // that is neither the owner nor one of its supertypes is not
            // followed.
            Start::Super(after) => {
                let holder = own().and_then(|own| {
                    let skipped = match after {
                        None => 0,
                        Some(spelled) => {
                            let named = self.type_holders(from, spelled, offset);
                            if named.contains(&own) {
                                0
                            } else {
                                self.lineage(&own).iter().position(|tier| {
                                    tier.iter().any(|supertype| named.contains(supertype))
                                })? + 1
                            }
                        }
                    };
                    Some(Holder::Super(Box::new(own), skipped))
                });
                (holder.into_iter().collect(), Vec::new())
            }
            Start::Type(spelled) => (self.type_holders(from, spelled, offset), Vec::new()),
            Start::Returned(callee) => {
                let callees = self.entities_named(from, callee, offset);
                (self.returned_holders(&callees), Vec::new())
            }
            Start::Named(path) => self.named_holders(from, file, path, offset, is_path),
            Start::Module(spelled) => {
                let by_receiver = self
                    .resolver
                    .files
                    .get(file)
                    .is_some_and(FileState::exports_by_receiver);
                (
                    self.loaded(file, self.scope_inside(from), spelled)
                        .map(|module| Holder::Module(module, by_receiver))
                        .into_iter()
                        .collect(),
                    Vec::new(),
                )
            }
        }
    }

    /// The module of the tree the spelling `spelled` loads in `scope` of
    /// `file`.
    fn loaded(&mut self, file: &str, scope: Scope<'a>, spelled: &'a str) -> Option<Scope<'a>> {
        let resolver = self.resolver;
        let (&file, _) = resolver.files.get_key_value(file)?;
        *self
            .memo
            .loaded
            .entry((file, scope, spelled))
            .or_insert_with(|| resolver.module_from(file, scope, spelled))
    }

    /// The holders a name or a path of names can be: an owner spelled so, an
    /// imported name or module, the entities the first name stands for, and,
    /// for a path, the modules of the tree.
    fn named_holders(
        &mut self,
        from: usize,
        file: &str,
        path: &'a str,
        offset: usize,
        is_path: bool,
    ) -> (Vec<Holder<'a>>, Vec<usize>) {
        if self.has_namespaces(from) {
            let (used, rest) = self.found_outward(from, path, false);
            // A field that is no entity.
            if used.is_empty()
                && let Some((scope, key)) = self.own_type(from)
            {
                let own = vec![Holder::Type(scope, Cow::Borrowed(key))];
                return (self.fields_below(own, path), used);
            }
            let holders = used
                .iter()
                .flat_map(|&entity| self.entity_holders(entity))
                .collect();
            return (self.fields_below(holders, rest), used);
        }
        let scope = self.scope_inside(from);
        let (root, rest) = path.split_once('.').unwrap_or((path, ""));
        let mut holders = self.spelled_types(scope, path);
        let state = self.resolver.files.get(file);
        let by_receiver = state.is_some_and(FileState::exports_by_receiver);
        let mut imported = false;
        // What a path names below an imported module.
        let mut below_import = Vec::new();
        // What an imported name stands for, with the fields below it.
        let mut values = None;
        if let Some(state) = state {
            if let Some(target) = state.imports.module(path, scope, offset) {
                holders.push(Holder::Module(target, by_receiver));
                imported = true;
            } else if let Some(target) = self.imported_path(state, path, scope, offset) {
                if let PathTarget::Declared { scope, name, rest } = target {
                    if is_path && name != root {
                        add(&mut below_import, self.declared(scope, name));
                    }
                    let declared = self.declared(scope, name).into_iter().flatten();
                    let holders = declared
                        .flat_map(|&entity| self.entity_holders(entity))
                        .collect();
                    values = Some((holders, rest));
                }
                holders.push(target.holder(by_receiver));
                imported = true;
            }
        }
        if let Some((values, rest)) = values {
            holders.extend(self.fields_below(values, rest));
        }
        let mut roots = Vec::new();
        self.bare(from, root, offset, &mut roots);
        let named = roots
            .iter()
            .flat_map(|&entity| self.entity_holders(entity))
            .collect();
        holders.extend(self.fields_below(named, rest));
        let mut used = roots;
        used.extend(below_import);
        if is_path
            && !imported
            && let Some((target, below)) = self
                .loaded(file, scope, path)
                .map(|module| (module, ""))
                .or_else(|| through_modules(path, |module| self.loaded(file, scope, module)))
        {
            if let Some(first) = below.split('.').next().filter(|first| !first.is_empty())
                && !add(&mut used, self.declared(target, first))
            {
                add(&mut used, self.imported_entities(target, first, scope));
            }
            // What an inline module re-exports is code of its own.
            if target.is_inline()
                && let Some(&(_, module)) = self.outer.get(&target)
            {
                used.push(module);
            }
            holders.push(self.module_path(target, below, scope).holder(by_receiver));
        }
        (holders, used)
    }

    /// What the fields of the path `rest` lead to from `holders`.
    fn fields_below(&mut self, mut holders: Vec<Holder<'a>>, rest: &'a str) -> Vec<Holder<'a>> {
        for segment in rest.split('.').filter(|segment| !segment.is_empty()) {
            holders = self.step(&holders, Step::Field(segment));
        }
        holders
    }

    /// The functions the callee path `callee` names where `from` is.
    fn entities_named(&mut self, from: usize, callee: &'a str, offset: usize) -> Vec<usize> {
        // Where the file has imports of a function only, the offset decides.
        let scoped = self
            .nodes
            .get(from)
            .and_then(|node| self.files.get(node.file.as_str()))
            .is_some_and(|state| state.imports.has_scoped());
        let key = (from, callee, if scoped { offset } else { 0 });
        if let Some(known) = self.memo.callees.get(&key) {
            return known.clone();
        }
        let (path, name) = callee.rsplit_once('.').unwrap_or(("", callee));
        let mut found = Vec::new();
        match path {
            _ if self.has_namespaces(from) => self.bare(from, callee, offset, &mut found),
            "" => self.bare(from, name, offset, &mut found),
            "Self" => self.through(from, Start::Own, [], offset, name, false, &mut found),
            path => {
                let start = Start::Named(path);
                self.through(from, start, [], offset, name, true, &mut found);
            }
        }
        self.keep_seen(from, &mut found);
        self.memo.callees.insert(key, found.clone());
        found
    }

    /// What a field or the result of a method of the first of `holders` that
    /// has it leads to, or what each of them leaves when awaited or points to.
    fn step(&mut self, holders: &[Holder<'a>], step: Step<&'a str>) -> Vec<Holder<'a>> {
        let mut each = Vec::new();
        for holder in holders {
            let key = (holder.clone(), step);
            let next = if let Some(known) = self.memo.steps.get(&key) {
                known.clone()
            } else {
                let (mut next, called) = self.resolver.step_of(holder, step);
                next.extend(self.returned_holders(&called));
                self.memo.steps.insert(key, next.clone());
                next
            };
            if matches!(step, Step::Awaited | Step::Pointee) {
                each.extend(next);
            } else if !next.is_empty() {
                return next;
            }
        }
        each
    }
}

/// The longest shorter prefix of `path` (`crate.a.Cart`) that `resolve`
/// finds a module of the tree for, with the rest of the path below it.
fn through_modules<'a, 'p>(
    path: &'p str,
    mut resolve: impl FnMut(&'p str) -> Option<Scope<'a>>,
) -> Option<(Scope<'a>, &'p str)> {
    path.rmatch_indices('.').find_map(|(at, _)| {
        let module = resolve(path.get(..at)?)?;
        Some((module, path.get(at + 1..)?))
    })
}

#[cfg(test)]
mod tests;
