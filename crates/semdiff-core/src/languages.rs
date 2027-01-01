//! The languages of a run, and how it picks each file's.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use semdiff_lang_api::extract::Entity;
use semdiff_lang_api::{
    GraphLanguage, Language, LanguageSet, Manifest, extract_entities, file_name,
};

use crate::git::open::{open_options, open_repository};
use crate::languages::attributes::Attributes;

pub(crate) mod attributes;

/// The languages of a run, and how it picks each file's: by the
/// `.gitattributes` of the repository its paths are relative to, else by
/// file name or extension. A disabled language is treated like any unsupported
/// file: no entities, a line diff.
#[derive(Clone)]
pub struct Languages {
    set: LanguageSet,
    disabled: BTreeSet<&'static str>,
    attributes: Option<Arc<Attributes>>,
}

impl std::fmt::Debug for Languages {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Languages").finish_non_exhaustive()
    }
}

impl Languages {
    /// Every language of `set`, on, with no repository.
    pub fn new(set: LanguageSet) -> Self {
        Self {
            set,
            disabled: BTreeSet::new(),
            attributes: None,
        }
    }

    pub fn source_id(&self) -> &'static str {
        self.set.source_id()
    }

    /// The name of every language (`typescript`, `rust`, ...), enabled or not.
    pub fn names(&self) -> Vec<&'static str> {
        self.set
            .iter()
            .map(|language| language.info().name)
            .collect()
    }

    pub fn set_enabled(&mut self, name: &str, enabled: bool) -> Result<(), UnknownLanguage> {
        let name = self
            .set
            .by_name(name)
            .ok_or_else(|| UnknownLanguage(name.to_owned()))?
            .info()
            .name;
        if enabled {
            self.disabled.remove(name);
        } else {
            self.disabled.insert(name);
        }
        Ok(())
    }

    pub fn is_enabled(&self, language: Language) -> bool {
        !self.disabled.contains(language.info().name)
    }

    /// The names of the disabled languages, sorted.
    pub fn disabled(&self) -> impl Iterator<Item = &'static str> {
        self.disabled.iter().copied()
    }

    /// These, by the attributes of the repository containing `directory`;
    /// outside one, paths alone choose.
    #[must_use]
    pub fn in_directory(&self, directory: &Path) -> Self {
        match open_repository(directory) {
            Ok((repository, root)) => self.in_repository(&repository, &root),
            // Not being in a repository is no error here: what needs one reports it.
            Err(_) => self.outside_repositories(),
        }
    }

    /// These, by the attributes of the working tree whose top is `root`; for
    /// any other directory, paths alone choose.
    #[must_use]
    pub fn in_root(&self, root: &Path) -> Self {
        gix::open_opts(root, open_options())
            .ok()
            .filter(|repository| repository.workdir().is_some())
            .map_or_else(
                || self.outside_repositories(),
                |repository| self.in_repository(&repository, root),
            )
    }

    /// These, by the attributes of `repository`, whose working tree is `root`.
    #[must_use]
    pub fn in_repository(&self, repository: &gix::Repository, root: &Path) -> Self {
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
                self.set,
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
    pub fn lookup(&self, path: &str) -> Option<Language> {
        self.attributes
            .as_ref()
            .and_then(|attributes| attributes.language_of(path))
            .or_else(|| self.set.by_path(path))
    }

    /// The enabled language of a file.
    pub fn for_path(&self, path: &str) -> Option<Language> {
        self.lookup(path)
            .filter(|language| self.is_enabled(*language))
    }

    /// Whether only the `#!` line of the file at `path` can name its
    /// language: neither its attributes nor its path do.
    pub fn needs_hashbang(&self, path: &str) -> bool {
        has_no_extension(path) && self.lookup(path).is_none()
    }

    /// The language of a file, enabled or not, by `lookup`, else by the
    /// `#!` line that starts `text` (`needs_hashbang`).
    pub fn lookup_text(&self, path: &str, text: &[u8]) -> Option<Language> {
        self.lookup(path)
            .or_else(|| has_no_extension(path).then(|| self.set.by_hashbang(text))?)
    }

    /// The enabled language of a file, by `lookup_text`.
    pub fn for_text(&self, path: &str, text: &[u8]) -> Option<Language> {
        self.lookup_text(path, text)
            .filter(|language| self.is_enabled(*language))
    }

    /// The enabled language of a file, or the enabled dialect its `source`
    /// declares.
    pub fn for_file(&self, path: &str, source: &str) -> Option<Language> {
        let language = self.for_text(path, source.as_bytes())?;
        Some(
            language
                .dialect(source)
                .filter(|dialect| self.is_enabled(*dialect))
                .unwrap_or(language),
        )
    }

    /// Whether a language reads the file as a manifest.
    pub fn is_manifest(&self, path: &str) -> bool {
        self.manifest_plugins(file_name(path)).next().is_some()
    }

    /// What the manifest at `path` declares, `None` when it is not one.
    pub fn parse_manifest(&self, path: &str, text: &str) -> Option<Manifest> {
        let name = file_name(path);
        self.manifest_plugins(name)
            .find_map(|plugin| plugin.parse_manifest(name, text))
    }

    /// The languages that read a file called `name` as a manifest, enabled or
    /// not.
    fn manifest_plugins(&self, name: &str) -> impl Iterator<Item = GraphLanguage> {
        self.set
            .iter()
            .filter_map(|plugin| plugin.graph())
            .filter(move |plugin| plugin.is_manifest_name(name))
    }

    /// The entities of a file in document order; `None` when no enabled
    /// language takes the file or it does not parse.
    pub fn extract_entities(&self, path: &str, source: &str) -> Option<Vec<Entity>> {
        extract_entities(self.for_file(path, source)?, path, source)
    }
}

