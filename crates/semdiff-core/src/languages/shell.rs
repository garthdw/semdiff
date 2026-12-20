use std::ops::Range;
use std::sync::LazyLock;

use tree_sitter::{Language as Grammar, Query};

use super::{
    Body, Comments, FileIndex, LanguagePlugin, Qualifier, References, directory_of, is_braced,
    relative, same_line,
};
use crate::extract::{Entity, Extractor, Found};
use crate::syntax::{Syntax, SyntaxNode as Node};

pub(super) static PLUGINS: &[&dyn LanguagePlugin] = &[&Shell];

/// Bash and the POSIX shell. Zsh is left out: the grammar does not parse
/// much of its syntax.
struct Shell;

static GRAMMAR: LazyLock<Grammar> = LazyLock::new(|| tree_sitter_bash::LANGUAGE.into());
static HIGHLIGHTS: LazyLock<Option<Query>> =
    LazyLock::new(|| crate::highlight::compile_query(&GRAMMAR, tree_sitter_bash::HIGHLIGHT_QUERY));

impl LanguagePlugin for Shell {
    fn name(&self) -> &'static str {
        "shell"
    }

    fn label(&self) -> &'static str {
        "Shell"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["sh", "bash"]
    }

    fn interpreters(&self) -> &'static [&'static str] {
        &["sh", "bash", "dash"]
    }

    fn grammar(&self) -> &'static Grammar {
        &GRAMMAR
    }

    fn highlights_query(&self) -> Option<&'static Query> {
        HIGHLIGHTS.as_ref()
    }

    /// Functions, `f() { … }` and `function f { … }`. Everything else (most
    /// of many scripts) is module-level code.
    fn extract_entities(&self, path: &str, syntax: &Syntax) -> Option<Vec<Entity>> {
        let mut extractor = Extractor::code(path, syntax.source(), self.comments());
        extractor.walk(syntax.root()?, shell_function);
        Some(extractor.finish())
    }

    fn comments(&self) -> Comments {
        Comments::SCRIPT
    }

    /// The text of a heredoc and of a quoted string is its value, spaces
    /// and all.
    fn string_text_kinds(&self) -> &'static [&'static str] {
        &[
            "string_content",
            "raw_string",
            "heredoc_body",
            "heredoc_content",
        ]
    }

    /// tree-sitter-bash starts a heredoc's body after the indentation of its
    /// first line. `<<-` strips the tabs that indent a heredoc, so there they
    /// are layout.
    fn verbatim_text_start(&self, node: Node) -> Option<usize> {
        let heredoc = std::iter::successors(Some(node), |node| node.parent())
            .find(|ancestor| ancestor.kind() == "heredoc_redirect");
        if heredoc.is_some_and(|heredoc| heredoc.children().any(|child| child.kind() == "<<-")) {
            return None;
        }
        if node.kind() != "heredoc_body" {
            return Some(node.start_byte());
        }
        let before = node.source().get(..node.start_byte())?;
        Some(before.rfind('\n').map_or(0, |at| at + 1))
    }

    fn identifier_kinds(&self) -> &'static [&'static str] {
        &["variable_name"]
    }

    /// A body on one line is one value: its statements share that line, so
    /// staging one alone would make a line that is on neither side.
    fn is_delimited(&self, body: Node) -> bool {
        is_braced(body) && !same_line(body.source(), body.start_byte(), body.end_byte())
    }

    fn file_body(&self, syntax: &Syntax) -> Body {
        Body {
            collection: None,
            head_end: 0,
            statements: syntax.root().map_or_default(terminated_statements),
        }
    }

    fn body_statements(&self, body: Node) -> Vec<(Range<usize>, u16)> {
        terminated_statements(body)
    }

    /// A command is used by name: a function's, an alias's or a program's.
    /// `source` and `.` take in every function of the file they name.
    fn references(&self, syntax: &Syntax) -> References {
        let mut found = References::default();
        for command in syntax.nodes().filter(|node| node.kind() == "command") {
            let Some(name) = command
                .child_by_field_name("name")
                .and_then(|name| name.named_child(0))
                .filter(|name| name.kind() == "word")
            else {
                continue;
            };
            found.push(name.start_byte(), name.text(), Qualifier::None);
            if matches!(name.text(), "source" | ".") {
                let sourced = command
                    .child_by_field_name("argument")
                    .and_then(sourced_path);
                found.globs.extend(sourced.map(|path| (path, None)));
            }
        }
        found
    }

    /// A sourced path is relative to the directory the script runs in, which
    /// the tree does not say: beside the script, at the root, or the one file
    /// it ends.
    fn resolve_module<'a>(
        &self,
        from: &str,
        module: &str,
        files: &FileIndex<'a>,
    ) -> Option<&'a str> {
        if module.starts_with("../") {
            return files.get(&relative(directory_of(from), module)?);
        }
        files.find_module(from, &[module.trim_start_matches("./").to_owned()])
    }

    /// A function can be called from a name that is computed (`"$command"`),
    /// from `eval`, `trap` or another script.
    fn resolves_calls(&self) -> bool {
        false
    }
}

