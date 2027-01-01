use std::borrow::Cow;
use std::cell::{Cell, OnceCell};
use std::cmp::Reverse;
use std::hash::Hash;

use similar::{Algorithm, DiffTag, capture_diff_slices};

use crate::parsed::Parsed;
use crate::{Side, Sides};
use semdiff_lang_api::Language;
use semdiff_lang_api::extract::{Entity, scope};
use semdiff_lang_api::syntax::{SyntaxNode, is_comment};
use semdiff_lang_api::{FastMap, FastSet};

pub const SIMILARITY_THRESHOLD: f64 = 0.5;

#[derive(Debug, Clone, Copy)]
pub struct Pair {
    pub old: usize,
    pub new: usize,
    pub renamed: bool,
    pub moved: bool,
    /// Moved to another parent (or, in Go, receiver).
    pub reparented: bool,
    /// The nearest of this pair and its ancestors (old and new entity) that an
    /// entity was put around or taken away from around
    /// (`LanguageInfo::wraps_entities`), whose new indentation is no change.
    pub rewrapped: Option<(usize, usize)>,
}

type Chain<'a> = Vec<(&'a str, &'a str)>;

struct Candidate<'a> {
    index: usize,
    entity: &'a Entity,
    side: &'a Parsed,
    /// (kind, name) of the ancestors, outermost first.
    chain: Chain<'a>,
    /// The entity it is a member of: its parent, or the type its receiver
    /// names when that is in this file.
    owner: Option<usize>,
    has_members: bool,
    /// What its id adds to its owner's, without the ordinal that tells
    /// twins apart.
    own_id: &'a str,
    words: FastSet<&'a str>,
    taken: Cell<bool>,
    /// The passes compare one candidate with many: its deferred hash walks
    /// the subtree once.
    hash: OnceCell<Option<Cow<'a, str>>>,
}

impl Candidate<'_> {
    fn structural_hash(&self) -> Option<&str> {
        self.hash
            .get_or_init(|| {
                self.entity
                    .structural_hash
                    .as_ref()?
                    .compute(&self.side.syntax)
            })
            .as_deref()
    }
}

fn candidates(side: &Parsed) -> Vec<Candidate<'_>> {
    let mut types: FastMap<&str, usize> = FastMap::default();
    for (index, entity) in side.entities.iter().enumerate() {
        if entity.kind == "type" && entity.parent.is_none() {
            types.entry(&entity.name).or_insert(index);
        }
    }
    let owners: Vec<Option<usize>> = side
        .entities
        .iter()
        .map(|entity| {
            entity
                .parent
                .or_else(|| types.get(entity.receiver.as_deref()?).copied())
        })
        .collect();
    let with_members: FastSet<usize> = owners.iter().copied().flatten().collect();
    side.entities
        .iter()
        .zip(owners)
        .enumerate()
        .map(|(index, (entity, owner))| {
            let chain = scope(&side.entities, index);
            let words = words(
                side.syntax
                    .source()
                    .get(entity.span.start_byte..entity.span.end_byte)
                    .unwrap_or_default(),
            )
            .collect();
            Candidate {
                index,
                entity,
                side,
                chain,
                owner,
                has_members: with_members.contains(&index),
                own_id: own_id(&side.entities, entity, owner),
                words,
                taken: Cell::new(false),
                hash: OnceCell::new(),
            }
        })
        .collect()
}

pub fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|character: char| !character.is_alphanumeric() && character != '_')
        .filter(|word| !word.is_empty())
}

fn own_id<'a>(entities: &[Entity], entity: &'a Entity, owner: Option<usize>) -> &'a str {
    let id = entity.id.as_str();
    let own = owner
        .and_then(|owner| entities.get(owner))
        .and_then(|owner| id.strip_prefix(owner.id.as_str())?.strip_prefix("::"))
        .unwrap_or(id);
    split_ordinal(own).map_or(own, |(base, _)| base)
}

/// An id and the ordinal at its end, if it has one.
fn split_ordinal(id: &str) -> Option<(&str, &str)> {
    id.rsplit_once('#').filter(|(base, ordinal)| {
        !base.is_empty() && !ordinal.is_empty() && ordinal.bytes().all(|byte| byte.is_ascii_digit())
    })
}

/// Gives each entity on the old side only an id of its own (`x#-2` for the
/// second `x`) when an entity of the new side has its id. Ordinals count by
/// position, so the twins behind a deleted one move up to its id.
pub fn rename_deleted_twins(old: &mut [Entity], new: &[Entity], pairs: &[Pair]) {
    let new_of_old: FastMap<usize, &Entity> = pairs
        .iter()
        .filter_map(|pair| Some((pair.old, new.get(pair.new)?)))
        .collect();
    let new_ids: FastSet<&str> = new.iter().map(|entity| entity.id.as_str()).collect();
    let mut ids: Vec<String> = Vec::with_capacity(old.len());
    for (index, entity) in old.iter().enumerate() {
        // The parent, and what the id adds to the parent's.
        let inside = entity.parent.and_then(|parent| {
            let own = entity.id.strip_prefix(old.get(parent)?.id.as_str())?;
            Some((parent, own))
        });
        let mut id = inside
            .and_then(|(parent, own)| Some(format!("{}{own}", ids.get(parent)?)))
            .unwrap_or_else(|| entity.id.clone());
        if !new_of_old.contains_key(&index) && new_ids.contains(id.as_str()) {
            // Beside the parent's other members, when it has another ordinal
            // on the new side.
            if let Some((parent, own)) = inside
                && let Some(parent) = new_of_old.get(&parent)
            {
                id = format!("{}{own}", parent.id);
            }
            let (base, ordinal) = split_ordinal(&id).unwrap_or((&id, "1"));
            id = format!("{base}#-{ordinal}");
        }
        ids.push(id);
    }
    for (entity, id) in old.iter_mut().zip(ids) {
        entity.id = id;
    }
}

fn same_structure(old: &Candidate, new: &Candidate) -> bool {
    old.structural_hash()
        .is_some_and(|hash| new.structural_hash() == Some(hash))
}

