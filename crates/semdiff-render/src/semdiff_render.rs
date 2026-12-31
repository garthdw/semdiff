//! Text from the diffs of `semdiff-core`: of a report, and of what git or
//! another program hands over.

mod integration;
mod render;

use std::borrow::Borrow;
use std::path::Path;

use anyhow::Result;
use semdiff_core::git::{git_display, read_changes};
use semdiff_core::parallel::for_each_in_order;
use semdiff_core::{
    DiffSource, FileChange, FileOrder, Languages, Report, diff_contents, diff_input,
};

pub use integration::{ContentsDiff, ExternalDiff, render_patch_stream};
pub use render::images::ImageMode;
pub use render::style::{ChangedLines, Collapse, Colors, Icons, Rgb, SyntaxMode, Theme};
use render::{ItemWriter, Renderer, render_files};
pub use render::{RenderOptions, render};

/// Renders two versions of a file, as `diff_contents` pairs them.
pub fn render_contents(
    languages: &Languages,
    old: Option<(String, Vec<u8>)>,
    new: Option<(String, Vec<u8>)>,
    options: &RenderOptions,
) -> String {
    render_files([&diff_contents(languages, old, new)], options, false)
}

/// Renders the changes of `source` in path order, holding only a few files'
/// changes at a time.
pub fn render_diff(
    languages: &Languages,
    directory: &Path,
    source: &DiffSource,
    pathspecs: &[String],
    options: &RenderOptions,
) -> Result<String> {
    let (inputs, unmerged) = read_changes(languages, directory, source, pathspecs)?;
    let only_one = inputs.len() == 1;
    Ok(render_with_unmerged(
        inputs,
        |input| diff_input(input, only_one),
        &unmerged_texts(directory, source, &unmerged, options)?,
        FileOrder::Path,
        options,
    ))
}

/// Renders `report`, whose files are in dependency order.
pub fn render_report(
    directory: &Path,
    source: &DiffSource,
    report: &Report,
    options: &RenderOptions,
) -> Result<String> {
    Ok(render_with_unmerged(
        &report.files,
        |file| file,
        &unmerged_texts(directory, source, &report.unmerged, options)?,
        FileOrder::Dependency,
        options,
    ))
}

/// git's own diff of each unmerged path.
fn unmerged_texts<'a>(
    directory: &Path,
    source: &DiffSource,
    unmerged: &'a [String],
    options: &RenderOptions,
) -> Result<Vec<(&'a str, String)>> {
    unmerged
        .iter()
        .map(|path| {
            Ok((
                path.as_str(),
                git_display(directory, source, path, options.color)?,
            ))
        })
        .collect()
}

/// The `change` of each of `files`, with `unmerged` where it falls among files
/// in path order, else before them all, as conflicts come first.
fn render_with_unmerged<T: Send, C: Borrow<FileChange>>(
    files: impl IntoIterator<Item = T, IntoIter: ExactSizeIterator>,
    change: impl Fn(T) -> C + Sync,
    unmerged: &[(&str, String)],
    order: FileOrder,
    options: &RenderOptions,
) -> String {
    let files = files.into_iter();
    let paths = files.len() + unmerged.len() > 1;
    let renderer = Renderer::new(options, paths);
    let mut writer = ItemWriter::new(options, paths);
    let mut pending = unmerged.iter().peekable();
    for_each_in_order(
        files,
        || (),
        |(), file| {
            let change = change(file);
            let change = change.borrow();
            (change.path.clone(), renderer.file(change))
        },
        |(file_path, lines)| {
            while let Some((_, text)) =
                pending.next_if(|(path, _)| order != FileOrder::Path || *path < file_path.as_str())
            {
                writer.push_text(text);
            }
            writer.push_file(lines);
        },
    );
    for (_, text) in pending {
        writer.push_text(text);
    }
    writer.finish()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use semdiff_lang_api::tokens::with_parse_budget;
    use semdiff_test_support::every_language;

    use super::{RenderOptions, render_contents};

    fn rendered(path: &str, old: &str, new: &str) -> String {
        let side = |text: &str| Some((path.to_owned(), text.as_bytes().to_vec()));
        render_contents(
            &every_language(),
            side(old),
            side(new),
            &RenderOptions::default(),
        )
    }

    #[test]
    fn the_header_of_a_minified_file_says_why_it_is_a_line_diff() {
        let bundle = "/*! cart 1.0 */\n".to_owned() + &"function a(b){return b+1}".repeat(400);
        let rendered = rendered("cart.js", &bundle, &bundle.replacen("b+1", "b+2", 1));
        assert!(
            rendered.starts_with("cart.js · JavaScript · minified, line diff\n"),
            "{rendered}"
        );
    }

    #[test]
    fn the_header_of_a_file_too_slow_to_parse_says_why_it_is_a_line_diff() {
        let old = "fn a() {\n    b(1, 2, 3);\n}\n".repeat(50);
        let new = old.replacen("b(1", "b(4", 1);
        let rendered = with_parse_budget(Duration::ZERO, || rendered("lib.rs", &old, &new));
        assert!(
            rendered.starts_with("lib.rs · Rust · too slow to parse, line diff\n"),
            "{rendered}"
        );
        assert!(
            rendered.contains("~     b({+4+}[-1-], 2, 3);\n"),
            "{rendered}"
        );
    }
}
