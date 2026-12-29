use std::ops::Range;
use std::sync::LazyLock;

use tree_sitter::{Language as Grammar, Query};

use semdiff_lang_api::extract::{Entity, Extractor, Found, Name, trimmed};
use semdiff_lang_api::syntax::{Syntax, SyntaxNode as Node, is_comment};
use semdiff_lang_api::{Body, Comments, LanguageInfo, LanguagePlugin, trimmed_statements};

pub static PLUGINS: &[&dyn LanguagePlugin] = &[&Make];

struct Make;

static GRAMMAR: LazyLock<Grammar> = LazyLock::new(|| tree_sitter_make::LANGUAGE.into());
static HIGHLIGHTS: LazyLock<Option<Query>> =
    LazyLock::new(|| semdiff_lang_api::compile_query(&GRAMMAR, HIGHLIGHT_QUERY));

const HIGHLIGHT_QUERY: &str = r#"
(comment) @comment
["ifeq" "ifneq" "ifdef" "ifndef" "else" "endif" "define" "endef" "include"
 "sinclude" "-include" "vpath" "export" "unexport" "override" "undefine"
 "private"] @keyword
(string) @string
(targets) @function
(function_call function: _ @function)
(shell_function function: _ @function)
(variable_assignment name: _ @property)
(shell_assignment name: _ @property)
(define_directive name: _ @property)
(VPATH_assignment name: _ @property)
(RECIPEPREFIX_assignment name: _ @property)
(variable_reference (word) @property)
(automatic_variable) @variable.builtin
"#;

static INFO: LanguageInfo = LanguageInfo {
    file_names: &["makefile", "gnumakefile"],
    interpreters: &["make", "gmake"],
    comments: Comments::SCRIPT,
    module_name: "top level",
    // A later assignment wins, `:=` sees only what is above it, and the
    // first rule is the default goal.
    siblings_override: true,
    string_text_kinds: &["shell_text", "shell_command", "text", "raw_text", "string"],
    ..LanguageInfo::new("make", "Makefile", &["mk", "mak", "make"])
};

impl LanguagePlugin for Make {
    fn info(&self) -> &LanguageInfo {
        &INFO
    }

    fn grammar(&self) -> &'static Grammar {
        &GRAMMAR
    }

    fn highlights_query(&self) -> Option<&'static Query> {
        HIGHLIGHTS.as_ref()
    }

    /// Conditionals are looked through: the rules and variables in one are
    /// entities beside those outside.
    fn extract_entities(&self, path: &str, syntax: &Syntax) -> Option<Vec<Entity>> {
        let mut extractor = Extractor::code(path, syntax.source(), self.info().comments);
        extractor.walk(syntax.root(), entity);
        Some(extractor.finish())
    }

    /// The tab in front of a recipe's line is a token to the grammar, but no
    /// more than the indentation of the line.
    fn words(&self, node: Node) -> Option<Range<usize>> {
        (node.kind() == "\t").then(|| node.start_byte()..node.start_byte())
    }

    /// The tabs in a `define` make its lines a recipe's.
    fn verbatim_text_start(&self, node: Node) -> Option<usize> {
        (node.kind() == "raw_text").then(|| node.start_byte())
    }

    fn file_body(&self, syntax: &Syntax) -> Body {
        let mut statements = trimmed_statements(syntax.root());
        for rule in syntax.root().named_children() {
            let below = below_rule(rule);
            let Some(first) = below.first() else {
                continue;
            };
            if let Some(at) = statements
                .iter()
                .position(|(range, _)| range.start == rule.start_byte())
            {
                let own = (
                    trimmed(syntax.source(), rule.start_byte()..first.start_byte()),
                    rule.kind_id(),
                );
                let below = below
                    .iter()
                    .map(|node| (trimmed(syntax.source(), node.byte_range()), node.kind_id()));
                statements.splice(at..=at, std::iter::once(own).chain(below));
            }
        }
        Body {
            collection: None,
            head_end: 0,
            statements,
        }
    }

    /// The commands of a rule. One that starts on the line of its targets
    /// (`all: ; echo`) does not split.
    fn declaration_body(&self, syntax: &Syntax, span: &Range<usize>) -> Option<Body> {
        let last = syntax.descendant_for_byte_range(span.end.checked_sub(1)?, span.end)?;
        let rule = std::iter::successors(Some(last), |node| node.parent())
            .find(|node| node.kind() == "rule" && rule_end(*node) == span.end)?;
        let recipe = recipe_of(rule).filter(|recipe| !recipe.text().starts_with(';'))?;
        let mut statements = trimmed_statements(recipe);
        statements.retain(|(range, _)| range.end <= span.end);
        (!statements.is_empty()).then_some(Body {
            collection: None,
            head_end: recipe.start_byte(),
            statements,
        })
    }
}

