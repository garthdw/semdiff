use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use git2::DiffFormat;
use semdiff_core::{DiffSource, FileStatus, Report, diff_contents, staging_contents};
use semdiff_render::{
    Collapse, Colors, ExternalDiff, Icons, ImageMode, RenderOptions, Rgb, SyntaxMode, Theme, render,
};
use semdiff_test_support::{TestRepo, every_language, fixture, fixture_files, git, strip_colors};
use tempfile::TempDir;

fn diff(directory: &Path, source: &DiffSource, pathspecs: &[String]) -> Result<Report> {
    semdiff_core::diff(&every_language(), directory, source, pathspecs)
}

fn render_patch_stream(directory: &Path, input: &str, options: &RenderOptions) -> String {
    semdiff_render::render_patch_stream(&every_language(), directory, input, options)
}

fn range_report(case: &str) -> Result<Report> {
    if let Some(files) = fixture_files(case)? {
        let languages = every_language();
        let files = files
            .into_iter()
            .map(|file| {
                diff_contents(
                    &languages,
                    Some((file.path.clone(), file.old)),
                    Some((file.path, file.new)),
                )
            })
            .collect();
        return Ok(Report {
            schema_version: 1,
            files,
            unmerged: Vec::new(),
        });
    }
    let test_repo = TestRepo::with_changes(case, false)?;
    test_repo.commit("after")?;
    diff(
        test_repo.path(),
        &DiffSource::from_args(false, Some("HEAD~1..HEAD"))?,
        &[],
    )
}

fn to_json(report: &Report) -> Result<serde_json::Value> {
    serde_json::to_value(report).context("serialize")
}

fn plain() -> RenderOptions {
    RenderOptions::default()
}

/// `snapshot_case`, the rendered view only, where another case already
/// records the format's report.
macro_rules! rendered_case {
    ($name:ident) => {
        #[test]
        fn $name() -> Result<()> {
            insta::assert_snapshot!(
                concat!(stringify!($name), "_rendered"),
                render(&range_report(stringify!($name))?, &plain())
            );
            Ok(())
        }
    };
}

macro_rules! snapshot_case {
    ($name:ident) => {
        #[test]
        fn $name() -> Result<()> {
            let report = range_report(stringify!($name))?;
            insta::assert_json_snapshot!(report);
            insta::assert_snapshot!(
                concat!(stringify!($name), "_rendered"),
                render(&report, &plain())
            );
            Ok(())
        }
    };
}

snapshot_case!(scoped_line_diff);
rendered_case!(data_comments_above);
snapshot_case!(cart);
snapshot_case!(reorder);
snapshot_case!(move_between_classes);
snapshot_case!(new_file);
snapshot_case!(deleted_file);
snapshot_case!(file_rename);
snapshot_case!(languages);
snapshot_case!(module_only);
snapshot_case!(container);
snapshot_case!(unsupported);
snapshot_case!(syntax_errors);
snapshot_case!(added_above_syntax_error);
snapshot_case!(salvaged_below_insert);
snapshot_case!(salvaged_beside_import);
snapshot_case!(salvaged_rewritten);
snapshot_case!(salvaged_between_additions);
snapshot_case!(container_formatting);
snapshot_case!(new_class);
snapshot_case!(token_removal);
snapshot_case!(broken_member);
snapshot_case!(broken_elsewhere);
snapshot_case!(syntax_error_elsewhere);
snapshot_case!(syntax_error_in_entity);
snapshot_case!(syntax_error_in_container);
snapshot_case!(syntax_error_at_root);
snapshot_case!(pure_deletion);
snapshot_case!(shared_hunk);
snapshot_case!(spread_hunks);
snapshot_case!(no_newline);
snapshot_case!(unit_hazards);
snapshot_case!(orphan_whitespace);
snapshot_case!(statement_after_function);
snapshot_case!(inline_replace);
snapshot_case!(module_encloses_entity);
snapshot_case!(comments_above);
snapshot_case!(comment_join);
snapshot_case!(move_and_edit);
snapshot_case!(moved_class_member_deleted);
snapshot_case!(lone_class_member_moved);
snapshot_case!(lone_class_member_twins);
snapshot_case!(moved_class_member_renamed);
snapshot_case!(entity_reindent);
snapshot_case!(reindent_block);
snapshot_case!(wrap_in_if);
snapshot_case!(import_after_doc);
snapshot_case!(wrap_two_statements);
snapshot_case!(wrap_around_twin);
snapshot_case!(class_indented_below_import);
snapshot_case!(edits_beside_syntax_error);
snapshot_case!(eof_line_beside_moves);
snapshot_case!(swapped_blocks);
snapshot_case!(eof_line_join);
snapshot_case!(eof_line_join_crlf);
snapshot_case!(wrap_aligned_elsewhere);
snapshot_case!(block_edited_beside_return);
snapshot_case!(comment_joins_entity);
snapshot_case!(block_added_beside_return);
snapshot_case!(move_reindent);
snapshot_case!(duplicate_lines);
snapshot_case!(block_before_twin);
snapshot_case!(tsx_import_moves);
snapshot_case!(module_around_move);
snapshot_case!(crlf_file);
snapshot_case!(comment_twins);
snapshot_case!(unchanged_twin);
snapshot_case!(identical_twin);
snapshot_case!(field_moves_out);
snapshot_case!(twin_members);
snapshot_case!(twin_order);
snapshot_case!(stray_semicolon);
snapshot_case!(twin_stray);
snapshot_case!(twin_ids);
snapshot_case!(twin_group_order);
snapshot_case!(twin_renamed_beside_name);
snapshot_case!(twin_beside_move);
snapshot_case!(reindent_after_move);
snapshot_case!(nested_in_statement);
snapshot_case!(comment_owner);
snapshot_case!(lead_rides);
snapshot_case!(statement_moves);
snapshot_case!(top_level_statements_move);
snapshot_case!(field_semicolon);
snapshot_case!(multiline_string);
snapshot_case!(whitespace_only);
rendered_case!(dependency_order);
snapshot_case!(rust_impl_moves);
snapshot_case!(rust_formatting);
snapshot_case!(rust_files);
snapshot_case!(rust_macros);
snapshot_case!(rust_test_module);
snapshot_case!(rust_inline_replace);
snapshot_case!(rust_multiline_string);
snapshot_case!(rust_syntax_errors);
snapshot_case!(rust_items);
snapshot_case!(rust_cart);
snapshot_case!(rust_comments);
snapshot_case!(go_cart);
snapshot_case!(go_signature);
snapshot_case!(go_methods);
snapshot_case!(go_method_retype);
snapshot_case!(go_fields);
snapshot_case!(go_imports);
snapshot_case!(go_consts);
snapshot_case!(go_formatting);
snapshot_case!(go_files);
snapshot_case!(go_test);
snapshot_case!(go_inline_replace);
snapshot_case!(go_multiline_string);
snapshot_case!(go_syntax_errors);
snapshot_case!(go_comments);
snapshot_case!(py_cart);
snapshot_case!(py_signature);
snapshot_case!(py_methods);
snapshot_case!(py_decorators);
snapshot_case!(py_docstring);
snapshot_case!(py_imports);
snapshot_case!(py_consts);
snapshot_case!(py_formatting);
snapshot_case!(py_dedent);
snapshot_case!(py_files);
snapshot_case!(py_test);
snapshot_case!(py_inline_replace);
snapshot_case!(py_syntax_errors);
snapshot_case!(py_strings);
snapshot_case!(py_multiline_string);
snapshot_case!(py_hazards);
snapshot_case!(py_missing_colon);
snapshot_case!(py_comments);
snapshot_case!(py_nested);
snapshot_case!(py_single_line);
snapshot_case!(go_type_rename);
snapshot_case!(rust_type_rename);
snapshot_case!(rust_reflow_units);
snapshot_case!(rust_kept_one_side);
snapshot_case!(rust_condition_edits);
snapshot_case!(rust_rewritten_branch);
snapshot_case!(rust_edits_beside_lines);
snapshot_case!(rust_interwoven_statements);
snapshot_case!(rust_one_line_body);
snapshot_case!(one_line_body);
snapshot_case!(one_line_class_member_moved);
snapshot_case!(go_one_line_body);
snapshot_case!(go_import_insert);
snapshot_case!(import_insert);
snapshot_case!(swift_cart);
snapshot_case!(swift_overloads);
snapshot_case!(swift_extensions);
snapshot_case!(swift_moves);
snapshot_case!(swift_formatting);
snapshot_case!(swift_syntax_errors);
snapshot_case!(swift_swiftui);
snapshot_case!(swift_test);
snapshot_case!(swift_signature);
snapshot_case!(lua_cart);
snapshot_case!(lua_rename);
snapshot_case!(lua_table_rename);
snapshot_case!(lua_nested);
snapshot_case!(lua_fields);
snapshot_case!(lua_requires);
snapshot_case!(lua_local);
snapshot_case!(lua_formatting);
snapshot_case!(lua_files);
snapshot_case!(lua_inline_replace);
snapshot_case!(lua_syntax_errors);
snapshot_case!(lua_test);
snapshot_case!(lua_comments);
snapshot_case!(ferric_fields);
rendered_case!(ferric_moves);
rendered_case!(ferric_list_moves);
rendered_case!(ferric_repeated_kinds);
rendered_case!(ferric_repeated_kinds_one_line);
rendered_case!(ferric_bookshop);

#[test]
fn a_collapsed_deleted_entity_dedents_like_its_siblings() -> Result<()> {
    let options = RenderOptions {
        collapse: Collapse {
            deleted: true,
            ..Collapse::default()
        },
        ..plain()
    };
    let text = render(&range_report("ferric_bookshop")?, &options);
    assert!(
        text.contains("\n- style { direction: \"column\"; gap: 4; }\n"),
        "{text}"
    );
    Ok(())
}

#[test]
fn fields_in_one_block_line_up_with_and_without_units() -> Result<()> {
    let text = render(&range_report("ferric_bookshop")?, &osc1717());
    let shown = without_records(&text);
    let columns: Vec<Option<usize>> = ["type:", "text:", "style {"]
        .iter()
        .map(|field| {
            shown
                .lines()
                .find_map(|line| line.find(field).map(|at| line[..at].chars().count()))
        })
        .collect();
    assert!(
        columns
            .iter()
            .all(|column| column.is_some() && *column == columns[0]),
        "{columns:?}\n{shown}"
    );
    Ok(())
}

/// `text` without its OSC records.
fn without_records(text: &str) -> String {
    let mut shown = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("\x1b]") {
        shown.push_str(&rest[..start]);
        rest = rest[start..]
            .find('\x07')
            .map_or("", |end| &rest[start + end + 1..]);
    }
    shown.push_str(rest);
    shown
}

snapshot_case!(json_dependency_bump);
snapshot_case!(json_keys);
snapshot_case!(json_keys_rows);
snapshot_case!(json_arrays);
snapshot_case!(json_rename_reorder);
snapshot_case!(json_reflow);
snapshot_case!(json_reindent);
snapshot_case!(json_syntax_error);
snapshot_case!(json_comments);
snapshot_case!(yaml_template_syntax_error);
snapshot_case!(yaml_workflow);
snapshot_case!(yaml_anchors);
snapshot_case!(yaml_multidoc);
snapshot_case!(yaml_keys_rows);
snapshot_case!(yaml_comment_rows);
snapshot_case!(toml_dependency_bump);
snapshot_case!(toml_tables);
snapshot_case!(toml_dotted_keys);
snapshot_case!(toml_array_tables_added);
snapshot_case!(toml_array_tables_removed);
snapshot_case!(toml_array_tables_mixed);
snapshot_case!(toml_arrays);
snapshot_case!(toml_comments);
snapshot_case!(toml_syntax_error);
snapshot_case!(css_cart);
snapshot_case!(css_selectors);
snapshot_case!(css_duplicate_selectors);
snapshot_case!(css_declaration_order);
snapshot_case!(css_rule_order);
snapshot_case!(css_one_line_rules_moved);
snapshot_case!(css_move_into_media);
snapshot_case!(css_formatting);
snapshot_case!(css_comments);
snapshot_case!(css_syntax_error);
snapshot_case!(css_error_in_head);
snapshot_case!(md_prose);
snapshot_case!(md_headings);
snapshot_case!(md_code_block);
snapshot_case!(md_front_matter);
snapshot_case!(md_table_cell);
snapshot_case!(ts_reindent);
snapshot_case!(html_attrs);
snapshot_case!(html_inline_tags);
snapshot_case!(html_sibling_added);
snapshot_case!(html_tag_renamed);
snapshot_case!(html_wrap_text);
snapshot_case!(html_nav_moved);
snapshot_case!(html_inline_space);
snapshot_case!(html_optional_tags);
snapshot_case!(html_pre);
snapshot_case!(html_reflow_neighbours);
snapshot_case!(html_reformat);
snapshot_case!(html_script);
snapshot_case!(html_shop);
snapshot_case!(html_strings);
snapshot_case!(html_syntax_error);
snapshot_case!(html_template);
snapshot_case!(html_units);
snapshot_case!(html_wrap);
snapshot_case!(html_wrap_edited);
snapshot_case!(html_wrap_entities);
snapshot_case!(shell_cart);
snapshot_case!(shell_functions);
snapshot_case!(shell_formatting);
snapshot_case!(shell_module);
snapshot_case!(shell_strings);
snapshot_case!(shell_syntax_error);
snapshot_case!(shell_hashbang);
snapshot_case!(csharp_cart);
snapshot_case!(csharp_overloads);
snapshot_case!(csharp_file_scoped_namespace);
snapshot_case!(csharp_moves);
snapshot_case!(csharp_formatting);
snapshot_case!(csharp_directives);
snapshot_case!(csharp_test);
snapshot_case!(csharp_syntax_errors);
snapshot_case!(csharp_async_argument);
snapshot_case!(cpp_cart);
snapshot_case!(cpp_header);
snapshot_case!(cpp_moves);
snapshot_case!(cpp_formatting);
snapshot_case!(cpp_macros);
snapshot_case!(cpp_test);
snapshot_case!(cpp_syntax_errors);
snapshot_case!(just_cart);
snapshot_case!(just_moves);
snapshot_case!(just_formatting);
snapshot_case!(just_script);
snapshot_case!(just_syntax_errors);
snapshot_case!(make_cart);
snapshot_case!(make_moves);
snapshot_case!(make_formatting);
snapshot_case!(make_conditional);
snapshot_case!(make_syntax_errors);
snapshot_case!(wgsl_light);
snapshot_case!(wgsl_moves);
snapshot_case!(wgsl_formatting);
snapshot_case!(wgsl_wrap);
snapshot_case!(wgsl_preprocessor);
snapshot_case!(wgsl_syntax_errors);
snapshot_case!(dockerfile_cart);
snapshot_case!(dockerfile_moves);
snapshot_case!(dockerfile_formatting);
snapshot_case!(dockerfile_heredoc);
snapshot_case!(dockerfile_syntax_errors);
snapshot_case!(wesl_imports);
snapshot_case!(tsx_attrs);
snapshot_case!(flow_cart);
snapshot_case!(tsx_wrap);
snapshot_case!(tsx_reformat);
snapshot_case!(tsx_reflow_neighbours);
snapshot_case!(tsx_value_in_reflow);
snapshot_case!(tsx_edits);
snapshot_case!(tsx_strings);
snapshot_case!(tsx_objects);
snapshot_case!(tsx_reorder);
snapshot_case!(statement_past_block);
snapshot_case!(statement_past_nested_function);
snapshot_case!(changed_statement_moves);
snapshot_case!(blank_lines_beside_units);
snapshot_case!(rust_blank_lines_beside_members);
snapshot_case!(extract_argument);
snapshot_case!(extract_argument_beside_edit);
snapshot_case!(extract_last_argument);
snapshot_case!(reorder_beside_twin);
snapshot_case!(same_opening_sizes);
snapshot_case!(wrap_beside_try);
snapshot_case!(move_across_units);
snapshot_case!(reflow_with_comma);
snapshot_case!(empty_block_moved_up);
snapshot_case!(edited_lines_swap);
snapshot_case!(edited_beside_replaced);
snapshot_case!(edited_beside_more_lines);
snapshot_case!(reflow_join_comma);
snapshot_case!(joined_without_argument);
snapshot_case!(renamed_beside_new_namesake);
snapshot_case!(renamed_class_beside_namesakes);
snapshot_case!(list_beside_added_list);
snapshot_case!(stray_doc_comment_opener);

fn moved(case: &str) -> Result<Vec<String>> {
    let report = range_report(case)?;
    Ok(report
        .files
        .iter()
        .flat_map(|file| &file.entities)
        .filter(|entity| entity.moved)
        .map(|entity| entity.id.clone())
        .collect())
}

#[test]
fn a_broken_member_header_does_not_move_its_siblings() -> Result<()> {
    let moved = moved("broken_member")?;
    assert!(moved.is_empty(), "{moved:?}");
    Ok(())
}

#[test]
fn a_sibling_that_keeps_its_line_is_not_the_one_moved() -> Result<()> {
    let moved = moved("comment_twins")?;
    assert_eq!(moved, ["src/c.ts::variable::b"]);
    Ok(())
}

#[test]
fn renaming_a_module_table_does_not_move_its_functions() -> Result<()> {
    let moved = moved("lua_table_rename")?;
    assert!(moved.is_empty(), "{moved:?}");
    Ok(())
}

#[test]
fn every_source_gives_the_same_report_as_a_range() -> Result<()> {
    for case in [
        "cart",
        "reorder",
        "move_between_classes",
        "container",
        "unsupported",
        "syntax_errors",
    ] {
        let expected = to_json(&range_report(case)?)?;
        let test_repo = TestRepo::with_changes(case, false)?;
        let worktree = diff(test_repo.path(), &DiffSource::WorkingTreeVsIndex, &[])?;
        assert_eq!(to_json(&worktree)?, expected, "worktree vs index: {case}");

        test_repo.stage_all()?;
        let staged = diff(test_repo.path(), &DiffSource::Staged(None), &[])?;
        assert_eq!(to_json(&staged)?, expected, "staged: {case}");

        let commit = diff(
            test_repo.path(),
            &DiffSource::WorkingTreeVsCommit("HEAD".into()),
            &[],
        )?;
        assert_eq!(to_json(&commit)?, expected, "worktree vs commit: {case}");
    }
    Ok(())
}

#[test]
fn staged_with_unborn_head_lists_everything_as_added() -> Result<()> {
    let test_repo = TestRepo::new()?;
    test_repo.set_worktree(&fixture("new_file", "after"))?;
    test_repo.stage_all()?;
    let report = diff(test_repo.path(), &DiffSource::Staged(None), &[])?;
    insta::assert_json_snapshot!(report);
    Ok(())
}

#[test]
fn pathspecs_filter_files() -> Result<()> {
    let test_repo = TestRepo::with_changes("unsupported", false)?;
    let report = diff(
        test_repo.path(),
        &DiffSource::WorkingTreeVsIndex,
        &["notes.txt".to_owned()],
    )?;
    let paths: Vec<&str> = report.files.iter().map(|file| file.path.as_str()).collect();
    assert_eq!(paths, ["notes.txt"]);
    Ok(())
}

#[test]
fn pathspecs_are_relative_to_the_current_directory() -> Result<()> {
    let test_repo = TestRepo::with_changes("reorder", false)?;
    let report = diff(
        &test_repo.path().join("src"),
        &DiffSource::WorkingTreeVsIndex,
        &["util.ts".to_owned()],
    )?;
    assert_eq!(report.files.len(), 1);
    Ok(())
}

/// Each changed file as `git diff --name-status` prints it.
fn name_status(report: &Report) -> String {
    report
        .files
        .iter()
        .map(|file| match (file.status, &file.old_path) {
            (FileStatus::Renamed, Some(old)) => format!("R\t{old}\t{}\n", file.path),
            (FileStatus::Added, _) => format!("A\t{}\n", file.path),
            (FileStatus::Deleted, _) => format!("D\t{}\n", file.path),
            _ => format!("M\t{}\n", file.path),
        })
        .collect()
}