/// The whole lines an entity is on, without the indentation: with what
/// stands beside it, such as a field's `;`.
fn lines_of<'a>(source: &'a str, entity: &Entity) -> &'a str {
    let start = source
        .get(..entity.span.start_byte)
        .and_then(|before| before.rfind('\n'))
        .map_or(0, |at| at + 1);
    let end = source
        .get(entity.span.end_byte..)
        .and_then(|after| after.find('\n'))
        .map_or(source.len(), |at| entity.span.end_byte + at);
    source.get(start..end).unwrap_or_default().trim()
}

/// The syntax kind id and non-comment leaf tokens of a block's header before
/// its body, such as `(if_statement, ["if", "(", "ready", ")"])`.
pub(crate) type BlockHeader<'a> = (u16, Vec<&'a str>);

/// The kind and non-comment leaf tokens of the header of each block that holds
/// an entity within its parent, such as `(if_statement, ["if", "(", "ready",
/// ")"])`, innermost first. Layout and comments do not affect the key.
fn enclosing_blocks<'a>(side: &'a Parsed, entity: &Entity) -> Vec<BlockHeader<'a>> {
    let parent_start = entity
        .parent
        .and_then(|parent| side.entities.get(parent))
        .map_or(0, |parent| parent.span.start_byte);
    let mut node = side
        .syntax
        .descendant_for_byte_range(entity.span.start_byte, entity.span.end_byte);
    let bare_blocks = side.language.info().bare_block_kinds;
    let mut blocks = Vec::new();
    while let Some(current) = node {
        let Some(parent) = current.parent() else {
            break;
        };
        if parent.parent().is_none() || parent.start_byte() < parent_start {
            break;
        }
        // The siblings of `current` in a list of statements are no header.
        let is_statement_list = bare_blocks.contains(&parent.kind())
            || parent
                .children()
                .find(|child| !is_comment(child.kind()))
                .is_some_and(|first| first.text() == "{");
        if !is_statement_list {
            let header = header_leaves(parent, current.start_byte());
            if !header.is_empty() {
                blocks.push((parent.kind_id(), header));
            }
        }
        node = Some(parent);
    }
    blocks
}

/// Non-comment leaf texts of `node`'s direct children starting before
/// `stop_before`.
pub(crate) fn header_leaves<'a>(node: SyntaxNode<'a>, stop_before: usize) -> Vec<&'a str> {
    let mut leaves = Vec::new();
    let mut pending: Vec<SyntaxNode<'a>> = node
        .children()
        .take_while(|child| child.start_byte() < stop_before)
        .collect();
    pending.reverse();
    while let Some(current) = pending.pop() {
        if is_comment(current.kind()) {
            continue;
        }
        if current.has_children() {
            let before = pending.len();
            pending.extend(current.children());
            pending[before..].reverse();
        } else {
            let text = current.text().trim();
            if !text.is_empty() {
                leaves.push(text);
            }
        }
    }
    leaves
}

fn word_overlap(old: &Candidate, new: &Candidate) -> f64 {
    let union = old.words.union(&new.words).count();
    if union == 0 {
        return 0.0;
    }
    old.words.intersection(&new.words).count() as f64 / union as f64
}

/// `function` and `method` are one family: moving a function into an impl or
/// class changes its kind but not what it is.
fn same_kind(old: &Entity, new: &Entity) -> bool {
    pairing_kind(&old.kind) == pairing_kind(&new.kind) && item_group(old) == item_group(new)
}

/// The array an item belongs to when its parent does not say: TOML array
/// tables are named `bin[0]`, `bin[1]`, and elements of different `[[header]]`s
/// are unrelated. Positional items (`0`, `1`) and other entities have none.
fn item_group(entity: &Entity) -> &str {
    if entity.kind != "item" {
        return "";
    }
    entity
        .name
        .strip_suffix(']')
        .and_then(|name| name.rsplit_once('['))
        .map_or("", |(group, _)| group)
}

fn pairing_kind(kind: &str) -> &str {
    if kind == "method" { "function" } else { kind }
}

/// Pairs the entities of one file across its two sides. Ids are not
/// enough: they embed the file path, which changes when the file is renamed.
fn pair_entities(old: &Parsed, new: &Parsed) -> Vec<Pair> {
    let old_side = candidates(old);
    let new_side = candidates(new);
    let (all_old, all_new): (Vec<_>, Vec<_>) =
        (old_side.iter().collect(), new_side.iter().collect());
    let aligned = OnceCell::new();
    // Which groups must pair in order is known only once every pass has
    // paired, and pairing a group in order can call for another.
    let mut in_order = FastSet::default();
    let mut pairs = loop {
        let (mut pairs, twins) = pair_by_name(old, new, &old_side, &new_side, &aligned, &in_order);
        for (same_ancestors, exact) in [
            (true, Some(same_structure as Matches)),
            (false, Some(same_structure)),
            (true, None),
        ] {
            let eligible = |old_candidate: &Candidate, new_candidate: &Candidate| {
                !same_ancestors || old_candidate.chain == new_candidate.chain
            };
            pairs.extend(pair_matching(&all_old, &all_new, eligible, exact));
        }
        pairs.extend(pair_by_base_name(&all_old, &all_new, new.language));
        let forced = out_of_order(&pairs, &twins);
        if forced.iter().all(|twin| in_order.contains(twin)) {
            break pairs;
        }
        in_order.extend(forced);
        for candidate in old_side.iter().chain(&new_side) {
            candidate.taken.set(false);
        }
    };
    unpair_members_of_unpaired_containers(&old.entities, &new.entities, &mut pairs);
    pairs
}

/// The twins whose groups must pair in order to keep what their order says: a
/// later pass paired one the group left with another member of the group, and
/// crossing pairs would pair differently once one is staged.
fn out_of_order(pairs: &[Pair], twins: &[Twins]) -> Vec<usize> {
    let new_of_old: FastMap<usize, usize> = pairs.iter().map(|pair| (pair.old, pair.new)).collect();
    twins
        .iter()
        .flat_map(|group| {
            group.left.iter().copied().filter(|twin| {
                new_of_old
                    .get(twin)
                    .is_some_and(|new_index| group.new_group.contains(new_index))
            })
        })
        .collect()
}

type Matches = fn(&Candidate, &Candidate) -> bool;

