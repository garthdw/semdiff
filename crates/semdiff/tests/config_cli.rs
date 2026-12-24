#![cfg(feature = "lang-typescript")]

use std::process::{Command, Output};

use anyhow::Result;
use tempfile::TempDir;

#[path = "../../semdiff-core/tests/support/harness.rs"]
mod harness;
use harness::TestRepo;

#[path = "support/cli.rs"]
mod cli;

const NERD_MOVED: char = '\u{f443}';

struct Setup {
    repo: TestRepo,
    config_directory: TempDir,
}

impl Setup {
    fn new(config: Option<&str>) -> Result<Self> {
        Self::for_case("cart", config)
    }

    fn for_case(case: &str, config: Option<&str>) -> Result<Self> {
        let setup = Self {
            repo: TestRepo::unstaged(case)?,
            config_directory: TempDir::new()?,
        };
        if let Some(config) = config {
            std::fs::create_dir(setup.config_directory.path().join("semdiff"))?;
            std::fs::write(setup.config_path(), config)?;
        }
        Ok(setup)
    }

    fn config_path(&self) -> std::path::PathBuf {
        self.config_directory
            .path()
            .join("semdiff")
            .join("config.toml")
    }

    /// The config lives outside the repository, where it would be a change.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = cli::isolated(env!("CARGO_BIN_EXE_semdiff"), self.repo.path());
        command
            .args(args)
            .env("XDG_CONFIG_HOME", self.config_directory.path());
        command
    }

    fn run(&self, args: &[&str]) -> Result<Output> {
        Ok(self.command(args).output()?)
    }

    fn stdout(&self, args: &[&str]) -> Result<String> {
        cli::stdout_of(self.run(args)?)
    }

    fn stderr_of_failure(&self, args: &[&str]) -> Result<String> {
        let output = self.run(args)?;
        anyhow::ensure!(!output.status.success(), "expected a failure");
        Ok(String::from_utf8(output.stderr)?)
    }
}

#[test]
fn without_a_file_the_defaults_apply() -> Result<()> {
    let setup = Setup::new(None)?;
    let text = setup.stdout(&[])?;
    assert!(text.contains("↕ Cart › clear"));
    assert!(!text.contains(NERD_MOVED));
    Ok(())
}

#[test]
fn the_file_sets_icons_and_context() -> Result<()> {
    let setup = Setup::new(Some("icons = \"nerd\"\ncontext = 0\n"))?;
    assert!(setup.stdout(&[])?.contains(NERD_MOVED));
    let setup = Setup::for_case("spread_hunks", Some("context = 0\n"))?;
    let narrow = setup.stdout(&[])?;
    let wide = setup.stdout(&["-U", "3"])?;
    assert!(narrow.lines().count() < wide.lines().count());
    Ok(())
}

#[test]
fn flags_override_the_file() -> Result<()> {
    let setup = Setup::new(Some("icons = \"nerd\"\ncontext = 0\n"))?;
    let text = setup.stdout(&["--icons", "plain", "-U", "3"])?;
    assert!(!text.contains(NERD_MOVED));
    assert_eq!(text, Setup::new(None)?.stdout(&[])?);
    Ok(())
}

#[test]
fn the_theme_comes_from_the_file_unless_a_flag_says_otherwise() -> Result<()> {
    let setup = Setup::new(Some("theme = \"light\"\n"))?;
    let always = ["--color=always"];
    let light = setup.stdout(&always)?;
    assert!(light.contains("38;2;150;24;32"));
    let dark = setup.stdout(&["--color=always", "--theme", "dark"])?;
    assert!(dark.contains("38;2;255;153;153"));
    Ok(())
}

#[test]
fn colour_overrides_apply() -> Result<()> {
    let setup = Setup::new(Some("[colors]\nadded_emphasis = \"#010203\"\n"))?;
    assert!(setup.stdout(&["--color=always"])?.contains("48;2;1;2;3"));
    Ok(())
}

#[test]
fn emphasis_turns_off_from_the_file_or_a_flag() -> Result<()> {
    let has_background = |text: &str| text.contains("\x1b[48;");
    let setup = Setup::new(None)?;
    assert!(has_background(&setup.stdout(&["--color=always"])?));
    assert!(!has_background(
        &setup.stdout(&["--color=always", "--no-emphasis"])?
    ));
    let setup = Setup::new(Some("emphasis = false\n"))?;
    assert!(!has_background(&setup.stdout(&["--color=always"])?));
    assert!(has_background(
        &setup.stdout(&["--color=always", "--emphasis"])?
    ));
    Ok(())
}