#[cfg(unix)]
#[test]
fn the_changed_files_are_those_git_lists() -> Result<()> {
    changed_files_are_those_git_lists("--object-format=sha1")
}

#[cfg(unix)]
#[test]
fn the_changed_files_are_those_git_lists_with_sha256() -> Result<()> {
    changed_files_are_those_git_lists("--object-format=sha256")
}

#[cfg(unix)]
#[test]
fn the_changed_files_are_those_git_lists_with_reftables() -> Result<()> {
    changed_files_are_those_git_lists("--ref-format=reftable")
}

/// In a repository, and a submodule of it, that `git init <format>` makes.
#[cfg(unix)]
fn changed_files_are_those_git_lists(format: &str) -> Result<()> {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let commit = |directory: &Path, message: &str| {
        git(
            directory,
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--quiet",
                "--all",
                "--message",
                message,
            ],
        )
    };
    let module = TempDir::new()?;
    git(module.path(), &["init", "--quiet", format])?;
    fs::write(module.path().join("a.txt"), "a\n")?;
    git(module.path(), &["add", "."])?;
    commit(module.path(), "base")?;
    let ref_format = format!(
        "--ref-format={}",
        git(module.path(), &["rev-parse", "--show-ref-format"])?.trim()
    );

    let directory = TempDir::new()?;
    let root = directory.path();
    let git = |args: &[&str]| git(root, args);
    git(&["init", "--quiet", format])?;
    let write = |path: &str, text: &str| fs::write(root.join(path), text);
    let text = |name: &str| format!("{name}\n{}", "the same line\n".repeat(20));
    fs::create_dir(root.join("sub"))?;
    for name in [
        "deleted",
        "edited",
        "mode",
        "moved",
        "staged",
        "sub/edited",
        "type",
        "undone",
        "unstaged",
    ] {
        write(name, &text(name))?;
    }
    write("empty", "")?;
    let url = module.path().to_string_lossy();
    git(&["add", "."])?;
    write("edited", &text("edited early"))?;
    for (source, expected) in [
        (
            DiffSource::Staged(None),
            git(&["ls-files"])?.lines().count(),
        ),
        (DiffSource::WorkingTreeVsIndex, 1),
    ] {
        let files = diff(root, &source, &[])?.files.len();
        assert_eq!(files, expected, "{source:?} without commits or submodules");
    }
    write("edited", &text("edited"))?;

    for path in ["module", "module-edited"] {
        git(&[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "--quiet",
            "add",
            // Accepted by `git submodule add` as by `git init`.
            &ref_format,
            &url,
            path,
        ])?;
    }
    git(&["add", "."])?;
    commit(root, "base")?;

    fs::remove_file(root.join("deleted"))?;
    write("edited", &text("changed"))?;
    write("sub/edited", &text("changed"))?;
    fs::set_permissions(root.join("mode"), fs::Permissions::from_mode(0o755))?;
    fs::remove_file(root.join("type"))?;
    symlink("edited", root.join("type"))?;
    git(&["mv", "staged", "staged-moved"])?;
    git(&["mv", "empty", "empty-moved"])?;
    fs::rename(root.join("moved"), root.join("moved-unstaged"))?;
    write("intended", "new\n")?;
    git(&["add", "--intent-to-add", "moved-unstaged", "intended"])?;
    write("undone", &text("changed"))?;
    write("gone", "new\n")?;
    git(&["add", "undone", "gone"])?;
    write("undone", &text("undone"))?;
    fs::remove_file(root.join("gone"))?;
    git(&["rm", "--quiet", "--cached", "unstaged"])?;
    write("untracked", "new\n")?;
    write("module/untracked", "new\n")?;
    write("module-edited/a.txt", "b\n")?;

    let assert_same_files = |source: DiffSource, arguments: &[&str]| -> Result<()> {
        for pathspec in ["", ".", "sub", "*edited", ":(glob)*edited", ":!sub"] {
            let pathspecs: Vec<_> = Some(pathspec)
                .filter(|pathspec| !pathspec.is_empty())
                .into_iter()
                .collect();
            let listed = git(&[
                &["diff", "--name-status", "--find-renames", "--no-ext-diff"],
                arguments,
                &["--"],
                &pathspecs,
            ]
            .concat())?
            .lines()
            .map(|line| {
                // Without the similarity of a rename (`R100`).
                let (status, paths) = line.split_once('\t').unwrap_or_default();
                let status = status.trim_end_matches(char::is_numeric).replace('T', "M");
                format!("{status}\t{paths}\n")
            })
            .collect::<String>();
            let pathspecs: Vec<_> = pathspecs.into_iter().map(str::to_owned).collect();
            let report = diff(root, &source, &pathspecs)?;
            assert_eq!(name_status(&report), listed, "{source:?} {pathspec}");
        }
        Ok(())
    };
    assert_same_files(DiffSource::WorkingTreeVsIndex, &[])?;
    assert_same_files(DiffSource::Staged(None), &["--cached"])?;
    let head = || "HEAD".to_owned();
    assert_same_files(DiffSource::WorkingTreeVsCommit(head()), &["HEAD"])?;

    git(&["branch", "start"])?;
    commit(root, "changed")?;
    let (from, to) = ("start".to_owned(), head());
    assert_same_files(
        DiffSource::Range {
            from: "HEAD~1".to_owned(),
            to: head(),
        },
        &["HEAD~1", "HEAD"],
    )?;
    assert_same_files(DiffSource::MergeBase { from, to }, &["start...HEAD"])?;
    let error = diff(root, &DiffSource::Staged(Some("missing".to_owned())), &[])
        .expect_err("there is no such revision");
    assert_eq!(error.to_string(), "unknown revision missing");
    Ok(())
}

#[test]
fn cart_renders_in_each_theme() -> Result<()> {
    let report = range_report("cart")?;
    for (name, theme) in [("dark", Theme::Dark), ("light", Theme::Light)] {
        let options = RenderOptions {
            color: true,
            theme,
            ..plain()
        };
        insta::assert_snapshot!(
            format!("cart_renders_in_{name}_colour"),
            render(&report, &options).replace('\x1b', "␛")
        );
    }
    Ok(())
}

#[test]
fn nerd_icons_replace_the_change_symbols_in_the_file_header() -> Result<()> {
    let options = RenderOptions {
        icons: Icons::Nerd,
        ..plain()
    };
    let text = render(&range_report("cart")?, &options);
    insta::assert_snapshot!(visible(&text));
    Ok(())
}

#[test]
fn colour_overrides_replace_the_theme_colours() -> Result<()> {
    let options = RenderOptions {
        color: true,
        colors: Colors {
            removed_emphasis: Some(Rgb(1, 2, 3)),
            added_foreground: Some(Rgb(0x11, 0x22, 0x33)),
            ..Colors::default()
        },
        ..plain()
    };
    let text = render(&range_report("token_removal")?, &options);
    assert!(text.contains("\x1b[48;2;1;2;3;9m"), "removed emphasis");
    assert!(!text.contains("48;2;163;48;60"), "dark default replaced");

    let options = RenderOptions {
        color: true,
        colors: Colors {
            moved_foreground: Some(Rgb(1, 2, 3)),
            renamed_foreground: Some(Rgb(4, 5, 6)),
            ..Colors::default()
        },
        ..plain()
    };
    let text = render(&range_report("cart")?, &options);
    assert!(text.contains("\x1b[2;38;2;1;2;3m‹"), "moved from");
    assert!(text.contains("\x1b[38;2;1;2;3m›"), "moved to");
    assert!(text.contains("\x1b[38;2;4;5;6m renamed"), "renamed header");
    Ok(())
}

#[test]
fn the_marker_of_an_edited_line_says_whether_it_gained_or_lost_text() {
    let (gained, lost, mixed) = (Rgb(1, 2, 3), Rgb(4, 5, 6), Rgb(7, 8, 9));
    let cases = [
        ("call(first);\n", "call(first, second);\n", gained),
        ("call(first, second);\n", "call(first);\n", lost),
        ("call(first, second);\n", "call(first, third);\n", mixed),
        // Two lines joined into one.
        (
            "call(first,\n  second, third);\n",
            "call(first, third);\n",
            lost,
        ),
    ];
    let modes = [
        SyntaxMode::Off,
        SyntaxMode::Added,
        SyntaxMode::All,
        SyntaxMode::Faded,
    ];
    for (old, new, Rgb(red, green, blue)) in cases {
        for syntax in modes {
            for emphasis in [true, false] {
                let options = RenderOptions {
                    color: true,
                    syntax,
                    emphasis,
                    colors: Colors {
                        added_foreground: Some(gained),
                        removed_foreground: Some(lost),
                        mixed_foreground: Some(mixed),
                        ..Colors::default()
                    },
                    ..plain()
                };
                let side = |text: &str| Some(("call.ts".to_owned(), text.as_bytes().to_vec()));
                let report = Report {
                    schema_version: 1,
                    files: vec![diff_contents(&every_language(), side(old), side(new))],
                    unmerged: Vec::new(),
                };
                let text = render(&report, &options);
                assert!(
                    text.contains(&format!("\x1b[38;2;{red};{green};{blue}m~")),
                    "{old:?} to {new:?}, {syntax:?}, emphasis {emphasis}: {text:?}"
                );
            }
        }
    }
}

#[test]
fn collapse_toggles_show_the_body_of_each_kind_of_unchanged_entity() -> Result<()> {
    let cases = [
        (
            "cart",
            "renamed",
            Collapse {
                renamed: false,
                ..Collapse::default()
            },
        ),
        (
            "cart",
            "formatting",
            Collapse {
                formatting: false,
                ..Collapse::default()
            },
        ),
        (
            "reorder",
            "moved",
            Collapse {
                moved: false,
                ..Collapse::default()
            },
        ),
    ];
    for (case, name, collapse) in cases {
        let options = RenderOptions {
            collapse,
            ..plain()
        };
        insta::assert_snapshot!(
            format!("{case}_expanded_{name}"),
            render(&range_report(case)?, &options)
        );
    }
    Ok(())
}

#[test]
fn a_deleted_entity_shows_every_line_unless_collapsed() -> Result<()> {
    let report = range_report("cart")?;
    let text = render(&report, &plain());
    assert!(
        text.contains(
            "── L8–10 deleted\n\
             - export function legacyTotal(items: Item[]): number {\n\
             -   return items.reduce((sum, item) => sum + item.price, 0);\n\
             - }\n"
        ),
        "{text}"
    );
    let options = RenderOptions {
        collapse: Collapse {
            deleted: true,
            ..Collapse::default()
        },
        ..plain()
    };
    assert!(
        render(&report, &options)
            .contains("- export function legacyTotal(items: Item[]): number { … 3 lines\n")
    );
    Ok(())
}

#[test]
fn a_lone_class_leaves_out_a_member_shown_as_moved() -> Result<()> {
    // `area` moved out of the deleted `Square`, `label` into the added `Triangle`.
    let text = render(&range_report("lone_class_member_moved")?, &plain());
    for (marker, code) in [('-', "return side * side;"), ('+', "return \"shape\";")] {
        assert!(
            !text
                .lines()
                .any(|row| row.starts_with(marker) && row.ends_with(code)),
            "{marker} {code}\n{text}"
        );
    }
    assert!(text.contains("-     return 4 * side;\n"), "{text}");
    assert!(text.contains("+     return 3;\n"), "{text}");
    assert!(
        text.contains("- export class Square {\n  ⋯ area, moved to Circle\n- \n"),
        "{text}"
    );
    assert!(
        text.contains("+ export class Triangle {\n  ⋯ label, moved from Circle\n+ \n"),
        "{text}"
    );
    Ok(())
}

#[test]
fn twins_left_out_of_a_lone_class_each_have_a_row() -> Result<()> {
    let text = render(&range_report("lone_class_member_twins")?, &plain());
    let block =
        "- export class Twins {\n  ⋯ z, moved to Keep L6\n- \n  ⋯ z, moved to Keep L10\n- }\n";
    assert!(text.contains(block), "{text}");
    Ok(())
}

#[test]
fn a_folded_deleted_class_leaves_a_moved_member_out_of_its_count() -> Result<()> {
    let options = RenderOptions {
        collapse: Collapse {
            deleted: true,
            ..Collapse::default()
        },
        ..plain()
    };
    let text = render(&range_report("lone_class_member_moved")?, &options);
    assert!(
        text.contains("- export class Square { … 6 lines\n"),
        "{text}"
    );
    Ok(())
}

#[test]
fn loss_only_lines_are_neutral_with_struck_through_removals() -> Result<()> {
    let report = range_report("token_removal")?;
    for (name, theme) in [("dark", Theme::Dark), ("light", Theme::Light)] {
        let options = RenderOptions {
            color: true,
            theme,
            ..plain()
        };
        insta::assert_snapshot!(
            format!("token_removal_{name}_colour"),
            render(&report, &options).replace('\x1b', "␛")
        );
    }
    Ok(())
}

#[test]
fn without_emphasis_only_the_changed_spans_are_coloured() -> Result<()> {
    let options = RenderOptions {
        color: true,
        emphasis: false,
        ..plain()
    };
    for case in ["cart", "token_removal", "inline_replace"] {
        insta::assert_snapshot!(
            format!("{case}_without_emphasis"),
            render(&range_report(case)?, &options).replace('\x1b', "␛")
        );
    }
    Ok(())
}

#[test]
fn a_replaced_span_is_one_line_in_the_line_diff_fallback_too() -> Result<()> {
    let options = RenderOptions {
        color: true,
        ..plain()
    };
    let text = render(&range_report("unsupported")?, &options);
    insta::assert_snapshot!(text.replace('\x1b', "␛"));
    Ok(())
}

#[test]
fn a_replaced_span_is_one_row_with_one_span_record() -> Result<()> {
    let text = render(&range_report("inline_replace")?, &osc1717());
    insta::assert_snapshot!(visible(&text));
    Ok(())
}

#[test]
fn context_option_limits_unchanged_lines() -> Result<()> {
    let options = RenderOptions {
        context: 0,
        ..plain()
    };
    let text = render(&range_report("cart")?, &options);
    assert!(text.contains("  }\n~     this.items.push"));
    let text = render(&range_report("container")?, &options);
    assert!(
        text.contains("{+extends Base+} {\n  ── Repo L2–4\n")
            && text.contains("      }\n  ⋯ 5 unchanged lines\n"),
        "{text}"
    );
    assert_eq!(text.matches("── Repo L2–4").count(), 1, "{text}");
    Ok(())
}

fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

const HEX: &str = "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391";
const ZEROS: &str = "0000000000000000000000000000000000000000";

#[test]
fn external_diff_args_are_recognised() {
    let modified = args(&[
        "a.ts", "/tmp/old", HEX, "100644", "/tmp/new", ZEROS, "100644",
    ]);
    assert!(ExternalDiff::parse(&modified).is_some());

    let added = args(&["a.ts", "/dev/null", ".", ".", "/tmp/new", HEX, "100644"]);
    assert!(ExternalDiff::parse(&added).is_some());

    let renamed = args(&[
        "old.ts",
        "/tmp/old",
        HEX,
        "100644",
        "/tmp/new",
        HEX,
        "100644",
        "new.ts",
        "similarity index 90%",
    ]);
    assert!(ExternalDiff::parse(&renamed).is_some());

    // poorgit probes a renderer with 7-character hashes.
    let probe = args(&[
        "probe", "/tmp/a", "0000000", "100644", "/tmp/b", "0000000", "100644",
    ]);
    assert!(ExternalDiff::parse(&probe).is_some());
}

#[test]
fn other_args_are_not_an_external_diff() {
    assert!(ExternalDiff::parse(&[]).is_none());
    assert!(ExternalDiff::parse(&args(&["HEAD~1..HEAD"])).is_none());
    assert!(ExternalDiff::parse(&args(&["a", "b", "c", "d", "e", "f", "g"])).is_none());
    let eight = args(&[
        "a.ts", "/tmp/old", HEX, "100644", "/tmp/new", HEX, "100644", "x",
    ]);
    assert!(ExternalDiff::parse(&eight).is_none());
}

#[test]
fn external_diff_renders_like_the_git_diff() -> Result<()> {
    let directory = TempDir::new()?;
    let (old, new) = (
        directory.path().join("old.ts"),
        directory.path().join("new.ts"),
    );
    fs::copy(fixture("cart", "before").join("src/cart.ts"), &old)?;
    fs::copy(fixture("cart", "after").join("src/cart.ts"), &new)?;
    let (old, new) = (old.to_string_lossy(), new.to_string_lossy());
    let external = ExternalDiff::parse(&args(&[
        "src/cart.ts",
        &old,
        HEX,
        "100644",
        &new,
        ZEROS,
        "100644",
    ]))
    .context("not an external diff")?;
    assert_eq!(
        external.render(&every_language(), directory.path(), &plain())?,
        render(&range_report("cart")?, &plain())
    );
    Ok(())
}

#[test]
fn external_diff_renders_an_added_file() -> Result<()> {
    let new = fixture("new_file", "after").join("src/greeter.ts");
    let new = new.to_string_lossy();
    let external = ExternalDiff::parse(&args(&[
        "src/greeter.ts",
        "/dev/null",
        ".",
        ".",
        &new,
        HEX,
        "100644",
    ]))
    .context("not an external diff")?;
    let outside_any_repository = TempDir::new()?;
    let text = external.render(&every_language(), outside_any_repository.path(), &plain())?;
    assert!(text.starts_with("src/greeter.ts · TypeScript · new file\n"));
    Ok(())
}

fn patch_text(diff: &git2::Diff) -> Result<String> {
    let mut text = String::new();
    diff.print(DiffFormat::Patch, |_, _, line| {
        if matches!(line.origin(), '+' | '-' | ' ') {
            text.push(line.origin());
        }
        text.push_str(&String::from_utf8_lossy(line.content()));
        true
    })?;
    Ok(text)
}

const COMMIT_HEADER: &str =
    "commit 0123456789abcdef\nAuthor: test <test@example.com>\n\n    after\n\n";

fn committed_patch(test_repo: &TestRepo) -> Result<String> {
    let tree_of = |revision: &str| -> Result<_> {
        Ok(test_repo.repo.revparse_single(revision)?.peel_to_tree()?)
    };
    let diff = test_repo.repo.diff_tree_to_tree(
        Some(&tree_of("HEAD~1")?),
        Some(&tree_of("HEAD")?),
        None,
    )?;
    patch_text(&diff)
}

#[test]
fn pager_renders_file_diffs_and_passes_the_rest_through() -> Result<()> {
    let test_repo = TestRepo::with_changes("cart", false)?;
    test_repo.commit("after")?;
    let input = format!("{COMMIT_HEADER}{}", committed_patch(&test_repo)?);
    let output = render_patch_stream(test_repo.path(), &input, &plain());
    let expected = format!(
        "{COMMIT_HEADER}{}",
        render(&range_report("cart")?, &plain())
    );
    assert_eq!(output, expected);
    Ok(())
}

