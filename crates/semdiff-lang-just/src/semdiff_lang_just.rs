use std::ops::Range;
use std::sync::LazyLock;

use tree_sitter::{Language as Grammar, Query};

use semdiff_lang_api::extract::{Entity, Extractor, Found, indent_before, line_start, trimmed};
use semdiff_lang_api::syntax::{Syntax, SyntaxNode as Node};
use semdiff_lang_api::{Body, Comments, LanguageInfo, LanguagePlugin, trimmed_statements};

pub static PLUGINS: &[&dyn LanguagePlugin] = &[&Just];

struct Just;

static GRAMMAR: LazyLock<Grammar> = LazyLock::new(|| arborium_just::language().into());
static HIGHLIGHTS: LazyLock<Option<Query>> =
    LazyLock::new(|| semdiff_lang_api::compile_query(&GRAMMAR, HIGHLIGHT_QUERY));

const HIGHLIGHT_QUERY: &str = r#"
(comment) @comment
(shebang) @comment
["export" "import" "mod" "alias" "set" "shell" "if" "else"] @keyword
(setting left: (identifier) @keyword)
(attribute (identifier) @attribute)
[(string) (external_command)] @string
(escape_sequence) @escape
(interpolation) @embedded
(boolean) @boolean
(alias left: (identifier) @function)
(alias right: (identifier) @function)
(recipe_header name: (identifier) @function)
(dependency name: (identifier) @function)
(dependency_expression name: (identifier) @function)
(function_call name: (identifier) @function)
(assignment left: (identifier) @property)
"#;

static INFO: LanguageInfo = LanguageInfo {
    file_names: &["justfile", ".justfile"],
    interpreters: &["just"],
    comments: Comments::SCRIPT,
    module_name: "top level",
    string_text_kinds: &["recipe_line", "text", "string", "command_body", "shebang"],
    identifier_kinds: &["identifier"],
    ..LanguageInfo::new("just", "Just", &["just"])
};

impl LanguagePlugin for Just {
    fn info(&self) -> &LanguageInfo {
        &INFO
    }

    fn grammar(&self) -> &'static Grammar {
        &GRAMMAR
    }

    fn highlights_query(&self) -> Option<&'static Query> {
        HIGHLIGHTS.as_ref()
    }

    /// Settings, imports and modules are lines of the top level.
    fn extract_entities(&self, path: &str, syntax: &Syntax) -> Option<Vec<Entity>> {
        let mut extractor = Extractor::code(path, syntax.source(), self.info().comments);
        extractor.walk(syntax.root(), entity);
        Some(extractor.finish())
    }

    fn name_field(&self, kind: &str) -> &'static str {
        match kind {
            "alias" | "assignment" => "left",
            _ => "name",
        }
    }

    /// A string keeps its spaces. So does a line of a script, past the
    /// indentation that `just` strips: to Python it is syntax.
    fn verbatim_text_start(&self, node: Node) -> Option<usize> {
        match node.kind() {
            "string" | "command_body" => Some(node.start_byte()),
            "recipe_line" => {
                let body = node.parent().filter(|body| is_script(*body))?;
                let stripped = indent_before(node.source(), body.start_byte())?.len();
                let line = line_start(node.source(), node.start_byte());
                Some((line + stripped).min(node.start_byte()))
            }
            _ => None,
        }
    }

    /// The commands of a recipe. The header takes the rest of its last line,
    /// such as a comment.
    fn declaration_body(&self, syntax: &Syntax, span: &Range<usize>) -> Option<Body> {
        let last = syntax.descendant_for_byte_range(span.end.checked_sub(1)?, span.end)?;
        let recipe = std::iter::successors(Some(last), |node| node.parent())
            .find(|node| node.kind() == "recipe")?;
        let header = child_of_kind(recipe, "recipe_header")?;
        let body = child_of_kind(recipe, "recipe_body")?;
        let between = syntax.source().get(header.end_byte()..body.start_byte())?;
        Some(Body {
            collection: None,
            head_end: header.end_byte() + between.lines().next()?.len(),
            statements: commands(body),
        })
    }

    fn file_body(&self, syntax: &Syntax) -> Body {
        Body {
            collection: None,
            head_end: 0,
            statements: trimmed_statements(syntax.root()),
        }
    }
}

