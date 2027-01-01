//! The in-house entity extractor, shared by the data formats and the code
//! languages: one implementation of ids, spans and collisions, one structural
//! hash. Plugins `push` entities (data formats) or classify nodes for `walk`
//! (code).

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::{Range, RangeInclusive};

use serde::{Deserialize, Serialize};
use tree_sitter::Point;

use crate::syntax::{DeferredHash, Syntax, SyntaxNode};
use crate::{Comments, FastMap};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Span {
    /// 1-based, inclusive.
    pub start_line: usize,
    pub end_line: usize,
    pub start_byte: usize,
    /// Exclusive.
    pub end_byte: usize,
}

impl Span {
    pub fn lines(&self) -> RangeInclusive<usize> {
        self.start_line..=self.end_line
    }
}

/// Whether `id` is of an entity inside the one of id `outer`.
pub fn is_id_inside(id: &str, outer: &str) -> bool {
    id.strip_prefix(outer)
        .is_some_and(|rest| rest.starts_with("::"))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entity {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub parent: Option<usize>,
    /// The type a method belongs to when its span lies outside the type's
    /// (a Go method). Not the `parent` (children are enclosed), but it still
    /// scopes the name.
    pub receiver: Option<String>,
    pub span: Span,
    /// `None` for a data entity with nothing to hash, and after `analyse`:
    /// the impact graph never reads them.
    #[serde(skip)]
    pub structural_hash: Option<StructuralHash>,
}

/// A hash of an entity's structure: kinds and leaf text without its name,
/// layout and comments, so that a renamed or reformatted entity keeps it.
#[derive(Debug, Clone)]
pub enum StructuralHash {
    Computed(String),
    /// A code entity's, which walks its whole subtree: pairing reads few
    /// (most pair by a unique name), so it is computed from the syntax tree
    /// when read.
    Deferred(DeferredHash),
}

impl StructuralHash {
    /// The hash, computing a deferred one from `syntax`, which the entity
    /// was extracted from.
    pub fn compute(&self, syntax: &Syntax) -> Option<Cow<'_, str>> {
        match self {
            Self::Computed(hash) => Some(Cow::Borrowed(hash)),
            Self::Deferred(deferred) => syntax.structural_hash(deferred).map(Cow::Owned),
        }
    }
}

impl Entity {
    /// The hash once computed: `None` while deferred (see `compute_hashes`).
    pub fn computed_hash(&self) -> Option<&str> {
        match self.structural_hash.as_ref()? {
            StructuralHash::Computed(hash) => Some(hash),
            StructuralHash::Deferred(_) => None,
        }
    }
}

/// Computes the deferred hashes of `entities`, extracted from `syntax`.
pub fn compute_hashes(entities: &mut [Entity], syntax: &Syntax) {
    for entity in entities {
        if let Some(hash @ StructuralHash::Deferred(_)) = &entity.structural_hash {
            entity.structural_hash = hash
                .compute(syntax)
                .map(|hash| StructuralHash::Computed(hash.into_owned()));
        }
    }
}

/// (kind, name) of what `entities[index]` sits in, outermost first.
pub fn scope(entities: &[Entity], index: usize) -> Vec<(&str, &str)> {
    let parent_of = |entity: &Entity| entity.parent.and_then(|parent| entities.get(parent));
    let mut scope: Vec<_> =
        std::iter::successors(entities.get(index).and_then(parent_of), move |entity| {
            parent_of(entity)
        })
        .map(|ancestor| (ancestor.kind.as_str(), ancestor.name.as_str()))
        .collect();
    if let Some(receiver) = entities
        .get(index)
        .and_then(|entity| entity.receiver.as_deref())
    {
        scope.push(("type", receiver));
    }
    scope.reverse();
    scope
}

pub fn trimmed(source: &str, range: Range<usize>) -> Range<usize> {
    let text = source.get(range.clone()).unwrap_or_default();
    range.start..range.start + text.trim_end().len()
}

