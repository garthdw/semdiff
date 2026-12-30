//! Basic tree-sitter syntax highlighting for added files and added entities.

use std::ops::Range;

use tree_sitter::{Node, Parser, Query, QueryCursor, StreamingIterator, Tree};

use crate::render::style::Theme;
use semdiff_lang_api::LanguagePlugin;

/// Syntax roles mapped from tree-sitter highlight captures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Highlight {
    Comment,
    Keyword,
    String,
    Number,
    Type,
    Function,
    Property,
    Strong,
    Emphasis,
}

impl Highlight {
    /// SGR parameter for `theme`.
    pub(crate) fn sgr(self, theme: Theme) -> &'static str {
        match self {
            Self::Strong => "1",
            Self::Emphasis => "3",
            _ => match theme {
                Theme::Dark => match self {
                    Self::Comment => "38;2;127;132;142",
                    Self::Keyword => "38;2;198;120;221",
                    Self::String => "38;2;152;195;121",
                    Self::Number => "38;2;209;154;102",
                    Self::Type => "38;2;229;192;123",
                    Self::Function => "38;2;97;175;239",
                    Self::Property => "38;2;86;182;194",
                    Self::Strong | Self::Emphasis => unreachable!(),
                },
                Theme::Light => match self {
                    Self::Comment => "38;2;110;119;129",
                    Self::Keyword => "38;2;130;80;223",
                    Self::String => "38;2;17;99;41",
                    Self::Number => "38;2;149;56;0",
                    Self::Type => "38;2;154;103;0",
                    Self::Function => "38;2;5;80;174",
                    Self::Property => "38;2;14;116;144",
                    Self::Strong | Self::Emphasis => unreachable!(),
                },
            },
        }
    }

    pub(crate) fn is_attribute(self) -> bool {
        matches!(self, Self::Strong | Self::Emphasis)
    }

    pub(crate) fn reset_sgr(self) -> &'static str {
        match self {
            Self::Strong => "22",
            Self::Emphasis => "23",
            _ => "39",
        }
    }
}

pub(crate) type HighlightSpan = (Range<usize>, Highlight);

struct LineHighlights {
    len: usize,
    spans: Vec<HighlightSpan>,
}

/// Non-overlapping highlight spans for each 1-based line of a file, along with
/// each line's original byte length (so dedented rows can align their spans).
pub(crate) struct FileHighlights {
    lines: Vec<LineHighlights>,
}

impl FileHighlights {
    /// Byte length and highlight spans of 1-based `line`.
    pub(crate) fn line(&self, line: usize) -> Option<(usize, &[HighlightSpan])> {
        let entry = self.lines.get(line.checked_sub(1)?)?;
        Some((entry.len, entry.spans.as_slice()))
    }
}

/// Computes per-line highlight spans for `source` in `language`. Returns `None`
/// when `language` has no highlight query or parsing fails.
pub(crate) fn highlight_file(
    language: &dyn LanguagePlugin,
    source: &str,
) -> Option<FileHighlights> {
    let query = language.highlights_query()?;
    let mut parser = Parser::new();
    parser.set_language(language.grammar()).ok()?;
    let tree = parser.parse(language.grammar_text(source).as_bytes(), None)?;

    let mut raw = Vec::new();
    let mut cursor = QueryCursor::new();
    let capture_styles = query_capture_styles(query);
    collect_captures(
        &mut cursor,
        query,
        &capture_styles,
        tree.root_node(),
        source,
        0,
        0,
        &mut raw,
    );

    if let Some((node_kind, inline_grammar, inline_query)) = language.inline_highlights() {
        collect_inline_captures(
            &tree,
            source,
            node_kind,
            inline_grammar,
            inline_query,
            query.pattern_count(),
            &mut raw,
        );
    }

    let resolved = resolve_spans(raw);
    Some(FileHighlights {
        lines: split_by_line(source, &resolved),
    })
}

