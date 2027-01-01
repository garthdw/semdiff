use std::borrow::Cow;
use std::ops::Range;
use std::sync::LazyLock;

use tree_sitter::{Language as Grammar, Query};

use semdiff_lang_api::extract::{Entity, Extractor, Found, trimmed};
use semdiff_lang_api::syntax::{Syntax, SyntaxNode as Node, is_comment};
use semdiff_lang_api::{Body, Comments, LanguageInfo, LanguagePlugin, trimmed_statements};

pub static PLUGINS: &[&dyn LanguagePlugin] = &[&Dockerfile];

struct Dockerfile;

static GRAMMAR: LazyLock<Grammar> = LazyLock::new(|| tree_sitter_containerfile::LANGUAGE.into());
static HIGHLIGHTS: LazyLock<Option<Query>> =
    LazyLock::new(|| semdiff_lang_api::compile_query(&GRAMMAR, HIGHLIGHT_QUERY));

static SHELL_GRAMMAR: LazyLock<Grammar> = LazyLock::new(|| tree_sitter_bash::LANGUAGE.into());
static SHELL_HIGHLIGHTS: LazyLock<Option<Query>> = LazyLock::new(|| {
    semdiff_lang_api::compile_query(&SHELL_GRAMMAR, tree_sitter_bash::HIGHLIGHT_QUERY)
});

const HIGHLIGHT_QUERY: &str = r#"
(comment) @comment
["FROM" "AS" "RUN" "CMD" "LABEL" "EXPOSE" "ENV" "ADD" "COPY" "ENTRYPOINT"
 "VOLUME" "USER" "WORKDIR" "ARG" "ONBUILD" "STOPSIGNAL" "HEALTHCHECK" "NONE"
 "SHELL" "MAINTAINER" "CROSS_BUILD"] @keyword
[(double_quoted_string) (single_quoted_string) (json_string)
 (heredoc_content)] @string
(escape_sequence) @escape
(image_name) @type
[(image_tag) (image_digest)] @number
(image_alias) @function
(arg_pair name: (unquoted_string) @property)
(env_pair name: (unquoted_string) @property)
(label_pair key: (_) @property)
(param) @attribute
(mount_param) @attribute
(expansion) @embedded
(variable) @property
(expose_port) @number
"#;

static INFO: LanguageInfo = LanguageInfo {
    file_names: &["dockerfile", "containerfile"],
    not_variants: Some(&[
        "dockerignore",
        "containerignore",
        "erb",
        "in",
        "j2",
        "jinja",
        "jinja2",
        "template",
        "tmpl",
        "tpl",
    ]),
    comments: Comments::HASH,
    module_name: "top level",
    // The last stage is the one built by default, and a stage sees only those
    // above it.
    siblings_override: true,
    string_text_kinds: &[
        "shell_command",
        "heredoc_content",
        "double_quoted_string",
        "single_quoted_string",
        "json_string",
        "unquoted_string",
        "path",
        "expansion_modifier",
        "maintainer_instruction",
        "cross_build_instruction",
        "stopsignal_instruction",
    ],
    text_gap_kinds: &[
        "expose_port",
        "image_alias",
        "image_digest",
        "image_name",
        "image_tag",
        "mount_param_param",
        "param",
    ],
    ..LanguageInfo::new("dockerfile", "Dockerfile", &["dockerfile", "containerfile"])
};

impl LanguagePlugin for Dockerfile {
    fn info(&self) -> &LanguageInfo {
        &INFO
    }

