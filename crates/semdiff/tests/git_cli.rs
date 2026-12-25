use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, ensure};
use tempfile::TempDir;

#[path = "support/cli.rs"]
mod cli;

const ZERO: &str = "0000000000000000000000000000000000000000";

/// Runs semdiff the way git runs `GIT_EXTERNAL_DIFF` for `path`, after `flags`.
fn external_diff(flags: &[&str], path: &str) -> Result<String> {
    let directory = TempDir::new()?;
    let old_file = directory.path().join("old");
    let new_file = directory.path().join("new");
    std::fs::write(&old_file, "one\n")?;
    std::fs::write(&new_file, "two\n")?;
    let output = cli::isolated(SEMDIFF, directory.path())
        .args(flags)
        .args([path])
        .arg(&old_file)
        .args([ZERO, "100644"])
        .arg(&new_file)
        .args([ZERO, "100644"])
        .output()?;
    cli::stdout_of(output)
}

#[test]
fn a_path_named_like_a_subcommand_is_a_path() -> Result<()> {
    for path in ["patch", "impact", "entities", "help"] {
        let output = external_diff(&[], path)?;
        assert!(
            output.contains(path) && output.contains("two"),
            "{path}: {output}"
        );
    }
    Ok(())
}

#[test]
fn a_path_that_looks_like_a_flag_is_a_path() -> Result<()> {
    for path in ["-x", "--json", "-U"] {
        let output = external_diff(&["--color=never"], path)?;
        assert!(
            output.contains(path) && output.contains("two"),
            "{path}: {output}"
        );
    }
    Ok(())
}

#[test]
fn flags_before_an_external_call_still_apply() -> Result<()> {
    let plain = external_diff(&["--color=never"], "a.txt")?;
    let colored = external_diff(&["--color=always"], "a.txt")?;
    assert!(!plain.contains('\x1b') && colored.contains('\x1b'));
    Ok(())
}

#[test]
fn no_header_leaves_out_the_file_header_of_a_line_diff() -> Result<()> {
    let output = external_diff(&["--color=never", "--no-header"], "a.txt")?;
    assert_eq!(output, "- one\n+ two\n");
    Ok(())
}

#[cfg(feature = "lang-typescript")]
#[test]
fn no_header_keeps_the_entity_sections() -> Result<()> {
    let full = external_diff(&["--color=never"], "a.ts")?;
    let output = external_diff(&["--color=never", "--no-header"], "a.ts")?;
    assert!(full.starts_with("a.ts · TypeScript"), "{full}");
    assert!(output.starts_with("── "), "{output}");
    assert!(full.ends_with(&output), "{full}\n---\n{output}");
    Ok(())
}

/// A merge stopped on a conflict in `a.txt`, with an unstaged edit to `b.txt`.
fn conflicted_repo() -> Result<TempDir> {
    let directory = TempDir::new()?;
    let git = |args: &[&str]| git(directory.path(), args);
    let write = |path: &str, text: &str| std::fs::write(directory.path().join(path), text);
    git(&["init", "-q", "-b", "main"])?;
    write("a.txt", "base\n")?;
    write("b.txt", "one\n")?;
    git(&["add", "."])?;
    git(&["commit", "-qm", "base"])?;
    git(&["switch", "-qc", "feature"])?;
    write("a.txt", "feature\n")?;
    git(&["commit", "-qam", "feature"])?;
    git(&["switch", "-q", "main"])?;
    write("a.txt", "main\n")?;
    git(&["commit", "-qam", "main"])?;
    ensure!(git(&["merge", "feature"]).is_err(), "the merge conflicts");
    write("b.txt", "two\n")?;
    Ok(directory)
}

