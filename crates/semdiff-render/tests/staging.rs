//! `semdiff entities` / `semdiff patch` against real `git apply --cached`.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use semdiff_core::StageDirection::{Stage, Unstage};
use semdiff_core::{
    DiffSource, EntitiesReport, PatchRequest, Report, StageDirection, StageReport, StagedPatch,
    StagingWarning, diff_contents, patch_contents, staging_contents,
};
use semdiff_render::{ExternalDiff, RenderOptions, render, render_patch_stream};
use semdiff_test_support::{
    Applied, FixtureFile, TestRepo, apply_exactly, copy_tree, ensure_applies, every_language,
    fixture, fixture_files, git, git_with_input, strip_colors,
};
use tempfile::TempDir;

fn diff(repo: &Path, source: &DiffSource, paths: &[String]) -> Result<Report> {
    semdiff_core::diff(&every_language(), repo, source, paths)
}

fn entities(repo: &Path, staged: bool, paths: &[String]) -> Result<EntitiesReport> {
    semdiff_core::entities(&every_language(), repo, staged, paths)
}

fn patch(
    repo: &Path,
    staged: bool,
    request: &PatchRequest,
    paths: &[String],
) -> Result<StagedPatch> {
    semdiff_core::patch(&every_language(), repo, staged, request, paths)
}

fn stage(repo: &Path, request: &PatchRequest, paths: &[String]) -> Result<StageReport> {
    semdiff_core::stage(&every_language(), repo, request, paths)
}

fn changed_paths(repo: &Path) -> Result<Vec<String>> {
    Ok(git(repo, &["diff", "--name-only"])?
        .lines()
        .map(str::to_owned)
        .collect())
}

fn index_entry(repo: &Path, path: &str) -> Result<String> {
    git(repo, &["ls-files", "-s", "--", path])
}

/// A copy of the repository, so a patch can be applied without keeping it.
fn copy_repo(repo: &Path) -> Result<TempDir> {
    let copy = TempDir::new()?;
    copy_tree(repo, copy.path())?;
    Ok(copy)
}

/// The index as git reads it: every entry, and what status makes of them.
fn index_state(repo: &Path) -> Result<String> {
    Ok(git(repo, &["ls-files", "-s"])? + &git(repo, &["status", "--porcelain=v2"])?)
}

/// What an index file holds besides its entries.
#[derive(Debug, PartialEq)]
struct IndexShape {
    version: u32,
    split: bool,
    resolve_undo: bool,
    untracked_cache: bool,
    sparse: bool,
    hashed: bool,
    #[cfg(unix)]
    mode: u32,
}

fn index_shape(repo: &Path) -> Result<IndexShape> {
    let path = repo.join(".git/index");
    let bytes = fs::read(&path)?;
    let index = gix::index::File::at(
        &path,
        gix::hash::Kind::Sha1,
        true,
        gix::index::decode::Options::default(),
    )?;
    Ok(IndexShape {
        version: u32::from_be_bytes(bytes.get(4..8).context("short index")?.try_into()?),
        // gix merges a split index as it reads it, dropping `link`; no path
        // in the fixtures holds the signature.
        split: bytes.windows(4).any(|window| window == b"link"),
        resolve_undo: index.resolve_undo().is_some(),
        untracked_cache: index.untracked().is_some(),
        sparse: index.is_sparse(),
        hashed: !bytes.ends_with(&[0; 20]),
        #[cfg(unix)]
        mode: std::os::unix::fs::PermissionsExt::mode(&fs::metadata(&path)?.permissions()) & 0o777,
    })
}

/// `stage` leaves the index as `git apply --cached` leaves it with `text`,
/// the patch `patch` gives for the same request. Returns the index files
/// each leaves, git's first.
fn ensure_stage_matches_apply(
    repo: &Path,
    request: &PatchRequest,
    paths: &[String],
    text: &str,
) -> Result<(IndexShape, IndexShape)> {
    let applied = copy_repo(repo)?;
    git_with_input(applied.path(), &["apply", "--cached"], text)?;
    let written = copy_repo(repo)?;
    stage(written.path(), request, paths).context("stage")?;
    // `git status` below may write the index, so read the files first.
    let shapes = (index_shape(applied.path())?, index_shape(written.path())?);
    let (expected, actual) = (index_state(applied.path())?, index_state(written.path())?);
    ensure!(
        expected == actual,
        "stage differs from git apply --cached\n{text}\n--- git apply\n{expected}\n--- stage\n{actual}"
    );
    Ok(shapes)
}

fn request(entity: &str, units: &[usize], direction: StageDirection) -> PatchRequest {
    PatchRequest {
        entity: entity.to_owned(),
        units: units.to_vec(),
        direction,
    }
}

fn index_has_syntax_errors(repo: &Path, path: &str) -> Result<bool> {
    let repository = git2::Repository::open(repo)?;
    let entry = repository
        .index()?
        .get_path(Path::new(path), 0)
        .with_context(|| format!("{path} is not in the index"))?;
    let bytes = repository.find_blob(entry.id)?.content().to_vec();
    Ok(diff_contents(&every_language(), None, Some((path.to_owned(), bytes))).parse_errors())
}

/// An entity's `warnings` say that `semdiff patch` refuses it (a syntax
/// error touches it).
fn is_refused(warnings: &[StagingWarning]) -> bool {
    warnings
        .iter()
        .any(|warning| matches!(warning, StagingWarning::Unstageable { .. }))
}

/// The path and id of the first changed entity of the diff of `repo`.
fn first_entity(repo: &Path, source: &DiffSource, paths: &[String]) -> Result<Option<String>> {
    Ok(diff(repo, source, paths)?
        .files
        .iter()
        .find_map(|file| file.entities.first())
        .map(|entity| entity.id.clone()))
}

fn line_checks(old_text: &str, new_text: &str) -> (impl Fn(&str) -> bool, Option<usize>, bool) {
    let sides = [old_text.to_owned(), new_text.to_owned()];
    let longest_blank_run = sides.iter().map(|side| blank_run(side)).max();
    let crlf_only = !sides.iter().any(|side| has_lf_line(side));
    let known = move |line: &str| {
        line.trim().is_empty()
            || sides
                .iter()
                .flat_map(|side| side.lines())
                .any(|known| known.trim_end_matches(',') == line.trim_end_matches(','))
    };
    (known, longest_blank_run, crlf_only)
}

fn blank_run(text: &str) -> usize {
    text.lines()
        .fold((0, 0), |(run, longest), line| {
            let run = if line.trim().is_empty() { run + 1 } else { 0 };
            (run, usize::max(longest, run))
        })
        .1
}

fn has_lf_line(text: &str) -> bool {
    text.replace("\r\n", "").contains('\n')
}

/// Every entity and every change unit of a fixture gives a patch that git
/// accepts, that leaves a parseable index (unless a warning said otherwise),
/// and that unstaging takes away again. Returns how many patches were checked.
fn check_patches(case: &str) -> Result<usize> {
    if let Some(files) = fixture_files(case)? {
        return check_patches_in_memory(case, files);
    }
    check_patches_in_repo(case)
}

fn check_patches_in_memory(case: &str, files: Vec<FixtureFile>) -> Result<usize> {
    let languages = every_language();
    let mut checked = 0;
    let mut batch = Vec::new();
    for fixture_file in files {
        let path = fixture_file.path;
        let old_bytes = fixture_file.old;
        let new_bytes = fixture_file.new;
        let file_change = diff_contents(
            &languages,
            Some((path.clone(), old_bytes.clone())),
            Some((path.clone(), new_bytes.clone())),
        );
        let staging = staging_contents(&file_change);
        let was_parseable =
            !diff_contents(&languages, None, Some((path.clone(), old_bytes.clone())))
                .parse_errors();
        let old_text = String::from_utf8_lossy(&old_bytes).into_owned();
        let new_text = String::from_utf8_lossy(&new_bytes).into_owned();
        let (known, longest_blank_run, crlf_only) = line_checks(&old_text, &new_text);
        let base_arc: Arc<str> = Arc::from(old_text.as_str());

        for entity in staging
            .entities
            .iter()
            .filter(|entity| staging.stageable && !is_refused(&entity.warnings))
        {
            if !entity.units.is_empty() && entity.kind != "module" {
                let all: Vec<usize> = entity.units.iter().map(|unit| unit.index).collect();
                let whole = patch_contents(&file_change, &request(&entity.id, &[], Stage))?.text;
                let units = patch_contents(&file_change, &request(&entity.id, &all, Stage))?.text;
                ensure!(
                    whole == units,
                    "{case}: {}: all its units are not the entity\n{whole}\n{units}",
                    entity.id
                );
            }
        }
        for entity in &staging.entities {
            let refused = !staging.stageable || is_refused(&entity.warnings);
            let mut selections: Vec<Vec<usize>> = vec![Vec::new()];
            selections.extend(entity.units.iter().map(|unit| vec![unit.index]));
            for units in selections {
                let label = format!("{case}: {} {units:?}", entity.id);
                let text = match patch_contents(&file_change, &request(&entity.id, &units, Stage)) {
                    Ok(staged) => staged.text,
                    Err(_) if refused => continue,
                    Err(error) => bail!("{label}: {error:#}"),
                };
                ensure!(!refused, "{label}: a refused entity gave a patch");
                let staged_result = apply_exactly(Some(&old_text), &text)
                    .with_context(|| format!("{label}: apply_exactly\n{text}"))?;
                batch.push(Applied {
                    path: path.clone(),
                    base: Some(Arc::clone(&base_arc)),
                    patch: text.clone(),
                    result: staged_result.clone(),
                });

                let Some(mut current) = staged_result else {
                    bail!("{label}: staging a modified file deleted it\n{text}");
                };
                let predicted = entity.warnings.iter().any(|warning| {
                    matches!(warning, StagingWarning::SyntaxError { unit, .. }
                        if units.is_empty() || *unit == units.first().copied())
                });
                if was_parseable && !predicted {
                    ensure!(
                        !diff_contents(
                            &languages,
                            None,
                            Some((path.clone(), current.as_bytes().to_vec())),
                        )
                        .parse_errors(),
                        "{label}: leaves a syntax error that no warning predicted\n{text}"
                    );
                }
                ensure!(
                    INDENTED_BEFORE_EDIT.contains(&case) || current.lines().all(&known),
                    "{label}: makes a line that is on neither side\n{text}"
                );
                ensure!(
                    Some(blank_run(&current)) <= longest_blank_run,
                    "{label}: makes more blank lines in a row than a side has\n{text}"
                );
                ensure!(
                    !crlf_only || !has_lf_line(&current),
                    "{label}: makes an LF line in a CRLF file\n{text}"
                );

                for _ in 0..30 {
                    let staged_diff = diff_contents(
                        &languages,
                        Some((path.clone(), old_bytes.clone())),
                        Some((path.clone(), current.as_bytes().to_vec())),
                    );
                    let Some(staged_id) =
                        staged_diff.entities.first().map(|entity| entity.id.clone())
                    else {
                        break;
                    };
                    let unstage = patch_contents(&staged_diff, &request(&staged_id, &[], Unstage))
                        .with_context(|| format!("{label}: unstaging"))?
                        .text;
                    let unstage_result = apply_exactly(Some(&current), &unstage)
                        .with_context(|| format!("{label}: unstaging\n{unstage}"))?;
                    batch.push(Applied {
                        path: path.clone(),
                        base: Some(Arc::from(current.as_str())),
                        patch: unstage.clone(),
                        result: unstage_result.clone(),
                    });
                    current = unstage_result.context("unstaging deleted a modified file")?;
                }
                ensure!(
                    current == old_text,
                    "{label}: unstaging did not restore original content"
                );
                checked += 1;
            }
        }
    }
    ensure_applies(&batch)?;
    Ok(checked)
}

