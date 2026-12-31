//! TypeScript, TSX, JavaScript (JSX included) and Flow: one module, four
//! plugins that differ in grammar and extensions only.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::{LazyLock, OnceLock};

use serde::Deserialize;
use serde_json::Value;
use tree_sitter::{Language as Grammar, Query};

use semdiff_lang_api::extract::{Entity, Extractor, Found, Name};
use semdiff_lang_api::syntax::{Syntax, SyntaxNode as Node};
use semdiff_lang_api::{
    Body, Chain, ChainSyntax, Export, Field, FileIndex, GraphRules, Implements, Import, Language,
    LanguageGraph, LanguageInfo, LanguagePlugin, Locals, Manifest, Qualifier, References, Scoping,
    Slot, Start, Step, Visit, ancestors, chain, directory_of, dotted_path, is_async, is_braced,
    join, relative, returned_values, statements, unwrap_generic, walk_scoped,
};

pub static PLUGINS: &[&dyn LanguagePlugin] = &[&TYPESCRIPT, &TSX, &JAVASCRIPT, &FLOW];

static TYPESCRIPT_GRAMMAR: LazyLock<Grammar> =
    LazyLock::new(|| tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into());
static TYPESCRIPT_HIGHLIGHTS: LazyLock<Option<Query>> = LazyLock::new(|| {
    let source = format!(
        "{}\n{}",
        tree_sitter_javascript::HIGHLIGHT_QUERY,
        tree_sitter_typescript::HIGHLIGHTS_QUERY
    );
    semdiff_lang_api::compile_query(&TYPESCRIPT_GRAMMAR, &source)
});

static TYPESCRIPT: Script = Script {
    info: script_info("typescript", "TypeScript", &["ts", "mts", "cts"]),
    grammar: &TYPESCRIPT_GRAMMAR,
    highlights: &TYPESCRIPT_HIGHLIGHTS,
};

static TSX_GRAMMAR: LazyLock<Grammar> =
    LazyLock::new(|| tree_sitter_typescript::LANGUAGE_TSX.into());
static TSX_HIGHLIGHTS: LazyLock<Option<Query>> = LazyLock::new(|| {
    let source = format!(
        "{}\n{}\n{}",
        tree_sitter_javascript::HIGHLIGHT_QUERY,
        tree_sitter_javascript::JSX_HIGHLIGHT_QUERY,
        tree_sitter_typescript::HIGHLIGHTS_QUERY
    );
    semdiff_lang_api::compile_query(&TSX_GRAMMAR, &source)
});

static TSX: Script = Script {
    info: script_info("tsx", "TSX", &["tsx"]),
    grammar: &TSX_GRAMMAR,
    highlights: &TSX_HIGHLIGHTS,
};

static JAVASCRIPT_GRAMMAR: LazyLock<Grammar> =
    LazyLock::new(|| tree_sitter_javascript::LANGUAGE.into());
static JAVASCRIPT_HIGHLIGHTS: LazyLock<Option<Query>> = LazyLock::new(|| {
    let source = format!(
        "{}\n{}",
        tree_sitter_javascript::HIGHLIGHT_QUERY,
        tree_sitter_javascript::JSX_HIGHLIGHT_QUERY
    );
    semdiff_lang_api::compile_query(&JAVASCRIPT_GRAMMAR, &source)
});

static JAVASCRIPT: Script = Script {
    info: LanguageInfo {
        interpreters: &["node"],
        ..script_info("javascript", "JavaScript", &["js", "jsx", "mjs", "cjs"])
    },
    grammar: &JAVASCRIPT_GRAMMAR,
    highlights: &JAVASCRIPT_HIGHLIGHTS,
};

/// JavaScript with Flow types, which the JavaScript grammar reads as errors
/// (and recovers from slowly). TSX reads the common subset of the types, and
/// the JSX that Flow code (React's) is full of; a TypeScript-only parse
/// would make every JSX element an error.
static FLOW: Script = Script {
    // Chosen by `dialect`, never by extension.
    info: script_info("flow", "Flow", &[]),
    grammar: &TSX_GRAMMAR,
    highlights: &TSX_HIGHLIGHTS,
};

struct Script {
    info: LanguageInfo,
    grammar: &'static LazyLock<Grammar>,
    highlights: &'static LazyLock<Option<Query>>,
}

/// Whether a comment before the file's first code (after any BOM and `#!`
/// line) holds a `@flow` pragma, which is where Flow looks for it: the
/// rest of the file is never read.
fn has_flow_pragma(source: &str) -> bool {
    let source = source.trim_start_matches('\u{feff}');
    let mut rest = match source.strip_prefix("#!") {
        Some(shebang) => shebang.split_once('\n').map_or("", |(_, rest)| rest),
        None => source,
    };
    loop {
        rest = rest.trim_start();
        let (comment, after) = if let Some(block) = rest.strip_prefix("/*") {
            block.split_once("*/").unwrap_or((block, ""))
        } else if let Some(line) = rest.strip_prefix("//") {
            line.split_once('\n').unwrap_or((line, ""))
        } else {
            return false;
        };
        if comment
            .split(|character: char| character.is_whitespace() || character == '*')
            .any(|word| word == "@flow")
        {
            return true;
        }
        rest = after;
    }
}

const fn script_info(
    name: &'static str,
    label: &'static str,
    extensions: &'static [&'static str],
) -> LanguageInfo {
    LanguageInfo {
        string_text_kinds: &["string_fragment"],
        statement_block_kinds: &["statement_block"],
        identifier_kinds: &[
            "identifier",
            "type_identifier",
            "shorthand_property_identifier",
            "shorthand_property_identifier_pattern",
        ],
        ..LanguageInfo::new(name, label, extensions)
    }
}

static RULES: GraphRules = GraphRules {
    owner_kinds: &["class", "interface", "enum", "variable"],
    scope_kinds: &["internal_module"],
    sees_outer_scopes: true,
    constructor_members: &["constructor"],
    lexical_super: true,
    // A variable that holds a function leaves the functions in it visible to
    // each other.
    member_only_kinds: Some(&["class", "interface", "enum"]),
    imports_submodules: false,
    star_exports_default: false,
    ..GraphRules::DEFAULT
};

impl LanguagePlugin for Script {
    fn info(&self) -> &LanguageInfo {
        &self.info
    }

    fn graph(&self) -> Option<&dyn LanguageGraph> {
        Some(self)
    }

    fn grammar(&self) -> &'static Grammar {
        self.grammar
    }

    fn highlights_query(&self) -> Option<&'static Query> {
        self.highlights.as_ref()
    }

    fn dialect(&self, source: &str) -> Option<Language> {
        (std::ptr::eq(self, &raw const JAVASCRIPT) && has_flow_pragma(source))
            .then_some(&FLOW as Language)
    }

    fn extract_entities(&self, path: &str, syntax: &Syntax) -> Option<Vec<Entity>> {
        let mut extractor = Extractor::code(path, syntax.source(), self.info().comments);
        let mut classifier = Classifier {
            implementations: HashMap::new(),
        };
        extractor.walk(syntax.root(), |node| classifier.classify(node));
        Some(extractor.finish())
    }

    fn breadcrumb_context(
        &self,
        syntax: &Syntax,
        entity: &Entity,
        parent_span: Option<&Range<usize>>,
    ) -> Vec<String> {
        let start = syntax
            .past_comments(entity.span.start_byte)
            .unwrap_or(entity.span.start_byte);
        let Some(node) = syntax.descendant_for_byte_range(start, entity.span.end_byte) else {
            return Vec::new();
        };
        let mut names = Vec::new();
        let mut in_call = false;
        let mut current = node.parent();
        while let Some(ancestor) = current {
            if let Some(stop) = parent_span
                && ancestor.start_byte() <= stop.start
                && ancestor.end_byte() >= stop.end
            {
                break;
            }
            match ancestor.kind() {
                "pair" => {
                    if let Some(name) = ancestor.child_by_field_name("key").and_then(object_key) {
                        names.push(name);
                    }
                }
                "call_expression" => {
                    if Classifier::test_call_of(ancestor).is_some() {
                        break;
                    }
                    if let Some(callee) = ancestor
                        .child_by_field_name("function")
                        .and_then(short_callee)
                    {
                        names.push(callee);
                        in_call = true;
                    }
                }
                _ => {}
            }
            current = ancestor.parent();
        }
        if !in_call {
            return Vec::new();
        }
        names.reverse();
        names
    }

    fn words(&self, node: Node) -> Option<Range<usize>> {
        match node.kind() {
            "jsx_text" => {
                let text = node.text();
                // The text takes in the line breaks and indentation around it,
                // which JSX ignores: reflowing an element must not change it.
                let start = node.start_byte();
                Some(match trim_jsx_text(text) {
                    Some(trimmed) => {
                        let skipped = trimmed.as_ptr() as usize - text.as_ptr() as usize;
                        start + skipped..start + skipped + trimmed.len()
                    }
                    None => start..start,
                })
            }
            "string_fragment" => is_jsx_attribute_string(node).then(|| node.byte_range()),
            _ => None,
        }
    }

    fn lists_members(&self, kind: &str) -> bool {
        kind == "object"
    }

    /// The object that initializes a variable or field is its body, which
    /// holds its methods like a class body; looking further would find a
    /// method's own body. `declare global { … }` holds its block in no field.
    fn own_body<'t>(&self, node: Node<'t>) -> Option<Node<'t>> {
        match node.kind() {
            "variable_declarator" | "public_field_definition" | "field_definition" => node
                .child_by_field_name("value")
                .filter(|value| value.kind() == "object"),
            "ambient_declaration" => node
                .named_children()
                .find(|child| child.kind() == "statement_block"),
            _ => node.child_by_field_name("body"),
        }
    }

    /// An object is split into its members only when it has methods, and a
    /// comma ends every member: else staging one member could leave two
    /// without a comma between them.
    fn is_delimited(&self, body: Node) -> bool {
        if body.kind() != "object" {
            return is_braced(body);
        }
        object_functions(body).next().is_some()
            && body
                .named_children()
                .filter(|member| member.kind() != "comment")
                .all(|member| {
                    member.next_sibling().is_some_and(|next| {
                        next.kind() == "," && next.start_byte() == member.end_byte()
                    })
                })
    }

    /// An object's members take the comma right behind them, as its methods'
    /// spans do: left in front of the next member, it would move with it.
    fn declaration_parts(&self, body: Node) -> Option<Body> {
        let opening = body.children().find(|child| child.kind() == "{")?;
        let mut statements = statements(body);
        if body.kind() == "object" {
            for (range, _) in &mut statements {
                if let Some(comma) = body
                    .children()
                    .find(|child| child.kind() == "," && child.start_byte() == range.end)
                {
                    range.end = comma.end_byte();
                }
            }
        }
        Some(Body {
            collection: None,
            head_end: opening.end_byte(),
            statements,
        })
    }

    fn unordered_members(&self, node: Node) -> Vec<usize> {
        let kinds: &[&str] = match node.kind() {
            "jsx_opening_element" | "jsx_self_closing_element" => &["jsx_attribute"],
            "object_pattern" => &[
                "shorthand_property_identifier_pattern",
                "pair_pattern",
                "object_assignment_pattern",
            ],
            "object" => &["pair", "shorthand_property_identifier"],
            "named_imports" => &["import_specifier"],
            "export_clause" => &["export_specifier"],
            _ => return Vec::new(),
        };
        let children: Vec<Node> = node.children().collect();
        // A spread overrides the entries before it.
        let spread = children
            .iter()
            .any(|child| matches!(child.kind(), "jsx_expression" | "spread_element"));
        let members: Vec<usize> = children
            .iter()
            .filter(|child| kinds.contains(&child.kind()))
            .map(|child| child.id())
            .collect();
        if spread || members.len() < 2 {
            Vec::new()
        } else {
            members
        }
    }
}

impl LanguageGraph for Script {
    fn rules(&self) -> &GraphRules {
        &RULES
    }

    fn references(&self, syntax: &Syntax) -> References {
        let mut found = References::default();
        walk_scoped(
            (syntax.root(), Slot::default()),
            &mut found,
            FUNCTIONS,
            &SCOPING,
            walk,
            |(function, _), locals| bound_names(function, locals),
            |function, _| returned_in(function),
        );
        default_uses(syntax, &mut found);
        found
    }

