//! What staging an entity without its other changes could break.

use crate::model::{Side, StageDirection, StagingWarning, WarningKind};
use crate::staging::StagePlan;
use crate::staging::compose::Unit;
use crate::staging::side_tree::{Names, SideTree};
use crate::{FastMap, FastSet};

/// Where an identifier of a unit may be found, for a dependency check.
struct Use<'a, 'p> {
    container: usize,
    unit: usize,
    names: &'a Names<'p>,
}

struct Dependency<'p> {
    name: &'p str,
    /// The unit of `Use::container` taken to declare `name`.
    declaring: usize,
    container: usize,
    user: usize,
}

/// The identifiers of every container's units, and of its whole spans.
pub(crate) struct ContainerNames<'p> {
    old_whole: Names<'p>,
    new_whole: Names<'p>,
    old_units: Vec<Names<'p>>,
    new_units: Vec<Names<'p>>,
}

fn uses<'a, 'p>(units: &'a [Names<'p>], container: usize) -> Vec<Use<'a, 'p>> {
    units
        .iter()
        .enumerate()
        .map(|(unit, names)| Use {
            container,
            unit,
            names,
        })
        .collect()
}

/// The names that `declarers` (units of `container`) hold and `elsewhere`
/// lacks, each with the unit where it first occurs, which is taken to declare
/// it, and every other unit of `users` that holds it.
fn dependencies<'p>(
    container: usize,
    declarers: &[Names<'p>],
    elsewhere: &Names,
    users: &[Use],
) -> Vec<Dependency<'p>> {
    let mut names: Vec<&str> = declarers.iter().flat_map(FastMap::keys).copied().collect();
    names.sort_unstable();
    names.dedup();
    let mut found = Vec::new();
    for name in names {
        if elsewhere.contains_key(name) {
            continue;
        }
        let Some((_, declaring)) = declarers
            .iter()
            .enumerate()
            .filter_map(|(index, names)| Some((*names.get(name)?, index)))
            .min()
        else {
            continue;
        };
        for user in users {
            if user.names.contains_key(name)
                && (user.container, user.unit) != (container, declaring)
            {
                found.push(Dependency {
                    name,
                    declaring,
                    container: user.container,
                    user: user.unit,
                });
            }
        }
    }
    found
}

