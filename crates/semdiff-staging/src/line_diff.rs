use std::ops::Range;

use gix::diff::blob::{Algorithm, Diff, InternedInput, diff_with_slider_heuristics};
use tree_sitter::{InputEdit, Point, Tree};

use crate::model::Side;
use semdiff_lang_api::LanguagePlugin;
use semdiff_lang_api::tokens::parse_edited_tree;

/// 1-based half-open line ranges `(old, new)` that `git diff` changes.
#[derive(Debug, Clone)]
pub struct LineChanges {
    changes: Vec<(Range<usize>, Range<usize>)>,
}

impl LineChanges {
    pub fn between(old: &str, new: &str) -> Self {
        let one_based = |lines: Range<u32>| lines.start as usize + 1..lines.end as usize + 1;
        let changes = line_diff(old, new)
            .1
            .hunks()
            .map(|hunk| (one_based(hunk.before), one_based(hunk.after)))
            .collect();
        Self { changes }
    }

    pub fn changes(&self) -> &[(Range<usize>, Range<usize>)] {
        &self.changes
    }

    pub fn into_changes(self) -> Vec<(Range<usize>, Range<usize>)> {
        self.changes
    }

    pub fn is_changed(&self, side: Side, line: usize) -> bool {
        self.changes
            .iter()
            .any(|(old, new)| side.pick(old, new).contains(&line))
    }

    /// The line of the other side that an unchanged line of `side` is; `None`
    /// for a changed one.
    pub fn other_of_unchanged(&self, side: Side, line: usize) -> Option<usize> {
        let sides = |(old, new): &(Range<usize>, Range<usize>)| {
            let (own, other) = side.pick((old, new), (new, old));
            (own.clone(), other.clone())
        };
        let above = self
            .changes
            .partition_point(|change| sides(change).0.end <= line);
        if self
            .changes
            .get(above)
            .is_some_and(|change| sides(change).0.contains(&line))
        {
            return None;
        }
        // The lines after a change keep their distance from its end.
        let Some(change) = above.checked_sub(1).and_then(|at| self.changes.get(at)) else {
            return Some(line);
        };
        let (own, other) = sides(change);
        Some(other.end + (line - own.end))
    }
}

/// The lines of both sides, and what `git diff` changes by default: the line
/// identities that poorgit's patches use.
pub fn line_diff<'a>(old: &'a str, new: &'a str) -> (InternedInput<&'a [u8]>, Diff) {
    let lines = InternedInput::new(old.as_bytes(), new.as_bytes());
    let diff = diff_with_slider_heuristics(Algorithm::Myers, &lines);
    (lines, diff)
}

/// The tree of `source`, parsed incrementally from `old_tree` (the tree of
/// `old_source`): one edit per changed run of lines, so the lines between
/// changes keep their subtrees.
pub fn reparse_tree<L: LanguagePlugin + ?Sized>(
    language: &L,
    old_tree: &Tree,
    old_source: &str,
    source: &str,
) -> Option<Tree> {
    // What the grammar reads can change on a line that the edit leaves alone.
    let (old_text, text) = (
        language.grammar_text(old_source),
        language.grammar_text(source),
    );
    let (old, new) = (Lines::new(&old_text), Lines::new(&text));
    let mut tree = old_tree.clone();
    // Each edit is applied after the ones before it, so it is placed in the
    // new text's coordinates; a hunk starts at a line start, column 0.
    for hunk in line_diff(&old_text, &text).1.hunks() {
        let ((old_start, old_start_at), (old_end, old_end_at)) =
            (old.at(hunk.before.start), old.at(hunk.before.end));
        let ((start, start_at), (new_end, new_end_at)) =
            (new.at(hunk.after.start), new.at(hunk.after.end));
        tree.edit(&InputEdit {
            start_byte: start,
            old_end_byte: start + old_end - old_start,
            new_end_byte: new_end,
            start_position: start_at,
            old_end_position: Point::new(
                start_at.row + old_end_at.row - old_start_at.row,
                old_end_at.column,
            ),
            new_end_position: new_end_at,
        });
    }
    parse_edited_tree(language, source, &tree)
}

/// Where each line of a text starts, numbered as a line diff numbers them.
struct Lines {
    starts: Vec<usize>,
    end: (usize, Point),
}