/// Pairs each unpaired new candidate with the first unpaired old one of its
/// kind, of those `eligible`, that `exact` matches; with no `exact`, the one
/// of most word overlap.
fn pair_matching(
    old_side: &[&Candidate],
    new_side: &[&Candidate],
    eligible: impl Fn(&Candidate, &Candidate) -> bool,
    exact: Option<Matches>,
) -> Vec<Pair> {
    let mut pairs = Vec::new();
    for new_candidate in new_side {
        if new_candidate.taken.get() {
            continue;
        }
        let mut free = old_side.iter().filter(|old_candidate| {
            !old_candidate.taken.get()
                && same_kind(old_candidate.entity, new_candidate.entity)
                && eligible(old_candidate, new_candidate)
        });
        let found = match exact {
            Some(matches) => free.find(|old_candidate| matches(old_candidate, new_candidate)),
            None => free
                .map(|old_candidate| (old_candidate, word_overlap(old_candidate, new_candidate)))
                .filter(|&(_, score)| score >= SIMILARITY_THRESHOLD)
                .reduce(|best, next| if next.1 > best.1 { next } else { best })
                .map(|(old_candidate, _)| old_candidate),
        };
        if let Some(old_candidate) = found {
            old_candidate.taken.set(true);
            new_candidate.taken.set(true);
            pairs.push(Pair {
                old: old_candidate.index,
                new: new_candidate.index,
                renamed: old_candidate.entity.name != new_candidate.entity.name,
                moved: false,
                reparented: false,
                rewrapped: None,
            });
        }
    }
    pairs
}

/// Pairs the one unpaired old and the one unpaired new entity of a kind, of
/// the same ancestors, whose names differ but share a base name: a function
/// whose name says its signature (Swift's `add(item:)` to
/// `add(item:quantity:)`) is the same function when nothing else is left to
/// take either name.
fn pair_by_base_name(
    old_side: &[&Candidate],
    new_side: &[&Candidate],
    language: Language,
) -> Vec<Pair> {
    /// The positions of the unpaired candidates whose base name differs from
    /// their name, by kind, ancestors and base name.
    fn by_base_name<'k, 'a>(
        side: &'k [&'k Candidate<'a>],
        language: Language,
    ) -> FastMap<(&'k str, &'k Chain<'a>, &'k str), Vec<usize>> {
        let mut groups: FastMap<_, Vec<usize>> = FastMap::default();
        for (position, candidate) in side.iter().enumerate() {
            let name = candidate.entity.name.as_str();
            let base = language.base_name(name);
            if candidate.taken.get() || base == name {
                continue;
            }
            let key = (pairing_kind(&candidate.entity.kind), &candidate.chain, base);
            groups.entry(key).or_default().push(position);
        }
        groups
    }
    let (old_groups, new_groups) = (
        by_base_name(old_side, language),
        by_base_name(new_side, language),
    );
    let mut pairs = Vec::new();
    for (key, new_positions) in &new_groups {
        let (Some(&[old_position]), &[new_position]) = (
            old_groups.get(key).map(Vec::as_slice),
            new_positions.as_slice(),
        ) else {
            continue;
        };
        let (Some(old_candidate), Some(new_candidate)) =
            (old_side.get(old_position), new_side.get(new_position))
        else {
            continue;
        };
        old_candidate.taken.set(true);
        new_candidate.taken.set(true);
        pairs.push(Pair {
            old: old_candidate.index,
            new: new_candidate.index,
            renamed: true,
            moved: false,
            reparented: false,
            rewrapped: None,
        });
    }
    pairs
}

/// Pairs the renamed containers of one depth, so that their members pair
/// with each other before a namesake elsewhere can take them. One whose
/// namesake is still unpaired on the other side may have moved there instead.
fn pair_renamed_containers(
    old_side: &[Candidate],
    new_side: &[Candidate],
    depth: usize,
    old_of_new: &mut [Option<usize>],
) -> Vec<Pair> {
    fn renamed<'s, 'a>(
        side: &'s [Candidate<'a>],
        other: &[Candidate],
        depth: usize,
    ) -> Vec<&'s Candidate<'a>> {
        let mut containers: Vec<_> = side
            .iter()
            .filter(|candidate| {
                candidate.has_members && !candidate.taken.get() && candidate.chain.len() == depth
            })
            .collect();
        if !containers.is_empty() {
            let free_names: FastSet<(&str, &str)> = other
                .iter()
                .filter(|candidate| !candidate.taken.get())
                .map(|candidate| name_key(candidate.entity))
                .collect();
            containers.retain(|candidate| !free_names.contains(&name_key(candidate.entity)));
        }
        containers
    }
    let old_containers = renamed(old_side, new_side, depth);
    let new_containers = renamed(new_side, old_side, depth);
    let mut pairs = Vec::new();
    for exact in [Some(same_structure as Matches), None] {
        pairs.extend(pair_matching(
            &old_containers,
            &new_containers,
            |old, new| same_owner(old, new, old_of_new),
            exact,
        ));
    }
    for pair in &pairs {
        if let Some(slot) = old_of_new.get_mut(pair.new) {
            *slot = Some(pair.old);
        }
    }
    pairs
}

fn name_key(entity: &Entity) -> (&str, &str) {
    (pairing_kind(&entity.kind), &entity.name)
}