    /// A relative specifier, a bare one that the nearest `tsconfig.json`
    /// maps through `paths` or `baseUrl`, or else one that names a workspace
    /// package; any other package name is not in the tree. A `.js` specifier
    /// names the `.ts` source it is compiled from.
    fn resolve_module<'a>(
        &self,
        from: &str,
        module: &str,
        files: &FileIndex<'a>,
    ) -> Option<&'a str> {
        if module.starts_with('.') {
            return probe(&relative(directory_of(from), module)?, files);
        }
        path_map(from, files)
            .and_then(|map| alias_bases(map, module).find_map(|base| probe(&base, files)))
            .or_else(|| {
                let paths = package_paths(module, files, |package| {
                    let entries = package.entries.iter().cloned();
                    entries
                        .chain(["index".to_owned(), "src/index".to_owned()])
                        .collect()
                });
                paths?.iter().find_map(|base| probe(base, files))
            })
    }

    fn is_manifest_name(&self, name: &str) -> bool {
        name == "jsconfig.json"
            || name == "package.json"
            || (name.starts_with("tsconfig") && name.ends_with(".json"))
    }

    /// A config that does not parse is no config, so the one above applies.
    /// Its options are read when a file first needs them (`path_maps`).
    fn parse_manifest(&self, name: &str, text: &str) -> Option<Manifest> {
        if name == "package.json" {
            return read_package(text);
        }
        read_config(text)?;
        Some(Manifest {
            details: Some(Box::new(ConfigAliases::new())),
            ..Manifest::default()
        })
    }

    fn declares_only(&self, parent_kind: &str, _kind: &str, _text: &str) -> bool {
        parent_kind == "interface"
    }
}

/// The `PathMap`s that a `tsconfig.json` gives, each for the files below its
/// directory, computed on first use.
type ConfigAliases = OnceLock<Vec<(String, PathMap)>>;

/// The entry points of a `package.json`, as paths below its directory.
#[derive(Default)]
struct Package {
    /// `exports` by its keys as written (`.`, `./sub`, `./*`), with every
    /// condition's targets.
    exports: PathMap,
    /// `types`, `typings` and `main`, in that order.
    entries: Vec<String>,
}

/// What a `tsconfig.json` maps to tree paths (`*` kept in the targets).
#[derive(Default)]
struct PathMap {
    base_url: Option<String>,
    exact: HashMap<String, Vec<String>>,
    /// `(prefix, suffix, targets)`, longest prefix first, then longest key.
    wildcards: Vec<(String, String, Vec<String>)>,
}

/// The sources a compiled-output extension of a specifier may stand for.
const COMPILED_FROM: [(&str, &[&str]); 4] = [
    (".js", &["ts", "tsx", "d.ts"]),
    (".jsx", &["tsx"]),
    (".mjs", &["mts"]),
    (".cjs", &["cts"]),
];

/// The file that the tree path `base` names, with or without its extension.
fn probe<'a>(base: &str, files: &FileIndex<'a>) -> Option<&'a str> {
    if let Some(file) = files.get(base) {
        return Some(file);
    }
    let mut candidate = String::new();
    let mut find = |stem: &str, extension: &str| {
        candidate.clear();
        for part in [stem, ".", extension] {
            candidate.push_str(part);
        }
        files.get(&candidate)
    };
    let compiled_from = COMPILED_FROM
        .iter()
        .find_map(|(extension, sources)| Some((base.strip_suffix(extension)?, *sources)));
    compiled_from
        .into_iter()
        .flat_map(|(stem, sources)| sources.iter().map(move |source| (stem, *source)))
        .find_map(|(stem, extension)| find(stem, extension))
        .or_else(|| extensions().find_map(|extension| find(base, extension)))
        .or_else(|| {
            let index = join(base, "index");
            extensions().find_map(|extension| find(&index, extension))
        })
}

/// The options of a TypeScript or JavaScript config that map a bare
/// specifier to a file.
struct Config {
    base_url: Option<String>,
    /// Patterns with one `*` at most, each with its targets. `Some` when
    /// declared, even when empty, which overrides an inherited one.
    paths: Option<Vec<(String, Vec<String>)>>,
    /// Other configs of the tree, as written (a path, or one in a workspace
    /// package), later entries overriding.
    extends: Vec<String>,
    /// The configs a solution-style root hands its files to, as written.
    references: Vec<String>,
}

/// What the config `text` declares.
fn read_config(text: &str) -> Option<Config> {
    let config: Value = serde_json::from_str(&strip_jsonc(text)).ok()?;
    let options = config.get("compilerOptions");
    let extends = match config.get("extends") {
        Some(Value::Array(values)) => values
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        Some(Value::String(path)) => vec![path.clone()],
        _ => Vec::new(),
    };
    Some(Config {
        base_url: options
            .and_then(|options| options.get("baseUrl")?.as_str())
            .map(str::to_owned),
        paths: options
            .and_then(|options| options.get("paths")?.as_object())
            .map(|object| {
                object
                    .iter()
                    .map(|(pattern, targets)| {
                        let targets = targets.as_array().into_iter().flatten();
                        let targets =
                            targets.filter_map(|target| target.as_str().map(str::to_owned));
                        (pattern.clone(), targets.collect())
                    })
                    .collect()
            }),
        extends,
        references: config
            .get("references")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|reference| reference.get("path")?.as_str().map(str::to_owned))
            .collect(),
    })
}

/// The config at the tree path `path`, whatever its name, with the path it
/// is at: like tsc, the path as written, or with `.json` added when there is
/// no such file and it has no `.json` extension.
fn config_at(files: &FileIndex, mut path: String) -> Option<(String, Config)> {
    let text = match files.text(&path) {
        Some(text) => text,
        None if !path.ends_with(".json") => {
            path.push_str(".json");
            files.text(&path)?
        }
        None => return None,
    };
    let config = read_config(&text)?;
    Some((path, config))
}

type PathPatterns = (String, Vec<(String, Vec<String>)>);

/// The `baseUrl` and `paths` of `config` at the tree path `path` and of what
/// it extends: the config's own options first, then the later `extends`
/// entries before the earlier ones; the first to declare an option wins, so a
/// config reached again (a cycle, a base two entries share) adds nothing.
/// `None` when none declares either.
fn config_options(
    files: &FileIndex,
    path: String,
    config: Config,
) -> Option<(Option<String>, Option<PathPatterns>)> {
    // `Some(None)`: declared outside the tree, which still overrides.
    let mut base_url = None;
    let mut paths = None;
    let mut reached = HashSet::new();
    let mut pending = vec![(path, config)];
    while let Some((path, config)) = pending.pop() {
        if !reached.insert(path.clone()) {
            continue;
        }
        let directory = directory_of(&path);
        if base_url.is_none() {
            base_url = config.base_url.map(|url| relative(directory, &url));
        }
        if paths.is_none() {
            paths = config
                .paths
                .map(|patterns| (directory.to_owned(), patterns));
        }
        // The stack pops last-first, so the later entry is visited first.
        pending.extend(config.extends.iter().filter_map(|extends| {
            if extends.starts_with('.') {
                config_at(files, relative(directory, extends)?)
            } else {
                package_paths(extends, files, |_| vec!["tsconfig.json".to_owned()])?
                    .into_iter()
                    .find_map(|path| config_at(files, path))
            }
        }));
    }
    match (base_url.flatten(), paths) {
        (None, None) => None,
        options => Some(options),
    }
}

/// The `PathMap`s of the config at the tree path `path`, each with the
/// directory whose files it serves. `paths` start at `baseUrl`, else at the
/// config that declares them. A config that declares neither hands its files
/// to the references that do.
fn path_maps(files: &FileIndex, path: &str) -> Vec<(String, PathMap)> {
    let build = |(base_url, paths): (Option<String>, Option<PathPatterns>)| {
        let mut map = match paths {
            Some((declared_in, patterns)) => {
                let start = base_url.as_deref().unwrap_or(&declared_in);
                pattern_map(patterns.into_iter().map(|(pattern, targets)| {
                    let targets = targets
                        .iter()
                        .filter_map(|target| relative(start, target))
                        .collect();
                    (pattern, targets)
                }))
            }
            None => PathMap::default(),
        };
        map.base_url = base_url;
        map
    };
    let Some((path, mut config)) = config_at(files, path.to_owned()) else {
        return Vec::new();
    };
    let references = std::mem::take(&mut config.references);
    let directory = directory_of(&path).to_owned();
    if let Some(options) = config_options(files, path, config) {
        return vec![(directory, build(options))];
    }
    references
        .iter()
        .filter_map(|reference| {
            let mut target = relative(&directory, reference)?;
            if !target.ends_with(".json") {
                target = join(&target, "tsconfig.json");
            }
            let (target, config) = config_at(files, target)?;
            let directory = directory_of(&target).to_owned();
            Some((directory, build(config_options(files, target, config)?)))
        })
        .collect()
}

/// `patterns`, each with one `*` at most, with their targets.
fn pattern_map(patterns: impl IntoIterator<Item = (String, Vec<String>)>) -> PathMap {
    let mut map = PathMap::default();
    for (pattern, targets) in patterns {
        match pattern.split_once('*') {
            Some((prefix, suffix)) => {
                map.wildcards
                    .push((prefix.to_owned(), suffix.to_owned(), targets));
            }
            None => {
                map.exact.insert(pattern, targets);
            }
        }
    }
    // Node's order: the longer prefix, then the longer key.
    map.wildcards
        .sort_by_key(|(prefix, suffix, _)| std::cmp::Reverse((prefix.len(), suffix.len())));
    map
}

/// The aliases that apply to `from`: those of the nearest `tsconfig.json` or
/// `jsconfig.json` above it, or of the first of its references whose directory
/// holds `from`.
fn path_map<'f>(from: &'f str, files: &'f FileIndex) -> Option<&'f PathMap> {
    let (directory, name, manifest) = ["jsconfig.json", "tsconfig.json"]
        .into_iter()
        .filter_map(|name| {
            let (directory, manifest) = files.manifest(from, name)?;
            Some((directory, name, manifest))
        })
        .max_by_key(|(directory, ..)| directory.len())?;
    let maps = manifest
        .details_as::<ConfigAliases>()?
        .get_or_init(|| path_maps(files, &join(directory, name)));
    maps.iter()
        .find(|(held, _)| ancestors(directory_of(from)).any(|ancestor| ancestor == held))
        .map(|(_, map)| map)
}

/// The targets of the pattern of `map` that `key` matches, every `*`
/// replaced (Node's rule; tsc rejects a second `*`): the exact one, else the
/// first wildcard one. `None` when none matches.
fn matched_targets<'m>(
    map: &'m PathMap,
    key: &'m str,
) -> Option<impl ExactSizeIterator<Item = String> + 'm> {
    let (targets, captured) = match map.exact.get(key) {
        Some(targets) => (targets, ""),
        None => map.wildcards.iter().find_map(|(prefix, suffix, targets)| {
            let captured = key
                .strip_prefix(prefix.as_str())?
                .strip_suffix(suffix.as_str())
                .filter(|captured| !captured.is_empty())?;
            Some((targets, captured))
        })?,
    };
    Some(
        targets
            .iter()
            .map(move |target| target.replace('*', captured)),
    )
}

/// The tree paths a bare `module` may name: the targets of the `paths`
/// pattern it matches (`matched_targets`), then `baseUrl`.
fn alias_bases<'m>(map: &'m PathMap, module: &'m str) -> impl Iterator<Item = String> + 'm {
    matched_targets(map, module).into_iter().flatten().chain(
        map.base_url
            .as_deref()
            .into_iter()
            .filter_map(move |url| relative(url, module)),
    )
}

/// The tree paths that the bare specifier `module` may name in a workspace
/// package, best first: the targets of the `exports` key it matches, then
/// `defaults` for the package itself, else the path below it; each followed
/// by its source when it is build output (`built_source`). The fallbacks
/// also serve a path `exports` leaves out, as resolution without `exports`
/// does, but not one whose key has no targets (`null`): that one is hidden
/// on purpose.
fn package_paths(
    module: &str,
    files: &FileIndex,
    defaults: fn(&Package) -> Vec<String>,
) -> Option<Vec<String>> {
    let scoped = usize::from(module.starts_with('@'));
    let (name, subpath) = match module.match_indices('/').nth(scoped) {
        Some((slash, _)) => (module.get(..slash)?, module.get(slash + 1..)?),
        None => (module, ""),
    };
    let (directory, manifest) = files.declaring_manifest("package.json", name)?;
    let package = manifest.details_as::<Package>()?;
    let (key, below) = if subpath.is_empty() {
        (".".to_owned(), defaults(package))
    } else {
        (format!("./{subpath}"), vec![subpath.to_owned()])
    };
    let exported = matched_targets(&package.exports, &key);
    if exported.as_ref().is_some_and(|targets| targets.len() == 0) {
        return None;
    }
    Some(
        exported
            .into_iter()
            .flatten()
            .chain(below)
            .flat_map(|path| {
                let sources = built_sources(&path);
                std::iter::once(path).chain(sources)
            })
            .filter_map(|path| relative(directory, &path))
            .collect(),
    )
}