#[test]
fn changed_lines_sets_which_side_comes_first() -> Result<()> {
    let removed_first = "\
-       throw new Error(\"invalid quantity\");
+       warn(\"invalid quantity for \" + item.name);
+       return;
";
    let added_first = "\
+       warn(\"invalid quantity for \" + item.name);
+       return;
-       throw new Error(\"invalid quantity\");
";
    let setup = Setup::new(None)?;
    assert!(setup.stdout(&[])?.contains(removed_first));
    let flag = setup.stdout(&["--changed-lines=added-first"])?;
    assert!(flag.contains(added_first), "{flag}");
    let setup = Setup::new(Some("changed_lines = \"added-first\"\n"))?;
    assert!(setup.stdout(&[])?.contains(added_first));
    assert!(
        setup
            .stdout(&["--changed-lines=removed-first"])?
            .contains(removed_first)
    );
    Ok(())
}

#[cfg(feature = "lang-rust")]
#[test]
fn added_first_applies_to_each_pair_and_to_rewritten_code() -> Result<()> {
    let config = Some("changed_lines = \"added-first\"\n");
    let pairs = Setup::for_case("rust_inline_replace", config)?.stdout(&[])?;
    let rows = "\
+     let first = {+greeting(&+}user.{+nickname+});
-     let first = user.[-name.trim(-]);
+     let second = {+shorten(+}user.{+role, 8+});
-     let second = user.[-title.to_uppercase(-]);
";
    assert!(pairs.contains(rows), "{pairs}");
    let rewritten = Setup::for_case("rust_rewritten_branch", config)?.stdout(&[])?;
    let rows = "\
+             self.history.step(older, saved, &mut self.item);
-         } else if key == Key::Up {
";
    assert!(rewritten.contains(rows), "{rewritten}");
    Ok(())
}

#[test]
fn syntax_turns_off_from_the_file_or_a_flag() -> Result<()> {
    // Dark theme keyword colour (`return` in `isEmpty` and context lines).
    let has_syntax = |text: &str| text.contains("\x1b[38;2;198;120;221m");
    // Dark theme subtle green token background used only by `syntax = "all"`.
    let has_syntax_diff_bg = |text: &str| text.contains("48;2;36;82;52");
    let setup = Setup::new(None)?;
    let default = setup.stdout(&["--color=always"])?;
    assert!(has_syntax(&default) && !has_syntax_diff_bg(&default));
    assert!(!has_syntax(
        &setup.stdout(&["--color=always", "--no-syntax"])?
    ));
    assert!(!has_syntax(
        &setup.stdout(&["--color=always", "--syntax=off"])?
    ));
    assert!(has_syntax_diff_bg(
        &setup.stdout(&["--color=always", "--syntax=all"])?
    ));

    let setup = Setup::new(Some("syntax = \"off\"\n"))?;
    assert!(!has_syntax(&setup.stdout(&["--color=always"])?));
    assert!(has_syntax(
        &setup.stdout(&["--color=always", "--syntax=added"])?
    ));

    let setup = Setup::new(Some(
        "syntax = \"all\"\n[colors]\nadded_background = \"#112233\"\nremoved_background = \"#332211\"\n",
    ))?;
    let all = setup.stdout(&["--color=always"])?;
    assert!(has_syntax_diff_bg(&all));
    assert!(all.contains("48;2;17;34;51") || all.contains("48;2;51;34;17"));
    Ok(())
}

#[test]
fn collapse_toggles_apply() -> Result<()> {
    let setup = Setup::new(Some("[collapse]\nrenamed = false\n"))?;
    let text = setup.stdout(&[])?;
    assert!(text.contains("~   {+deleteItem+}[-removeItem-]"));
    Ok(())
}

#[test]
fn a_disabled_language_gets_a_line_diff() -> Result<()> {
    let setup = Setup::new(Some("[languages]\ntypescript = false\n"))?;
    let text = setup.stdout(&[])?;
    assert!(!text.contains("TypeScript ·"), "{text}");
    assert!(text.contains("src/cart.ts"));
    Ok(())
}

#[test]
fn problems_name_the_file_and_the_key() -> Result<()> {
    for (config, mentions) in [
        ("theme = \"dark\"\nthemes = 1\n", "themes"),
        ("theme = \n", "line 1"),
        ("icons = \"emoji\"\n", "icons"),
        ("[colors]\nadded_emphasis = \"red\"\n", "#rrggbb"),
        ("[languages]\nklingon = false\n", "languages.klingon"),
    ] {
        let setup = Setup::new(Some(config))?;
        let message = setup.stderr_of_failure(&[])?;
        assert!(
            message.contains(&*setup.config_path().to_string_lossy()),
            "{message}"
        );
        assert!(message.contains(mentions), "{config}: {message}");
    }
    Ok(())
}

#[test]
fn an_explicit_config_path_overrides_xdg_and_must_exist() -> Result<()> {
    let setup = Setup::new(Some("icons = \"plain\"\n"))?;
    let explicit = TempDir::new()?;
    let path = explicit.path().join("semdiff.toml");
    std::fs::write(&path, "icons = \"nerd\"\n")?;
    let path = path.to_string_lossy();
    assert!(setup.stdout(&["--config", &path])?.contains(NERD_MOVED));
    let output = setup.command(&[]).env("SEMDIFF_CONFIG", &*path).output()?;
    assert!(String::from_utf8(output.stdout)?.contains(NERD_MOVED));

    let missing = explicit.path().join("missing.toml");
    let message = setup.stderr_of_failure(&["--config", &missing.to_string_lossy()])?;
    assert!(message.contains("missing.toml"), "{message}");
    Ok(())
}

#[test]
fn an_empty_semdiff_config_is_unset() -> Result<()> {
    let setup = Setup::new(Some("icons = \"nerd\"\n"))?;
    let output = setup.command(&[]).env("SEMDIFF_CONFIG", "").output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8(output.stdout)?.contains(NERD_MOVED));
    Ok(())
}

#[test]
fn init_writes_a_file_that_keeps_the_defaults() -> Result<()> {
    let setup = Setup::new(None)?;
    let printed = setup.stdout(&["config", "init"])?;
    assert_eq!(printed.trim_end(), setup.config_path().to_string_lossy());
    assert!(std::fs::read_to_string(setup.config_path())?.contains("[collapse]"));
    Ok(())
}

/// Still printing the path, so `$EDITOR "$(semdiff config init)"` opens it,
/// also when the file there is broken, which would fail any other command.
#[test]
fn init_replaces_a_file_only_with_force() -> Result<()> {
    let setup = Setup::new(Some("themes = 1\n"))?;
    let output = setup.run(&["config", "init"])?;
    let stderr = String::from_utf8(output.stderr)?;
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("--force"), "{stderr}");
    assert_eq!(
        String::from_utf8(output.stdout)?.trim_end(),
        setup.config_path().to_string_lossy()
    );
    assert_eq!(
        std::fs::read_to_string(setup.config_path())?,
        "themes = 1\n"
    );
    setup.stdout(&["config", "init", "--force"])?;
    assert!(std::fs::read_to_string(setup.config_path())?.contains("[collapse]"));
    Ok(())
}