/// Pairs same-named entities shallow to deep, first among the members of
/// paired owners, then across owners (a move), then whatever their
/// ancestors, an unchanged one before an edited one. Renamed containers pair
/// on the way down, for their members to be those of paired owners. Within a
/// group they pair in order (crossing pairs would pair differently once one
/// is staged), as many unchanged ones as can be, so that a same-named entity
/// added above an unchanged one is the addition; those in the same block on both
/// sides come first, and can cross the others. A group with a twin of
/// `in_order` pairs in order outright.
///
/// Also gives the groups of twins.
fn pair_by_name<'a>(
    old: &Parsed,
    new: &Parsed,
    old_side: &[Candidate<'a>],
    new_side: &[Candidate<'a>],
    aligned: &OnceCell<FastMap<usize, usize>>,
    in_order: &FastSet<usize>,
) -> (Vec<Pair>, Vec<Twins>) {
    let naming = NamePairing {
        old,
        new,
        old_side,
        new_side,
        aligned,
        in_order,
    };
    let mut pairs = Vec::new();
    let mut twins = Vec::new();
    let mut old_of_new: Vec<Option<usize>> = vec![None; new.entities.len()];
    let deepest = new_side
        .iter()
        .map(|candidate| candidate.chain.len())
        .max()
        .unwrap_or_default();
    for depth in 0..=deepest {
        pair_renamed_beside_namesake(old_side, new_side, depth, &mut pairs, &mut old_of_new);
        for by_owner in [true, false] {
            // Twins are told apart by the ordinals of their ids, so a group
            // is the entities that share an id but for its ordinal. A paired
            // owner stands for the ancestors, which may be renamed.
            type Key<'a> = (&'a [(&'a str, &'a str)], &'a str, Option<usize>);
            fn key<'a>(candidate: &'a Candidate<'_>, owner: Option<usize>) -> Key<'a> {
                let chain = if owner.is_some() {
                    &[]
                } else {
                    candidate.chain.as_slice()
                };
                (chain, candidate.own_id, owner)
            }
            let mut groups: FastMap<Key, (Vec<usize>, Vec<usize>)> = FastMap::default();
            for (index, candidate) in old_side.iter().enumerate() {
                if !candidate.taken.get() && candidate.chain.len() == depth {
                    let group = groups.entry(key(candidate, candidate.owner.filter(|_| by_owner)));
                    group.or_default().0.push(index);
                }
            }
            for (index, candidate) in new_side.iter().enumerate() {
                if candidate.taken.get() || candidate.chain.len() != depth {
                    continue;
                }
                let owner = candidate
                    .owner
                    .filter(|_| by_owner)
                    .map(|owner| old_of_new.get(owner).copied().flatten());
                if owner == Some(None) {
                    continue;
                }
                if let Some(group) = groups.get_mut(&key(candidate, owner.flatten())) {
                    group.1.push(index);
                }
            }
            for (old_group, new_group) in groups.into_values() {
                naming.pair_group(
                    old_group,
                    new_group,
                    &mut pairs,
                    &mut old_of_new,
                    &mut twins,
                );
            }
        }
        pairs.extend(pair_renamed_containers(
            old_side,
            new_side,
            depth,
            &mut old_of_new,
        ));
    }
    // An unchanged namesake first: a method whose class changed too much to
    // pair is not taken by a new function of its name.
    fn same_name(old: &Candidate, new: &Candidate) -> bool {
        old.entity.name == new.entity.name
    }
    fn unchanged(old: &Candidate, new: &Candidate) -> bool {
        same_name(old, new) && same_structure(old, new)
    }
    let (all_old, all_new): (Vec<_>, Vec<_>) =
        (old_side.iter().collect(), new_side.iter().collect());
    for matches in [unchanged as Matches, same_name] {
        pairs.extend(pair_matching(
            &all_old,
            &all_new,
            |_, _| true,
            Some(matches),
        ));
    }
    (pairs, twins)
}

/// What pairing a group of same-named entities in order needs.
struct NamePairing<'r, 'a> {
    old: &'r Parsed,
    new: &'r Parsed,
    old_side: &'r [Candidate<'a>],
    new_side: &'r [Candidate<'a>],
    aligned: &'r OnceCell<FastMap<usize, usize>>,
    /// Old twins whose groups pair in order outright.
    in_order: &'r FastSet<usize>,
}

impl NamePairing<'_, '_> {
    fn weigh(&self, old_index: usize, new_index: usize) -> Weight {
        self.old_side
            .get(old_index)
            .zip(self.new_side.get(new_index))
            .map_or(Weight::default(), |(old_candidate, new_candidate)| {
                let (old_entity, new_entity) = (old_candidate.entity, new_candidate.entity);
                let aligned = self.aligned.get_or_init(|| {
                    kept_lines(self.old.syntax.source(), self.new.syntax.source())
                        .into_iter()
                        .collect()
                });
                Weight {
                    identical: same_structure(old_candidate, new_candidate),
                    same_lines: lines_of(self.old.syntax.source(), old_entity)
                        == lines_of(self.new.syntax.source(), new_entity),
                    aligned: aligned.get(&old_entity.span.start_line)
                        == Some(&new_entity.span.start_line),
                }
            })
    }

    /// Pairs the twins of a group that are in the same block on both sides,
    /// then the others: a block takes its twins along when it moves, edited or
    /// not.
    fn pair_by_blocks(&self, old_group: &[usize], new_group: &[usize]) -> Vec<(usize, usize)> {
        match (old_group, new_group) {
            ([], _) | (_, []) => return Vec::new(),
            (&[old_index], &[new_index]) => return vec![(old_index, new_index)],
            _ => {}
        }
        let outright = old_group.iter().any(|twin| self.in_order.contains(twin));
        let in_order = |old: &[usize], new: &[usize], may_pair: &dyn Fn(usize, usize) -> bool| {
            if outright {
                old.iter().copied().zip(new.iter().copied()).collect()
            } else {
                pair_in_order(old, new, may_pair, |old_index, new_index| {
                    self.weigh(old_index, new_index)
                })
            }
        };
        let mut blocks: FastMap<Vec<BlockHeader>, Sides<Vec<usize>>> = FastMap::default();
        for (side, parsed, candidates, group) in [
            (Side::Old, self.old, self.old_side, old_group),
            (Side::New, self.new, self.new_side, new_group),
        ] {
            for &index in group {
                if let Some(candidate) = candidates.get(index) {
                    let block = enclosing_blocks(parsed, candidate.entity);
                    let twins = blocks.entry(block).or_default();
                    twins.get_mut(side).push(index);
                }
            }
        }
        let mut pairs = Vec::new();
        let mut others = Sides::<Vec<usize>>::default();
        let mut block_of_other = Sides::<FastMap<usize, usize>>::default();
        for (block, Sides { mut old, mut new }) in blocks.into_values().enumerate() {
            let found = in_order(&old, &new, &|_, _| true);
            old.retain(|twin| found.iter().all(|(paired, _)| paired != twin));
            new.retain(|twin| found.iter().all(|(_, paired)| paired != twin));
            pairs.extend(found);
            for (side, left) in [(Side::Old, old), (Side::New, new)] {
                let blocks = block_of_other.get_mut(side);
                blocks.extend(left.iter().map(|&twin| (twin, block)));
                others.get_mut(side).extend(left);
            }
        }
        others.old.sort_unstable();
        others.new.sort_unstable();
        // Twins left in one block could only pair across an unchanged one.
        // They are free for the other passes, which call for pairing outright
        // when they take one.
        pairs.extend(in_order(&others.old, &others.new, &|old, new| {
            block_of_other.old.get(&old) != block_of_other.new.get(&new)
        }));
        pairs.sort_unstable();
        pairs
    }

