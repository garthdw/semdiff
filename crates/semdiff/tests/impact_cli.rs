//! The `semdiff` binary: `impact` subcommand, and badges backed by the cache.
#![cfg(feature = "lang-typescript")]

use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};

#[path = "../../semdiff-core/tests/support/harness.rs"]
mod harness;
use harness::TestRepo;

#[path = "support/cli.rs"]
mod cli;

/// These tests are about the warm-up, so it runs unless a test turns it off.
fn command(repo: &Path) -> Command {
    let mut command = cli::isolated(env!("CARGO_BIN_EXE_semdiff"), repo);
    command.env_remove("SEMDIFF_NO_WARM");
    command
}

fn semdiff(repo: &Path, args: &[&str]) -> Result<Output> {
    Ok(command(repo).args(args).output()?)
}

#[test]
fn entity_report_is_json() -> Result<()> {
    let repo = TestRepo::unstaged("consumers")?;
    let output = semdiff(
        repo.path(),
        &[
            "impact",
            "--entity",
            "src/cart.ts::function::formatPrice",
            "--json",
        ],
    )?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(report["schemaVersion"], 1);
    assert_eq!(report["dependents"].as_array().map(Vec::len), Some(3));
    Ok(())
}

#[test]
fn render_shows_badges_once_the_cache_is_warm() -> Result<()> {
    let repo = TestRepo::unstaged("consumers")?;
    let render = |repo: &Path| -> Result<String> {
        let output = semdiff(repo, &["--color=never"])?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    };
    assert!(
        !render(repo.path())?.contains('↳'),
        "a cold cache shows no badges"
    );

    // The cold render started a detached warm-up.
    let deadline = Instant::now() + Duration::from_secs(20);
    let warm = loop {
        let rendered = render(repo.path())?;
        if rendered.contains('↳') || Instant::now() > deadline {
            break rendered;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(
        warm.contains("── L1–3  ↳ 3 consumers · 1 test · 1 possible"),
        "{warm}"
    );
    assert!(
        warm.contains("deleted  ↳ ~1 consumer still references it"),
        "{warm}"
    );

    // Editing a source file changes the key: cold again, then warm again.
    let cart = repo.path().join("src/cart.ts");
    let edited = std::fs::read_to_string(&cart)?.replace("quantity = 1", "quantity = 2");
    std::fs::write(&cart, edited)?;
    assert!(!render(repo.path())?.contains('↳'));

    // So does a new untracked file.
    std::fs::write(repo.path().join("src/new.ts"), "export const added = 1;\n")?;
    assert!(!render(repo.path())?.contains('↳'));
    Ok(())
}

#[test]
fn json_output_has_no_badges_and_starts_no_warm_up() -> Result<()> {
    let repo = TestRepo::unstaged("consumers")?;
    let output = semdiff(repo.path(), &["--json"])?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!repo.path().join(".git/semdiff").exists());
    Ok(())
}

#[test]
fn no_warm_renders_without_starting_a_warm_up() -> Result<()> {
    let repo = TestRepo::unstaged("consumers")?;
    let output = command(repo.path())
        .arg("--color=never")
        .env("SEMDIFF_NO_WARM", "1")
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // A started warm-up creates the cache directory well within this.
    std::thread::sleep(Duration::from_secs(1));
    assert!(!repo.path().join(".git/semdiff").exists());
    Ok(())
}

#[test]
fn the_cache_key_covers_the_enabled_languages() -> Result<()> {
    let repo = TestRepo::unstaged("consumers")?;
    let config = repo.path().join(".git/semdiff-test.toml");
    std::fs::write(&config, "[languages]\ntypescript = false\n")?;
    let warm = |config: Option<&Path>| -> Result<()> {
        let mut warm_up = command(repo.path());
        warm_up.args(["impact", "--warm"]);
        if let Some(config) = config {
            warm_up.env("SEMDIFF_CONFIG", config);
        }
        let output = warm_up.output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    };
    warm(None)?;
    warm(Some(&config))?;
    let cached = std::fs::read_dir(repo.path().join(".git/semdiff"))?
        .filter(|entry| {
            entry
                .as_ref()
                .is_ok_and(|entry| entry.file_name().to_string_lossy().starts_with("impact-"))
        })
        .count();
    assert_eq!(cached, 2);
    Ok(())
}

#[test]
fn a_cache_that_cannot_be_written_is_reported_once() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let repo = TestRepo::unstaged("consumers")?;
    let store = repo.path().join(".git/semdiff");
    std::fs::create_dir(&store)?;
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o555))?;
    let output = semdiff(
        repo.path(),
        &[
            "impact",
            "--entity",
            "src/cart.ts::function::formatPrice",
            "--json",
        ],
    );
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o755))?;
    let output = output?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8(output.stderr)?;
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(
        stderr.contains("cannot write the analysis cache"),
        "{stderr}"
    );
    Ok(())
}

#[test]
fn concurrent_processes_share_the_analysis_cache() -> Result<()> {
    let repo = TestRepo::unstaged("consumers")?;
    let args = [
        "impact",
        "--entity",
        "src/cart.ts::function::formatPrice",
        "--json",
    ];
    let expected = semdiff(repo.path(), &args)?;
    std::fs::remove_dir_all(repo.path().join(".git/semdiff"))?;
    let children = (0..6)
        .map(|_| {
            command(repo.path())
                .args(args)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
        })
        .collect::<std::io::Result<Vec<_>>>()?;
    for child in children {
        let output = child.wait_with_output()?;
        ensure!(
            output.status.success() && output.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, expected.stdout);
    }
    let warm = semdiff(repo.path(), &args)?;
    ensure!(
        warm.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&warm.stderr)
    );
    assert_eq!(warm.stdout, expected.stdout);
    Ok(())
}
