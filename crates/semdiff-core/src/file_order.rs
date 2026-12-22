//! The order that a diff shows its files in.

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::str::FromStr;

use anyhow::{Result, bail};
use serde::Deserialize;

use crate::analysis::is_test_path;
use crate::languages::LanguagePlugin;
use crate::model::{ChangeKind, Report};
use crate::repository::Repository;
use crate::source_tree::is_excluded;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileOrder {
    #[default]
    Path,
    /// `order_by_dependency`
    Dependency,
}

impl FromStr for FileOrder {
    type Err = anyhow::Error;

    fn from_str(name: &str) -> Result<Self> {
        match name {
            "path" => Ok(Self::Path),
            "dependency" => Ok(Self::Dependency),
            _ => bail!("unknown order {name}, expected path or dependency"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Group {
    Code,
    Tests,
    /// Prose, and what is generated or vendored.
    Rest,
}

/// Puts the code that the rest of the diff builds on first, then the tests,
/// then prose and generated files. `repository` is `Repository::of_diff` of
/// the diff that `report` is of.
pub fn order_by_dependency(repository: &Repository, report: &mut Report) -> Result<()> {
    if report.files.len() < 2 {
        return Ok(());
    }
    let test_dirs = repository.tree().test_dirs();
    let group_of = |path: &str| {
        if is_test_path(path, &test_dirs) {
            Group::Tests
        } else if is_excluded(path)
            || repository
                .languages()
                .lookup(path)
                .is_some_and(LanguagePlugin::is_prose)
        {
            Group::Rest
        } else {
            Group::Code
        }
    };
    let groups: HashMap<&str, Group> = report
        .files
        .iter()
        .map(|file| (file.path.as_str(), group_of(&file.path)))
        .collect();

    let mut users: HashMap<&str, BTreeSet<&str>> = HashMap::new();
    for file in &report.files {
        let changed = file
            .entities
            .iter()
            .filter(|entity| entity.change != ChangeKind::Deleted && !entity.formatting_only);
        let mut using = BTreeSet::new();
        for entity in changed {
            using.extend(
                repository
                    .files_using(&entity.id)?
                    .into_iter()
                    .filter_map(|path| Some(*groups.get_key_value(path)?.0)),
            );
        }
        users.insert(&file.path, using);
    }

    // A file reaches all that its users reach and those users too, so a
    // higher count comes before every file that builds on it. Files that use
    // each other reach the same ones, and stay in path order.
    let ranks: HashMap<String, (Group, Reverse<usize>)> = groups
        .iter()
        .map(|(path, group)| {
            let count = reached(path, &users)
                .into_iter()
                .filter(|user| user != path && groups.get(user) == Some(group))
                .count();
            ((*path).to_owned(), (*group, Reverse(count)))
        })
        .collect();
    report
        .files
        .sort_by_cached_key(|file| (ranks.get(&file.path).copied(), file.path.clone()));
    Ok(())
}

/// The files that use the one at `path`, or that use one of those.
fn reached<'a>(path: &str, users: &HashMap<&'a str, BTreeSet<&'a str>>) -> HashSet<&'a str> {
    let mut reached = HashSet::new();
    let mut pending: Vec<&str> = vec![path];
    while let Some(file) = pending.pop() {
        for user in users.get(file).into_iter().flatten() {
            if reached.insert(*user) {
                pending.push(user);
            }
        }
    }
    reached
}