    /// Pairs one group of same-named entities, and records it as twins when a
    /// side has more than one.
    fn pair_group(
        &self,
        old_group: Vec<usize>,
        new_group: Vec<usize>,
        pairs: &mut Vec<Pair>,
        old_of_new: &mut [Option<usize>],
        twins: &mut Vec<Twins>,
    ) {
        let found = self.pair_by_blocks(&old_group, &new_group);
        if old_group.len() > 1 || new_group.len() > 1 {
            twins.push(Twins {
                left: old_group
                    .iter()
                    .copied()
                    .filter(|old_index| found.iter().all(|(paired, _)| paired != old_index))
                    .collect(),
                new_group,
            });
        }
        for (old_index, new_index) in found {
            for candidate in [self.old_side.get(old_index), self.new_side.get(new_index)]
                .into_iter()
                .flatten()
            {
                candidate.taken.set(true);
            }
            if let Some(slot) = old_of_new.get_mut(new_index) {
                *slot = Some(old_index);
            }
            pairs.push(Pair {
                old: old_index,
                new: new_index,
                renamed: false,
                moved: false,
                reparented: false,
                rewrapped: None,
            });
        }
    }
}

/// An entity renamed with its body unchanged while a new entity takes its
/// old name and refers to it (a wrapper around it, say) is the rename.
/// Paired by name, the wrapper would be compared with a body it does not
/// have, and the renamed one would show as added. A namesake that does not
/// name the renamed entity may as well be the old one edited: small bodies
/// such as `return null;` or `{}` look alike by chance.
fn pair_renamed_beside_namesake<'s, 'a>(
    old_side: &'s [Candidate<'a>],
    new_side: &'s [Candidate<'a>],
    depth: usize,
    pairs: &mut Vec<Pair>,
    old_of_new: &mut [Option<usize>],
) {
    type Name<'k> = (&'k Chain<'k>, &'k str);
    let by_name = |side: &'s [Candidate<'a>]| {
        let mut names: FastMap<Name<'s>, Vec<usize>> = FastMap::default();
        for (index, candidate) in side.iter().enumerate() {
            if !candidate.taken.get() && candidate.chain.len() == depth {
                names
                    .entry((&candidate.chain, candidate.own_id))
                    .or_default()
                    .push(index);
            }
        }
        names
    };
    let (old_names, new_names) = (by_name(old_side), by_name(new_side));
    let old_scope: FastSet<Name> = old_side
        .iter()
        .map(|candidate| (&candidate.chain, candidate.own_id))
        .collect();
    let mut in_order: Vec<_> = old_names.iter().collect();
    in_order.sort_by_key(|(_, indices)| indices.first().copied());
    for (name, old_indices) in in_order {
        let (&[old_index], Some(&[new_namesake])) = (
            old_indices.as_slice(),
            new_names.get(name).map(Vec::as_slice),
        ) else {
            continue;
        };
        let (Some(old_candidate), Some(namesake)) =
            (old_side.get(old_index), new_side.get(new_namesake))
        else {
            continue;
        };
        if !same_owner(old_candidate, namesake, old_of_new)
            || same_structure(old_candidate, namesake)
        {
            continue;
        }
        let names_it = |candidate: &Candidate| {
            let mut name = words(&candidate.entity.name).peekable();
            name.peek().is_some() && name.all(|word| namesake.words.contains(word))
        };
        let renamed: Vec<(usize, &Candidate)> = new_names
            .iter()
            .filter(|(new_name, _)| !old_scope.contains(*new_name) && new_name.0 == name.0)
            .flat_map(|(_, indices)| indices)
            .filter_map(|&index| Some((index, new_side.get(index)?)))
            .filter(|(_, candidate)| {
                !candidate.taken.get()
                    && same_kind(old_candidate.entity, candidate.entity)
                    && names_it(candidate)
                    && same_owner(old_candidate, candidate, old_of_new)
                    && same_structure(old_candidate, candidate)
            })
            .collect();
        let [(new_index, new_candidate)] = renamed[..] else {
            continue;
        };
        old_candidate.taken.set(true);
        new_candidate.taken.set(true);
        if let Some(slot) = old_of_new.get_mut(new_index) {
            *slot = Some(old_index);
        }
        pairs.push(Pair {
            old: old_index,
            new: new_index,
            renamed: true,
            moved: false,
            reparented: false,
            rewrapped: None,
        });
    }
}

/// Whether `new` is a member of the entity paired with `old`'s owner.
fn same_owner(old: &Candidate, new: &Candidate, old_of_new: &[Option<usize>]) -> bool {
    match (old.owner, new.owner) {
        (None, None) => old.chain == new.chain,
        (Some(old_owner), Some(new_owner)) => old_of_new.get(new_owner) == Some(&Some(old_owner)),
        _ => false,
    }
}

/// A same-name group of more than one entity on a side.
struct Twins {
    new_group: Vec<usize>,
    /// The old ones it leaves unpaired.
    left: Vec<usize>,
}

/// A member of a deleted container paired with a member of an added one
/// belongs to its container instead: the deleted container's lines include the
/// member's, so moving it would claim lines that the deletion also removes.
/// Repeats because dropping a pair can leave its own members' containers
/// unpaired.
fn unpair_members_of_unpaired_containers(old: &[Entity], new: &[Entity], pairs: &mut Vec<Pair>) {
    loop {
        let paired_old: FastSet<usize> = pairs.iter().map(|pair| pair.old).collect();
        let paired_new: FastSet<usize> = pairs.iter().map(|pair| pair.new).collect();
        let parent_unpaired = |entities: &[Entity], index: usize, paired: &FastSet<usize>| {
            entities
                .get(index)
                .and_then(|entity| entity.parent)
                .is_some_and(|parent| !paired.contains(&parent))
        };
        let count = pairs.len();
        pairs.retain(|pair| {
            !(parent_unpaired(old, pair.old, &paired_old)
                && parent_unpaired(new, pair.new, &paired_new))
        });
        if pairs.len() == count {
            return;
        }
    }
}