    fn grammar(&self) -> &'static Grammar {
        &GRAMMAR
    }

    /// The grammar takes a `[` that starts a line for an array, even in the
    /// middle of a shell command (`RUN a; \` and then `[ -f b ] && c`).
    fn grammar_text<'s>(&self, source: &'s str) -> Cow<'s, str> {
        let brackets = brackets_in_commands(source);
        if brackets.is_empty() {
            return Cow::Borrowed(source);
        }
        let mut text = source.to_owned();
        for at in brackets {
            text.replace_range(at..=at, "_");
        }
        Cow::Owned(text)
    }

    fn highlights_query(&self) -> Option<&'static Query> {
        HIGHLIGHTS.as_ref()
    }

    /// The grammar leaves a shell command as one text.
    fn inline_highlights(&self) -> Option<(&'static str, &'static Grammar, &'static Query)> {
        Some(("shell_command", &SHELL_GRAMMAR, SHELL_HIGHLIGHTS.as_ref()?))
    }

    /// Stages. An `ARG` is a line wherever it stands: as an entity above the
    /// first stage, it would become a line by moving into one.
    fn extract_entities(&self, path: &str, syntax: &Syntax) -> Option<Vec<Entity>> {
        let mut extractor = Extractor::code(path, syntax.source(), self.info().comments);
        extractor.walk(syntax.root(), stage);
        Some(extractor.finish())
    }

    fn name_field(&self, kind: &str) -> &'static str {
        match kind {
            "from_instruction" => "as",
            _ => "name",
        }
    }

    /// A `\` between words that are apart without it only breaks the line, and
    /// so does the line break of a heredoc's line.
    fn words(&self, node: Node) -> Option<Range<usize>> {
        let is_layout = match node.kind() {
            "line_continuation" => {
                let source = node.source();
                let before = source.get(..node.start_byte())?;
                let after = source.get(node.end_byte()..)?;
                before.ends_with(char::is_whitespace) || after.starts_with(char::is_whitespace)
            }
            "\n" => true,
            _ => false,
        };
        is_layout.then(|| node.start_byte()..node.start_byte())
    }

    /// `<<-` strips the tabs that indent a heredoc, so there they are layout.
    fn verbatim_text_start(&self, node: Node) -> Option<usize> {
        if node.kind() != "heredoc_content" {
            return None;
        }
        let block = node.parent()?;
        let instruction = block.parent()?;
        let position = instruction
            .named_children()
            .filter(|child| child.kind() == "heredoc_block")
            .position(|child| child == block)?;
        let marker = instruction
            .named_descendants_without(|node| node.kind() == "heredoc_block")
            .filter(|node| node.kind() == "heredoc_marker")
            .nth(position)?;
        (!marker.text().starts_with("<<-")).then(|| node.start_byte())
    }

    fn file_body(&self, syntax: &Syntax) -> Body {
        Body {
            collection: None,
            head_end: 0,
            statements: trimmed_statements(syntax.root()),
        }
    }

    /// The instructions of a stage.
    fn declaration_body(&self, syntax: &Syntax, span: &Range<usize>) -> Option<Body> {
        let from = syntax
            .root()
            .named_children()
            .find(|node| node.kind() == "from_instruction" && node.start_byte() >= span.start)
            .filter(|from| from.end_byte() <= span.end)?;
        let mut statements = trimmed_statements(syntax.root());
        statements.retain(|(range, _)| from.end_byte() <= range.start && range.end <= span.end);
        (!statements.is_empty()).then_some(Body {
            collection: None,
            head_end: from.end_byte(),
            statements,
        })
    }
}

/// Where a `[` starts a line that continues a command. One that comes before
/// any other word but the instruction and its options does start an array.
fn brackets_in_commands(source: &str) -> Vec<usize> {
    let mut found = Vec::new();
    let mut is_continued = false;
    let mut in_command = false;
    let mut start = 0;
    for line in source.split_inclusive('\n') {
        let text = line.trim();
        let at = start + line.len() - line.trim_start().len();
        start += line.len();
        // Neither ends the instruction they are in.
        if text.is_empty() || text.starts_with('#') {
            continue;
        }
        if is_continued && in_command && text.starts_with('[') {
            found.push(at);
        }
        let unbroken = text.trim_end_matches(['\\', '`']);
        in_command = (is_continued && in_command)
            || unbroken
                .split_whitespace()
                .skip(usize::from(!is_continued))
                .any(|word| !word.starts_with("--"));
        is_continued = unbroken.len() < text.len();
    }
    found
}

