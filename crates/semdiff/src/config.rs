use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use schemars::JsonSchema;
use semdiff_core::git::config_home;
use semdiff_core::{FileOrder, Languages};
use semdiff_render::{ChangedLines, Collapse, Colors, Icons, SyntaxMode, Theme};
use serde::Deserialize;

#[derive(Debug, Default, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub theme: Option<Theme>,
    pub context: Option<usize>,
    pub icons: Option<Icons>,
    pub emphasis: Option<bool>,
    pub syntax: Option<SyntaxMode>,
    pub order: Option<FileOrder>,
    pub changed_lines: Option<ChangedLines>,
    /// `python = false` turns a compiled-in language off, `true` keeps it on.
    #[serde(default)]
    pub languages: BTreeMap<String, bool>,
    #[serde(default)]
    pub colors: Colors,
    #[serde(default)]
    pub collapse: Collapse,
}

impl Config {
    /// Every setting, commented out so the file keeps the defaults.
    pub const TEMPLATE: &str = r##"# semdiff config. Uncomment a line to change it; command-line flags override it.

# theme = "dark"          # dark | light (as --theme)
# context = 3             # unchanged lines kept around each change (as -U)
# icons = "plain"         # plain | nerd: file header change symbols; nerd needs a Nerd Font
# emphasis = true         # false: changed tokens take their line's colour, not a background
# order = "path"          # path | dependency (as --order): dependency puts files that the other changes use first; not for a diff on stdin
# changed_lines = "removed-first"   # removed-first | added-first (as --changed-lines): which side of a change comes first
# syntax = "added"        # off | added | all | faded (as --syntax): added highlights new files, added entities and context; all also highlights changed lines with red/green backgrounds; faded drops backgrounds and fades removed lines

[languages]               # turn off a compiled-in language: it is diffed as plain lines
# python = false          # typescript, tsx, javascript, flow, rust, go, python, lua, json, yaml, markdown, ferric-content, toml, css, html, swift, shell, csharp, cpp, just, make, wgsl, dockerfile

[colors]                  # #rrggbb, replaces the theme's colour
# removed_foreground = "#ff9999"   # tint of removed lines
# removed_background = "#8b1c1c"   # background of removed lines (with syntax = "all")
# removed_emphasis = "#a3303c"     # background of removed tokens
# added_foreground = "#98e098"
# added_background = "#2b5637"     # background of added lines (with syntax = "all")
# added_emphasis = "#2e8b4a"
# mixed_foreground = "#ff9e57"     # `~` of a line that both lost and gained text
# moved_foreground = "#e5c07b"     # moved lines; header words of a move
# renamed_foreground = "#56b6c2"   # header words of a rename

[collapse]                # true shows one line instead of the body
# renamed = true          # rename-only entities: the header line
# formatting = true       # formatting-only entities
# moved = true            # move-only entities in their parent
# deleted = false         # deleted entities: their first line and a line count
"##;

    /// Writes `TEMPLATE` to `path`, creating its directory. `false` when the
    /// file exists and is not to be replaced.
    pub fn write_template(path: &Path, replace: bool) -> Result<bool> {
        // `create_new` reports a directory as an existing file.
        anyhow::ensure!(!path.is_dir(), "{} is a directory", path.display());
        if let Some(directory) = path.parent() {
            std::fs::create_dir_all(directory)
                .with_context(|| format!("cannot create {}", directory.display()))?;
        }
        let mut file = match std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .create_new(!replace)
            .open(path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
            Err(error) => {
                return Err(error).with_context(|| format!("cannot write {}", path.display()));
            }
        };
        if let Err(error) = file.write_all(Self::TEMPLATE.as_bytes()) {
            // Left in place, a partial file would pass for the user's own from then on.
            if let Err(removing) = std::fs::remove_file(path) {
                eprintln!("cannot remove the partial {}: {removing}", path.display());
            }
            return Err(error).with_context(|| format!("cannot write {}", path.display()));
        }
        Ok(true)
    }