/// What speaks for pairing two same-named entities.
#[derive(Default)]
struct Weight {
    identical: bool,
    /// Their lines read the same: unlike their structure, this does not
    /// ignore a separator beside them.
    same_lines: bool,
    /// A line diff keeps one's first line as the other's.
    aligned: bool,
}

/// Pairs `old` with `new` where `may_pair`, without crossing: the most
/// identical pairs, then the most with the same lines, then the most pairs,
/// then the most that a line diff aligns, the earliest on a tie. The line diff
/// comes last because it changes with unrelated lines, such as one staged
/// elsewhere.
fn pair_in_order(
    old: &[usize],
    new: &[usize],
    may_pair: impl Fn(usize, usize) -> bool,
    weigh: impl Fn(usize, usize) -> Weight,
) -> Vec<(usize, usize)> {
    if let (&[old], &[new]) = (old, new) {
        return may_pair(old, new)
            .then_some((old, new))
            .into_iter()
            .collect();
    }
    type Score = (usize, usize, usize, usize);
    let columns = new.len() + 1;
    // Best score of `old[row..]` with `new[column..]`.
    let mut best: Vec<Score> = vec![Score::default(); (old.len() + 1) * columns];
    let score = |best: &[Score], row: usize, column: usize| {
        best.get(row * columns + column)
            .copied()
            .unwrap_or_default()
    };
    let matched = |best: &[Score], row: usize, column: usize| {
        let (&old_index, &new_index) = old.get(row).zip(new.get(column))?;
        if !may_pair(old_index, new_index) {
            return None;
        }
        let (identical, same_lines, count, aligned) = score(best, row + 1, column + 1);
        let weight = weigh(old_index, new_index);
        Some((
            identical + usize::from(weight.identical),
            same_lines + usize::from(weight.same_lines),
            count + 1,
            aligned + usize::from(weight.aligned),
        ))
    };
    for row in (0..old.len()).rev() {
        for column in (0..new.len()).rev() {
            let value = matched(&best, row, column)
                .unwrap_or_default()
                .max(score(&best, row + 1, column))
                .max(score(&best, row, column + 1));
            if let Some(slot) = best.get_mut(row * columns + column) {
                *slot = value;
            }
        }
    }
    let mut pairs = Vec::new();
    let (mut row, mut column) = (0, 0);
    while let (Some(&old_index), Some(&new_index)) = (old.get(row), new.get(column)) {
        let here = score(&best, row, column);
        if matched(&best, row, column) == Some(here) {
            pairs.push((old_index, new_index));
            (row, column) = (row + 1, column + 1);
        } else if score(&best, row, column + 1) == here {
            column += 1;
        } else {
            row += 1;
        }
    }
    pairs
}

/// The lines (1-based, old and new) that a line diff, as git's, keeps, in
/// order.
pub fn kept_lines(old_source: &str, new_source: &str) -> Vec<(usize, usize)> {
    let old_lines: Vec<&str> = old_source.lines().collect();
    let new_lines: Vec<&str> = new_source.lines().collect();
    kept_indices(&old_lines, &new_lines)
        .map(|(old_line, new_line)| (old_line + 1, new_line + 1))
        .collect()
}

/// The indices (old and new) of what a diff as git's keeps, in order.
pub fn kept_indices<T: Hash + Eq + Ord>(
    old: &[T],
    new: &[T],
) -> impl Iterator<Item = (usize, usize)> + use<T> {
    capture_diff_slices(Algorithm::Myers, old, new)
        .into_iter()
        .filter(|operation| operation.tag() == DiffTag::Equal)
        .flat_map(|operation| {
            let (_, old_range, new_range) = operation.as_tag_tuple();
            old_range.zip(new_range)
        })
}

/// Moved = reparented, or out of order among siblings. Order is judged with a
/// longest common subsequence over all matched siblings (changed ones
/// included), so only the minimum set is flagged; of several that small, the one
/// with the fewest pairs that `stayed`. With `has_errors` (a side has syntax
/// errors) a parent change is not a move: error recovery can lift members out of
/// their class.
pub fn mark_moves(
    old: &Parsed,
    new: &Parsed,
    pairs: &mut [Pair],
    has_errors: bool,
    stayed: impl Fn(&Pair) -> bool,
) {
    let info = new.language.info();
    let has_errors = has_errors && !info.is_data;
    // An entity on one side only is no parent then, but a wrapper around what
    // it holds.
    let wraps = info.wraps_entities;
    let (old, new) = (&old.entities, &new.entities);
    let mut old_of_new: Vec<Option<usize>> = vec![None; new.len()];
    for pair in pairs.iter() {
        if let Some(slot) = old_of_new.get_mut(pair.new) {
            *slot = Some(pair.old);
        }
    }
    let paired_old: FastSet<usize> = pairs.iter().map(|pair| pair.old).collect();
    let parent_of = |entities: &[Entity], index: usize, is_paired: &dyn Fn(usize) -> bool| {
        let parent = |index: usize| entities.get(index).and_then(|entity| entity.parent);
        std::iter::successors(parent(index), |&ancestor| parent(ancestor))
            .find(|&ancestor| !wraps || is_paired(ancestor))
    };
    let mut receivers_to: FastMap<&str, FastSet<&str>> = FastMap::default();
    let mut receivers_from: FastMap<&str, FastSet<&str>> = FastMap::default();
    for pair in pairs.iter() {
        if let (Some(old_receiver), Some(new_receiver)) = (
            old.get(pair.old)
                .and_then(|entity| entity.receiver.as_deref()),
            new.get(pair.new)
                .and_then(|entity| entity.receiver.as_deref()),
        ) {
            receivers_to
                .entry(old_receiver)
                .or_default()
                .insert(new_receiver);
            receivers_from
                .entry(new_receiver)
                .or_default()
                .insert(old_receiver);
        }
    }
    let renamed_together = |old_receiver: &str, new_receiver: &str| {
        receivers_to
            .get(old_receiver)
            .is_some_and(|targets| targets.len() == 1)
            && receivers_from
                .get(new_receiver)
                .is_some_and(|sources| sources.len() == 1)
    };
    let mut siblings: FastMap<Option<usize>, Vec<&mut Pair>> = FastMap::default();
    for pair in pairs.iter_mut() {
        let old_parent = parent_of(old, pair.old, &|index| paired_old.contains(&index));
        let new_parent = parent_of(new, pair.new, &|index| {
            old_of_new.get(index).is_some_and(Option::is_some)
        });
        let parent_old = new_parent.and_then(|parent| old_of_new.get(parent).copied().flatten());
        let same_parent = match (old_parent, parent_old) {
            (None, None) => new_parent.is_none(),
            (Some(old_parent), Some(parent_old)) => parent_old == old_parent,
            _ => false,
        };
        let same_receiver = match (old.get(pair.old), new.get(pair.new)) {
            (Some(old_entity), Some(new_entity)) => receiver_kept(
                old,
                new,
                &old_of_new,
                old_entity,
                new_entity,
                renamed_together,
            ),
            _ => false,
        };
        if same_parent && same_receiver {
            let has_wrapper = |entities: &[Entity], index: usize, parent: Option<usize>| {
                entities
                    .get(index)
                    .is_some_and(|entity| entity.parent != parent)
            };
            if has_wrapper(old, pair.old, old_parent) || has_wrapper(new, pair.new, new_parent) {
                pair.rewrapped = Some((pair.old, pair.new));
            }
            siblings.entry(new_parent).or_default().push(pair);
        } else {
            pair.moved = !has_errors;
            pair.reparented = pair.moved;
        }
    }

    for mut group in siblings.into_values() {
        group.sort_by_key(|pair| pair.old);
        let new_order: Vec<usize> = group.iter().map(|pair| pair.new).collect();
        let worth: Vec<(usize, usize)> = group
            .iter()
            .map(|pair| {
                let moved_lines = match (old.get(pair.old), new.get(pair.new)) {
                    (Some(old_entity), Some(new_entity)) => old_entity
                        .span
                        .start_line
                        .abs_diff(new_entity.span.start_line),
                    _ => 0,
                };
                (usize::from(stayed(pair)), moved_lines)
            })
            .collect();
        let stays = kept_in_order(&new_order, &worth);
        for (position, pair) in group.into_iter().enumerate() {
            pair.moved = !stays.contains(&position);
        }
    }

    let rewrapped: FastMap<usize, (usize, usize)> = pairs
        .iter()
        .filter_map(|pair| Some((pair.new, pair.rewrapped?)))
        .collect();
    if rewrapped.is_empty() {
        return;
    }
    for pair in pairs {
        pair.rewrapped = std::iter::successors(Some(pair.new), |&index| new.get(index)?.parent)
            .find_map(|index| rewrapped.get(&index).copied());
    }
}

