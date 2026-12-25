//! The impact graph of a working tree: entities from our extraction, and an
//! edge from an entity to each entity its own source (without its children's)
//! uses. A use is resolved through what the file declares (its owner's
//! members, its imports, its own symbols), never by a bare name across the
//! tree: an unresolved use is no edge.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::hash::Hash;
use std::ops::{Deref, Range};
use std::path::Path;

use anyhow::Result;

use crate::FastMap;
use crate::extract::Entity;
use crate::impact::analysis::{Analysed, analyse};
use crate::impact::analysis_cache::analyse_cached;
use crate::impact::completeness::Words;
use crate::impact::source_tree::SourceTree;
use crate::languages::{
    Chain, Export, FileIndex, Implements, Import, Language, LanguagePlugin, Languages, Name, Names,
    Qualifier, ReadFile, Reference, Returned, Start, Step, TypeElement, UsedAs, signature_key,
};
use crate::parallel::map_in_parallel;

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
    tree_reads: BTreeMap<String, Option<u64>>,
}

/// The edges between entities, by entity index, as `Graph` keeps them.
struct Edges {
    dependents: Vec<Vec<usize>>,
    dispatchers: Vec<Vec<usize>>,
    statics: Vec<Vec<usize>>,
    recursive: Vec<usize>,
}