    /// Adds the settings `with_missing_settings` finds to the file at `path`;
    /// `None` when there is no file.
    pub fn migrate(path: &Path) -> Result<Option<Vec<String>>> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("cannot read {}", path.display()));
            }
        };
        let (migrated, added) = Self::with_missing_settings(&text)
            .with_context(|| format!("cannot migrate {}", path.display()))?;
        if !added.is_empty() {
            // Written through, not renamed over, so a symlinked config stays a symlink.
            std::fs::write(path, migrated)
                .with_context(|| format!("cannot write {}", path.display()))?;
        }
        Ok(Some(added))
    }

    /// `text` with every `TEMPLATE` setting it neither sets nor has commented
    /// out added, commented out, at the end of its table, and the names of
    /// those settings (`colors.added_emphasis`).
    pub fn with_missing_settings(text: &str) -> Result<(String, Vec<String>)> {
        let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
        let mut present = std::collections::HashSet::new();
        let mut table = None;
        for line in &lines {
            match (table_name(line), setting_key(line)) {
                (Some(name), _) => table = Some(name),
                (None, Some(key)) => {
                    present.insert(qualified(table, key));
                }
                (None, None) => {}
            }
        }

        let mut added = Vec::new();
        let mut missing: Vec<(Option<&str>, Vec<String>)> = Vec::new();
        for setting in template_settings() {
            let name = qualified(setting.table, setting.key);
            if present.contains(&name) {
                continue;
            }
            added.push(name);
            match missing.last_mut() {
                Some((table, settings)) if *table == setting.table => {
                    settings.push(setting.line.to_owned());
                }
                _ => missing.push((setting.table, vec![setting.line.to_owned()])),
            }
        }
        if added.is_empty() {
            return Ok((text.to_owned(), added));
        }

        for (table, mut settings) in missing {
            if let Some(end) = table_end(&lines, table) {
                if lines
                    .get(end)
                    .is_some_and(|line| table_name(line).is_some())
                {
                    settings.push(String::new());
                }
                lines.splice(end..end, settings);
            } else {
                if lines.last().is_some_and(|line| !line.trim().is_empty()) {
                    lines.push(String::new());
                }
                lines.extend(
                    Self::TEMPLATE
                        .lines()
                        .find(|line| table_name(line) == table)
                        .map(str::to_owned),
                );
                lines.extend(settings);
            }
        }
        let migrated = lines.join("\n") + "\n";
        // A table written in another form (`colors.added_emphasis = ...` at the
        // top, an inline table) is not found by its header, and its settings
        // added under a second header make the file invalid.
        toml::from_str::<toml::Table>(&migrated)
            .context("the missing settings cannot be placed in this file's layout")?;
        Ok((migrated, added))
    }

    /// The file semdiff reads: `flag` (`--config`), else `$SEMDIFF_CONFIG`,
    /// else the default path.
    pub fn path(flag: Option<&Path>) -> Option<PathBuf> {
        Self::explicit_path(flag).or_else(Self::default_location)
    }

    /// The config at `path(flag)` and which of `languages` it leaves on. A missing
    /// default file is the defaults; a missing `--config` or
    /// `$SEMDIFF_CONFIG` one is an error.
    pub fn resolve(flag: Option<&Path>, languages: Languages) -> Result<(Self, Languages)> {
        let explicit = Self::explicit_path(flag);
        let Some(path) = explicit.clone().or_else(Self::default_location) else {
            return Ok((Self::default(), languages));
        };
        let config = match (Self::load(&path)?, explicit.is_some()) {
            (Some(config), _) => config,
            (None, true) => anyhow::bail!("config {} does not exist", path.display()),
            (None, false) => return Ok((Self::default(), languages)),
        };
        let languages = config
            .enabled_languages(languages)
            .with_context(|| format!("invalid config {}", path.display()))?;
        Ok((config, languages))
    }

    /// An empty `$SEMDIFF_CONFIG` is unset, as an empty `$XDG_CONFIG_HOME` is.
    fn explicit_path(flag: Option<&Path>) -> Option<PathBuf> {
        flag.map(Path::to_path_buf).or_else(|| {
            std::env::var_os("SEMDIFF_CONFIG")
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
        })
    }

    fn default_location() -> Option<PathBuf> {
        Self::default_path(
            std::env::var_os("XDG_CONFIG_HOME"),
            std::env::var_os("HOME"),
        )
    }

    /// `$XDG_CONFIG_HOME/semdiff/config.toml`, else `~/.config/semdiff/config.toml`.
    pub fn default_path(
        xdg_config_home: Option<OsString>,
        home: Option<OsString>,
    ) -> Option<PathBuf> {
        Some(
            config_home(xdg_config_home, home)?
                .join("semdiff")
                .join("config.toml"),
        )
    }

    /// `None` when the file does not exist.
    pub fn load(path: &Path) -> Result<Option<Self>> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(error) => {
                return Err(error).with_context(|| format!("cannot read {}", path.display()));
            }
        };
        toml::from_str(&text)
            .map(Some)
            .with_context(|| format!("invalid config {}", path.display()))
    }

    fn enabled_languages(&self, mut languages: Languages) -> Result<Languages> {
        for (name, enabled) in &self.languages {
            languages
                .set_enabled(name, *enabled)
                .with_context(|| format!("config key languages.{name}"))?;
        }
        Ok(languages)
    }
}