/// Where the line that `end` is on ends, in front of its line break, when only
/// spaces are left of it; else `end`.
pub fn past_trailing_spaces(source: &str, end: usize) -> usize {
    let text = source.get(end..).unwrap_or_default();
    let rest = text.trim_start_matches([' ', '\t']);
    if rest.is_empty() || rest.starts_with(['\r', '\n']) {
        end + text.len() - rest.len()
    } else {
        end
    }
}

/// Hash of the words of `text`: equal for values that differ only in layout.
pub fn words_hash(text: &str) -> String {
    let mut hasher = DefaultHasher::new();
    text.split_whitespace()
        .for_each(|word| word.hash(&mut hasher));
    format!("{:016x}", hasher.finish())
}

/// Where each line of a source starts.
#[derive(Clone)]
pub struct LineIndex {
    starts: Vec<usize>,
    len: usize,
}

impl LineIndex {
    pub fn new(source: &str) -> Self {
        Self {
            starts: std::iter::once(0)
                .chain(source.match_indices('\n').map(|(index, _)| index + 1))
                .collect(),
            len: source.len(),
        }
    }

    /// 1-based number of the line holding `byte`.
    pub fn line_of(&self, byte: usize) -> usize {
        self.starts.partition_point(|&start| start <= byte)
    }

    /// tree-sitter's row and byte column of `byte`.
    pub fn point(&self, byte: usize) -> Point {
        let line = self.line_of(byte);
        Point::new(
            line.saturating_sub(1),
            byte.saturating_sub(self.start_of(line)),
        )
    }

    /// Where the 1-based `line` starts; the end of the source past the last.
    pub fn start_of(&self, line: usize) -> usize {
        self.starts
            .get(line.saturating_sub(1))
            .copied()
            .unwrap_or(self.len)
    }
}

/// Where the line holding `byte` starts.
pub fn line_start(source: &str, byte: usize) -> usize {
    source
        .get(..byte)
        .map_or(0, |before| before.rfind('\n').map_or(0, |at| at + 1))
}

/// The whitespace before `start` on its line, `None` when other text comes
/// first.
pub fn indent_before(source: &str, start: usize) -> Option<&str> {
    source
        .get(line_start(source, start)..start)
        .filter(|indent| indent.trim().is_empty())
}

/// What `walk`'s classifier says of an entity node.
pub struct Found<'t> {
    pub kind: &'static str,
    pub name: Name<'t>,
    pub scope: Option<Scope>,
    /// What the scope's receiver is, when it is declared outside the entity's
    /// span (a Go method's type) and the entity's id is built on it.
    pub owner: Option<Owner>,
    /// The node that wraps the entity's own and gives its span and hash, when
    /// there is one (a Python decorator list).
    pub outer: Option<SyntaxNode<'t>>,
    /// The last of the siblings after the entity's node that belong to it, when
    /// the grammar has no node around them all (a Dockerfile's stage). The
    /// span and the hash run on to its end.
    pub last: Option<SyntaxNode<'t>>,
    /// A static member sits beside an instance member of its name, so the id
    /// says it (`x.static`); the name does not.
    pub is_static: bool,
    /// Where the span begins when that is before the node, which the hash
    /// does not cover (Rust's outer attributes, siblings of the item).
    pub start: Option<usize>,
    /// Where the span ends when that is not where the node does. The hash
    /// covers no more than the node (not the `;` after a TypeScript test call
    /// or CommonJS export), nor less: what lies past the end is `excluded`.
    pub end: Option<usize>,
    /// Kinds of the node's children that hold its nested entities.
    pub body_kinds: &'static [&'static str],
    /// Nodes that nest under the entity as well, when they are not the
    /// children of a body (a variable's initializer, a test's callback body).
    pub nested: Vec<SyntaxNode<'t>>,
    /// Nodes inside the entity's own that nest beside it instead, because
    /// they lie past its `end` (what stands below a Make rule).
    pub siblings: Vec<SyntaxNode<'t>>,
}