fn check_patches_in_repo(case: &str) -> Result<usize> {
    let mut checked = 0;
    let test_repo = TestRepo::unstaged(case)?;
    let repo = test_repo.path();
    for path in changed_paths(repo)? {
        let paths = [path.clone()];
        let before = index_entry(repo, &path)?;
        let was_parseable = before.is_empty() || !index_has_syntax_errors(repo, &path)?;
        let old_text = git(repo, &["show", &format!(":{path}")]).unwrap_or_default();
        let new_text = fs::read_to_string(repo.join(&path)).unwrap_or_default();
        let (known, longest_blank_run, crlf_only) = line_checks(&old_text, &new_text);
        for file in entities(repo, false, &paths)?.files {
            for entity in file
                .entities
                .iter()
                .filter(|entity| file.stageable && !is_refused(&entity.warnings))
            {
                // The end of the file goes with the module entity as a
                // whole, never as a unit.
                if !entity.units.is_empty() && entity.kind != "module" {
                    let all: Vec<usize> = entity.units.iter().map(|unit| unit.index).collect();
                    let whole = patch(repo, false, &request(&entity.id, &[], Stage), &paths)?.text;
                    let units = patch(repo, false, &request(&entity.id, &all, Stage), &paths)?.text;
                    ensure!(
                        whole == units,
                        "{case}: {}: all its units are not the entity\n{whole}\n{units}",
                        entity.id
                    );
                }
            }
            for entity in &file.entities {
                let refused = !file.stageable || is_refused(&entity.warnings);
                let mut selections: Vec<Vec<usize>> = vec![Vec::new()];
                selections.extend(entity.units.iter().map(|unit| vec![unit.index]));
                for units in selections {
                    let label = format!("{case}: {} {units:?}", entity.id);
                    let text = match patch(repo, false, &request(&entity.id, &units, Stage), &paths)
                    {
                        Ok(staged) => staged.text,
                        Err(_) if refused => continue,
                        Err(error) => bail!("{label}: {error:#}"),
                    };
                    ensure!(!refused, "{label}: a refused entity gave a patch");
                    let trial = copy_repo(repo)?;
                    let trial = trial.path();
                    git_with_input(trial, &["apply", "--cached"], &text)
                        .with_context(|| label.clone())?;
                    let predicted = entity.warnings.iter().any(|warning| {
                        matches!(warning, StagingWarning::SyntaxError { unit, .. }
                            if units.is_empty() || *unit == units.first().copied())
                    });
                    let trial_entry = index_entry(trial, &path)?;
                    if was_parseable && !predicted && !trial_entry.is_empty() {
                        ensure!(
                            !index_has_syntax_errors(trial, &path)?,
                            "{label}: leaves a syntax error that no warning predicted\n{text}"
                        );
                    }
                    if !trial_entry.is_empty() {
                        let staged = git(trial, &["show", &format!(":{path}")])?;
                        ensure!(
                            INDENTED_BEFORE_EDIT.contains(&case) || staged.lines().all(&known),
                            "{label}: makes a line that is on neither side\n{text}"
                        );
                        ensure!(
                            Some(blank_run(&staged)) <= longest_blank_run,
                            "{label}: makes more blank lines in a row than a side has\n{text}"
                        );
                        ensure!(
                            !crlf_only || !has_lf_line(&staged),
                            "{label}: makes an LF line in a CRLF file\n{text}"
                        );
                    }

                    // The ids of what is staged can differ from the ones
                    // that were staged (a unit may carry a rename), so
                    // unstage whatever the staged diff lists.
                    for _ in 0..30 {
                        let Some(staged_id) =
                            first_entity(trial, &DiffSource::Staged(None), &paths)?
                        else {
                            break;
                        };
                        let unstage =
                            patch(trial, true, &request(&staged_id, &[], Unstage), &paths)
                                .with_context(|| format!("{label}: unstaging"))?
                                .text;
                        ensure_stage_matches_apply(
                            trial,
                            &request(&staged_id, &[], Unstage),
                            &paths,
                            &unstage,
                        )
                        .with_context(|| format!("{label}: unstaging"))?;
                        git_with_input(trial, &["apply", "--cached"], &unstage)
                            .with_context(|| format!("{label}: unstaging {unstage}"))?;
                    }
                    let after = index_entry(trial, &path)?;
                    // Unstaging a whole new file takes it out of the index
                    // rather than back to an intent-to-add entry.
                    ensure!(
                        after == before || (after.is_empty() && before.contains("e69de29")),
                        "{label}: index is {after:?}, was {before:?}"
                    );
                    checked += 1;
                }
            }
        }
    }
    Ok(checked)
}

/// Staging the entities one at a time ends where `git add` of the file does,
/// unless a syntax error refuses some of them.
fn check_one_by_one(case: &str) -> Result<()> {
    if let Some(files) = fixture_files(case)? {
        let languages = every_language();
        for fixture_file in files {
            let path = fixture_file.path;
            let mut current = String::from_utf8_lossy(&fixture_file.old).into_owned();
            let new_bytes = fixture_file.new;
            let target = String::from_utf8_lossy(&new_bytes).into_owned();
            let mut rounds = 0;
            let mut refused = false;
            loop {
                let file_change = diff_contents(
                    &languages,
                    Some((path.clone(), current.as_bytes().to_vec())),
                    Some((path.clone(), new_bytes.clone())),
                );
                let staging = staging_contents(&file_change);
                if !staging.stageable {
                    break;
                }
                refused = staging
                    .entities
                    .iter()
                    .any(|entity| is_refused(&entity.warnings));
                let Some(id) = staging
                    .entities
                    .iter()
                    .find(|entity| !is_refused(&entity.warnings))
                    .map(|entity| entity.id.clone())
                else {
                    break;
                };
                let text = patch_contents(&file_change, &request(&id, &[], Stage))
                    .with_context(|| format!("{case}: {id}"))?
                    .text;
                current = apply_exactly(Some(&current), &text)
                    .with_context(|| format!("{case}: {id}"))?
                    .context("staging a modified file deleted it")?;
                rounds += 1;
                ensure!(rounds < 30, "{case}: {path} does not converge");
            }
            if refused {
                continue;
            }
            if rounds == 0 {
                let file_change = diff_contents(
                    &languages,
                    Some((path.clone(), current.as_bytes().to_vec())),
                    Some((path.clone(), new_bytes.clone())),
                );
                ensure!(
                    !staging_contents(&file_change).stageable,
                    "{case}: {path} changed but lists no entity to stage"
                );
                continue;
            }
            ensure!(
                current == target,
                "{case}: {path} differs from staging the file after {rounds} entities"
            );
        }
        return Ok(());
    }
    let test_repo = TestRepo::unstaged(case)?;
    for path in changed_paths(test_repo.path())? {
        let paths = [path.clone()];
        let one_by_one = copy_repo(test_repo.path())?;
        let mut rounds = 0;
        let mut refused = false;
        loop {
            let report = entities(one_by_one.path(), false, &paths)?;
            let Some(file) = report.files.first() else {
                break;
            };
            // Staging part of a file can leave one that cannot be staged by
            // entity any more.
            if !file.stageable {
                break;
            }
            refused = file
                .entities
                .iter()
                .any(|entity| is_refused(&entity.warnings));
            let Some(id) = file
                .entities
                .iter()
                .find(|entity| !is_refused(&entity.warnings))
                .map(|entity| entity.id.clone())
            else {
                break;
            };
            let text = patch(one_by_one.path(), false, &request(&id, &[], Stage), &paths)
                .with_context(|| format!("{case}: {id}"))?
                .text;
            git_with_input(one_by_one.path(), &["apply", "--cached"], &text)
                .with_context(|| format!("{case}: {id}"))?;
            rounds += 1;
            ensure!(rounds < 30, "{case}: {path} does not converge");
        }
        if refused {
            continue;
        }
        if rounds == 0 {
            ensure!(
                !entities(one_by_one.path(), false, &paths)?
                    .files
                    .first()
                    .is_some_and(|file| file.stageable),
                "{case}: {path} changed but lists no entity to stage"
            );
            continue;
        }
        let whole = copy_repo(test_repo.path())?;
        git(whole.path(), &["add", "-A", "--", &path])?;
        ensure!(
            index_entry(one_by_one.path(), &path)? == index_entry(whole.path(), &path)?,
            "{case}: {path} differs from staging the file after {rounds} entities"
        );
    }
    Ok(())
}