fn entity(node: Node<'_>) -> Option<Found<'_>> {
    let (kind, name) = match node.kind() {
        "recipe" => {
            let header = child_of_kind(node, "recipe_header")?;
            ("recipe", header.child_by_field_name("name")?)
        }
        "alias" => ("alias", node.child_by_field_name("left")?),
        "assignment" => ("variable", node.child_by_field_name("left")?),
        "export" => {
            let assignment = child_of_kind(node, "assignment")?;
            ("variable", assignment.child_by_field_name("left")?)
        }
        _ => return None,
    };
    Some(Found {
        end: Some(trimmed(node.source(), node.byte_range()).end),
        ..Found::new(kind, name, &[])
    })
}

fn child_of_kind<'t>(node: Node<'t>, kind: &str) -> Option<Node<'t>> {
    node.named_children().find(|child| child.kind() == kind)
}

/// Whether `just` hands `body` to an interpreter as one file, instead of
/// running its lines one by one.
fn is_script(body: Node) -> bool {
    body.child_by_field_name("shebang").is_some()
        || std::iter::successors(body.prev_sibling(), |node| node.prev_sibling())
            .filter(|node| node.kind() == "attribute")
            .flat_map(Node::named_children)
            .any(|name| name.kind() == "identifier" && name.text() == "script")
}

/// The lines of a recipe, each with those it continues on after a `\`: they
/// are one command.
fn commands(body: Node) -> Vec<(Range<usize>, u16)> {
    let mut found: Vec<(Range<usize>, u16)> = Vec::new();
    for (range, kind) in trimmed_statements(body) {
        match found.last_mut() {
            Some((last, _))
                if body
                    .source()
                    .get(last.clone())
                    .is_some_and(|line| line.ends_with('\\')) =>
            {
                last.end = range.end;
            }
            _ => found.push((range, kind)),
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use semdiff_lang_api::LanguagePlugin;
    use semdiff_lang_api::testing::{entities, ids, syntax, tokens};

    use super::Just;

    const CART: &str = "\
#!/usr/bin/env just --justfile
set shell := [\"bash\", \"-c\"]
currency := \"EUR\"
export RUST_LOG := \"info\"
alias b := build

# Build the cart.
[group('dev')]
build target=\"all\" *flags: clean (lint \"cart\") # fast
    @cargo build {{target}} && \\
        echo built

    echo \"a  b\"

clean:
";

    #[test]
    fn recipes_aliases_and_variables_are_entities() {
        assert_eq!(
            ids(&entities(&Just, "justfile", CART)),
            [
                "justfile::variable::currency",
                "justfile::variable::RUST_LOG",
                "justfile::alias::b",
                "justfile::recipe::build",
                "justfile::recipe::clean",
            ]
        );
    }

    #[test]
    fn an_entity_takes_the_comment_and_attributes_above_and_no_blank_line_below() {
        let found = entities(&Just, "justfile", CART);
        let text = |index: usize| {
            let span = &found[index].span;
            &CART[span.start_byte..span.end_byte]
        };
        assert_eq!(text(0), "currency := \"EUR\"");
        assert!(text(3).starts_with("# Build the cart.\n[group('dev')]\nbuild"));
        assert!(text(3).ends_with("echo \"a  b\""));
        assert_eq!(text(4), "clean:");
    }

    #[test]
    fn a_recipe_splits_into_commands() {
        let start = CART.find("[group").expect("recipe");
        let end = CART.find("\n\nclean:").expect("end");
        let body = Just
            .declaration_body(&syntax(&Just, CART), &(start..end))
            .expect("body");
        assert!(CART[..body.head_end].ends_with("(lint \"cart\") # fast"));
        let commands: Vec<_> = body
            .statements
            .iter()
            .map(|(range, _)| &CART[range.clone()])
            .collect();
        assert_eq!(
            commands,
            [
                "@cargo build {{target}} && \\\n        echo built",
                "echo \"a  b\""
            ]
        );
    }

    #[test]
    fn indentation_counts_in_a_script_and_not_in_commands() {
        let changes = |head: &str| {
            let nested = tokens(&Just, &format!("{head}    if a:\n        b\n        c\n"));
            let dedented = tokens(&Just, &format!("{head}    if a:\n        b\n    c\n"));
            nested != dedented
        };
        assert!(changes("a:\n    #!/usr/bin/env python3\n"));
        assert!(changes("[script('python3')]\na:\n"));
        assert!(!changes("a:\n"));
    }

    #[test]
    fn a_script_indented_deeper_as_a_whole_is_the_same() {
        assert_eq!(
            tokens(&Just, "a:\n  #!/bin/sh\n  if b; then\n    c\n  fi\n"),
            tokens(
                &Just,
                "a:\n    #!/bin/sh\n    if b; then\n      c\n    fi\n"
            ),
        );
    }

    #[test]
    fn spaces_around_an_interpolation_count() {
        assert_ne!(
            tokens(&Just, "a:\n  echo x {{b}}\n"),
            tokens(&Just, "a:\n  echo x{{b}}\n")
        );
    }
}