struct TemplateSetting {
    table: Option<&'static str>,
    key: &'static str,
    line: &'static str,
}

/// The commented-out settings of `Config::TEMPLATE`, in its order.
fn template_settings() -> Vec<TemplateSetting> {
    let mut settings = Vec::new();
    let mut table = None;
    for line in Config::TEMPLATE.lines() {
        if let Some(name) = table_name(line) {
            table = Some(name);
        } else if let Some(key) = setting_key(line) {
            settings.push(TemplateSetting { table, key, line });
        }
    }
    settings
}

/// `colors` for `[colors]  # comment`.
fn table_name(line: &str) -> Option<&str> {
    let (name, _) = line.trim_start().strip_prefix('[')?.split_once(']')?;
    Some(name.trim())
}

/// The key a line sets, or would set uncommented: `icons` for `icons = "nerd"`
/// and for `# icons = "plain"`, but nothing for a comment in prose.
fn setting_key(line: &str) -> Option<&str> {
    let line = line.trim_start();
    let line = line.strip_prefix('#').map_or(line, str::trim_start);
    let (key, _) = line.split_once('=')?;
    let key = key.trim();
    (!key.is_empty()
        && key
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "_-".contains(character)))
    .then_some(key)
}

fn qualified(table: Option<&str>, key: &str) -> String {
    table.map_or_else(|| key.to_owned(), |table| format!("{table}.{key}"))
}