/// Whether the name of the file at `path` has no extension (`deploy`,
/// `.envrc`): a script's often has none.
fn has_no_extension(path: &str) -> bool {
    !file_name(path).trim_start_matches('.').contains('.')
}

/// Every compiled-in language, on.
#[cfg(test)]
pub(crate) fn every_language() -> Languages {
    Languages::new(semdiff_languages::ALL)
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
    use super::{Languages, every_language};

    /// `Repository::open` and `Graph::build` take paths relative to their
    /// root, so a root below the working tree's top has no attributes.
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
        let name = |languages: Languages| {
            languages
                .lookup("a.conf")
                .map(|language| language.info().name)
        };
        let languages = every_language();
        assert_eq!(name(languages.in_root(&below)), None);
        assert_eq!(name(languages.in_root(directory.path())), Some("json"));
        Ok(())
    }

    #[test]
    fn a_file_without_an_extension_takes_the_language_its_hashbang_runs() {
        let name = |path: &str, text: &str| {
            every_language()
                .lookup_text(path, text.as_bytes())
                .map(|language| language.info().name)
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
        assert_eq!(
            name("shop", "#!/usr/bin/env just --justfile\n"),
            Some("just")
        );
        assert_eq!(name("shop", "#!/usr/bin/make -f\n"), Some("make"));
        assert_eq!(name("setup", "#!/bin/zsh\n"), None);
        assert_eq!(name("notes", "# bash\n"), None);
        assert_eq!(name("bin/deploy.cgi", "#!/bin/bash\n"), None);
        assert_eq!(name("run.py", "#!/bin/bash\n"), Some("python"));
    }

    #[test]
    fn a_file_name_names_a_language_in_any_case_and_before_an_extension() {
        let name = |path: &str| {
            every_language()
                .lookup(path)
                .map(|language| language.info().name)
        };
        assert_eq!(name("justfile"), Some("just"));
        assert_eq!(name("tools/Justfile"), Some("just"));
        assert_eq!(name("tools/.justfile"), Some("just"));
        assert_eq!(name("shop.just"), Some("just"));
        assert_eq!(name("Makefile"), Some("make"));
        assert_eq!(name("src/GNUmakefile"), Some("make"));
        assert_eq!(name("rules.mk"), Some("make"));
        assert_eq!(name("Makefile.md"), Some("markdown"));
        assert_eq!(name("Makefile/notes"), None);
        assert_eq!(name("my-justfile"), None);
    }

    #[test]
    fn a_dockerfile_can_name_its_variant() {
        let name = |path: &str| {
            every_language()
                .lookup(path)
                .map(|language| language.info().name)
        };
        assert_eq!(name("Dockerfile"), Some("dockerfile"));
        assert_eq!(name("images/Containerfile"), Some("dockerfile"));
        assert_eq!(name("shop.dockerfile"), Some("dockerfile"));
        assert_eq!(name("images/Dockerfile.dev"), Some("dockerfile"));
        assert_eq!(name("Dockerfile.alpine-3.20"), Some("dockerfile"));
        assert_eq!(name("Dockerfile.md"), Some("markdown"));
        assert_eq!(name("dockerfile.go"), Some("go"));
        assert_eq!(name("Dockerfile.dockerignore"), None);
        assert_eq!(name("Dockerfile.j2"), None);
        assert_eq!(name("Dockerfile.d/notes"), None);
        assert_eq!(name("Makefile.am"), None);
    }

    #[test]
    fn names_and_paths_are_unique_and_resolve_to_their_plugin() {
        let languages = every_language();
        let names = languages.names();
        for name in &names {
            assert_eq!(names.iter().filter(|other| *other == name).count(), 1);
            let plugin = languages.set.by_name(name).expect("by name");
            let extensions = plugin.info().extensions.iter();
            let paths = extensions
                .map(|extension| format!("a.{extension}"))
                .chain(plugin.info().file_names.iter().map(|&name| name.to_owned()));
            for path in paths {
                let found = languages.for_path(&path).expect("by path");
                assert_eq!(found.info().name, *name, "{path}");
            }
        }
    }
}