fn query_capture_styles(query: &Query) -> Vec<CaptureStyle> {
    query
        .capture_names()
        .iter()
        .map(|name| capture_highlight(name))
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn collect_captures(
    cursor: &mut QueryCursor,
    query: &Query,
    capture_styles: &[CaptureStyle],
    root: Node,
    source: &str,
    base_offset: usize,
    pattern_offset: usize,
    raw: &mut Vec<RawSpan>,
) {
    let mut matches = cursor.matches(query, root, source.as_bytes());
    while let Some(found) = matches.next() {
        for capture in found.captures() {
            let style = match capture_styles.get(capture.index as usize) {
                Some(&CaptureStyle::Highlight(highlight)) => Some(highlight),
                Some(&CaptureStyle::Plain) => None,
                Some(&CaptureStyle::Ignore) | None => continue,
            };
            let range = capture.node.byte_range();
            let start = range.start.min(source.len());
            let end = range.end.min(source.len());
            if start < end {
                raw.push(RawSpan {
                    start: base_offset + start,
                    end: base_offset + end,
                    pattern: pattern_offset + found.pattern_index,
                    style,
                });
            }
        }
    }
}

fn collect_inline_captures(
    tree: &Tree,
    source: &str,
    node_kind: &str,
    inline_grammar: &tree_sitter::Language,
    inline_query: &Query,
    pattern_offset: usize,
    raw: &mut Vec<RawSpan>,
) {
    let mut inline_parser = Parser::new();
    if inline_parser.set_language(inline_grammar).is_err() {
        return;
    }
    let inline_styles = query_capture_styles(inline_query);
    let mut inline_cursor = QueryCursor::new();
    let mut walk = tree.walk();
    'walk: loop {
        let node = walk.node();
        if node.kind() == node_kind {
            let range = node.byte_range();
            if let Some(slice) = source.get(range.clone())
                && let Some(inline_tree) = inline_parser.parse(slice, None)
            {
                collect_captures(
                    &mut inline_cursor,
                    inline_query,
                    &inline_styles,
                    inline_tree.root_node(),
                    slice,
                    range.start,
                    pattern_offset,
                    raw,
                );
            }
        } else if walk.goto_first_child() {
            continue;
        }
        while !walk.goto_next_sibling() {
            if !walk.goto_parent() {
                break 'walk;
            }
        }
    }
}

#[derive(Clone, Copy)]
enum CaptureStyle {
    Highlight(Highlight),
    /// Resets an enclosing highlight back to default text (e.g. `@embedded`
    /// inside a template string).
    Plain,
    /// Leaves the token unstyled without overriding enclosing or earlier
    /// captures.
    Ignore,
}

fn capture_highlight(name: &str) -> CaptureStyle {
    match name {
        "comment" | "comment.documentation" => CaptureStyle::Highlight(Highlight::Comment),
        "keyword" | "keyword.function" | "keyword.operator" | "keyword.return" | "conditional"
        | "repeat" | "preproc" | "import" | "media" | "keyframes" | "charset" | "supports"
        | "namespace" | "attribute" | "tag" => CaptureStyle::Highlight(Highlight::Keyword),
        "string" | "string.special" | "text.literal" | "text.uri" => {
            CaptureStyle::Highlight(Highlight::String)
        }
        "number" | "boolean" | "constant" | "constant.builtin" => {
            CaptureStyle::Highlight(Highlight::Number)
        }
        "type" | "type.builtin" | "type.definition" | "constructor" | "module" | "text.title" => {
            CaptureStyle::Highlight(Highlight::Type)
        }
        "function" | "function.builtin" | "function.call" | "function.macro"
        | "function.method" | "method" | "method.call" => {
            CaptureStyle::Highlight(Highlight::Function)
        }
        "property" | "field" | "string.special.key" | "escape" | "string.escape"
        | "variable.builtin" | "label" | "text.reference" => {
            CaptureStyle::Highlight(Highlight::Property)
        }
        "text.strong" => CaptureStyle::Highlight(Highlight::Strong),
        "text.emphasis" => CaptureStyle::Highlight(Highlight::Emphasis),
        "embedded" | "none" => CaptureStyle::Plain,
        _ => CaptureStyle::Ignore,
    }
}