/// The stage that `from` starts: it ends with the last instruction before the
/// next `FROM`. One without an alias goes by its image without the tag, which
/// changes more often.
fn stage(from: Node<'_>) -> Option<Found<'_>> {
    if from.kind() != "from_instruction" {
        return None;
    }
    let last = std::iter::successors(Some(from), |node| node.next_sibling())
        .skip(1)
        .take_while(|node| node.kind() != "from_instruction")
        .filter(|node| !is_comment(node.kind()))
        .last()
        .unwrap_or(from);
    let name = from.child_by_field_name("as").or_else(|| {
        from.named_children()
            .find(|child| child.kind() == "image_spec")?
            .child_by_field_name("name")
    })?;
    Some(Found {
        last: Some(last),
        end: Some(trimmed(from.source(), last.byte_range()).end),
        ..Found::new("stage", name, &[])
    })
}

#[cfg(test)]
mod tests {
    use semdiff_lang_api::LanguagePlugin;
    use semdiff_lang_api::testing::{entities, ids, syntax, tokens};

    use super::Dockerfile;

    const CART: &str = "\
# syntax=docker/dockerfile:1

# The version of Go.
ARG GO_VERSION=1.24
ARG REGION=eu OWNER

# Builds the cart.
FROM --platform=$BUILDPLATFORM golang:${GO_VERSION}-alpine AS build
ARG TARGETOS
ENV CGO_ENABLED=0
RUN go build \\
    # Smaller.
    -ldflags=-s \\
    -o /cart .
# RUN go test ./...

# The image to ship.
FROM ghcr.io/shop/alpine:3.20
COPY --from=build /cart /bin/cart
CMD [\"cart\"]
# The end.
";

    /// (id without the path, text) of each entity.
    fn found(source: &str) -> Vec<(String, &str)> {
        entities(&Dockerfile, "Dockerfile", source)
            .into_iter()
            .map(|entity| {
                (
                    entity.id.trim_start_matches("Dockerfile::").to_owned(),
                    &source[entity.span.start_byte..entity.span.end_byte],
                )
            })
            .collect()
    }

    #[test]
    fn stages_are_entities() {
        assert_eq!(
            ids(&entities(&Dockerfile, "Dockerfile", CART)),
            [
                "Dockerfile::stage::build",
                "Dockerfile::stage::ghcr.io/shop/alpine",
            ]
        );
    }

    #[test]
    fn a_stage_takes_the_comment_above_and_ends_with_its_last_instruction() {
        let found = found(CART);
        assert!(found[0].1.starts_with("# Builds the cart.\nFROM"));
        assert!(found[0].1.ends_with("-o /cart ."));
        assert!(found[1].1.starts_with("# The image to ship.\nFROM"));
        assert!(found[1].1.ends_with("CMD [\"cart\"]"));
    }

    #[test]
    fn the_hash_of_a_stage_covers_its_instructions_but_not_its_name() {
        let hashes = |source: &str| -> Vec<_> {
            entities(&Dockerfile, "Dockerfile", source)
                .iter()
                .map(|entity| entity.computed_hash().expect("hash").to_owned())
                .collect()
        };
        let pair = hashes("FROM a AS b\nRUN c\nFROM a AS d\nRUN e\n");
        assert_ne!(pair[0], pair[1]);
        let pair = hashes("FROM a AS b\nRUN c\n\n# Again.\nFROM a AS d\nRUN c\n");
        assert_eq!(pair[0], pair[1]);
    }

    #[test]
    fn a_stage_splits_into_instructions() {
        let stage = &entities(&Dockerfile, "Dockerfile", CART)[0];
        let body = Dockerfile
            .declaration_body(
                &syntax(&Dockerfile, CART),
                &(stage.span.start_byte..stage.span.end_byte),
            )
            .expect("body");
        assert!(CART[..body.head_end].ends_with("AS build"));
        let starts: Vec<_> = body
            .statements
            .iter()
            .map(|(range, _)| &CART[range.clone()][..5])
            .collect();
        assert_eq!(starts, ["ARG T", "ENV C", "RUN g"]);
    }

    #[test]
    fn a_line_of_a_command_can_start_with_a_bracket() {
        let root_kinds = |source: &str| -> Vec<_> {
            let syntax = syntax(&Dockerfile, source);
            assert!(!syntax.root().has_error(), "{source}");
            syntax
                .nodes()
                .filter(|node| matches!(node.kind(), "shell_command" | "json_string_array"))
                .map(|node| node.text().to_owned())
                .collect()
        };
        assert_eq!(
            root_kinds("FROM a\nRUN b; \\\n  # c\n\n  [ \"$d\" = e ] && \\\n  [ -f g ]\n"),
            ["b; \\\n  # c\n\n  [ \"$d\" = e ] && \\\n  [ -f g ]"]
        );
        let array = "FROM a\nRUN --network=none \\\n  [\"b\", \"c\"]\n";
        assert_eq!(root_kinds(array), ["[\"b\", \"c\"]"]);
        assert!(
            syntax(&Dockerfile, array)
                .nodes()
                .any(|node| node.kind() == "json_string_array")
        );
    }

    #[test]
    fn breaking_a_line_between_words_is_layout() {
        assert_eq!(
            tokens(&Dockerfile, "FROM a\nRUN b c && d\nENV E=1 F=2\n"),
            tokens(
                &Dockerfile,
                "FROM a\nRUN b \\\n  c && \\\n    d\nENV E=1 \\\n    F=2\n"
            )
        );
        assert_ne!(
            tokens(&Dockerfile, "FROM a\nRUN b c\n"),
            tokens(&Dockerfile, "FROM a\nRUN b\\\nc\n")
        );
    }

    #[test]
    fn indentation_counts_in_a_heredoc_unless_it_strips_tabs() {
        let heredocs = |first: &str, second: &str, indent: &str| {
            tokens(
                &Dockerfile,
                &format!(
                    "FROM a\nCOPY {first}X {second}Y /b/\nc:\n{indent}d\nX\ne:\n{indent}f\nY\n"
                ),
            )
        };
        assert_ne!(heredocs("<<", "<<", ""), heredocs("<<", "<<", "\t"));
        assert_ne!(heredocs("<<-", "<<", ""), heredocs("<<-", "<<", "\t"));
        assert_eq!(heredocs("<<-", "<<-", ""), heredocs("<<-", "<<-", "\t"));
    }

    #[test]
    fn all_text_is_in_a_token() {
        let source = "\
ARG A=\"b $C\"
FROM --platform=$D e:5000/f/${G}:h-$I@sha256:0a AS j-$K
MAINTAINER Shop <shop@example.com>
LABEL l.m='n' \"o\"=p
ENV Q r s
RUN --mount=type=cache,target=/t --network=none u \"v\" $W ${X:-y}
ADD --chown=z:$A b* https://c.d/e /f/
EXPOSE 80/tcp 90-91 $G
USER h:i
WORKDIR /j/${K:-l}
VOLUME [\"/m\"]
STOPSIGNAL SIGTERM
HEALTHCHECK --interval=5s CMD n || exit 1
ONBUILD RUN o
SHELL [\"p\", \"-c\"]
HEALTHCHECK NONE
";
        let without_spaces = |text: &str| text.split_whitespace().collect::<String>();
        assert!(!syntax(&Dockerfile, source).root().has_error());
        assert_eq!(
            without_spaces(&tokens(&Dockerfile, source).concat()),
            without_spaces(source)
        );
    }
}