/// The statements of `container`, each with the `;` or `&` that ends it: the
/// grammar leaves them to the container, but `&` runs a command in the
/// background, and `{ a; }` needs its `;`.
fn terminated_statements(container: Node) -> Vec<(Range<usize>, u16)> {
    container
        .named_children()
        .map(|statement| {
            let terminator = statement
                .next_sibling()
                .filter(|next| matches!(next.kind(), ";" | "&" | ";;" | ";&" | ";;&"))
                .filter(|next| {
                    same_line(statement.source(), statement.end_byte(), next.start_byte())
                });
            let end = terminator.map_or(statement.end_byte(), Node::end_byte);
            (statement.start_byte()..end, statement.kind_id())
        })
        .collect()
}

fn shell_function(node: Node<'_>) -> Option<Found<'_>> {
    if node.kind() != "function_definition" {
        return None;
    }
    // A body can be any compound command: `f() ( … )` runs in a subshell.
    Some(Found::new(
        "function",
        node.child_by_field_name("name")?,
        &[
            "compound_statement",
            "subshell",
            "if_statement",
            "test_command",
        ],
    ))
}

/// The path `source` names, when what follows any expansions it starts with
/// is literal: `lib.sh`, `"$DIR/lib.sh"`. An expansion it starts with is
/// taken for the directory of the script.
fn sourced_path(argument: Node) -> Option<String> {
    let mut parts = Vec::new();
    flatten(argument, &mut parts);
    let first = parts.iter().position(Option::is_some)?;
    let path: String = parts.get(first..)?.iter().copied().collect::<Option<_>>()?;
    let path = if first > 0 {
        path.trim_start_matches('/')
    } else {
        &path
    };
    (!path.is_empty()).then(|| path.to_owned())
}

/// The parts of a word as written, `None` for each expansion.
fn flatten<'s>(node: Node<'s>, parts: &mut Vec<Option<&'s str>>) {
    match node.kind() {
        "word" | "string_content" => parts.push(Some(node.text())),
        "raw_string" => parts.push(Some(node.text().trim_matches('\''))),
        "string" | "concatenation" => {
            for child in node.named_children() {
                flatten(child, parts);
            }
        }
        _ => parts.push(None),
    }
}

#[cfg(test)]
mod tests {
    use crate::extract::{Entity, comment_start, ids};
    use crate::languages::{LanguagePlugin, Languages, statement_kind_names};
    use crate::syntax::Syntax;
    use crate::tokens::{LeafKind, parse_tree};

    use super::Shell;

    fn extract(source: &str) -> Vec<Entity> {
        Languages::default()
            .extract_entities("run.sh", source)
            .expect("entities")
    }

    /// tree-sitter puts the `fi` it finds missing at the very end, past the
    /// last line break.
    #[test]
    fn a_token_missing_at_the_end_of_the_file_is_no_change_of_its_own() {
        let side = |text: &str| Some(("orders.sh".to_owned(), text.as_bytes().to_vec()));
        let old = "a() {\n  ls\n}\n\nb() {\n  cat x\n}\n";
        let new = "a() {\n  ls\n}\n\nb() {\n  if true; then\n    cat x\n}\n";
        let file = crate::diff_contents(&Languages::default(), side(old), side(new));
        let changed: Vec<_> = file
            .entities
            .iter()
            .map(|entity| entity.id.as_str())
            .collect();
        assert_eq!(changed, ["orders.sh::function::b"]);
    }

    #[test]
    fn functions_in_both_forms_are_entities() {
        let source = "set -e\nbuild() {\n  make\n}\nfunction deploy {\n  build\n}\nfunction clean() ( rm -rf out )\nCC=gcc\n";
        assert_eq!(
            ids(&extract(source)),
            [
                "run.sh::function::build",
                "run.sh::function::deploy",
                "run.sh::function::clean",
            ]
        );
    }

    #[test]
    fn a_function_defined_in_another_is_its_child() {
        let source = "outer() {\n  if true; then\n    inner() { :; }\n  fi\n}\n";
        let entities = extract(source);
        assert_eq!(
            ids(&entities),
            ["run.sh::function::outer", "run.sh::function::outer::inner"]
        );
        assert_eq!(entities[1].parent, Some(0));
    }

    #[test]
    fn colliding_ids_take_ordinals() {
        let source =
            "if [ -n \"$CI\" ]; then\n  log() { echo \"$@\"; }\nelse\n  log() { :; }\nfi\n";
        assert_eq!(
            ids(&extract(source)),
            ["run.sh::function::log#1", "run.sh::function::log#2"]
        );
    }