struct RawSpan {
    start: usize,
    end: usize,
    pattern: usize,
    style: Option<Highlight>,
}

/// Flattens nested and duplicate captures into sorted, non-overlapping spans.
/// Inner spans override outer spans; for identical ranges, later query patterns
/// win.
fn resolve_spans(mut raw: Vec<RawSpan>) -> Vec<HighlightSpan> {
    raw.sort_by(|left, right| {
        left.start
            .cmp(&right.start)
            .then_with(|| right.end.cmp(&left.end))
            .then_with(|| left.pattern.cmp(&right.pattern))
    });

    let mut resolved: Vec<HighlightSpan> = Vec::new();
    let mut stack: Vec<RawSpan> = Vec::new();
    let mut cursor = 0;

    let flush_until = |target: usize,
                       cursor: &mut usize,
                       stack: &mut Vec<RawSpan>,
                       resolved: &mut Vec<HighlightSpan>| {
        while let Some(top) = stack.last() {
            if top.end <= target {
                if *cursor < top.end {
                    if let Some(style) = top.style {
                        push_span(resolved, *cursor..top.end, style);
                    }
                    *cursor = top.end;
                }
                stack.pop();
            } else {
                if *cursor < target {
                    if let Some(style) = top.style {
                        push_span(resolved, *cursor..target, style);
                    }
                    *cursor = target;
                }
                break;
            }
        }
        if *cursor < target {
            *cursor = target;
        }
    };

    for span in raw {
        flush_until(span.start, &mut cursor, &mut stack, &mut resolved);
        if let Some(top) = stack.last_mut()
            && top.start == span.start
            && top.end == span.end
        {
            *top = span;
        } else {
            stack.push(span);
        }
    }
    flush_until(usize::MAX, &mut cursor, &mut stack, &mut resolved);
    resolved
}

fn push_span(resolved: &mut Vec<HighlightSpan>, range: Range<usize>, style: Highlight) {
    if range.start >= range.end {
        return;
    }
    if let Some((last_range, last_style)) = resolved.last_mut()
        && *last_style == style
        && last_range.end == range.start
    {
        last_range.end = range.end;
        return;
    }
    resolved.push((range, style));
}