impl Lines {
    fn new(text: &str) -> Self {
        let bytes = text.as_bytes();
        let mut starts: Vec<usize> = std::iter::once(0)
            .chain(memchr::memchr_iter(b'\n', bytes).map(|newline| newline + 1))
            .collect();
        let last = starts.last().copied().unwrap_or(0);
        let end = (text.len(), Point::new(starts.len() - 1, text.len() - last));
        starts.retain(|&start| start < text.len());
        Self { starts, end }
    }

    /// The byte and point where line `line` starts, or the end of the text.
    fn at(&self, line: u32) -> (usize, Point) {
        let line = line as usize;
        self.starts
            .get(line)
            .map_or(self.end, |&start| (start, Point::new(line, 0)))
    }
}

#[cfg(test)]
mod tests {
    use std::ops::Range;
    use std::time::Duration;

    use super::*;
    use semdiff_lang_api::tokens::{parse_tree, with_parse_budget};

    #[test]
    fn a_reparse_from_the_old_tree_equals_a_fresh_parse() {
        let rust = "fn a() {\n    b();\n}\n\nfn c() -> u8 {\n    1\n}\n";
        let python =
            "class Cart:\n    def total(self):\n        return 1\n\ndef price():\n    pass\n";
        let cases = [
            ("a.rs", rust, rust.replace("b();", "b(;")),
            ("a.rs", &rust.replace("b();", "b(;"), rust.to_owned()),
            (
                "a.rs",
                rust,
                rust.replace("b()", "é()").replace("1\n", "2 + 3\n"),
            ),
            ("a.rs", rust, rust.replace("fn c", "fn")),
            ("a.rs", rust, String::new()),
            (
                "a.py",
                python,
                python.replace("        return 1", "    return 1"),
            ),
            ("a.py", python, python.replace("pass", "x = (")),
            (
                "a.py",
                python,
                python
                    .replace("class Cart", "class Basket")
                    .replace("pass", "return 2"),
            ),
            ("a.py", python, format!("{python}x = 1")),
            ("a.py", python, python.trim_end().to_owned()),
            ("a.py", python.trim_end(), python.to_owned()),
            ("a.py", python, python.replace('\n', "\r\n")),
            (
                "a.py",
                python,
                python.replace("Cart:\n", "Cart:\n    é = 1\n\n") + "y = 2\n",
            ),
            (
                "a.rs",
                &rust.repeat(3),
                "use a::b;\n".repeat(20) + &rust.repeat(3).replacen("b();", "b(1);", 2),
            ),
        ];
        for (path, old, new) in cases {
            let language = semdiff_languages::ALL.by_extension(path).expect("language");
            let old_tree = parse_tree(language, old).expect("old tree");
            let fresh = parse_tree(language, &new).expect("fresh tree");
            let reparsed = reparse_tree(language, &old_tree, old, &new).expect("reparsed tree");
            assert_eq!(nodes(&reparsed), nodes(&fresh), "{path}: {new:?}");
        }
    }

    /// Every node of `tree` with where it lies, in document order.
    fn nodes(tree: &Tree) -> Vec<(String, Range<usize>, Point, Point)> {
        let mut nodes = Vec::new();
        let mut cursor = tree.walk();
        'walk: loop {
            let node = cursor.node();
            nodes.push((
                node.kind().to_owned(),
                node.byte_range(),
                node.start_position(),
                node.end_position(),
            ));
            if cursor.goto_first_child() {
                continue;
            }
            while !cursor.goto_next_sibling() {
                if !cursor.goto_parent() {
                    break 'walk;
                }
            }
        }
        nodes
    }

    #[test]
    fn a_parse_over_its_budget_gives_no_tree() {
        let language = semdiff_languages::ALL
            .by_extension("a.rs")
            .expect("language");
        let old = "fn a() {\n    b(1, 2, 3);\n}\n".repeat(50);
        let new = old.replace("b(1", "b(4");
        let old_tree = parse_tree(language, &old).expect("old tree");
        with_parse_budget(Duration::ZERO, || {
            assert!(parse_tree(language, &old).is_none());
            assert!(reparse_tree(language, &old_tree, &old, &new).is_none());
        });
        assert!(reparse_tree(language, &old_tree, &old, &new).is_some());
    }
}