    #[test]
    fn comments_directly_above_a_function_belong_to_it_but_not_the_hashbang() {
        let source =
            "#!/bin/bash\n# Build it.\n# Twice.\nbuild() { :; }\n\n# apart\n\nclean() { :; }\n";
        let start = |text: &str| source.find(text).expect("text");
        let found = |text: &str| comment_start(source, start(text), Shell.comments());
        assert_eq!(found("build()"), start("# Build it."));
        assert_eq!(found("clean()"), start("clean()"));
        let entity = &extract("#!/bin/sh\nbuild() { :; }\n")[0];
        assert_eq!(entity.span.start_line, 2);
    }

    #[test]
    fn the_structural_hash_ignores_the_name_comments_and_layout() {
        let hash = |source: &str| extract(source)[0].computed_hash().map(str::to_owned);
        let original = hash("f() {\n  echo \"a b\" 1\n}\n");
        assert!(original.is_some());
        assert_eq!(original, hash("g() { # hi\n    echo   \"a b\"   1\n}\n"));
        assert_ne!(original, hash("f() {\n  echo \"a  b\" 1\n}\n"));
        assert_ne!(original, hash("f() {\n  echo \"a b\" 2\n}\n"));
    }

    /// The runs of spaces that are leaves of `source`.
    fn spaces(source: &str) -> Vec<String> {
        let tree = parse_tree(&Shell, source).expect("parse");
        let syntax = Syntax::new(tree, source, Shell.grammar());
        Shell
            .leaves(&syntax, &[])
            .leaves
            .iter()
            .filter(|leaf| leaf.kind == LeafKind::Named("space"))
            .filter_map(|leaf| source.get(leaf.bytes.clone()))
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn spaces_in_a_heredoc_are_its_value_unless_it_strips_tabs() {
        let heredoc =
            |operator: &str| format!("cat {operator}EOF\n  a  $HOME \n\t b\nEOF\necho 'c  d'\n");
        assert_eq!(spaces(&heredoc("<<")), ["  ", "  ", " ", "\t ", "  "]);
        assert_eq!(spaces(&heredoc("<<'")), ["  ", "  ", " ", "\t ", "  "]);
        assert_eq!(spaces(&heredoc("<<-")), ["  ", "  "]);
    }

    #[test]
    fn the_indent_of_a_quoted_string_that_starts_a_line_is_layout() {
        assert_eq!(spaces("a=(\n  'x  y'\n  \"z\"\n)\n"), ["  "]);
    }

    #[test]
    fn declarations_split_after_the_opening_brace() {
        let source = "build() {\n  local target=$1\n  # release\n  make \"$target\"\n}\n";
        let tree = parse_tree(&Shell, source).expect("parse");
        let span = 0..source.trim_end().len();
        let body = Shell
            .declaration_body(&Syntax::new(tree.clone(), source, Shell.grammar()), &span)
            .expect("body");
        assert_eq!(source.get(..body.head_end), Some("build() {"));
        let grammar = tree.language();
        assert_eq!(
            statement_kind_names(&grammar, &body),
            ["declaration_command", "comment", "command"]
        );
    }

    #[test]
    fn a_statement_takes_the_terminator_on_its_line() {
        let body = |source: &str| {
            let tree = parse_tree(&Shell, source).expect("parse");
            let syntax = Syntax::new(tree, source, Shell.grammar());
            let body = Shell.declaration_body(&syntax, &(0..source.trim_end().len()))?;
            let texts: Vec<_> = body
                .statements
                .iter()
                .filter_map(|(range, _)| source.get(range.clone()).map(str::to_owned))
                .collect();
            Some(texts)
        };
        assert_eq!(
            body("wait_all() {\n  sleep 1 & sleep 2 &\n  wait ;\n}\n"),
            Some(vec![
                "sleep 1 &".to_owned(),
                "sleep 2 &".to_owned(),
                "wait ;".to_owned()
            ])
        );
        assert_eq!(body("wait_all() { sleep 1 & wait; }\n"), None);
    }

    #[test]
    fn commands_are_uses_and_sourced_files_are_taken_in() {
        let source = "source ./lib/log.sh\n. \"$(dirname \"$0\")/common.sh\"\nsource \"$DIR/$NAME.sh\"\nbuild() { log \"go\"; }\nbuild\n\"$command\" x\n";
        let tree = parse_tree(&Shell, source).expect("parse");
        let found = Shell.references(&Syntax::new(tree, source, Shell.grammar()));
        let names: Vec<_> = found
            .references
            .iter()
            .map(|reference| reference.name.as_str())
            .collect();
        assert_eq!(names, ["source", ".", "dirname", "source", "log", "build"]);
        let globs: Vec<_> = found.globs.iter().map(|(path, _)| path.as_str()).collect();
        assert_eq!(globs, ["./lib/log.sh", "common.sh"]);
    }
}