/// A rename that is already staged: unstaging its entities renames it back.
#[test]
fn unstaging_every_entity_of_a_staged_rename_restores_head() -> Result<()> {
    let test_repo = TestRepo::with_changes("file_rename", true)?;
    let repo = test_repo.path();
    let paths = ["src/old_name.ts".to_owned(), "src/new_name.ts".to_owned()];
    let report = entities(repo, true, &paths)?;
    let file = report.files.first().context("no file")?;
    ensure!(
        file.old_path.as_deref() == Some("src/old_name.ts"),
        "not a rename"
    );
    for entity in &file.entities {
        let text = patch(repo, true, &request(&entity.id, &[], Unstage), &paths)?.text;
        ensure!(text.contains("rename from src/new_name.ts"), "{text}");
        git_with_input(repo, &["apply", "--cached"], &text)?;
    }
    git(repo, &["diff", "--cached", "--quiet"])?;
    Ok(())
}

/// What git calls an external diff with for the one file that `arguments` list,
/// its sides written inside `.git`.
fn external_diff(repo: &Path, arguments: &[&str]) -> Result<ExternalDiff> {
    let raw = git(repo, &[arguments, &["--raw", "--no-abbrev"]].concat())?;
    let (sides, path) = raw.trim_end().split_once('\t').context("no path")?;
    let [old_mode, new_mode, old_id, new_id, _] = sides.split(' ').collect::<Vec<_>>()[..] else {
        bail!("not a raw diff: {raw}");
    };
    let old_file = repo.join(".git/old-side");
    fs::write(&old_file, git(repo, &["cat-file", "blob", old_id])?)?;
    let new_file = if new_id.bytes().all(|digit| digit == b'0') {
        repo.join(path)
    } else {
        let file = repo.join(".git/new-side");
        fs::write(&file, git(repo, &["cat-file", "blob", new_id])?)?;
        file
    };
    let (old_file, new_file) = (old_file.to_string_lossy(), new_file.to_string_lossy());
    let call = [
        path,
        &old_file,
        old_id,
        old_mode.trim_start_matches(':'),
        &new_file,
        new_id,
        new_mode,
    ];
    ExternalDiff::parse(&call.map(str::to_owned)).context("not an external diff")
}

/// Which of several siblings moved is as `HEAD` and the working tree tell it,
/// also once some of the file is staged, and git's pager and external diff say
/// the same.
#[test]
fn staging_an_entity_leaves_the_others_as_they_were() -> Result<()> {
    for case in [
        "class_members_reversed",
        "functions_reversed_and_one_filled",
    ] {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/replay")
            .join(case);
        let (old, new) = (
            fs::read_to_string(fixture.join("old.ts"))?,
            fs::read_to_string(fixture.join("new.ts"))?,
        );
        let changed_repo = || converting_repo(&[], "", &old, &new);
        let ids = |repo: &Path, staged: bool| -> Result<Vec<String>> {
            Ok(entities(repo, staged, &[])?
                .files
                .into_iter()
                .flat_map(|file| file.entities)
                .map(|entity| entity.id)
                .collect())
        };
        let all = ids(changed_repo()?.path(), false)?;
        ensure!(all.len() > 1, "{case} lists {all:?}");
        for id in &all {
            let test_repo = changed_repo()?;
            let repo = test_repo.path();
            stage(repo, &request(id, &[], Stage), &[])?;
            let others: Vec<_> = all.iter().filter(|other| *other != id).cloned().collect();
            for (staged, arguments, source, expected) in [
                (false, &["diff"][..], DiffSource::WorkingTreeVsIndex, others),
                (
                    true,
                    &["diff", "--cached"],
                    DiffSource::Staged(None),
                    vec![id.clone()],
                ),
            ] {
                let listed = ids(repo, staged)?;
                ensure!(
                    listed == expected,
                    "{case}, {id} staged: {arguments:?} lists {listed:?}, not {expected:?}"
                );
                let options = RenderOptions::default();
                let direct = render(&diff(repo, &source, &[])?, &options);
                let paged =
                    render_patch_stream(&every_language(), repo, &git(repo, arguments)?, &options);
                ensure!(
                    paged == direct,
                    "{case}, {id} staged: {arguments:?}\n--- pager\n{paged}\n--- direct\n{direct}"
                );
                let external =
                    external_diff(repo, arguments)?.render(&every_language(), repo, &options)?;
                ensure!(
                    external == direct,
                    "{case}, {id} staged: {arguments:?}\n--- external diff\n{external}\n--- direct\n{direct}"
                );
            }
        }
    }
    Ok(())
}

/// Paths git quotes still give a patch git accepts.
#[test]
fn patches_for_paths_with_spaces_and_unicode_apply() -> Result<()> {
    for name in ["src/sp ace.ts", "src/caf\u{e9}.ts"] {
        let test_repo = TestRepo::new()?;
        let repo = test_repo.path();
        fs::create_dir_all(repo.join("src"))?;
        fs::write(
            repo.join(name),
            "export function f(): number {\n  return 1;\n}\n",
        )?;
        test_repo.commit("before")?;
        fs::write(
            repo.join(name),
            "export function f(): number {\n  return 2;\n}\n",
        )?;
        let id = format!("{name}::function::f");
        let text = patch(repo, false, &request(&id, &[], Stage), &[name.to_owned()])?.text;
        git_with_input(repo, &["apply", "--cached"], &text).with_context(|| text.clone())?;
        git(repo, &["diff", "--quiet"])?;
    }
    Ok(())
}

/// All of an entity's units together are the entity.
#[test]
fn every_unit_of_an_entity_together_stages_the_entity() -> Result<()> {
    let test_repo = TestRepo::unstaged("cart")?;
    let repo = test_repo.path();
    let paths = ["src/cart.ts".to_owned()];
    for (id, all) in [
        ("src/cart.ts::class::Cart::addItem", vec![1, 2, 3, 4]),
        ("src/cart.ts::function::formatPrice", vec![1, 2]),
    ] {
        let whole = patch(repo, false, &request(id, &[], Stage), &paths)?.text;
        let units = patch(repo, false, &request(id, &all, Stage), &paths)?.text;
        ensure!(whole == units, "{id}");
    }
    Ok(())
}

/// git may show an added blank line below the block that staging adds it
/// above.
#[test]
fn each_blank_row_names_what_stages_it() -> Result<()> {
    let cases: &[(&str, &str)] = &[
        ("blank_lines_beside_units", "src/checkout.ts"),
        ("extract_argument", "src/panel.ts"),
        ("extract_argument_beside_edit", "src/panel.ts"),
        ("extract_last_argument", "src/panel.ts"),
        ("rust_blank_lines_beside_members", "src/checkout.rs"),
    ];
    for &(case, path) in cases {
        let test_repo = TestRepo::unstaged(case)?;
        let repo = test_repo.path();
        let paths = [path.to_owned()];
        let rendered = render(
            &diff(repo, &DiffSource::WorkingTreeVsIndex, &paths)?,
            &RenderOptions {
                osc1717: true,
                ..RenderOptions::default()
            },
        );
        let blank_rows = |id: &str, unit: &str, marker: char| {
            let stage = format!("\x1b]1717;1;s;{unit};{id};{path}\x07");
            rendered
                .lines()
                .filter(|row| row.contains(&stage))
                .map(|row| strip_colors(row.rsplit('\x07').next().unwrap_or_default()))
                .filter(|row| row.trim_end().ends_with(marker))
                .count()
        };
        let report = entities(repo, false, &paths)?;
        let file = report.files.first().context("no file")?;
        for entity in &file.entities {
            // An entity without units is staged as a whole.
            let selections = if entity.units.is_empty() {
                vec![None]
            } else {
                entity.units.iter().map(|unit| Some(unit.index)).collect()
            };
            for unit in selections {
                let units: Vec<usize> = unit.into_iter().collect();
                let text = patch(repo, false, &request(&entity.id, &units, Stage), &paths)?.text;
                let label = unit.map_or_default(|unit| unit.to_string());
                for marker in ['+', '-'] {
                    let staged = text
                        .lines()
                        .filter(|line| {
                            line.strip_prefix(marker)
                                .is_some_and(|line| line.trim().is_empty())
                        })
                        .count();
                    let shown = blank_rows(&entity.id, &label, marker);
                    ensure!(
                        shown == staged,
                        "{} unit {unit:?}: {shown} blank {marker} rows, {staged} staged\n{rendered}",
                        entity.id
                    );
                }
            }
            if !entity.units.is_empty() {
                for marker in ['+', '-'] {
                    let unlabelled = blank_rows(&entity.id, "", marker);
                    ensure!(unlabelled == 0, "{}: {rendered}", entity.id);
                }
            }
        }
    }
    Ok(())
}

/// Whitespace between unchanged entities is the module entity's to stage.
#[test]
fn whitespace_between_entities_stages_with_the_module() -> Result<()> {
    let test_repo = TestRepo::unstaged("orphan_whitespace")?;
    let repo = test_repo.path();
    let paths = ["src/shapes.ts".to_owned()];
    let report = entities(repo, false, &paths)?;
    let file = report.files.first().context("no file")?;
    let [module] = file.entities.as_slice() else {
        bail!("expected only the module entity");
    };
    ensure!(module.id == "src/shapes.ts::module::imports");
    ensure!(module.units.len() == 3, "{:?}", module.units);
    let text = patch(repo, false, &request(&module.id, &[], Stage), &paths)?.text;
    git_with_input(repo, &["apply", "--cached"], &text)?;
    git(repo, &["diff", "--quiet"])?;
    Ok(())
}

/// A carriage return or trailing spaces gained at the end of an unchanged
/// entity's line is a module unit on that line, which stages it.
#[test]
fn a_changed_line_end_after_an_entity_stages_with_the_module() -> Result<()> {
    for edited in ["let a = 1;\r\nlet b = 2;\n", "let a = 1;  \nlet b = 2;\n"] {
        let test_repo = TestRepo::new()?;
        let repo = test_repo.path();
        fs::write(repo.join("a.ts"), "let a = 1;\nlet b = 2;\n")?;
        test_repo.commit("before")?;
        fs::write(repo.join("a.ts"), edited)?;
        let paths = ["a.ts".to_owned()];
        let report = entities(repo, false, &paths)?;
        let file = report.files.first().context("no file")?;
        let [module] = file.entities.as_slice() else {
            bail!("expected only the module entity: {:?}", file.entities);
        };
        let [unit] = module.units.as_slice() else {
            bail!("expected one unit: {:?}", module.units);
        };
        let lines = [unit.old_lines, unit.new_lines]
            .map(|lines| lines.map(|range| (range.start_line, range.end_line)));
        ensure!(lines == [Some((1, 1)); 2], "{unit:?}");
        let text = patch(repo, false, &request(&module.id, &[1], Stage), &paths)?.text;
        git_with_input(repo, &["apply", "--cached"], &text)?;
        git(repo, &["diff", "--quiet"])?;
    }
    Ok(())
}