impl StagePlan {
    /// The identifiers of every container, computed once for `warnings`.
    pub(crate) fn names(&self) -> Vec<ContainerNames<'_>> {
        fn unit_names<'s>(tree: &'s SideTree, units: &[Unit], side: Side) -> Vec<Names<'s>> {
            units
                .iter()
                .map(|unit| tree.identifiers(side.pick(&unit.old, &unit.new)))
                .collect()
        }
        self.containers
            .iter()
            .map(|container| ContainerNames {
                old_whole: self
                    .old
                    .identifiers(std::slice::from_ref(&container.old.span)),
                new_whole: self
                    .new
                    .identifiers(std::slice::from_ref(&container.new.span)),
                old_units: unit_names(&self.old, &container.units, Side::Old),
                new_units: unit_names(&self.new, &container.units, Side::New),
            })
            .collect()
    }

    /// The hazards of staging `entity`: units that depend on each other, and
    /// units that leave a syntax error.
    pub(crate) fn warnings(&self, entity: &str, names: &[ContainerNames]) -> Vec<StagingWarning> {
        let mut warnings = self.dependency_warnings(entity, names);
        let Some(container) = self
            .container_of
            .get(entity)
            .and_then(|&index| self.containers.get(index))
        else {
            return warnings;
        };
        for (position, unit) in container.units.iter().enumerate() {
            if self.leaves_error(
                &self.with_required(FastSet::from_iter([unit.edit]), StageDirection::Stage),
            ) {
                warnings.push(StagingWarning::syntax_error(Some(position + 1)));
            }
        }
        if let Ok(edits) = self.selection(entity, &[])
            && self.leaves_error(&self.with_required(edits, StageDirection::Stage))
        {
            warnings.push(StagingWarning::syntax_error(None));
        }
        warnings
    }

    /// Dependencies are judged by identifier tokens alone (no scopes, no
    /// types).
    fn dependency_warnings(&self, entity: &str, names: &[ContainerNames]) -> Vec<StagingWarning> {
        let Some(&index) = self.container_of.get(entity) else {
            return Vec::new();
        };
        let Some(own) = names.get(index) else {
            return Vec::new();
        };
        let new_uses = uses(&own.new_units, index);
        let old_uses = uses(&own.old_units, index);
        let mut warnings: Vec<StagingWarning> =
            dependencies(index, &own.new_units, &own.old_whole, &new_uses)
                .iter()
                .map(|found| {
                    StagingWarning::uses_introduced(
                        found.user + 1,
                        found.declaring + 1,
                        found.name,
                        None,
                    )
                })
                .collect();
        warnings.extend(
            dependencies(index, &own.old_units, &own.new_whole, &old_uses)
                .iter()
                .map(|found| {
                    StagingWarning::removes_still_used(
                        found.declaring + 1,
                        found.user + 1,
                        found.name,
                        None,
                    )
                }),
        );
        if let (Some(module), Some(module_names)) = (self.containers.first(), names.first()) {
            if index == 0 {
                // A module unit removing a name that a unit of another entity
                // still uses.
                let users: Vec<Use> = names
                    .iter()
                    .enumerate()
                    .skip(1)
                    .flat_map(|(other, other_names)| uses(&other_names.old_units, other))
                    .collect();
                warnings.extend(
                    dependencies(0, &module_names.old_units, &module_names.new_whole, &users)
                        .iter()
                        .map(|found| {
                            StagingWarning::removes_still_used(
                                found.declaring + 1,
                                found.user + 1,
                                found.name,
                                self.containers
                                    .get(found.container)
                                    .map(|other| other.owner.as_str()),
                            )
                        }),
                );
            } else {
                // A unit using a name that a module unit introduces.
                warnings.extend(
                    dependencies(
                        0,
                        &module_names.new_units,
                        &module_names.old_whole,
                        &new_uses,
                    )
                    .iter()
                    .map(|found| {
                        StagingWarning::uses_introduced(
                            found.user + 1,
                            found.declaring + 1,
                            found.name,
                            Some((&module.owner, self.old.language.module_name())),
                        )
                    }),
                );
            }
        }
        warnings
    }

    /// The dependency warnings that staging (or unstaging) `units` of `entity` runs into. A dependency across entities counts
    /// only when staging: whether the other entity's unit is staged is not
    /// known here.
    pub(crate) fn applicable_warnings(
        &self,
        entity: &str,
        units: &[usize],
        direction: StageDirection,
    ) -> Vec<StagingWarning> {
        let count = self
            .container_of
            .get(entity)
            .and_then(|&index| self.containers.get(index))
            .map_or(0, |container| container.units.len());
        let selected = |unit: Option<usize>| {
            unit.is_some_and(|unit| units.contains(&unit) || (units.is_empty() && unit <= count))
        };
        self.dependency_warnings(entity, &self.names())
            .into_iter()
            .filter(|warning| {
                let across = warning.related_entity.is_some();
                match (warning.kind, direction) {
                    (WarningKind::UsesIntroduced, StageDirection::Stage) => {
                        selected(warning.unit) && (across || !selected(warning.related_unit))
                    }
                    (WarningKind::UsesIntroduced, StageDirection::Unstage) => {
                        !across && !selected(warning.unit) && selected(warning.related_unit)
                    }
                    (WarningKind::RemovesStillUsed, StageDirection::Stage) => {
                        selected(warning.unit) && (across || !selected(warning.related_unit))
                    }
                    (WarningKind::RemovesStillUsed, StageDirection::Unstage) => {
                        !across && !selected(warning.unit) && selected(warning.related_unit)
                    }
                    _ => false,
                }
            })
            .collect()
    }
}