impl<'t> Found<'t> {
    pub fn new(
        kind: &'static str,
        name: impl Into<Name<'t>>,
        body_kinds: &'static [&'static str],
    ) -> Self {
        Self {
            kind,
            name: name.into(),
            scope: None,
            owner: None,
            outer: None,
            last: None,
            is_static: false,
            start: None,
            end: None,
            body_kinds,
            nested: Vec::new(),
            siblings: Vec::new(),
        }
    }
}

/// What names an entity.
pub enum Name<'t> {
    /// The node whose text is the id's name and whose leaves stay out of the
    /// structural hash.
    Node(SyntaxNode<'t>),
    /// A name put together from several nodes (Rust's `Trait for Type`);
    /// `excluded` is what the structural hash leaves out.
    Composed {
        text: String,
        excluded: Vec<SyntaxNode<'t>>,
    },
    /// The same, for a name whose spaces carry meaning (CSS's `.a .b`), so
    /// the plugin says how its id spells it.
    Spelled {
        text: String,
        id: String,
        excluded: Vec<SyntaxNode<'t>>,
    },
}

impl<'t> From<SyntaxNode<'t>> for Name<'t> {
    fn from(node: SyntaxNode<'t>) -> Self {
        Self::Node(node)
    }
}

/// A name split from the scope it carries (`function M.sub.f`: `f` in
/// `M › sub`): the entity is a member of the receiver, not a child of what
/// encloses it.
pub struct Scope {
    pub receiver: String,
    pub name: String,
}

/// An entity named by kind and name: the first one pushed so far, else the
/// top-level entity of that name wherever it is declared. One that is nested
/// in another entity is the parent, not a receiver.
#[derive(Clone)]
pub struct Owner {
    pub kind: &'static str,
    pub name: String,
}

enum ResolvedOwner {
    Child(usize),
    Receiver(usize),
    Unresolved,
}

/// What an entity's id is built on, before twins take their ordinals.
enum IdBase {
    /// `path::kind::`, a top-level entity.
    Root(String),
    /// The id of this entity: a parent, or a receiver declared before.
    Entity(usize),
    /// The top-level entity this names, wherever it is declared.
    Owner(Owner),
}

/// An entity's id, as `finish` builds it: `tail` on `base`.
struct IdPart {
    base: IdBase,
    tail: String,
}

/// Where `place` puts an entity: what scopes its name, which entity encloses
/// it, and the id its own is built on instead of the parent's.
struct Placement {
    scope: Option<Scope>,
    parent: Option<usize>,
    owner: Option<IdBase>,
    is_static: bool,
    /// What the id carries instead of the name, when they differ.
    id_name: Option<String>,
}

/// What differs between the two kinds of file.
enum Style {
    /// Ranges are trimmed and take a trailing comment.
    Data,
    /// Ranges are the node's.
    Code,
}

/// Builds the entities of a file.
pub struct Extractor<'s> {
    path: &'s str,
    source: &'s str,
    style: Style,
    /// Ranges widen over the comment lines directly above them.
    comments: Option<Comments>,
    lines: LineIndex,
    entities: Vec<Entity>,
    /// Parent kinds that make a function a method (`impl`, `class`).
    method_parents: &'static [&'static str],
    /// Parallel to `entities`.
    id_parts: Vec<IdPart>,
}

impl<'s> Extractor<'s> {
    pub fn new(path: &'s str, source: &'s str) -> Self {
        Self::styled(path, source, Style::Data, None)
    }

    pub fn data(path: &'s str, source: &'s str, comments: Comments) -> Self {
        Self::styled(path, source, Style::Data, Some(comments))
    }

    pub fn code(path: &'s str, source: &'s str, comments: impl Into<Option<Comments>>) -> Self {
        Self::styled(path, source, Style::Code, comments.into())
    }