#[test]
fn init_writes_to_the_explicit_path_given_before_or_after_it() -> Result<()> {
    let setup = Setup::new(None)?;
    let explicit = TempDir::new()?;
    let after = explicit.path().join("after.toml");
    setup.stdout(&["config", "init", "--config", &after.to_string_lossy()])?;
    let before = explicit.path().join("before.toml");
    setup.stdout(&["--config", &before.to_string_lossy(), "config", "init"])?;
    assert!(after.exists() && before.exists());
    assert!(!setup.config_path().exists());
    Ok(())
}

#[test]
fn migrate_adds_the_missing_settings_and_keeps_the_values() -> Result<()> {
    let setup = Setup::new(Some("icons = \"nerd\"\n"))?;
    let output = setup.run(&["config", "migrate"])?;
    let stderr = String::from_utf8(output.stderr)?;
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("collapse.moved"), "{stderr}");
    assert_eq!(
        String::from_utf8(output.stdout)?.trim_end(),
        setup.config_path().to_string_lossy()
    );
    let text = std::fs::read_to_string(setup.config_path())?;
    assert!(text.starts_with("icons = \"nerd\"\n") && text.contains("# moved = true"));
    assert!(setup.stdout(&[])?.contains(NERD_MOVED));

    let again = setup.run(&["config", "migrate"])?;
    assert!(String::from_utf8(again.stderr)?.contains("nothing to add"));
    Ok(())
}

#[test]
fn migrate_without_a_file_points_at_init() -> Result<()> {
    let setup = Setup::new(None)?;
    let message = setup.stderr_of_failure(&["config", "migrate"])?;
    assert!(message.contains("config init"), "{message}");
    assert!(!setup.config_path().exists());
    Ok(())
}

#[test]
fn init_print_writes_nothing() -> Result<()> {
    let setup = Setup::new(None)?;
    let template = setup.stdout(&["config", "init", "--print"])?;
    assert!(template.contains("[collapse]"), "{template}");
    assert!(!setup.config_path().exists());
    Ok(())
}

#[test]
fn a_diff_flag_before_a_subcommand_is_a_usage_error() -> Result<()> {
    let setup = Setup::new(None)?;
    let output = setup.run(&["--staged", "entities", "--json", "--", "src/cart.ts"])?;
    let stderr = String::from_utf8(output.stderr)?;
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("--staged") && stderr.contains("entities"),
        "{stderr}"
    );
    Ok(())
}