/// Splits file-level byte spans into line-relative byte spans matching
/// `render::text_lines`.
fn split_by_line(source: &str, spans: &[HighlightSpan]) -> Vec<LineHighlights> {
    let mut lines = Vec::new();
    let mut offset = 0;
    let mut span_index = 0;

    for raw_line in source.split_inclusive('\n') {
        let stripped = raw_line
            .strip_suffix('\n')
            .unwrap_or(raw_line)
            .strip_suffix('\r')
            .unwrap_or_else(|| raw_line.strip_suffix('\n').unwrap_or(raw_line));
        let line_start = offset;
        let line_end = line_start + stripped.len();
        offset += raw_line.len();

        while spans
            .get(span_index)
            .is_some_and(|(range, _)| range.end <= line_start)
        {
            span_index += 1;
        }

        let mut line_spans = Vec::new();
        let mut current = span_index;
        while let Some((range, style)) = spans.get(current) {
            if range.start >= line_end {
                break;
            }
            let start = range.start.max(line_start) - line_start;
            let end = range.end.min(line_end) - line_start;
            if start < end {
                line_spans.push((start..end, *style));
            }
            if range.end > line_end {
                break;
            }
            current += 1;
        }
        lines.push(LineHighlights {
            len: stripped.len(),
            spans: line_spans,
        });
    }

    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::RenderOptions;
    use crate::render::style::{SyntaxMode, Theme};
    use crate::render_contents;
    use semdiff_test_support::every_language;

    #[test]
    fn every_language_compiles_its_highlight_query() {
        for name in [
            "typescript",
            "tsx",
            "javascript",
            "flow",
            "rust",
            "go",
            "python",
            "lua",
            "json",
            "yaml",
            "markdown",
            "ferric-content",
            "toml",
            "css",
            "html",
            "shell",
            "just",
            "make",
            "wgsl",
        ] {
            let language = semdiff_languages::ALL.by_name(name);
            assert!(
                language.is_some_and(|language| language.highlights_query().is_some()),
                "{name} highlight query failed to compile"
            );
        }
    }

    #[test]
    fn rust_new_file_highlights_tokens_and_keeps_green_marker() {
        let source =
            "// greeting\nfn greet(name: &str) -> usize {\n    println!(\"hi\\n\");\n    999\n}\n";
        let rendered = render_contents(
            &every_language(),
            None,
            Some(("src/greet.rs".to_owned(), source.as_bytes().to_vec())),
            &RenderOptions {
                color: true,
                theme: Theme::Dark,
                ..RenderOptions::default()
            },
        );
        let lines: Vec<&str> = rendered.lines().collect();
        let comment = lines
            .iter()
            .find(|line| line.contains("// greeting"))
            .copied();
        let signature = lines.iter().find(|line| line.contains("usize")).copied();
        let number = lines.iter().find(|line| line.contains("999")).copied();
        let string = lines.iter().find(|line| line.contains("println")).copied();

        let green = "\x1b[38;2;152;224;152m+\x1b[39m ";
        assert!(
            comment.is_some_and(|line| line.starts_with(green)
                && line.contains(Highlight::Comment.sgr(Theme::Dark))),
            "expected green marker + comment colour: {comment:?}"
        );
        assert!(
            signature.is_some_and(|line| line.starts_with(green)
                && line.contains(Highlight::Keyword.sgr(Theme::Dark))
                && line.contains(Highlight::Function.sgr(Theme::Dark))
                && line.contains(Highlight::Type.sgr(Theme::Dark))),
            "expected keyword, function and type colours: {signature:?}"
        );
        assert!(
            string.is_some_and(|line| line.contains(Highlight::String.sgr(Theme::Dark))
                && line.contains(Highlight::Property.sgr(Theme::Dark))),
            "expected string and escape colours: {string:?}"
        );
        assert!(
            number.is_some_and(|line| line.contains(Highlight::Number.sgr(Theme::Dark))),
            "expected number colour: {number:?}"
        );
    }

    #[test]
    fn multiline_comment_highlights_every_line() {
        let Some(rust) = semdiff_languages::ALL.by_name("rust") else {
            return;
        };
        let source = "/* first\n   second */\nlet x = 1;\n";
        let highlighted = highlight_file(rust, source).expect("rust highlights");
        let (_, first) = highlighted.line(1).expect("line 1");
        let (_, second) = highlighted.line(2).expect("line 2");
        assert_eq!(first, &[(0..8, Highlight::Comment)]);
        assert_eq!(second, &[(0..12, Highlight::Comment)]);
    }

    #[test]
    fn template_string_resets_embedded_expression() {
        let Some(javascript) = semdiff_languages::ALL.by_name("javascript") else {
            return;
        };
        let source = "const message = `hi ${format(name)}!`;\n";
        let highlighted = highlight_file(javascript, source).expect("js highlights");
        let (_, spans) = highlighted.line(1).expect("line 1");
        let format_start = source.find("format").expect("format");
        let name_start = source.find("name").expect("name");
        assert!(
            spans
                .iter()
                .any(|(range, style)| range.start == format_start && *style == Highlight::Function),
            "expected function highlight inside template: {spans:?}"
        );
        assert!(
            !spans.iter().any(|(range, _)| range.contains(&name_start)),
            "expected plain variable inside template: {spans:?}"
        );
    }

    #[test]
    fn deleted_file_stays_monochrome_removed() {
        let source = "fn old() -> usize { 1 }\n";
        let rendered = render_contents(
            &every_language(),
            Some(("src/old.rs".to_owned(), source.as_bytes().to_vec())),
            None,
            &RenderOptions {
                color: true,
                theme: Theme::Dark,
                ..RenderOptions::default()
            },
        );
        assert!(!rendered.contains(Highlight::Keyword.sgr(Theme::Dark)));
    }

    #[test]
    fn no_color_new_file_has_no_ansi_escapes() {
        let source = "fn plain() -> usize { 1 }\n";
        let rendered = render_contents(
            &every_language(),
            None,
            Some(("src/plain.rs".to_owned(), source.as_bytes().to_vec())),
            &RenderOptions::default(),
        );
        assert!(!rendered.contains('\x1b'));
    }

    #[test]
    fn light_theme_uses_light_palette() {
        let source = "fn light() -> usize { 999 }\n";
        let rendered = render_contents(
            &every_language(),
            None,
            Some(("src/light.rs".to_owned(), source.as_bytes().to_vec())),
            &RenderOptions {
                color: true,
                theme: Theme::Light,
                ..RenderOptions::default()
            },
        );
        assert!(rendered.contains(Highlight::Keyword.sgr(Theme::Light)));
        assert!(rendered.contains(Highlight::Function.sgr(Theme::Light)));
        assert!(rendered.contains(Highlight::Type.sgr(Theme::Light)));
        assert!(rendered.contains(Highlight::Number.sgr(Theme::Light)));
    }

    #[test]
    fn deeply_indented_new_file_aligns_highlights_after_dedent() {
        let source =
            "                fn deep() -> usize {\n                    999\n                }\n";
        let rendered = render_contents(
            &every_language(),
            None,
            Some(("src/deep.rs".to_owned(), source.as_bytes().to_vec())),
            &RenderOptions {
                color: true,
                theme: Theme::Dark,
                ..RenderOptions::default()
            },
        );
        let keyword = Highlight::Keyword.sgr(Theme::Dark);
        assert!(
            rendered.contains(&format!("\x1b[{keyword}mfn\x1b[39m")),
            "expected dedented `fn` keyword to align cleanly:\n{rendered}"
        );
    }

    #[test]
    fn markdown_highlights_inline_strong_emphasis_code_and_links() {
        let source =
            "# Title\n\nUse `code`, *italic*, **bold**, and [site](https://example.com).\n";
        let rendered = render_contents(
            &every_language(),
            None,
            Some(("README.md".to_owned(), source.as_bytes().to_vec())),
            &RenderOptions {
                color: true,
                theme: Theme::Dark,
                ..RenderOptions::default()
            },
        );
        let body = rendered
            .lines()
            .find(|line| line.contains("italic"))
            .expect("body line");
        assert!(
            body.contains(&format!(
                "\x1b[{}m`code`\x1b[39m",
                Highlight::String.sgr(Theme::Dark)
            )),
            "expected inline code highlight: {body:?}"
        );
        assert!(
            body.contains("\x1b[3m*italic*\x1b[23m"),
            "expected italic emphasis highlight: {body:?}"
        );
        assert!(
            body.contains("\x1b[1m**bold**\x1b[22m"),
            "expected bold strong highlight: {body:?}"
        );
        assert!(
            body.contains(Highlight::Property.sgr(Theme::Dark))
                && body.contains("https://example.com"),
            "expected link highlight: {body:?}"
        );
    }

    #[test]
    fn added_entity_in_modified_file_is_highlighted() {
        let old = "fn existing() -> usize {\n    1\n}\n";
        let new =
            "fn existing() -> usize {\n    2\n}\n\nfn added(name: &str) -> usize {\n    999\n}\n";
        let rendered = render_contents(
            &every_language(),
            Some(("src/lib.rs".to_owned(), old.as_bytes().to_vec())),
            Some(("src/lib.rs".to_owned(), new.as_bytes().to_vec())),
            &RenderOptions {
                color: true,
                theme: Theme::Dark,
                ..RenderOptions::default()
            },
        );
        let added_sig = rendered
            .lines()
            .find(|line| line.contains("name: "))
            .expect("added entity signature");
        let modified_line = rendered
            .lines()
            .find(|line| line.contains("    2"))
            .expect("modified entity line");

        let green = "\x1b[38;2;152;224;152m+\x1b[39m ";
        assert!(
            added_sig.starts_with(green)
                && added_sig.contains(Highlight::Keyword.sgr(Theme::Dark))
                && added_sig.contains(Highlight::Function.sgr(Theme::Dark))
                && added_sig.contains(Highlight::Type.sgr(Theme::Dark)),
            "expected added entity to be syntax-highlighted: {added_sig:?}"
        );
        assert!(
            !modified_line.contains(Highlight::Number.sgr(Theme::Dark)),
            "expected modified entity line to keep diff colouring: {modified_line:?}"
        );
    }

    #[test]
    fn context_lines_use_dimmed_syntax_colours() {
        let old = "fn existing(name: &str) -> usize {\n    1\n}\n";
        let new = "fn existing(name: &str) -> usize {\n    2\n}\n";
        let rendered = render_contents(
            &every_language(),
            Some(("src/lib.rs".to_owned(), old.as_bytes().to_vec())),
            Some(("src/lib.rs".to_owned(), new.as_bytes().to_vec())),
            &RenderOptions {
                color: true,
                theme: Theme::Dark,
                ..RenderOptions::default()
            },
        );
        let context_sig = rendered
            .lines()
            .find(|line| line.contains("name: "))
            .expect("context signature line");
        assert!(
            context_sig.starts_with("\x1b[2m  ")
                && context_sig.contains(Highlight::Keyword.sgr(Theme::Dark))
                && context_sig.contains(Highlight::Function.sgr(Theme::Dark))
                && context_sig.contains(Highlight::Type.sgr(Theme::Dark)),
            "expected dimmed syntax-highlighted context: {context_sig:?}"
        );
    }

    #[test]
    fn dimmed_markdown_context_re_enables_dim_after_bold() {
        let old = "# Title\n\nKeep **bold** context.\nOld line.\n";
        let new = "# Title\n\nKeep **bold** context.\nNew line.\n";
        let rendered = render_contents(
            &every_language(),
            Some(("README.md".to_owned(), old.as_bytes().to_vec())),
            Some(("README.md".to_owned(), new.as_bytes().to_vec())),
            &RenderOptions {
                color: true,
                theme: Theme::Dark,
                ..RenderOptions::default()
            },
        );
        let context_bold = rendered
            .lines()
            .find(|line| line.contains("**bold**"))
            .expect("context bold line");
        assert!(
            context_bold.starts_with("\x1b[2m  ")
                && context_bold.contains("\x1b[1m**bold**\x1b[22;2m"),
            "expected dim to resume after bold in context: {context_bold:?}"
        );
    }

    #[test]
    fn syntax_all_highlights_changed_lines_with_backgrounds_and_keeps_new_files_default() {
        let old =
            "fn calc() -> usize {\n    let old_val = 100;\n    let gone = 300;\n    old_val\n}\n";
        let new = "fn calc() -> usize {\n    let new_val = 200;\n    new_val\n}\n";
        let rendered = render_contents(
            &every_language(),
            Some(("src/calc.rs".to_owned(), old.as_bytes().to_vec())),
            Some(("src/calc.rs".to_owned(), new.as_bytes().to_vec())),
            &RenderOptions {
                color: true,
                theme: Theme::Dark,
                syntax: SyntaxMode::All,
                ..RenderOptions::default()
            },
        );
        let let_line = rendered
            .lines()
            .find(|line| line.contains("200"))
            .expect("changed let line");
        let removed_line = rendered
            .lines()
            .find(|line| line.contains("gone"))
            .expect("removed let line");
        assert!(
            let_line.contains(Highlight::Keyword.sgr(Theme::Dark))
                && let_line.contains(Highlight::Number.sgr(Theme::Dark))
                && let_line.contains("48;2;36;82;52"),
            "expected syntax foreground + subtle green background on changed token: {let_line:?}"
        );
        assert!(
            removed_line.contains("48;2;139;28;28")
                && !removed_line.contains(Highlight::Keyword.sgr(Theme::Dark)),
            "expected monochrome text on removed_background without syntax colours: {removed_line:?}"
        );

        let new_file = render_contents(
            &every_language(),
            None,
            Some(("src/fresh.rs".to_owned(), new.as_bytes().to_vec())),
            &RenderOptions {
                color: true,
                theme: Theme::Dark,
                syntax: SyntaxMode::All,
                ..RenderOptions::default()
            },
        );
        assert!(
            !new_file.contains("48;2;43;86;55"),
            "expected entire new file to stay on default background: {new_file:?}"
        );
    }

    #[test]
    fn syntax_all_without_emphasis_uses_line_background_for_tokens() {
        let old = "fn calc() -> usize {\n    old_val\n}\n";
        let new = "fn calc() -> usize {\n    new_val\n}\n";
        let rendered = render_contents(
            &every_language(),
            Some(("src/calc.rs".to_owned(), old.as_bytes().to_vec())),
            Some(("src/calc.rs".to_owned(), new.as_bytes().to_vec())),
            &RenderOptions {
                color: true,
                theme: Theme::Dark,
                emphasis: false,
                syntax: SyntaxMode::All,
                ..RenderOptions::default()
            },
        );
        assert!(
            rendered.contains("48;2;43;86;55") && rendered.contains("48;2;139;28;28"),
            "expected added/removed line backgrounds on changed tokens:\n{rendered}"
        );
        assert!(
            !rendered.contains("48;2;36;82;52") && !rendered.contains("48;2;96;34;42"),
            "expected emphasis backgrounds to be unused when emphasis is off:\n{rendered}"
        );
    }

    #[test]
    fn syntax_faded_fades_removals_and_drops_backgrounds_regardless_of_emphasis() {
        let old = "fn calc() -> usize {\n    old_val\n}\n";
        let new = "fn calc() -> usize {\n    new_val\n}\n";
        for emphasis in [false, true] {
            let rendered = render_contents(
                &every_language(),
                Some(("src/calc.rs".to_owned(), old.as_bytes().to_vec())),
                Some(("src/calc.rs".to_owned(), new.as_bytes().to_vec())),
                &RenderOptions {
                    color: true,
                    theme: Theme::Dark,
                    emphasis,
                    syntax: SyntaxMode::Faded,
                    ..RenderOptions::default()
                },
            );
            let removed_line = rendered
                .lines()
                .find(|line| line.contains("old_val"))
                .expect("removed line");
            let added_line = rendered
                .lines()
                .find(|line| line.contains("new_val"))
                .expect("added line");
            assert!(
                removed_line.contains("\x1b[2;38;2;255;153;153;9mold_val\x1b[0m"),
                "expected faded red strikethrough on removed line (emphasis={emphasis}): {removed_line:?}"
            );
            assert!(
                added_line.contains("\x1b[38;2;152;224;152m+\x1b[39m ")
                    && !added_line.contains("48;2;"),
                "expected green + without background on added line (emphasis={emphasis}): {added_line:?}"
            );
            assert!(
                !rendered.contains("48;2;"),
                "expected no line or token backgrounds in faded mode (emphasis={emphasis}):\n{rendered}"
            );

            let replaced = render_contents(
                &every_language(),
                Some((
                    "src/calc.rs".to_owned(),
                    b"fn calc() -> usize {\n    let value = old_fn();\n    value\n}\n".to_vec(),
                )),
                Some((
                    "src/calc.rs".to_owned(),
                    b"fn calc() -> usize {\n    let value = new_fn();\n    value\n}\n".to_vec(),
                )),
                &RenderOptions {
                    color: true,
                    theme: Theme::Dark,
                    emphasis,
                    syntax: SyntaxMode::Faded,
                    ..RenderOptions::default()
                },
            );
            assert!(
                replaced.contains("\x1b[38;2;255;158;87m~\x1b[2;39m ")
                    && replaced.contains("\x1b[22;1;38;2;152;224;152mnew_fn\x1b[22;2;39m")
                    && replaced.contains("\x1b[2;38;2;255;153;153;9mold_fn\x1b[2;39;29m"),
                "expected dimmed syntax with bold green and faded red+strike on inline replacements (emphasis={emphasis}):\n{replaced}"
            );
            assert!(
                !replaced.contains("48;2;"),
                "expected no backgrounds on inline replacements in faded mode (emphasis={emphasis}):\n{replaced}"
            );
        }
    }
}