/// The paths below `src/` that `path`, below its package, may be compiled
/// from when it is in a directory a build writes to, without the compiled
/// extension so that `probe` tries every source one: `dist/x.mjs` is
/// `src/x`. A build may nest its output (`lib/esm/x.js`, `dist/src/x.js`),
/// so each tail of the path below the build directory counts, longest
/// first.
fn built_sources(path: &str) -> Vec<String> {
    let Some((top, rest)) = path.trim_start_matches("./").split_once('/') else {
        return Vec::new();
    };
    if !matches!(top, "dist" | "lib" | "build" | "out") {
        return Vec::new();
    }
    let stem = [".d.ts", ".d.mts", ".d.cts", ".js", ".mjs", ".cjs", ".jsx"]
        .iter()
        .find_map(|extension| rest.strip_suffix(extension))
        .unwrap_or(rest);
    let tails = std::iter::once(0).chain(stem.match_indices('/').map(|(slash, _)| slash + 1));
    tails
        .filter_map(|start| Some(join("src", stem.get(start..)?)))
        .collect()
}

/// The manifest of a `package.json` that has a `name`. Every condition's
/// `exports` targets count, as which conditions a build sets is not known.
fn read_package(text: &str) -> Option<Manifest> {
    #[derive(Deserialize)]
    struct PackageJson {
        name: String,
        exports: Option<Value>,
        types: Option<Value>,
        typings: Option<Value>,
        main: Option<Value>,
    }
    fn push_targets(value: &Value, targets: &mut Vec<String>) {
        match value {
            Value::String(target) => targets.push(target.clone()),
            Value::Array(values) => values.iter().for_each(|value| push_targets(value, targets)),
            // `default` matches every build, so it comes last, as Node
            // requires; the others are in no particular order.
            Value::Object(conditions) => conditions
                .iter()
                .filter(|(condition, _)| *condition != "default")
                .map(|(_, value)| value)
                .chain(conditions.get("default"))
                .for_each(|value| push_targets(value, targets)),
            _ => {}
        }
    }
    let package: PackageJson = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    let exports = package.exports.as_ref().map(|exports| {
        // Without subpath keys, `exports` is what the package itself exports.
        match exports
            .as_object()
            .filter(|map| map.keys().any(|key| key.starts_with('.')))
        {
            Some(subpaths) => subpaths
                .iter()
                .map(|(key, value)| (key.as_str(), value))
                .collect(),
            None => vec![(".", exports)],
        }
    });
    let exports = exports.into_iter().flatten().map(|(key, value)| {
        let mut targets = Vec::new();
        push_targets(value, &mut targets);
        (key.to_owned(), targets)
    });
    let entries = [package.types, package.typings, package.main]
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.as_str().map(str::to_owned))
        .collect();
    Some(Manifest {
        name: package.name,
        details: Some(Box::new(Package {
            exports: pattern_map(exports),
            entries,
        })),
        ..Manifest::default()
    })
}

/// `text` as JSON: comments and trailing commas left out.
fn strip_jsonc(text: &str) -> String {
    let mut stripped = String::with_capacity(text.len());
    let mut characters = text.trim_start_matches('\u{feff}').chars().peekable();
    let mut in_string = false;
    while let Some(character) = characters.next() {
        if in_string {
            stripped.push(character);
            match character {
                '\\' => stripped.extend(characters.next()),
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match character {
            '"' => {
                in_string = true;
                stripped.push(character);
            }
            '/' if characters.peek() == Some(&'/') => {
                while characters.next_if(|next| *next != '\n').is_some() {}
            }
            '/' if characters.peek() == Some(&'*') => {
                characters.next();
                while let Some(next) = characters.next() {
                    if next == '*' && characters.next_if_eq(&'/').is_some() {
                        break;
                    }
                }
                stripped.push(' ');
            }
            '}' | ']' => {
                stripped.truncate(stripped.trim_end().len());
                if stripped.ends_with(',') {
                    stripped.pop();
                }
                stripped.push(character);
            }
            _ => stripped.push(character),
        }
    }
    stripped
}

/// The extensions of a module file, TypeScript first.
fn extensions() -> impl Iterator<Item = &'static str> {
    [&TYPESCRIPT, &TSX]
        .into_iter()
        .flat_map(|plugin| plugin.info.extensions.iter().copied())
        .chain(["d.ts"])
        .chain(JAVASCRIPT.info.extensions.iter().copied())
}

const BODY_KINDS: &[&str] = &[
    "class_body",
    "interface_body",
    "enum_body",
    "statement_block",
];

const FUNCTION_VALUES: &[&str] = &[
    "arrow_function",
    "function_expression",
    "generator_function",
];

fn is_function_or_class(kind: &str) -> bool {
    FUNCTION_VALUES.contains(&kind) || kind == "class"
}

const DECLARED_FUNCTIONS: &[&str] = &[
    "function_declaration",
    "generator_function_declaration",
    "method_definition",
];

/// What ends a function's reach over its declarations.
const SCOPES: &[&str] = &[
    "class_declaration",
    "abstract_class_declaration",
    "interface_declaration",
    "enum_declaration",
    "internal_module",
    "module",
];

struct Classifier<'s> {
    /// Per scope node, the names of the functions it implements: an overload
    /// signature of one of them is no entity of its own.
    implementations: HashMap<usize, HashSet<&'s str>>,
}