/// Each line of a file converted to CRLF is a unit on that line, the last
/// one too.
#[test]
fn each_line_of_a_file_converted_to_crlf_stages_on_its_own() -> Result<()> {
    let test_repo = TestRepo::new()?;
    let repo = test_repo.path();
    fs::write(repo.join("a.ts"), "let a = 1;\nlet b = 2;\n")?;
    test_repo.commit("before")?;
    fs::write(repo.join("a.ts"), "let a = 1;\r\nlet b = 2;\r\n")?;
    let paths = ["a.ts".to_owned()];
    let report = entities(repo, false, &paths)?;
    let file = report.files.first().context("no file")?;
    let [module] = file.entities.as_slice() else {
        bail!("expected only the module entity: {:?}", file.entities);
    };
    let lines: Vec<_> = module
        .units
        .iter()
        .map(|unit| {
            [unit.old_lines, unit.new_lines]
                .map(|lines| lines.map(|range| (range.start_line, range.end_line)))
        })
        .collect();
    ensure!(
        lines == [[Some((1, 1)); 2], [Some((2, 2)); 2]],
        "{:?}",
        module.units
    );
    let text = patch(repo, false, &request(&module.id, &[2], Stage), &paths)?.text;
    git_with_input(repo, &["apply", "--cached"], &text)?;
    ensure!(git(repo, &["diff", "--cached"])?.contains("+let b = 2;\r"));
    ensure!(!git(repo, &["diff", "--cached"])?.contains("+let a"));
    Ok(())
}

const TWO_FUNCTIONS: &str = "function a() {\n  return 1;\n}\n\nfunction b() {\n  return 2;\n}\n";

/// `committed` in `a.ts`, then `edited` in the working tree, with `settings`
/// and `attributes` that say how git converts one to the other.
fn converting_repo(
    settings: &[[&str; 2]],
    attributes: &str,
    committed: &str,
    edited: &str,
) -> Result<TestRepo> {
    let test_repo = TestRepo::new()?;
    let repo = test_repo.path();
    fs::write(repo.join("a.ts"), committed)?;
    test_repo.commit("before")?;
    for [name, value] in settings {
        git(repo, &["config", name, value])?;
    }
    fs::write(repo.join(".git/info/attributes"), attributes)?;
    fs::write(repo.join("a.ts"), edited)?;
    Ok(test_repo)
}

/// The one changed entity of `a.ts` stages to what `git add` stores, and
/// its patch discards it from the working tree.
fn ensure_one_entity_stages_as_git_add(test_repo: &TestRepo) -> Result<()> {
    let repo = test_repo.path();
    let paths = ["a.ts".to_owned()];
    let report = entities(repo, false, &paths)?;
    let file = report.files.first().context("no file")?;
    let [entity] = file.entities.as_slice() else {
        bail!("expected one entity: {:?}", file.entities);
    };

    let added = copy_repo(repo)?;
    git(added.path(), &["add", "a.ts"])?;
    let whole = request(&entity.id, &[], Stage);
    let text = patch(repo, false, &whole, &paths)?.text;
    ensure_stage_matches_apply(repo, &whole, &paths, &text)?;

    let discarded = copy_repo(repo)?;
    let text = patch(repo, false, &request(&entity.id, &[], Unstage), &paths)?.text;
    git_with_input(discarded.path(), &["apply"], &text)?;
    git(discarded.path(), &["diff", "--quiet"])?;

    stage(repo, &whole, &paths)?;
    let (expected, actual) = (
        index_entry(added.path(), "a.ts")?,
        index_entry(repo, "a.ts")?,
    );
    ensure!(expected == actual, "git add: {expected}stage: {actual}");
    ensure!(entities(repo, false, &paths)?.files.is_empty());
    Ok(())
}

/// Line endings that git converts are no change, and never get into the index.
#[test]
fn a_file_checked_out_with_crlf_stages_as_git_stores_it() -> Result<()> {
    let edited = TWO_FUNCTIONS
        .replace("return 2", "return 3")
        .replace('\n', "\r\n");
    let cases: [(&[[&str; 2]], &str); 2] = [
        (&[["core.autocrlf", "true"]], ""),
        (&[], "* text=auto eol=crlf\n"),
    ];
    for (settings, attributes) in cases {
        let test_repo = converting_repo(settings, attributes, TWO_FUNCTIONS, &edited)?;
        ensure_one_entity_stages_as_git_add(&test_repo)
            .with_context(|| format!("{settings:?} {attributes:?}"))?;
    }
    Ok(())
}

/// `core.safecrlf` makes `git add` refuse the file, but not `git diff`.
#[test]
fn a_file_that_git_add_refuses_still_shows_its_changes() -> Result<()> {
    let test_repo = converting_repo(
        &[["core.autocrlf", "input"], ["core.safecrlf", "true"]],
        "",
        TWO_FUNCTIONS,
        &TWO_FUNCTIONS
            .replace("return 2", "return 3")
            .replace('\n', "\r\n"),
    )?;
    ensure!(git(test_repo.path(), &["add", "a.ts"]).is_err());
    let report = entities(test_repo.path(), false, &[])?;
    let file = report.files.first().context("no file")?;
    ensure!(file.entities.len() == 1, "{:?}", file.entities);
    Ok(())
}

/// With `core.autocrlf`, git leaves the CRLFs of a file that is stored with them.
#[test]
fn a_file_stored_with_crlf_keeps_it() -> Result<()> {
    let stored = TWO_FUNCTIONS.replace('\n', "\r\n");
    let test_repo = converting_repo(
        &[["core.autocrlf", "true"]],
        "",
        &stored,
        &stored.replace("return 2", "return 3"),
    )?;
    ensure_one_entity_stages_as_git_add(&test_repo)
}

#[test]
fn a_clean_filter_runs_before_the_diff() -> Result<()> {
    let test_repo = converting_repo(
        &[
            ["filter.names.clean", "sed s/local/a/"],
            ["filter.names.smudge", "sed 's/a()/local()/'"],
        ],
        "*.ts filter=names\n",
        TWO_FUNCTIONS,
        &TWO_FUNCTIONS
            .replace("a()", "local()")
            .replace("return 2", "return 3"),
    )?;
    ensure_one_entity_stages_as_git_add(&test_repo)
}

/// The pager finds the working-tree file by the id git gives for what it
/// would store.
#[test]
fn the_pager_reads_a_file_checked_out_with_crlf() -> Result<()> {
    let edited = TWO_FUNCTIONS.replace("return 2", "return 3");
    let paged = |test_repo: &TestRepo| -> Result<String> {
        let repo = test_repo.path();
        let input = git(repo, &["diff"])?;
        Ok(render_patch_stream(
            &every_language(),
            repo,
            &input,
            &RenderOptions::default(),
        ))
    };
    let plain = converting_repo(&[], "", TWO_FUNCTIONS, &edited)?;
    let converted = converting_repo(
        &[["core.autocrlf", "true"]],
        "",
        TWO_FUNCTIONS,
        &edited.replace('\n', "\r\n"),
    )?;
    let (expected, actual) = (paged(&plain)?, paged(&converted)?);
    ensure!(expected == actual, "--- LF\n{expected}\n--- CRLF\n{actual}");
    Ok(())
}

/// A statement that changed inside is one unit with its old and new lines,
/// though statements around it moved past it.
#[test]
fn a_changed_statement_pairs_with_its_new_self() -> Result<()> {
    let test_repo = TestRepo::unstaged("changed_statement_moves")?;
    let report = entities(test_repo.path(), false, &["src/basket.ts".to_owned()])?;
    let file = report.files.first().context("no file")?;
    let module = file
        .entities
        .iter()
        .find(|entity| entity.kind == "module")
        .context("no module entity")?;
    let lines: Vec<_> = module
        .units
        .iter()
        .map(|unit| {
            (
                unit.old_lines
                    .map(|range| (range.start_line, range.end_line)),
                unit.new_lines
                    .map(|range| (range.start_line, range.end_line)),
            )
        })
        .collect();
    ensure!(lines.contains(&(Some((4, 23)), Some((1, 20)))), "{lines:?}");
    ensure!(module.units.len() == 3, "{lines:?}");
    Ok(())
}

/// The old and new lines of each unit of the entity `id` in `path` of
/// `case`.
fn unit_lines(case: &str, path: &str, id: &str) -> Result<Vec<(Vec<usize>, Vec<usize>)>> {
    let test_repo = TestRepo::unstaged(case)?;
    let report = entities(test_repo.path(), false, &[path.to_owned()])?;
    let entity = report
        .files
        .iter()
        .flat_map(|file| &file.entities)
        .find(|entity| entity.id == id)
        .with_context(|| format!("no entity {id}"))?;
    Ok(entity
        .units
        .iter()
        .map(|unit| {
            let [old, new] = [unit.old_lines, unit.new_lines]
                .map(|range| range.map_or_else(Vec::new, |range| range.inclusive().collect()));
            (old, new)
        })
        .collect())
}

#[test]
fn statements_that_moved_together_are_one_unit() -> Result<()> {
    let units = unit_lines(
        "rust_statements_move",
        "checkout.rs",
        "checkout.rs::function::checkout",
    )?;
    ensure!(
        units == [(vec![6, 7], vec![2, 3]), (vec![4], vec![6])],
        "{units:?}"
    );
    Ok(())
}

#[test]
fn top_level_statements_that_moved_together_are_one_unit() -> Result<()> {
    let units = unit_lines(
        "top_level_statements_move",
        "shop.ts",
        "shop.ts::module::imports",
    )?;
    ensure!(units == [(vec![3, 4], vec![7, 8])], "{units:?}");
    Ok(())
}