/// Runs git in `directory` as a test user; an error when it fails.
fn git(directory: &Path, args: &[&str]) -> Result<()> {
    // Without the developer's config: signing or hooks would fail setup.
    let output = Command::new("git")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(directory)
        .output()?;
    ensure!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

fn run(
    directory: &TempDir,
    program: &str,
    args: &[&str],
    external: Option<&str>,
) -> Result<String> {
    let mut command = cli::isolated(program, directory.path());
    command.args(args);
    if let Some(external) = external {
        // git runs it with `sh`, to which a Windows path's `\` is an escape.
        command.env("GIT_EXTERNAL_DIFF", external.replace('\\', "/"));
    }
    cli::stdout_of(command.output()?)
}

fn git_display(directory: &TempDir, args: &[&str]) -> Result<String> {
    let mut git_args = vec!["--no-pager", "diff", "--no-ext-diff", "--no-color"];
    git_args.extend(args);
    run(directory, "git", &git_args, None)
}

const SEMDIFF: &str = env!("CARGO_BIN_EXE_semdiff");

#[test]
fn an_unmerged_path_shows_as_git_shows_it() -> Result<()> {
    let repo = conflicted_repo()?;
    let combined = git_display(&repo, &["--", "a.txt"])?;
    assert!(combined.starts_with("diff --cc a.txt"), "{combined}");
    let output = run(&repo, SEMDIFF, &["--color=never"], None)?;
    assert!(output.contains(&combined), "{output}");
    assert!(
        output.contains("b.txt") && output.contains("two"),
        "{output}"
    );

    let staged = run(&repo, SEMDIFF, &["--color=never", "--staged"], None)?;
    assert!(staged.contains("* Unmerged path a.txt"), "{staged}");
    Ok(())
}

#[test]
fn json_lists_unmerged_paths() -> Result<()> {
    let repo = conflicted_repo()?;
    let report: serde_json::Value = serde_json::from_str(&run(&repo, SEMDIFF, &["--json"], None)?)?;
    assert_eq!(report["unmerged"], serde_json::json!(["a.txt"]));
    Ok(())
}

#[test]
fn an_external_call_for_an_unmerged_path_prints_what_git_would() -> Result<()> {
    let repo = conflicted_repo()?;
    let expected = git_display(&repo, &["--cached"])?;
    let output = run(
        &repo,
        "git",
        &["--no-pager", "diff", "--cached"],
        Some(&format!("{SEMDIFF} --color=never")),
    )?;
    assert_eq!(output, expected);
    Ok(())
}

#[test]
fn the_pager_passes_a_combined_diff_through() -> Result<()> {
    let repo = conflicted_repo()?;
    let combined = git_display(&repo, &["--", "a.txt"])?;
    let mut child = cli::isolated(SEMDIFF, repo.path())
        .args(["--pager", "--color=never"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()?;
    std::io::Write::write_all(
        &mut child.stdin.take().context("stdin")?,
        combined.as_bytes(),
    )?;
    let output = child.wait_with_output()?;
    assert_eq!(String::from_utf8(output.stdout)?, combined);
    Ok(())
}

#[test]
fn a_reader_that_stops_early_is_not_an_error() -> Result<()> {
    let directory = TempDir::new()?;
    let old_file = directory.path().join("old");
    let new_file = directory.path().join("new");
    let lines: String = (0..50_000).map(|line| format!("line {line}\n")).collect();
    std::fs::write(&old_file, "")?;
    std::fs::write(&new_file, lines)?;
    let mut child = cli::isolated(SEMDIFF, directory.path())
        .args(["--color=never", "a.txt"])
        .arg(&old_file)
        .args([".", "."])
        .arg(&new_file)
        .args([ZERO, "100644"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    drop(child.stdout.take());
    let output = child.wait_with_output()?;
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    Ok(())
}

/// A repo with `attributes` as its `.gitattributes` and each of `files`
/// (path, old text, new text) committed with its old text, then rewritten.
#[cfg(any(feature = "lang-json", feature = "lang-yaml"))]
fn attributed_repo(attributes: &str, files: &[(&str, &str, &str)]) -> Result<TempDir> {
    let directory = TempDir::new()?;
    let git = |args: &[&str]| git(directory.path(), args);
    git(&["init", "-q", "-b", "main"])?;
    std::fs::write(directory.path().join(".gitattributes"), attributes)?;
    for (path, old, _) in files {
        let path = directory.path().join(path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, old)?;
    }
    git(&["add", "."])?;
    git(&["commit", "-qm", "base"])?;
    for (path, _, new) in files {
        std::fs::write(directory.path().join(path), new)?;
    }
    Ok(directory)
}

#[cfg(feature = "lang-json")]
const JSON_OLD: &str = "{\n  \"a\": 1\n}\n";
#[cfg(feature = "lang-json")]
const JSON_NEW: &str = "{\n  \"a\": 2\n}\n";

#[cfg(feature = "lang-json")]
#[test]
fn the_semdiff_attribute_picks_the_language() -> Result<()> {
    let repo = attributed_repo("*.txt semdiff=json\n", &[("a.txt", JSON_OLD, JSON_NEW)])?;
    let output = run(&repo, SEMDIFF, &["--color=never"], None)?;
    assert!(output.starts_with("a.txt · JSON"), "{output}");
    let external = run(
        &repo,
        "git",
        &["--no-pager", "diff"],
        Some(&format!("{SEMDIFF} --color=never")),
    )?;
    assert!(external.starts_with("a.txt · JSON"), "{external}");
    Ok(())
}

#[cfg(feature = "lang-json")]
#[test]
fn stdin_contents_take_the_attributes_of_the_current_repository() -> Result<()> {
    let repo = attributed_repo("*.txt semdiff=json\n", &[])?;
    let below = repo.path().join("below");
    std::fs::create_dir(&below)?;
    let mut child = cli::isolated(SEMDIFF, &below)
        .args(["--stdin", "--color=never"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()?;
    std::io::Write::write_all(
        &mut child.stdin.take().context("stdin")?,
        serde_json::json!({"path": "a.txt", "old": JSON_OLD, "new": JSON_NEW})
            .to_string()
            .as_bytes(),
    )?;
    let output = String::from_utf8(child.wait_with_output()?.stdout)?;
    assert!(output.starts_with("a.txt · JSON"), "{output}");
    Ok(())
}

#[cfg(feature = "lang-yaml")]
#[test]
fn linguist_language_picks_the_language_by_its_label() -> Result<()> {
    let repo = attributed_repo(
        "*.conf linguist-language=yaml\n",
        &[("a.conf", "a: 1\n", "a: 2\n")],
    )?;
    let output = run(&repo, SEMDIFF, &["--color=never"], None)?;
    assert!(output.starts_with("a.conf · YAML"), "{output}");
    Ok(())
}

#[cfg(all(feature = "lang-json", feature = "lang-yaml"))]
#[test]
fn the_semdiff_attribute_wins_over_linguist_language() -> Result<()> {
    let repo = attributed_repo(
        "*.txt linguist-language=YAML semdiff=json\n",
        &[("a.txt", JSON_OLD, JSON_NEW)],
    )?;
    let output = run(&repo, SEMDIFF, &["--color=never"], None)?;
    assert!(output.starts_with("a.txt · JSON"), "{output}");
    Ok(())
}

#[cfg(all(feature = "lang-json", feature = "lang-yaml"))]
#[test]
fn an_unset_semdiff_attribute_keeps_the_extension() -> Result<()> {
    let repo = attributed_repo(
        "*.json linguist-language=YAML -semdiff\n",
        &[("a.json", JSON_OLD, JSON_NEW)],
    )?;
    let output = run(&repo, SEMDIFF, &["--color=never"], None)?;
    assert!(output.starts_with("a.json · JSON"), "{output}");
    Ok(())
}

#[cfg(feature = "lang-json")]
#[test]
fn an_unknown_semdiff_language_is_reported_once_and_keeps_the_extension() -> Result<()> {
    let repo = attributed_repo(
        "*.json semdiff=nope\n*.qml linguist-language=QML\n",
        &[
            ("a.json", JSON_OLD, JSON_NEW),
            ("b.json", JSON_OLD, JSON_NEW),
            ("c.qml", "a\n", "b\n"),
        ],
    )?;
    let output = cli::isolated(SEMDIFF, repo.path())
        .arg("--color=never")
        .output()?;
    let stdout = String::from_utf8(output.stdout)?;
    let stderr = String::from_utf8(output.stderr)?;
    assert!(output.status.success(), "{stderr}");
    assert!(
        stdout.contains("a.json · JSON") && stdout.contains("b.json · JSON"),
        "{stdout}"
    );
    assert!(stdout.contains("c.qml · line diff"), "{stdout}");
    assert_eq!(
        stderr,
        "semdiff: unknown language in .gitattributes: `semdiff=nope`\n"
    );
    Ok(())
}

#[cfg(feature = "lang-json")]
#[test]
fn attributes_apply_from_nested_files_macros_and_info() -> Result<()> {
    let repo = attributed_repo(
        "[attr]as-json semdiff=json\n*.json5 semdiff=json\n",
        &[
            (
                "nested/.gitattributes",
                "*.txt semdiff=json\n",
                "*.txt semdiff=json\n",
            ),
            ("nested/a.txt", JSON_OLD, JSON_NEW),
            ("macro/.gitattributes", "*.txt as-json\n", "*.txt as-json\n"),
            ("macro/b.txt", JSON_OLD, JSON_NEW),
            ("c.info", JSON_OLD, JSON_NEW),
            ("d.txt", JSON_OLD, JSON_NEW),
            ("deep/e.json5", JSON_OLD, JSON_NEW),
        ],
    )?;
    std::fs::write(
        repo.path().join(".git/info/attributes"),
        "*.info linguist-language=JSON\n",
    )?;
    let output = run(&repo, SEMDIFF, &["--color=never"], None)?;
    for header in [
        "nested/a.txt · JSON",
        "macro/b.txt · JSON",
        "c.info · JSON",
        "d.txt · line diff",
        "deep/e.json5 · JSON",
    ] {
        assert!(output.contains(header), "{header}: {output}");
    }
    Ok(())
}

#[cfg(all(feature = "lang-typescript", feature = "lang-yaml"))]
#[test]
fn the_consumer_scan_reads_a_file_in_its_attribute_language() -> Result<()> {
    let source = "export function formatPrice() {}\n";
    let repo = attributed_repo(
        "*.conf semdiff=yaml\n",
        &[
            ("a.ts", source, source),
            (
                "handlers.conf",
                "handler: formatPrice\n",
                "handler: formatPrice\n",
            ),
        ],
    )?;
    let report: serde_json::Value = serde_json::from_str(&run(
        &repo,
        SEMDIFF,
        &[
            "impact",
            "--entity",
            "a.ts::function::formatPrice",
            "--json",
        ],
        None,
    )?)?;
    assert_eq!(
        report["possibleCallers"][0]["sites"][0]["kind"], "string_key",
        "{report}"
    );
    Ok(())
}

#[test]
fn stage_takes_staged_and_reverse_only_together() -> Result<()> {
    let directory = TempDir::new()?;
    for flag in ["--staged", "--reverse"] {
        let output = cli::isolated(SEMDIFF, directory.path())
            .args(["stage", "--entity", "a.ts::function::f", flag, "--", "a.ts"])
            .output()?;
        let error = String::from_utf8(output.stderr)?;
        assert!(!output.status.success(), "{flag}");
        assert!(
            error.contains("--staged and --reverse together"),
            "{flag}: {error}"
        );
    }
    Ok(())
}