/// Positions (in old order) of the pairs that keep their order: the longest
/// increasing run of `new_order` and, of runs that long, the one with the most
/// pairs that stayed, then the one whose pairs moved the fewest lines, so a
/// sibling that kept its place while another moved around it is not the one
/// flagged. `worth` is of each pair 1 if it stayed, and the lines it moved.
fn kept_in_order(new_order: &[usize], worth: &[(usize, usize)]) -> FastSet<usize> {
    type Best = Option<((usize, usize, Reverse<usize>), usize)>;
    let mut ranks = new_order.to_vec();
    ranks.sort_unstable();
    // Fenwick tree over new-order ranks: the best run ending at a rank.
    let mut tree: Vec<Best> = vec![None; ranks.len() + 1];
    let mut previous: Vec<Option<usize>> = vec![None; new_order.len()];
    let mut last: Best = None;
    for (position, (new_index, (stayed, moved_lines))) in new_order.iter().zip(worth).enumerate() {
        let rank = ranks.partition_point(|value| value < new_index);
        let mut before: Best = None;
        let mut index = rank;
        while index > 0 {
            before = before.max(tree.get(index).copied().flatten());
            index &= index - 1;
        }
        let (count, total_stayed, Reverse(total_lines)) =
            before.map_or((0, 0, Reverse(0)), |(score, _)| score);
        let score = (
            count + 1,
            total_stayed + stayed,
            Reverse(total_lines + moved_lines),
        );
        let entry = Some((score, position));
        if let Some(slot) = previous.get_mut(position) {
            *slot = before.map(|(_, before_position)| before_position);
        }
        last = last.max(entry);
        let mut index = rank + 1;
        while let Some(slot) = tree.get_mut(index) {
            *slot = (*slot).max(entry);
            index += index.isolate_lowest_one();
        }
    }
    std::iter::successors(last.map(|(_, position)| position), |position| {
        previous.get(*position).copied().flatten()
    })
    .collect()
}

/// Whether a method still belongs to the same type: its receiver name is
/// unchanged, or its type was renamed (the two type entities are paired).
/// When the type is not in this file (a Go type declared elsewhere, a Lua
/// table), a receiver renamed for every paired method alike is a type rename.
fn receiver_kept(
    old: &[Entity],
    new: &[Entity],
    old_of_new: &[Option<usize>],
    old_entity: &Entity,
    new_entity: &Entity,
    renamed_together: impl Fn(&str, &str) -> bool,
) -> bool {
    let (Some(old_name), Some(new_name)) = (&old_entity.receiver, &new_entity.receiver) else {
        return old_entity.receiver == new_entity.receiver;
    };
    let type_named = |entities: &[Entity], name: &String| {
        entities.iter().position(|entity| {
            entity.kind == "type" && entity.parent.is_none() && entity.name == *name
        })
    };
    if old_name == new_name {
        return true;
    }
    match type_named(old, old_name) {
        Some(old_type) => type_named(new, new_name)
            .is_some_and(|new_type| old_of_new.get(new_type).copied().flatten() == Some(old_type)),
        None => renamed_together(old_name, new_name),
    }
}

/// Pairs the entities of a file in the way its language needs. `has_errors`:
/// see `mark_moves`.
pub fn pair_file(old: &Parsed, new: &Parsed, has_errors: bool) -> Vec<Pair> {
    let mut pairs = if new.language.info().is_data {
        pair_nested_entities(old, new)
    } else {
        pair_entities(old, new)
    };
    pairs.sort_by_key(|pair| pair.new);
    mark_moves(old, new, &mut pairs, has_errors, |_| false);
    pairs
}