impl<'s> Classifier<'s> {
    /// An entity, its members (of a class, interface, enum, namespace or
    /// function body) and the functions of its initializer included. A local
    /// variable of a function is none, and an `export` or `declare` keyword in
    /// front of a declaration is part of its span but not of its hash.
    fn classify(&mut self, node: Node<'s>) -> Option<Found<'s>> {
        let kind = match node.kind() {
            "call_expression" => return Self::test_call(node),
            "export_specifier" => return Self::re_export(node),
            "pair" => return Self::object_function(node),
            "assignment_expression" => return Self::commonjs_function(node),
            "variable_declarator" => {
                let declaration = node
                    .parent()
                    .filter(|parent| has_several_declarators(*parent))?;
                return Self::variable(declaration, node, None);
            }
            "lexical_declaration" | "variable_declaration" | "using_declaration" => {
                let mut declarators = node
                    .named_children()
                    .filter(|child| child.kind() == "variable_declarator");
                let declarator = declarators
                    .next()
                    .filter(|_| declarators.next().is_none())?;
                return Self::variable(node, declarator, keywords_start(node));
            }
            "export_statement" => {
                return Some(Found::new("export", first_identifier(node)?, &[]));
            }
            "function_signature" if self.is_overload(node) => return None,
            "function_declaration" | "generator_function_declaration" | "function_signature" => {
                "function"
            }
            "class_declaration" | "abstract_class_declaration" => "class",
            "interface_declaration" => "interface",
            "type_alias_declaration" => "type",
            "enum_declaration" => "enum",
            "internal_module" => "internal_module",
            "module" => "module",
            "ambient_declaration" => {
                let global = node.children().find(|child| child.kind() == "global")?;
                return Some(Found::new("module", global, BODY_KINDS));
            }
            "method_signature" | "property_signature" if !declares_type(node) => return None,
            "method_signature" | "abstract_method_signature" | "method_definition" => {
                method_kind(node)
            }
            "public_field_definition" | "field_definition" => "field",
            "property_signature" => "property",
            _ => return None,
        };
        let name = node
            .child_by_field_name("name")
            .or_else(|| node.child_by_field_name("property"))?;
        let mut found = Found::new(kind, name, BODY_KINDS);
        found.start = overloads_start(node).or_else(|| keywords_start(node));
        found.is_static = matches!(
            node.kind(),
            "method_definition"
                | "public_field_definition"
                | "field_definition"
                | "method_signature"
                | "abstract_method_signature"
        ) && node
            .children()
            .take_while(|child| child.start_byte() < name.start_byte())
            .any(|child| child.kind() == "static");
        if kind == "field" {
            found.nested = initializer_nodes(node);
        }
        Some(found)
    }

    /// A variable, or the function a `const` binds. Each of several
    /// declarators is an entity of its own and spans the declarator only.
    fn variable<'t>(
        declaration: Node<'t>,
        declarator: Node<'t>,
        start: Option<usize>,
    ) -> Option<Found<'t>> {
        let kind = declaration_kind(declaration, declarator);
        if kind != "function" && Self::is_local(declaration) {
            return None;
        }
        Some(Found {
            start,
            nested: initializer_nodes(declarator),
            ..Found::new(kind, declarator.child_by_field_name("name")?, &[])
        })
    }

    /// `exports.a = () => {}`, `module.exports = function () {}`: a function
    /// or class the module offers; the default export is named `default`. In
    /// a chain (`exports.a = exports.b = () => {}`) the innermost export names
    /// it.
    fn commonjs_function(assignment: Node<'_>) -> Option<Found<'_>> {
        let export = module_level_export(assignment)?;
        let value = assigned_value(assignment)?;
        let kind = match value.kind() {
            kind if FUNCTION_VALUES.contains(&kind) => "function",
            "class" => "class",
            _ => return None,
        };
        if inner_export_name(assignment).is_some() {
            return None;
        }
        let name = match export {
            CommonJsExport::Property(property) => Name::Node(property),
            CommonJsExport::Default(target) => Name::Composed {
                text: "default".to_owned(),
                excluded: vec![target],
            },
        };
        let (start, end) = statement_span(assignment).unzip();
        Some(Found {
            nested: value_contents(value),
            start,
            end,
            ..Found::new(kind, name, &[])
        })
    }

    /// `key: () => {}` in an object that initializes a variable or a field.
    fn object_function(pair: Node<'_>) -> Option<Found<'_>> {
        let value = function_value(pair)?;
        let key = pair.child_by_field_name("key")?;
        let name = object_key(key)?;
        let object = pair.parent().filter(|parent| parent.kind() == "object")?;
        let owner = object.parent()?;
        let assigned = owner
            .child_by_field_name("value")
            .or_else(|| owner.child_by_field_name("right"));
        if assigned?.id() != object.id() {
            return None;
        }
        let initializes = match owner.kind() {
            "assignment_expression" => std::iter::successors(Some(owner), |inner| {
                inner
                    .parent()
                    .filter(|outer| outer.kind() == "assignment_expression")
            })
            .any(|assignment| module_level_export(assignment).is_some()),
            "variable_declarator" => owner.parent().is_some_and(|declaration| {
                has_several_declarators(declaration) || !Self::is_local(declaration)
            }),
            "public_field_definition" | "field_definition" => true,
            _ => false,
        };
        initializes.then(|| Found {
            nested: value_contents(value),
            ..Found::new(
                "method",
                Name::Composed {
                    text: name,
                    excluded: vec![key],
                },
                &[],
            )
        })
    }

    /// `export { a as b } from "x"`: the entity is the specifier, named by
    /// what it is exported as.
    fn re_export(specifier: Node<'_>) -> Option<Found<'_>> {
        let statement = specifier
            .parent()
            .and_then(Node::parent)
            .filter(|statement| statement.kind() == "export_statement")?;
        let source = statement.child_by_field_name("source")?;
        if unquoted(source).is_empty() {
            return None;
        }
        let (original, local) = specifier_names(specifier)?;
        let local = specifier_text(local);
        (!local.is_empty()).then(|| {
            Found::new(
                "export",
                Name::Composed {
                    text: local.to_owned(),
                    excluded: vec![original],
                },
                &[],
            )
        })
    }

    /// `describe("x", () => {})`, `it`, `test` and the hooks. A suite's
    /// callback body nests under it; the other calls are leaves.
    fn test_call(call: Node<'_>) -> Option<Found<'_>> {
        let test = Self::test_call_of(call)?;
        let callback = test
            .container
            .then(|| test_callback(test.arguments))
            .flatten();
        let mut found = Found::new(
            test.kind,
            Name::Composed {
                text: test.name,
                excluded: first_identifier(call).into_iter().collect(),
            },
            &[],
        );
        if let Some(body) = callback.and_then(|callback| callback.child_by_field_name("body")) {
            found.nested = body.named_children().collect();
        }
        (found.start, found.end) = statement_span(call).unzip();
        Some(found)
    }

    fn test_call_of(call: Node<'_>) -> Option<TestCall<'_>> {
        let function = call.child_by_field_name("function")?;
        let callee = match function.kind() {
            "identifier" => function.text(),
            "member_expression" => {
                let object = function.child_by_field_name("object")?;
                if object.kind() != "identifier"
                    || function.child_by_field_name("property").is_none()
                {
                    return None;
                }
                object.text()
            }
            _ => return None,
        };
        let (kind, container) = match callee {
            "describe" => ("test_suite", true),
            "test" | "it" => ("test", false),
            "beforeEach" | "afterEach" | "beforeAll" | "afterAll" => ("test_hook", false),
            _ => return None,
        };
        let arguments = call
            .named_children()
            .find(|child| child.kind() == "arguments")?;
        let first = arguments.named_children().next()?;
        let name = match first.kind() {
            "string" | "template_string" => unquoted(first).to_owned(),
            _ if kind == "test_hook" => callee.to_owned(),
            _ => return None,
        };
        Some(TestCall {
            kind,
            name,
            container,
            arguments,
        })
    }

    /// An overload signature has an implementation of the same name among its
    /// siblings (or those of its `export` statement).
    fn is_overload(&mut self, signature: Node<'s>) -> bool {
        let Some(name) = signature.child_by_field_name("name") else {
            return false;
        };
        let anchor = signature
            .parent()
            .filter(|parent| parent.kind() == "export_statement")
            .unwrap_or(signature);
        let Some(scope) = anchor.parent() else {
            return false;
        };
        let name = name.text();
        self.implementations
            .entry(scope.id())
            .or_insert_with(|| {
                scope
                    .named_children()
                    .filter_map(|sibling| {
                        let declaration = match sibling.kind() {
                            "export_statement" => sibling.child_by_field_name("declaration")?,
                            _ => sibling,
                        };
                        let name = declaration.child_by_field_name("name")?;
                        (declaration.kind() == "function_declaration").then(|| name.text())
                    })
                    .collect()
            })
            .contains(name)
    }

    /// Whether `declaration` sits in a function, where its variables are
    /// locals. The nearest enclosing function, class or namespace decides
    /// (a class body or namespace ends the function's reach, a suite's
    /// callback does not begin it).
    fn is_local(declaration: Node) -> bool {
        std::iter::successors(declaration.parent(), |node| node.parent())
            .find(|ancestor| {
                let kind = ancestor.kind();
                SCOPES.contains(&kind)
                    || DECLARED_FUNCTIONS.contains(&kind)
                    || FUNCTION_VALUES.contains(&kind) && !Self::is_suite_callback(*ancestor)
            })
            .is_some_and(|ancestor| !SCOPES.contains(&ancestor.kind()))
    }

    fn is_suite_callback(function: Node) -> bool {
        let Some(arguments) = function
            .parent()
            .filter(|parent| parent.kind() == "arguments")
        else {
            return false;
        };
        arguments
            .parent()
            .and_then(Self::test_call_of)
            .is_some_and(|test| {
                test.container
                    && test_callback(arguments)
                        .is_some_and(|callback| callback.id() == function.id())
            })
    }
}

struct TestCall<'t> {
    kind: &'static str,
    name: String,
    container: bool,
    arguments: Node<'t>,
}

/// The second argument of a test call, when it is a function.
fn test_callback(arguments: Node) -> Option<Node> {
    arguments
        .named_children()
        .nth(1)
        .filter(|callback| FUNCTION_VALUES.contains(&callback.kind()))
}

/// The span of the statement `expression` makes on its own, `void` or `await`
/// in front, the outer links of an assignment chain and `;` after included,
/// so that no other entity owns those bytes.
fn statement_span(expression: Node) -> Option<(usize, usize)> {
    let statement = std::iter::successors(expression.parent(), |node| node.parent())
        .find(|ancestor| {
            !(matches!(
                ancestor.kind(),
                "await_expression" | "assignment_expression"
            ) || ancestor.kind() == "unary_expression"
                && ancestor
                    .child_by_field_name("operator")
                    .is_some_and(|operator| operator.kind() == "void"))
        })
        .filter(|ancestor| ancestor.kind() == "expression_statement")?;
    Some((statement.start_byte(), statement.end_byte()))
}

/// Whether a member signature belongs to an interface or a type alias, not
/// to an object type written inline in code (a type argument in a function
/// body), whose members are no entities: the statement holding them is.
fn declares_type(member: Node) -> bool {
    std::iter::successors(member.parent(), |node| node.parent())
        .find(|ancestor| {
            matches!(
                ancestor.kind(),
                "interface_declaration"
                    | "type_alias_declaration"
                    | "statement_block"
                    | "class_body"
                    | "program"
            )
        })
        .is_some_and(|ancestor| {
            matches!(
                ancestor.kind(),
                "interface_declaration" | "type_alias_declaration"
            )
        })
}

/// The start of the overload signatures right before a function's
/// implementation: they are no entities of their own but part of its span, so
/// that staging the function stages them.
fn overloads_start(implementation: Node) -> Option<usize> {
    if !matches!(
        implementation.kind(),
        "function_declaration" | "generator_function_declaration"
    ) {
        return None;
    }
    let name = implementation.child_by_field_name("name")?.text();
    let anchor = implementation
        .parent()
        .filter(|parent| parent.kind() == "export_statement")
        .unwrap_or(implementation);
    std::iter::successors(anchor.prev_named_sibling(), |sibling| {
        sibling.prev_named_sibling()
    })
    .take_while(|sibling| {
        let signature = match sibling.kind() {
            "export_statement" => sibling.child_by_field_name("declaration"),
            _ => Some(*sibling),
        };
        signature
            .filter(|signature| signature.kind() == "function_signature")
            .and_then(|signature| signature.child_by_field_name("name"))
            .is_some_and(|other| other.text() == name)
    })
    .last()
    .map(Node::start_byte)
}

/// The start of the `export` and `declare` keywords around a declaration,
/// which are part of the span.
fn keywords_start(node: Node) -> Option<usize> {
    std::iter::successors(node.parent(), |parent| parent.parent())
        .take_while(|parent| matches!(parent.kind(), "export_statement" | "ambient_declaration"))
        .last()
        .map(Node::start_byte)
}

fn method_kind(method: Node) -> &'static str {
    let Some(name) = method.child_by_field_name("name") else {
        return "method";
    };
    let mut kind = "method";
    for child in method.children() {
        if child.start_byte() >= name.start_byte() {
            break;
        }
        match child.kind() {
            "get" => kind = "getter",
            "set" => kind = "setter",
            _ => {}
        }
    }
    kind
}

fn has_several_declarators(declaration: Node) -> bool {
    matches!(
        declaration.kind(),
        "lexical_declaration" | "variable_declaration" | "using_declaration"
    ) && declaration
        .named_children()
        .filter(|child| child.kind() == "variable_declarator")
        .nth(1)
        .is_some()
}

/// A `const` bound to a function is a function.
fn declaration_kind(declaration: Node, declarator: Node) -> &'static str {
    let is_const = declaration.kind() == "lexical_declaration"
        && declaration
            .child_by_field_name("kind")
            .is_some_and(|keyword| keyword.kind() == "const");
    let is_function = declarator
        .child_by_field_name("value")
        .is_some_and(|value| FUNCTION_VALUES.contains(&value.kind()));
    if is_const && is_function {
        "function"
    } else {
        "variable"
    }
}

fn function_value(pair: Node) -> Option<Node> {
    pair.child_by_field_name("value")
        .filter(|value| FUNCTION_VALUES.contains(&value.kind()))
}

/// What of a function or class value holds entities: a function's body only,
/// as for a declared function, so the object types of its parameters and
/// return type declare none.
fn value_contents(value: Node) -> Vec<Node> {
    let contents = if FUNCTION_VALUES.contains(&value.kind()) {
        value.child_by_field_name("body")
    } else {
        Some(value)
    };
    contents.into_iter().collect()
}

/// What of a variable's or field's initializer holds entities: a function or
/// class, or the methods and function-valued pairs of an object.
fn initializer_nodes(owner: Node) -> Vec<Node> {
    owner
        .child_by_field_name("value")
        .map_or_else(Vec::new, |value| match value.kind() {
            "object" => object_functions(value).collect(),
            kind if is_function_or_class(kind) => value_contents(value),
            _ => Vec::new(),
        })
}

/// The methods and function-valued pairs of `object`.
fn object_functions(object: Node) -> impl Iterator<Item = Node> {
    object
        .named_children()
        .filter(|member| member.kind() == "method_definition" || function_value(*member).is_some())
}

fn first_identifier(node: Node) -> Option<Node> {
    node.named_children()
        .find(|child| matches!(child.kind(), "identifier" | "type_identifier"))
}

/// The text of `attr="…"` and `attr={"…"}`: compared by word like prose,
/// unlike other strings.
fn is_jsx_attribute_string(node: Node) -> bool {
    let Some(container) = node.parent().and_then(Node::parent) else {
        return false;
    };
    match container.kind() {
        "jsx_attribute" => true,
        "jsx_expression" => container
            .parent()
            .is_some_and(|attribute| attribute.kind() == "jsx_attribute"),
        _ => false,
    }
}

/// `text` without the whitespace at either end that holds a line break;
/// `None` when nothing else is left.
fn trim_jsx_text(text: &str) -> Option<&str> {
    let trim_if_broken =
        |edge: &str, trimmed: &str| -> bool { edge.len() != trimmed.len() && edge.contains('\n') };
    let without_start = text.trim_start();
    let leading = text
        .get(..text.len() - without_start.len())
        .unwrap_or_default();
    let without_end = text.trim_end();
    let trailing = text.get(without_end.len()..).unwrap_or_default();
    if without_start.is_empty() {
        return (!leading.contains('\n')).then_some(text);
    }
    let start = if trim_if_broken(leading, without_start) {
        leading.len()
    } else {
        0
    };
    let end = if trim_if_broken(trailing, without_end) {
        without_end.len()
    } else {
        text.len()
    };
    text.get(start..end)
}

const FUNCTIONS: &[&str] = &[
    "function_declaration",
    "generator_function_declaration",
    "function_expression",
    "generator_function",
    "arrow_function",
    "method_definition",
    "function_signature",
    "method_signature",
    "abstract_method_signature",
];

const SCOPING: Scoping = Scoping {
    within: &[
        "formal_parameters",
        "required_parameter",
        "optional_parameter",
        "object_pattern",
        "array_pattern",
        "pair_pattern",
        "rest_pattern",
        "assignment_pattern",
        "object_assignment_pattern",
        "variable_declarator",
        "lexical_declaration",
        "variable_declaration",
    ],
    blocks: &["statement_block", "switch_case", "switch_default"],
    parts: &[
        ("for_in_statement", "body"),
        ("for_statement", "body"),
        ("catch_clause", "body"),
    ],
    closed: &[],
};

const CLASSES: &[&str] = &["class_declaration", "abstract_class_declaration", "class"];

/// The nodes that join the names of a path, whose last name is `property`.
const PATHS: &[&str] = &["member_expression", "nested_identifier"];

/// `const run = require("m"); run()` and `new run()` use what `m` exports as
/// its default; `run.f()` stays a lookup of `f`. Made once every import is
/// known, as a call may come before the `require` it names.
fn default_uses(syntax: &Syntax, found: &mut References) {
    let modules: HashSet<&str> = found
        .imports
        .iter()
        .filter(|import| import.member.is_none())
        .filter_map(|import| import.local.as_deref())
        .collect();
    if modules.is_empty() {
        return;
    }
    let mut uses = Vec::new();
    for node in syntax.nodes() {
        let callee = match node.kind() {
            "call_expression" => node.child_by_field_name("function"),
            "new_expression" => node.child_by_field_name("constructor"),
            _ => None,
        };
        if let Some(callee) = callee.filter(|callee| callee.kind() == "identifier") {
            let name = callee.text();
            if modules.contains(name) {
                uses.push((callee.start_byte(), name.to_owned()));
            }
        }
    }
    for (offset, name) in uses {
        found.push(offset, "default", Qualifier::named(name));
    }
}

fn walk<'s>(
    (node, slot): Visit<'s, Slot<'s>>,
    found: &mut References,
    children: &mut Vec<Visit<'s, Slot<'s>>>,
) {
    match node.kind() {
        "import_statement" => {
            imports(node, found);
            return;
        }
        // The alias is no entity, so what it names is used by the one around
        // it, and its own name is no use.
        "import_alias" => {
            if let (Some(name), Some(path)) = (node.named_child(0), node.named_child(1)) {
                let bound = Export::Bound {
                    name: name.text().to_owned(),
                    path: path
                        .text()
                        .strip_prefix("globalThis.")
                        .unwrap_or(path.text())
                        .to_owned(),
                };
                found.exports.push((node.start_byte(), bound));
                let (named, qualifier) = match path.child_by_field_name("property") {
                    Some(property) => (
                        property,
                        path.child_by_field_name("object")
                            .filter(|object| object.text() != "globalThis")
                            .and_then(member_qualifier),
                    ),
                    None => (path, None),
                };
                found.push(
                    named.start_byte(),
                    named.text(),
                    qualifier.unwrap_or(Qualifier::None),
                );
            }
            return;
        }
        // What an export clause names is an export, not a use.
        "export_clause" | "jsx_closing_element" => return,
        "export_statement" => exports(node, found),
        "assignment_expression" => commonjs_exports(node, found),
        "variable_declarator" => {
            dynamic_imports(node, found);
            if is_module_level(node)
                && let (Some(name), Some(declared)) =
                    (node.child_by_field_name("name"), declared_type(node))
            {
                found.value_types.push((name.start_byte(), declared));
            }
        }
        "identifier" | "type_identifier" | "shorthand_property_identifier" => {
            if is_use(node, slot) {
                found.push(node.start_byte(), node.text(), Qualifier::None);
            }
        }
        "member_expression" => {
            if let (Some(object), Some(property)) = (
                node.child_by_field_name("object"),
                node.child_by_field_name("property"),
            ) && !is_imported_member(node)
                && let Some(qualifier) = member_qualifier(object)
            {
                found.push(property.start_byte(), property.text(), qualifier);
            }
        }
        // `super(..)` calls the constructor the class inherits.
        "call_expression" => {
            if let Some(function) = node
                .child_by_field_name("function")
                .filter(|function| CHAIN.supers.contains(&function.kind()))
            {
                found.push(
                    function.start_byte(),
                    "constructor",
                    Qualifier::Chain(Chain::from(Start::Super(None))),
                );
            }
        }
        "nested_type_identifier" => {
            if let (Some(module), Some(name)) = (
                node.child_by_field_name("module"),
                node.child_by_field_name("name"),
            ) && let Some(path) = dotted_path(module, PATHS, "property")
            {
                let qualifier = Qualifier::named(path);
                found.push(name.start_byte(), name.text(), qualifier);
                let slot = Slot {
                    parent: "nested_type_identifier",
                    field: Some("module"),
                };
                children.push((module, slot));
            }
            return;
        }
        _ => {}
    }
    if CLASSES.contains(&node.kind()) {
        for (name, declared) in class_fields(node) {
            found.fields.push(Field {
                offset: node.start_byte(),
                name: Some(name),
                declared,
            });
        }
    }
    if CLASSES.contains(&node.kind()) || node.kind() == "interface_declaration" {
        for (supertype, inherits) in supertypes(node) {
            found.implements.push(Implements {
                offset: node.start_byte(),
                supertype,
                inherits,
            });
        }
    }
    if FUNCTIONS.contains(&node.kind())
        && let Some(name) = function_name(node)
    {
        let declared = node
            .child_by_field_name("return_type")
            .and_then(returned_type);
        if is_async(node) || declared.as_ref().is_some_and(|(_, promised)| *promised) {
            found.promised.push(name.start_byte());
        }
        if let Some((returned, _)) = declared {
            found.returns.push((name.start_byte(), returned));
        }
    }
    // A loop that declares nothing assigns to a variable that exists.
    let parent = if node.kind() == "for_in_statement" && node.child_by_field_name("kind").is_none()
    {
        "for_assignment"
    } else {
        node.kind()
    };
    children.extend(node.named_children().map(|child| {
        let slot = Slot {
            parent,
            field: child.field_name(),
        };
        (child, slot)
    }));
}