#[test]
fn the_statements_of_a_block_that_alone_changed_are_units() -> Result<()> {
    let units = unit_lines(
        "rust_block_statements",
        "checkout.rs",
        "checkout.rs::function::checkout",
    )?;
    ensure!(
        units == [(vec![9, 10], vec![5, 6]), (vec![7], vec![9])],
        "{units:?}"
    );
    Ok(())
}

/// The line break in front of a `}` that a reflow moved off its line has no
/// row to show, so it is the class's and not the module's.
#[test]
fn a_one_line_class_expanded_while_moved_leaves_nothing_to_the_module() -> Result<()> {
    let expanded = "export class Coupon {\n  apply() {}\n}\n";
    let indented = "  export class Coupon {\n    apply() {}\n  }\n";
    let cart = "export class Cart {\n}\n";
    for coupon in [expanded, indented] {
        let test_repo = TestRepo::new()?;
        let file = test_repo.path().join("cart.ts");
        fs::write(
            &file,
            format!("export class Coupon {{ apply() {{}} }}\n{cart}"),
        )?;
        test_repo.commit("before")?;
        fs::write(&file, format!("{cart}{coupon}"))?;
        let report = entities(test_repo.path(), false, &["cart.ts".to_owned()])?;
        let ids: Vec<&str> = report
            .files
            .iter()
            .flat_map(|file| &file.entities)
            .map(|entity| entity.id.as_str())
            .collect();
        ensure!(
            ids == ["cart.ts::class::Coupon", "cart.ts::class::Coupon::apply"],
            "{ids:?}"
        );
    }
    Ok(())
}

/// Fixtures where a comment changes owner (a doc comment left behind by a
/// deleted function, one that a moved entity picks up): the line is the same
/// in git's diff, so no `lines` run states it, though semdiff shows it changed
/// in both entities and their patches agree with what is shown.
const GIT_ALIGNS_ELSEWHERE: &[&str] = &[
    "comment_owner",
    "comment_twins",
    "css_duplicate_selectors",
    "lead_rides",
    "reindent_after_move",
    "twin_order",
    "twin_ids",
    "twin_stray",
    "twin_group_order",
    "twin_beside_move",
];

/// Fixtures where an entity is put around one that also changed: staging the
/// outer one alone gives the old line of the inner one its new indentation,
/// and the inner entity states that line.
const INDENTED_BEFORE_EDIT: &[&str] = &["html_wrap_edited"];

fn without_comma(text: &str) -> String {
    text.trim_end_matches(',').to_owned()
}

/// The lines each entity's `e` records state (`lines`) are the lines that
/// `semdiff patch --entity` changes, compared by text: never lines of another
/// entity, and for a container never its children's. Lone braces and blank lines
/// are left out: git may match them with a neighbour's (`cart`), which no
/// entity boundary can fix. In JSON a trailing comma moves to or from the
/// line of the neighbouring entry when one is added or removed last, so commas
/// are left out too. Returns how many entities were checked.
fn check_stated_lines(case: &str) -> Result<usize> {
    fn texts(lines: &[&str], ranges: impl Iterator<Item = (usize, usize)>) -> Vec<String> {
        let mut found: Vec<String> = ranges
            .flat_map(|(start, end)| start..=end)
            .collect::<std::collections::BTreeSet<usize>>()
            .into_iter()
            .filter_map(|line| lines.get(line - 1).map(|text| without_comma(text)))
            .filter(|text| !matches!(text.trim(), "" | "{" | "}"))
            .collect();
        found.sort();
        found
    }
    let mut checked = 0;
    if let Some(files) = fixture_files(case)? {
        let languages = every_language();
        for fixture_file in files {
            let path = fixture_file.path;
            let old_text = String::from_utf8_lossy(&fixture_file.old).into_owned();
            let new_text = String::from_utf8_lossy(&fixture_file.new).into_owned();
            let (old_lines, new_lines): (Vec<_>, Vec<_>) =
                (old_text.lines().collect(), new_text.lines().collect());
            let file_change = diff_contents(
                &languages,
                Some((path.clone(), fixture_file.old)),
                Some((path.clone(), fixture_file.new)),
            );
            let file = staging_contents(&file_change);
            for entity in file
                .entities
                .iter()
                .filter(|entity| file.stageable && !is_refused(&entity.warnings))
            {
                let staged = patch_contents(&file_change, &request(&entity.id, &[], Stage))?;
                let text = staged.text;
                let runs: Vec<_> = file
                    .entities
                    .iter()
                    .filter(|other| other.id == entity.id || staged.also.contains(&other.id))
                    .flat_map(|other| &other.lines)
                    .collect();
                let (mut removed, mut added) = (Vec::new(), Vec::new());
                for line in text.lines().skip_while(|line| !line.starts_with("@@")) {
                    if let Some(line) = line.strip_prefix('-') {
                        removed.push(without_comma(line));
                    } else if let Some(line) = line.strip_prefix('+') {
                        added.push(without_comma(line));
                    }
                }
                for lines in [&mut removed, &mut added] {
                    lines.retain(|text| !matches!(text.trim(), "" | "{" | "}"));
                }
                let common: Vec<String> = removed
                    .iter()
                    .filter(|text| added.contains(text))
                    .cloned()
                    .collect();
                removed.retain(|text| !common.contains(text));
                added.retain(|text| !common.contains(text));
                removed.sort();
                added.sort();
                let stated_old = texts(
                    &old_lines,
                    runs.iter()
                        .filter_map(|run| run.old)
                        .map(|range| (range.start_line, range.end_line)),
                );
                let stated_new = texts(
                    &new_lines,
                    runs.iter()
                        .filter_map(|run| run.new)
                        .map(|range| (range.start_line, range.end_line)),
                );
                let (mut stated_old, mut stated_new) = (stated_old, stated_new);
                let common: Vec<String> = stated_old
                    .iter()
                    .filter(|text| stated_new.contains(text))
                    .cloned()
                    .collect();
                stated_old.retain(|text| !common.contains(text));
                stated_new.retain(|text| !common.contains(text));
                ensure!(
                    GIT_ALIGNS_ELSEWHERE.contains(&case)
                        || INDENTED_BEFORE_EDIT.contains(&case)
                        || (stated_old == removed && stated_new == added),
                    "{case}: {} states -{stated_old:?} +{stated_new:?} but its patch changes -{removed:?} +{added:?}",
                    entity.id
                );
                checked += 1;
            }
        }
        return Ok(checked);
    }
    let test_repo = TestRepo::unstaged(case)?;
    let repo = test_repo.path();
    for path in changed_paths(repo)? {
        let paths = [path.clone()];
        let old_text = git(repo, &["show", &format!(":{path}")]).unwrap_or_default();
        let new_text = fs::read_to_string(repo.join(&path)).unwrap_or_default();
        let (old_lines, new_lines): (Vec<_>, Vec<_>) =
            (old_text.lines().collect(), new_text.lines().collect());
        for file in entities(repo, false, &paths)?.files {
            for entity in file
                .entities
                .iter()
                .filter(|entity| file.stageable && !is_refused(&entity.warnings))
            {
                let staged = patch(repo, false, &request(&entity.id, &[], Stage), &paths)?;
                let text = staged.text;
                // The entities staged along state their own lines.
                let runs: Vec<_> = file
                    .entities
                    .iter()
                    .filter(|other| other.id == entity.id || staged.also.contains(&other.id))
                    .flat_map(|other| &other.lines)
                    .collect();
                let (mut removed, mut added) = (Vec::new(), Vec::new());
                for line in text.lines().skip_while(|line| !line.starts_with("@@")) {
                    if let Some(line) = line.strip_prefix('-') {
                        removed.push(without_comma(line));
                    } else if let Some(line) = line.strip_prefix('+') {
                        added.push(without_comma(line));
                    }
                }
                for lines in [&mut removed, &mut added] {
                    lines.retain(|text| !matches!(text.trim(), "" | "{" | "}"));
                }
                // A last line that only gains or loses its newline shows
                // as removed and added.
                let common: Vec<String> = removed
                    .iter()
                    .filter(|text| added.contains(text))
                    .cloned()
                    .collect();
                removed.retain(|text| !common.contains(text));
                added.retain(|text| !common.contains(text));
                removed.sort();
                added.sort();
                let stated_old = texts(
                    &old_lines,
                    runs.iter()
                        .filter_map(|run| run.old)
                        .map(|range| (range.start_line, range.end_line)),
                );
                let stated_new = texts(
                    &new_lines,
                    runs.iter()
                        .filter_map(|run| run.new)
                        .map(|range| (range.start_line, range.end_line)),
                );
                let (mut stated_old, mut stated_new) = (stated_old, stated_new);
                let common: Vec<String> = stated_old
                    .iter()
                    .filter(|text| stated_new.contains(text))
                    .cloned()
                    .collect();
                stated_old.retain(|text| !common.contains(text));
                stated_new.retain(|text| !common.contains(text));
                ensure!(
                    GIT_ALIGNS_ELSEWHERE.contains(&case)
                        || INDENTED_BEFORE_EDIT.contains(&case)
                        || (stated_old == removed && stated_new == added),
                    "{case}: {} states -{stated_old:?} +{stated_new:?} but its patch changes -{removed:?} +{added:?}",
                    entity.id
                );
                checked += 1;
            }
        }
    }
    Ok(checked)
}

