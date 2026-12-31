use std::ops::Range;
use std::sync::LazyLock;

use tree_sitter::{Language as Grammar, Query};

use semdiff_lang_api::data_formats::{
    DataRules, Layout, entity_node, layout, leaves_of, named_children,
};
use semdiff_lang_api::extract::{Entity, Extractor, trimmed, words_hash};
use semdiff_lang_api::syntax::{Syntax, SyntaxNode as Node};
use semdiff_lang_api::tokens::Tokens;
use semdiff_lang_api::{Body, LanguageInfo, LanguagePlugin};

pub static PLUGINS: &[&dyn LanguagePlugin] = &[&Markdown];

struct Markdown;

static GRAMMAR: LazyLock<Grammar> = LazyLock::new(|| tree_sitter_md::LANGUAGE.into());
static HIGHLIGHTS: LazyLock<Option<Query>> = LazyLock::new(|| {
    semdiff_lang_api::compile_query(&GRAMMAR, tree_sitter_md::HIGHLIGHT_QUERY_BLOCK)
});
static INLINE_GRAMMAR: LazyLock<Grammar> = LazyLock::new(|| tree_sitter_md::INLINE_LANGUAGE.into());
static INLINE_HIGHLIGHTS: LazyLock<Option<Query>> = LazyLock::new(|| {
    semdiff_lang_api::compile_query(&INLINE_GRAMMAR, tree_sitter_md::HIGHLIGHT_QUERY_INLINE)
});

static INFO: LanguageInfo = LanguageInfo {
    // Blocks before the first heading.
    module_name: "intro",
    is_data: true,
    is_prose: true,
    ..LanguageInfo::new("markdown", "Markdown", &["md", "markdown"])
};

impl LanguagePlugin for Markdown {
    fn info(&self) -> &LanguageInfo {
        &INFO
    }

    fn grammar(&self) -> &'static Grammar {
        &GRAMMAR
    }

    fn highlights_query(&self) -> Option<&'static Query> {
        HIGHLIGHTS.as_ref()
    }

    fn inline_highlights(&self) -> Option<(&'static str, &'static Grammar, &'static Query)> {
        Some(("inline", &INLINE_GRAMMAR, INLINE_HIGHLIGHTS.as_ref()?))
    }

    fn extract_entities(&self, path: &str, syntax: &Syntax) -> Option<Vec<Entity>> {
        let mut extractor = Extractor::new(path, syntax.source());
        sections(&mut extractor, syntax.root(), None);
        Some(extractor.finish())
    }

    fn layout_of<'a>(&self, syntax: &'a Syntax, span: &Range<usize>) -> Option<Layout<'a>> {
        Some(layout(syntax.source(), span, false, false))
    }

    fn leaves(&self, syntax: &Syntax, _deferrable: &[Range<usize>]) -> Tokens {
        leaves_of(self, syntax)
    }

    fn file_body(&self, syntax: &Syntax) -> Body {
        Body {
            collection: None,
            head_end: 0,
            statements: named_children(syntax.root())
                .into_iter()
                .filter(|section| {
                    section.kind() == "section" && markdown_heading(*section).is_none()
                })
                .flat_map(blocks)
                .collect(),
        }
    }

    /// A section under a heading.
    fn declaration_body(&self, syntax: &Syntax, span: &Range<usize>) -> Option<Body> {
        let section = entity_node(syntax, span, &["section"])?;
        let heading = markdown_heading(section)?;
        Some(Body {
            collection: None,
            // The node ends with its line break, which is the next block's.
            head_end: trimmed(syntax.source(), heading.byte_range())
                .end
                .min(span.end),
            statements: blocks(section),
        })
    }
}

impl DataRules for Markdown {
    fn is_text(&self, _node: Node) -> bool {
        true
    }