    /// A function that sits directly in an entity of one of `parents` is a
    /// method.
    #[must_use]
    pub fn methods_in(mut self, parents: &'static [&'static str]) -> Self {
        self.method_parents = parents;
        self
    }

    fn styled(path: &'s str, source: &'s str, style: Style, comments: Option<Comments>) -> Self {
        Self {
            path,
            source,
            style,
            comments,
            lines: LineIndex::new(source),
            entities: Vec::new(),
            method_parents: &[],
            id_parts: Vec::new(),
        }
    }

    /// The entities with their ids. Twins (entities whose ids would read the
    /// same) each take an ordinal by position, the first `#1` too, so the
    /// first can go while a later one stays; an id is built on its base's
    /// final id, ordinal included.
    pub fn finish(mut self) -> Vec<Entity> {
        let mut roots: FastMap<(&str, &str), usize> = FastMap::default();
        for (index, part) in self.id_parts.iter().enumerate() {
            if let IdBase::Root(kind) = &part.base {
                roots.entry((kind, &part.tail)).or_insert(index);
            }
        }
        let mut built_on: FastMap<usize, Vec<usize>> = FastMap::default();
        // Bases by length: one is longer than the id it is built on, so the
        // shortest left have every base that reads the same as theirs.
        let mut pending: BTreeMap<usize, Vec<(usize, String)>> = BTreeMap::new();
        for (index, part) in self.id_parts.iter().enumerate() {
            let base = match &part.base {
                IdBase::Root(kind) => Err(format!("{}::{kind}::{}", self.path, part.tail)),
                IdBase::Entity(base) => Ok(*base),
                IdBase::Owner(owner) => match roots.get(&(owner.kind, owner.name.as_str())) {
                    Some(&base) => Ok(base),
                    None => Err(format!(
                        "{}::{}::{}::{}",
                        self.path, owner.kind, owner.name, part.tail
                    )),
                },
            };
            match base {
                Ok(base) => built_on.entry(base).or_default().push(index),
                Err(base) => pending.entry(base.len()).or_default().push((index, base)),
            }
        }
        let mut ids = vec![String::new(); self.id_parts.len()];
        while let Some((_, mut bases)) = pending.pop_first() {
            bases.sort_unstable_by_key(|&(index, _)| index);
            let mut sizes: FastMap<&str, usize> = FastMap::default();
            for (_, base) in &bases {
                *sizes.entry(base.as_str()).or_default() += 1;
            }
            let mut ranks: FastMap<&str, usize> = FastMap::default();
            for (index, base) in &bases {
                let id = if sizes.get(base.as_str()).is_some_and(|&size| size > 1) {
                    let rank = ranks.entry(base.as_str()).or_default();
                    *rank += 1;
                    format!("{base}#{rank}")
                } else {
                    base.clone()
                };
                for &child in built_on.get(index).into_iter().flatten() {
                    if let Some(part) = self.id_parts.get(child) {
                        let base = format!("{id}::{}", part.tail);
                        pending.entry(base.len()).or_default().push((child, base));
                    }
                }
                if let Some(slot) = ids.get_mut(*index) {
                    *slot = id;
                }
            }
        }
        for (entity, id) in self.entities.iter_mut().zip(ids) {
            entity.id = id;
        }
        self.entities
    }

    /// Pushes the entities of the tree below `root`, in document order.
    /// `classify` says which nodes are entities; the others are looked
    /// through. The children of an entity's `body_kinds` nodes nest under it.
    pub fn walk<'t>(
        &mut self,
        root: SyntaxNode<'t>,
        mut classify: impl FnMut(SyntaxNode<'t>) -> Option<Found<'t>>,
    ) {
        let mut pending = vec![(root, None)];
        while let Some((node, parent)) = pending.pop() {
            let before = pending.len();
            let Some(found) = classify(node) else {
                pending.extend(node.named_children().map(|child| (child, parent)));
                pending[before..].reverse();
                continue;
            };
            let ranges = |nodes: Vec<SyntaxNode>| -> Vec<_> {
                nodes.iter().map(|node| node.byte_range()).collect()
            };
            let (name, excluded, id_name) = match found.name {
                Name::Node(name) => (name.text().to_owned(), vec![name.byte_range()], None),
                Name::Composed { text, excluded } => {
                    let id_name = without_layout_spaces(&text, "<>()[]{},.:;");
                    (text, ranges(excluded), id_name)
                }
                Name::Spelled { text, id, excluded } => (text, ranges(excluded), Some(id)),
            };
            let outer = found.outer.unwrap_or(node);
            let last = found.last.unwrap_or(outer);
            let range =
                found.start.unwrap_or(outer.start_byte())..found.end.unwrap_or(last.end_byte());
            let enclosing = parent;
            let (scope, parent, owner) =
                match found.owner.map(|owner| (self.resolve_owner(&owner), owner)) {
                    Some((ResolvedOwner::Child(index), _)) => (None, Some(index), None),
                    Some((ResolvedOwner::Receiver(index), _)) => {
                        (found.scope, parent, Some(IdBase::Entity(index)))
                    }
                    Some((ResolvedOwner::Unresolved, owner)) => {
                        (found.scope, parent, Some(IdBase::Owner(owner)))
                    }
                    None => (found.scope, parent, None),
                };
            let placement = Placement {
                scope,
                parent,
                owner,
                is_static: found.is_static,
                id_name,
            };
            let is_method = found.kind == "function"
                && placement
                    .parent
                    .and_then(|parent| self.entities.get(parent))
                    .is_some_and(|parent| self.method_parents.contains(&parent.kind.as_str()));
            let kind = if is_method { "method" } else { found.kind };
            let hash = Some(StructuralHash::Deferred(
                outer.deferred_hash(last, excluded),
            ));
            let index = self.place(kind, name, placement, range, hash);
            let bodies: Vec<_> = node
                .named_children()
                .filter(|child| found.body_kinds.contains(&child.kind()))
                .collect();
            for body in bodies {
                pending.extend(body.named_children().map(|child| (child, Some(index))));
            }
            pending.extend(found.nested.into_iter().map(|child| (child, Some(index))));
            pending.extend(found.siblings.into_iter().map(|node| (node, enclosing)));
            pending[before..].reverse();
        }
    }

    /// The entity a receiver declared outside the entity's span names: the
    /// first one pushed so far (so that moving a method does not change its
    /// id), else unresolved until `finish` finds a top-level one. One nested
    /// in another entity is no receiver but the parent.
    fn resolve_owner(&self, owner: &Owner) -> ResolvedOwner {
        let found = self
            .entities
            .iter()
            .position(|entity| entity.kind == owner.kind && entity.name == owner.name)
            .and_then(|index| self.entities.get(index).map(|entity| (index, entity)));
        match found {
            Some((index, entity)) if entity.parent.is_some() => ResolvedOwner::Child(index),
            Some((index, _)) => ResolvedOwner::Receiver(index),
            None => ResolvedOwner::Unresolved,
        }
    }

    /// An entity whose id is built on `name` and the parent's id; `scope` can
    /// shorten the name the entity itself carries.
    pub fn push(
        &mut self,
        kind: &str,
        name: String,
        scope: Option<Scope>,
        parent: Option<usize>,
        range: Range<usize>,
        structural_hash: Option<String>,
    ) -> usize {
        let placement = Placement {
            scope,
            parent,
            owner: None,
            is_static: false,
            id_name: None,
        };
        self.place(
            kind,
            name,
            placement,
            range,
            structural_hash.map(StructuralHash::Computed),
        )
    }

    /// `push`, with the id built on `owner` instead of the parent's.
    fn place(
        &mut self,
        kind: &str,
        name: String,
        placement: Placement,
        range: Range<usize>,
        structural_hash: Option<StructuralHash>,
    ) -> usize {
        let Placement {
            scope,
            parent,
            owner,
            is_static,
            id_name,
        } = placement;
        let range =
            match (&self.style, self.comments) {
                (Style::Data, Some(comments)) => self.with_trailing_comment(
                    without_comments_below(self.source, trimmed(self.source, range), comments.line),
                ),
                (Style::Data, None) => self.with_trailing_comment(trimmed(self.source, range)),
                (Style::Code, Some(comments)) => {
                    range.start
                        ..self
                            .line_comment_end(range.end, comments)
                            .unwrap_or(range.end)
                }
                (Style::Code, None) => range,
            };
        let start = self.comments.map_or(range.start, |comments| {
            let start = comment_start(self.source, range.start, comments);
            // Lines that only look like comments at the end of the entity
            // before (a `#` line of a YAML block scalar) are that entity's.
            // Pushed in document order, the entities that can end among
            // them are those starting there and the enclosing ones of the
            // last before.
            let before = self
                .entities
                .iter()
                .rposition(|entity| entity.span.start_byte <= start);
            let enclosing =
                std::iter::successors(before, |&index| self.entities.get(index)?.parent);
            let previous_end = self
                .entities
                .get(before.map_or(0, |index| index + 1)..)
                .into_iter()
                .flatten()
                .chain(enclosing.filter_map(|index| self.entities.get(index)))
                .map(|entity| entity.span.end_byte)
                .filter(|end| (start + 1..=range.start).contains(end))
                .max();
            let Some(previous_end) = previous_end else {
                return start;
            };
            self.source
                .get(previous_end..)
                .and_then(|rest| rest.find('\n'))
                .map(|at| previous_end + at + 1)
                .filter(|&below| below <= range.start)
                .and_then(|below| {
                    let rest = self.source.get(below..)?;
                    Some(below + comment_start(rest, range.start - below, comments))
                })
                .unwrap_or(range.start)
        });
        let range = start..range.end;
        let end = match self.style {
            Style::Data => range.end.saturating_sub(1).max(range.start),
            Style::Code => range.end,
        };
        let (start_line, end_line) = (self.lines.line_of(range.start), self.lines.line_of(end));
        // An index is no identity: it moves when items before it come or go,
        // so one side's `1` could be another item than the other side's.
        let item_hash = match &structural_hash {
            Some(StructuralHash::Computed(hash)) if kind == "item" => hash.get(..8),
            _ => None,
        };
        let tail = format!(
            "{}{}{}",
            item_hash.or(id_name.as_deref()).unwrap_or(&name),
            if is_static { ".static" } else { "" },
            match kind {
                "setter" => ".setter",
                "deleter" => ".deleter",
                _ => "",
            }
        );
        let base = owner
            .or_else(|| parent.map(IdBase::Entity))
            .unwrap_or_else(|| IdBase::Root(kind.to_owned()));
        self.id_parts.push(IdPart { base, tail });
        let (receiver, name) = match scope {
            Some(scope) => (Some(scope.receiver), scope.name),
            None => (None, name),
        };
        self.entities.push(Entity {
            id: String::new(),
            kind: kind.to_owned(),
            name,
            parent: parent.filter(|_| receiver.is_none()),
            receiver,
            span: Span {
                start_line,
                end_line,
                start_byte: range.start,
                end_byte: range.end,
            },
            structural_hash,
        });
        self.entities.len() - 1
    }

    /// Where the line comment behind an entity that ends at `end` stops
    /// (`} // namespace shop`): it belongs to the entity, or a new entity's
    /// last line would be a change of the enclosing one as well.
    fn line_comment_end(&self, end: usize, comments: Comments) -> Option<usize> {
        let line = self.source.get(end..)?.split('\n').next()?.trim_end();
        line.trim_start()
            .starts_with(comments.line)
            .then_some(end + line.len())
    }

    /// A comment after the entity on its own line belongs to it, or changing
    /// the comment would change the enclosing entity as well.
    fn with_trailing_comment(&self, range: Range<usize>) -> Range<usize> {
        let rest = self.source.get(range.end..).unwrap_or_default();
        let line = rest.split('\n').next().unwrap_or_default();
        let after_separator = line.trim_start_matches([' ', '\t', ',']);
        if after_separator.starts_with("//")
            || after_separator.starts_with("/*")
            || after_separator.starts_with('#')
        {
            range.start..range.end + line.trim_end().len()
        } else {
            range
        }
    }
}

