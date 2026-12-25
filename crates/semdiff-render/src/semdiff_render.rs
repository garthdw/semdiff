//! Text from the diffs of `semdiff-core`: of a report, and of what git or
//! another program hands over.

mod integration;
mod render;

use std::path::Path;

use anyhow::Result;
use semdiff_core::git::git_display;
use semdiff_core::{DiffSource, FileOrder, Languages, Report, diff_contents};

pub use integration::{ContentsDiff, ExternalDiff, render_patch_stream};
use render::Item;
pub use render::images::ImageMode;
pub use render::style::{ChangedLines, Collapse, Colors, Icons, Rgb, SyntaxMode, Theme};
pub use render::{RenderOptions, render};

/// Renders two versions of a file, as `diff_contents` pairs them.
pub fn render_contents(
    languages: &Languages,
    old: Option<(String, Vec<u8>)>,
    new: Option<(String, Vec<u8>)>,
    options: &RenderOptions,
) -> String {
    render::render_items(
        [Item::File(&diff_contents(languages, old, new))],
        options,
        false,
    )
}

/// Renders `report` with git's own diff of each unmerged path: where it falls
/// among files in path order, else before them all, as conflicts come first.
pub fn render_with_unmerged(
    directory: &Path,
    source: &DiffSource,
    report: &Report,
    order: FileOrder,
    options: &RenderOptions,
) -> Result<String> {
    let unmerged = report
        .unmerged
        .iter()
        .map(|path| {
            Ok((
                path.as_str(),
                git_display(directory, source, path, options.color)?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut pending = unmerged.iter().peekable();
    let mut items = Vec::new();
    for file in &report.files {
        while let Some((_, text)) =
            pending.next_if(|(path, _)| order != FileOrder::Path || *path < file.path.as_str())
        {
            items.push(Item::Text(text));
        }
        items.push(Item::File(file));
    }
    items.extend(pending.map(|(_, text)| Item::Text(text)));
    let paths = report.files.len() + unmerged.len() > 1;
    Ok(render::render_items(items, options, paths))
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