fn entity(node: Node<'_>) -> Option<Found<'_>> {
    if node.kind() == "rule" {
        let targets = node
            .named_children()
            .find(|child| child.kind() == "targets")?;
        let below = below_rule(node);
        return Some(Found {
            end: Some(rule_end(node)),
            siblings: below.clone(),
            ..Found::new(
                "rule",
                Name::Composed {
                    text: on_one_line(targets.text()),
                    excluded: std::iter::once(targets).chain(below).collect(),
                },
                &[],
            )
        });
    }
    let assignment = assignment(node)?;
    let name = assignment.child_by_field_name("name")?;
    let target = assignment.child_by_field_name("target_or_pattern");
    let text = target.map_or_else(
        || name.text().to_owned(),
        |target| format!("{}: {}", on_one_line(target.text()), name.text()),
    );
    Some(Found {
        end: Some(trimmed(node.source(), node.byte_range()).end),
        ..Found::new(
            "variable",
            Name::Composed {
                text,
                excluded: target.into_iter().chain([name]).collect(),
            },
            &[],
        )
    })
}

/// The assignment that `node` is, or makes after an `export`, `override` or
/// `private`.
fn assignment(node: Node<'_>) -> Option<Node<'_>> {
    match node.kind() {
        "variable_assignment"
        | "shell_assignment"
        | "define_directive"
        | "VPATH_assignment"
        | "RECIPEPREFIX_assignment" => Some(node),
        "export_directive" | "override_directive" | "private_directive" => {
            node.named_children().find_map(assignment)
        }
        _ => None,
    }
}

/// `list` without the line breaks it is continued over.
fn on_one_line(list: &str) -> String {
    list.split_whitespace()
        .filter(|word| *word != "\\")
        .collect::<Vec<_>>()
        .join(" ")
}

fn recipe_of(rule: Node<'_>) -> Option<Node<'_>> {
    rule.named_children().find(|child| child.kind() == "recipe")
}

/// What the grammar takes for the end of the recipe of `rule`, but stands
/// below the rule: a conditional that holds more than commands, with the
/// comments right above it, and all that follows.
fn below_rule(rule: Node<'_>) -> Vec<Node<'_>> {
    let Some(recipe) = recipe_of(rule) else {
        return Vec::new();
    };
    let parts: Vec<_> = recipe.named_children().collect();
    let Some(conditional) = parts.iter().position(|part| !is_command(*part)) else {
        return Vec::new();
    };
    let comments = parts
        .iter()
        .take(conditional)
        .rev()
        .take_while(|part| is_comment(part.kind()))
        .count();
    parts
        .into_iter()
        .skip(conditional.saturating_sub(comments))
        .collect()
}

fn rule_end(rule: Node) -> usize {
    let end = below_rule(rule)
        .first()
        .map_or(rule.end_byte(), |below| below.start_byte());
    trimmed(rule.source(), rule.start_byte()..end).end
}

/// Whether `part` of a recipe is a command, or a conditional around nothing
/// but commands.
fn is_command(part: Node) -> bool {
    match part.kind() {
        "conditional" | "elsif_directive" | "else_directive" => {
            part.named_children().all(is_command)
        }
        "recipe_line" | "comment" | "ifeq_directive" | "ifneq_directive" | "ifdef_directive"
        | "ifndef_directive" => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use semdiff_lang_api::LanguagePlugin;
    use semdiff_lang_api::testing::{entities, ids, syntax, tokens};

    use super::Make;

    /// (id without the path, text) of each entity.
    fn found(source: &str) -> Vec<(String, &str)> {
        entities(&Make, "Makefile", source)
            .into_iter()
            .map(|entity| {
                (
                    entity.id.trim_start_matches("Makefile::").to_owned(),
                    &source[entity.span.start_byte..entity.span.end_byte],
                )
            })
            .collect()
    }

    #[test]
    fn rules_and_variables_are_entities() {
        let source = "\
CC := gcc
export PATH := /bin
override define banner
cart
endef
NOW != date
debug: CFLAGS += -g
include shop.mk
.PHONY: all

cart.o \\
  price.o: cart.h
%.o: %.c
\t$(CC) -c $<
$(OUT)/cart: cart.o ; cp $< $@
";
        assert_eq!(
            ids(&entities(&Make, "Makefile", source)),
            [
                "Makefile::variable::CC",
                "Makefile::variable::PATH",
                "Makefile::variable::banner",
                "Makefile::variable::NOW",
                "Makefile::variable::debug:CFLAGS",
                "Makefile::rule::.PHONY",
                "Makefile::rule::cart.o price.o",
                "Makefile::rule::%.o",
                "Makefile::rule::$(OUT)/cart",
            ]
        );
    }

    #[test]
    fn an_entity_takes_the_comment_above_and_no_blank_line_below() {
        let source =
            "CC := gcc\n\n# Build it.\nall: cart\n\techo done\n\n# apart\n\nclean:\n\trm cart\n";
        assert_eq!(
            found(source),
            [
                ("variable::CC".to_owned(), "CC := gcc"),
                (
                    "rule::all".to_owned(),
                    "# Build it.\nall: cart\n\techo done"
                ),
                ("rule::clean".to_owned(), "clean:\n\trm cart"),
            ]
        );
    }

    #[test]
    fn a_conditional_below_a_rule_is_not_part_of_it() {
        let source = "all:\n\techo done\n\n# On Linux.\nifeq ($(OS),Linux)\nLIBS = -ldl\nlinux:\n\techo linux\nelse\nLIBS =\nendif\n";
        assert_eq!(
            found(source),
            [
                ("rule::all".to_owned(), "all:\n\techo done"),
                ("variable::LIBS#1".to_owned(), "LIBS = -ldl"),
                ("rule::linux".to_owned(), "linux:\n\techo linux"),
                ("variable::LIBS#2".to_owned(), "LIBS ="),
            ]
        );
        let body = Make.file_body(&syntax(&Make, source));
        let statements: Vec<_> = body
            .statements
            .iter()
            .map(|(range, _)| source[range.clone()].lines().next().expect("line"))
            .collect();
        assert_eq!(statements, ["all:", "# On Linux.", "ifeq ($(OS),Linux)"]);
    }

    #[test]
    fn a_conditional_around_commands_is_part_of_its_rule() {
        let source =
            "clean:\nifdef VERBOSE\n\trm -v cart\nelse\n\trm cart\nendif\n\techo done\nall: cart\n";
        let found = found(source);
        assert_eq!(found.len(), 2);
        assert!(found[0].1.ends_with("endif\n\techo done"));
    }

    #[test]
    fn a_rule_splits_into_commands() {
        let commands = |source: &str| {
            let end = entities(&Make, "Makefile", source)[0].span.end_byte;
            let body = Make.declaration_body(&syntax(&Make, source), &(0..end))?;
            let mut parts = vec![source[..body.head_end].to_owned()];
            parts.extend(
                body.statements
                    .iter()
                    .map(|(range, _)| source[range.clone()].to_owned()),
            );
            Some(parts)
        };
        assert_eq!(
            commands(
                "# Build.\nall: cart # it\n\t@echo a && \\\n\t  echo b\n\n\techo c\nifdef D\nE = 1\nendif\n"
            ),
            Some(
                [
                    "# Build.\nall: cart # it",
                    "@echo a && \\\n\t  echo b",
                    "echo c"
                ]
                .map(str::to_owned)
                .to_vec()
            )
        );
        assert_eq!(commands("all: ; echo a\n\techo b\n"), None);
        assert_eq!(commands("all: cart\n"), None);
    }

    #[test]
    fn a_tab_in_front_of_a_command_is_no_token() {
        assert_eq!(
            tokens(&Make, "all:\n\techo a\n"),
            ["all", ":", "echo", " ", "a"]
        );
    }
}