/// Pairs the entities of a nested data file (JSON, YAML, Markdown): top-down,
/// so that what a key or item holds is compared only with what its counterpart
/// holds. Siblings pair by name, then by identical value (a rename), then by
/// word overlap; array and sequence items (`item`) pair by content, never by
/// index, then leftovers by position.
fn pair_nested_entities(old: &Parsed, new: &Parsed) -> Vec<Pair> {
    let old_side = candidates(old);
    let new_side = candidates(new);
    let by_parent = |side: &[Candidate]| {
        let mut groups: FastMap<Option<usize>, Vec<usize>> = FastMap::default();
        for (index, candidate) in side.iter().enumerate() {
            groups
                .entry(candidate.entity.parent)
                .or_default()
                .push(index);
        }
        groups
    };
    let (old_groups, new_groups) = (by_parent(&old_side), by_parent(&new_side));
    let siblings = |groups: &FastMap<Option<usize>, Vec<usize>>, parent: Option<usize>| {
        groups.get(&parent).cloned().unwrap_or_default()
    };
    let mut pairs = Vec::new();
    let mut work = vec![(None, None)];
    while let Some((old_parent, new_parent)) = work.pop() {
        let found = pair_siblings(
            &old_side,
            &siblings(&old_groups, old_parent),
            &new_side,
            &siblings(&new_groups, new_parent),
        );
        work.extend(found.iter().map(|pair| (Some(pair.old), Some(pair.new))));
        pairs.extend(found);
    }
    pairs
}

fn pair_siblings(
    old_side: &[Candidate],
    old_ids: &[usize],
    new_side: &[Candidate],
    new_ids: &[usize],
) -> Vec<Pair> {
    let mut pairs = Vec::new();
    let mut take = |old_index: usize, new_index: usize| {
        let (Some(old_candidate), Some(new_candidate)) =
            (old_side.get(old_index), new_side.get(new_index))
        else {
            return;
        };
        old_candidate.taken.set(true);
        new_candidate.taken.set(true);
        pairs.push(Pair {
            old: old_index,
            new: new_index,
            renamed: old_candidate.entity.kind != "item"
                && old_candidate.entity.name != new_candidate.entity.name,
            moved: false,
            reparented: false,
            rewrapped: None,
        });
    };
    let is_free = |side: &[Candidate], index: usize| {
        crate::work::did(crate::work::Work::PairCandidate);
        side.get(index)
            .is_some_and(|candidate| !candidate.taken.get())
    };
    let free = |side: &[Candidate], ids: &[usize]| -> Vec<usize> {
        ids.iter()
            .copied()
            .filter(|&index| is_free(side, index))
            .collect()
    };
    // By name. Namesakes (repeated keys, kind blocks, headings) pair the most
    // alike first: each new one taking the first free namesake would pair
    // one inserted among them with the next one's partner. Ties keep
    // document order.
    let mut namesakes: Vec<(Vec<usize>, Vec<usize>)> = Vec::new();
    let mut group_of: FastMap<&str, usize> = FastMap::default();
    for new_index in free(new_side, new_ids) {
        let Some(candidate) = new_side
            .get(new_index)
            .filter(|candidate| candidate.entity.kind != "item")
        else {
            continue;
        };
        let name = candidate.entity.name.as_str();
        let group = *group_of.entry(name).or_insert_with(|| {
            namesakes.push((Vec::new(), Vec::new()));
            namesakes.len() - 1
        });
        if let Some((_, news)) = namesakes.get_mut(group) {
            news.push(new_index);
        }
    }
    for old_index in free(old_side, old_ids) {
        let Some(candidate) = old_side.get(old_index) else {
            continue;
        };
        if let Some((olds, _)) = group_of
            .get(candidate.entity.name.as_str())
            .and_then(|&group| namesakes.get_mut(group))
        {
            olds.push(old_index);
        }
    }
    for (olds, news) in &namesakes {
        let ranked = olds.len() > 1 || news.len() > 1;
        let mut found = Vec::new();
        for &new_index in news {
            for &old_index in olds {
                let (Some(old), Some(new)) = (old_side.get(old_index), new_side.get(new_index))
                else {
                    continue;
                };
                if same_kind(old.entity, new.entity) && old.entity.kind != "item" {
                    let likeness = if ranked {
                        (same_structure(old, new), word_overlap(old, new))
                    } else {
                        (false, 0.0)
                    };
                    found.push((old_index, new_index, likeness));
                }
            }
        }
        found.sort_by(|(.., left), (.., right)| {
            right.0.cmp(&left.0).then(right.1.total_cmp(&left.1))
        });
        for (old_index, new_index, _) in found {
            if is_free(old_side, old_index) && is_free(new_side, new_index) {
                take(old_index, new_index);
            }
        }
    }
    type Matches = fn(&Candidate, &Candidate) -> bool;
    // Each with whether to take the most alike match rather than the first.
    let passes: [(Matches, bool); 3] = [
        (
            |old, new| same_kind(old.entity, new.entity) && same_structure(old, new),
            false,
        ),
        (
            |old, new| {
                same_kind(old.entity, new.entity) && word_overlap(old, new) >= SIMILARITY_THRESHOLD
            },
            true,
        ),
        (
            |old, new| same_kind(old.entity, new.entity) && old.entity.kind == "item",
            false,
        ),
    ];
    for (matches, most_alike) in passes {
        // Siblings mostly pair in order, so the taken ones gather at the
        // front: skip past them once, not for every new sibling.
        let mut first_free = 0;
        for new_index in free(new_side, new_ids) {
            let Some(new_candidate) = new_side.get(new_index) else {
                continue;
            };
            while old_ids
                .get(first_free)
                .is_some_and(|&old_index| !is_free(old_side, old_index))
            {
                first_free += 1;
            }
            let found = old_ids
                .get(first_free..)
                .unwrap_or_default()
                .iter()
                .copied()
                .filter(|&old_index| is_free(old_side, old_index))
                .filter_map(|old_index| Some((old_index, old_side.get(old_index)?)))
                .filter(|(_, old_candidate)| matches(old_candidate, new_candidate));
            let best = if most_alike {
                found
                    .map(|(index, old_candidate)| {
                        (index, word_overlap(old_candidate, new_candidate))
                    })
                    .reduce(|best, next| if next.1 > best.1 { next } else { best })
                    .map(|(index, _)| index)
            } else {
                found.map(|(index, _)| index).next()
            };
            if let Some(old_index) = best {
                take(old_index, new_index);
            }
        }
    }
    pairs
}
