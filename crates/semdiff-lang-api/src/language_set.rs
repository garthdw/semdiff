use crate::{Language, file_name};

/// Languages to choose from.
#[derive(Clone, Copy)]
pub struct LanguageSet {
    groups: &'static [&'static [Language]],
    source_id: &'static str,
}

impl LanguageSet {
    /// `source_id` names the source of the `groups` of languages: another
    /// version of any of them has another.
    pub const fn new(groups: &'static [&'static [Language]], source_id: &'static str) -> Self {
        Self { groups, source_id }
    }

    pub fn source_id(self) -> &'static str {
        self.source_id
    }

    pub fn iter(self) -> impl Iterator<Item = Language> {
        self.groups.iter().flat_map(|group| group.iter().copied())
    }

    pub fn by_name(self, name: &str) -> Option<Language> {
        self.iter().find(|plugin| plugin.info().name == name)
    }

    /// A language by `LanguageInfo::label`, case ignored.
    pub fn by_label(self, label: &str) -> Option<Language> {
        self.iter()
            .find(|plugin| plugin.info().label.eq_ignore_ascii_case(label))
    }

    /// The language whose interpreter the `#!` line that starts `text` runs:
    /// `bash` of `#!/bin/bash -e` or of `#!/usr/bin/env -S bash`, `python` of
    /// `python3.12`.
    pub fn by_hashbang(self, text: &[u8]) -> Option<Language> {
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
        let program = program
            .trim_end_matches(|character: char| character.is_ascii_digit() || character == '.');
        self.iter()
            .find(|plugin| plugin.info().interpreters.contains(&program))
    }

    /// The language of a path by its file name, else by its extension, else
    /// by its file name without the ending of a variant.
    pub fn by_path(self, path: &str) -> Option<Language> {
        let name = file_name(path);
        self.by_file_name(name).or_else(|| {
            let extension = path.rsplit_once('.')?.1;
            self.iter()
                .find(|plugin| plugin.info().extensions.contains(&extension))
                .or_else(|| {
                    self.by_file_name(name.split_once('.')?.0).filter(|plugin| {
                        plugin
                            .info()
                            .not_variants
                            .is_some_and(|others| !others.contains(&extension))
                    })
                })
        })
    }

    fn by_file_name(self, name: &str) -> Option<Language> {
        self.iter().find(|plugin| {
            plugin
                .info()
                .file_names
                .iter()
                .any(|known| known.eq_ignore_ascii_case(name))
        })
    }

    /// The language of a file by its path, or the dialect its `source`
    /// declares.
    pub fn for_file(self, path: &str, source: &str) -> Option<Language> {
        let language = self.by_path(path)?;
        Some(language.dialect(source).unwrap_or(language))
    }
}