/// `require("m").a` as the value of a declarator that imports it: the
/// declarator binds the member, as `import { a }` does, and uses nothing.
fn is_imported_member(member: Node) -> bool {
    member
        .parent()
        .filter(|parent| parent.kind() == "variable_declarator")
        .is_some_and(|declarator| {
            declarator.child_by_field_name("value") == Some(member)
                && declared_import(declarator).is_some()
        })
}

fn is_use(node: Node, slot: Slot) -> bool {
    let fills =
        |parents: &[&str], field| parents.contains(&slot.parent) && slot.field == Some(field);
    match node.kind() {
        "identifier" => {
            // `<div />` is an element of the platform, `<Card />` a use of
            // `Card`.
            let intrinsic = fills(&["jsx_opening_element", "jsx_self_closing_element"], "name")
                && !node.text().starts_with(char::is_uppercase);
            !intrinsic && !binds(slot)
        }
        "type_identifier" => {
            let declares = fills(CLASSES, "name")
                || fills(
                    &[
                        "interface_declaration",
                        "type_alias_declaration",
                        "type_parameter",
                    ],
                    "name",
                );
            !declares
        }
        _ => true,
    }
}

/// Whether a name in `slot` is bound there: a parameter, a variable or a
/// declaration.
fn binds(slot: Slot) -> bool {
    matches!(
        (slot.parent, slot.field),
        (
            "variable_declarator"
                | "function_declaration"
                | "generator_function_declaration"
                | "function_expression"
                | "generator_function"
                | "function_signature"
                | "enum_declaration"
                | "internal_module"
                | "module",
            Some("name")
        ) | ("required_parameter" | "optional_parameter", Some("pattern"))
            | ("arrow_function" | "catch_clause", Some("parameter"))
            | (
                "for_in_statement" | "assignment_pattern" | "object_assignment_pattern",
                Some("left")
            )
            | ("pair_pattern", Some("value"))
            | ("array_pattern" | "rest_pattern" | "formal_parameters", _)
    )
}

/// How `object.name` reaches `name`: through `this` or `super`, through a
/// field whose type the class declares, or through a path of names.
fn member_qualifier(object: Node) -> Option<Qualifier> {
    dotted_path(object, PATHS, "property")
        .map(Qualifier::named)
        .or_else(|| chain(object, &CHAIN).map(Qualifier::Chain))
}

const CHAIN: ChainSyntax = ChainSyntax {
    own: &["this"],
    own_names: &[],
    supers: &["super"],
    super_calls: &[],
    names: &["identifier"],
    members: &[("member_expression", "object", "property")],
    calls: &["call_expression"],
    paths: &[],
    separator: "",
    through: &["parenthesized_expression", "non_null_expression"],
    awaits: &["await_expression"],
    elements: &["subscript_expression"],
    constructions: &["new_expression"],
    passing: &[],
    loads: Some(module_value),
};

/// What a function without a declared return type returns: its `return`s, or
/// the expression of an arrow function.
fn returned_in(function: Node) -> Option<(usize, Vec<(usize, Chain)>)> {
    if function.child_by_field_name("return_type").is_some() {
        return None;
    }
    let name = function_name(function)?;
    let is_async = is_async(function);
    // An async function's promise settles to what a returned promise
    // settles to, never to the promise.
    let value = |value: Node| {
        let returned = chain(value, &CHAIN)?;
        Some(if is_async {
            returned.then(Step::Awaited)
        } else {
            returned
        })
    };
    match function.child_by_field_name("body") {
        Some(body) if function.kind() == "arrow_function" && body.kind() != "statement_block" => {
            let expression = value(body)?;
            Some((name.start_byte(), vec![(body.start_byte(), expression)]))
        }
        _ => returned_values(function, name, FUNCTIONS, value),
    }
}

/// The name of a function: its own, or that of the variable it is the value
/// of.
fn function_name(function: Node) -> Option<Node> {
    function.child_by_field_name("name").or_else(|| {
        let declarator = function
            .parent()
            .filter(|parent| parent.kind() == "variable_declarator")?;
        declarator.child_by_field_name("name")
    })
}

/// The type a function declares it returns, without its `Promise`, and
/// whether it was one.
fn returned_type(annotation: Node) -> Option<(String, bool)> {
    let declared = annotation.named_child(0)?;
    match unwrap_generic(declared, &["Promise"], "name", "type_arguments") {
        Some(inner) => Some((type_path(inner)?, true)),
        None => Some((type_path(declared)?, false)),
    }
}

/// Whether the declaration `declarator` is made in the file, not in a
/// function or a class.
fn is_module_level(declarator: Node) -> bool {
    let Some(declaration) = declarator.parent() else {
        return false;
    };
    let statement = declaration
        .parent()
        .filter(|parent| parent.kind() == "export_statement")
        .unwrap_or(declaration);
    is_program_statement(statement)
        || statement
            .parent()
            .and_then(Node::parent)
            .is_some_and(|around| matches!(around.kind(), "internal_module" | "module"))
}

fn is_program_statement(statement: Node) -> bool {
    statement
        .parent()
        .is_some_and(|parent| parent.kind() == "program")
}

/// The class a type annotation names, leaving out type arguments and, of a
/// union, `null` and `undefined`.
fn type_path(node: Node) -> Option<String> {
    match node.kind() {
        "type_annotation" | "parenthesized_type" => type_path(node.named_child(0)?),
        "type_identifier" | "nested_type_identifier" => Some(node.text().to_owned()),
        "generic_type" => type_path(node.child_by_field_name("name")?),
        "array_type" => Some(format!("{}[]", type_path(node.named_child(0)?)?)),
        "union_type" => match union_members(node).as_slice() {
            [only] => type_path(*only),
            _ => None,
        },
        _ => None,
    }
}

/// The members of a union, nested unions flattened, but for the absent ones.
/// A loop over the nested unions, as a union of many members nests one union
/// per member, deeper than a thread's stack has room to recurse.
fn union_members(union: Node) -> Vec<Node> {
    let mut members = Vec::new();
    let mut pending = vec![union];
    while let Some(node) = pending.pop() {
        if node.kind() == "union_type" {
            let start = pending.len();
            pending.extend(node.named_children());
            pending[start..].reverse();
        } else if !matches!(node.text(), "null" | "undefined") {
            members.push(node);
        }
    }
    members
}

/// The type of a name that a declaration annotates or builds with `new C()`.
fn declared_type(declaration: Node) -> Option<String> {
    declaration
        .child_by_field_name("type")
        .and_then(type_path)
        .or_else(|| {
            let value = declaration
                .child_by_field_name("value")
                .filter(|value| value.kind() == "new_expression")?;
            let constructor = value.child_by_field_name("constructor")?;
            dotted_path(constructor, PATHS, "property")
        })
}

/// The type of a local: declared, built with `new`, or what a call or a chain
/// of properties gives.
fn local_type(declaration: Node) -> Option<Chain> {
    declared_type(declaration)
        .map(Chain::typed)
        .or_else(|| chain(declaration.child_by_field_name("value")?, &CHAIN))
}

/// The types a class or an interface extends or implements, as paths, and
/// whether it extends them.
fn supertypes(declaration: Node) -> Vec<(String, bool)> {
    let mut found = Vec::new();
    for child in declaration.children() {
        let clauses: Vec<Node> = match child.kind() {
            "class_heritage" => child.named_children().collect(),
            "extends_type_clause" => vec![child],
            _ => continue,
        };
        for clause in clauses {
            // JavaScript's heritage is `extends` and an expression.
            let inner: Vec<Node> = if matches!(
                clause.kind(),
                "extends_clause" | "implements_clause" | "extends_type_clause"
            ) {
                clause.named_children().collect()
            } else {
                vec![clause]
            };
            let inherits = clause.kind() != "implements_clause";
            for named in inner {
                let path = type_path(named).or_else(|| {
                    matches!(named.kind(), "identifier" | "member_expression")
                        .then(|| named.text().to_owned())
                });
                found.extend(path.map(|path| (path, inherits)));
            }
        }
    }
    found
}

/// The fields a class declares with a type: field definitions and
/// constructor parameter properties.
fn class_fields(class: Node) -> HashMap<String, String> {
    let mut fields = HashMap::new();
    let Some(body) = class.child_by_field_name("body") else {
        return fields;
    };
    let mut declare = |declaration: Node, name: Option<Node>| {
        if let (Some(name), Some(declared)) = (name, declared_type(declaration)) {
            fields.insert(name.text().to_owned(), declared);
        }
    };
    for member in body.named_children() {
        match member.kind() {
            "public_field_definition" => declare(member, member.child_by_field_name("name")),
            "method_definition"
                if member
                    .child_by_field_name("name")
                    .is_some_and(|name| name.text() == "constructor") =>
            {
                for parameter in parameter_properties(member) {
                    declare(parameter, parameter.child_by_field_name("pattern"));
                }
            }
            _ => {}
        }
    }
    fields
}

