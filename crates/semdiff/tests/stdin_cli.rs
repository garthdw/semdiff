use std::io::Write;
use std::process::{Output, Stdio};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use tempfile::TempDir;

#[path = "support/cli.rs"]
mod cli;

/// Runs `semdiff --stdin` with `flags` and `input` on stdin, outside any
/// repository.
fn semdiff_stdin(flags: &[&str], input: &str) -> Result<Output> {
    let directory = TempDir::new()?;
    let mut child = cli::isolated(env!("CARGO_BIN_EXE_semdiff"), directory.path())
        .arg("--stdin")
        .args(flags)
        .env_remove("GIT_DIFF_PATH_COUNTER")
        .env("GIT_CEILING_DIRECTORIES", directory.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let written = child
        .stdin
        .take()
        .context("stdin")?
        .write_all(input.as_bytes());
    // A run that refuses its flags exits without reading the input; what it
    // printed says why.
    if let Err(error) = written
        && error.kind() != std::io::ErrorKind::BrokenPipe
    {
        return Err(error.into());
    }
    Ok(child.wait_with_output()?)
}

fn rendered(flags: &[&str], input: &Value) -> Result<String> {
    let output = semdiff_stdin(flags, &input.to_string())?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

fn failure(flags: &[&str], input: &str) -> Result<String> {
    let output = semdiff_stdin(flags, input)?;
    ensure!(
        output.status.code() == Some(1),
        "expected exit 1, got {:?}: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout)
    );
    Ok(String::from_utf8(output.stderr)?)
}

#[cfg(feature = "lang-typescript")]
#[test]
fn an_edit_renders_by_entity() -> Result<()> {
    let output = rendered(
        &["--color=never"],
        &json!({
            "path": "src/price.ts",
            "old": "export function price(cents: number): string {\n  return \"$\" + cents;\n}\n",
            "new": "export function price(cents: number, currency = \"$\"): string {\n  return currency + cents;\n}\n",
        }),
    )?;
    assert!(
        output.starts_with("src/price.ts · TypeScript · 1 entity"),
        "{output}"
    );
    assert!(output.contains("── L1–3"), "{output}");
    assert!(output.contains("{+currency+}"), "{output}");
    Ok(())
}

#[cfg(feature = "lang-typescript")]
#[test]
fn render_flags_apply() -> Result<()> {
    let input = json!({
        "path": "a.ts",
        "old": "export const a = 1;\n",
        "new": "export const a = 2;\n",
    });
    assert!(rendered(&["--color=always"], &input)?.contains('\x1b'));
    assert!(!rendered(&["--color=never"], &input)?.contains('\x1b'));
    let output = rendered(&["--color=never", "--no-header"], &input)?;
    assert!(output.starts_with("── L1"), "{output}");
    Ok(())
}

#[cfg(feature = "lang-typescript")]
#[test]
fn a_null_old_side_is_a_created_file() -> Result<()> {
    let output = rendered(
        &["--color=never"],
        &json!({"path": "new.ts", "old": null, "new": "export function hello() {}\n"}),
    )?;
    assert_eq!(
        output,
        "new.ts · TypeScript · new file\n\n+ export function hello() {}\n"
    );
    Ok(())
}

#[test]
fn an_unsupported_extension_falls_back_to_a_line_diff() -> Result<()> {
    let output = rendered(
        &["--color=never"],
        &json!({"path": "notes.txt", "old": "one\n", "new": "two\n"}),
    )?;
    assert_eq!(output, "notes.txt · line diff\n\n- one\n+ two\n");
    Ok(())
}

#[test]
fn it_cannot_be_combined_with_another_input() -> Result<()> {
    let input = r#"{"path": "a.txt", "old": "one\n", "new": "two\n"}"#;
    for flags in [
        &["--json"][..],
        &["--pager"],
        &["--staged"],
        &["main..HEAD"],
        &["--", "src/"],
        &["a.txt", "/dev/null", ".", ".", "/dev/null", ".", "."],
    ] {
        let error = failure(flags, input)?;
        assert!(
            error.contains("--stdin cannot be combined with"),
            "{flags:?}: {error}"
        );
    }
    Ok(())
}

/// More than a pipe holds, so the write fails whenever semdiff exits
/// without reading it.
#[test]
fn a_refusal_need_not_read_the_input() -> Result<()> {
    let input = json!({"path": "a.txt", "old": "one\n".repeat(100_000), "new": "two\n"});
    let error = failure(&["--json"], &input.to_string())?;
    ensure!(error.contains("--stdin cannot be combined with"), "{error}");
    Ok(())
}

#[test]
fn bad_input_is_an_error() -> Result<()> {
    for (input, message) in [
        ("not json", "expected {\"path\""),
        (
            r#"{"path": "a.txt", "new": "two\n"}"#,
            "missing field `old`",
        ),
        (
            r#"{"path": "a.txt", "old": 1, "new": "two\n"}"#,
            "invalid type",
        ),
        (
            r#"{"path": "a.txt", "old": null, "new": null}"#,
            "old and new cannot both be null",
        ),
    ] {
        let error = failure(&[], input)?;
        assert!(
            error.contains("invalid --stdin input") && error.contains(message),
            "{input}: {error}"
        );
    }
    Ok(())
}

#[test]
fn a_host_that_also_reads_later_versions_gets_the_handshake() -> Result<()> {
    let directory = TempDir::new()?;
    for (versions, handshake) in [("V1", true), ("V1,V2", true), ("V2", false)] {
        let output = cli::isolated(env!("CARGO_BIN_EXE_semdiff"), directory.path())
            .arg("--pager")
            .env("OSC1717", versions)
            .stdin(Stdio::null())
            .output()?;
        assert_eq!(
            output.stdout.starts_with(b"\x1b]1717;1\x07"),
            handshake,
            "{versions}"
        );
    }
    Ok(())
}