    fn is_opaque(&self, node: Node) -> bool {
        matches!(
            node.kind(),
            "inline"
                | "code_fence_content"
                | "indented_code_block"
                | "html_block"
                | "link_label"
                | "link_destination"
                | "link_title"
                | "minus_metadata"
                | "plus_metadata"
                | "info_string"
                // Its only children are its punctuation: the grammar hides its words.
                | "pipe_table_cell"
        )
    }

    fn name_child<'t>(&self, node: Node<'t>) -> Option<Node<'t>> {
        if node.kind() != "atx_heading" {
            return None;
        }
        named_children(node)
            .into_iter()
            .find(|child| child.kind() == "inline")
    }
}

/// Sections nest by heading level, as tree-sitter-md already groups them.
/// Blocks before the first heading belong to the file itself.
fn sections(extractor: &mut Extractor, container: Node, parent: Option<usize>) {
    for child in named_children(container) {
        match child.kind() {
            "minus_metadata" | "plus_metadata" => {
                extractor.push(
                    "frontmatter",
                    "front matter".to_owned(),
                    None,
                    parent,
                    child.byte_range(),
                    None,
                );
            }
            "section" => {
                let Some(heading) = markdown_heading(child) else {
                    continue;
                };
                let name = named_children(heading)
                    .into_iter()
                    .find(|node| node.kind() == "inline")
                    .map_or("", Node::text)
                    .trim()
                    .to_owned();
                let body = child
                    .source()
                    .get(heading.end_byte()..child.end_byte())
                    .unwrap_or_default();
                let hash = (!body.trim().is_empty()).then(|| words_hash(body));
                let index = extractor.push("section", name, None, parent, child.byte_range(), hash);
                sections(extractor, child, Some(index));
            }
            _ => {}
        }
    }
}

/// The heading of a section, which only the sections under a heading have.
fn markdown_heading(section: Node<'_>) -> Option<Node<'_>> {
    section
        .children()
        .next()
        .filter(|first| first.kind() == "atx_heading")
}

/// Paragraphs, code blocks, tables and the like; a list gives one block per
/// item, so that editing one item is one change.
fn blocks(section: Node) -> Vec<(Range<usize>, u16)> {
    named_children(section)
        .into_iter()
        .filter(|node| !matches!(node.kind(), "atx_heading" | "section"))
        .flat_map(|node| {
            if node.kind() == "list" {
                named_children(node)
            } else {
                vec![node]
            }
        })
        .map(|node| {
            let range = trimmed(section.source(), node.byte_range());
            // Only the first item of an indented list has its indentation.
            let indentation = node
                .text()
                .find(|character| !matches!(character, ' ' | '\t'))
                .filter(|_| node.kind() == "list_item")
                .unwrap_or_default();
            (range.start + indentation..range.end, node.kind_id())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use semdiff_lang_api::testing::{breadcrumbs, tokens};

    use super::Markdown;

    #[test]
    fn sections_nest_by_heading_level_and_front_matter_is_one_entity() {
        let source = "---\nt: 1\n---\nintro\n\n# A\n\n## B\n\n### C\n\n## D\n";
        assert_eq!(
            breadcrumbs(&Markdown, "x.md", source),
            ["front matter", "A", "A > B", "A > B > C", "A > D"]
        );
    }

    #[test]
    fn prose_splits_into_words() {
        assert_eq!(
            tokens(&Markdown, "Hello, *big* world\n"),
            ["Hello", ",", "*", "big", "*", "world"]
        );
    }

    #[test]
    fn a_table_cell_with_punctuation_keeps_its_words() {
        assert_eq!(
            tokens(&Markdown, "| a |\n|---|\n| `hit`, or \\| miss. |\n"),
            [
                "|", "a", "|", "|", "-", "-", "-", "|", "|", "`", "hit", "`", ",", "or", "\\", "|",
                "miss", ".", "|"
            ]
        );
    }

    #[test]
    fn text_in_a_syntax_error_keeps_its_words() {
        assert_eq!(
            tokens(&Markdown, "- one\n\n    <b>\n    <i>two</i>\n\n    three\n").concat(),
            "-one<b><i>two</i>three"
        );
    }
}