/// Where lines added to `table` (`None`: the top) go: after its last line
/// that is not blank. `None` when the file has no such table.
fn table_end(lines: &[String], table: Option<&str>) -> Option<usize> {
    let start = match table {
        None => 0,
        Some(name) => {
            lines
                .iter()
                .position(|line| table_name(line) == Some(name))?
                + 1
        }
    };
    let mut end = lines
        .iter()
        .skip(start)
        .position(|line| table_name(line).is_some())
        .map_or(lines.len(), |offset| start + offset);
    while end > start
        && lines
            .get(end - 1)
            .is_some_and(|line| line.trim().is_empty())
    {
        end -= 1;
    }
    Some(end)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::PathBuf;

    use anyhow::Context;
    use semdiff_render::{Collapse, Icons, Theme};
    use semdiff_test_support::every_language;

    use super::{Config, TemplateSetting, template_settings};

    fn parse(text: &str) -> Result<Config, toml::de::Error> {
        toml::from_str(text)
    }

    #[test]
    fn the_default_path_prefers_xdg_config_home() {
        let path = |xdg: Option<&str>, home: Option<&str>| {
            Config::default_path(xdg.map(OsString::from), home.map(OsString::from))
        };
        assert_eq!(
            path(Some("/xdg"), Some("/home/me")),
            Some(PathBuf::from("/xdg/semdiff/config.toml"))
        );
        assert_eq!(
            path(Some(""), Some("/home/me")),
            Some(PathBuf::from("/home/me/.config/semdiff/config.toml"))
        );
        assert_eq!(path(None, None), None);
    }

    #[test]
    fn a_missing_file_is_none() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        assert_eq!(Config::load(&directory.path().join("config.toml"))?, None);
        Ok(())
    }

    #[test]
    fn an_explicit_file_must_exist() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("missing.toml");
        let message = Config::resolve(Some(&path), every_language())
            .err()
            .map_or_default(|error| error.to_string());
        assert!(message.contains("missing.toml"), "{message}");
        std::fs::write(&path, "context = 1\n")?;
        assert_eq!(
            Config::resolve(Some(&path), every_language())?.0.context,
            Some(1)
        );
        Ok(())
    }

    #[test]
    fn values_are_read() -> anyhow::Result<()> {
        let config = parse(
            "theme = \"light\"\ncontext = 5\nicons = \"nerd\"\n\
             [languages]\npython = false\n[colors]\nadded_foreground = \"#00ff7f\"\n\
             [collapse]\nrenamed = false\n",
        )?;
        assert_eq!(config.theme, Some(Theme::Light));
        assert_eq!(config.context, Some(5));
        assert_eq!(config.icons, Some(Icons::Nerd));
        assert_eq!(config.languages.get("python"), Some(&false));
        assert!(config.colors.added_foreground.is_some());
        assert!(config.colors.added_emphasis.is_none());
        assert!(!config.collapse.renamed);
        assert!(config.collapse.formatting && config.collapse.moved);
        Ok(())
    }

    #[test]
    fn an_unknown_key_is_named_in_the_error() {
        for (text, key) in [
            ("themes = \"dark\"", "themes"),
            ("[colors]\nremoved = \"#000000\"", "removed"),
            ("[collapse]\nreordered = false", "reordered"),
        ] {
            let message = parse(text).err().map(|error| error.to_string());
            assert!(
                message.is_some_and(|message| message.contains(key)),
                "{text}"
            );
        }
    }

    #[test]
    fn bad_values_are_errors() {
        for text in [
            "theme = \"sepia\"",
            "context = -1",
            "icons = \"emoji\"",
            "[colors]\nadded_foreground = \"green\"",
            "[colors]\nadded_foreground = \"#12345\"",
            "[colors]\nadded_foreground = \"#+12345\"",
            "theme = ",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn the_template_keeps_the_defaults_and_every_commented_key_is_valid() -> anyhow::Result<()> {
        assert_eq!(parse(Config::TEMPLATE)?, Config::default());
        let settings = template_settings();
        let uncommented: Vec<_> = Config::TEMPLATE
            .lines()
            .map(|line| {
                line.strip_prefix("# ")
                    .filter(|_| settings.iter().any(|setting| setting.line == line))
                    .unwrap_or(line)
            })
            .collect();
        let config = parse(&uncommented.join("\n"))?;
        assert!(config.theme.is_some() && config.context.is_some() && config.icons.is_some());
        assert!(config.emphasis.is_some() && config.syntax.is_some() && config.order.is_some());
        assert!(config.changed_lines.is_some());
        assert!(!config.languages.is_empty() && config.colors.added_emphasis.is_some());
        assert_eq!(config.collapse, Collapse::default());
        Ok(())
    }

    #[test]
    fn the_docs_show_the_template() {
        let page = include_str!("../../../docs/configuration.md");
        assert!(
            page.contains(&format!("```toml\n{}```", Config::TEMPLATE)),
            "docs/configuration.md's config file differs from Config::TEMPLATE"
        );
    }

    /// Only a build with every language knows every name the template lists.
    #[cfg(feature = "default")]
    #[test]
    fn the_template_lists_the_languages() -> anyhow::Result<()> {
        let mut listed = Config::TEMPLATE
            .lines()
            .find(|line| line.starts_with("# python = "))
            .and_then(|line| line.split_once("  # "))
            .map(|(_, names)| names.split(", ").collect::<Vec<_>>())
            .context("no language list in the template")?;
        let mut names = every_language().names();
        listed.sort_unstable();
        names.sort_unstable();
        assert_eq!(listed, names);
        Ok(())
    }

    #[test]
    fn a_directory_in_the_way_is_an_error() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        for replace in [false, true] {
            let message = Config::write_template(directory.path(), replace)
                .err()
                .map_or_default(|error| format!("{error:#}"));
            assert!(message.contains("is a directory"), "{message}");
        }
        Ok(())
    }

    #[test]
    fn writing_the_template_creates_the_directory_and_keeps_an_existing_file() -> anyhow::Result<()>
    {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("semdiff/config.toml");
        assert!(Config::write_template(&path, false)?);
        assert_eq!(std::fs::read_to_string(&path)?, Config::TEMPLATE);
        std::fs::write(&path, "context = 1\n")?;
        assert!(!Config::write_template(&path, false)?);
        assert_eq!(std::fs::read_to_string(&path)?, "context = 1\n");
        assert!(Config::write_template(&path, true)?);
        assert_eq!(std::fs::read_to_string(&path)?, Config::TEMPLATE);
        Ok(())
    }

    fn without_line(text: &str, unwanted: &str) -> String {
        text.lines()
            .filter(|line| *line != unwanted)
            .map(|line| format!("{line}\n"))
            .collect()
    }

    #[test]
    fn a_setting_new_since_init_is_added_where_init_puts_it() -> anyhow::Result<()> {
        let syntax = Config::TEMPLATE
            .lines()
            .find(|line| line.starts_with("# syntax = "))
            .context("no syntax in the template")?;
        let older = without_line(Config::TEMPLATE, syntax);
        let (migrated, added) = Config::with_missing_settings(&older)?;
        assert_eq!(migrated, Config::TEMPLATE);
        assert_eq!(added, ["syntax"]);
        Ok(())
    }

    #[test]
    fn every_missing_setting_is_added_once() -> anyhow::Result<()> {
        for TemplateSetting { line: removed, .. } in template_settings() {
            let (migrated, added) =
                Config::with_missing_settings(&without_line(Config::TEMPLATE, removed))?;
            assert_eq!(added.len(), 1, "{removed}");
            assert_eq!(migrated.matches(removed).count(), 1, "{removed}");
            assert_eq!(parse(&migrated)?, Config::default());
            let (again, added) = Config::with_missing_settings(&migrated)?;
            assert_eq!((again, added.len()), (migrated, 0), "{removed}");
        }
        Ok(())
    }

    #[test]
    fn a_set_value_is_kept_and_not_added_again() -> anyhow::Result<()> {
        let (migrated, added) =
            Config::with_missing_settings("context = 1\n\n[collapse]\nmoved = false # mine\n")?;
        assert!(!added.contains(&"context".to_owned()), "{added:?}");
        assert!(!added.contains(&"collapse.moved".to_owned()), "{added:?}");
        assert!(added.contains(&"collapse.renamed".to_owned()), "{added:?}");
        assert!(
            added.contains(&"colors.added_emphasis".to_owned()),
            "{added:?}"
        );
        assert!(migrated.starts_with("context = 1\n"), "{migrated}");
        assert!(migrated.contains("moved = false # mine\n"), "{migrated}");
        let config = parse(&migrated)?;
        assert_eq!(config.context, Some(1));
        assert!(!config.collapse.moved && config.collapse.renamed);
        Ok(())
    }

    #[test]
    fn settings_that_cannot_be_placed_are_an_error() {
        assert!(Config::with_missing_settings("collapse.moved = false\n").is_err());
    }

    #[test]
    fn migrating_a_file_rewrites_it_and_a_missing_file_is_none() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("config.toml");
        assert_eq!(Config::migrate(&path)?, None);
        std::fs::write(&path, "theme = \"light\"\n")?;
        let added = Config::migrate(&path)?.unwrap_or_default();
        assert!(added.contains(&"icons".to_owned()), "{added:?}");
        let text = std::fs::read_to_string(&path)?;
        assert_eq!(parse(&text)?.theme, Some(Theme::Light));
        assert_eq!(Config::migrate(&path)?, Some(Vec::new()));
        Ok(())
    }

    #[test]
    fn an_unknown_language_is_an_error_naming_its_key() -> anyhow::Result<()> {
        let config = parse("[languages]\nklingon = false\n")?;
        let message = config
            .enabled_languages(every_language())
            .err()
            .map_or_default(|error| error.to_string());
        assert!(message.contains("languages.klingon"), "{message}");
        Ok(())
    }

    /// Writes `docs-site/static/schema/config.json` when run with `UPDATE_DOCS=1`,
    /// otherwise checks it matches the schema generated from `Config`.
    #[test]
    fn documents_the_config_schema() -> anyhow::Result<()> {
        use schemars::Schema;
        use schemars::generate::SchemaSettings;
        use schemars::transform::RecursiveTransform;

        let mut schema = SchemaSettings::draft2020_12()
            .with_transform(RecursiveTransform(|schema: &mut Schema| {
                if schema.get("properties").is_some() {
                    schema.insert("additionalProperties".into(), false.into());
                }
            }))
            .into_generator()
            .into_root_schema_for::<Config>();
        schema.insert(
            "$id".into(),
            "https://docs.dewet.dev/semdiff/schema/config.json".into(),
        );
        schema.insert("title".into(), "semdiff's config.toml".into());
        schema.insert(
            "description".into(),
            "Configuration settings for semdiff's config.toml.".into(),
        );
        let generated = serde_json::to_string_pretty(&schema.to_value())? + "\n";
        let path = std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs-site/static/schema/config.json"
        ));
        if std::env::var_os("UPDATE_DOCS").is_some() {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(path, &generated)?;
            return Ok(());
        }
        let existing = std::fs::read_to_string(path).with_context(|| {
            format!(
                "missing {}; run `just docs-schema` to generate it",
                path.display()
            )
        })?;
        assert_eq!(
            existing, generated,
            "config schema is out of date; run `just docs-schema`"
        );
        Ok(())
    }
}