/// A composed name as written can be spaced either way (`Foo<A, B>`,
/// `M . f`); its id has one space where words are separated and none around
/// `joints`. `None` when there is nothing to change.
pub fn without_layout_spaces(text: &str, joints: &str) -> Option<String> {
    if !text.contains(char::is_whitespace) {
        return None;
    }
    let is_joint = |character: char| joints.contains(character);
    let mut spaced = String::with_capacity(text.len());
    let mut pending_space = false;
    for character in text.chars() {
        if character.is_whitespace() {
            pending_space = true;
            continue;
        }
        if pending_space && !spaced.chars().next_back().is_none_or(is_joint) && !is_joint(character)
        {
            spaced.push(' ');
        }
        pending_space = false;
        spaced.push(character);
    }
    Some(spaced)
}

/// `name` without the bracketed group that ends it, nested groups included:
/// `Add` of `Add((int, int), Item)`.
pub fn without_last_group(name: &str, open: char, close: char) -> Option<&str> {
    if !name.ends_with(close) {
        return None;
    }
    let mut depth = 0;
    let (start, _) = name.char_indices().rev().find(|&(_, character)| {
        if character == close {
            depth += 1;
        } else if character == open {
            depth -= 1;
        }
        depth == 0
    })?;
    name.get(..start)
}