/// What a file contributes, until every file's entities are known.
struct Parsed {
    path: String,
    language: Language,
    imports: Vec<Import>,
    /// The modules whose names the file takes all of, each with the range
    /// it holds in.
    globs: Vec<(String, Option<Range<usize>>)>,
    /// See `References::module_files`.
    module_files: Vec<(String, String)>,
    /// Each with the entity that stands for it.
    exports: Vec<(Export, Option<usize>)>,
    declared_name: Option<String>,
    /// Its entities among the graph's.
    range: Range<usize>,
    extents: Extents,
    references: Vec<Reference<Name>>,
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
                    Some((path, languages.for_file(path, source)?, analysed?))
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
            parsed.push(Parsed {
                path: (*path).clone(),
                language,
                imports: found.imports,
                globs: found.globs,
                module_files: found.module_files,
                exports: found
                    .exports
                    .into_iter()
                    .map(|export| {
                        let holder = match &export {
                            Export::Alias {
                                offset: Some(offset),
                                ..
                            } => at(*offset),
                            _ => None,
                        };
                        (export, holder)
                    })
                    .collect(),
                declared_name,
                range: first..nodes.len(),
                extents,
                references: found.references,
                names,
            });
        }
        let mut files = FileIndex::new(
            languages,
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
        } = resolver.dependents(&parsed);
        let owners: Vec<_> = (0..nodes.len())
            .map(|index| resolver.owner(index))
            .collect();
        for (node, owner) in nodes.iter_mut().zip(owners) {
            node.owner = owner;
        }
        let tree_reads = files.into_tree_reads();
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
        let kinds = file.language.owner_kinds();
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
    /// The module a spelling loads, by file and spelling.
    loaded: FastMap<(&'a str, &'a str), Option<&'a str>>,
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
    keys: &'a Keys,
    types: &'a Types,
    /// Entities of no parent and no receiver that declare their name, by
    /// scope and name.
    top_level: FastMap<(&'a str, &'a str), Vec<usize>>,
    /// Entities of no parent that are stored in a table, by scope and name.
    by_receiver: FastMap<(&'a str, &'a str), Vec<usize>>,
    /// By scope, owner key and name.
    members: FastMap<(&'a str, &'a str, &'a str), Vec<usize>>,
    /// The fields of a type, by scope, owner key and name (empty for an
    /// embedded type, whose members the type takes on).
    fields: FastMap<(&'a str, &'a str, &'a str), Vec<&'a FieldDecl>>,
    /// Entities of a parent and no receiver, by parent and name.
    children: FastMap<(usize, &'a str), Vec<usize>>,
    /// The scope and name a scope offers a name as, by scope and name.
    aliases: FastMap<(&'a str, &'a str), Vec<(&'a str, &'a str)>>,
    /// The modules a scope offers under a name.
    namespaces: FastMap<(&'a str, &'a str), &'a str>,
    /// The scope and name of the declaration whose members a scope offers as
    /// its own.
    module_members: FastMap<&'a str, (&'a str, &'a str)>,
    /// The scopes whose names a scope offers whole.
    stars: FastMap<&'a str, Vec<(&'a str, Language)>>,
    /// The entities that stand for an alias, with what it names.
    alias_entities: Vec<(usize, (&'a str, &'a str))>,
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
    owner_types: FastMap<usize, (&'a str, &'a str)>,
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
    Type(&'a str, Cow<'a, str>),
    Module(&'a str, bool),
    Promise(Box<Holder<'a>>),
    Super(Box<Holder<'a>>, usize),
}

/// What a path of names leads to.
enum PathTarget<'a, 'p> {
    Module(&'a str),
    /// What `scope` declares as `name`, then the `rest` of the path below it.
    Declared {
        scope: &'a str,
        name: &'a str,
        rest: &'p str,
    },
    /// A path below the module `scope` that it declares nothing of.
    Spelled {
        scope: &'a str,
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
    language: Language,
    scope: &'a str,
    imports: FileImports<'a>,
    opened: Opened<'a>,
    names: &'a Names,
}

impl FileState<'_> {
    fn exports_by_receiver(&self) -> bool {
        self.language.module_rules().exports_by_receiver
    }

    fn has_namespaces(&self) -> bool {
        self.language.module_rules().namespace_kind.is_some()
    }

    /// Whether `node` only groups names: naming what is in it is no use of it.
    fn is_namespace(&self, node: &Node) -> bool {
        self.language.module_rules().namespace_kind == Some(node.kind.as_str())
    }

    /// The keys an entity of the file is kept under.
    fn names_of<'n>(&self, node: &'n Node) -> impl Iterator<Item = &'n str> {
        std::iter::once(node.name.as_str())
            .chain(self.language.names_in_uses(&node.kind, &node.name))
    }
}

/// A name that holds in a function or, without a range, in the whole file.
struct Scoped<T> {
    within: Option<Range<usize>>,
    value: T,
}

impl<T> Scoped<T> {
    fn holds(&self, offset: usize) -> bool {
        self.within
            .as_ref()
            .is_none_or(|within| within.contains(&offset))
    }

    /// How much of the file the entry holds in: the whole file is the most.
    fn span(&self) -> usize {
        self.within
            .as_ref()
            .map_or(usize::MAX, ExactSizeIterator::len)
    }
}

#[derive(Default)]
struct FileImports<'a> {
    /// Local name to the scope and name it was imported as.
    names: FastMap<&'a str, Vec<Scoped<(&'a str, &'a str)>>>,
    /// Local name to the scope of the module.
    modules: FastMap<&'a str, Vec<Scoped<&'a str>>>,
    /// The scopes of the modules whose names the file takes all of.
    globs: Vec<Scoped<&'a str>>,
}

/// The entry that holds at `offset`, preferring the innermost scope and, among
/// equal scopes, the last one made.
fn pick<T: Copy>(entries: Option<&Vec<Scoped<T>>>, offset: usize) -> Option<T> {
    let entries = entries?;
    entries
        .iter()
        .filter(|entry| entry.holds(offset))
        .rev()
        .min_by_key(|entry| entry.span())
        .map(|entry| entry.value)
}

impl<'a> FileImports<'a> {
    fn add_name(
        &mut self,
        local: &'a str,
        within: Option<Range<usize>>,
        value: (&'a str, &'a str),
    ) {
        self.names
            .entry(local)
            .or_default()
            .push(Scoped { within, value });
    }

    fn add_module(&mut self, local: &'a str, within: Option<Range<usize>>, value: &'a str) {
        self.modules
            .entry(local)
            .or_default()
            .push(Scoped { within, value });
    }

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

    fn name(&self, local: &str, offset: usize) -> Option<(&'a str, &'a str)> {
        pick(self.names.get(local), offset)
    }

    fn module(&self, local: &str, offset: usize) -> Option<&'a str> {
        pick(self.modules.get(local), offset)
    }

    /// The modules whose names the file takes all of at `offset`, innermost
    /// first: a glob in a function shadows one of the whole file.
    fn globs(&self, offset: usize) -> Vec<&Scoped<&'a str>> {
        let mut holding: Vec<_> = self
            .globs
            .iter()
            .filter(|entry| entry.holds(offset))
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
) -> FastMap<&'a str, Opened<'a>> {
    let mut opened: FastMap<&str, Opened> = FastMap::default();
    for file in parsed
        .iter()
        .filter(|file| file.language.module_rules().namespace_kind.is_some())
    {
        let Some(scope) = index.get(&file.path) else {
            continue;
        };
        let everywhere = opened.entry(scope).or_default();
        for (export, _) in &file.exports {
            match export {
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
        let mut resolver = Self {
            nodes,
            index,
            files: parsed
                .iter()
                .filter_map(|file| {
                    let scope = index.get(&file.path)?;
                    let state = FileState {
                        language: file.language,
                        scope,
                        imports: FileImports::default(),
                        opened: opened_in(file, opened.get(scope), index),
                        names: &file.names,
                    };
                    Some((file.path.as_str(), state))
                })
                .collect(),
            keys,
            types,
            top_level: FastMap::default(),
            by_receiver: FastMap::default(),
            members: FastMap::default(),
            fields: FastMap::default(),
            children: FastMap::default(),
            aliases: FastMap::default(),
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
        let mut alias_holders = HashSet::new();
        for file in parsed {
            resolver.add_exports(file, index, &mut alias_holders);
        }
        for node in nodes
            .iter()
            .filter(|node| node.parent.is_none() && node.kind == "module")
        {
            if let Some(state) = resolver.files.get(node.file.as_str())
                && let Some(child) = state.language.submodule(&node.file, &node.name, index)
            {
                resolver
                    .namespaces
                    .entry((state.scope, node.name.as_str()))
                    .or_insert(child);
            }
        }
        for (position, node) in nodes.iter().enumerate() {
            let Some(state) = resolver.files.get(node.file.as_str()) else {
                continue;
            };
            if state.is_namespace(node) {
                continue;
            }
            let scope = state.scope;
            for name in state.names_of(node) {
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
        let resolved = map_in_parallel(parsed, |file| {
            resolver.resolve_imports(file, index, &declared_names)
        });
        for (file, imports) in parsed.iter().zip(resolved) {
            if let Some(state) = resolver.files.get_mut(file.path.as_str()) {
                state.imports = imports;
            }
        }
        resolver.owner_types = types
            .owners
            .iter()
            .filter_map(|(&owner, (offset, path))| {
                let file = &nodes.get(owner)?.file;
                Some((owner, resolver.declaring_type(file, path, *offset)?))
            })
            .collect();
        for (position, node) in nodes.iter().enumerate() {
            if let Some((scope, key)) = resolver.member_of(position)
                && let Some(state) = resolver.files.get(node.file.as_str())
            {
                for name in state.names_of(node) {
                    resolver
                        .members
                        .entry((scope, key, name))
                        .or_default()
                        .push(position);
                }
            }
        }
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
            let members = if self.is_kind_of(node, LanguagePlugin::owner_kinds) {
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

    fn resolve_supertypes(&self) -> (Vec<(usize, usize)>, Tiers<'a>, HashSet<Holder<'a>>) {
        let mut session = Session::new(self);
        let mut supertypes = Vec::new();
        let mut bases: Lineages<'a> = FastMap::default();
        for (subtype, implements) in &self.types.implements {
            let named = if self.has_namespaces(*subtype) {
                self.entities_at(*subtype, &implements.supertype, true)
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
        let declared: HashSet<(&str, &str)> = self
            .nodes
            .iter()
            .zip(&self.keys.owner)
            .filter(|(node, _)| self.is_kind_of(node, LanguagePlugin::owner_kinds))
            .filter_map(|(node, key)| Some((self.scope(&node.file), key.as_deref()?)))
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

    fn scope(&self, file: &str) -> &'a str {
        self.files.get(file).map_or("", |state| state.scope)
    }

    /// Where `file` offers names it does not declare. A name it imports and
    /// offers under the same name is offered from where it was imported.
    fn add_exports(
        &mut self,
        file: &'a Parsed,
        index: &FileIndex<'a>,
        alias_holders: &mut HashSet<usize>,
    ) {
        let scope = self.scope(&file.path);
        let resolve = |module: &str| file.language.resolve_module(&file.path, module, index);
        let imported = |local: &str| {
            file.imports
                .iter()
                .find(|import| import.within.is_none() && import.local.as_deref() == Some(local))
        };
        for (export, holder) in &file.exports {
            match export {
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
                        .and_then(imported);
                    let (target, member) = match (module, member.as_deref(), imported) {
                        (_, _, Some(import)) => (resolve(&import.module), import.member.as_deref()),
                        (Some(module), member, None) => (resolve(module), member),
                        (None, member, None) => (Some(scope), member),
                    };
                    let Some(target) = target else { continue };
                    match member {
                        Some(member) if (target, member) != (scope, name) => {
                            self.aliases
                                .entry((scope, name))
                                .or_default()
                                .push((target, member));
                            if let Some(holder) = holder {
                                alias_holders.insert(*holder);
                                self.alias_entities.push((*holder, (target, member)));
                            }
                        }
                        Some(_) => {}
                        None => {
                            self.namespaces.insert((scope, name), target);
                        }
                    }
                }
                // An imported `local` offers the members of what it names:
                // a whole module's names, or a member's own members.
                Export::Members { local } => {
                    let (target, member) = match imported(local) {
                        Some(import) => (resolve(&import.module), import.member.as_deref()),
                        None => (Some(scope), Some(local.as_str())),
                    };
                    let Some(target) = target else { continue };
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
                    if name != member {
                        self.aliases
                            .entry((scope, name))
                            .or_default()
                            .push((scope, member));
                    }
                }
                Export::All { module } => {
                    if let Some(target) = resolve(module) {
                        self.stars
                            .entry(scope)
                            .or_default()
                            .push((target, file.language));
                    }
                }
            }
        }
    }

    fn resolve_imports(
        &self,
        file: &'a Parsed,
        index: &FileIndex<'a>,
        declared_names: &HashMap<&'a str, &'a str>,
    ) -> FileImports<'a> {
        let resolve_spelled =
            |module: &str| file.language.resolve_module(&file.path, module, index);
        // A file names the same few modules over and over, and resolving one
        // walks directories for the manifest and the crate root each time.
        let resolved: RefCell<HashMap<&'a str, Option<&'a str>>> = RefCell::default();
        let resolve = |module: &'a str| {
            *resolved
                .borrow_mut()
                .entry(module)
                .or_insert_with(|| resolve_spelled(module))
        };
        let mut imports = FileImports {
            globs: file
                .globs
                .iter()
                .filter_map(|(module, within)| {
                    Some(Scoped {
                        within: within.clone(),
                        value: resolve(module)?,
                    })
                })
                .collect(),
            ..FileImports::default()
        };
        for import in &file.imports {
            let within = import.within.clone();
            let local = |target: &str| {
                import
                    .local
                    .as_deref()
                    .or_else(|| declared_names.get(target).copied())
            };
            let Some(member) = import.member.as_deref() else {
                if let Some(target) = resolve(&import.module)
                    && let Some(local) = local(target)
                {
                    imports.add_module(local, within, target);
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
                let offered = resolve(&import.module)
                    .and_then(|target| self.namespaces.get(&(target, member)).copied());
                offered.or_else(|| {
                    file.language
                        .module_rules()
                        .imports_submodules
                        .then(|| resolve_spelled(&format!("{}{separator}{member}", import.module)))
                        .flatten()
                })
            };
            let as_name = || self.declaring(resolve(&import.module)?, member);
            if file.language.module_rules().submodules_first {
                if let Some(target) = as_module() {
                    imports.add_module(local, within.clone(), target);
                }
                if let Some(declared) = as_name() {
                    imports.add_name(local, within, declared);
                }
            } else if let Some(declared) = as_name() {
                imports.add_name(local, within, declared);
            } else if let Some(target) = as_module() {
                imports.add_module(local, within, target);
            }
        }
        imports
    }

    /// The scope and name of the first entity that declares what `scope`
    /// offers as `name`.
    fn declaring<'x>(&'x self, scope: &'x str, name: &'x str) -> Option<(&'a str, &'a str)> {
        let first = self.nodes.get(*self.declared(scope, name)?.first()?)?;
        Some((self.scope(&first.file), first.name.as_str()))
    }

    /// The entities that declare what `scope` offers as `name`: its own
    /// declarations, else the names it offers under an alias, else those of
    /// the modules it offers whole.
    fn declared<'x>(&'x self, scope: &'x str, name: &'x str) -> Option<&'x [usize]> {
        self.declared_through(scope, name, &mut Vec::new())
    }

    fn declared_through<'x>(
        &'x self,
        scope: &'x str,
        name: &'x str,
        seen: &mut Vec<(&'x str, &'x str)>,
    ) -> Option<&'x [usize]> {
        let declared = by_name(&self.top_level, name, |name| (scope, name)).map(Vec::as_slice);
        let is_aliased = self.aliases.contains_key(&(scope, name));
        if !is_aliased && (declared.is_some() || !self.stars.contains_key(scope)) {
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
        aliased.or(declared).or_else(|| {
            self.stars
                .get(scope)
                .into_iter()
                .flatten()
                .filter(|(_, language)| {
                    name != "default" || language.module_rules().star_exports_default
                })
                .find_map(|&(target, _)| self.declared_through(target, name, seen))
        })
    }

    /// The entity `position` sits in, or for a method declared apart from its
    /// type (Go), the type of its package.
    fn owner(&self, position: usize) -> Option<usize> {
        let node = self.nodes.get(position)?;
        if node.parent.is_some() {
            return node.parent;
        }
        let receiver = node.receiver.as_deref()?;
        let kinds = self.files.get(node.file.as_str())?.language.owner_kinds();
        self.top_level
            .get(&(self.scope(&node.file), receiver))?
            .iter()
            .copied()
            .find(|&candidate| {
                self.nodes
                    .get(candidate)
                    .is_some_and(|owner| kinds.contains(&owner.kind.as_str()))
            })
    }

    fn ancestors(&self, index: usize) -> impl Iterator<Item = usize> {
        std::iter::successors(
            self.nodes.get(index).and_then(|node| node.parent),
            |&parent| self.nodes.get(parent).and_then(|node| node.parent),
        )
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
                        .member_only_kinds()
                        .contains(&node.kind.as_str())
                })
            })
    }

    /// The scope and key of the type `entity` is, when it is an owner.
    fn owner_of(&self, entity: usize) -> Option<(&'a str, &'a str)> {
        if let Some(&declared) = self.owner_types.get(&entity) {
            return Some(declared);
        }
        let node = self.nodes.get(entity)?;
        let key = self.keys.owner.get(entity)?.as_deref()?;
        Some((self.scope(&node.file), key))
    }

    /// The scope and key of the type `entity` is a member of.
    fn member_of(&self, entity: usize) -> Option<(&'a str, &'a str)> {
        let node = self.nodes.get(entity)?;
        if let Some(key) = self.keys.receiver.get(entity)?.as_deref() {
            return Some((self.scope(&node.file), key));
        }
        let parent = node.parent?;
        self.is_kind_of(self.nodes.get(parent)?, LanguagePlugin::owner_kinds)
            .then(|| self.owner_of(parent))?
    }

    /// The scope and name of the type `path` names at `offset` of `file`,
    /// when the tree declares it: imported, or through its modules.
    fn declaring_type(&self, file: &str, path: &str, offset: usize) -> Option<(&'a str, &'a str)> {
        let state = self.files.get(file)?;
        match self.path_target(file, state, path, offset)? {
            PathTarget::Declared {
                scope,
                name,
                rest: "",
            } => Some((scope, name)),
            _ => None,
        }
    }

    /// The type of the nearest entity around `from` that is a member.
    fn own_type(&self, from: usize) -> Option<(&'a str, &'a str)> {
        std::iter::once(from)
            .chain(self.ancestors(from))
            .find_map(|index| self.member_of(index))
    }

    /// What `path` names below the module `scope`: the module itself, a
    /// module it offers or holds, or what it declares as the path's first
    /// name.
    fn module_path<'p>(&self, scope: &'a str, path: &'p str) -> PathTarget<'a, 'p> {
        if path.is_empty() {
            return PathTarget::Module(scope);
        }
        let (first, rest) = path.split_once('.').unwrap_or((path, ""));
        match self.module_step(scope, first) {
            PathTarget::Module(target) => self.module_path(target, rest),
            PathTarget::Declared { scope, name, .. } => PathTarget::Declared { scope, name, rest },
            PathTarget::Spelled { scope, .. } => PathTarget::Spelled { scope, path },
        }
    }

    /// What `name` names in the module `scope`: a module it offers or holds,
    /// else what it declares.
    fn module_step<'p>(&self, scope: &'a str, name: &'p str) -> PathTarget<'a, 'p> {
        if let Some(target) = self.offered(scope, name) {
            return PathTarget::Module(target);
        }
        match self.declaring(scope, name) {
            Some((scope, name)) => PathTarget::Declared {
                scope,
                name,
                rest: "",
            },
            None => PathTarget::Spelled { scope, path: name },
        }
    }

    /// The module `scope` offers or holds as `name`.
    fn offered(&self, scope: &str, name: &str) -> Option<&'a str> {
        self.namespaces.get(&(scope, name)).copied()
    }

    /// What `path` names at `offset` of a file through the file's imports:
    /// an imported name, what an imported module offers, or a name of a
    /// module the file takes all the names of.
    fn imported_path<'p>(
        &self,
        state: &FileState<'a>,
        path: &'p str,
        offset: usize,
    ) -> Option<PathTarget<'a, 'p>> {
        let (root, rest) = path.split_once('.').unwrap_or((path, ""));
        let as_module = || Some(self.module_path(state.imports.module(root, offset)?, rest));
        let as_name = || {
            let (scope, name) = state.imports.name(root, offset)?;
            Some(PathTarget::Declared { scope, name, rest })
        };
        // `use crate::cart` brings in the module and its `mod cart` item, and
        // a path names what is below the module.
        let named = if state.language.module_rules().submodules_first {
            as_module().or_else(as_name)
        } else {
            as_name().or_else(as_module)
        };
        named.or_else(|| self.glob_path(state, path, offset))
    }

    /// What `path` names at `offset` of a file through a module the file
    /// takes all the names of.
    fn glob_path<'p>(
        &self,
        state: &FileState<'a>,
        path: &'p str,
        offset: usize,
    ) -> Option<PathTarget<'a, 'p>> {
        let root = path.split('.').next()?;
        // A name the file declares itself shadows one a glob of the whole
        // file brings in; an impl does not declare its type.
        let declared_here = self
            .top_level
            .get(&(state.scope, root))
            .into_iter()
            .flatten()
            .any(|entity| !self.types.owners.contains_key(entity));
        state
            .imports
            .globs(offset)
            .into_iter()
            .filter(|glob| !declared_here || glob.within.is_some())
            .find_map(|glob| match self.module_path(glob.value, path) {
                PathTarget::Spelled { .. } => None,
                target => Some(target),
            })
    }

    /// What `path` names at `offset` of `file`: through the file's imports,
    /// else through the modules of the tree.
    fn path_target<'p>(
        &self,
        file: &str,
        state: &FileState<'a>,
        path: &'p str,
        offset: usize,
    ) -> Option<PathTarget<'a, 'p>> {
        self.imported_path(state, path, offset).or_else(|| {
            let (target, rest) = through_modules(path, |module| {
                state.language.resolve_module(file, module, self.index)
            })?;
            Some(self.module_path(target, rest))
        })
    }

    /// Whether the entity is of one of the kinds its language lists.
    fn is_kind_of(&self, node: &Node, kinds: fn(Language) -> &'static [&'static str]) -> bool {
        self.files
            .get(node.file.as_str())
            .is_some_and(|state| kinds(state.language).contains(&node.kind.as_str()))
    }

    /// The holders an entity stands for: itself when it is a type, and the
    /// type of its value.
    fn entity_holders(&self, entity: usize) -> Vec<Holder<'a>> {
        let Some(node) = self.nodes.get(entity) else {
            return Vec::new();
        };
        let mut holders = Vec::new();
        if self.is_kind_of(node, LanguagePlugin::owner_kinds)
            && let Some((scope, key)) = self.owner_of(entity)
        {
            holders.push(Holder::Type(scope, Cow::Borrowed(key)));
        }
        if let Some(spelled) = self.types.holds.get(&entity) {
            holders.extend(self.type_holders(entity, spelled, 0));
        }
        holders
    }

    /// The owners the type `spelled` names where `from` is: as spelled, or
    /// through the imports of its file or the modules of the tree.
    fn type_holders(&self, from: usize, spelled: &str, offset: usize) -> Vec<Holder<'a>> {
        // An array of a type is a holder of its own, whose members are not
        // the type's; its elements are.
        if let Some(element) = spelled.strip_suffix("[]") {
            return self
                .type_holders(from, element, offset)
                .into_iter()
                .filter_map(|holder| match holder {
                    Holder::Type(scope, key) => {
                        Some(Holder::Type(scope, Cow::Owned(format!("{key}[]"))))
                    }
                    Holder::Module(..) | Holder::Promise(_) | Holder::Super(..) => None,
                })
                .collect();
        }
        let Some(file) = self.nodes.get(from).map(|node| node.file.as_str()) else {
            return Vec::new();
        };
        let scope = self.scope(file);
        if self.has_namespaces(from) {
            let declared: Vec<_> = self
                .entities_at(from, spelled, true)
                .into_iter()
                .flat_map(|entity| self.entity_holders(entity))
                .collect();
            if !declared.is_empty() {
                return declared;
            }
        }
        let mut holders = vec![Holder::Type(scope, Cow::Owned(spelled.to_owned()))];
        if let Some(target) = self
            .files
            .get(file)
            .and_then(|state| self.path_target(file, state, spelled, offset))
        {
            holders.push(target.holder(false));
        }
        holders
    }

    /// The type the function `callee` declares it returns; calling a type
    /// builds a value of it.
    fn declared_holders(&self, callee: usize) -> Option<Vec<Holder<'a>>> {
        let node = self.nodes.get(callee)?;
        if let Some(spelled) = self.types.returns.get(&callee) {
            return Some(self.type_holders(callee, spelled, 0));
        }
        self.is_kind_of(node, LanguagePlugin::constructor_kinds)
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
                    .is_some_and(|node| self.is_kind_of(node, LanguagePlugin::owner_kinds))
            })
            .and_then(|owner| self.keys.owner.get(owner)?.as_deref())
            .unwrap_or_default();
        std::iter::successors(Some(innermost), |key| {
            (!key.is_empty()).then(|| key.rsplit_once('.').map_or("", |(outer, _)| outer))
        })
    }

    /// What the owner `key` has as `name`; with an empty key, what is declared
    /// in no owner. Only the types, if `types_only`.
    fn members_at(&self, scope: &'a str, key: &'a str, name: &str, types_only: bool) -> Vec<usize> {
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
                    .is_some_and(|node| self.is_kind_of(node, LanguagePlugin::owner_kinds))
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
    fn declared_at(&self, scope: &str, path: &str) -> Vec<usize> {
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
        let (mut found, rest) = self.found_outward(from, path, types_only);
        for name in rest.split('.').filter(|name| !name.is_empty()) {
            let mut hits = Hits::default();
            for holder in found.iter().flat_map(|&entity| self.entity_holders(entity)) {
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
                    && let Some(offered) = self.offered(scope, name)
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
                        .map(|element| Holder::Type(scope, Cow::Owned(element.to_owned())))
                        .into_iter()
                        .collect(),
                    Holder::Module(..) | Holder::Promise(_) | Holder::Super(..) => Vec::new(),
                };
                return (element, Vec::new());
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
            next.extend(self.type_holders(field.owner, &field.declared, 0));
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
                add(&mut hits.entities, self.declared(scope, name));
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
                self.own_members(scope, key, name, hits);
                self.inherited_members(holder, 0, name, hits);
                if !hits.is_empty() || depth >= 4 {
                    return;
                }
                // A name the module offers as a module: its names.
                if let Some(namespace) = self.offered(scope, key) {
                    self.members(&Holder::Module(namespace, false), name, hits, depth + 1);
                }
                for &(target, member) in self
                    .aliases
                    .get(&(*scope, key.as_ref()))
                    .into_iter()
                    .flatten()
                {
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
                self.own_members(scope, key, name, hits);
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
        declared: &HashSet<(&str, &str)>,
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
    fn own_members(&self, scope: &str, key: &str, name: &str, hits: &mut Hits<'a>) {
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
        let scope = self.scope(&node.file);
        let state = self.files.get(node.file.as_str());
        if state.is_some_and(FileState::has_namespaces) {
            if !self.in_functions(from, name, found) {
                found.extend(self.entities_at(from, name, false));
            }
            return;
        }
        let imported = state.and_then(|state| state.imports.name(name, offset));
        if let Some((target, imported)) = imported {
            add(found, self.top_level.get(&(target, imported)));
        } else if !self.in_file(from, scope, name, found)
            && let Some(PathTarget::Declared {
                scope: target,
                name: declared,
                rest: "",
            }) = state.and_then(|state| self.glob_path(state, name, offset))
        {
            add(found, self.top_level.get(&(target, declared)));
        }
    }

    /// What `name` names in the functions around `from`, else among the
    /// file's top-level symbols. Whether anything declares it.
    fn in_file(&self, from: usize, scope: &str, name: &str, found: &mut Vec<usize>) -> bool {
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
            .map_or(&[][..], |state| state.language.member_only_kinds());
        for enclosing in std::iter::once(from).chain(self.ancestors(from)) {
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
        interfaces: &HashMap<(&str, &str), Vec<usize>>,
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
        type Owner<'k> = (&'k str, &'k str);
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
                    .is_some_and(|state| state.language.module_rules().structural_interfaces);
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
        let links = |from: usize,
                     targets: &[usize],
                     is_static: bool,
                     edges: &mut Vec<(usize, usize, bool)>| {
            edges.extend(
                targets
                    .iter()
                    .copied()
                    .filter(|&target| {
                        target != from
                            && !self.contains_owner(from, target)
                            && !self.contains_owner(target, from)
                    })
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
            for file in *chunk {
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
                    ) && file.language.lexical_super();
                    links(from, &found, is_static, &mut edges);
                }
            }
            (edges, recursive)
        });
        let (resolved, recursive): (Vec<_>, Vec<_>) = resolved.into_iter().unzip();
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
            if let Some(parent) = node.parent
                && !self.files.get(node.file.as_str()).is_some_and(|state| {
                    state
                        .language
                        .constructor_members()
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
                    self.loaded(file, spelled)
                        .map(|module| Holder::Module(module, by_receiver))
                        .into_iter()
                        .collect(),
                    Vec::new(),
                )
            }
        }
    }

    /// The module of the tree the spelling `spelled` loads from `file`.
    fn loaded(&mut self, file: &str, spelled: &'a str) -> Option<&'a str> {
        let resolver = self.resolver;
        let (&file, state) = resolver.files.get_key_value(file)?;
        *self
            .memo
            .loaded
            .entry((file, spelled))
            .or_insert_with(|| state.language.resolve_module(file, spelled, resolver.index))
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
            let holders = used
                .iter()
                .flat_map(|&entity| self.entity_holders(entity))
                .collect();
            return (self.fields_below(holders, rest), used);
        }
        let scope = self.scope(file);
        let (root, rest) = path.split_once('.').unwrap_or((path, ""));
        let mut holders = vec![Holder::Type(scope, Cow::Owned(path.to_owned()))];
        let state = self.resolver.files.get(file);
        let by_receiver = state.is_some_and(FileState::exports_by_receiver);
        let mut imported = false;
        if let Some(state) = state {
            if let Some(target) = state.imports.module(path, offset) {
                holders.push(Holder::Module(target, by_receiver));
                imported = true;
            } else if let Some(target) = self.imported_path(state, path, offset) {
                holders.push(target.holder(by_receiver));
                imported = true;
            }
        }
        let mut roots = Vec::new();
        self.bare(from, root, offset, &mut roots);
        let named = roots
            .iter()
            .flat_map(|&entity| self.entity_holders(entity))
            .collect();
        holders.extend(self.fields_below(named, rest));
        let mut used = roots;
        if is_path
            && !imported
            && let Some((target, below)) = self
                .loaded(file, path)
                .map(|module| (module, ""))
                .or_else(|| through_modules(path, |module| self.loaded(file, module)))
        {
            if let Some(first) = below.split('.').next().filter(|first| !first.is_empty()) {
                add(&mut used, self.declared(target, first));
            }
            holders.push(self.module_path(target, below).holder(by_receiver));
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
        self.memo.callees.insert(key, found.clone());
        found
    }

    /// What a field or the result of a method of the first of `holders` that
    /// has it leads to, or what each of them leaves when awaited.
    fn step(&mut self, holders: &[Holder<'a>], step: Step<&'a str>) -> Vec<Holder<'a>> {
        let mut awaited = Vec::new();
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
            if step == Step::Awaited {
                awaited.extend(next);
            } else if !next.is_empty() {
                return next;
            }
        }
        awaited
    }
}

/// The longest shorter prefix of `path` (`crate.a.Cart`) that `resolve`
/// finds a module of the tree for, with the rest of the path below it.
fn through_modules<'a, 'p>(
    path: &'p str,
    mut resolve: impl FnMut(&'p str) -> Option<&'a str>,
) -> Option<(&'a str, &'p str)> {
    path.rmatch_indices('.').find_map(|(at, _)| {
        let module = resolve(path.get(..at)?)?;
        Some((module, path.get(at + 1..)?))
    })
}

#[cfg(test)]
mod tests {
    // Tests are gated by the languages they parse; a build without all of
    // them leaves some helpers unused.
    #![cfg_attr(
        not(all(
            feature = "lang-typescript",
            feature = "lang-rust",
            feature = "lang-go",
            feature = "lang-python",
            feature = "lang-lua"
        )),
        allow(dead_code, unused_imports)
    )]

    use std::fs;

    use super::*;
    use crate::impact::analysis::PATHOLOGICAL_LIMIT;

    fn graph_of(files: &[(&str, &str)]) -> Graph {
        let sources = files
            .iter()
            .map(|(path, source)| ((*path).to_owned(), (*source).to_owned()))
            .collect();
        Graph::from_sources(&Languages::default(), &sources, &[])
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

    #[cfg(feature = "lang-lua")]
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

    #[cfg(feature = "lang-lua")]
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

    #[cfg(all(
        feature = "lang-python",
        feature = "lang-rust",
        feature = "lang-typescript"
    ))]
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

    const PLUGIN: &str = "pub trait Plugin { fn run(&self); }\npub struct A;\nimpl Plugin for A { fn run(&self) {} }\n";

    #[cfg(feature = "lang-rust")]
    #[test]
    fn a_rust_trait_method_reaches_the_methods_of_its_impls() {
        let graph = graph_of(&[(
            "a.rs",
            &format!("{PLUGIN}fn call(plugin: &dyn Plugin) {{ plugin.run(); }}\n"),
        )]);
        assert!(reaches(&graph, "a.rs::impl::Plugin for A::run", "call"));
    }

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-lua")]
    #[test]
    fn a_bare_name_is_not_a_member() {
        let graph = graph_of(&[("m.lua", "function M.a() end\nfunction M.b() a() end\n")]);
        assert!(dependents(&graph, "m.lua::function::M.a").is_empty());
    }

    #[cfg(all(feature = "lang-lua", feature = "lang-typescript"))]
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

    #[cfg(feature = "lang-typescript")]
    #[test]
    fn a_use_past_a_long_typescript_chain_is_found() {
        let source =
            "export function f() { return 1 }\nexport function g() { return {chain} + f() }\n";
        assert_eq!(
            dependents_beside("a.ts", source, &operators()),
            ["a.ts::function::g"]
        );
        let source =
            "export function f() { return 1 }\nexport function g() { return f(){chain} }\n";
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-go")]
    #[test]
    fn a_use_past_a_long_go_chain_is_found() {
        let source =
            "package a\n\nfunc f() int { return 1 }\n\nfunc g() int { return {chain} + f() }\n";
        assert_eq!(
            dependents_beside("a.go", source, &operators()),
            ["a.go::function::g"]
        );
        let source =
            "package a\n\nfunc f() int { return 1 }\n\nfunc g() int { return f(){chain} }\n";
        assert_eq!(
            dependents_beside("a.go", source, &chained_calls(".y()")),
            ["a.go::function::g"]
        );
    }

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-lua")]
    #[test]
    fn a_use_past_a_long_lua_chain_is_found() {
        let source =
            "local function f() return 1 end\nlocal function g() return {chain} + f() end\n";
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

    #[cfg(feature = "lang-typescript")]
    #[test]
    fn an_owner_and_its_members_are_not_dependents_of_each_other() {
        let graph = graph_of(&[(
            "a.ts",
            "export class Cart {\n  make() { return new Cart() }\n}\n",
        )]);
        assert!(dependents(&graph, "a.ts::class::Cart").is_empty());
        assert!(dependents(&graph, "a.ts::class::Cart::make").is_empty());
    }

    #[cfg(feature = "lang-lua")]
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

    #[cfg(feature = "lang-lua")]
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

    #[cfg(feature = "lang-lua")]
    #[test]
    fn a_lua_require_of_a_computed_name_reaches_no_module() {
        let graph = graph_of(&[(
            "app.lua",
            "local M = {}\nfunction M.price() end\nlocal function require(name) return M end\nlocal function show(name) require(name).price() end\n",
        )]);
        assert_dependents(&graph, &[("app.lua::function::M.price", &[])]);
    }

    #[cfg(feature = "lang-lua")]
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

    #[cfg(feature = "lang-lua")]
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

    #[cfg(feature = "lang-lua")]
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

    #[cfg(feature = "lang-lua")]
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

    #[cfg(feature = "lang-lua")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-lua")]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-python")]
    #[test]
    fn custom_test_directories_make_a_path_a_test_path() {
        let sources = BTreeMap::from([(
            "qa/a.py".to_owned(),
            "def check():\n    # @pytest\n    pass\n".to_owned(),
        )]);
        let graph = Graph::from_sources(&Languages::default(), &sources, &["QA".to_owned()]);
        assert!(graph.entities().iter().all(|node| node.is_test));
    }

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-python")]
    #[test]
    fn python_parameters_and_keyword_names_are_not_uses() {
        let graph = graph_of(&[(
            "a.py",
            "def f(): pass\ndef g(f): pass\ndef h():\n    g(f=1)\n",
        )]);
        assert!(dependents(&graph, "a.py::function::f").is_empty());
    }

    #[cfg(feature = "lang-go")]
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

    #[cfg(feature = "lang-go")]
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

    #[cfg(feature = "lang-go")]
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

    #[cfg(feature = "lang-go")]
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

    #[cfg(feature = "lang-swift")]
    fn swift_package(files: &[(&str, &str)]) -> Graph {
        let manifest = (
            "Package.swift",
            "// swift-tools-version:5.9\nimport PackageDescription\n\nlet package = Package(name: \"Shop\")\n",
        );
        graph_of(&[&[manifest], files].concat())
    }

    #[cfg(feature = "lang-swift")]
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

    #[cfg(feature = "lang-swift")]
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

    #[cfg(feature = "lang-swift")]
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

    #[cfg(feature = "lang-swift")]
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

    #[cfg(feature = "lang-swift")]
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

    #[cfg(feature = "lang-csharp")]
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

    #[cfg(feature = "lang-csharp")]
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

    #[cfg(feature = "lang-csharp")]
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

    #[cfg(feature = "lang-csharp")]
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

    #[cfg(feature = "lang-csharp")]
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

    #[cfg(feature = "lang-csharp")]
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

    #[cfg(feature = "lang-csharp")]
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

    #[cfg(feature = "lang-csharp")]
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

    #[cfg(feature = "lang-csharp")]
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

    #[cfg(feature = "lang-go")]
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

    #[cfg(feature = "lang-go")]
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

    #[cfg(feature = "lang-go")]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-lua")]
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

    #[cfg(feature = "lang-lua")]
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

    #[cfg(feature = "lang-lua")]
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

    #[cfg(all(feature = "lang-lua", feature = "lang-typescript"))]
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

    #[cfg(all(feature = "lang-python", feature = "lang-typescript"))]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(all(feature = "lang-python", feature = "lang-typescript"))]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-lua")]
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

    #[cfg(feature = "lang-lua")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-go")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-go")]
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

    #[cfg(feature = "lang-go")]
    #[test]
    fn a_go_interface_method_result_types_a_chain() {
        let graph = graph_of(&[(
            "a.go",
            "package a\n\ntype Model struct{ State State }\n\ntype State struct{}\n\nfunc (s State) CanShow() bool { return true }\n\ntype Common interface{ Model() *Model }\n\nfunc f(c Common) bool { return c.Model().State.CanShow() }\n",
        )]);
        assert!(reaches(&graph, "a.go::type::State::CanShow", "f"));
    }

    #[cfg(feature = "lang-go")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
    #[test]
    fn rust_self_paths_are_members_of_the_impl_type() {
        let graph = graph_of(&[(
            "m.rs",
            "struct Cart;\nimpl Cart {\n    fn make() -> Self { Cart }\n    fn run(&self) {}\n    fn go() { Self::make().run(); }\n}\n",
        )]);
        assert!(reaches(&graph, "m.rs::impl::Cart::run", "go"));
    }

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
    #[test]
    fn a_class_name_is_the_holder_of_its_static_members() {
        let graph = graph_of(&[(
            "a.ts",
            "export class Config {\n  static instance(): Config { return new Config() }\n  load() {}\n}\nexport function g() { return Config.instance().load() }\n",
        )]);
        assert!(reaches(&graph, "a.ts::class::Config::load", "g"));
        assert!(reaches(&graph, "a.ts::class::Config::instance.static", "g"));
    }

    #[cfg(all(feature = "lang-go", feature = "lang-typescript"))]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
    #[test]
    fn typescript_interfaces_inherit_through_extends_but_classes_not_through_implements() {
        let graph = graph_of(&[(
            "a.ts",
            "export interface Shape { area(): number }\nexport interface Square extends Shape {}\nexport class Box implements Shape { area() { return 1; } }\nexport class Empty implements Shape {}\nexport function f(s: Square) { s.area(); }\nexport function g(e: Empty) { e.area(); }\n",
        )]);
        assert!(calls(&graph, "a.ts::interface::Shape::area", "f"));
        assert!(!calls(&graph, "a.ts::interface::Shape::area", "g"));
    }

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-python")]
    #[test]
    fn python_bases_are_searched_in_method_resolution_order() {
        let graph = graph_of(&[(
            "a.py",
            "class Base:\n    def m(self): pass\n\nclass A(Base): pass\n\nclass B(Base):\n    def m(self): pass\n\nclass C(A, B): pass\n\ndef f(c: C):\n    c.m()\n",
        )]);
        assert!(calls(&graph, "a.py::class::B::m", "f"));
        assert!(!calls(&graph, "a.py::class::Base::m", "f"));
    }

    #[cfg(feature = "lang-python")]
    #[test]
    fn members_are_inherited_through_any_number_of_levels() {
        let graph = graph_of(&[(
            "a.py",
            "class L1:\n    def m(self): pass\n\nclass L2(L1): pass\n\nclass L3(L2): pass\n\nclass L4(L3): pass\n\nclass L5(L4): pass\n\nclass L6(L5): pass\n\ndef f(c: L6):\n    c.m()\n",
        )]);
        assert!(calls(&graph, "a.py::class::L1::m", "f"));
    }

    #[cfg(feature = "lang-python")]
    #[test]
    fn a_call_on_a_supertype_dispatches_to_overrides_below_a_level_that_has_none() {
        let graph = graph_of(&[(
            "a.py",
            "class Reader:\n    def remove(self): pass\n\nclass Historical(Reader): pass\n\nclass Alike(Historical):\n    def remove(self): pass\n\ndef g(r: Reader):\n    r.remove()\n",
        )]);
        assert!(reaches(&graph, "a.py::class::Alike::remove", "g"));
    }

    #[cfg(feature = "lang-python")]
    #[test]
    fn a_cycle_of_bases_still_inherits_what_the_cycle_declares() {
        let graph = graph_of(&[(
            "a.py",
            "class A(B):\n    def m(self): pass\n\nclass B(A): pass\n\ndef f(b: B):\n    b.m()\n    b.n()\n",
        )]);
        assert!(calls(&graph, "a.py::class::A::m", "f"));
    }

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-python")]
    #[test]
    fn the_callers_of_an_override_include_those_of_every_level_above_it() {
        let graph = graph_of(&[(
            "a.py",
            "class A:\n    def m(self): pass\n\nclass B(A):\n    def m(self): pass\n\nclass D(B):\n    def m(self): pass\n\ndef g(a: A):\n    a.m()\n",
        )]);
        assert_eq!(callers(&graph, "a.py::class::D::m"), ["a.py::function::g"]);
    }

    #[cfg(feature = "lang-python")]
    #[test]
    fn a_base_member_that_calls_its_own_name_calls_the_overrides() {
        let graph = graph_of(&[(
            "a.py",
            "class A:\n    def m(self, n):\n        self.m(n - 1)\n\nclass B(A):\n    def m(self, n): pass\n",
        )]);
        assert_eq!(callers(&graph, "a.py::class::B::m"), ["a.py::class::A::m"]);
    }

    #[cfg(feature = "lang-python")]
    #[test]
    fn a_base_member_that_names_itself_statically_calls_no_override() {
        let graph = graph_of(&[(
            "a.py",
            "class A:\n    def m(self, n):\n        A.m(self, n - 1)\n        A().m(n)\n\nclass B(A):\n    def m(self, n): pass\n",
        )]);
        assert!(callers(&graph, "a.py::class::B::m").is_empty());
    }

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(all(feature = "lang-go", feature = "lang-typescript"))]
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

    #[cfg(feature = "lang-go")]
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

    #[cfg(feature = "lang-go")]
    #[test]
    fn go_members_are_promoted_through_any_number_of_embeddings() {
        let graph = graph_of(&[(
            "a.go",
            "package a\n\ntype L1 struct{}\n\nfunc (l *L1) M() {}\n\ntype L2 struct{ *L1 }\n\ntype L3 struct{ *L2 }\n\ntype L4 struct{ *L3 }\n\ntype L5 struct{ *L4 }\n\ntype L6 struct{ *L5 }\n\nfunc f(c *L6) { c.M() }\n",
        )]);
        assert!(calls(&graph, "a.go::type::L1::M", "f"));
    }

    #[cfg(feature = "lang-go")]
    #[test]
    fn go_interfaces_embed_through_any_number_of_levels() {
        let graph = graph_of(&[(
            "a.go",
            "package a\n\ntype I1 interface{ Read() int }\n\ntype I2 interface{ I1 }\n\ntype I3 interface{ I2 }\n\ntype I4 interface{ I3 }\n\ntype I5 interface{ I4 }\n\ntype I6 interface {\n\tI5\n\tClose() int\n}\n\ntype T struct{}\n\nfunc (t *T) Close() int { return 1 }\n\nfunc (t *T) Read() int { return 1 }\n\nfunc use(r I6) int { return r.Close() }\n",
        )]);
        assert!(reaches(&graph, "a.go::type::T::Close", "use"));
    }

    #[cfg(feature = "lang-go")]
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

    #[cfg(feature = "lang-go")]
    #[test]
    fn go_interfaces_of_one_depth_each_list_a_method() {
        let graph = graph_of(&[(
            "a.go",
            "package a\n\ntype A interface{ Close() int }\n\ntype B interface {\n\tClose() int\n\tFlush()\n}\n\ntype X interface {\n\tA\n\tB\n}\n\nfunc use(x X) int { return x.Close() }\n",
        )]);
        assert!(calls(&graph, "a.go::type::A::Close", "use"));
        assert!(calls(&graph, "a.go::type::B::Close", "use"));
    }

    #[cfg(feature = "lang-go")]
    #[test]
    fn go_interfaces_that_embed_an_empty_one_are_matched() {
        let graph = graph_of(&[(
            "a.go",
            "package a\n\ntype Marker interface{}\n\ntype I interface {\n\tMarker\n\tClose() int\n}\n\ntype T struct{}\n\nfunc (t *T) Close() int { return 1 }\n\nfunc use(i I) int { return i.Close() }\n",
        )]);
        assert!(reaches(&graph, "a.go::type::T::Close", "use"));
    }

    #[cfg(feature = "lang-go")]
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

    #[cfg(feature = "lang-go")]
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

    #[cfg(feature = "lang-go")]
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

    #[cfg(feature = "lang-go")]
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

    #[cfg(feature = "lang-go")]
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

    #[cfg(feature = "lang-go")]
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

    #[cfg(feature = "lang-go")]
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

    #[cfg(feature = "lang-go")]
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

    #[cfg(feature = "lang-go")]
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

    #[cfg(all(feature = "lang-go", feature = "lang-rust"))]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-go")]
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

    #[cfg(all(feature = "lang-go", feature = "lang-python"))]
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

    #[cfg(feature = "lang-go")]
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

    #[cfg(feature = "lang-python")]
    #[test]
    fn a_python_annotation_in_a_nested_function_does_not_type_the_outer_name() {
        let graph = graph_of(&[(
            "a.py",
            "class Cart:\n    def total(self): pass\n\ndef f(x):\n    def g(x: Cart): pass\n    x.total()\n",
        )]);
        assert!(dependents(&graph, "a.py::class::Cart::total").is_empty());
    }

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-lua")]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-lua")]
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

    #[cfg(feature = "lang-python")]
    #[test]
    fn only_direct_children_are_members_of_their_owner() {
        let graph = graph_of(&[(
            "c.py",
            "class C:\n    def m(self):\n        def inner(): pass\n    def n(self):\n        self.inner()\n",
        )]);
        assert!(dependents(&graph, &id_of(&graph, "inner")).is_empty());
    }

    #[cfg(feature = "lang-lua")]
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

    #[cfg(all(feature = "lang-lua", feature = "lang-python"))]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-typescript")]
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

    #[cfg(feature = "lang-python")]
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

    #[cfg(feature = "lang-rust")]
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

    #[cfg(unix)]
    #[cfg(feature = "lang-python")]
    #[test]
    fn a_file_that_is_not_text_or_cannot_be_read_is_skipped() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::TempDir::new()?;
        fs::write(directory.path().join("good.py"), "def f(): pass\n")?;
        fs::write(directory.path().join("binary.py"), [0xff, 0xfe, 0x00])?;
        assert_eq!(
            Graph::build(&Languages::default(), directory.path())?
                .entities()
                .len(),
            1
        );
        let blocked = directory.path().join("blocked.py");
        fs::write(&blocked, "def g(): pass\n")?;
        fs::set_permissions(&blocked, fs::Permissions::from_mode(0o000))?;
        let built = Graph::build(&Languages::default(), directory.path());
        fs::set_permissions(&blocked, fs::Permissions::from_mode(0o644))?;
        assert_eq!(built?.entities().len(), 1);
        Ok(())
    }

    #[cfg(feature = "lang-typescript")]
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
        let graph = Graph::build(&Languages::default(), root)?;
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
    #[cfg(feature = "lang-typescript")]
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
        let graph = Graph::build(&Languages::default(), root)?;
        assert_eq!(graph.tree_reads().get("pipe.json"), Some(&None));
        Ok(())
    }

    #[cfg(all(
        feature = "lang-python",
        feature = "lang-json",
        feature = "lang-markdown"
    ))]
    #[test]
    fn data_formats_have_no_entities_in_the_graph() {
        let graph = graph_of(&[
            ("a.json", "{\"a\": 1}\n"),
            ("b.md", "# Title\n"),
            ("c.py", "def f(): pass\n"),
        ]);
        assert_eq!(graph.entities().len(), 1);
    }

    #[cfg(feature = "lang-python")]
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
}