/// The parameters of a constructor that are also fields.
fn parameter_properties(constructor: Node) -> Vec<Node> {
    let Some(parameters) = constructor.child_by_field_name("parameters") else {
        return Vec::new();
    };
    parameters
        .named_children()
        .filter(|parameter| {
            parameter
                .children()
                .any(|child| matches!(child.kind(), "accessibility_modifier" | "readonly"))
        })
        .collect()
}

/// The names a pattern binds; only a plain name takes a type.
fn bind_pattern<'s>(pattern: Node<'s>, locals: &mut Locals<'s>, declared: Option<Chain>) {
    match pattern.kind() {
        "identifier" | "shorthand_property_identifier_pattern" => {
            locals.bind(pattern, declared, 0);
        }
        "assignment_pattern" | "object_assignment_pattern" => {
            bind_field(pattern, "left", locals, declared);
        }
        "pair_pattern" => bind_field(pattern, "value", locals, None),
        "object_pattern" | "array_pattern" | "rest_pattern" => {
            for child in pattern.named_children() {
                bind_pattern(child, locals, None);
            }
        }
        _ => {}
    }
}

fn bind_field<'s>(node: Node<'s>, field: &str, locals: &mut Locals<'s>, declared: Option<Chain>) {
    if let Some(pattern) = node.child_by_field_name(field) {
        bind_pattern(pattern, locals, declared);
    }
}

/// Names a function binds, not those of the functions in it: parameters,
/// variables, catch parameters and loop variables. A name that `require` or
/// `import()` brings in is an import, not a local.
fn bound_names<'s>(function: Node<'s>, locals: &mut Locals<'s>) {
    for node in function.named_descendants_without(|node| FUNCTIONS.contains(&node.kind())) {
        bind_names(node, locals);
    }
}

/// The names `node` itself binds, of those `bound_names` lists.
fn bind_names<'s>(node: Node<'s>, locals: &mut Locals<'s>) {
    match node.kind() {
        "required_parameter" | "optional_parameter" => {
            bind_field(node, "pattern", locals, local_type(node));
        }
        // A variable holding a function is an entity of its own, found as one.
        "variable_declarator" if function_value(node).is_none() => {
            match declared_import(node) {
                None => bind_field(node, "name", locals, local_type(node)),
                // What an import does not take from the module is a local.
                Some((pattern, _, _)) if pattern.kind() == "object_pattern" => {
                    for entry in pattern
                        .named_children()
                        .filter(|entry| destructured_import(*entry).is_none())
                    {
                        bind_pattern(entry, locals, None);
                    }
                }
                Some((pattern, _, _)) if pattern.kind() == "array_pattern" => {
                    bind_pattern(pattern, locals, None);
                }
                Some(_) => {}
            }
        }
        "arrow_function" | "catch_clause" => bind_field(node, "parameter", locals, None),
        "for_in_statement" if node.child_by_field_name("kind").is_some() => {
            // `for (const c of xs)`: `c` is an element of `xs`.
            let element = node
                .child_by_field_name("operator")
                .filter(|operator| operator.text() == "of")
                .and_then(|_| chain(node.child_by_field_name("right")?, &CHAIN))
                .map(|array| array.then(Step::Element));
            bind_field(node, "left", locals, element);
        }
        "formal_parameters" => {
            for parameter in node.named_children().filter(|parameter| {
                !matches!(
                    parameter.kind(),
                    "required_parameter" | "optional_parameter"
                )
            }) {
                bind_pattern(parameter, locals, None);
            }
        }
        _ => {}
    }
}

fn unquoted(node: Node<'_>) -> &str {
    node.text().trim_matches(['\'', '"', '`'])
}

fn import_of(local: Node, module: &str, member: Option<&str>) -> Import {
    Import {
        local: Some(local.text().to_owned()),
        module: module.to_owned(),
        member: member.map(str::to_owned),
        within: None,
    }
}

/// The imported and the local name of an import or export specifier.
fn specifier_names(specifier: Node) -> Option<(Node, Node)> {
    let name = specifier.child_by_field_name("name")?;
    Some((name, specifier.child_by_field_name("alias").unwrap_or(name)))
}

fn specifier_text(name: Node<'_>) -> &str {
    let text = name.text().trim();
    text.strip_prefix("type ").unwrap_or(text)
}

/// `import x`, `import { a as b }`, `import * as ns` and
/// `import x = require()`. A side-effect import binds nothing.
fn imports(statement: Node, found: &mut References) {
    for clause in statement.named_children() {
        match clause.kind() {
            "import_require_clause" => {
                if let (Some(local), Some(module)) =
                    (clause.named_child(0), clause.child_by_field_name("source"))
                {
                    let import = import_of(local, unquoted(module), None);
                    found.imports.push(import);
                }
            }
            "import_clause" => {
                if let Some(module) = statement.child_by_field_name("source") {
                    clause_imports(clause, unquoted(module), found);
                }
            }
            _ => {}
        }
    }
}

fn clause_imports(clause: Node, module: &str, found: &mut References) {
    for part in clause.named_children() {
        match part.kind() {
            "identifier" => found.imports.push(import_of(part, module, Some("default"))),
            "namespace_import" => {
                if let Some(local) = part.named_child(0) {
                    found.imports.push(import_of(local, module, None));
                }
            }
            "named_imports" => {
                for specifier in part.named_children() {
                    if let Some((name, local)) = specifier_names(specifier) {
                        let member = Some(specifier_text(name));
                        found.imports.push(import_of(local, module, member));
                    }
                }
            }
            _ => {}
        }
    }
}

/// The module `require("m")` or `await import("m")` loads, or that the
/// promise of `import("m")` settles to.
fn loaded_module(value: Node<'_>) -> Option<&str> {
    imported_module(value).or_else(|| module_value(value))
}

/// The module that `require("m")` or `await import("m")` is, for a member of
/// it: one of `import("m")` alone is the promise's.
fn module_value(value: Node<'_>) -> Option<&str> {
    if value.kind() == "await_expression" {
        imported_module(value.named_child(0)?)
    } else {
        required_module(value)
    }
}

/// The module the promise of `import("m")` settles to.
fn imported_module(call: Node<'_>) -> Option<&str> {
    (call.child_by_field_name("function")?.kind() == "import")
        .then(|| module_argument(call))
        .flatten()
}

/// The module `require("m")` loads. Decided by spelling: a file that
/// defines its own `require` is taken to load modules with it too.
fn required_module(call: Node<'_>) -> Option<&str> {
    let function = call.child_by_field_name("function")?;
    if function.text() != "require" {
        return None;
    }
    module_argument(call)
}

/// The module a call names as its first argument, a string.
fn module_argument(call: Node<'_>) -> Option<&str> {
    let argument = call
        .child_by_field_name("arguments")?
        .named_child(0)
        .filter(|argument| argument.kind() == "string")?;
    Some(unquoted(argument))
}

/// The module `require("m")` loads, or the module and member of
/// `require("m").a` or `(await import("m")).a`.
fn loaded_member(value: Node<'_>) -> Option<(&str, Option<&str>)> {
    if let Some(module) = loaded_module(value) {
        return Some((module, None));
    }
    let mut object = value
        .child_by_field_name("object")
        .filter(|_| value.kind() == "member_expression")?;
    while object.kind() == "parenthesized_expression" {
        object = object.named_child(0)?;
    }
    let property = value.child_by_field_name("property")?;
    Some((module_value(object)?, Some(property.text())))
}

/// The name a declarator binds to a loaded module or member, with the module
/// and member; none for a pattern of a member, which destructures what the
/// member holds.
fn declared_import(declarator: Node<'_>) -> Option<(Node<'_>, &str, Option<&str>)> {
    let name = declarator.child_by_field_name("name")?;
    let (module, member) = loaded_member(declarator.child_by_field_name("value")?)?;
    (name.kind() == "identifier" || member.is_none()).then_some((name, module, member))
}

/// `const x = require("m")`, `const x = require("m").a` and
/// `const { a, b: c } = await import("m")`. Made in a function, the import
/// holds in that function only.
fn dynamic_imports(declarator: Node, found: &mut References) {
    let Some((name, module, taken)) = declared_import(declarator) else {
        return;
    };
    let within = std::iter::successors(declarator.parent(), |node| node.parent())
        .find(|ancestor| FUNCTIONS.contains(&ancestor.kind()))
        .map(Node::byte_range);
    let mut import = |local: Node, member: Option<&str>| {
        found.imports.push(Import {
            within: within.clone(),
            ..import_of(local, module, member)
        });
    };
    if name.kind() == "identifier" {
        return import(name, taken);
    }
    if name.kind() == "object_pattern" {
        for (local, key) in name.named_children().filter_map(destructured_import) {
            import(local, Some(key.text()));
        }
    }
}

/// The local name and the key of the member it takes, of an entry of an
/// object pattern bound to a loaded module: `a`, `b: c`, `d = x`, `e: f = x`.
/// `None` for an entry that destructures further or gathers the rest: its
/// names are locals.
fn destructured_import(entry: Node<'_>) -> Option<(Node<'_>, Node<'_>)> {
    match entry.kind() {
        "shorthand_property_identifier_pattern" => Some((entry, entry)),
        "object_assignment_pattern" => {
            let left = entry
                .child_by_field_name("left")
                .filter(|left| left.kind() == "shorthand_property_identifier_pattern")?;
            Some((left, left))
        }
        "pair_pattern" => {
            let value = entry.child_by_field_name("value")?;
            let local = if value.kind() == "assignment_pattern" {
                value.child_by_field_name("left")?
            } else {
                value
            };
            let key = entry.child_by_field_name("key")?;
            (local.kind() == "identifier").then_some((local, key))
        }
        _ => None,
    }
}

/// `export { a as b }` and `export * as ns`, with or without `from`,
/// `export * from` and `export default`.
fn exports(statement: Node, found: &mut References) {
    let mut offer = |export| found.exports.push((statement.start_byte(), export));
    let module = statement.child_by_field_name("source").map(unquoted);
    let mut names = false;
    let mut is_default = false;
    for child in statement.children() {
        match child.kind() {
            "default" => is_default = true,
            "export_clause" => {
                names = true;
                for specifier in child.named_children() {
                    let Some((name, local)) = specifier_names(specifier) else {
                        continue;
                    };
                    offer(Export::Alias {
                        name: specifier_text(local).to_owned(),
                        module: module.map(str::to_owned),
                        member: Some(specifier_text(name).to_owned()),
                        offset: module.map(|_| specifier.start_byte()),
                    });
                }
            }
            "namespace_export" => {
                names = true;
                if let (Some(module), Some(local)) = (module, child.named_child(0)) {
                    offer(Export::Alias {
                        name: local.text().to_owned(),
                        module: Some(module.to_owned()),
                        member: None,
                        offset: None,
                    });
                }
            }
            _ => {}
        }
    }
    if is_default
        && let Some(target) = statement
            .child_by_field_name("value")
            .filter(|value| value.kind() == "identifier")
            .or_else(|| {
                statement
                    .child_by_field_name("declaration")?
                    .child_by_field_name("name")
            })
    {
        offer(Export::Alias {
            name: "default".to_owned(),
            module: None,
            member: Some(target.text().to_owned()),
            offset: None,
        });
    }
    if let (Some(module), false) = (module, names) {
        offer(Export::All {
            module: module.to_owned(),
        });
    }
}

fn short_callee(node: Node) -> Option<String> {
    match node.kind() {
        "identifier" => Some(node.text().to_owned()),
        "member_expression" => {
            if is_simple_member(node) {
                Some(node.text().to_owned())
            } else {
                node.child_by_field_name("property")
                    .map(|property| property.text().to_owned())
            }
        }
        _ => None,
    }
}

fn is_simple_member(node: Node) -> bool {
    match node.kind() {
        "identifier" | "this" | "super" => true,
        "member_expression" => node
            .child_by_field_name("object")
            .is_some_and(is_simple_member),
        _ => false,
    }
}

