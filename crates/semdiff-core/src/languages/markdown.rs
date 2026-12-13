use std::ops::Range;
use std::sync::LazyLock;

use tree_sitter::Language as Grammar;

use super::{Body, LanguagePlugin};
use crate::data_formats::{DataRules, Layout, entity_node, layout, leaves_of, named_children};
use crate::extract::{Entity, Extractor, trimmed, words_hash};
use crate::syntax::{Syntax, SyntaxNode as Node};
use crate::tokens::Leaf;

pub(super) static PLUGINS: &[&dyn LanguagePlugin] = &[&Markdown];

struct Markdown;

static GRAMMAR: LazyLock<Grammar> = LazyLock::new(|| tree_sitter_md::LANGUAGE.into());

impl LanguagePlugin for Markdown {
    fn name(&self) -> &'static str {
        "markdown"
    }

    fn label(&self) -> &'static str {
        "Markdown"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["md", "markdown"]
    }

    fn grammar(&self) -> &'static Grammar {
        &GRAMMAR
    }

    fn extract_entities(&self, path: &str, syntax: &Syntax, source: &str) -> Option<Vec<Entity>> {
        let mut extractor = Extractor::new(path, source);
        sections(&mut extractor, syntax.root()?, None);
        Some(extractor.finish())
    }

    /// Blocks before the first heading.
    fn module_name(&self) -> &'static str {
        "intro"
    }

    fn is_data(&self) -> bool {
        true
    }

    fn is_prose(&self) -> bool {
        true
    }

    fn layout_of<'a>(
        &self,
        _syntax: &Syntax,
        source: &'a str,
        span: &Range<usize>,
    ) -> Option<Layout<'a>> {
        Some(layout(source, span, false, false))
    }

    fn leaves(&self, syntax: &Syntax, source: &str) -> (Vec<Leaf>, Vec<Range<usize>>) {
        leaves_of(self, syntax, source)
    }

    fn file_body(&self, syntax: &Syntax, source: &str) -> Body {
        Body {
            collection: None,
            head_end: 0,
            statements: syntax
                .root()
                .map(named_children)
                .unwrap_or_default()
                .into_iter()
                .filter(|section| {
                    section.kind() == "section" && markdown_heading(*section).is_none()
                })
                .flat_map(|section| blocks(section, source))
                .collect(),
        }
    }

    /// A section under a heading.
    fn declaration_body(&self, syntax: &Syntax, span: &Range<usize>, source: &str) -> Option<Body> {
        let section = entity_node(syntax, span, &["section"])?;
        let heading = markdown_heading(section)?;
        Some(Body {
            collection: None,
            head_end: heading.end_byte().min(span.end),
            statements: blocks(section, source),
        })
    }
}

impl DataRules for Markdown {
    fn is_text(&self, _node: Node) -> bool {
        true
    }

    fn is_opaque(&self, kind: &str) -> bool {
        matches!(
            kind,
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
                    .and_then(|inline| extractor.source.get(inline.byte_range()))
                    .unwrap_or_default()
                    .trim()
                    .to_owned();
                let body = extractor
                    .source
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
fn markdown_heading<'t>(section: Node<'t>) -> Option<Node<'t>> {
    section
        .children()
        .next()
        .filter(|first| first.kind() == "atx_heading")
}

/// Paragraphs, code blocks, tables and the like; a list gives one block per
/// item, so that editing one item is one change.
fn blocks(section: Node, source: &str) -> Vec<(Range<usize>, u16)> {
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
        .map(|node| (trimmed(source, node.byte_range()), node.kind_id()))
        .collect()
}

#[cfg(test)]
mod tests {
    use crate::data_formats::test_support::{breadcrumbs, tokens};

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
}