/// How many parameters the group that ends `signature` lists: 2 for
/// `Add((int, int), Item)`.
pub fn parameter_count(signature: &str) -> Option<usize> {
    let head = without_last_group(signature, '(', ')')?;
    let parameters = signature.get(head.len() + 1..signature.len() - 1)?;
    let mut depth = 0_usize;
    let mut count = usize::from(!parameters.is_empty());
    for character in parameters.chars() {
        match character {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => count += 1,
            _ => {}
        }
    }
    Some(count)
}

/// `range` without the comment lines that end it at its own indentation or
/// less: tree-sitter-yaml puts the comment above a key in the entry before.
pub fn without_comments_below(
    source: &str,
    range: Range<usize>,
    line_comment: &str,
) -> Range<usize> {
    let line_start = |end: usize| line_start(source, end);
    let column = range.start - line_start(range.start);
    let mut end = range.end;
    loop {
        let last_line = line_start(end);
        let is_comment_below = last_line > range.start
            && source.get(last_line..end).is_some_and(|line| {
                let text = line.trim_start();
                text.starts_with(line_comment) && line.len() - text.len() <= column
            });
        if !is_comment_below {
            return range.start..end;
        }
        end = source
            .get(..last_line)
            .map_or(range.start, |text| text.trim_end().len());
    }
}

/// Where an entity starting at `start` really begins: the comment lines
/// directly above it (no blank line between) belong to it. Left
/// out of its span, they would count as top-level text and stretch the module
/// entity over the whole file.
pub fn comment_start(source: &str, start: usize, comments: Comments) -> usize {
    let line_start = |end: usize| line_start(source, end);
    let mut begin = line_start(start);
    if source
        .get(begin..start)
        .is_none_or(|indent| !indent.trim().is_empty())
    {
        return start;
    }
    let mut comment_start = start;
    let mut block_end = false;
    while begin > 0 {
        let previous = line_start(begin - 1);
        let Some(line) = source.get(previous..begin - 1) else {
            break;
        };
        let text = line.trim();
        let comment = if block_end {
            block_end = !comments.opens_block(text);
            true
        } else if text.starts_with(comments.line) {
            !comments
                .inner_doc
                .is_some_and(|inner| text.starts_with(inner))
        } else if comments.closes_block(text) {
            block_end = !comments.opens_block(text);
            true
        } else {
            false
        };
        if !comment {
            break;
        }
        comment_start = previous + (line.len() - line.trim_start().len());
        begin = previous;
    }
    if block_end { start } else { comment_start }
}