fn object_key(key: Node) -> Option<String> {
    let text = key.text().trim();
    if text.is_empty() || text.starts_with('[') {
        return None;
    }
    // Trimmed one quote kind at a time: `'"a"'` keeps its double quotes.
    let name = match key.kind() {
        "string" | "template_string" => text.trim_matches('"').trim_matches('\'').trim_matches('`'),
        _ => text,
    };
    let interpolated = key.kind() == "template_string" && name.contains("${");
    (!name.is_empty() && !interpolated).then(|| name.to_owned())
}

/// What a CommonJS assignment offers.
enum CommonJsExport<'t> {
    /// `module.exports = x`, with the `module.exports` node.
    Default(Node<'t>),
    /// `exports.a = x` and `module.exports.a = x`, with the `a` node.
    Property(Node<'t>),
}

impl<'t> CommonJsExport<'t> {
    /// The name it offers, `default` for the module itself.
    fn name(&self) -> &'t str {
        match self {
            Self::Property(property) => property.text(),
            Self::Default(_) => "default",
        }
    }
}

/// What the assignment offers when it is a statement of the module, alone or
/// chained (`exports = module.exports = x`), and not of a function.
fn module_level_export(assignment: Node<'_>) -> Option<CommonJsExport<'_>> {
    let target = assignment.child_by_field_name("left")?;
    let export = if target.text() == "module.exports" {
        CommonJsExport::Default(target)
    } else {
        let object = target.child_by_field_name("object")?;
        matches!(object.text(), "exports" | "module.exports").then_some(())?;
        CommonJsExport::Property(target.child_by_field_name("property")?)
    };
    let statement = std::iter::successors(assignment.parent(), |node| node.parent())
        .find(|ancestor| ancestor.kind() != "assignment_expression")?;
    (statement.kind() == "expression_statement" && is_program_statement(statement))
        .then_some(export)
}

/// The assignments of a chain `a = b = x`, from `assignment` inward.
fn assignment_chain(assignment: Node) -> impl Iterator<Item = Node> {
    std::iter::successors(Some(assignment), |outer| {
        outer
            .child_by_field_name("right")
            .filter(|inner| inner.kind() == "assignment_expression")
    })
}

/// What a chain of assignments finally assigns: `x` of `a = b = x`.
fn assigned_value(assignment: Node) -> Option<Node> {
    assignment_chain(assignment)
        .last()?
        .child_by_field_name("right")
}

/// The name the innermost export inside the chain from `assignment` offers
/// (`b` of `exports.a = exports.b = x`), which names an anonymous function
/// or class assigned at its end.
fn inner_export_name(assignment: Node<'_>) -> Option<&str> {
    assignment_chain(assignment)
        .skip(1)
        .filter_map(module_level_export)
        .last()
        .map(|export| export.name())
}

/// `module.exports = x`, `module.exports = { a, b: x }`, `exports.a = x` and
/// `module.exports.a = x`, alone or chained (`exports.a = exports.b = x`). An
/// identifier names a declaration or import of the file, `require("m")` a
/// module and `require("m").a` its member; `module.exports = require("m")`
/// offers all that `m` does.
fn commonjs_exports(assignment: Node, found: &mut References) {
    let Some(offered) = module_level_export(assignment) else {
        return;
    };
    let Some(value) = assigned_value(assignment) else {
        return;
    };
    let mut offer = |export| found.exports.push((assignment.start_byte(), export));
    if is_function_or_class(value.kind()) {
        if let Some(inner) = inner_export_name(assignment) {
            offer(Export::Own {
                name: offered.name().to_owned(),
                member: inner.to_owned(),
            });
        }
        return;
    }
    let alias = |name: &str, value: Node| {
        let (module, member) = match (value.kind(), loaded_member(value)) {
            ("identifier" | "shorthand_property_identifier", _) => (None, Some(value.text())),
            (_, Some((module, member))) => (Some(module), member),
            _ => return None,
        };
        Some(Export::Alias {
            name: name.to_owned(),
            module: module.map(str::to_owned),
            member: member.map(str::to_owned),
            offset: None,
        })
    };
    match offered {
        CommonJsExport::Property(property) => {
            alias(property.text(), value).into_iter().for_each(offer);
        }
        CommonJsExport::Default(_) if value.kind() == "object" => {
            for member in value.named_children() {
                match member.kind() {
                    "shorthand_property_identifier" => {
                        alias(member.text(), member)
                            .into_iter()
                            .for_each(&mut offer);
                    }
                    "pair" => {
                        if let (Some(key), Some(local)) = (
                            member.child_by_field_name("key"),
                            member.child_by_field_name("value"),
                        ) && let Some(name) = object_key(key)
                        {
                            alias(&name, local).into_iter().for_each(&mut offer);
                        }
                    }
                    _ => {}
                }
            }
        }
        CommonJsExport::Default(_) => {
            if let Some(module) = loaded_module(value) {
                offer(Export::All {
                    module: module.to_owned(),
                });
            } else {
                alias("default", value).into_iter().for_each(&mut offer);
                // `require("m").a` has no local name: the members are those
                // of what the module offers as `default`, the alias above.
                let local = match value.kind() {
                    "identifier" => Some(value.text()),
                    _ => loaded_member(value).is_some().then_some("default"),
                };
                if let Some(local) = local {
                    offer(Export::Members {
                        local: local.to_owned(),
                    });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use semdiff_lang_api::LanguageSet;
    use semdiff_lang_api::extract::Entity;
    use semdiff_lang_api::testing::{entities, ids};

    static LANGUAGES: LanguageSet = LanguageSet::new(&[super::PLUGINS], "");

    fn extract(path: &str, source: &str) -> Vec<Entity> {
        let language = LANGUAGES.for_file(path, source).expect("language");
        entities(language, path, source)
    }

    #[test]
    fn a_flow_pragma_is_read_from_the_comments_before_any_code() {
        use super::has_flow_pragma;
        for flow in [
            "/** @flow */\nconst a = 1;\n",
            "/**\n * Copyright\n *\n * @flow strict-local\n */\n",
            "#!/usr/bin/env node\n// @flow\n",
            "\n// Copyright\n// @flow\n\nconst a = 1;\n",
            "/* Copyright */\n/** @flow */\n",
            "\u{feff}// @flow\n",
            "/* @flow*/",
        ] {
            assert!(has_flow_pragma(flow), "{flow:?}");
        }
        for not_flow in [
            "const a = 1;\n// @flow\n",
            "// Copyright\n\nconst a = 1; // @flow\n",
            "/* @noflow */",
            "/* @flowtype */",
            "/* Contact: team@flow.io */",
            "/* see @flow-typed */",
            "'use strict';\n/* @flow */",
            "/* unterminated @flo",
        ] {
            assert!(!has_flow_pragma(not_flow), "{not_flow:?}");
        }
    }

    #[test]
    fn a_flow_file_is_parsed_as_flow() {
        let source = "// @flow\nfunction f(a: number): string {\n  return <b>{a}</b>;\n}\n";
        let language = LANGUAGES.for_file("f.js", source).expect("language");
        assert_eq!(language.info().name, "flow");
        assert_eq!(kinds(&extract("f.js", source)), ["function"]);
        let plain = LANGUAGES
            .for_file("f.js", "function f() {}\n")
            .expect("language");
        assert_eq!(plain.info().name, "javascript");
    }

    fn kinds(entities: &[Entity]) -> Vec<&str> {
        entities.iter().map(|entity| entity.kind.as_str()).collect()
    }

    fn text<'a>(source: &'a str, entity: &Entity) -> &'a str {
        &source[entity.span.start_byte..entity.span.end_byte]
    }

    fn hash(source: &str) -> Option<String> {
        extract("m.ts", source)[0]
            .computed_hash()
            .map(str::to_owned)
    }

    #[test]
    fn exports_span_the_keyword_but_hash_the_declaration() {
        let source = "export function f() {}\nexport default class C {}\nexport default function () {}\nexport { z };\n";
        let entities = extract("m.ts", source);
        assert_eq!(ids(&entities), ["m.ts::function::f", "m.ts::class::C"]);
        assert_eq!(text(source, &entities[0]), "export function f() {}");
        assert_eq!(text(source, &entities[1]), "export default class C {}");
        assert_eq!(hash("export function f() {}"), hash("function f() {}"));
    }

    #[test]
    fn a_default_exported_identifier_is_an_export_of_its_own() {
        let source = "const x = 1;\nexport default x;\nexport default x.y;\n";
        let entities = extract("m.ts", source);
        assert_eq!(ids(&entities), ["m.ts::variable::x", "m.ts::export::x"]);
        assert_eq!(text(source, &entities[1]), "export default x;");
    }

    #[test]
    fn re_exports_are_one_entity_per_specifier() {
        let source = "export { a as b, type T } from './m';\nexport * from './n';\nexport * as ns from './n';\nexport { local };\n";
        let entities = extract("m.ts", source);
        assert_eq!(ids(&entities), ["m.ts::export::b", "m.ts::export::T"]);
        assert_eq!(text(source, &entities[0]), "a as b");
        assert_eq!(
            hash("export { a as b } from 'x';"),
            hash("export { c as b } from 'x';")
        );
        assert_ne!(
            hash("export { a as b } from 'x';"),
            hash("export { a as c } from 'x';")
        );
    }

    #[test]
    fn const_functions_are_promoted_and_other_variables_stay() {
        let source = "const f = () => 1;\nlet g = () => 2;\nvar h = function () {};\nconst k = function* () {};\nconst { a } = o;\nconst n = 1;\n";
        let entities = extract("m.ts", source);
        assert_eq!(
            ids(&entities),
            [
                "m.ts::function::f",
                "m.ts::variable::g",
                "m.ts::variable::h",
                "m.ts::function::k",
                "m.ts::variable::{ a }",
                "m.ts::variable::n"
            ]
        );
        assert_eq!(
            kinds(&entities),
            [
                "function", "variable", "variable", "function", "variable", "variable"
            ]
        );
        assert_eq!(hash("const f = () => 1;"), hash("const g = () => 1;"));
    }

    #[test]
    fn each_declarator_of_a_multiple_declaration_is_an_entity() {
        let source = "export const a = 1, b = () => 2;\nvar v1 = 1, v2 = 2;\n";
        let entities = extract("m.ts", source);
        assert_eq!(
            ids(&entities),
            [
                "m.ts::variable::a",
                "m.ts::function::b",
                "m.ts::variable::v1",
                "m.ts::variable::v2"
            ]
        );
        assert_eq!(text(source, &entities[0]), "a = 1");
        assert_eq!(text(source, &entities[1]), "b = () => 2");
    }

    #[test]
    fn using_declarations_are_variables() {
        let source = "using res = open();\nawait using a = f(), b = g();\n";
        assert_eq!(
            ids(&extract("m.js", source)),
            [
                "m.js::variable::res",
                "m.js::variable::a",
                "m.js::variable::b"
            ]
        );
    }

    #[test]
    fn locals_are_not_entities_but_inner_declarations_are() {
        let source = "function outer() {\n  const x = 1;\n  let y = 2, z = { m: () => 1 };\n  function inner() {}\n  const w = () => 3;\n  var v = 1;\n  class K { static { const s = 1; } }\n}\nconst arrow = () => { const a = 1; function deep() {} };\n";
        assert_eq!(
            ids(&extract("m.ts", source)),
            [
                "m.ts::function::outer",
                "m.ts::function::outer::m",
                "m.ts::function::outer::inner",
                "m.ts::function::outer::w",
                "m.ts::function::outer::K",
                "m.ts::function::outer::K::s",
                "m.ts::function::arrow",
                "m.ts::function::arrow::deep"
            ]
        );
    }

    #[test]
    fn functions_in_an_object_literal_are_methods_of_its_variable() {
        let source = "const c = { run() {}, go: () => 1, o: 5, [k]: () => 1, 'q': function () {}, get z() { return 1 } };\nmodule.exports = { f() {}, g: () => 1 };\n";
        let entities = extract("m.js", source);
        assert_eq!(
            ids(&entities),
            [
                "m.js::variable::c",
                "m.js::variable::c::run",
                "m.js::variable::c::go",
                "m.js::variable::c::q",
                "m.js::variable::c::z",
                "m.js::method::f",
                "m.js::method::g"
            ]
        );
        assert_eq!(
            kinds(&entities),
            [
                "variable", "method", "method", "method", "getter", "method", "method"
            ]
        );
        assert_eq!(entities[0].parent, None);
        assert_eq!(entities[1].parent, Some(0));
        assert_eq!(text(source, &entities[2]), "go: () => 1");
    }

    #[test]
    fn commonjs_functions_are_entities_at_module_level_only() {
        let source = "function setup() { module.exports = { h: () => {} }; exports.i = () => {}; }\nexports = module.exports = function () {};\nexports.a = exports.b = () => {};\n";
        let entities = extract("m.js", source);
        assert_eq!(
            ids(&entities),
            [
                "m.js::function::setup",
                "m.js::function::default",
                "m.js::function::b"
            ]
        );
        assert_eq!(
            text(source, &entities[1]),
            "exports = module.exports = function () {};"
        );
        assert_eq!(
            text(source, &entities[2]),
            "exports.a = exports.b = () => {};"
        );
    }

    #[test]
    fn class_members_nest_under_the_class() {
        let source = "export default class C {\n  m() {}\n  get x() { return 1 }\n  set x(v) {}\n  static s = 1;\n  #p = 2;\n  h = () => { function n() {} };\n  constructor() {}\n}\n";
        let entities = extract("m.ts", source);
        assert_eq!(
            ids(&entities),
            [
                "m.ts::class::C",
                "m.ts::class::C::m",
                "m.ts::class::C::x",
                "m.ts::class::C::x.setter",
                "m.ts::class::C::s.static",
                "m.ts::class::C::#p",
                "m.ts::class::C::h",
                "m.ts::class::C::h::n",
                "m.ts::class::C::constructor"
            ]
        );
        assert_eq!(
            kinds(&entities),
            [
                "class", "method", "getter", "setter", "field", "field", "field", "function",
                "method"
            ]
        );
        assert_eq!(entities[7].parent, Some(6));
    }

    #[test]
    fn a_static_member_and_an_instance_member_of_one_name_differ() {
        let source =
            "class C { static x = 1; x = 2; static get y() { return 1 } get y() { return 2 } }\n";
        assert_eq!(
            ids(&extract("m.ts", source)),
            [
                "m.ts::class::C",
                "m.ts::class::C::x.static",
                "m.ts::class::C::x",
                "m.ts::class::C::y.static",
                "m.ts::class::C::y"
            ]
        );
    }

    #[test]
    fn accessor_signatures_in_interfaces_and_abstract_classes_carry_their_role() {
        let source = "interface I { get x(): number; set x(v: number); }\nabstract class A { abstract get y(): number; abstract set y(v: number); }\n";
        let entities = extract("m.ts", source);
        assert_eq!(
            ids(&entities),
            [
                "m.ts::interface::I",
                "m.ts::interface::I::x",
                "m.ts::interface::I::x.setter",
                "m.ts::class::A",
                "m.ts::class::A::y",
                "m.ts::class::A::y.setter"
            ]
        );
        assert_eq!(
            kinds(&entities),
            ["interface", "getter", "setter", "class", "getter", "setter"]
        );
    }

    #[test]
    fn javascript_class_fields_are_fields_like_typescripts() {
        let source = "class A { x = 1; #y = 2; z = () => { function n() {} }; m() {} }\n";
        let entities = extract("m.js", source);
        assert_eq!(
            ids(&entities),
            [
                "m.js::class::A",
                "m.js::class::A::x",
                "m.js::class::A::#y",
                "m.js::class::A::z",
                "m.js::class::A::z::n",
                "m.js::class::A::m"
            ]
        );
        assert_eq!(
            kinds(&entities),
            ["class", "field", "field", "field", "function", "method"]
        );
        assert_eq!(entities[4].parent, Some(3));
    }

    #[test]
    fn exports_under_one_name_and_repeated_tests_take_ordinals() {
        let source = "export { a as b } from \"x\";\nexport { c as b } from \"y\";\ntest(\"t\", () => {});\ntest(\"t\", () => {});\n";
        assert_eq!(
            ids(&extract("m.ts", source)),
            [
                "m.ts::export::b#1",
                "m.ts::export::b#2",
                "m.ts::test::t#1",
                "m.ts::test::t#2"
            ]
        );
    }

    #[test]
    fn names_that_read_like_ordinals_or_children_are_no_twins() {
        let source = "test(\"bug\", () => {});\ntest(\"bug#2\", () => {});\ntest(\"P\", () => {});\ntest(\"P\", () => {});\ntest(\"P::q\", () => {});\n";
        assert_eq!(
            ids(&extract("m.ts", source)),
            [
                "m.ts::test::bug",
                "m.ts::test::bug#2",
                "m.ts::test::P#1",
                "m.ts::test::P#2",
                "m.ts::test::P::q"
            ]
        );
    }

    #[test]
    fn overload_signatures_are_part_of_their_implementation() {
        let source = "function f(a: string): void;\nfunction f(a: number): void;\nfunction f(a: any) {}\nexport function g(): void;\nexport function g(a?: number) {}\ndeclare function h(): void;\ndeclare function h(a: number): void;\n";
        let entities = extract("m.ts", source);
        assert_eq!(
            ids(&entities),
            [
                "m.ts::function::f",
                "m.ts::function::g",
                "m.ts::function::h#1",
                "m.ts::function::h#2"
            ]
        );
        assert_eq!(
            text(source, &entities[1]),
            "export function g(): void;\nexport function g(a?: number) {}"
        );
        assert_eq!(text(source, &entities[2]), "declare function h(): void;");
    }

    #[test]
    fn a_global_augmentation_is_a_module() {
        let source = "declare global {\n  interface Window { a: number }\n}\n";
        let entities = extract("m.ts", source);
        assert_eq!(
            ids(&entities),
            [
                "m.ts::module::global",
                "m.ts::module::global::Window",
                "m.ts::module::global::Window::a"
            ]
        );
        assert_eq!(text(source, &entities[0]), source.trim_end());
    }

    #[test]
    fn types_and_ambient_declarations() {
        let source = "interface I { a: number; m(): void; }\ntype T = string;\nenum E { A, B }\nnamespace N { export const q = 1; function r() {} }\ndeclare module \"mod\" { function d(): void; }\nabstract class A { abstract foo(): void; x: number; }\n";
        let entities = extract("m.ts", source);
        assert_eq!(
            ids(&entities),
            [
                "m.ts::interface::I",
                "m.ts::interface::I::a",
                "m.ts::interface::I::m",
                "m.ts::type::T",
                "m.ts::enum::E",
                "m.ts::internal_module::N",
                "m.ts::internal_module::N::q",
                "m.ts::internal_module::N::r",
                "m.ts::module::\"mod\"",
                "m.ts::module::\"mod\"::d",
                "m.ts::class::A",
                "m.ts::class::A::foo",
                "m.ts::class::A::x"
            ]
        );
        assert_eq!(
            kinds(&entities),
            [
                "interface",
                "property",
                "method",
                "type",
                "enum",
                "internal_module",
                "variable",
                "function",
                "module",
                "function",
                "class",
                "method",
                "field"
            ]
        );
    }

    #[test]
    fn test_calls_are_suites_tests_and_hooks() {
        let source = "describe('suite', () => {\n  const a = 1;\n  it('works', () => { function no() {} });\n  beforeEach(() => {});\n  describe.skip('inner', function () { test.only('t', () => {}); });\n});\nit(`tpl`, () => {});\ndescribe(foo, () => { const z = 1; });\nit.each([1])('x', () => {});\nfunction f() { describe('in f', () => { const q = 1; }); }\n";
        let entities = extract("m.ts", source);
        assert_eq!(
            ids(&entities),
            [
                "m.ts::test_suite::suite",
                "m.ts::test_suite::suite::a",
                "m.ts::test_suite::suite::works",
                "m.ts::test_suite::suite::beforeEach",
                "m.ts::test_suite::suite::inner",
                "m.ts::test_suite::suite::inner::t",
                "m.ts::test::tpl",
                "m.ts::function::f",
                "m.ts::function::f::in f"
            ]
        );
        assert_eq!(
            kinds(&entities),
            [
                "test_suite",
                "variable",
                "test",
                "test_hook",
                "test_suite",
                "test",
                "test",
                "function",
                "test_suite"
            ]
        );
    }

    #[test]
    fn a_test_call_spans_its_statement() {
        let source = "void describe('a', () => {});\nx = describe('b', () => {});\n";
        let entities = extract("m.ts", source);
        assert_eq!(
            ids(&entities),
            ["m.ts::test_suite::a", "m.ts::test_suite::b"]
        );
        assert_eq!(text(source, &entities[0]), "void describe('a', () => {});");
        assert_eq!(text(source, &entities[1]), "x = describe('b', () => {});");
    }

    #[test]
    fn jsx_components_are_functions() {
        let source = "export const App = () => <div>hi</div>;\nexport function Comp() { return <span />; }\nconst X = (p: P) => { const [a] = useState(); return <b /> };\n";
        let entities = extract("m.tsx", source);
        assert_eq!(
            ids(&entities),
            [
                "m.tsx::function::App",
                "m.tsx::function::Comp",
                "m.tsx::function::X"
            ]
        );
        assert_eq!(
            text(source, &entities[0]),
            source.lines().next().expect("line")
        );
    }

    #[test]
    fn comments_widen_the_span_and_repeated_names_take_an_ordinal() {
        let source = "// doc\nexport const a = 1;\n/** d */\n@dec\nexport class D {}\nfunction dup() {}\nfunction dup() {}\n";
        let entities = extract("m.ts", source);
        assert_eq!(
            ids(&entities),
            [
                "m.ts::variable::a",
                "m.ts::class::D",
                "m.ts::function::dup#1",
                "m.ts::function::dup#2"
            ]
        );
        assert_eq!(text(source, &entities[0]), "// doc\nexport const a = 1;");
        assert!(text(source, &entities[1]).starts_with("/** d */"));
    }

    #[test]
    fn breadcrumb_context_names_enclosing_calls_and_object_keys() {
        use super::{LanguagePlugin, Syntax, TYPESCRIPT};
        let context = |source: &str| {
            let syntax = Syntax::new(
                semdiff_lang_api::tokens::parse_tree_in_full(&TYPESCRIPT, source).expect("parse"),
                source,
                TYPESCRIPT.grammar(),
            );
            let entities = TYPESCRIPT
                .extract_entities("m.ts", &syntax)
                .expect("extract");
            entities
                .iter()
                .map(|entity| {
                    let parent_span = entity.parent.and_then(|parent| {
                        let parent = entities.get(parent)?;
                        let start = syntax
                            .past_comments(parent.span.start_byte)
                            .unwrap_or(parent.span.start_byte);
                        Some(start..parent.span.end_byte)
                    });
                    (
                        entity.id.clone(),
                        TYPESCRIPT.breadcrumb_context(&syntax, entity, parent_span.as_ref()),
                    )
                })
                .collect::<Vec<_>>()
        };

        assert_eq!(
            context(
                "widgets.use({\n  options: {\n    // comment\n    heading() { return 1; },\n  },\n});\n"
            ),
            vec![(
                "m.ts::method::heading".to_owned(),
                vec!["widgets.use".to_owned(), "options".to_owned()],
            )]
        );
        assert_eq!(
            context("outer({ items: inner({ heading() { return 1; } }) });\n"),
            vec![(
                "m.ts::method::heading".to_owned(),
                vec!["outer".to_owned(), "items".to_owned(), "inner".to_owned()],
            )]
        );
        assert_eq!(
            context("getWidgets().use({ heading() { return 1; } });\n"),
            vec![("m.ts::method::heading".to_owned(), vec!["use".to_owned()])]
        );
        assert_eq!(
            context("widgets.use(() => { function helper() { return 1; } });\n"),
            vec![(
                "m.ts::function::helper".to_owned(),
                vec!["widgets.use".to_owned()],
            )]
        );
        assert_eq!(
            context("export default { options: { heading() { return 1; } } };\n"),
            vec![("m.ts::method::heading".to_owned(), Vec::new())]
        );
        assert_eq!(
            context(
                "describe('suite', () => {\n  widgets.use({ options: { heading() { return 1; } } });\n});\n"
            ),
            vec![
                ("m.ts::test_suite::suite".to_owned(), Vec::new()),
                (
                    "m.ts::test_suite::suite::heading".to_owned(),
                    vec!["widgets.use".to_owned(), "options".to_owned()],
                ),
            ]
        );
        assert_eq!(
            context(
                "// doc\nfunction setup() {\n  widgets.use({ options: { heading() { return 1; } } });\n}\n"
            ),
            vec![
                ("m.ts::function::setup".to_owned(), Vec::new()),
                (
                    "m.ts::function::setup::heading".to_owned(),
                    vec!["widgets.use".to_owned(), "options".to_owned()],
                ),
            ]
        );
    }
}
