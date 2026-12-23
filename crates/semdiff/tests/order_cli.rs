//! `semdiff --order=dependency`.
#![cfg(all(feature = "lang-typescript", feature = "lang-markdown"))]

use std::path::Path;

use anyhow::{Context, Result};

#[path = "../../semdiff-core/tests/support/harness.rs"]
mod harness;
use harness::{TestRepo, git, git_with_input};

#[path = "support/cli.rs"]
mod cli;

fn semdiff(repo: &Path, arguments: &[&str]) -> Result<String> {
    let output = cli::isolated(env!("CARGO_BIN_EXE_semdiff"), repo)
        .args(arguments)
        .output()?;
    cli::stdout_of(output)
}

fn paths(repo: &Path, arguments: &[&str]) -> Result<Vec<String>> {
    let report: serde_json::Value =
        serde_json::from_str(&semdiff(repo, &[arguments, &["--json"]].concat())?)?;
    report["files"]
        .as_array()
        .context("files")?
        .iter()
        .map(|file| Ok(file["path"].as_str().context("path")?.to_owned()))
        .collect()
}

/// The files of `layered`, where `N` changes.
const FILES: [(&str, &str); 9] = [
    ("README.md", "# Shop N\n"),
    (
        "app/main.ts",
        "import { price } from \"../lib/money\";\nimport { help } from \"../lib/helper\";\nimport { label } from \"../lib/label\";\nexport function main() { return price() + help() + label() + N; }\n",
    ),
    (
        "lib/basket.ts",
        "import { cart } from \"./cart\";\nexport function basket() { return cart() + N; }\n",
    ),
    (
        "lib/cart.ts",
        "import { basket } from \"./basket\";\nexport function cart() { return basket() + N; }\n",
    ),
    (
        "lib/money.spec.ts",
        "import { price } from \"./money\";\ntest(\"price\", () => { expect(price()).toBe(N); });\n",
    ),
    (
        "lib/money.ts",
        "import { zone } from \"./zone\";\nexport function price() { return zone() + N; }\n",
    ),
    ("lib/tag.ts", "export function tag() { return N; }\n"),
    ("lib/zone.ts", "export function zone() { return N; }\n"),
    ("pnpm-lock.yaml", "version: N\n"),
];

/// `zone` is used by `money`, which `app` and a test use. `app` uses `tag`
/// through `label`, which doesn't change. Only the formatting of `helper`
/// changes, and `cart` and `basket` use each other.
fn layered() -> Result<TestRepo> {
    let repo = TestRepo::new()?;
    for directory in ["app", "lib"] {
        std::fs::create_dir(repo.path().join(directory))?;
    }
    std::fs::write(
        repo.path().join("lib/label.ts"),
        "import { tag } from \"./tag\";\nexport function label() { return tag(); }\n",
    )?;
    for (number, helper) in [
        ("1", "export function help() { return 0; }\n"),
        ("2", "export function help() {\n  return 0;\n}\n"),
    ] {
        for (path, text) in FILES {
            std::fs::write(repo.path().join(path), text.replace('N', number))?;
        }
        std::fs::write(repo.path().join("lib/helper.ts"), helper)?;
        repo.commit(number)?;
    }
    Ok(repo)
}

const BY_PATH: [&str; 10] = [
    "README.md",
    "app/main.ts",
    "lib/basket.ts",
    "lib/cart.ts",
    "lib/helper.ts",
    "lib/money.spec.ts",
    "lib/money.ts",
    "lib/tag.ts",
    "lib/zone.ts",
    "pnpm-lock.yaml",
];

const BY_DEPENDENCY: [&str; 10] = [
    "lib/zone.ts",
    "lib/basket.ts",
    "lib/cart.ts",
    "lib/money.ts",
    "lib/tag.ts",
    "app/main.ts",
    "lib/helper.ts",
    "lib/money.spec.ts",
    "README.md",
    "pnpm-lock.yaml",
];

#[test]
fn files_that_others_use_come_first() -> Result<()> {
    let repo = layered()?;
    let range = "HEAD~1..HEAD";
    assert_eq!(paths(repo.path(), &[range])?, BY_PATH);
    let ordered = ["--order=dependency", range];
    assert_eq!(paths(repo.path(), &ordered)?, BY_DEPENDENCY);

    git(repo.path(), &["branch", "new"])?;
    git(repo.path(), &["checkout", "--quiet", "-b", "old", "HEAD~1"])?;
    assert_eq!(
        paths(repo.path(), &["--order=dependency", "old..new"])?,
        BY_DEPENDENCY
    );
    Ok(())
}

/// `docs/reading-a-diff.md` shows this fixture.
#[test]
fn the_example_in_the_docs_starts_at_the_used_code() -> Result<()> {
    let repo = TestRepo::with_changes("dependency_order", false)?;
    assert_eq!(
        paths(repo.path(), &["--order=dependency", "HEAD"])?,
        [
            "src/money.ts",
            "src/cart.ts",
            "src/app.ts",
            "src/cart.test.ts",
            "README.md",
        ]
    );
    Ok(())
}

#[test]
fn the_rendered_diff_has_the_order_and_the_config_sets_it() -> Result<()> {
    let repo = layered()?;
    let config = repo.path().join(".git/config.toml");
    std::fs::write(&config, "order = \"dependency\"\n")?;
    let config = config.to_str().context("a UTF-8 path")?;
    let range = "HEAD~1..HEAD";
    let by_flag = semdiff(repo.path(), &["--color=never", "--order=dependency", range])?;
    let by_config = semdiff(repo.path(), &["--color=never", "--config", config, range])?;
    assert_eq!(by_flag, by_config);
    let at = |path: &str| by_flag.find(path).with_context(|| path.to_owned());
    assert!(at("lib/zone.ts")? < at("lib/money.ts")?);
    assert!(at("lib/money.ts")? < at("app/main.ts")?);

    let by_path = ["--config", config, "--order=path", range];
    assert_eq!(paths(repo.path(), &by_path)?, BY_PATH);
    Ok(())
}

#[test]
fn conflicts_come_before_files_in_dependency_order() -> Result<()> {
    let repo = layered()?;
    let mut conflict = String::new();
    for (stage, text) in [(2, "ours\n"), (3, "theirs\n")] {
        let id = git_with_input(repo.path(), &["hash-object", "-w", "--stdin"], text)?;
        conflict += &format!("100644 {} {stage}\tzebra.txt\n", id.trim());
    }
    git_with_input(repo.path(), &["update-index", "--index-info"], &conflict)?;
    std::fs::write(repo.path().join("zebra.txt"), "both\n")?;
    std::fs::write(
        repo.path().join("lib/zone.ts"),
        "export function zone() { return 3; }\n",
    )?;

    for (order, conflict_first) in [("path", false), ("dependency", true)] {
        let order_flag = format!("--order={order}");
        let output = semdiff(repo.path(), &["--color=never", &order_flag])?;
        let conflict = output.find("zebra.txt").context("the conflict")?;
        let changed = output.find("lib/zone.ts").context("the change")?;
        assert_eq!(conflict < changed, conflict_first, "{order}: {output}");
    }
    Ok(())
}

#[test]
fn a_diff_on_stdin_keeps_its_order() -> Result<()> {
    let repo = layered()?;
    for flag in ["--pager", "--stdin"] {
        let error = semdiff(repo.path(), &[flag, "--order=dependency"])
            .err()
            .with_context(|| format!("{flag} took an order"))?;
        assert!(error.to_string().contains("cannot be used with"), "{error}");
    }
    Ok(())
}