/// One test per fixture, so that cargo runs them in parallel. Each case names
/// the least number of patches and of entities the checks must reach, so that
/// they cannot pass by finding nothing.
macro_rules! per_fixture {
    ($($(#[$meta:meta])* $case:ident: $patches:literal, $entities:literal;)*) => {
        $(
            $(#[$meta])*
            mod $case {
                use super::*;

                #[test]
                fn every_entity_and_unit_patch_applies_and_unstages() -> Result<()> {
                    let checked = check_patches(stringify!($case))?;
                    let least: usize = $patches;
                    ensure!(checked >= least, "only {checked} patches were checked");
                    Ok(())
                }

                #[test]
                fn staging_every_entity_one_by_one_equals_staging_the_file() -> Result<()> {
                    check_one_by_one(stringify!($case))
                }

                #[test]
                fn an_entitys_stated_lines_are_the_lines_its_patch_changes() -> Result<()> {
                    let checked =
                        check_stated_lines(stringify!($case))?;
                    let least: usize = $entities;
                    ensure!(checked >= least, "only {checked} entities were checked");
                    Ok(())
                }
            }
        )*

        #[test]
        fn every_fixture_has_its_tests() -> Result<()> {
            let mut listed = vec![$(stringify!($case)),*];
            let mut found = Vec::new();
            for entry in fs::read_dir(fixture("cart", "before").join("../.."))? {
                found.push(entry?.file_name().to_string_lossy().into_owned());
            }
            listed.sort_unstable();
            found.sort();
            ensure!(listed == found, "fixtures differ from the list: {found:?}");
            Ok(())
        }
    };
}

macro_rules! snapshot_entities {
    ($name:ident, $path:literal) => {
        #[test]
        fn $name() -> Result<()> {
            let test_repo = TestRepo::unstaged(stringify!($name))?;
            let report = entities(test_repo.path(), false, &[$path.to_owned()])?;
            insta::assert_json_snapshot!(report);
            Ok(())
        }
    };
}

snapshot_entities!(cart, "src/cart.ts");
snapshot_entities!(shared_hunk, "src/pair.ts");
snapshot_entities!(spread_hunks, "src/report.ts");
snapshot_entities!(new_file, "src/greeter.ts");
snapshot_entities!(syntax_errors, "src/draft.ts");
snapshot_entities!(orphan_whitespace, "src/shapes.ts");
snapshot_entities!(syntax_error_in_container, "src/cart.ts");

/// A syntax error that both sides have where neither changed refuses the
/// entities it is in or whose parent it is in, each with a warning that says
/// why, and leaves the others stageable. The file's warnings still say it has
/// syntax errors.
#[test]
fn a_syntax_error_refuses_only_the_entities_it_touches() -> Result<()> {
    let cases: &[(&str, &str, &[&str], &[&str])] = &[
        (
            "syntax_error_elsewhere",
            "src/shapes.ts",
            &[],
            &["src/shapes.ts::function::total"],
        ),
        (
            "syntax_error_in_entity",
            "src/shapes.ts",
            &["src/shapes.ts::function::legacy"],
            &["src/shapes.ts::function::total"],
        ),
        (
            "syntax_error_in_container",
            "src/cart.ts",
            &["src/cart.ts::class::Cart::addItem"],
            &["src/cart.ts::function::total"],
        ),
    ];
    for &(case, path, refused, allowed) in cases {
        let test_repo = TestRepo::unstaged(case)?;
        let repo = test_repo.path();
        let paths = [path.to_owned()];
        let report = entities(repo, false, &paths)?;
        let file = report.files.first().context("no file")?;
        ensure!(file.stageable, "{case}: {:?}", file.warnings);
        ensure!(
            is_refused(&file.warnings),
            "{case}: no warning says the file has syntax errors"
        );
        let entity = |id: &str| {
            file.entities
                .iter()
                .find(|entity| entity.id == id)
                .with_context(|| format!("{case}: no {id} in {:?}", file.entities))
        };
        for &id in refused {
            ensure!(
                is_refused(&entity(id)?.warnings),
                "{case}: {id} not refused"
            );
            ensure!(
                patch(repo, false, &request(id, &[], Stage), &paths).is_err(),
                "{case}: {id} gave a patch"
            );
        }
        for &id in allowed {
            ensure!(!is_refused(&entity(id)?.warnings), "{case}: {id} refused");
            let text = patch(repo, false, &request(id, &[], Stage), &paths)
                .with_context(|| format!("{case}: {id}"))?
                .text;
            git_with_input(repo, &["apply", "--cached", "--check"], &text)
                .with_context(|| format!("{case}: {id}"))?;
        }
    }
    Ok(())
}

/// A syntax error that only one side has, or one outside every entity that
/// spans lines, leaves no entity boundary reliable: the whole file is refused.
#[test]
fn some_syntax_errors_refuse_the_whole_file() -> Result<()> {
    for (case, path) in [
        // Only the new side has it, far from the change.
        ("broken_elsewhere", "src/shapes.ts"),
        // Only the new side has it, in a changed entity.
        ("syntax_errors", "src/draft.ts"),
        ("syntax_error_at_root", "src/shapes.ts"),
    ] {
        let test_repo = TestRepo::unstaged(case)?;
        let repo = test_repo.path();
        let paths = [path.to_owned()];
        let report = entities(repo, false, &paths)?;
        let file = report.files.first().context("no file")?;
        ensure!(!file.stageable, "{case}: stageable");
        ensure!(is_refused(&file.warnings), "{case}: {:?}", file.warnings);
        ensure!(!file.entities.is_empty(), "{case}: no entities");
        for entity in &file.entities {
            ensure!(
                patch(repo, false, &request(&entity.id, &[], Stage), &paths).is_err(),
                "{case}: {} gave a patch",
                entity.id
            );
        }
    }
    Ok(())
}

/// A syntax error that the grammar makes the root of the tree leaves no
/// entity boundary reliable, however short it is.
#[test]
fn a_tree_whose_root_is_an_error_refuses_the_whole_file() -> Result<()> {
    let test_repo = TestRepo::unstaged("yaml_template_syntax_error")?;
    let paths = ["config.yaml".to_owned()];
    let report = entities(test_repo.path(), false, &paths)?;
    let file = report.files.first().context("no file")?;
    ensure!(!file.stageable, "stageable");
    ensure!(is_refused(&file.warnings), "{:?}", file.warnings);
    Ok(())
}

/// Staging an entity beside a syntax error gives the patch that staging it
/// gives when valid code stands in for the error.
#[test]
fn staging_beside_a_syntax_error_ignores_the_error() -> Result<()> {
    for (case, path, id, broken, valid) in [
        (
            "syntax_error_elsewhere",
            "src/shapes.ts",
            "src/shapes.ts::function::total",
            "create<import(\"./shapes\").Shape>()",
            "create<Shape>()",
        ),
        (
            "syntax_error_in_entity",
            "src/shapes.ts",
            "src/shapes.ts::function::total",
            "create<import(\"./shapes\").Shape>()",
            "create<Shape>()",
        ),
        (
            "syntax_error_in_container",
            "src/cart.ts",
            "src/cart.ts::function::total",
            "#! stray",
            "count = 0;",
        ),
    ] {
        let hunks = |replace: bool| -> Result<String> {
            let test_repo = TestRepo::new()?;
            let repo = test_repo.path();
            fs::create_dir_all(repo.join("src"))?;
            let side = |side: &str| -> Result<String> {
                let text = fs::read_to_string(fixture(case, side).join(path))?;
                ensure!(text.contains(broken), "{case}: no {broken} in {side}");
                Ok(if replace {
                    text.replace(broken, valid)
                } else {
                    text
                })
            };
            fs::write(repo.join(path), side("before")?)?;
            test_repo.commit("before")?;
            fs::write(repo.join(path), side("after")?)?;
            let text = patch(repo, false, &request(id, &[], Stage), &[path.to_owned()])
                .with_context(|| format!("{case}: {id}, replaced: {replace}"))?
                .text;
            Ok(text
                .lines()
                .skip_while(|line| !line.starts_with("@@"))
                .collect::<Vec<_>>()
                .join("\n"))
        };
        let (with_error, without) = (hunks(false)?, hunks(true)?);
        ensure!(
            with_error == without,
            "{case}: {id}\n{with_error}\nwithout the error:\n{without}"
        );
    }
    Ok(())
}

per_fixture! {
    // Binary and SVG images: nothing to stage by entity.
    images: 0, 0;
    broken_elsewhere: 0, 0;
    broken_member: 0, 0;
    cart: 17, 8;
    comments_above: 1, 1;
    comment_join: 3, 2;
    comment_owner: 1, 1;
    lead_rides: 3, 2;
    container: 4, 2;
    container_formatting: 4, 2;
    deleted_file: 3, 2;
    file_rename: 4, 4;
    entity_reindent: 1, 1;
    field_semicolon: 1, 1;
    multiline_string: 3, 3;
    go_cart: 3, 2;
    go_signature: 5, 2;
    go_method_retype: 4, 1;
    go_methods: 2, 2;
    go_fields: 4, 2;
    go_imports: 4, 2;
    go_consts: 4, 3;
    go_formatting: 4, 1;
    go_files: 6, 4;
    go_test: 3, 2;
    go_type_rename: 6, 3;
    go_import_insert: 2, 1;
    go_inline_replace: 4, 2;
    go_multiline_string: 1, 1;
    go_syntax_errors: 0, 0;
    go_comments: 6, 3;
    py_cart: 8, 4;
    py_signature: 8, 3;
    py_methods: 1, 1;
    py_decorators: 4, 2;
    py_docstring: 4, 2;
    py_imports: 3, 1;
    py_consts: 4, 1;
    py_formatting: 4, 1;
    py_dedent: 2, 1;
    py_files: 4, 3;
    py_test: 4, 2;
    py_inline_replace: 2, 1;
    py_syntax_errors: 0, 0;
    py_strings: 4, 3;
    py_multiline_string: 2, 2;
    py_hazards: 1, 1;
    py_missing_colon: 0, 0;
    py_comments: 8, 3;
    py_nested: 4, 2;
    py_single_line: 4, 2;
    swift_cart: 7, 4;
    swift_overloads: 4, 2;
    swift_extensions: 5, 3;
    swift_moves: 2, 2;
    swift_formatting: 5, 2;
    swift_syntax_errors: 0, 0;
    swift_swiftui: 2, 1;
    swift_test: 7, 2;
    swift_signature: 12, 4;
    rust_one_line_body: 6, 3;
    one_line_body: 2, 2;
    one_line_class_member_moved: 4, 0;
    go_one_line_body: 4, 2;
    lua_cart: 8, 4;
    lua_rename: 2, 1;
    lua_table_rename: 6, 3;
    lua_nested: 4, 2;
    lua_fields: 4, 1;
    lua_requires: 3, 1;
    lua_local: 7, 4;
    lua_formatting: 4, 1;
    lua_files: 8, 4;
    lua_inline_replace: 2, 1;
    lua_syntax_errors: 0, 0;
    lua_test: 2, 1;
    lua_comments: 6, 3;
    import_after_doc: 1, 1;
    import_insert: 2, 1;
    inline_replace: 5, 5;
    languages: 5, 2;
    module_encloses_entity: 1, 1;
    module_only: 5, 2;
    move_and_edit: 2, 1;
    moved_class_member_deleted: 2, 2;
    lone_class_member_moved: 4, 4;
    lone_class_member_twins: 3, 3;
    moved_class_member_renamed: 3, 3;
    nested_in_statement: 3, 2;
    move_between_classes: 3, 2;
    new_class: 1, 1;
    new_file: 3, 2;
    no_newline: 4, 2;
    orphan_whitespace: 4, 1;
    pure_deletion: 2, 1;
    reorder: 3, 2;
    reindent_block: 1, 1;
    wrap_aligned_elsewhere: 1, 1;
    wrap_in_if: 1, 1;
    move_reindent: 1, 1;
    duplicate_lines: 1, 1;
    block_before_twin: 1, 1;
    tsx_import_moves: 1, 1;
    module_around_move: 1, 1;
    crlf_file: 6, 2;
    comment_twins: 1, 1;
    unchanged_twin: 1, 1;
    reindent_after_move: 1, 1;
    wrap_two_statements: 1, 1;
    wrap_around_twin: 1, 1;
    block_edited_beside_return: 1, 1;
    comment_joins_entity: 1, 1;
    block_added_beside_return: 1, 1;
    eof_line_join: 1, 1;
    eof_line_join_crlf: 1, 1;
    identical_twin: 1, 1;
    field_moves_out: 1, 1;
    twin_members: 1, 1;
    twin_order: 1, 1;
    stray_semicolon: 1, 1;
    twin_stray: 1, 1;
    twin_ids: 1, 1;
    twin_group_order: 1, 1;
    twin_renamed_beside_name: 1, 1;
    twin_beside_move: 1, 1;
    rust_cart: 20, 9;
    rust_comments: 1, 1;
    rust_files: 7, 5;
    rust_formatting: 4, 2;
    rust_impl_moves: 1, 1;
    rust_inline_replace: 2, 1;
    rust_multiline_string: 1, 1;
    rust_items: 13, 7;
    rust_kept_one_side: 2, 2;
    rust_condition_edits: 2, 2;
    rust_rewritten_branch: 1, 1;
    rust_edits_beside_lines: 4, 4;
    rust_interwoven_statements: 1, 1;
    rust_statements_move: 3, 1;
    top_level_statements_move: 2, 1;
    rust_block_statements: 3, 1;
    rust_macros: 4, 2;
    rust_syntax_errors: 0, 0;
    rust_test_module: 5, 3;
    rust_reflow_units: 1, 1;
    rust_type_rename: 4, 2;
    shared_hunk: 4, 2;
    spread_hunks: 4, 1;
    statement_after_function: 5, 2;
    statement_moves: 1, 1;
    syntax_errors: 0, 0;
    syntax_error_elsewhere: 3, 1;
    syntax_error_in_entity: 1, 1;
    syntax_error_in_container: 1, 1;
    syntax_error_at_root: 0, 0;
    added_above_syntax_error: 0, 0;
    salvaged_below_insert: 0, 0;
    salvaged_beside_import: 0, 0;
    salvaged_rewritten: 0, 0;
    salvaged_between_additions: 0, 0;
    token_removal: 6, 2;
    ts_reindent: 4, 2;
    html_attrs: 1, 1;
    html_inline_tags: 1, 1;
    html_sibling_added: 1, 1;
    html_tag_renamed: 2, 1;
    html_wrap_text: 4, 4;
    html_nav_moved: 1, 1;
    html_inline_space: 1, 1;
    html_optional_tags: 1, 1;
    html_pre: 1, 1;
    html_reflow_neighbours: 1, 1;
    html_reformat: 1, 1;
    html_script: 1, 1;
    html_shop: 14, 10;
    html_strings: 1, 1;
    html_syntax_error: 0, 0;
    html_template: 1, 1;
    html_units: 4, 1;
    html_wrap: 1, 1;
    html_wrap_edited: 3, 2;
    html_wrap_entities: 2, 2;
    shell_cart: 11, 5;
    shell_functions: 7, 4;
    shell_formatting: 6, 2;
    shell_module: 4, 1;
    shell_strings: 7, 3;
    shell_syntax_error: 0, 0;
    shell_hashbang: 1, 1;
    csharp_cart: 9, 4;
    csharp_overloads: 6, 3;
    csharp_file_scoped_namespace: 21, 8;
    csharp_moves: 2, 2;
    csharp_formatting: 8, 3;
    csharp_directives: 8, 3;
    csharp_test: 8, 3;
    csharp_syntax_errors: 0, 0;
    csharp_async_argument: 3, 1;
    cpp_cart: 10, 5;
    cpp_header: 11, 6;
    cpp_moves: 2, 2;
    cpp_formatting: 8, 3;
    cpp_macros: 10, 6;
    cpp_test: 5, 3;
    cpp_syntax_errors: 0, 0;
    css_one_line_rules_moved: 2, 2;
    just_cart: 15, 7;
    just_moves: 3, 2;
    just_formatting: 12, 4;
    just_script: 2, 1;
    just_syntax_errors: 4, 2;
    make_cart: 15, 8;
    make_moves: 4, 3;
    make_formatting: 8, 3;
    make_conditional: 7, 5;
    make_syntax_errors: 0, 0;
    wgsl_light: 16, 7;
    wgsl_moves: 1, 1;
    wgsl_formatting: 5, 2;
    wgsl_wrap: 2, 1;
    wgsl_preprocessor: 9, 3;
    wgsl_syntax_errors: 0, 0;
    wesl_imports: 7, 3;
    dockerfile_cart: 16, 6;
    dockerfile_moves: 3, 2;
    dockerfile_formatting: 8, 3;
    dockerfile_heredoc: 3, 1;
    dockerfile_syntax_errors: 2, 1;
    tsx_attrs: 1, 1;
    flow_cart: 3, 3;
    tsx_wrap: 1, 1;
    tsx_reformat: 1, 1;
    tsx_reflow_neighbours: 1, 1;
    tsx_value_in_reflow: 1, 1;
    tsx_edits: 1, 1;
    tsx_strings: 1, 1;
    tsx_objects: 1, 1;
    tsx_reorder: 1, 1;
    statement_past_block: 1, 1;
    statement_past_nested_function: 1, 1;
    changed_statement_moves: 1, 1;
    blank_lines_beside_units: 7, 7;
    rust_blank_lines_beside_members: 9, 1;
    extract_argument: 2, 1;
    extract_argument_beside_edit: 3, 1;
    extract_last_argument: 2, 1;
    reorder_beside_twin: 1, 1;
    same_opening_sizes: 2, 1;
    wrap_beside_try: 1, 1;
    move_across_units: 2, 1;
    reflow_with_comma: 1, 1;
    empty_block_moved_up: 1, 1;
    edited_lines_swap: 1, 1;
    edited_beside_replaced: 1, 1;
    edited_beside_more_lines: 1, 1;
    joined_without_argument: 1, 1;
    reflow_join_comma: 1, 1;
    renamed_beside_new_namesake: 1, 1;
    renamed_class_beside_namesakes: 8, 5;
    list_beside_added_list: 1, 1;
    stray_doc_comment_opener: 2, 2;
    class_indented_below_import: 1, 3;
    edits_beside_syntax_error: 0, 0;
    eof_line_beside_moves: 9, 5;
    swapped_blocks: 3, 3;
    ferric_fields: 12, 7;
    ferric_moves: 1, 1;
    ferric_list_moves: 2, 1;
    ferric_repeated_kinds: 1, 1;
    ferric_repeated_kinds_one_line: 1, 1;
    ferric_bookshop: 8, 6;
    json_dependency_bump: 2, 1;
    json_keys: 9, 6;
    json_keys_rows: 11, 7;
    json_arrays: 4, 3;
    json_rename_reorder: 3, 2;
    json_reflow: 1, 1;
    json_reindent: 7, 3;
    json_syntax_error: 0, 0;
    json_comments: 3, 2;
    yaml_workflow: 5, 3;
    yaml_anchors: 5, 3;
    yaml_multidoc: 4, 2;
    yaml_keys_rows: 10, 6;
    yaml_comment_rows: 2, 2;
    yaml_template_syntax_error: 0, 0;
    toml_dependency_bump: 1, 1;
    toml_tables: 1, 1;
    toml_dotted_keys: 1, 1;
    toml_array_tables_added: 1, 1;
    toml_array_tables_removed: 1, 1;
    toml_array_tables_mixed: 1, 1;
    toml_arrays: 1, 1;
    toml_comments: 1, 1;
    toml_syntax_error: 0, 0;
    css_cart: 15, 8;
    css_selectors: 10, 5;
    css_duplicate_selectors: 6, 4;
    css_declaration_order: 4, 2;
    css_rule_order: 2, 2;
    css_move_into_media: 1, 1;
    css_formatting: 11, 5;
    css_comments: 6, 2;
    css_syntax_error: 0, 0;
    css_error_in_head: 11, 5;
    md_prose: 6, 2;
    md_headings: 3, 2;
    md_code_block: 3, 1;
    md_front_matter: 2, 1;
    md_table_cell: 1, 1;
    unit_hazards: 3, 1;
    unsupported: 0, 0;
    scoped_line_diff: 0, 0;
    data_comments_above: 4, 4;
    whitespace_only: 2, 2;
    eof_line_diff: 1, 1;
    dependency_order: 5, 5;
}

fn warning_lines(
    repo: &Path,
    staged: bool,
    id: &str,
    units: &[usize],
    direction: StageDirection,
) -> Result<Vec<String>> {
    let paths = ["src/cart.ts".to_owned()];
    Ok(patch(repo, staged, &request(id, units, direction), &paths)?
        .warnings
        .iter()
        .map(ToString::to_string)
        .collect())
}

const ADD_ITEM: &str = "src/cart.ts::class::Cart::addItem";

/// A unit that uses a name another unit introduces warns unless that unit is
/// staged with it.
#[test]
fn staging_a_unit_without_the_unit_it_depends_on_warns() -> Result<()> {
    let test_repo = TestRepo::unstaged("cart")?;
    let repo = test_repo.path();
    ensure!(
        warning_lines(repo, false, ADD_ITEM, &[3], Stage)?
            == ["warning: usesIntroduced: u3 uses `quantity`, introduced in u1"]
    );
    ensure!(warning_lines(repo, false, ADD_ITEM, &[1, 3], Stage)?.is_empty());
    ensure!(warning_lines(repo, false, ADD_ITEM, &[], Stage)?.len() == 1);
    Ok(())
}

/// `items.subtotal` names an attribute, not the variable `subtotal`.
#[test]
fn a_python_attribute_is_not_a_use_of_a_variable_of_the_same_name() -> Result<()> {
    let test_repo = TestRepo::unstaged("py_hazards")?;
    let repo = test_repo.path();
    let id = "pay.py::function::checkout";
    let warnings = |units: &[usize]| -> Result<Vec<String>> {
        let paths = ["pay.py".to_owned()];
        Ok(patch(repo, false, &request(id, units, Stage), &paths)?
            .warnings
            .iter()
            .map(ToString::to_string)
            .collect())
    };
    let listed = entities(repo, false, &["pay.py".to_owned()])?;
    let units = &listed.files[0].entities[0].units;
    ensure!(units.len() == 3, "{units:?}");
    ensure!(
        warnings(&[3])?
            .iter()
            .any(|line| line.contains("`subtotal`"))
    );
    ensure!(
        !warnings(&[2])?
            .iter()
            .any(|line| line.contains("`subtotal`"))
    );
    Ok(())
}

/// Unstaging a unit that introduces a name leaves the staged units using it
/// without it; unstaging the user as well does not.
#[test]
fn unstaging_a_unit_that_staged_units_depend_on_warns() -> Result<()> {
    let test_repo = TestRepo::unstaged("cart")?;
    let repo = test_repo.path();
    git(repo, &["add", "-u", "--", "src/cart.ts"])?;
    let warnings = warning_lines(repo, true, ADD_ITEM, &[1], Unstage)?;
    ensure!(
        warnings
            .contains(&"warning: usesIntroduced: u3 uses `quantity`, introduced in u1".to_owned()),
        "{warnings:?}"
    );
    ensure!(
        !warning_lines(repo, true, ADD_ITEM, &[1, 2, 3], Unstage)?
            .iter()
            .any(|line| line.contains("`quantity`")),
    );
    Ok(())
}

#[test]
fn a_diff_of_many_files_keeps_the_order_git_lists_them_in() -> Result<()> {
    let test_repo = TestRepo::new()?;
    let name = |index: usize| format!("file{index:02}.txt");
    for index in 0..12 {
        fs::write(test_repo.path().join(name(index)), "old\n")?;
    }
    test_repo.commit("base")?;
    for index in 0..12 {
        let size = if index % 2 == 0 { 20_000 } else { 1 };
        fs::write(test_repo.path().join(name(index)), "new\n".repeat(size))?;
    }
    let report = diff(test_repo.path(), &DiffSource::WorkingTreeVsIndex, &[])?;
    let paths: Vec<_> = report.files.iter().map(|file| file.path.clone()).collect();
    assert_eq!(paths, changed_paths(test_repo.path())?);
    assert_eq!(paths.len(), 12);
    Ok(())
}

/// An edited file that also became executable: the patch that stages its
/// last entity stages the mode, and unstaging takes it away again.
#[cfg(unix)]
#[test]
fn staging_every_entity_stages_a_mode_change() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let test_repo = TestRepo::unstaged("cart")?;
    let repo = test_repo.path();
    let path = changed_paths(repo)?
        .into_iter()
        .next()
        .context("no change")?;
    fs::set_permissions(repo.join(&path), fs::Permissions::from_mode(0o755))?;
    let paths = [path.clone()];
    let mut rounds = 0;
    while let Some(id) = first_entity(repo, &DiffSource::WorkingTreeVsIndex, &paths)? {
        let text = patch(repo, false, &request(&id, &[], Stage), &paths)?.text;
        git_with_input(repo, &["apply", "--cached"], &text).with_context(|| text.clone())?;
        rounds += 1;
        ensure!(rounds < 30, "{path} does not converge");
    }
    ensure!(
        index_entry(repo, &path)?.starts_with("100755"),
        "{}",
        index_entry(repo, &path)?
    );
    git(repo, &["diff", "--quiet"])?;

    while let Some(id) = first_entity(repo, &DiffSource::Staged(None), &paths)? {
        let text = patch(repo, true, &request(&id, &[], Unstage), &paths)?.text;
        git_with_input(repo, &["apply", "--cached"], &text).with_context(|| text.clone())?;
        rounds += 1;
        ensure!(rounds < 60, "{path} does not converge back");
    }
    git(repo, &["diff", "--cached", "--quiet"])?;
    Ok(())
}

/// `cart` after `setup`, with its first entity staged by `stage` and by
/// `git apply --cached`: the index files each leaves, git's first.
fn stage_with(setup: impl FnOnce(&Path) -> Result<()>) -> Result<(IndexShape, IndexShape)> {
    let test_repo = TestRepo::unstaged("cart")?;
    let repo = test_repo.path();
    let paths = [changed_paths(repo)?
        .into_iter()
        .next()
        .context("no change")?];
    setup(repo)?;
    let id = first_entity(repo, &DiffSource::WorkingTreeVsIndex, &paths)?.context("no entity")?;
    let text = patch(repo, false, &request(&id, &[], Stage), &paths)?.text;
    ensure_stage_matches_apply(repo, &request(&id, &[], Stage), &paths, &text)
}

/// `stage_with` a setup of git commands.
fn stage_after(commands: &[&[&str]]) -> Result<(IndexShape, IndexShape)> {
    stage_with(|repo| {
        for args in commands {
            git(repo, args)?;
        }
        Ok(())
    })
}

#[test]
fn stage_writes_the_index_git_does() -> Result<()> {
    let (applied, staged) = stage_after(&[])?;
    assert_eq!(staged, applied);
    Ok(())
}

#[test]
fn stage_keeps_a_v4_index() -> Result<()> {
    let (applied, staged) = stage_after(&[&["update-index", "--index-version", "4"]])?;
    assert_eq!(applied.version, 4);
    assert_eq!(staged, applied);
    Ok(())
}

/// gix can't write the `link` extension, so a split index comes back whole,
/// and git splits it again on its next write.
#[test]
fn stage_writes_a_split_index_whole() -> Result<()> {
    let (applied, staged) = stage_after(&[&["update-index", "--split-index"]])?;
    assert!(applied.split);
    assert_eq!(
        IndexShape {
            split: true,
            ..staged
        },
        applied
    );
    Ok(())
}

#[test]
fn stage_keeps_the_untracked_cache() -> Result<()> {
    let (applied, staged) = stage_after(&[
        &["config", "core.untrackedCache", "true"],
        &["update-index", "--untracked-cache"],
        &["status"],
    ])?;
    assert!(applied.untracked_cache);
    assert_eq!(staged, applied);
    Ok(())
}

#[test]
fn stage_skips_the_hash_as_configured() -> Result<()> {
    let (applied, staged) = stage_after(&[&["config", "index.skipHash", "true"]])?;
    assert!(!applied.hashed);
    assert_eq!(staged, applied);
    // `feature.manyFiles` also turns on `core.untrackedCache`, for which git
    // adds an empty untracked cache to the index it writes; gix doesn't, and
    // git adds it on its next write.
    let (applied, staged) = stage_after(&[&["config", "feature.manyFiles", "true"]])?;
    assert!(!applied.hashed);
    assert_eq!(
        IndexShape {
            untracked_cache: true,
            ..staged
        },
        applied
    );
    Ok(())
}

#[test]
fn stage_keeps_resolve_undo_data() -> Result<()> {
    let (applied, staged) = stage_with(|repo| {
        let mut conflict = String::new();
        for (stage, text) in [(1, "base\n"), (2, "ours\n"), (3, "theirs\n")] {
            let id = git_with_input(repo, &["hash-object", "-w", "--stdin"], text)?;
            conflict += &format!("100644 {} {stage}\tresolved.txt\n", id.trim());
        }
        git_with_input(repo, &["update-index", "--index-info"], &conflict)?;
        fs::write(repo.join("resolved.txt"), "resolved\n")?;
        git(repo, &["add", "resolved.txt"])?;
        Ok(())
    })?;
    assert!(applied.resolve_undo);
    assert_eq!(staged, applied);
    Ok(())
}

#[test]
fn stage_keeps_a_sparse_index() -> Result<()> {
    let (applied, staged) = stage_with(|repo| {
        fs::create_dir(repo.join("outside"))?;
        fs::write(repo.join("outside/file.txt"), "outside\n")?;
        git(repo, &["add", "outside"])?;
        git(
            repo,
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-m",
                "outside",
            ],
        )?;
        git(
            repo,
            &["sparse-checkout", "set", "--cone", "--sparse-index", "src"],
        )?;
        Ok(())
    })?;
    assert!(applied.sparse);
    assert_eq!(staged, applied);
    Ok(())
}

#[cfg(unix)]
#[test]
fn stage_writes_the_index_with_shared_permissions() -> Result<()> {
    let (applied, staged) = stage_after(&[&["config", "core.sharedRepository", "0666"]])?;
    assert_eq!(applied.mode, 0o666);
    assert_eq!(staged, applied);
    Ok(())
}

/// Like `git apply --cached`, `stage` waits for no one: another process
/// holding `index.lock` makes it fail, and leaves the index as it was.
#[test]
fn stage_refuses_a_locked_index() -> Result<()> {
    let test_repo = TestRepo::unstaged("cart")?;
    let repo = test_repo.path();
    let paths = [changed_paths(repo)?
        .into_iter()
        .next()
        .context("no change")?];
    let id = first_entity(repo, &DiffSource::WorkingTreeVsIndex, &paths)?.context("no entity")?;
    let before = fs::read(repo.join(".git/index"))?;
    fs::write(repo.join(".git/index.lock"), "")?;
    let error = stage(repo, &request(&id, &[], Stage), &paths)
        .err()
        .context("stage wrote a locked index")?;
    assert!(format!("{error:#}").contains("index.lock"), "{error:#}");
    assert_eq!(fs::read(repo.join(".git/index"))?, before);
    Ok(())
}