#[test]
fn pager_colours_the_bars_of_a_diffstat() -> Result<()> {
    let outside_any_repository = TempDir::new()?;
    let stat = " a | b.rs => c.rs |  3 ++-\n gone.rs | 12 --\n new.rs | 1 +\n mode.sh | 0\n \
                image.png | Bin 0 -> 12 bytes\n 5 files changed, 3 insertions(+), 13 deletions(-)\n";
    // Neither a commit message nor a diff left as it is has one of its own.
    let rest = "\ncommit 0123456789abcdef\n\n    \x20quoted.rs | 1 +\n\n\
                diff --git a/data.bin b/data.bin\nindex deadbee..cafe123 100644\n\
                GIT binary patch\n x | 1 +\n";
    let input = format!("{stat}{rest}");
    let render = |options: &_| render_patch_stream(outside_any_repository.path(), &input, options);
    assert_eq!(render(&plain()), input);

    let options = RenderOptions {
        color: true,
        colors: Colors {
            added_foreground: Some(Rgb(1, 2, 3)),
            removed_foreground: Some(Rgb(4, 5, 6)),
            ..Colors::default()
        },
        ..plain()
    };
    let added = |bar| format!("\x1b[38;2;1;2;3m{bar}\x1b[0m");
    let removed = |bar| format!("\x1b[38;2;4;5;6m{bar}\x1b[0m");
    let expected = stat
        .replace("++-", &format!("{}{}", added("++"), removed("-")))
        .replace("12 --", &format!("12 {}", removed("--")))
        .replace("1 +", &format!("1 {}", added("+")));
    assert_eq!(render(&options), format!("{expected}{rest}"));
    Ok(())
}

/// The header of each file that the pager renders in `patch`.
fn pager_headers(patch: &str) -> Result<Vec<String>> {
    let outside_any_repository = TempDir::new()?;
    Ok(
        render_patch_stream(outside_any_repository.path(), patch, &plain())
            .lines()
            .filter(|line| line.contains(" · "))
            .map(str::to_owned)
            .collect(),
    )
}

#[test]
fn pager_reads_the_names_git_writes() -> Result<()> {
    for (names, path) in [
        ("a/src/a.txt b/src/a.txt", "src/a.txt"),
        ("a/a b/a b.txt b/a b/a b.txt", "a b/a b.txt"),
        ("i/src/a.txt w/src/a.txt", "src/a.txt"),
        ("src/a.txt src/a.txt", "src/a.txt"),
        ("a.txt a.txt", "a.txt"),
        (
            r#""a/src/caf\303\251 \"q\".txt" "b/src/caf\303\251 \"q\".txt""#,
            "src/café \"q\".txt",
        ),
    ] {
        let patch =
            format!("diff --git {names}\nindex deadbee..cafe123 100644\n@@ -1 +1 @@\n-a\n+b\n");
        assert_eq!(
            pager_headers(&patch)?,
            [format!("{path} · line diff")],
            "{names}"
        );
    }
    Ok(())
}

#[test]
fn pager_names_an_empty_new_file() -> Result<()> {
    let patch =
        "diff --git a/empty.txt b/empty.txt\nnew file mode 100644\nindex 0000000..e69de29\n";
    assert_eq!(pager_headers(patch)?, ["empty.txt · line diff · new file"]);
    Ok(())
}

#[test]
fn pager_leaves_a_binary_patch_without_its_blobs_unchanged() -> Result<()> {
    let outside_any_repository = TempDir::new()?;
    let patch = "diff --git a/data.bin b/data.bin\nindex deadbee..cafe123 100644\n\
                 GIT binary patch\ndelta 5\nMcmZQz00IC2\n\ndelta 5\nMcmZQz00IC2\n\n";
    assert_eq!(
        render_patch_stream(outside_any_repository.path(), patch, &plain()),
        patch
    );
    Ok(())
}

#[test]
fn pager_keeps_the_order_of_many_files_and_the_text_between() -> Result<()> {
    let mut patch = String::new();
    let mut expected = Vec::new();
    for number in 0..100 {
        if number % 7 == 0 {
            let commit = format!("commit {number:07x}abcdef");
            patch.push_str(&format!("{commit}\n\n    message\n\n"));
            expected.push(commit);
        }
        if number % 5 == 0 {
            // No `index` line, so left as it is.
            let header = format!("diff --git a/{number}.txt b/{number}.txt");
            patch.push_str(&format!("{header}\nold mode 100644\nnew mode 100755\n"));
            expected.push(header);
        } else {
            patch.push_str(&format!(
                "diff --git a/{number}.txt b/{number}.txt\nindex deadbee..cafe123 100644\n\
                 @@ -1 +1 @@\n-a\n+b\n"
            ));
            expected.push(format!("{number}.txt · line diff"));
        }
    }
    let outside_any_repository = TempDir::new()?;
    let output = render_patch_stream(outside_any_repository.path(), &patch, &plain());
    let markers: Vec<&str> = output
        .lines()
        .filter(|line| {
            line.contains(" · ") || line.starts_with("commit ") || line.starts_with("diff --git ")
        })
        .collect();
    assert_eq!(markers, expected);
    Ok(())
}

#[test]
fn pager_leaves_text_without_diffs_unchanged() {
    let input = "commit abc\n\n    message\n\n src/a.ts | 2 +-\n";
    assert_eq!(render_patch_stream(Path::new("."), input, &plain()), input);
}

