use std::borrow::Cow;
use std::cell::{Cell, OnceCell};
use std::cmp::Reverse;

use similar::{Algorithm, DiffTag, capture_diff_slices};

use crate::extract::{Entity, scope};
use crate::languages::Language;
use crate::parsed::Parsed;
use crate::{FastMap, FastSet};

pub(crate) const SIMILARITY_THRESHOLD: f64 = 0.5;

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

pub(crate) fn words(text: &str) -> impl Iterator<Item = &str> {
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
pub(crate) fn rename_deleted_twins(old: &mut [Entity], new: &[Entity], pairs: &[Pair]) {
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
///
/// With `has_errors` (a side has syntax errors) a parent change is not a move:
/// error recovery can lift members out of their class.
fn pair_entities(old: &Parsed, new: &Parsed, has_errors: bool) -> Vec<Pair> {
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
    pairs.sort_by_key(|pair| pair.new);
    mark_moves(
        &old.entities,
        &new.entities,
        &mut pairs,
        has_errors,
        new.language.info().wraps_entities,
    );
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
/// added above an unchanged one is the addition; a group with a twin of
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

    /// Pairs one group of same-named entities in order (outright when it has
    /// a twin of `in_order`), and records it as twins when a side has more
    /// than one.
    fn pair_group(
        &self,
        old_group: Vec<usize>,
        new_group: Vec<usize>,
        pairs: &mut Vec<Pair>,
        old_of_new: &mut [Option<usize>],
        twins: &mut Vec<Twins>,
    ) {
        let found = if old_group.iter().any(|twin| self.in_order.contains(twin)) {
            old_group
                .iter()
                .copied()
                .zip(new_group.iter().copied())
                .collect()
        } else {
            pair_in_order(&old_group, &new_group, |old_index, new_index| {
                self.weigh(old_index, new_index)
            })
        };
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

/// Pairs `old` with `new` without crossing: the most identical pairs, then
/// the most with the same lines, then the most pairs, then the most that a
/// line diff aligns, the earliest on a tie. The line diff comes last because
/// it changes with unrelated lines, such as one staged elsewhere.
fn pair_in_order(
    old: &[usize],
    new: &[usize],
    weigh: impl Fn(usize, usize) -> Weight,
) -> Vec<(usize, usize)> {
    if let ([old], [new]) = (old, new) {
        return vec![(*old, *new)];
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
        let (identical, same_lines, count, aligned) = score(best, row + 1, column + 1);
        let weight = old
            .get(row)
            .zip(new.get(column))
            .map_or(Weight::default(), |(&old, &new)| weigh(old, new));
        (
            identical + usize::from(weight.identical),
            same_lines + usize::from(weight.same_lines),
            count + 1,
            aligned + usize::from(weight.aligned),
        )
    };
    for row in (0..old.len()).rev() {
        for column in (0..new.len()).rev() {
            let value = matched(&best, row, column)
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
        if matched(&best, row, column) == here {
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
pub(crate) fn kept_lines(old_source: &str, new_source: &str) -> Vec<(usize, usize)> {
    let old_lines: Vec<&str> = old_source.lines().collect();
    let new_lines: Vec<&str> = new_source.lines().collect();
    capture_diff_slices(Algorithm::Myers, &old_lines, &new_lines)
        .into_iter()
        .filter(|operation| operation.tag() == DiffTag::Equal)
        .flat_map(|operation| {
            let (_, old_range, new_range) = operation.as_tag_tuple();
            old_range.zip(new_range)
        })
        .map(|(old_line, new_line)| (old_line + 1, new_line + 1))
        .collect()
}

/// Moved = reparented, or out of order among siblings. Order is judged with a
/// longest common subsequence over all matched siblings (changed ones
/// included), so only the minimum set is flagged. `wraps`: an entity on one
/// side only is no parent, but a wrapper around what it holds.
fn mark_moves(old: &[Entity], new: &[Entity], pairs: &mut [Pair], has_errors: bool, wraps: bool) {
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
        let moved_lines: Vec<usize> = group
            .iter()
            .map(|pair| match (old.get(pair.old), new.get(pair.new)) {
                (Some(old_entity), Some(new_entity)) => old_entity
                    .span
                    .start_line
                    .abs_diff(new_entity.span.start_line),
                _ => 0,
            })
            .collect();
        let stays = kept_in_order(&new_order, &moved_lines);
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
/// increasing run of `new_order` and, of runs that long, the one whose pairs
/// moved the fewest lines, so a sibling that kept its place while another
/// moved around it is not the one flagged.
fn kept_in_order(new_order: &[usize], moved_lines: &[usize]) -> FastSet<usize> {
    type Best = Option<((usize, Reverse<usize>), usize)>;
    let mut ranks = new_order.to_vec();
    ranks.sort_unstable();
    // Fenwick tree over new-order ranks: the best run ending at a rank.
    let mut tree: Vec<Best> = vec![None; ranks.len() + 1];
    let mut previous: Vec<Option<usize>> = vec![None; new_order.len()];
    let mut last: Best = None;
    for (position, (new_index, lines)) in new_order.iter().zip(moved_lines).enumerate() {
        let rank = ranks.partition_point(|value| value < new_index);
        let mut before: Best = None;
        let mut index = rank;
        while index > 0 {
            before = before.max(tree.get(index).copied().flatten());
            index &= index - 1;
        }
        let (count, Reverse(total_lines)) = before.map_or((0, Reverse(0)), |(score, _)| score);
        let entry = Some(((count + 1, Reverse(total_lines + lines)), position));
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
/// see `pair_entities`.
pub(crate) fn pair_file(old: &Parsed, new: &Parsed, has_errors: bool) -> Vec<Pair> {
    if new.language.info().is_data {
        pair_nested_entities(old, new)
    } else {
        pair_entities(old, new, has_errors)
    }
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
    pairs.sort_by_key(|pair| pair.new);
    let wraps = new.language.info().wraps_entities;
    mark_moves(&old.entities, &new.entities, &mut pairs, false, wraps);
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
        #[cfg(test)]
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

#[cfg(all(test, feature = "lang-typescript"))]
mod tests {
    use crate::languages::every_language;
    use crate::{ChangeKind, diff_contents};

    /// Namesakes edited in place keep their own partners: ranking them by
    /// likeness must not cross them into moves.
    #[cfg(feature = "lang-markdown")]
    #[test]
    fn edited_namesakes_pair_in_place() {
        let old = "# Guide\n\n## Example\n\nInstall the tool with cargo.\n\n## Usage\n\nRun it in a repository.\n\n## Example\n\nRun it on a diff of two commits.\n";
        let new = "# Guide\n\n## Example\n\nInstall the tool with cargo or brew.\n\n## Usage\n\nRun it in a repository.\n\n## Example\n\nRun it on a diff of two branches.\n";
        let file = |text: &str| Some(("README.md".to_owned(), text.as_bytes().to_vec()));
        let changed: Vec<(ChangeKind, bool, String)> =
            diff_contents(&every_language(), file(old), file(new))
                .entities
                .into_iter()
                .map(|entity| (entity.change, entity.moved, entity.id))
                .collect();
        assert_eq!(
            changed,
            [
                (
                    ChangeKind::Modified,
                    false,
                    "README.md::section::Guide::Example#1".to_owned()
                ),
                (
                    ChangeKind::Modified,
                    false,
                    "README.md::section::Guide::Example#2".to_owned()
                ),
            ]
        );
    }

    /// Array-table elements pair only within their own `[[header]]`: the
    /// removed `bin` must not pair with the added `test`.
    #[cfg(feature = "lang-toml")]
    #[test]
    fn array_table_elements_do_not_pair_across_headers() {
        let file = |text: &str| Some(("Cargo.toml".to_owned(), text.as_bytes().to_vec()));
        let changed: Vec<(ChangeKind, String)> = diff_contents(
            &every_language(),
            file("[[bin]]\nname = \"a\"\n\n[[test]]\nname = \"b\"\n"),
            file("[[test]]\nname = \"b\"\n\n[[test]]\nname = \"c\"\n"),
        )
        .entities
        .into_iter()
        .filter(|entity| entity.kind == "item")
        .map(|entity| (entity.change, entity.id))
        .collect();
        assert!(
            changed
                .iter()
                .all(|(change, _)| !matches!(change, ChangeKind::Modified | ChangeKind::Renamed)),
            "{changed:?}"
        );
    }

    fn changes(old: &str, new: &str) -> Vec<(ChangeKind, String)> {
        let file = |text: &str| Some(("a.ts".to_owned(), text.as_bytes().to_vec()));
        diff_contents(&every_language(), file(old), file(new))
            .entities
            .into_iter()
            .map(|entity| (entity.change, entity.id))
            .collect()
    }

    #[test]
    fn a_renamed_class_keeps_its_member_beside_a_new_namesake_function() {
        let changes = changes(
            "export class b {\n  load() {\n    const a = 0;\n  }\n}\n",
            "export function load() {\n}\nexport class total {\n  load() {\n    const a = 0;\n  }\n}\n",
        );
        assert_eq!(
            changes,
            [
                (ChangeKind::Added, "a.ts::function::load".to_owned()),
                (ChangeKind::Renamed, "a.ts::class::total".to_owned()),
            ]
        );
    }

    #[test]
    fn a_renamed_class_keeps_its_edited_member_beside_a_new_namesake_function() {
        let changes = changes(
            "export class b { load() { const a = 0; } }\n",
            "export function load() {}\nexport class total { load() { const a = 1; } }\n",
        );
        let expected = [
            (ChangeKind::Added, "a.ts::function::load"),
            (ChangeKind::Renamed, "a.ts::class::total"),
            (ChangeKind::Modified, "a.ts::class::total::load"),
        ]
        .map(|(change, id)| (change, id.to_owned()));
        assert_eq!(changes, expected);
    }

    #[test]
    fn a_renamed_class_keeps_its_member_beside_a_deleted_namesake_function() {
        let changes = changes(
            "export function load() { return 7; }\nexport class b { load() { const a = 0; } }\n",
            "export class total { load() { const a = 0; } }\n",
        );
        let expected = [
            (ChangeKind::Renamed, "a.ts::class::total"),
            (ChangeKind::Deleted, "a.ts::function::load"),
        ]
        .map(|(change, id)| (change, id.to_owned()));
        assert_eq!(changes, expected);
    }

    #[test]
    fn a_renamed_class_keeps_its_member_beside_a_deleted_class_with_the_same_one() {
        let changes = changes(
            "class Wishlist { owner: User; total() { return 1; } }\nclass Basket { coupon: Coupon; currency: string; total() { return 1; } }\n",
            "class Cart { coupon: Coupon; currency: string; total() { return 1; } }\n",
        );
        let expected = [
            (ChangeKind::Renamed, "a.ts::class::Cart"),
            (ChangeKind::Deleted, "a.ts::class::Wishlist"),
        ]
        .map(|(change, id)| (change, id.to_owned()));
        assert_eq!(changes, expected);
    }

    #[test]
    fn members_follow_containers_renamed_at_every_depth() {
        let changes = changes(
            "namespace one { class Basket { load() { const limit = 10; return fetch(limit); } } }\n",
            "function load() {}\nnamespace two { class Cart { load() { const limit = 20; return fetch(limit); } } }\n",
        );
        let expected = [
            (ChangeKind::Added, "a.ts::function::load"),
            (ChangeKind::Renamed, "a.ts::internal_module::two"),
            (ChangeKind::Renamed, "a.ts::internal_module::two::Cart"),
            (
                ChangeKind::Modified,
                "a.ts::internal_module::two::Cart::load",
            ),
        ]
        .map(|(change, id)| (change, id.to_owned()));
        assert_eq!(changes, expected);
    }

    #[test]
    fn a_class_moved_into_a_namespace_is_not_renamed_to_one_that_looks_alike() {
        let changes = changes(
            "class Basket { load() { const limit = 10; return fetch(limit); } }\n",
            "class Other { load() { const limit = 11; return fetch(limit); } }\nnamespace shop { class Basket { load() { const limit = 10; return fetch(limit); } } }\n",
        );
        assert!(
            changes.contains(&(
                ChangeKind::Moved,
                "a.ts::internal_module::shop::Basket".to_owned()
            )),
            "{changes:?}"
        );
    }

    /// A Go method lies outside its type, which is its owner all the same.
    #[cfg(feature = "lang-go")]
    #[test]
    fn methods_follow_their_renamed_receiver_type() {
        let file = |text: &str| Some(("a.go".to_owned(), text.as_bytes().to_vec()));
        let changes: Vec<(ChangeKind, bool, String)> = diff_contents(
            &every_language(),
            file(
                "package p\n\ntype Wishlist struct{ owner User }\n\nfunc (b *Wishlist) Total() int { return 1 }\n\ntype Basket struct{ coupon Coupon }\n\nfunc (b *Basket) Total() int { return 1 }\n",
            ),
            file(
                "package p\n\ntype Cart struct{ coupon Coupon }\n\nfunc (b *Cart) Total() int { return 1 }\n",
            ),
        )
        .entities
        .into_iter()
        .map(|entity| (entity.change, entity.moved, entity.id))
        .collect();
        let expected = [
            (ChangeKind::Deleted, "a.go::type::Wishlist"),
            (ChangeKind::Deleted, "a.go::type::Wishlist::Total"),
            (ChangeKind::Renamed, "a.go::type::Cart"),
            // Its receiver names the type.
            (ChangeKind::Modified, "a.go::type::Cart::Total"),
        ]
        .map(|(change, id)| (change, false, id.to_owned()));
        assert_eq!(changes, expected);
    }

    /// Whether a leftover twin counts as renamed must not depend on the
    /// order the same-name groups pair in, which follows the names' hashes.
    #[test]
    fn a_leftover_twin_pairs_the_same_whatever_the_names() {
        let expected = [
            (ChangeKind::Deleted, "a.ts::function::twin#1"),
            (ChangeKind::Modified, "a.ts::function::other"),
        ]
        .map(|(change, id)| (change, id.to_owned()));
        let named = |twin: &str, other: &str| {
            let old = format!(
                "export function {twin}() {{ return 1; }}\nexport function {twin}() {{ return 2; }}\nexport function {other}() {{ return 3; }}\n"
            );
            let new = format!(
                "export function {twin}() {{ return 2; }}\nexport function {other}() {{ return 1; }}\n"
            );
            // The ids compare equal whatever the names.
            changes(&old, &new)
                .into_iter()
                .map(|(change, id)| (change, id.replace(twin, "twin").replace(other, "other")))
                .collect::<Vec<_>>()
        };
        for (twin, other) in [("foo", "bar"), ("aa", "bb"), ("load", "save"), ("x", "y")] {
            assert_eq!(named(twin, other), expected, "{twin} {other}");
            assert_eq!(named(other, twin), expected, "{other} {twin}");
        }
    }

    #[test]
    fn a_twin_renamed_beside_entities_of_its_new_name_is_renamed() {
        let changes = changes(
            "export function foo() { return 1; }\nexport function foo() { return 2; }\nexport function bar() { return 3; }\n",
            "export function foo() { return 2; }\nexport function bar() { return 3; }\nexport function bar() { return 1; }\n",
        );
        assert_eq!(
            changes,
            [(ChangeKind::Renamed, "a.ts::function::bar#2".to_owned())]
        );
    }

    /// Its id is the surviving twin's, so a twin whose rename target pairs
    /// by name elsewhere is not the deleted one.
    #[test]
    fn a_twin_is_not_deleted_under_a_surviving_id() {
        let changes = changes(
            "class A { x() { return 1; } x() { return 2; } }\nclass B { z() { return 1; } }\n",
            "class A { x() { return 2; } }\nclass B {}\nclass C { z() { return 1; } }\n",
        );
        let deleted: Vec<_> = changes
            .iter()
            .filter(|(change, _)| *change == ChangeKind::Deleted)
            .map(|(_, id)| id.as_str())
            .collect();
        assert_eq!(deleted, ["a.ts::class::A::x#1"], "{changes:?}");
    }

    #[test]
    fn a_twin_moved_under_its_name_is_moved() {
        let changes = changes(
            "class A { x() { return 1; } x() { return 2; } }\nclass B {}\n",
            "class A { x() { return 2; } }\nclass B { x() { return 1; } }\n",
        );
        assert_eq!(
            changes,
            [(ChangeKind::Moved, "a.ts::class::B::x".to_owned())]
        );
    }

    /// The entity a twin could be renamed to can be taken by another one.
    #[test]
    fn a_twin_is_not_deleted_under_a_surviving_id_when_its_rename_is_taken() {
        let changes = changes(
            "function y() { return 1; }\nfunction x() { return 1; }\nfunction x() { return 2; }\n",
            "function t() { return 1; }\nfunction x() { return 2; }\n",
        );
        let deleted: Vec<_> = changes
            .iter()
            .filter(|(change, _)| *change == ChangeKind::Deleted)
            .map(|(_, id)| id.as_str())
            .collect();
        assert_eq!(deleted, ["a.ts::function::x#1"], "{changes:?}");
    }

    #[test]
    fn a_twin_left_by_its_group_pairs_in_order() {
        let changes = changes(
            "function a() { return 0; }\nfunction a() { return 3; }\n",
            "function a() { return 2; }\nfunction a() { return 0; }\n",
        );
        assert_eq!(
            changes,
            [
                (ChangeKind::Modified, "a.ts::function::a#1".to_owned()),
                (ChangeKind::Modified, "a.ts::function::a#2".to_owned()),
            ]
        );
    }

    fn deleted_ids_that_survive(old: &str, new: &str) -> Vec<String> {
        let new_ids: Vec<String> = every_language()
            .extract_entities("a.ts", new)
            .expect("the new side parses")
            .into_iter()
            .map(|entity| entity.id)
            .collect();
        changes(old, new)
            .into_iter()
            .filter(|(change, id)| *change == ChangeKind::Deleted && new_ids.contains(id))
            .map(|(_, id)| id)
            .collect()
    }

    #[test]
    fn a_deleted_twin_leaves_the_others_paired() {
        let changes = changes(
            "function a() { one(); }\nfunction a() { two(); }\nfunction a() { three(); }\n",
            "function a() { one(); }\nfunction a() { three(); }\n",
        );
        assert_eq!(
            changes,
            [(ChangeKind::Deleted, "a.ts::function::a#-2".to_owned())]
        );
    }

    /// A member keeps its twin parent's ordinal in its id.
    #[test]
    fn a_member_of_a_twin_is_not_deleted_under_a_surviving_id() {
        let clashes = deleted_ids_that_survive(
            "class K { d() { return 2; } }\nclass K { d() { return 1; } a() { return 2; } }\nfunction a() { return 2; }\nclass K { }\n",
            "class K { a() { return 0; } }\nclass K { d() { return 2; } }\nfunction b() { return 1; }\n",
        );
        assert_eq!(clashes, Vec::<String>::new());
    }

    /// The twin parent pairs across ordinals, though not out of order.
    #[test]
    fn a_member_of_a_twin_paired_across_ordinals_is_not_deleted_under_a_surviving_id() {
        let clashes = deleted_ids_that_survive(
            "class K { d() { return 2; } d() { return 1; } }\nclass L { a() { return 1; } a() { return 2; } }\nclass L { a() { return 0; } a() { return 0; } }\nfunction b() { return 1; }\n",
            "class L { }\nfunction a() { return 0; }\nclass L { a() { return 1; } a() { return 2; } }\nclass L { d() { return 1; } d() { return 2; } }\n",
        );
        assert_eq!(clashes, Vec::<String>::new());
    }

    /// Static and instance members count their ordinals apart.
    #[test]
    fn static_and_instance_twins_are_not_deleted_under_a_surviving_id() {
        let clashes = deleted_ids_that_survive(
            "class A { get foo() { return 1; } static foo() { return 0; } static foo() { return 1; } foo() { return 2; } }\nclass B { static foo() { return 1; } foo() { return 2; } foo() { return 3; } }\n",
            "class A { foo() { return 0; } static foo() { return 2; } static foo() { return 0; } static foo() { return 2; } }\nclass B { foo() { return 3; } }\n",
        );
        assert_eq!(clashes, Vec::<String>::new());
    }

    #[test]
    fn a_getter_is_not_deleted_under_a_surviving_methods_id() {
        let clashes = deleted_ids_that_survive(
            "class A { get foo() { return 1; } foo() { return 1; } }\n",
            "class A { foo() { return 1; } foo() { return 0; } }\n",
        );
        assert_eq!(clashes, Vec::<String>::new());
    }

    #[test]
    fn a_function_renamed_beside_a_wrapper_of_its_old_name_is_renamed() {
        let changes = changes(
            "export function edge() { return build(1); }\n",
            "export function synth() { return build(1); }\nexport function edge() { return cached ?? synth(); }\n",
        );
        let expected = [
            (ChangeKind::Renamed, "a.ts::function::synth"),
            (ChangeKind::Added, "a.ts::function::edge"),
        ]
        .map(|(change, id)| (change, id.to_owned()));
        assert_eq!(changes, expected);
    }

    #[test]
    fn a_renamed_name_with_punctuation_is_found_in_its_wrapper() {
        let changes = changes(
            "export const $edge = () => build(1);\n",
            "export const $synth = () => build(1);\nexport const $edge = () => cached ?? $synth();\n",
        );
        assert_eq!(
            changes.first().map(|(change, _)| *change),
            Some(ChangeKind::Renamed),
            "{changes:?}"
        );
    }

    #[test]
    fn a_class_renamed_beside_a_wrapper_keeps_its_members() {
        let changes = changes(
            "export class Edge { a() { return build(1); } }\n",
            "export class Synth { a() { return build(1); } }\nexport class Edge extends Synth { a() { return super.a(); } }\n",
        );
        let expected = [
            (ChangeKind::Renamed, "a.ts::class::Synth"),
            (ChangeKind::Added, "a.ts::class::Edge"),
        ]
        .map(|(change, id)| (change, id.to_owned()));
        assert_eq!(changes, expected);
    }

    #[test]
    fn a_new_entity_that_only_looks_like_an_edited_one_is_added() {
        // The new `getB` has the old `getA`'s body, but `getA` does not
        // call it: `getA` was edited.
        let changes = changes(
            "class C { getA() { return null; } }\n",
            "class C { getA() { return this.a; } getB() { return null; } }\n",
        );
        let expected = [
            (ChangeKind::Modified, "a.ts::class::C::getA"),
            (ChangeKind::Added, "a.ts::class::C::getB"),
        ]
        .map(|(change, id)| (change, id.to_owned()));
        assert_eq!(changes, expected);
    }

    #[test]
    fn a_rename_beside_a_wrapper_stays_in_its_twin_parent() {
        let changes = changes(
            "class A { f() { return 1; } }\nclass A { f() { return 2; } }\n",
            "class A { f() { return g(); } }\nclass A { g() { return 2; } }\n",
        );
        assert!(
            changes
                .iter()
                .all(|(change, _)| *change != ChangeKind::Moved),
            "{changes:?}"
        );
    }
}