#[test]
fn pager_reads_the_worktree_for_an_unstaged_diff() -> Result<()> {
    let test_repo = TestRepo::with_changes("cart", false)?;
    let patch = patch_text(&test_repo.repo.diff_index_to_workdir(None, None)?)?;
    let expected = render(&range_report("cart")?, &plain());
    assert_eq!(
        render_patch_stream(test_repo.path(), &patch, &plain()),
        expected
    );

    let zeroed = patch
        .lines()
        .map(|line| {
            match line
                .strip_prefix("index ")
                .and_then(|hashes| hashes.split_once(".."))
            {
                Some((old, rest)) => {
                    let mode = rest.split_once(' ').map_or("", |(_, mode)| mode);
                    format!("index {old}..0000000 {mode}")
                }
                None => line.to_owned(),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    assert_eq!(
        render_patch_stream(test_repo.path(), &zeroed, &plain()),
        expected
    );
    Ok(())
}

#[test]
fn pager_falls_back_to_the_hunks_when_a_blob_is_missing() -> Result<()> {
    let test_repo = TestRepo::with_changes("cart", false)?;
    test_repo.commit("after")?;
    let patch = committed_patch(&test_repo)?
        .lines()
        .map(|line| {
            if line.starts_with("index ") {
                "index deadbee..cafe123 100644".to_owned()
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    insta::assert_snapshot!(render_patch_stream(test_repo.path(), &patch, &plain()));
    Ok(())
}

#[test]
fn a_comment_above_a_data_entity_belongs_to_it() -> Result<()> {
    let text = render(&range_report("data_comments_above")?, &plain());
    assert!(!text.contains("top level"), "{text}");
    for added in [
        "+   // Seconds before a request gives up.\n+   \"timeout\": 30,\n",
        "+ # Seconds before a request gives up.\n+ timeout: 30\n",
        "+   # Ships it.\n+   deploy:\n",
        "+     // Builds things.\n+     new Worker : Unit {\n",
    ] {
        assert!(text.contains(added), "{added}\n{text}");
    }
    Ok(())
}

#[test]
fn pager_counts_the_lines_around_an_insertion_without_context() -> Result<()> {
    let test_repo = TestRepo::new()?;
    // `-U0`: an insertion's hunk starts at the old line before it.
    let patch = "diff --git a/notes.txt b/notes.txt\n\
                 index deadbee..cafe123 100644\n\
                 --- a/notes.txt\n\
                 +++ b/notes.txt\n\
                 @@ -3,0 +4,2 @@\n\
                 +four\n\
                 +five\n\
                 @@ -6 +8 @@\n\
                 -six\n\
                 +seven\n";
    let text = render_patch_stream(test_repo.path(), patch, &plain());
    assert!(
        text.contains("  ⋯ 3 unchanged lines\n+ four\n+ five\n  ⋯ 2 unchanged lines\n"),
        "{text}"
    );
    Ok(())
}

#[test]
fn pager_names_the_scope_of_each_hunk_like_the_range_diff() -> Result<()> {
    let test_repo = TestRepo::with_changes("scoped_line_diff", false)?;
    test_repo.commit("after")?;
    let patch = committed_patch(&test_repo)?;
    assert_eq!(
        render_patch_stream(test_repo.path(), &patch, &plain()),
        render(&range_report("scoped_line_diff")?, &plain())
    );
    Ok(())
}

#[test]
fn pager_reads_paths_that_git_quotes() -> Result<()> {
    let test_repo = TestRepo::new()?;
    fs::create_dir(test_repo.path().join("src"))?;
    let path = test_repo.path().join("src/café.ts");
    fs::copy(fixture("cart", "before").join("src/cart.ts"), &path)?;
    test_repo.commit("before")?;
    fs::copy(fixture("cart", "after").join("src/cart.ts"), &path)?;
    test_repo.commit("after")?;

    let patch = committed_patch(&test_repo)?;
    let quoted = ["a", "b"].into_iter().fold(patch, |patch, side| {
        patch.replace(
            &format!("{side}/src/café.ts"),
            &format!("\"{side}/src/caf\\303\\251.ts\""),
        )
    });
    assert!(quoted.contains("diff --git \"a/src/caf\\303\\251.ts\""));
    let expected = render(
        &diff(
            test_repo.path(),
            &DiffSource::from_args(false, Some("HEAD~1..HEAD"))?,
            &[],
        )?,
        &plain(),
    );
    assert!(expected.starts_with("src/café.ts · TypeScript"));
    assert_eq!(
        render_patch_stream(test_repo.path(), &quoted, &plain()),
        expected
    );
    Ok(())
}

#[test]
fn pager_renders_added_and_deleted_files_with_spaces_in_the_path() -> Result<()> {
    let test_repo = TestRepo::new()?;
    fs::create_dir(test_repo.path().join("src"))?;
    let source = fixture("cart", "before").join("src/cart.ts");
    fs::copy(&source, test_repo.path().join("src/old file.ts"))?;
    test_repo.commit("before")?;
    fs::remove_file(test_repo.path().join("src/old file.ts"))?;
    fs::copy(&source, test_repo.path().join("src/my file.ts"))?;
    test_repo.commit("after")?;

    let patch = committed_patch(&test_repo)?;
    assert!(patch.contains("diff --git a/src/my file.ts b/src/my file.ts"));
    let output = render_patch_stream(test_repo.path(), &patch, &plain());
    assert!(output.contains("src/my file.ts · TypeScript"), "{output}");
    assert!(output.contains("src/old file.ts · TypeScript"), "{output}");
    assert!(!output.contains("diff --git"), "{output}");
    Ok(())
}

fn osc1717() -> RenderOptions {
    RenderOptions {
        osc1717: true,
        ..plain()
    }
}

fn visible(text: &str) -> String {
    text.chars()
        .map(|character| match character {
            '\x1b' => "␛".to_owned(),
            '\x07' => "␇".to_owned(),
            '\u{e000}'..='\u{f8ff}' => format!("<{:x}>", u32::from(character)),
            _ => character.to_string(),
        })
        .collect()
}

#[test]
fn a_member_row_stages_its_lone_entity_without_a_line_record() -> Result<()> {
    let text = visible(&render(
        &range_report("lone_class_member_moved")?,
        &osc1717(),
    ));
    let row = text
        .lines()
        .find(|row| row.ends_with("⋯ area, moved to Circle"))
        .context("no member row")?;
    assert_eq!(
        row,
        "␛]1717;1;s;;src/shapes.ts::class::Square;src/shapes.ts␇  ⋯ area, moved to Circle"
    );
    Ok(())
}

#[test]
fn records_are_only_emitted_on_request() -> Result<()> {
    let text = render(&range_report("cart")?, &plain());
    assert!(!text.contains('\x1b'));
    Ok(())
}

#[test]
fn cart_states_its_lines_as_records() -> Result<()> {
    let text = render(&range_report("cart")?, &osc1717());
    insta::assert_snapshot!(visible(&text));
    Ok(())
}

#[test]
fn each_entity_of_a_reordered_file_states_its_own_lines() -> Result<()> {
    let text = render(&range_report("tsx_reorder")?, &osc1717());
    insta::assert_snapshot!(visible(&text));
    Ok(())
}

#[test]
fn each_entity_of_a_layout_only_file_has_a_row_to_stage() -> Result<()> {
    let cases = ["ts_reindent", "json_reindent"];
    for case in cases {
        let report = range_report(case)?;
        let text = visible(&render(&report, &osc1717()));
        for file in &report.files {
            for entity in &file.entities {
                assert!(
                    text.contains(&format!(";{};{}␇", entity.id, file.path)),
                    "{case} {}: {text}",
                    entity.id
                );
            }
        }
    }
    Ok(())
}

#[test]
fn whitespace_between_entities_is_stated_as_records_of_the_module() -> Result<()> {
    let text = render(&range_report("orphan_whitespace")?, &osc1717());
    insta::assert_snapshot!(visible(&text));
    Ok(())
}

#[test]
fn a_module_header_states_only_its_own_lines() -> Result<()> {
    let text = render(&range_report("statement_after_function")?, &osc1717());
    insta::assert_snapshot!(visible(&text));
    Ok(())
}

#[test]
fn a_statement_wrapped_in_a_block_states_its_lines() -> Result<()> {
    let text = visible(&render(&range_report("wrap_in_if")?, &osc1717()));
    assert!(text.contains("e;3-3;2-2;src/wrap.ts␇"), "{text}");
    assert!(text.contains("c;5;;src/wrap.ts␇"), "{text}");
    Ok(())
}

#[test]
fn an_entity_header_states_its_breadcrumb() -> Result<()> {
    let text = visible(&render(&range_report("rust_cart")?, &osc1717()));
    assert!(
        text.contains(
            "b;src/cart.rs::impl::fmt::Display for Cart::fmt;fmt::Display for Cart %E2%80%BA fmt;src/cart.rs␇"
        ),
        "{text}"
    );
    Ok(())
}

#[test]
fn a_renamed_entity_states_both_names_in_its_breadcrumb() -> Result<()> {
    let text = visible(&render(&range_report("rust_type_rename")?, &osc1717()));
    assert!(
        text.contains("b;src.rs::impl::Basket;Cart %E2%86%92 Basket;src.rs␇"),
        "{text}"
    );
    Ok(())
}

#[test]
fn an_entity_inside_a_call_keeps_its_id_and_shows_its_call_breadcrumb() -> Result<()> {
    let old = "widgets.use({\n  options: {\n    heading() {\n      return 1;\n    },\n  },\n});\n";
    let new = "widgets.use({\n  options: {\n    heading() {\n      return 2;\n    },\n  },\n});\n";
    let file = diff_contents(
        &every_language(),
        Some(("widgets.ts".to_owned(), old.as_bytes().to_vec())),
        Some(("widgets.ts".to_owned(), new.as_bytes().to_vec())),
    );
    let entity = file.entities.first().context("no entity")?;
    assert_eq!(entity.id, "widgets.ts::method::heading");
    assert_eq!(
        entity.breadcrumb,
        ["widgets.ts", "widgets.use", "options", "heading"]
    );
    let report = Report {
        schema_version: 1,
        files: vec![file],
        unmerged: Vec::new(),
    };
    let text = strip_colors(&render(&report, &plain()));
    assert!(text.contains("── widgets.use › options L3–5"), "{text}");
    let osc = visible(&render(&report, &osc1717()));
    assert!(
        osc.contains(
            "b;widgets.ts::method::heading;widgets.use %E2%80%BA options %E2%80%BA heading;widgets.ts␇"
        ),
        "{osc}"
    );
    Ok(())
}

#[test]
fn an_entity_inside_a_call_in_a_parent_puts_the_call_after_the_parent() -> Result<()> {
    let old = "describe('suite', () => {\n  widgets.use({\n    options: {\n      heading() {\n        return 1;\n      },\n    },\n  });\n});\n";
    let new = "describe('suite', () => {\n  widgets.use({\n    options: {\n      heading() {\n        return 2;\n      },\n    },\n  });\n});\n";
    let file = diff_contents(
        &every_language(),
        Some(("widgets.ts".to_owned(), old.as_bytes().to_vec())),
        Some(("widgets.ts".to_owned(), new.as_bytes().to_vec())),
    );
    let heading = file
        .entities
        .iter()
        .find(|entity| entity.id.ends_with("::heading"))
        .context("no heading entity")?;
    assert_eq!(heading.id, "widgets.ts::test_suite::suite::heading");
    assert_eq!(
        heading.breadcrumb,
        ["widgets.ts", "suite", "widgets.use", "options", "heading"]
    );
    Ok(())
}

#[test]
fn an_array_reflowed_onto_lines_is_formatting_only() -> Result<()> {
    let report = range_report("json_reflow")?;
    let entities = &report.files.first().context("no file")?.entities;
    assert_eq!(entities.len(), 1, "{entities:#?}");
    assert!(
        entities
            .iter()
            .all(|entity| entity.formatting_only.is_some())
    );
    Ok(())
}

#[test]
fn a_move_past_an_entity_shows_both_ends_as_one_unit() -> Result<()> {
    let text = visible(&render(&range_report("import_after_doc")?, &osc1717()));
    let row = |records: &str| {
        text.lines()
            .any(|line| line.contains(records) && line.contains("import { a }"))
    };
    assert!(
        row("s;1;src/d.ts::module::imports;src/d.ts␇␛]1717;1;d;"),
        "{text}"
    );
    assert!(
        row("s;1;src/d.ts::module::imports;src/d.ts␇␛]1717;1;a;9;;"),
        "{text}"
    );
    Ok(())
}

#[test]
fn a_block_put_around_statements_is_one_unit() -> Result<()> {
    // The new `if` and its `}` are the change; the statements it wraps are
    // context, staged with it.
    let text = visible(&render(&range_report("wrap_two_statements")?, &osc1717()));
    assert!(
        text.contains(
            "s;1;src/w.ts::function::a;src/w.ts␇␛]1717;1;a;2;;src/w.ts␇u1 ┌ +   if (item) {"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "s;1;src/w.ts::function::a;src/w.ts␇␛]1717;1;e;3-3;2-2;src/w.ts␇   │       const a = 0;"
        ),
        "{text}"
    );
    assert!(!text.contains("u2"), "{text}");
    Ok(())
}

#[test]
fn a_block_put_around_its_twin_is_one_unit() -> Result<()> {
    // git pairs the old `if (item)` with the wrapper and adds the inner one.
    let text = visible(&render(&range_report("wrap_around_twin")?, &osc1717()));
    assert!(
        text.contains(
            "s;1;src/w.ts::function::a;src/w.ts␇␛]1717;1;a;2;;src/w.ts␇u1 ┌ +   if (item) {"
        ),
        "{text}"
    );
    assert!(!text.contains("u2"), "{text}");
    Ok(())
}

#[test]
fn an_edited_block_is_not_put_around_the_statement_after_it() -> Result<()> {
    // `config = found;` in the block shares a word with `return config;`,
    // but the new `if (id)` is the old one edited.
    let text = visible(&render(
        &range_report("block_edited_beside_return")?,
        &osc1717(),
    ));
    assert!(!text.contains("-   if (id) {"), "{text}");
    assert!(!text.contains("u3"), "{text}");
    Ok(())
}

#[test]
fn a_line_sharing_one_of_two_words_is_not_kept_in_a_block() -> Result<()> {
    // `config = found;` shares only `config` with `return config;`: the new
    // `if` replaces `log(id);` and the `return` is edited in place.
    let text = visible(&render(
        &range_report("block_added_beside_return")?,
        &osc1717(),
    ));
    assert!(!text.contains("u3"), "{text}");
    Ok(())
}

#[test]
fn a_context_row_git_changes_on_both_sides_is_not_unchanged() -> Result<()> {
    let text = visible(&render(
        &range_report("wrap_aligned_elsewhere")?,
        &osc1717(),
    ));
    assert!(text.contains("e;3-3;2-2;src/w.ts␇"), "{text}");
    Ok(())
}

#[test]
fn a_collapsed_entity_with_several_units_stages_whole_from_its_header() -> Result<()> {
    let text = visible(&render(&range_report("move_reindent")?, &osc1717()));
    assert!(
        text.contains("s;;src/m.ts::function::alpha;src/m.ts␇"),
        "{text}"
    );
    Ok(())
}

#[test]
fn a_line_that_repeats_stays_with_the_statement_that_kept_it() -> Result<()> {
    // The old `if (total)` is the second new one edited; the first is added.
    let text = visible(&render(&range_report("duplicate_lines")?, &osc1717()));
    assert!(!text.contains("-   if (total) {"), "{text}");
    assert!(
        text.contains(
            "s;1;src/d.ts::function::a;src/d.ts␇␛]1717;1;a;4;;src/d.ts␇u1 ┌ +   if (total) {"
        ),
        "{text}"
    );
    Ok(())
}

#[test]
fn a_block_added_before_its_twin_is_the_new_one() -> Result<()> {
    let text = visible(&render(&range_report("block_before_twin")?, &osc1717()));
    assert!(text.contains("a;2;;src/b.ts␇u1 ┌ +   if (b) {"), "{text}");
    assert!(text.contains("c;4;;src/b.ts␇"), "{text}");
    Ok(())
}

#[test]
fn a_changed_row_in_two_units_is_split() -> Result<()> {
    let text = visible(&render(&range_report("tsx_import_moves")?, &osc1717()));
    assert!(!text.contains("[-import { Button }"), "{text}");
    Ok(())
}

#[test]
fn a_module_shows_no_lines_of_an_entity_inside_a_git_change() -> Result<()> {
    let text = visible(&render(&range_report("module_around_move")?, &osc1717()));
    assert!(
        !text
            .lines()
            .any(|line| line.contains("module::imports") && line.contains("export function a")),
        "{text}"
    );
    Ok(())
}

#[test]
fn each_entry_moved_in_a_list_is_named_by_its_header() -> Result<()> {
    let text = rendered("ferric_list_moves")?;
    for name in ["Play", "Load"] {
        assert!(
            text.contains(&format!("── ui › Menu{{}} › {name} moved")),
            "{name}:\n{text}"
        );
    }
    Ok(())
}

#[test]
fn a_moved_entity_with_changes_is_named_by_its_header() -> Result<()> {
    let text = rendered("move_and_edit")?;
    assert!(text.contains("── gamma moved L9 → L13"), "{text}");
    Ok(())
}

#[test]
fn a_blank_line_that_moves_with_an_entity_has_no_rows() -> Result<()> {
    let text = rendered("module_around_move")?;
    assert!(
        !text.lines().any(|line| matches!(line.trim(), "-" | "+")),
        "{text}"
    );
    Ok(())
}

#[test]
fn every_module_unit_has_a_row() -> Result<()> {
    let report = range_report("comment_twins")?;
    let text = visible(&render(&report, &osc1717()));
    let file = report.files.first().context("no file")?;
    let units = staging_contents(file)
        .entities
        .iter()
        .find(|entity| entity.id == "src/c.ts::module::imports")
        .map_or(0, |module| module.units.len());
    assert!(units > 0, "no units");
    for unit in 1..=units {
        assert!(
            text.contains(&format!("s;{unit};src/c.ts::module::imports;")),
            "unit {unit}:\n{text}"
        );
    }
    Ok(())
}

#[test]
fn a_module_shows_no_lines_of_an_unchanged_entity() -> Result<()> {
    let text = visible(&render(&range_report("unchanged_twin")?, &osc1717()));
    assert!(
        !text
            .lines()
            .any(|line| line.contains("module::imports") && line.contains("class load")),
        "{text}"
    );
    let plain = render(&range_report("unchanged_twin")?, &plain());
    let module_rows = plain
        .split("── ")
        .find(|block| block.starts_with("src/t.ts › module"));
    assert!(
        module_rows.is_none_or(|rows| !rows.contains("class load")),
        "{plain}"
    );
    Ok(())
}

#[test]
fn a_reindented_statement_shows_every_line_it_stages() -> Result<()> {
    let text = visible(&render(&range_report("reindent_block")?, &osc1717()));
    assert!(
        text.contains("s;4;src/r.ts::function::f;src/r.ts␇␛]1717;1;e;10-10;11-11;src/r.ts␇"),
        "{text}"
    );
    Ok(())
}

#[test]
fn the_plain_view_shows_the_module_units() -> Result<()> {
    let text = render(&range_report("comment_twins")?, &plain());
    let module = text
        .split("── ")
        .find(|block| block.starts_with("module"))
        .context("no module block")?;
    assert!(module.contains("‹ import { a }"), "{text}");
    assert!(module.contains("› import { a }"), "{text}");
    assert!(!module.contains("u1"), "{text}");
    Ok(())
}

#[test]
fn an_empty_input_still_announces_the_protocol() {
    assert_eq!(
        render_patch_stream(Path::new("."), "", &osc1717()),
        "\x1b]1717;1\x07"
    );
}

/// Lines that `git diff -U0` changes, per path: (old deletions, new additions).
type ChangedLines = HashMap<String, (BTreeSet<usize>, BTreeSet<usize>)>;

/// Per path, the new-side line number poorgit's own parser gives each deleted
/// line of git's raw diff: the hunk's new start, plus additions before it.
type DeletionPositions = HashMap<String, HashMap<usize, usize>>;

fn git_changed_lines(test_repo: &TestRepo) -> Result<(ChangedLines, DeletionPositions)> {
    let text = git(
        test_repo.path(),
        &["diff", "-U0", "-M", "--no-color", "HEAD~1", "HEAD"],
    )?;
    let mut changed = ChangedLines::new();
    let mut positions = DeletionPositions::new();
    let (mut path, mut old_line, mut new_line, mut raw_new_line) = (String::new(), 0, 0, 0);
    let mut old_path = String::new();
    // Inside a hunk, a deleted Lua comment `-- x` reads `--- x`.
    let mut in_hunk = false;
    for line in text.lines() {
        if line.starts_with("diff --git ") {
            in_hunk = false;
        }
        if let Some(name) = line.strip_prefix("--- ").filter(|_| !in_hunk) {
            old_path = name.trim_start_matches("a/").to_owned();
        } else if let Some(name) = line.strip_prefix("+++ ").filter(|_| !in_hunk) {
            path = if name == "/dev/null" {
                old_path.clone()
            } else {
                name.trim_start_matches("b/").to_owned()
            };
        } else if let Some(header) = line.strip_prefix("@@ -") {
            in_hunk = true;
            let mut parts = header.split(' ');
            let start = |part: Option<&str>| -> Option<usize> {
                part?
                    .trim_start_matches(['-', '+'])
                    .split(',')
                    .next()?
                    .parse()
                    .ok()
            };
            old_line = start(parts.next()).unwrap_or_default();
            new_line = start(parts.next()).unwrap_or_default();
            raw_new_line = new_line;
            let counts_zero = |part: Option<&str>| part.is_some_and(|part| part.ends_with(",0"));
            let mut parts = header.split(' ');
            if counts_zero(parts.next()) {
                old_line += 1;
            }
            if counts_zero(parts.next()) {
                new_line += 1;
            }
        } else if line.starts_with('-') {
            changed.entry(path.clone()).or_default().0.insert(old_line);
            positions
                .entry(path.clone())
                .or_default()
                .insert(old_line, raw_new_line);
            old_line += 1;
        } else if line.starts_with('+') {
            changed.entry(path.clone()).or_default().1.insert(new_line);
            new_line += 1;
            raw_new_line += 1;
        }
    }
    Ok((changed, positions))
}

#[test]
fn every_record_names_lines_that_git_changed() -> Result<()> {
    let cases: Vec<String> = fs::read_dir(fixture("cart", "before").join("../.."))?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<Result<_>>()?;
    semdiff_core::parallel::map_in_parallel(&cases, |case| -> Result<()> {
        let test_repo = TestRepo::with_changes(case, false)?;
        test_repo.commit("after")?;
        let report = diff(
            test_repo.path(),
            &DiffSource::from_args(false, Some("HEAD~1..HEAD"))?,
            &[],
        )?;
        let (changed, positions) = git_changed_lines(&test_repo)?;
        let mut whole_lines: HashMap<&str, (BTreeSet<usize>, BTreeSet<usize>)> = HashMap::new();
        let mut unit_lines: HashMap<&str, (BTreeSet<usize>, BTreeSet<usize>)> = HashMap::new();
        for file in &report.files {
            // A heading names what the units of its entity stage, also where
            // git takes a line for a copy elsewhere.
            if let Ok(plan) = file.plan() {
                for entity in &file.entities {
                    let entry = unit_lines.entry(entity.id.as_str()).or_default();
                    for (old, new) in plan
                        .change_units(&entity.id)
                        .iter()
                        .map(semdiff_staging::ChangeUnit::lines)
                    {
                        entry.0.extend(old.into_iter().flatten());
                        entry.1.extend(new.into_iter().flatten());
                    }
                }
            }
            let entry = whole_lines.entry(file.path.as_str()).or_default();
            for entity in &file.entities {
                let whole = |change| entity.moved || entity.change == change;
                if let Some(span) = &entity.old_span
                    && whole(semdiff_core::ChangeKind::Deleted)
                {
                    entry.0.extend(span.start_line..=span.end_line);
                }
                if let Some(span) = &entity.new_span
                    && whole(semdiff_core::ChangeKind::Added)
                {
                    entry.1.extend(span.start_line..=span.end_line);
                }
            }
        }
        {
            let text = render(&report, &osc1717());
            for row in text.lines() {
                let mut has_unit = false;
                let mut staged = "";
                let mut is_heading = false;
                for record in row.split("\x1b]1717;1;").skip(1) {
                    let Some((payload, _)) = record.split_once('\x07') else {
                        continue;
                    };
                    let fields: Vec<&str> = payload.splitn(4, ';').collect();
                    let [kind, new, old, path] = fields[..] else {
                        continue;
                    };
                    if kind == "s" {
                        has_unit = !new.is_empty();
                        staged = old;
                        continue;
                    }
                    is_heading |= kind == "b";
                    let empty = (BTreeSet::new(), BTreeSet::new());
                    let (deleted, added) = changed.get(path).unwrap_or(&empty);
                    let (whole_deleted, whole_added) = whole_lines.get(path).unwrap_or(&empty);
                    let (unit_deleted, unit_added) = unit_lines
                        .get(staged)
                        .filter(|_| is_heading)
                        .unwrap_or(&empty);
                    let ends = |range: &str| -> Vec<usize> {
                        range
                            .split('-')
                            .filter_map(|end| end.parse().ok())
                            .collect()
                    };
                    let (new_lines, old_lines) = if kind == "e" {
                        (ends(new), ends(old))
                    } else if kind == "a" {
                        (ends(new), Vec::new())
                    } else if kind == "d" {
                        (Vec::new(), ends(old))
                    } else {
                        continue;
                    };
                    if kind == "d" {
                        let (Some(&old), Some(&position)) = (old_lines.first(), ends(new).first())
                        else {
                            continue;
                        };
                        if deleted.contains(&old) {
                            assert_eq!(
                                positions.get(path).and_then(|lines| lines.get(&old)),
                                Some(&position),
                                "{case}: d record for old {old} in {path} states the wrong new line"
                            );
                        }
                    }
                    for line in new_lines {
                        assert!(
                            added.contains(&line)
                                || whole_added.contains(&line)
                                || unit_added.contains(&line)
                                || (has_unit && matches!(kind, "a" | "e")),
                            "{case}: {kind} new {line} in {path}"
                        );
                    }
                    for line in old_lines {
                        assert!(
                            deleted.contains(&line)
                                || whole_deleted.contains(&line)
                                || unit_deleted.contains(&line)
                                || (has_unit && matches!(kind, "d" | "e")),
                            "{case}: {kind} old {line} in {path}"
                        );
                    }
                }
            }
        }
        Ok(())
    })
    .into_iter()
    .collect::<Result<Vec<_>>>()?;
    Ok(())
}

#[test]
fn no_row_draws_a_changed_line_another_row_stands_for() -> Result<()> {
    for entry in fs::read_dir(fixture("cart", "before").join("../.."))? {
        let case = entry?.file_name().to_string_lossy().into_owned();
        let text = render(&range_report(&case)?, &osc1717());
        let mut seen = HashMap::new();
        // An entity's header stands for all its lines, beside their own rows.
        for (index, row) in text
            .lines()
            .enumerate()
            .filter(|(_, row)| !row.contains("── "))
        {
            for record in row.split("\x1b]1717;1;").skip(1) {
                let Some((payload, _)) = record.split_once('\x07') else {
                    continue;
                };
                let fields: Vec<&str> = payload.splitn(4, ';').collect();
                let [kind, new, old, path] = fields[..] else {
                    continue;
                };
                let (new, old) = match kind {
                    "e" => (new, old),
                    "a" => (new, ""),
                    "d" => ("", old),
                    _ => continue,
                };
                for (side, lines) in [("new", new), ("old", old)] {
                    let Some(first) = lines.split('-').next().filter(|first| !first.is_empty())
                    else {
                        continue;
                    };
                    let last = lines.split('-').next_back().unwrap_or(first);
                    for line in first.parse::<usize>()?..=last.parse()? {
                        let shown = seen
                            .entry((path.to_owned(), side, line))
                            .or_insert((index, kind));
                        assert!(
                            // Rows one old line was reflowed onto share it.
                            shown.0 == index || (shown.1 == "e" && kind == "e"),
                            "{case}: {side} line {line} of {path} has two rows\n{}",
                            visible(&text)
                        );
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn lines_a_reflow_hid_go_where_they_were_when_units_split_it() -> Result<()> {
    let options = RenderOptions {
        file_header: false,
        ..osc1717()
    };
    let rendered = render(&range_report("rust_reflow_units")?, &options);
    let rows: Vec<String> = rendered
        .lines()
        .map(|line| {
            line.split("\x1b]1717;")
                .map(|part| part.split_once('\x07').map_or(part, |(_, rest)| rest))
                .collect::<String>()
        })
        .filter(|row| row.contains(" - ") || row.contains(" + "))
        .map(|row| row.chars().skip(5).collect())
        .collect();
    assert_eq!(
        rows,
        [
            "-         let (thread, paper, size, cloth) = (",
            "-             cover.thread,",
            "-             cover.paper,",
            "-             cover.size,",
            "-             cover.cloth_shade(),",
            "-         );",
            "-         cover.ui.prepare(",
            "-             thread,",
            "-             paper,",
            "-             size,",
            "-         );",
            "+         cover.prepare_ui();",
            "+         let (thread, paper, cloth) = (cover.thread, cover.paper, cover.cloth_shade());",
        ]
    );
    Ok(())
}

#[test]
fn an_empty_side_has_no_module_entity() {
    let code = b"export function one(): number {\n  return 1;\n}\n".to_vec();
    let added = diff_contents(
        &every_language(),
        Some(("a.ts".to_owned(), Vec::new())),
        Some(("a.ts".to_owned(), code.clone())),
    );
    let ids: Vec<&str> = added.entities.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, ["a.ts::function::one"]);
    let deleted = diff_contents(
        &every_language(),
        Some(("a.ts".to_owned(), code)),
        Some(("a.ts".to_owned(), Vec::new())),
    );
    let ids: Vec<&str> = deleted.entities.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, ["a.ts::function::one"]);
}

#[test]
fn an_edited_python_docstring_highlights_words_not_lines() -> Result<()> {
    let rendered = render(&range_report("py_docstring")?, &plain());
    assert!(rendered.contains("into {+lowercase+} words."), "{rendered}");
    assert!(!rendered.contains("[--]"), "{rendered}");
    Ok(())
}

/// The rows below the module's headers of a pair in `tests/fixtures/replay`.
fn replayed_module_rows(case: &str) -> Result<Vec<String>> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/replay")
        .join(case);
    let side = |name: &str| -> Result<_> {
        Ok(Some(("a.ts".to_owned(), fs::read(directory.join(name))?)))
    };
    let report = Report {
        schema_version: 1,
        files: vec![diff_contents(
            &every_language(),
            side("old.ts")?,
            side("new.ts")?,
        )],
        unmerged: Vec::new(),
    };
    Ok(render(&report, &plain())
        .split("\n\n")
        .filter(|block| block.starts_with("── module"))
        .flat_map(|block| block.lines().skip(1))
        .map(|row| row.trim_end().to_owned())
        .collect())
}

#[test]
fn a_deleted_function_stays_in_its_statement_below_a_shifted_one() -> Result<()> {
    assert_eq!(
        replayed_module_rows("function_deleted_below_shifted_one")?,
        [
            "  a();",
            "+ b();",
            "+ c();",
            "+ d();",
            "+ e();",
            "  if (x) {",
            "  ── L6–8 deleted",
            "  -   function f() {",
            "  -     one();",
            "  -   }",
            "~   go({+1+});",
            "  }",
        ]
    );
    Ok(())
}

#[test]
fn a_blank_line_git_changes_below_a_statement_is_no_context() -> Result<()> {
    for (case, sign) in [
        ("statement_added_between_blank_lines", '+'),
        ("statement_deleted_between_blank_lines", '-'),
    ] {
        assert_eq!(
            replayed_module_rows(case)?,
            [
                "  a();".to_owned(),
                String::new(),
                format!("{sign} b();"),
                sign.to_string(),
                "  c();".to_owned(),
            ],
            "{case}"
        );
    }
    Ok(())
}

#[test]
fn a_statement_beside_a_function_shows_the_blank_line_below_it() -> Result<()> {
    for (case, sign, edit) in [
        (
            "function_and_statement_added_between_blank_lines",
            '+',
            "{+1+}",
        ),
        ("statement_added_right_below_added_function", '+', "{+1+}"),
        (
            "function_and_statement_deleted_between_blank_lines",
            '-',
            "[-1-]",
        ),
        (
            "statement_deleted_right_below_deleted_function",
            '-',
            "[-1-]",
        ),
    ] {
        let rows = replayed_module_rows(case)?;
        let statement = rows
            .iter()
            .position(|row| row.ends_with("pack();"))
            .with_context(|| format!("{case}: {rows:#?}"))?;
        assert_eq!(
            rows.get(statement..).unwrap_or_default(),
            [
                format!("{sign} pack();"),
                sign.to_string(),
                format!("~ close({edit});"),
            ],
            "{case}: {rows:#?}"
        );
    }
    Ok(())
}

#[test]
fn a_line_end_shows_beside_a_blank_line_or_a_move() -> Result<()> {
    assert_eq!(
        replayed_module_rows("blank_line_and_line_end_of_method")?,
        ["+", "~   b() { return 2; }{+  +}"]
    );
    assert_eq!(
        replayed_module_rows("line_end_in_moved_class")?,
        ["~   a() { return 1; }{+  +}"]
    );
    Ok(())
}

#[test]
fn a_gained_final_newline_has_one_row() -> Result<()> {
    assert_eq!(
        replayed_module_rows("final_newline_after_indented_type")?,
        [
            "~ import { {+b+}[-a-] } from \"./a\";",
            "~   type T = string;{+⏎+}",
        ]
    );
    assert_eq!(
        replayed_module_rows("final_newline_after_kept_statement")?,
        ["~ import { {+b+}[-a-] } from './a';", "~ done();{+⏎+}",]
    );
    Ok(())
}

#[test]
fn a_statement_swapped_with_its_sibling_is_marked_moved() {
    let side = |source: &str| Some(("a.ts".to_owned(), source.as_bytes().to_vec()));
    let before = "export function a() {\n  if (Cart) {\n  }\n  if (item) {\n  }\n}\n";
    let after = "export function a() {\n  if (item) {\n  }\n  if (Cart) {\n  }\n}\n";
    let report = Report {
        schema_version: 1,
        files: vec![diff_contents(&every_language(), side(before), side(after))],
        unmerged: Vec::new(),
    };
    let rendered = render(&report, &plain());
    let rows: Vec<&str> = rendered
        .lines()
        .skip_while(|line| !line.starts_with("──"))
        .skip(1)
        .collect();
    assert_eq!(
        rows,
        [
            "  export function a() {",
            "›   if (item) {",
            "›   }",
            "    if (Cart) {",
            "    }",
            "‹   if (item) {",
            "‹   }",
            "  }",
        ],
        "{rendered}"
    );
}

#[test]
fn a_statement_replaced_by_another_is_not_marked_moved() {
    let side = |source: &str| Some(("a.ts".to_owned(), source.as_bytes().to_vec()));
    let before = "export function a() {\n  if (Cart) {\n    load();\n  }\n  done();\n}\n";
    let after = "export function a() {\n  done();\n  if (item) {\n    save();\n  }\n}\n";
    let report = Report {
        schema_version: 1,
        files: vec![diff_contents(&every_language(), side(before), side(after))],
        unmerged: Vec::new(),
    };
    let rendered = render(&report, &plain());
    let marked = rendered
        .lines()
        .any(|row| row.starts_with('‹') || row.starts_with('›'));
    assert!(!marked, "{rendered}");
}

#[test]
fn a_comment_stays_with_its_entity_beside_a_member_comment_of_the_same_text() {
    let side = |source: &str| Some(("a.ts".to_owned(), source.as_bytes().to_vec()));
    let before =
        "class A {\n  // Reset.\n  reset() {}\n}\n// Reset.\nfunction reset() { return 1; }\n";
    let after = "// Reset.\nfunction reset() { return 2; }\n";
    let file = diff_contents(&every_language(), side(before), side(after));
    let reset = file
        .entities
        .iter()
        .find(|entity| entity.id == "a.ts::function::reset");
    let starts = reset.map(|entity| {
        (
            entity.old_span.as_ref().map(|span| span.start_line),
            entity.new_span.as_ref().map(|span| span.start_line),
        )
    });
    assert_eq!(starts, Some((Some(5), Some(1))), "{:#?}", file.entities);
}

#[test]
fn a_comment_above_a_deleted_entity_does_not_join_the_next_ones_comments() {
    for (above, own) in [
        ("// a", "// b"),
        ("// a", "// a"),
        ("/*\n * a\n */", "/*\n * b\n */"),
        ("// a", "/* b */ /* c */"),
    ] {
        let rest = format!("{own}\nfunction b() {{\n  return 2;\n}}\n");
        let gone = "function a() {\n  return 1;\n}\n";
        let rendered = rendered_edit(
            "a.ts",
            &format!("{above}\n\n{gone}{rest}"),
            &format!("{above}\n{rest}"),
        );
        assert_eq!(
            marked_rows(&rendered),
            ["- function a() {", "-   return 1;", "- }"],
            "{rendered}"
        );
    }
}

#[test]
fn an_edited_doc_comment_keeps_the_line_it_shares_with_a_neighbours() {
    let sum = |last: &str| {
        format!("/// Returns the total.\n/// {last}\nfn sum() -> u32 {{\n    add(1)\n}}\n")
    };
    let max = "/// Returns the total.\n/// Of the largest.\nfn max() -> u32 {\n    pick(2)\n}\n";
    let (before, after) = (sum("Never fails."), sum("Can overflow."));
    let edited = "- /// Never fails.\n+ /// Can overflow.\n";
    let whole =
        |mark: char| -> String { max.lines().map(|line| format!("{mark} {line}\n")).collect() };
    for (old, new, expected) in [
        (
            before.clone(),
            format!("{max}\n{after}"),
            whole('+') + edited,
        ),
        (
            format!("{max}\n{before}"),
            after,
            edited.to_owned() + &whole('-'),
        ),
    ] {
        let rendered = rendered_edit("sum.rs", &old, &new);
        let expected: Vec<&str> = expected.lines().collect();
        assert_eq!(marked_rows(&rendered), expected, "{rendered}");
    }
}

#[test]
fn a_blank_line_beside_a_child_entity_is_the_parents_formatting() {
    let side = |source: &str| Some(("f.go".to_owned(), source.as_bytes().to_vec()));
    let before = "package p\n\nfunc f() int {\n\tconst a = 2\n\tconst b = 3\n\treturn a + b\n}\n";
    for after in [
        "package p\n\nfunc f() int {\n\tconst a = 2\n\tconst b = 3\n\n\treturn a + b\n}\n",
        "package p\n\nfunc f() int {\n\tconst a = 2\n\tconst b = 3\n\treturn  a + b\n}\n",
    ] {
        let file = diff_contents(&every_language(), side(before), side(after));
        let changes: Vec<_> = file
            .entities
            .iter()
            .map(|entity| (entity.id.as_str(), entity.change))
            .collect();
        assert_eq!(
            changes,
            [(
                "f.go::function::f",
                semdiff_core::ChangeKind::FormattingOnly
            )],
            "{after}"
        );
    }
}

#[test]
fn an_added_child_does_not_reformat_its_parent() {
    let side = |source: &str| Some(("f.go".to_owned(), source.as_bytes().to_vec()));
    let file = diff_contents(
        &every_language(),
        side("package p\n\nfunc f() int {\n\tb := 1\n\treturn b\n}\n"),
        side("package p\n\nfunc f() int {\n\tb := 1\n\tconst a = 2\n\n\treturn b\n}\n"),
    );
    let changes: Vec<_> = file
        .entities
        .iter()
        .map(|entity| (entity.id.as_str(), entity.change))
        .collect();
    assert!(
        !changes.contains(&(
            "f.go::function::f",
            semdiff_core::ChangeKind::FormattingOnly
        )),
        "{changes:?}"
    );
}

fn moved_entities(path: &str, old: &str, new: &str) -> Vec<(String, bool)> {
    diff_contents(
        &every_language(),
        Some((path.to_owned(), old.as_bytes().to_vec())),
        Some((path.to_owned(), new.as_bytes().to_vec())),
    )
    .entities
    .into_iter()
    .map(|entity| (entity.kind, entity.moved))
    .collect()
}

#[test]
fn a_function_moved_into_an_impl_is_a_move_not_a_delete_and_add() {
    let changes = moved_entities(
        "a.rs",
        "struct A;\n\nimpl A {}\n\nfn area() -> u8 { 1 }\n",
        "struct A;\n\nimpl A {\n    fn area() -> u8 { 1 }\n}\n",
    );
    assert_eq!(changes, [("method".to_owned(), true)]);
}

#[test]
fn a_def_moved_into_a_class_is_a_move_not_a_delete_and_add() {
    let changes = moved_entities(
        "a.py",
        "class A:\n    pass\n\n\ndef area(self):\n    return 1\n",
        "class A:\n    def area(self):\n        return 1\n",
    );
    assert!(
        changes.contains(&("method".to_owned(), true)),
        "{changes:?}"
    );
}

#[test]
fn an_argument_extracted_to_a_variable_keeps_its_call_as_context() -> Result<()> {
    // The new `const` takes the argument's lines, reindented; the call is
    // still the old call edited, so its unchanged lines stay context.
    for case in ["extract_argument", "extract_argument_beside_edit"] {
        let text = visible(&render(&range_report(case)?, &osc1717()));
        for code in ["new KeyboardShortcutListeners(", "keyTable,"] {
            assert!(is_context_once(&text, code), "{case}: {code}\n{text}");
        }
    }
    // The last argument extracted: no line that says something follows it.
    let text = visible(&render(&range_report("extract_last_argument")?, &osc1717()));
    for code in ["new ink.PaintingLayers(", "canvas: ink.", "texture: ink."] {
        assert!(is_context_once(&text, code), "{code}\n{text}");
    }
    Ok(())
}

/// Whether `code` is on exactly one row, as context rather than `-` or `+`.
fn is_context_once(text: &str, code: &str) -> bool {
    let markers: Vec<char> = text
        .lines()
        .filter_map(|row| row.split_once(code))
        .filter_map(|(before, _)| before.trim_end().chars().last())
        .collect();
    matches!(markers.as_slice(), [marker] if !"-+".contains(*marker))
}

#[test]
fn a_statement_edited_beside_a_longer_one_that_opens_alike_is_paired_with_itself() -> Result<()> {
    // Both old `expect`s open like the new one; the short one keeps its lines.
    let text = visible(&render(&range_report("same_opening_sizes")?, &osc1717()));
    for code in ["id: 1,", "name: 'x',"] {
        assert!(is_context_once(&text, code), "{code}\n{text}");
    }
    Ok(())
}

#[test]
fn a_list_that_only_lost_a_line_is_compared_with_its_own_counterpart() -> Result<()> {
    // The `createWidget` options lose a comment and `as any` only; a later
    // object that gained an `options` key must not stand in for them.
    let text = render(&range_report("extract_argument_beside_edit")?, &plain());
    for line in ["source: 'side-menu.ts',", "options: widgetOptions.props,"] {
        let rows: Vec<&str> = text.lines().filter(|row| row.contains(line)).collect();
        assert!(
            !rows.is_empty() && rows.iter().all(|row| row.starts_with(' ')),
            "{line}\n{text}"
        );
    }
    Ok(())
}

#[test]
fn a_line_whose_twin_stays_in_place_is_not_a_move() -> Result<()> {
    // `columnSize: 1024,` is unchanged in `createWidget`; the copy the new
    // `const` adds is added, not the old argument's copy moved.
    let text = render(&range_report("extract_argument_beside_edit")?, &plain());
    let rows: Vec<&str> = text.lines().collect();
    let pairs: Vec<_> = rows
        .windows(2)
        .filter_map(|pair| match pair {
            [above, row] if above.contains("...widgetOptions.props.widgetStyle,") => {
                Some((above.get(..1), row.get(..1)))
            }
            _ => None,
        })
        .collect();
    assert!(!pairs.is_empty(), "{text}");
    for (above, row) in pairs {
        assert_eq!(above, row, "{text}");
    }
    Ok(())
}

#[test]
fn a_block_that_opens_like_a_removed_one_still_wraps_the_statements() -> Result<()> {
    // The old `try` shares only its opening with the new one, which wraps
    // `first()` and `second()`: one unit moves both into it.
    let text = visible(&render(&range_report("wrap_beside_try")?, &osc1717()));
    let units: BTreeSet<&str> = text
        .lines()
        .filter(|row| row.contains("first();") || row.contains("second();"))
        .filter_map(|row| {
            row.split_once(";s;")?
                .1
                .split_once(';')
                .map(|(unit, _)| unit)
        })
        .collect();
    assert_eq!(units.len(), 1, "{text}");
    assert!(!is_context_once(&text, "try {"), "{text}");
    Ok(())
}

#[test]
fn a_move_between_opened_blocks_is_one_unit() -> Result<()> {
    // `record(a)` moves from one `if` to the other; both blocks open, so it is
    // one move unit with both ends marked.
    let text = visible(&render(&range_report("move_across_units")?, &osc1717()));
    let ends: Vec<(&str, char)> = text
        .lines()
        .filter_map(|row| {
            let (before, _) = row.split_once("record(a);")?;
            let unit = before.split_once(";s;")?.1.split_once(';')?.0;
            Some((unit, before.trim_end().chars().last()?))
        })
        .collect();
    assert_eq!(ends, [("1", '‹'), ("1", '›')], "{text}");
    Ok(())
}

#[test]
fn a_block_whose_closer_changed_its_trailing_punctuation_is_moved() -> Result<()> {
    // The extracted object closes with `};` where the argument closed with `},`.
    let text = render(&range_report("extract_last_argument")?, &plain());
    for code in [
        "'ink.saturation_strength': '1',",
        "'varnish.tone': 'ink_varnish',",
    ] {
        for marker in ['‹', '›'] {
            assert!(
                text.lines()
                    .any(|row| row.starts_with(marker) && row.ends_with(code)),
                "{marker} {code}\n{text}"
            );
        }
    }
    for closer in ["},", "};"] {
        let rows: Vec<&str> = text
            .lines()
            .filter(|row| {
                row.replace("{+", "")
                    .replace("+}", "")
                    .trim_start_matches(['‹', '›', '-', '+', ' '])
                    == closer
            })
            .collect();
        assert!(
            matches!(rows.as_slice(), [row] if row.starts_with(['‹', '›'])),
            "{closer}\n{text}"
        );
    }
    Ok(())
}

#[test]
fn rows_with_no_counterpart_are_not_emphasised() -> Result<()> {
    // Each `const` is added whole; the token diff only kept its moved lines.
    for (case, row) in [
        ("extract_last_argument", "+     const oilPaintSettings = {"),
        (
            "extract_argument",
            "+     const panelOptions = new WidgetOptions({",
        ),
    ] {
        let text = render(&range_report(case)?, &plain());
        assert!(
            text.lines().any(|line| line == row),
            "{case}: {row}\n{text}"
        );
    }
    Ok(())
}

#[test]
fn a_line_moved_past_two_lines_is_the_one_marked() -> Result<()> {
    // `record(a);` and `}` / `if (b) {` swap places; the shorter run moved.
    let text = render(&range_report("move_across_units")?, &plain());
    let marked = marked_rows(&text);
    assert_eq!(marked, ["‹     record(a);", "›     record(a);"], "{text}");
    Ok(())
}

#[test]
fn a_line_git_keeps_shows_as_moved_when_its_ends_stage_apart() {
    // git keeps the import and moves the const, which staging keeps.
    let import = "import { tax } from \"./tax\";";
    let rate = "export const rate = 1;";
    let text = rendered_edit(
        "cart.ts",
        &format!("start();\n{rate}\n{import}\n"),
        &format!("{import}\n{rate}\nstart();\n"),
    );
    assert_eq!(
        marked_rows(&text),
        [
            "‹ start();",
            &format!("› {import}"),
            &format!("‹ {import}"),
            "› start();"
        ],
        "{text}"
    );
}

#[test]
fn a_reflowed_closing_line_is_context() -> Result<()> {
    // `call(first, second);` is wrapped over lines and gains a trailing
    // comma; `);` keeps both of its tokens. `second` was carried over and
    // only gained `,`, so it is a `~` row showing that.
    let text = render(&range_report("reflow_with_comma")?, &plain());
    let marked = marked_rows(&text);
    assert_eq!(marked, ["~     second{+,+}"], "{text}");
    Ok(())
}

#[test]
fn a_joined_line_that_lost_a_comma_stages_all_its_old_lines() -> Result<()> {
    // `call(first, second,);` over lines is joined onto one: the joined
    // line shows the lost comma and stands for every old line.
    let text = visible(&render(&range_report("reflow_join_comma")?, &osc1717()));
    let row = text
        .lines()
        .find(|line| line.contains("second[-,-]"))
        .with_context(|| text.clone())?;
    assert!(
        row.contains(";e;2-2;2-5;src/call.ts") && row.contains("~   call(first, second"),
        "{text}"
    );
    Ok(())
}

#[test]
fn a_moved_line_is_not_replaced_by_itself() -> Result<()> {
    // The empty `if (total) {}` moves above `if (a) {}`; its lines are the
    // same text on both sides.
    let text = render(&range_report("empty_block_moved_up")?, &plain());
    let replaced_by_itself = text.lines().any(|line| {
        line.split_once("[-")
            .and_then(|(_, rest)| rest.split_once("-]{+"))
            .and_then(|(removed, rest)| Some((removed, rest.split_once("+}")?.0)))
            .is_some_and(|(removed, added)| removed == added)
    });
    assert!(!replaced_by_itself, "{text}");
    Ok(())
}

#[test]
fn a_rename_beside_a_new_namesake_is_the_rename() -> Result<()> {
    // `lawnTemplates` keeps its body as `buildLawnTemplates`; a new
    // `lawnTemplates` wraps it.
    let text = render(&range_report("renamed_beside_new_namesake")?, &plain());
    assert!(
        text.contains("── lawnTemplates → buildLawnTemplates L6–14 renamed, body unchanged"),
        "{text}"
    );
    assert!(text.contains("── L16–18 added"), "{text}");
    Ok(())
}

#[test]
fn a_list_that_lost_an_item_is_not_compared_with_an_added_list() -> Result<()> {
    // The old `make` options lose `extra: 2` only; the added `log` options
    // share their `id` key and `: 2 });` but are not them, and the added
    // line takes none of the old line's tokens.
    let text = render(&range_report("list_beside_added_list")?, &plain());
    let marked = marked_rows(&text);
    assert_eq!(
        marked,
        [
            "~   make({ id: 1, name: 'x'[-, extra: 2-] });",
            "+   log({ id: 2, size: 3 });"
        ],
        "{text}"
    );
    Ok(())
}

#[test]
fn a_reordered_list_is_compared_with_itself_not_its_unchanged_twin() -> Result<()> {
    // `first` and `second` have the same keys; only `second` is reordered.
    let text = render(&range_report("reorder_beside_twin")?, &plain());
    assert!(!text.contains("[-") && !text.contains("{+"), "{text}");
    Ok(())
}

#[test]
fn a_line_moved_past_a_block_is_the_move() -> Result<()> {
    let text = visible(&render(&range_report("statement_past_block")?, &osc1717()));
    let unit_of = |code: &str| {
        text.lines()
            .filter(|line| line.contains(code))
            .map(|line| line.contains("s;;"))
            .collect::<Vec<_>>()
    };
    assert_eq!(unit_of("return ("), [true], "{text}");
    assert_eq!(unit_of("const title"), [false, false], "{text}");
    insta::assert_snapshot!(text);
    Ok(())
}

#[test]
fn a_three_dot_range_names_the_merge_base_and_head() -> Result<()> {
    let source = |revision| DiffSource::from_args(false, Some(revision));
    let merge_base = |from: &str, to: &str| DiffSource::MergeBase {
        from: from.to_owned(),
        to: to.to_owned(),
    };
    assert_eq!(source("main...feature")?, merge_base("main", "feature"));
    assert_eq!(source("main...")?, merge_base("main", "HEAD"));
    assert_eq!(source("...feature")?, merge_base("HEAD", "feature"));
    assert!(DiffSource::from_args(true, Some("main...feature")).is_err());
    Ok(())
}

#[test]
fn a_three_dot_range_diffs_from_the_merge_base() -> Result<()> {
    let test_repo = TestRepo::new()?;
    let write = |path: &str| fs::write(test_repo.path().join(path), "changed\n");
    fs::write(test_repo.path().join("base.txt"), "base\n")?;
    test_repo.commit("base")?;
    git(test_repo.path(), &["branch", "-M", "main"])?;
    git(test_repo.path(), &["branch", "feature"])?;
    write("main.txt")?;
    test_repo.commit("main")?;
    git(test_repo.path(), &["switch", "-q", "feature"])?;
    write("feature.txt")?;
    test_repo.commit("feature")?;

    let report = diff(
        test_repo.path(),
        &DiffSource::from_args(false, Some("main...feature"))?,
        &[],
    )?;
    let paths: Vec<&str> = report.files.iter().map(|file| file.path.as_str()).collect();
    assert_eq!(paths, ["feature.txt"]);
    Ok(())
}

fn png(width: u32, height: u32, rgba: [u8; 4]) -> Result<Vec<u8>> {
    let image = image::RgbaImage::from_pixel(width, height, image::Rgba(rgba));
    let mut bytes = Vec::new();
    image.write_to(
        &mut std::io::Cursor::new(&mut bytes),
        image::ImageFormat::Png,
    )?;
    Ok(bytes)
}

/// A 2×2 SVG filled with `fill`.
fn svg(fill: &str) -> String {
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"2\" height=\"2\"><rect width=\"2\" height=\"2\" fill=\"{fill}\"/></svg>\n"
    )
}

fn image_options(images: ImageMode) -> RenderOptions {
    RenderOptions {
        color: true,
        width: 20,
        images,
        ..plain()
    }
}

#[test]
fn a_changed_image_shows_its_stats_and_both_sides() -> Result<()> {
    let text = semdiff_render::render_contents(
        &every_language(),
        Some(("logo.png".to_owned(), png(4, 4, [255, 0, 0, 255])?)),
        Some(("logo.png".to_owned(), png(6, 2, [0, 0, 255, 255])?)),
        &image_options(ImageMode::Blocks),
    );
    insta::assert_snapshot!(visible(&text));
    Ok(())
}

#[test]
fn an_added_image_without_previews_shows_its_stats() -> Result<()> {
    let bytes = png(4, 4, [255, 0, 0, 255])?;
    let size = bytes.len();
    let text = semdiff_render::render_contents(
        &every_language(),
        None,
        Some(("logo.png".to_owned(), bytes)),
        &plain(),
    );
    assert_eq!(text, format!("logo.png · PNG 4×4 · {size} B · new file\n"));
    Ok(())
}

#[test]
fn an_svg_shows_its_previews_above_its_line_diff() {
    let text = semdiff_render::render_contents(
        &every_language(),
        Some(("icon.svg".to_owned(), svg("red").into_bytes())),
        Some(("icon.svg".to_owned(), svg("blue").into_bytes())),
        &image_options(ImageMode::Blocks),
    );
    insta::assert_snapshot!(visible(&text));
}

#[test]
fn an_image_that_does_not_decode_says_so() -> Result<()> {
    let broken = b"\x89PNG\0broken".to_vec();
    let both = semdiff_render::render_contents(
        &every_language(),
        Some(("logo.png".to_owned(), broken.clone())),
        Some(("logo.png".to_owned(), broken.clone())),
        &plain(),
    );
    assert_eq!(both, "logo.png · binary file changed\n");
    let one = semdiff_render::render_contents(
        &every_language(),
        Some(("logo.png".to_owned(), broken)),
        Some(("logo.png".to_owned(), png(2, 2, [0, 0, 0, 255])?)),
        &plain(),
    );
    assert!(
        one.starts_with("logo.png · unreadable → PNG 2×2 · 11 B → "),
        "{one}"
    );
    Ok(())
}

#[test]
fn kitty_previews_are_placeholder_rows_under_the_label() -> Result<()> {
    let text = semdiff_render::render_contents(
        &every_language(),
        Some(("logo.png".to_owned(), png(4, 4, [255, 0, 0, 255])?)),
        Some(("logo.png".to_owned(), png(4, 4, [0, 0, 255, 255])?)),
        &image_options(ImageMode::Kitty),
    );
    let lines: Vec<&str> = text.lines().collect();
    let label = lines.get(2).context("no label")?;
    let first_row = lines.get(3).context("no preview")?;
    // Both images are sent whole, old then new, on the first line, ahead of
    // the placeholders.
    assert!(label.starts_with("\x1b_Ga=T,U=1"), "{label:?}");
    assert_eq!(label.matches("\x1b_Ga=T,U=1").count(), 2, "{label:?}");
    assert!(label.contains("old"), "{label:?}");
    assert!(first_row.starts_with("\x1b[38;2;"), "{first_row:?}");
    assert_eq!(first_row.matches('\u{10EEEE}').count(), 8, "{first_row:?}");
    Ok(())
}

#[test]
fn pager_previews_an_svg_next_to_its_line_diff() -> Result<()> {
    let test_repo = TestRepo::new()?;
    let path = test_repo.path().join("icon.svg");
    fs::write(&path, svg("red"))?;
    test_repo.stage_all()?;
    test_repo.commit("red")?;
    fs::write(&path, svg("blue"))?;
    let patch = git(test_repo.path(), &["diff"])?;
    let output = render_patch_stream(test_repo.path(), &patch, &image_options(ImageMode::Blocks));
    assert!(output.contains("SVG 2×2 → 2×2"), "{output}");
    assert!(output.contains("▀"), "{output}");
    Ok(())
}

#[test]
fn a_repository_image_is_read_from_its_blobs_and_the_working_tree() -> Result<()> {
    let test_repo = TestRepo::new()?;
    let path = test_repo.path().join("logo.png");
    fs::write(&path, png(4, 4, [255, 0, 0, 255])?)?;
    test_repo.commit("red")?;
    fs::write(&path, png(6, 2, [0, 0, 255, 255])?)?;
    test_repo.commit("blue")?;
    fs::write(&path, png(3, 3, [0, 255, 0, 255])?)?;

    let rendered = |revision: &str| -> Result<String> {
        let source = DiffSource::from_args(false, Some(revision))?;
        let report = diff(test_repo.path(), &source, &[])?;
        Ok(render(&report, &image_options(ImageMode::Blocks)))
    };
    let committed = rendered("HEAD~1..HEAD")?;
    assert!(committed.contains("PNG 4×4 → 6×2"), "{committed}");
    assert!(committed.contains("▀"), "{committed}");
    let working = rendered("HEAD")?;
    assert!(working.contains("PNG 6×2 → 3×3"), "{working}");
    assert!(working.contains("▀"), "{working}");
    Ok(())
}

#[test]
fn an_image_staged_then_undone_in_the_working_tree_is_no_change() -> Result<()> {
    let test_repo = TestRepo::new()?;
    let path = test_repo.path().join("logo.png");
    let red = png(4, 4, [255, 0, 0, 255])?;
    fs::write(&path, &red)?;
    test_repo.commit("red")?;
    fs::write(&path, png(4, 4, [0, 0, 255, 255])?)?;
    test_repo.stage_all()?;
    fs::write(&path, red)?;

    let report = diff(
        test_repo.path(),
        &DiffSource::from_args(false, Some("HEAD"))?,
        &[],
    )?;
    assert_eq!(name_status(&report), "");
    Ok(())
}

#[test]
fn an_image_that_cannot_be_drawn_says_why_in_its_panel() -> Result<()> {
    // Cut inside the pixel data: the size still reads, the pixels do not.
    let mut truncated = png(64, 64, [255, 0, 0, 255])?;
    truncated.truncate(truncated.len() - 20);
    let text = semdiff_render::render_contents(
        &every_language(),
        None,
        Some(("logo.png".to_owned(), truncated)),
        &RenderOptions {
            width: 80,
            ..image_options(ImageMode::Blocks)
        },
    );
    assert!(text.contains("PNG 64×64"), "{text}");
    assert!(text.contains("preview failed: "), "{text}");
    Ok(())
}

/// An added 2×2 PNG of `size` bytes, rendered without previews.
fn padded_image(size: usize) -> Result<String> {
    // Decoders ignore what follows the image's end.
    let mut bytes = png(2, 2, [0, 0, 0, 255])?;
    bytes.resize(size, 0);
    Ok(semdiff_render::render_contents(
        &every_language(),
        None,
        Some(("logo.png".to_owned(), bytes)),
        &plain(),
    ))
}

#[test]
fn an_image_of_tens_of_megabytes_shows_its_stats() -> Result<()> {
    let text = padded_image(16 * 1024 * 1024 + 1)?;
    assert_eq!(text, "logo.png · PNG 2×2 · 16.0 MiB · new file\n");
    Ok(())
}

#[test]
fn an_image_too_large_to_read_is_a_plain_binary_file() -> Result<()> {
    let text = padded_image(64 * 1024 * 1024 + 1)?;
    assert_eq!(text, "logo.png · binary file changed\n");
    Ok(())
}

#[test]
fn each_repository_picks_languages_by_its_own_attributes() -> Result<()> {
    let language_in = |language: &str| -> Result<Option<&'static str>> {
        let test_repo = TestRepo::new()?;
        fs::write(
            test_repo.path().join(".gitattributes"),
            format!("*.conf semdiff={language}\n"),
        )?;
        fs::write(test_repo.path().join("a.conf"), "a: 1\n")?;
        test_repo.commit("before")?;
        fs::write(test_repo.path().join("a.conf"), "a: 2\n")?;
        let report = diff(test_repo.path(), &DiffSource::WorkingTreeVsIndex, &[])?;
        Ok(report
            .files
            .first()
            .and_then(semdiff_core::FileChange::language_name))
    };
    assert_eq!(language_in("yaml")?, Some("yaml"));
    assert_eq!(language_in("json")?, Some("json"));
    Ok(())
}

fn rendered(case: &str) -> Result<String> {
    Ok(render(&range_report(case)?, &plain()))
}

/// `path` edited from `before` to `after`.
fn rendered_edit(path: &str, before: &str, after: &str) -> String {
    rendered_edit_with(path, before, after, &plain())
}

fn rendered_edit_with(path: &str, before: &str, after: &str, options: &RenderOptions) -> String {
    let side = |text: &str| Some((path.to_owned(), text.as_bytes().to_vec()));
    semdiff_render::render_contents(&every_language(), side(before), side(after), options)
}

#[test]
fn a_split_line_names_no_old_line_past_its_statement() {
    let source = |body: &str| {
        format!(
            "function check(items: Item[]): void {{\n{body}  close(items);\n  report(items);\n}}\n"
        )
    };
    let before =
        source("  start(1);\n  items.forEach((item) => { const why = describe(item);\n  });\n");
    let after = source(
        "  start(2);\n  items.forEach((item) => {\n    const why = describe(\n      item\n    );\n  });\n",
    );
    let text = rendered_edit_with("a.ts", &before, &after, &osc1717());
    let last_row = visible(&text)
        .lines()
        .find(|line| line.ends_with("  item"))
        .map(str::to_owned)
        .expect("the last row of the statement");
    assert!(last_row.contains("]1717;1;e;5-5;;a.ts"), "{last_row}");
}

#[test]
fn an_edit_on_a_line_shared_with_its_class_or_object_shows() {
    let class = "export class Tax { rate() { return 1; } }\n";
    let edited = "export class Tax { rate() { return 2; } }\n";
    let sibling = "export class Order {\n}\n";
    for (before, after) in [
        (class.to_owned(), format!("  {edited}")),
        (format!("{class}{sibling}"), format!("{sibling}{edited}")),
        (
            "export const tax = { rate() { return 1; } };\n".to_owned(),
            "  export const tax = { rate() { return 2; } };\n".to_owned(),
        ),
    ] {
        let text = rendered_edit("shop.ts", &before, &after);
        assert_eq!(text.matches("return {+2+}[-1-];").count(), 1, "{text}");
    }
}

#[test]
fn members_and_their_class_edited_on_one_line_each_mark_their_own_change() {
    let text = rendered_edit(
        "shop.ts",
        "export class Tax { rate() { return 1; } base() { return 2; } }\n",
        "class Tax { rate() { return 3; } base() { return 4; } }\n",
    );
    assert_rows(
        &text,
        &[
            "~ [-export-] class Tax { rate() { return 1; } base() { return 2; } }",
            "  - export class Tax { rate() { return [-1-]; } base() { return 2; } }",
            "  + class Tax { rate() { return {+3+}; } base() { return 4; } }",
            "  - export class Tax { rate() { return 1; } base() { return [-2-]; } }",
            "  + class Tax { rate() { return 3; } base() { return {+4+}; } }",
        ],
    );
}

#[test]
fn code_beside_a_member_that_moved_shows_as_deleted_or_added() {
    let shared = "  static { setup(); } rate() { return compute(1, 2, 3); }";
    let with_member = "export class Order {\n  rate() { return compute(1, 2, 3); }\n}\n";
    // Beside a syntax error, a member isn't said to have moved.
    for (last, moved_to, moved_from) in [
        ("last = 2;", ", moved to Order", ", moved from Order"),
        ("last = ;", "", ""),
    ] {
        let class = format!("export class Tax {{\n  id = 1;\n{shared}\n  {last}\n}}\n");
        let both = format!("{class}export class Order {{\n}}\n");
        assert_rows(
            &rendered_edit("shop.ts", &both, with_member),
            &[&format!("- {shared}"), &format!("  ⋯ rate{moved_to}")],
        );
        assert_rows(
            &rendered_edit("shop.ts", with_member, &both),
            &[&format!("+ {shared}"), &format!("  ⋯ rate{moved_from}")],
        );
    }
}

#[test]
fn an_added_member_shows_the_lines_it_shares_once() {
    let first = "  if (test('adds', () => {\n    add();\n  })) passed++;\n";
    let second = "  if (test('clears', () => {\n    clear();\n  })) failed++;\n";
    let text = rendered_edit(
        "cart.test.js",
        &format!("function runTests() {{\n{first}}}\n"),
        &format!("function runTests() {{\n{first}{second}}}\n"),
    );
    for line in second.lines() {
        assert_eq!(text.matches(line.trim_start()).count(), 1, "{text}");
    }
}

#[test]
fn added_lines_come_first_below_a_line_added_in_the_same_hunk() -> Result<()> {
    let side = |text: &str| Some(("shop.ts".to_owned(), text.as_bytes().to_vec()));
    let text = semdiff_render::render_contents(
        &every_language(),
        side("export class Cart { total() { return 1; } }\n"),
        side("export const rate = 1;\nclass Cart { total() { return 2; } }\n"),
        &RenderOptions {
            changed_lines: semdiff_render::ChangedLines::AddedFirst,
            ..plain()
        },
    );
    let position = |row: &str| {
        text.lines()
            .position(|line| line.trim_start().starts_with(row))
            .with_context(|| format!("no {row} in {text}"))
    };
    assert!(
        position("+ class Cart")? < position("- export class Cart")?,
        "{text}"
    );
    Ok(())
}

/// `f` edited in the file at `path`, whose `source` stands for a chain of
/// operators by `{chain}`. Operators chained this long nest one node per
/// operator, deeper than a thread's stack holds the frames of a recursive
/// walk.
fn rendered_past_a_long_chain(path: &str, source: &str) -> String {
    let source = source.replace("{chain}", &vec!["1"; 50_000].join(" +\n    "));
    rendered_edit(path, &source, &source.replacen("return 1", "return 2", 1))
}

#[test]
fn an_edit_beside_a_long_typescript_chain_is_rendered() {
    let text = rendered_past_a_long_chain(
        "a.ts",
        "export function f() { return 1 }\nexport function g() { return {chain} + f() }\n",
    );
    assert_rows(&text, &["~ export function f() { return {+2+}[-1-] }"]);
}

#[test]
fn an_edit_beside_a_long_python_chain_is_rendered() {
    let text = rendered_past_a_long_chain(
        "a.py",
        "def f():\n    return 1\n\ndef g():\n    return ({chain} + f())\n",
    );
    assert_rows(&text, &["~     return {+2+}[-1-]"]);
}

#[test]
fn an_edit_beside_a_long_go_chain_is_rendered() {
    let text = rendered_past_a_long_chain(
        "a.go",
        "package a\n\nfunc f() int { return 1 }\n\nfunc g() int { return {chain} + f() }\n",
    );
    assert_rows(&text, &["~ func f() int { return {+2+}[-1-] }"]);
}

#[test]
fn an_edit_beside_a_long_rust_chain_is_rendered() {
    let text = rendered_past_a_long_chain(
        "a.rs",
        "fn f() -> i32 { return 1 }\n\nfn g() -> i32 { {chain} + f() }\n",
    );
    assert_rows(&text, &["~ fn f() -> i32 { return {+2+}[-1-] }"]);
}

#[test]
fn an_edit_beside_a_long_chain_in_a_constant_is_rendered() {
    let text = rendered_past_a_long_chain(
        "a.ts",
        "export function f() { return 1 }\nexport const total = {chain}\n",
    );
    assert_rows(&text, &["~ export function f() { return {+2+}[-1-] }"]);
}

#[test]
fn an_edit_beside_a_long_lua_chain_is_rendered() {
    let text = rendered_past_a_long_chain(
        "a.lua",
        "local function f() return 1 end\nlocal function g() return {chain} + f() end\n",
    );
    assert_rows(&text, &["~ local function f() return {+2+}[-1-] end"]);
}

/// The rows that say what changed or moved, as they show.
fn marked_rows(text: &str) -> Vec<&str> {
    text.lines()
        .filter(|row| row.starts_with(['-', '+', '~', '‹', '›']))
        .collect()
}

fn assert_rows(text: &str, rows: &[&str]) {
    for row in rows {
        assert!(
            text.lines().any(|line| line == *row),
            "no `{row}` in\n{text}"
        );
    }
}

fn assert_no_rows(text: &str, rows: &[&str]) {
    for row in rows {
        assert!(!text.lines().any(|line| line == *row), "`{row}` in\n{text}");
    }
}

#[test]
fn a_gain_only_line_is_one_row_in_the_line_diff_fallback() -> Result<()> {
    assert_rows(
        &rendered("syntax_errors")?,
        &[
            "~   return items.length{+ ++};",
            "~ import { a{+, b+} } from \"./a\";",
        ],
    );
    Ok(())
}

#[test]
fn a_line_diff_does_not_add_an_unchanged_blank_line() -> Result<()> {
    let text = rendered("syntax_errors")?;
    let added_blanks = text.lines().filter(|line| line.trim_end() == "+").count();
    assert_eq!(added_blanks, 1, "{text}");
    Ok(())
}

#[test]
fn a_syntax_error_does_not_add_the_entities_after_it() -> Result<()> {
    let text = rendered("py_syntax_errors")?;
    assert_no_rows(&text, &["+ class Box:"]);
    assert!(!text.contains("── Box"), "{text}");
    Ok(())
}

#[test]
fn a_broken_method_is_not_repeated_by_its_class() -> Result<()> {
    let text = rendered("py_missing_colon")?;
    let edits = text
        .lines()
        .filter(|line| line.contains("return {+4+}[-2-]"))
        .count();
    assert_eq!(edits, 1, "{text}");
    Ok(())
}

#[test]
fn a_broken_member_does_not_add_its_class_or_neighbours() -> Result<()> {
    let text = rendered("broken_member")?;
    assert_no_rows(
        &text,
        &[
            "+ export class Cart {",
            "+ export function checkout(cart: Cart) {",
        ],
    );
    assert!(!text.contains("peek L"), "{text}");
    Ok(())
}

#[test]
fn a_json_syntax_error_does_not_move_or_remove_unchanged_keys() -> Result<()> {
    let text = rendered("json_syntax_error")?;
    assert_no_rows(&text, &["- }", "+ }", "-   \"include\": [\"src\"]"]);
    assert_rows(&text, &["~     \"strict\": true{+,+}"]);
    Ok(())
}

/// A template line that the grammar can't read makes the whole tree an
/// error: the file shows as a line diff, every change in it.
#[test]
fn a_yaml_file_whose_tree_is_an_error_shows_every_change() -> Result<()> {
    let text = rendered("yaml_template_syntax_error")?;
    assert_rows(&text, &["-   HOST: {{ .Values.host | quote }}"]);
    Ok(())
}

#[test]
fn each_hunk_of_a_broken_data_file_names_its_block() {
    let edit = |gap: &str| {
        let source = |strict: &str, port: &str| {
            format!(
                "{{\n  \"a\": 1,\n  \"options\": {{\n    \"strict\": {strict}\n  }},\n{gap}  \"server\": {{\n    \"port\": {port}\n  }}\n}}\n"
            )
        };
        rendered_edit(
            "app.json",
            &source("true", "80"),
            &source("true,\n    \"paths\": {", "81"),
        )
    };
    let text =
        edit("  \"b\": 2,\n  \"c\": 3,\n  \"d\": 4,\n  \"e\": 5,\n  \"f\": 6,\n  \"g\": 7,\n");
    let expected = [
        "── options L3–8",
        "    \"options\": {",
        "~     \"strict\": true{+,+}",
        "+     \"paths\": {",
        "    },",
        "    \"b\": 2,",
        "    \"c\": 3,",
        "  ⋯ 4 unchanged lines",
        "── server L13–15",
        "    \"server\": {",
    ]
    .join("\n");
    assert!(text.contains(&expected), "{text}");

    // A hunk with changes of both blocks is in neither.
    let text = edit("  \"b\": 2,\n");
    assert_rows(
        &text,
        &[
            "~     \"strict\": true{+,+}",
            "~     \"port\": {+81+}[-80-]",
        ],
    );
    assert!(!text.contains("──"), "{text}");
}

/// A `-` row directly followed by a `+` row with the same text.
fn identical_pairs(text: &str) -> Vec<&str> {
    text.lines()
        .zip(text.lines().skip(1))
        .filter(|(removed, added)| {
            removed
                .strip_prefix('-')
                .is_some_and(|rest| added.strip_prefix('+') == Some(rest))
        })
        .map(|(removed, _)| removed)
        .collect()
}

#[test]
fn no_line_is_removed_and_added_unchanged() -> Result<()> {
    for case in ["tsx_edits", "whitespace_only", "module_around_move"] {
        let text = rendered(case)?;
        let pairs = identical_pairs(&text);
        assert!(pairs.is_empty(), "{case}: {pairs:?} in\n{text}");
    }
    Ok(())
}

#[test]
fn a_newline_added_at_the_end_of_the_file_is_marked_on_its_line() -> Result<()> {
    assert_rows(
        &rendered("whitespace_only")?,
        &["~ import { a } from \"./a\";{+⏎+}"],
    );
    Ok(())
}

#[test]
fn a_newline_added_or_dropped_at_the_end_of_the_file_is_marked() -> Result<()> {
    assert_rows(
        &rendered("eof_line_diff")?,
        &["~ three{+⏎+}", "~ const b = 2;[-⏎-]"],
    );
    Ok(())
}

#[test]
fn a_key_named_below_its_comment_is_left_out_of_the_header() -> Result<()> {
    assert_rows(
        &rendered("data_comments_above")?,
        &[
            "── settings.yaml L2–3 added",
            "── settings.yaml › jobs L10–12 added",
        ],
    );
    Ok(())
}

#[test]
fn lines_that_moved_in_another_order_are_moves() -> Result<()> {
    assert_rows(
        &rendered("changed_statement_moves")?,
        &[
            "‹ import { RegularShopBasketSchema } from '#common/schemas/regularShopBasket'",
            "‹ import { checkItem } from 'checker'",
            "› import { checkItem } from 'checker'",
            "› import { RegularShopBasketSchema } from '#common/schemas/regularShopBasket'",
        ],
    );
    Ok(())
}

#[test]
fn a_member_moved_to_another_parent_says_where_from() -> Result<()> {
    assert_rows(
        &rendered("field_moves_out")?,
        &["── a › x → b › x moved L2 → L5, unchanged"],
    );
    Ok(())
}

#[test]
fn a_token_that_only_grew_marks_what_it_gained() -> Result<()> {
    assert_rows(&rendered("file_rename")?, &["~   return 3{+3+};"]);
    Ok(())
}

#[test]
fn the_pager_marks_a_newline_added_at_the_end_of_a_line_diff() -> Result<()> {
    let test_repo = TestRepo::with_changes("eof_line_diff", false)?;
    test_repo.commit("after")?;
    let patch = committed_patch(&test_repo)?;
    assert_eq!(
        render_patch_stream(test_repo.path(), &patch, &plain()),
        render(&range_report("eof_line_diff")?, &plain())
    );
    Ok(())
}

#[test]
fn the_pager_marks_a_newline_added_at_the_end_of_a_crlf_file() -> Result<()> {
    let patch = "diff --git a/notes.txt b/notes.txt\n\
                 index deadbee..cafe123 100644\n\
                 --- a/notes.txt\n\
                 +++ b/notes.txt\n\
                 @@ -1,2 +1,2 @@\n \
                 one\r\n\
                 -two\n\
                 \\ No newline at end of file\n\
                 +two\r\n";
    let test_repo = TestRepo::new()?;
    let text = render_patch_stream(test_repo.path(), patch, &plain());
    assert_rows(&text, &["~ two{+⏎+}"]);
    Ok(())
}

#[test]
fn a_name_only_a_hidden_line_shows_stays_in_the_header() {
    let before = "/**\n * Counts down\n * to zero\n * one step\n * at a time.\n */\n\
                  function countdown(n: number): number {\n  const a = 1;\n  const b = 2;\n\
                  \x20 const c = 3;\n  const d = 4;\n  const e = 5;\n  const f = 6;\n\
                  \x20 return countdown(n - 1);\n}\n";
    let text = rendered_edit("t.ts", before, &before.replace("n - 1", "n - 2"));
    assert!(
        text.lines().any(|line| line.starts_with("── countdown ")),
        "{text}"
    );
}

#[test]
fn a_renamed_member_sits_in_its_parents_block() {
    let before = "class Cart {\n  total(): number {\n    return 1;\n  }\n}\n";
    let after = "class Cart extends Base {\n  sum(): number {\n    return 1;\n  }\n}\n";
    let text = rendered_edit("t.ts", before, after);
    assert!(
        text.contains(
            "~ class Cart {+extends Base+} {\n  ── Cart › total → sum L2–4 renamed, body unchanged\n  }\n"
        ),
        "{text}"
    );
}

#[test]
fn a_deleted_statement_holds_its_deleted_declaration() -> Result<()> {
    let text = rendered("nested_in_statement")?;
    let block: Vec<&str> = text
        .lines()
        .skip_while(|line| !line.starts_with("── src/top.ts › module"))
        .take(5)
        .collect();
    assert_eq!(
        block.get(1..),
        Some(
            &[
                "- if (a) {",
                "  ── src/top.ts L2 deleted",
                "  -   const a = 0;",
                "- }"
            ][..]
        ),
        "{text}"
    );
    Ok(())
}

#[test]
fn a_deleted_statement_holds_a_declaration_on_its_last_line() {
    let text = rendered_edit(
        "m.py",
        "x = 1\nif x:\n    def f():\n        pass\n",
        "x = 1\n",
    );
    assert!(
        text.contains("- if x:\n  ── L3–4 deleted\n  -     def f():\n"),
        "{text}"
    );
}

#[test]
fn a_module_block_holds_no_top_level_entity_beside_a_statement() {
    let text = rendered_edit(
        "m.py",
        "x = 1\nif x:\n    def f():\n        pass\ndef g():\n    pass\n",
        "x = 1\n",
    );
    assert!(
        text.contains(
            "- if x:\n  ── L3–4 deleted\n  -     def f():\n  -         pass\n\n── L5–6 deleted\n"
        ),
        "{text}"
    );
}

#[test]
fn members_reordered_in_a_renamed_class_did_not_move_out() {
    let before = "class Cart {\n  first(): number {\n    return 1;\n  }\n\n\
                  \x20 second(): number {\n    return 2;\n  }\n}\n";
    let after = "class Basket {\n  second(): number {\n    return 2;\n  }\n\n\
                 \x20 first(): number {\n    return 1;\n  }\n}\n";
    let text = rendered_edit("t.ts", before, after);
    assert!(!text.contains("Cart › "), "{text}");
}

#[test]
fn a_string_edited_mid_way_marks_only_the_edit() -> Result<()> {
    assert_rows(
        &rendered("go_consumers")?,
        &["~ \treturn fmt.Sprintf(\"{+EUR +}[-€-]%.2f\", amount)"],
    );
    assert_rows(&rendered("go_consts")?, &["~ \tVersion = \"1.{+1+}[-0-]\""]);
    Ok(())
}

#[test]
fn a_one_line_string_diffs_by_word() -> Result<()> {
    assert_rows(
        &rendered("py_strings")?,
        &[
            "~     return \"hello{+ there+}\\n\" + name",
            "~     return f\"{amount:{+,+}.2f}\"",
            "~     return f\"{'-' * width:>{width}}\\t| {+fine+}[-ok-]\"",
        ],
    );
    Ok(())
}

#[test]
fn names_swapped_for_names_are_one_row() -> Result<()> {
    assert_rows(
        &rendered("go_method_retype")?,
        &[
            "~ \t{+s+}[-c-].{+Side+}[-Radius-] *= factor",
            "~ \t{+s+}[-c-].{+Side+}[-Radius-] += 1",
        ],
    );
    Ok(())
}

#[test]
fn a_number_ending_a_word_marks_only_its_digits() -> Result<()> {
    assert_rows(
        &rendered("json_comments")?,
        &["~     \"target\": \"es202{+2+}[-0-]\", // {+modern+}[-old-] target"],
    );
    Ok(())
}

#[test]
fn other_statements_and_rewritten_lines_stay_two_rows() {
    let cases = [
        ("if (a.len > 0) {", "while (a.len > 1) {"),
        (
            "call(alpha, beta, gamma, keep)",
            "other(one, two, three, keep)",
        ),
        ("v1", "v2"),
    ];
    for (old, new) in cases {
        let text = rendered_edit(
            "notes.txt",
            &format!("a\n{old}\nb\n"),
            &format!("a\n{new}\nb\n"),
        );
        assert_rows(&text, &[&format!("- {old}"), &format!("+ {new}")]);
    }
    let text = rendered_edit("notes.txt", "a\nx = 0x10\nb\n", "a\nx = 0x20\nb\n");
    assert_rows(&text, &["~ x = {+0x20+}[-0x10-]"]);
}

#[test]
fn a_line_that_kept_only_punctuation_was_replaced_whole() {
    let text = rendered_edit("notes.txt", "a\nx;\nb\n", "a\nreturn y;\nb\n");
    assert_rows(&text, &["- x;", "+ return y;"]);
}

#[test]
fn a_line_with_marker_text_is_not_marked() {
    let text = rendered_edit(
        "notes.md.txt",
        "a\nfoo [-x-] bar\nb\n",
        "a\nfoo {+y+} bar\nb\n",
    );
    assert_rows(&text, &["- foo [-x-] bar", "+ foo {+y+} bar"]);
}

#[test]
fn a_line_diff_marks_replaced_spans_in_colour() -> Result<()> {
    let options = RenderOptions {
        color: true,
        ..plain()
    };
    let text = strip_colors(&render(&range_report("syntax_errors")?, &options));
    assert_rows(&text, &["~ import { a, b } from \"./a\";"]);
    Ok(())
}

#[test]
fn an_escape_is_a_token_of_its_own() {
    let text = rendered_edit(
        "t.py",
        "def f():\n    return \"\\nHello world\"\n",
        "def f():\n    return \"\\nGoodbye world\"\n",
    );
    assert_rows(&text, &["~     return \"\\n{+Goodbye+}[-Hello-] world\""]);
}

#[test]
fn indentation_after_a_line_continuation_is_layout() {
    let text = rendered_edit(
        "t.rs",
        "fn f() -> &'static str {\n    \"foo \\\n     bar\"\n}\n",
        "fn f() -> &'static str {\n    \"foo \\\n         bar\"\n}\n",
    );
    assert!(text.contains("formatting only"), "{text}");
}

#[test]
fn a_word_changed_in_a_syntax_error_is_not_formatting() {
    let text = rendered_edit(
        "t.md",
        "- one\n\n    <b>\n    <i>two</i>\n\n    three\n",
        "- one\n\n    <b>\n    <i>four</i>\n\n    three\n",
    );
    assert_rows(&text, &["~     <i>{+four+}[-two-]</i>"]);
}

#[test]
fn spaces_inside_a_data_string_are_its_value() {
    let text = rendered_edit(
        "t.json",
        "{\"a\": \"hello  world\"}\n",
        "{\"a\": \"hello world\"}\n",
    );
    assert!(!text.contains("formatting only"), "{text}");
}

#[test]
fn an_index_stays_in_the_header_when_the_row_shows_the_number() {
    let text = rendered_edit(
        "ports.json",
        "{\n  \"ports\": [\n    80,\n    1,\n    2\n  ]\n}\n",
        "{\n  \"ports\": [\n    80,\n    1,\n    22\n  ]\n}\n",
    );
    assert_rows(&text, &["── ports[2] L5"]);
}

#[test]
fn changed_items_of_an_array_share_its_block() {
    let text = rendered_edit(
        "ports.json",
        "[\n  {\n    \"ports\": [\n      80,\n      90,\n      443\n    ]\n  }\n]\n",
        "[\n  {\n    \"ports\": [\n      81,\n      90,\n      444\n    ]\n  }\n]\n",
    );
    assert_rows(&text, &["── [0] › ports L4–6"]);
}

#[test]
fn a_moved_import_is_shown() -> Result<()> {
    let text = rendered("tsx_edits")?;
    assert!(
        text.lines()
            .any(|line| line.contains("import { fetchUser } from \"./api\";")),
        "{text}"
    );
    Ok(())
}

#[test]
fn a_swapped_import_shows_as_moved_past_the_other() {
    let text = rendered_edit(
        "m.py",
        "import a\nimport b\n\nx = 1\n",
        "import b\nimport a\n\nx = 1\n",
    );
    assert_rows(&text, &["› import b", "  import a", "‹ import b"]);
}

#[test]
fn imports_swapped_at_the_end_of_the_file_show_each_once() {
    let text = rendered_edit("m.py", "import a\nimport b\n", "import b\nimport a\n");
    let shown = |line: &str| text.lines().filter(|row| row.ends_with(line)).count();
    assert_eq!((shown("import a"), shown("import b")), (1, 2), "{text}");
}

#[test]
fn a_module_line_removed_below_a_function_stays_below_it() {
    let text = rendered_edit(
        "m.py",
        "import a\n\ndef f():\n    return 1\n\nx = 2\ny = 3\n",
        "import a\n\ndef f():\n    return 1\n\ny = 3\n",
    );
    assert_rows(&text, &["── module L6", "- x = 2", "  y = 3"]);
}

#[test]
fn a_line_diff_marks_a_carriage_return_and_an_indentation() {
    let text = rendered_edit(
        "b.ts",
        "let a = 1;\nif (x) {\n  call();\n}\nfunction f( {\n",
        "let a = 1;\r\nif (x) {\n    call();\n}\nfunction f( {\n",
    );
    assert_rows(&text, &["~ let a = 1;{+␍+}", "~   {+  +}call();"]);
}

#[test]
fn a_line_diff_marks_a_lost_carriage_return() {
    let text = rendered_edit(
        "b.ts",
        "let a = 1;\r\nfunction f( {\n",
        "let a = 1;\nfunction f( {\n",
    );
    assert_rows(&text, &["~ let a = 1;[-␍-]"]);
}

#[test]
fn a_line_diff_marks_a_carriage_return_beside_a_gained_line_break() {
    let text = rendered_edit("b.ts", "f( {\nlet a = 1;", "f( {\nlet a = 1;\r\n");
    assert_rows(&text, &["~ let a = 1;{+␍+}{+⏎+}"]);
}

#[test]
fn a_line_diff_marks_an_indentation_beside_a_gained_line_break() {
    let text = rendered_edit("b.ts", "f( {\n  let a = 1;", "f( {\n    let a = 1;\r\n");
    assert_rows(&text, &["~   {+  +}let a = 1;{+␍+}{+⏎+}"]);
}

#[test]
fn a_module_marks_a_statement_that_only_gained_a_carriage_return() {
    let text = rendered_edit("b.ts", "foo();\nbar();\n", "foo();\r\nbar();\n");
    assert_rows(&text, &["~ foo();{+␍+}"]);
}

#[test]
fn a_module_marks_a_declaration_that_only_gained_a_carriage_return() {
    let text = rendered_edit(
        "b.ts",
        "let a = 1;\nlet b = 2;\n",
        "let a = 1;\r\nlet b = 2;\n",
    );
    assert_rows(&text, &["~ let a = 1;{+␍+}"]);
}

#[test]
fn a_file_converted_to_crlf_marks_each_line() {
    let text = rendered_edit(
        "b.ts",
        "let a = 1;\nlet b = 2;\n",
        "let a = 1;\r\nlet b = 2;\r\n",
    );
    assert_rows(&text, &["~ let a = 1;{+␍+}", "~ let b = 2;{+␍+}"]);
    assert!(!text.contains("‹"), "{text}");
}

#[test]
fn a_changed_declaration_that_gained_a_carriage_return_shows_once() {
    let text = rendered_edit(
        "b.ts",
        "let a = 1;\nlet b = 2;\n",
        "let a = 2;\r\nlet b = 2;\n",
    );
    assert_eq!(text.matches("let a = {+2+}[-1-];").count(), 1, "{text}");
}

#[test]
fn a_module_marks_a_reindented_statement() {
    let text = rendered_edit("b.ts", "foo();\nbar();\n", "  foo();\nbar();\n");
    assert_rows(&text, &["~ {+  +}foo();"]);
}

#[test]
fn a_block_put_around_a_module_statement_marks_only_the_block() {
    let text = rendered_edit(
        "b.ts",
        "foo();\nbar();\n",
        "if (ready) {\n  foo();\n}\nbar();\n",
    );
    assert_rows(&text, &["+ if (ready) {", "    foo();", "+ }"]);
}

#[test]
fn a_line_diff_marks_a_carriage_return_ending_the_file() {
    let text = rendered_edit("b.txt", "a\nb\r", "a\nb\n");
    assert_rows(&text, &["~ b{+⏎+}[-␍-]"]);
}

#[test]
fn a_line_diff_marks_no_carriage_return_both_lines_keep() {
    let text = rendered_edit("b.ts", "f( {\r\n  a\r\n    a\r\n", "f( {\r\n    a\r\n");
    assert!(!text.contains('␍'), "{text}");
}

#[test]
fn an_entitys_line_diff_marks_an_indentation() {
    let text = rendered_edit(
        "draft.ts",
        "function clean(a: number): number {\n  return a + 1;\n}\n\n\
         function draft(items: string[]): number {\n  const n = 1;\n  return items.length;\n}\n",
        "function clean(a: number): number {\n  return a + 2;\n}\n\n\
         function draft(items: string[]: number {\n    const n = 1;\n  return items.length +;\n}\n",
    );
    assert_rows(&text, &["~   {+  +}const n = 1;"]);
    assert!(text.contains("L5–8 syntax error, line diff"), "{text}");
}

#[test]
fn a_dedented_line_marks_no_unchanged_token() -> Result<()> {
    assert_rows(
        &rendered("py_dedent")?,
        &["-             log(item)", "+         log(item)"],
    );
    Ok(())
}

#[test]
fn joining_a_call_onto_one_line_shows_the_joined_line() -> Result<()> {
    let text = rendered("reflow_join_comma")?;
    assert_rows(&text, &["~   call(first, second[-,-]);"]);
    assert_no_rows(&text, &["~     second[-,-]"]);
    Ok(())
}

#[test]
fn a_block_scalar_is_compared_by_word() -> Result<()> {
    assert_rows(
        &rendered("yaml_workflow")?,
        &["~           npm test{+ -- --coverage+}"],
    );
    Ok(())
}

#[test]
fn swapped_alternatives_keep_their_unchanged_brace() -> Result<()> {
    assert_rows(
        &rendered("rust_inline_replace")?,
        &["~             DiffTag::{+Equal+}[-Replace-] | DiffTag::{+Replace+}[-Equal-] => {"],
    );
    Ok(())
}

/// The rows that change something, without records, the margin and marks.
fn changed_rows(text: &str) -> Vec<String> {
    changed_stretches(text).concat()
}

/// The changed rows of each stretch that no other row interrupts.
fn changed_stretches(text: &str) -> Vec<Vec<String>> {
    let is_changed = |row: &String| row.starts_with(['-', '+', '~', '‹', '›']);
    let rows: Vec<String> = text
        .lines()
        .map(|line| {
            let row: String = line
                .split("\x1b]1717;")
                .map(|part| part.split_once('\x07').map_or(part, |(_, rest)| rest))
                .collect();
            ["[-", "-]", "{+", "+}"]
                .iter()
                .fold(row, |row, mark| row.replace(mark, ""))
                .trim_start_matches(|character: char| {
                    character.is_ascii_digit() || " u─┌│└".contains(character)
                })
                .to_owned()
        })
        .collect();
    rows.chunk_by(|row, next| is_changed(row) == is_changed(next))
        .filter(|stretch| stretch.first().is_some_and(is_changed))
        .map(<[String]>::to_vec)
        .collect()
}

/// Only a view with records shows some of the whitespace that it stages, and it
/// draws as changed some rows that the other keeps as context. So this compares
/// the rows that both have, between the context of the view without records.
#[test]
fn both_views_show_their_changed_rows_in_the_same_order() -> Result<()> {
    for entry in fs::read_dir(fixture("cart", "before").join("../.."))? {
        let case = entry?.file_name().to_string_lossy().into_owned();
        let report = range_report(&case)?;
        for changed_lines in [
            semdiff_render::ChangedLines::RemovedFirst,
            semdiff_render::ChangedLines::AddedFirst,
        ] {
            let text = |options: RenderOptions| {
                render(
                    &report,
                    &RenderOptions {
                        changed_lines,
                        ..options
                    },
                )
            };
            let staging = changed_rows(&text(osc1717()));
            for stretch in changed_stretches(&text(plain())) {
                let mut below = staging.iter();
                let in_order = stretch
                    .iter()
                    .filter(|row| staging.contains(row))
                    .all(|row| below.any(|other| other == row));
                assert!(
                    in_order,
                    "{case}, {changed_lines:?}: {stretch:#?} in {staging:#?}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn statements_whose_lines_are_interwoven_are_rewritten_as_one() -> Result<()> {
    let report = range_report("rust_interwoven_statements")?;
    for (changed_lines, sides) in [
        (semdiff_render::ChangedLines::RemovedFirst, ['-', '+']),
        (semdiff_render::ChangedLines::AddedFirst, ['+', '-']),
    ] {
        for options in [plain(), osc1717()] {
            let text = render(
                &report,
                &RenderOptions {
                    changed_lines,
                    ..options
                },
            );
            let stretches = changed_stretches(&text);
            for stretch in stretches
                .iter()
                .flat_map(|stretch| stretch.split(|row| row.starts_with('~')))
            {
                let mut blocks: Vec<char> = stretch
                    .iter()
                    .filter_map(|row| row.chars().next())
                    .filter(|marker| ['-', '+'].contains(marker))
                    .collect();
                blocks.dedup();
                assert!(
                    blocks == sides || blocks.len() < 2,
                    "{changed_lines:?}: {stretch:#?}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn neighbouring_statements_are_one_block_without_emphasis() -> Result<()> {
    let options = RenderOptions {
        emphasis: false,
        ..plain()
    };
    let text = render(&range_report("rust_edits_beside_lines")?, &options);
    let block = "\
-     let parcels = Some(&order.parcels);
-     if order.listed.as_ref() == parcels || goods.listing.as_ref() == parcels {
+     let range = order.range();
+     if order.listed == range || goods.listing == range {
";
    assert!(text.contains(block), "{text}");
    Ok(())
}

#[test]
fn an_edited_line_stays_beside_its_old_version() -> Result<()> {
    let report = range_report("rust_edits_beside_lines")?;
    let added_first = RenderOptions {
        changed_lines: semdiff_render::ChangedLines::AddedFirst,
        ..plain()
    };
    for (options, rows) in [
        (
            plain(),
            [
                "-         customer_name: user.[-name.trim(-]),\n\
                 +         customer_name: {+greeting(&+}user.{+nickname+}),\n\
                 -         customer_title: user.title.to_uppercase(),",
                "-         account: open_account(),\n\
                 -         customer_name: user.[-name.trim(-]),\n\
                 +         customer_name: {+greeting(&+}user.{+nickname+}),",
            ],
        ),
        (
            added_first,
            [
                "+         customer_name: {+greeting(&+}user.{+nickname+}),\n\
                 -         customer_name: user.[-name.trim(-]),\n\
                 +         customer_title: shorten(&user.title, 80),",
                "-         account: open_account(),\n\
                 +         customer_name: {+greeting(&+}user.{+nickname+}),\n\
                 -         customer_name: user.[-name.trim(-]),",
            ],
        ),
    ] {
        let text = render(&report, &options);
        for rows in rows {
            assert!(text.contains(rows), "no\n{rows}\nin\n{text}");
        }
    }
    Ok(())
}

#[test]
fn a_rewritten_branch_shows_its_old_lines_before_its_new_ones() -> Result<()> {
    let text = rendered("rust_rewritten_branch")?;
    let rows = [
        "-                 let item = self.place.and_then(|at| saved.iter().rev().nth(at));",
        "-                 self.item = Item::copy(item.unwrap_or(&EMPTY), 1);",
        "-             }",
        "+         } else if key == Key::Up || key == Key::Down {",
        "+             let older = key == Key::Up;",
        "+             let saved = saved.iter().rev();",
        "+             self.history.step(older, saved, &mut self.item);",
    ]
    .join("\n");
    assert!(text.contains(&rows), "no\n{rows}\nin\n{text}");
    Ok(())
}

#[test]
fn a_replaced_statement_is_not_paired_with_an_unrelated_one() -> Result<()> {
    let text = rendered("block_added_beside_return")?;
    assert_rows(&text, &["-   log(id);", "+   if (id) {"]);
    Ok(())
}

/// The file header's rows after its first: the entity list.
fn entity_list(text: &str) -> Vec<&str> {
    text.lines()
        .skip(1)
        .take_while(|line| !line.starts_with("── "))
        .filter(|line| !line.trim().is_empty())
        .collect()
}

#[test]
fn the_file_header_lists_only_entities_whose_block_shows_no_rows() -> Result<()> {
    let text = rendered("cart")?;
    let list = entity_list(&text).join("\n");
    for shown in [
        "↕ Cart › clear",
        "→ Cart › removeItem⇢deleteItem",
        "≡ Cart › total",
    ] {
        assert!(list.contains(shown), "no `{shown}` in\n{text}");
    }
    for name in [
        "module",
        "formatPrice",
        "legacyTotal",
        "addItem",
        "summary",
        "isEmpty",
    ] {
        assert!(!list.contains(name), "`{name}` in\n{text}");
    }
    let text = rendered("added_above_syntax_error")?;
    assert!(entity_list(&text).is_empty(), "{text}");
    Ok(())
}

#[test]
fn a_changed_child_sits_in_its_parents_block_not_counted_as_unchanged() -> Result<()> {
    let text = rendered("container")?;
    assert!(
        text.contains("~ export class Repo {+extends Base+} {\n  ── Repo L2–4\n"),
        "{text}"
    );
    assert_rows(&text, &["  ⋯ 5 unchanged lines"]);
    assert_no_rows(&text, &["  ⋯ 8 unchanged lines"]);
    Ok(())
}

#[test]
fn a_grandchild_whose_parent_has_no_block_sits_in_the_grandparents() {
    let text = rendered_edit(
        "t.ts",
        "class A {\n  b() {\n    const c = (x: number) => x * 2;\n    return 1;\n  }\n}\n",
        "class A extends Base {\n  b() {\n    const c = (x: number) => x * 3;\n    return 1;\n  }\n}\n",
    );
    let headers: Vec<&str> = text
        .lines()
        .filter(|line| line.trim_start().starts_with("──"))
        .collect();
    assert_eq!(headers, ["── L1–6", "  ── A › b L3"], "{text}");
    assert!(!text.contains("changed below"), "{text}");
    assert!(!text.contains("\n\n── A › b"), "{text}");
}

#[test]
fn a_parents_row_after_a_nested_child_is_the_parents_again() -> Result<()> {
    let text = render(&range_report("container")?, &osc1717());
    let row = text
        .lines()
        .find(|line| line.ends_with("⋯ 5 unchanged lines"))
        .context("no unchanged row")?;
    assert!(
        row.starts_with("\x1b]1717;1;s;;src/repo.ts::class::Repo;")
            && row.contains("\x1b]1717;1;b;src/repo.ts::class::Repo;"),
        "{row:?}"
    );
    Ok(())
}

#[test]
fn blocks_follow_their_first_changed_line() {
    let before = "export function a() {\n  return 1;\n}\n";
    let after = "export function a() {\n  return 2;\n}\n\nimport { b } from \"./b\";\n";
    let text = rendered_edit("t.ts", before, after);
    let headers: Vec<&str> = text.lines().filter(|line| line.starts_with("──")).collect();
    assert_eq!(headers, ["── L1–3", "── module L4–5 added"], "{text}");
}

#[test]
fn a_blank_line_between_entities_shows_between_their_blocks() {
    let before = "function a() {\n  return 1;\n}\nfunction b() {\n  return 1;\n}\n";
    let after = "function a() {\n  return 2;\n}\n\nfunction b() {\n  return 2;\n}\n";
    let text = rendered_edit("t.ts", before, after);
    let headers: Vec<&str> = text.lines().filter(|line| line.starts_with("──")).collect();
    assert_eq!(
        headers,
        [
            "── L1–3",
            "── module L4 whitespace between entities",
            "── L5–7"
        ],
        "{text}"
    );
}

#[test]
fn an_import_above_an_entity_shows_first() {
    let text = rendered_edit(
        "t.ts",
        "const x = 1;\n",
        "import { b } from \"./b\";\nconst x = 2;\n",
    );
    let headers: Vec<&str> = text.lines().filter(|line| line.starts_with("──")).collect();
    assert_eq!(headers, ["── module L1 added", "── L2"], "{text}");
}

#[test]
fn a_module_block_splits_where_it_skips_lines() -> Result<()> {
    let text = rendered("module_only")?;
    let headers: Vec<&str> = text.lines().filter(|line| line.starts_with("──")).collect();
    assert_eq!(
        headers,
        ["── module L1–2", "── L4", "── module L10"],
        "{text}"
    );
    assert!(!text.contains("unchanged lines"), "{text}");
    Ok(())
}

#[test]
fn crossing_moves_keep_their_ends_in_one_block() {
    let function = "function f() {\n  return 1;\n}\n";
    let text = rendered_edit(
        "t.ts",
        &format!("alpha();\n{function}beta();\n"),
        &format!("beta();\n{function}alpha();\n"),
    );
    let headers: Vec<&str> = text.lines().filter(|line| line.starts_with("──")).collect();
    assert_eq!(headers, ["── module L1–5"], "{text}");
}

#[test]
fn a_rename_that_changes_only_the_name_is_collapsed() {
    let rust = |name: &str| {
        format!(
            "struct {name}<T>(T);\nimpl<T> {name}<T> {{\n    fn get(&self) {{}}\n}}\nimpl std::fmt::Display for {name}<u8> {{\n    fn fmt(&self) {{}}\n}}\n"
        )
    };
    let cases = [
        rendered_edit("cart.rs", &rust("Cart"), &rust("Basket")),
        rendered_edit(
            "m.lua",
            "local M = {}\nfunction M.M(x)\n  return x\nend\nreturn M\n",
            "local M = {}\nfunction M.helper(x)\n  return x\nend\nreturn M\n",
        ),
    ];
    for text in cases {
        assert!(
            !text.contains(" renamed\n") && !text.lines().any(|line| line.starts_with('~')),
            "{text}"
        );
        let list = text.lines().nth(2).unwrap_or_default();
        let items: Vec<&str> = list.split("   ").map(str::trim).collect();
        let unique: HashSet<&&str> = items.iter().collect();
        assert_eq!(items.len(), unique.len(), "{text}");
    }
}

#[test]
fn an_added_child_sits_in_its_parents_block() {
    let text = rendered_edit(
        "t.ts",
        "export function a() {\n}\n",
        "export function a() {\n  if (a) {\n    const b = (x: number) => x * 2;\n  }\n}\n",
    );
    assert!(
        text.contains(
            "+   if (a) {\n  ── a L3 added\n  +     const b = (x: number) => x * 2;\n+   }\n"
        ),
        "{text}"
    );
}

#[test]
fn a_deleted_child_sits_in_its_parents_block() {
    let text = rendered_edit(
        "t.ts",
        "export function a() {\n  if (a) {\n    const b = (x: number) => x * 2;\n  }\n  return 1;\n}\n",
        "export function a() {\n  if (a) {\n  }\n  return 2;\n}\n",
    );
    assert!(
        text.contains(
            "    if (a) {\n  ── a L3 deleted\n  -     const b = (x: number) => x * 2;\n    }\n"
        ),
        "{text}"
    );
}

#[test]
fn a_value_replaced_beside_a_lost_comma_is_one_row() {
    let text = rendered_edit(
        "c.json",
        "{\n  \"logging\": {\n    \"level\": \"info\",\n    \"file\": \"app.log\"\n  }\n}\n",
        "{\n  \"logging\": {\n    \"level\": \"debug\"\n  }\n}\n",
    );
    assert!(
        text.contains("~     \"level\": \"{+debug+}[-info-]\"[-,-]\n"),
        "{text}"
    );
}

#[test]
fn a_join_that_drops_an_operator_is_no_reflow() {
    let text = rendered_edit(
        "t.ts",
        "export function f() {\n  return g(!\n    ready);\n}\n",
        "export function f() {\n  return g(ready);\n}\n",
    );
    assert!(!text.contains("~   return g([-!-]ready);"), "{text}");
}

#[test]
fn a_blank_line_added_with_a_member_is_no_unchanged_line() {
    let text = rendered_edit(
        "t.rs",
        "struct X;\nimpl X {\n    fn a(&self) -> u32 {\n        1\n    }\n}\n",
        "struct X;\nimpl X {\n    fn a(&self) -> u32 {\n        1\n    }\n\n    fn b(&self) -> u32 {\n        3\n    }\n}\n",
    );
    assert!(
        text.contains("  impl X {\n  ⋯ 3 unchanged lines\n+ \n+     fn b(&self) -> u32 {\n"),
        "{text}"
    );
}

#[test]
fn an_added_member_shows_where_it_sits() -> Result<()> {
    let text = rendered("go_consts")?;
    assert_rows(
        &text,
        &["  const (", "  ⋯ 3 unchanged lines", "+ \tModeExec", "  )"],
    );
    Ok(())
}

#[test]
fn a_member_moved_into_another_parent_shows_where_it_sits() {
    let text = rendered_edit(
        "t.ts",
        "class A {\n  x() {\n    return 1;\n  }\n  w() {}\n}\nclass B {\n  y() {}\n}\n",
        "class A {\n  w() {}\n}\nclass B {\n  y() {}\n  x() {\n    return 1;\n  }\n}\n",
    );
    let block = "── A › x → B › x moved L2 → L6, unchanged\n  class B {\n  ⋯ 1 unchanged line\n›   x() {\n  ⋯ 2 unchanged lines\n  }\n";
    assert!(text.contains(block), "{text}");
}

#[test]
fn a_moved_member_shows_its_parent_beside_module_changes() {
    let text = rendered_edit(
        "t.ts",
        "class Square {\n  area() {\n    return 1;\n  }\n  p() {}\n}\n\nclass Circle {\n  label() {}\n}\n",
        "import a from \"a\";\nclass Circle {\n  area() {\n    return 1;\n  }\n}\n\nclass Square {\n  p() {}\n  label() {}\n}\nlet z = 1;\n",
    );
    assert!(text.contains("  class Circle {\n›   area() {\n"), "{text}");
}

#[test]
fn a_moved_member_names_a_parent_with_a_where_clause() {
    let text = rendered_edit(
        "t.rs",
        "struct A;\nimpl A {\n    fn x() {}\n}\nimpl<T> B<T>\nwhere\n    T: Clone,\n{\n}\n",
        "struct A;\nimpl A {}\nimpl<T> B<T>\nwhere\n    T: Clone,\n{\n    fn x() {}\n}\n",
    );
    assert!(
        text.contains("  impl<T> B<T>\n  ⋯ 3 unchanged lines\n›     fn x() {}\n"),
        "{text}"
    );
}

#[test]
fn whole_added_and_deleted_entities_emit_every_line_record_and_own_span() {
    let before = "\
fn price(x: u32) -> u32 {
    x
}

fn tax(x: u32) -> u32 {
    x / 10
}
";
    let after = "\
fn price(x: u32) -> u32 {
    x
}

fn tax(x: u32) -> u32 {
    x / 5
}

fn total(x: u32) -> u32 {
    price(x) + tax(x)
}
";
    let side = |text: &str| Some(("lib.rs".to_owned(), text.as_bytes().to_vec()));

    let added = visible(&semdiff_render::render_contents(
        &every_language(),
        side(before),
        side(after),
        &osc1717(),
    ));
    assert!(added.contains("c;7;;lib.rs␇       }"), "{added}");
    assert!(added.contains("e;9-11;;lib.rs␇"), "{added}");
    assert!(
        added.contains("a;9;;lib.rs␇+ fn total(x: u32) -> u32 {"),
        "{added}"
    );
    assert!(
        added.contains("a;10;;lib.rs␇+     price(x) + tax(x)"),
        "{added}"
    );
    assert!(added.contains("a;11;;lib.rs␇+ }"), "{added}");

    let deleted = visible(&semdiff_render::render_contents(
        &every_language(),
        side(after),
        side(before),
        &osc1717(),
    ));
    assert!(deleted.contains("c;7;;lib.rs␇       }"), "{deleted}");
    assert!(deleted.contains("e;;9-11;lib.rs␇"), "{deleted}");
    assert!(
        deleted.contains(";9;lib.rs␇- fn total(x: u32) -> u32 {"),
        "{deleted}"
    );
    assert!(
        deleted.contains(";10;lib.rs␇-     price(x) + tax(x)"),
        "{deleted}"
    );
    assert!(deleted.contains("d;7;11;lib.rs␇- }"), "{deleted}");
}

#[test]
fn modified_entity_brace_alignment_emits_context_and_change_records() {
    let before = "\
fn f(x: u32) -> u32 {
    if x > 0 {
        return x;
    }
    0
}
";
    let after = "\
fn f(x: u32) -> u32 {
    if x > 0 {
        return x + 1;
    }
    if x > 10 {
        return x * 2;
    }
    0
}
";
    let side = |text: &str| Some(("lib.rs".to_owned(), text.as_bytes().to_vec()));

    let added = visible(&semdiff_render::render_contents(
        &every_language(),
        side(before),
        side(after),
        &osc1717(),
    ));
    assert!(added.contains("d;7;4;lib.rs␇   │ -     }"), "{added}");
    assert!(added.contains("a;7;;lib.rs␇   └ +     }"), "{added}");

    let deleted = visible(&semdiff_render::render_contents(
        &every_language(),
        side(after),
        side(before),
        &osc1717(),
    ));
    assert!(deleted.contains("d;4;7;lib.rs␇   └ -     }"), "{deleted}");
    assert!(deleted.contains("a;4;;lib.rs␇   └ +     }"), "{deleted}");
}

#[test]
fn a_field_wrapped_across_lines_with_its_comma_is_a_tilde_row() {
    let text = rendered_edit(
        "a.rs",
        "fn build(pull_request: PullRequest) -> Summary {\n    Summary {\n        checks: pull_request.checks,\n        has_conflicts: pull_request.has_conflicts,\n    }\n}\n",
        "fn build(pull_request: PullRequest) -> Summary {\n    Summary {\n        checks: pull_request.checks.map(|checks| match checks {\n            pull_request::Checks::Success => Checks::Success,\n            pull_request::Checks::Pending => Checks::Pending,\n        }),\n        has_conflicts: pull_request.has_conflicts,\n    }\n}\n",
    );
    assert!(
        text.contains("~         checks: pull_request.checks{+.map(|checks| match checks {+}\n"),
        "{text}"
    );
    assert!(
        !text.contains("-         checks: pull_request.checks"),
        "{text}"
    );
}

#[test]
fn a_field_edited_with_its_comma_removed_stays_removed_and_added() {
    let text = rendered_edit(
        "a.rs",
        "fn build(pull_request: PullRequest) -> Summary {\n    Summary {\n        checks: pull_request.checks,\n    }\n}\n",
        "fn build(pull_request: PullRequest) -> Summary {\n    Summary {\n        checks: pull_request.checks.map(|checks| match checks {\n            pull_request::Checks::Success => Checks::Success,\n        })\n    }\n}\n",
    );
    assert!(
        text.contains("-         checks: pull_request.checks"),
        "{text}"
    );
    assert!(
        text.contains("+         checks: pull_request.checks"),
        "{text}"
    );
}
