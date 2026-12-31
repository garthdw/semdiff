//! Who depends on an entity of a source tree, which tests reach it, and
//! whether that caller set is complete; plus a regex search over the tree's
//! text files. Ported from sem-cli 0.30.1 (Ataraxy Labs, MIT OR Apache-2.0,
//! licences in `third-party/`): `sem impact --entity-id ID --json --depth N`
//! and `sem grep --json` (its full scan). sem-cli's printing, index and disk
//! caches are left out: a `Repository` builds the graph once and answers
//! every entity from it. Unlike the CLI, tests are innermost and not among
//! the dependents.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Result, anyhow};
use regex::Regex;
use regex::bytes::Regex as BytesRegex;

use crate::completeness::{
    DYNAMIC_PATTERN, DynamicPrefix, Enclosing, Mention, Target, Words, alias_hop, assess,
    decorators, dynamic_prefixes, scan_file,
};
pub use crate::completeness::{Kind, PossibleCaller, Reason, ReasonCode, Site, Verdict};
use crate::graph::{Graph, Node};
use crate::source_tree::{CommitTree, SourceTree};
use semdiff_core::Languages;
use semdiff_core::git::open::open_repository;
use semdiff_core::git::{DiffSource, end_tree};
use semdiff_core::parallel::map_in_parallel;
use semdiff_lang_api::tokens::{is_identifier, occurrences};
use semdiff_lang_api::{Mentioned, ReadFile};

/// More files than this mentioning a name are not all classified.
const MAX_SCANNED_FILES: usize = 4000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entity {
    /// The file, then the names of what the entity sits in, then its own.
    pub breadcrumb: Vec<String>,
    pub id: String,
    pub name: String,
    pub kind: String,
    pub file: String,
    pub start_line: usize,
    pub end_line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dependent {
    pub entity: Entity,
    /// 1 for a direct dependent.
    pub depth: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Test {
    pub entity: Entity,
    /// A direct dependent of the target.
    pub direct: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Impact {
    pub entity: Entity,
    /// Entities that use the target up to the asked depth, breadth first.
    /// Tests are not among them.
    pub dependents: Vec<Dependent>,
    /// Tests that reach the target at any depth, breadth first, innermost
    /// only: a suite holding another listed test is left out.
    pub tests: Vec<Test>,
    /// Whether the direct dependents are all of the entity's callers.
    pub verdict: Verdict,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrepHit {
    pub file: String,
    /// 1-based.
    pub line: usize,
}

struct Built {
    graph: Graph,
    /// Files a language takes and their text, by path.
    sources: BTreeMap<String, String>,
    /// The words of each source, in the order of `sources`. Not merged into
    /// one index: the merge is serial and costs far more than looking a name
    /// up in every file's words.
    words: Vec<Words>,
    dynamic: Vec<DynamicPrefix>,
}

/// The files of a working tree or of a commit. Built lazily and once: the
/// entity graph on the first `impact`, the list of text files on the first
/// `grep`. Later edits to the tree are not seen.
pub struct Repository {
    tree: SourceTree,
    languages: Languages,
    built: OnceLock<Result<Built, String>>,
    text_files: OnceLock<Result<Vec<String>, String>>,
}

/// The value of `cell`, made the first time. A failure is kept, and every
/// caller gets it.
fn made_once<T>(
    cell: &OnceLock<Result<T, String>>,
    make: impl FnOnce() -> Result<T>,
) -> Result<&T> {
    cell.get_or_init(|| make().map_err(|error| format!("{error:#}")))
        .as_ref()
        .map_err(|message| anyhow!("{message}"))
}

impl Repository {
    pub fn open(languages: &Languages, root: &Path) -> Self {
        Self::with_languages(
            SourceTree::Worktree(root.to_path_buf()),
            languages.in_root(root),
        )
    }

    /// The working tree that `directory` is in.
    pub fn discover(languages: &Languages, directory: &Path) -> Result<Self> {
        let (repository, root) = open_repository(directory)?;
        Ok(Self::of_git(languages, &repository, root))
    }

    /// The files that `source` ends at: those of its last commit, or else of
    /// the working tree that `directory` is in, also for what is staged.
    pub fn of_diff(languages: &Languages, directory: &Path, source: &DiffSource) -> Result<Self> {
        let (repository, root) = open_repository(directory)?;
        let Some(tree) = end_tree(&repository, source)? else {
            return Ok(Self::of_git(languages, &repository, root));
        };
        let languages = languages.in_repository(&repository, &root);
        Ok(Self::with_languages(
            SourceTree::Commit(CommitTree::new(&repository, root, tree)?),
            languages,
        ))
    }

    /// The working tree `root` of the opened `repository`.
    pub(crate) fn of_git(
        languages: &Languages,
        repository: &gix::Repository,
        root: PathBuf,
    ) -> Self {
        let languages = languages.in_repository(repository, &root);
        Self::with_languages(SourceTree::Worktree(root), languages)
    }

    fn with_languages(tree: SourceTree, languages: Languages) -> Self {
        Self {
            tree,
            languages,
            built: OnceLock::new(),
            text_files: OnceLock::new(),
        }
    }

    pub(crate) fn tree(&self) -> &SourceTree {
        &self.tree
    }

    pub(crate) fn languages(&self) -> &Languages {
        &self.languages
    }

    fn built(&self) -> Result<&Built> {
        made_once(&self.built, || Built::new(&self.tree, &self.languages))
    }

    /// Builds the graph now rather than on the first `impact`, so that it can
    /// be built beside other work.
    pub fn build_graph(&self) -> Result<()> {
        self.built().map(|_| ())
    }

    /// See `Graph::tree_reads`.
    pub(crate) fn tree_reads(&self) -> Result<&BTreeMap<String, Option<u64>>> {
        Ok(self.built()?.graph.tree_reads())
    }

    /// Every entity of the tree, by file then in document order.
    pub fn entities(&self) -> Result<Vec<Entity>> {
        let built = self.built()?;
        Ok(built
            .graph
            .entities()
            .iter()
            .filter(|node| !node.is_spec)
            .map(|node| built.entity(node))
            .collect())
    }

    /// The ids of each entity and of one that uses it, for every use that the
    /// graph has.
    pub fn edges(&self) -> Result<impl Iterator<Item = (&str, &str)>> {
        let edges = self.built()?.graph.edges();
        Ok(edges.map(|(used, user)| (used.id.as_str(), user.id.as_str())))
    }

    /// The impact of entity `entity_id`, `None` when the tree has no such
    /// entity. `depth` limits `dependents`; 0 is unlimited.
    pub fn impact(&self, entity_id: &str, depth: usize) -> Result<Option<Impact>> {
        let built = self.built()?;
        let graph = &built.graph;
        let Some(definition) = graph.entity(entity_id) else {
            return Ok(None);
        };
        let reached = graph.impact_bounded(entity_id, 0);
        let direct: Vec<&Node> = reached
            .iter()
            .filter(|(_, reached_at)| *reached_at == 1)
            .map(|(node, _)| *node)
            .collect();
        let direct_ids: HashSet<&str> = direct.iter().map(|node| node.id.as_str()).collect();
        let tests: Vec<&Node> = reached
            .iter()
            .map(|(node, _)| *node)
            .filter(|node| node.is_test)
            .collect();
        let listed: HashSet<&str> = tests.iter().map(|test| test.id.as_str()).collect();
        let suites: HashSet<&str> = tests
            .iter()
            .flat_map(|test| built.parents(test))
            .map(|parent| parent.id.as_str())
            .collect();
        Ok(Some(Impact {
            entity: built.entity(definition),
            dependents: reached
                .iter()
                .filter(|(node, reached_at)| {
                    (depth == 0 || *reached_at <= depth) && !listed.contains(node.id.as_str())
                })
                .map(|(node, reached_at)| Dependent {
                    entity: built.entity(node),
                    depth: *reached_at,
                })
                .collect(),
            tests: tests
                .iter()
                .filter(|test| !suites.contains(test.id.as_str()))
                .map(|test| Test {
                    entity: built.entity(test),
                    direct: direct_ids.contains(test.id.as_str()),
                })
                .collect(),
            verdict: built.caller_verdict(definition, &graph.callers(entity_id), &self.languages),
        }))
    }

    /// The files with an entity that uses entity `entity_id`, directly or
    /// through others.
    pub(crate) fn files_using(&self, entity_id: &str) -> Result<HashSet<&str>> {
        let users = self.built()?.graph.impact_bounded(entity_id, 0);
        Ok(users
            .into_iter()
            .map(|(node, _)| node.file.as_str())
            .collect())
    }

    /// The innermost entity of `file` holding `line`.
    pub fn entity_at(&self, file: &str, line: usize) -> Result<Option<Entity>> {
        let built = self.built()?;
        Ok(built.innermost(file, line).map(|node| {
            // A spec is no entity of the extraction: its interface is.
            let holder = built
                .graph
                .entities()
                .get(node.parent.unwrap_or(usize::MAX));
            built.entity(if node.is_spec {
                holder.unwrap_or(node)
            } else {
                node
            })
        }))
    }

    /// Lines matching the regex `pattern` in the tree's text files, by file
    /// then line.
    pub fn grep(&self, pattern: &str) -> Result<Vec<GrepHit>> {
        let files = made_once(&self.text_files, || self.tree.files(None))?;
        let matcher = BytesRegex::new(pattern)?;
        let sources = self
            .built
            .get()
            .and_then(|built| built.as_ref().ok())
            .map(|built| &built.sources);
        let found = map_in_parallel(files, |file| {
            // A file already read is not read again; an unreadable one is
            // skipped, as a file that vanished since the walk would be.
            let read;
            let bytes = if let Some(source) = sources.and_then(|sources| sources.get(file)) {
                source.as_bytes()
            } else {
                let Ok(Some(bytes)) = self.tree.read(file) else {
                    return Vec::new();
                };
                read = bytes;
                &read
            };
            if bytes.contains(&0) {
                return Vec::new();
            }
            bytes
                .split(|&byte| byte == b'\n')
                .enumerate()
                .filter(|(_, line)| matcher.is_match(line.strip_suffix(b"\r").unwrap_or(line)))
                .map(|(index, _)| GrepHit {
                    file: file.clone(),
                    line: index + 1,
                })
                .collect()
        });
        Ok(found.into_iter().flatten().collect())
    }
}

impl Built {
    fn new(tree: &SourceTree, languages: &Languages) -> Result<Self> {
        let (graph, sources, words) = Graph::of_tree(tree, languages)?;
        let pattern = Regex::new(DYNAMIC_PATTERN)?;
        let items: Vec<_> = sources.iter().collect();
        let found = map_in_parallel(&items, |(file, source)| {
            // Config can name code but holds no dynamic lookup.
            let has_lookups = languages
                .for_file(file, source)
                .is_none_or(|language| language.graph().is_some());
            if !has_lookups {
                return Vec::new();
            }
            dynamic_prefixes(&pattern, source)
                .into_iter()
                .map(|(prefix, line)| (prefix, (*file).clone(), line))
                .collect::<Vec<DynamicPrefix>>()
        });
        Ok(Self {
            graph,
            sources,
            words,
            dynamic: found.into_iter().flatten().collect(),
        })
    }

    /// The files whose text has `name`; a name that is not a word is looked
    /// for in the text.
    fn files_naming(&self, name: &str) -> Vec<&str> {
        if !name.bytes().all(is_identifier) {
            return self
                .sources
                .iter()
                .filter(|(_, source)| source.contains(name))
                .map(|(path, _)| path.as_str())
                .collect();
        }
        let name = Words::hash(name);
        self.words
            .iter()
            .zip(self.sources.keys())
            .filter(|(words, _)| words.contains(name))
            .map(|(_, path)| path.as_str())
            .collect()
    }

    /// The names of what `node` sits in, as `extract::scope` orders them (the
    /// receiver first), then its own.
    fn names<'a>(&'a self, node: &'a Node) -> Vec<&'a str> {
        let entities = self.graph.entities();
        let mut holders: Vec<&str> = std::iter::successors(
            node.parent.and_then(|parent| entities.get(parent)),
            |holder| holder.parent.and_then(|parent| entities.get(parent)),
        )
        // A parent chain is never this deep; the cap guards against a cycle.
        .take(65)
        .map(|holder| holder.name.as_str())
        .collect();
        holders.reverse();
        node.receiver
            .as_deref()
            .into_iter()
            .chain(holders)
            .chain([node.name.as_str()])
            .collect()
    }

    fn entity(&self, node: &Node) -> Entity {
        Entity {
            breadcrumb: std::iter::once(node.file.as_str())
                .chain(self.names(node))
                .map(str::to_owned)
                .collect(),
            id: node.id.clone(),
            name: node.name.clone(),
            kind: node.kind.clone(),
            file: node.file.clone(),
            start_line: node.start_line,
            end_line: node.end_line,
        }
    }

    fn source(&self, file: &str) -> &str {
        self.sources.get(file).map_or("", String::as_str)
    }

    /// The entities holding `node`, innermost first.
    fn parents<'a>(&'a self, node: &'a Node) -> impl Iterator<Item = &'a Node> {
        // A parent chain is never this deep; the cap guards against a cycle.
        std::iter::successors(self.graph.parent(node), |node| self.graph.parent(node)).take(65)
    }

    /// The innermost entity of `file` holding `line`.
    fn innermost(&self, file: &str, line: usize) -> Option<&Node> {
        self.graph
            .file_entities(file)
            .iter()
            .filter(|node| node.start_line <= line && line <= node.end_line)
            .min_by_key(|node| node.end_line - node.start_line)
    }

    /// Whether `mention` is in a member declared without a body (an
    /// interface's): a declaration, not a call.
    fn is_signature(&self, mention: &Mention) -> bool {
        self.innermost(&mention.file, mention.line)
            .is_some_and(|holder| holder.declared_only)
    }

    /// Marks those of `mentions`, the ones of `name` in one file in order,
    /// that declare another entity of the name: the first in the entity, when
    /// its line has no other.
    fn mark_declarations(&self, mentions: &mut [Mention], name: &str, languages: &Languages) {
        let mut declared = HashSet::new();
        for mention in mentions {
            let Some(holder) = self.innermost(&mention.file, mention.line) else {
                continue;
            };
            let is_of_name = matches!(
                mentioned(holder, languages),
                Mentioned::Anywhere(word) | Mentioned::Called(word) if word == name
            );
            if is_of_name
                && declared.insert(holder.id.as_str())
                && occurrences(mention.text.as_bytes(), name).len() == 1
            {
                mention.kind = Kind::Definition;
            }
        }
    }

    /// The display name (`Owner.name`), kind and first line of the innermost
    /// entity of `file` holding `line`.
    fn enclosing(&self, file: &str, line: usize) -> Option<Enclosing> {
        let holder = self.innermost(file, line)?;
        let display = self.names(holder).join(".");
        Some(Enclosing {
            display,
            entity_type: holder.kind.clone(),
            start_line: holder.start_line,
        })
    }

    /// sem-cli's `caller_verdict`: whether `resolved`, the direct dependents
    /// the graph found, are every caller of `definition`.
    fn caller_verdict(
        &self,
        definition: &Node,
        resolved: &[&Node],
        languages: &Languages,
    ) -> Verdict {
        let file = definition.file.as_str();
        let mentioned = mentioned(definition, languages);
        let name = match mentioned {
            Mentioned::Anywhere(name) | Mentioned::Called(name) => name,
            Mentioned::Unnamed => {
                return Verdict {
                    incomplete_because: vec![Reason {
                        code: ReasonCode::NotChecked,
                        detail: format!(
                            "code uses `{}` without a word the scan could look for",
                            definition.name
                        ),
                    }],
                    possible_callers: Vec::new(),
                };
            }
        };
        let target = Target {
            name,
            file,
            span: (definition.start_line, definition.end_line),
            decorators: decorators(self.source(file), definition.start_line),
            owner: self
                .graph
                .parent(definition)
                .map(|owner| owner.name.as_str()),
        };
        // A call of another function of the name and owner is no call of this
        // one.
        let of_overloads = self
            .graph
            .file_entities(file)
            .iter()
            .filter(|other| {
                other.id != definition.id
                    && other.owner == definition.owner
                    && self::mentioned(other, languages) == mentioned
            })
            .flat_map(|other| self.graph.dependents(&other.id));
        let resolved: Vec<(&str, usize, usize)> = resolved
            .iter()
            .copied()
            .chain(of_overloads)
            .map(|entity| (entity.file.as_str(), entity.start_line, entity.end_line))
            .collect();
        let mut containing = self.files_naming(name);
        let mut not_checked = None;
        if containing.len() > MAX_SCANNED_FILES {
            not_checked = Some(format!(
                "`{name}` appears in {} files; only the first {MAX_SCANNED_FILES} were classified",
                containing.len()
            ));
            containing.truncate(MAX_SCANNED_FILES);
        }
        let mentions: Vec<_> = map_in_parallel(&containing, |candidate| {
            let mut mentions = scan_file(
                candidate,
                self.source(candidate),
                name,
                languages,
                |offset| self.graph.is_known_elsewhere(definition, candidate, offset),
            );
            self.mark_declarations(&mut mentions, name, languages);
            mentions
        })
        .into_iter()
        .flatten()
        .filter(|mention| {
            !self.is_signature(mention)
                && (matches!(mentioned, Mentioned::Anywhere(_))
                    || matches!(mention.kind, Kind::Call | Kind::MemberCall))
        })
        .collect();
        let alias_mentions = alias_hop(&mentions, name, |alias, scope| {
            // An alias can be a local.
            scan_file(scope, self.source(scope), alias, languages, |_| false)
        });
        assess(
            &target,
            &mentions,
            &alias_mentions,
            &resolved,
            &self.dynamic,
            not_checked,
            |file, line| self.enclosing(file, line),
        )
    }
}

/// How code mentions `entity`.
fn mentioned<'n>(entity: &'n Node, languages: &Languages) -> Mentioned<'n> {
    languages
        .for_path(&entity.file)
        .and_then(|language| language.graph())
        .map_or(Mentioned::Anywhere(&entity.name), |language| {
            language.mentioned(&entity.kind, &entity.name)
        })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::Command;

    use anyhow::{Context, Result, ensure};
    use tempfile::TempDir;

    use super::*;
    use semdiff_test_support::every_language;

    fn copy_tree(from: &Path, to: &Path) -> Result<()> {
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            let target = to.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                fs::create_dir_all(&target)?;
                copy_tree(&entry.path(), &target)?;
            } else {
                fs::copy(entry.path(), target)?;
            }
        }
        Ok(())
    }

    /// A git repository whose working tree is the `after` side of an m4 fixture.
    fn fixture(case: &str) -> Result<TempDir> {
        let directory = TempDir::new()?;
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/m4")
            .join(case)
            .join("after");
        copy_tree(&source, directory.path())?;
        let status = Command::new("git")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .args(["init", "-q"])
            .current_dir(directory.path())
            .status()?;
        ensure!(status.success(), "git init failed");
        Ok(directory)
    }

    fn impact_of(case: &str, entity_id: &str, depth: usize) -> Result<Impact> {
        let directory = fixture(case)?;
        Repository::open(&every_language(), directory.path())
            .impact(entity_id, depth)?
            .with_context(|| format!("{entity_id} not found"))
    }

    fn dependent_ids(impact: &Impact) -> Vec<(&str, usize)> {
        impact
            .dependents
            .iter()
            .map(|dependent| (dependent.entity.id.as_str(), dependent.depth))
            .collect()
    }

    fn test_ids(impact: &Impact) -> Vec<(&str, bool)> {
        impact
            .tests
            .iter()
            .map(|test| (test.entity.id.as_str(), test.direct))
            .collect()
    }

    fn reason_codes(impact: &Impact) -> Vec<ReasonCode> {
        impact
            .verdict
            .incomplete_because
            .iter()
            .map(|reason| reason.code)
            .collect()
    }

    /// The lines, by file, that possibly call entity `id` of `files`.
    fn possible_lines(files: &[(&str, &str)], id: &str) -> Result<Vec<String>> {
        let directory = TempDir::new()?;
        for (file, source) in files {
            fs::write(directory.path().join(file), source)?;
        }
        let status = Command::new("git")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .args(["init", "-q"])
            .current_dir(directory.path())
            .status()?;
        ensure!(status.success(), "git init failed");
        let impact = Repository::open(&every_language(), directory.path())
            .impact(id, 1)?
            .with_context(|| format!("no {id}"))?;
        let mut lines: Vec<_> = impact
            .verdict
            .possible_callers
            .iter()
            .flat_map(|caller| {
                caller
                    .sites
                    .iter()
                    .map(|site| format!("{}:{}", caller.file, site.line))
            })
            .collect();
        lines.sort();
        Ok(lines)
    }

    #[test]
    fn a_local_of_the_name_is_no_possible_caller() -> Result<()> {
        for (target, id, file, source) in [
            (
                ("a.go", "package a\n\nfunc Total() {}\nfunc total() {}\n"),
                "a.go::function::total",
                "b.go",
                "package b\n\nfunc run(total int) int {\n\treturn total\n}\nfunc walk() {\n\ttotal := 1\n\tprintln(total)\n\tfor _, total := range all {\n\t\tprintln(total)\n\t}\n}\n",
            ),
            (
                ("a.py", "def total():\n    pass\n"),
                "a.py::function::total",
                "b.py",
                "def run(total, more=1):\n    return total\n\n\ndef walk():\n    total = 1\n    print(total)\n    for total in range(3):\n        print(total)\n",
            ),
            (
                ("a.ts", "export function total() {}\n"),
                "a.ts::function::total",
                "b.ts",
                "export function run(total: number) {\n  return total;\n}\nexport function walk() {\n  const total = 1;\n  use(total);\n}\nexport const f = (total: number) => total;\n",
            ),
            (
                ("a.rs", "pub fn total() {}\n"),
                "a.rs::function::total",
                "b.rs",
                "fn run(total: u32) -> u32 {\n    total\n}\nfn walk(x: Option<u32>) {\n    if let Some(total) = x {\n        use_it(total);\n    }\n    let total = 1;\n    use_it(total);\n    let f = |total| total + 1;\n}\n",
            ),
            (
                ("A.cs", "class A { static void total() {} }\n"),
                "A.cs::class::A::total()",
                "B.cs",
                "class B {\n    int Run(int total) {\n        return total;\n    }\n    void Walk() {\n        var total = 1;\n        Use(total);\n        foreach (var total in all) { Use(total); }\n    }\n}\n",
            ),
            (
                ("a.c", "void total(void) {}\n"),
                "a.c::function::total()",
                "b.c",
                "int run(int total) {\n    return total;\n}\nvoid walk(void) {\n    int total = 1;\n    use(total);\n    for (int total = 0; total < 3; total++) use(total);\n}\n",
            ),
            (
                ("a.swift", "func total() {}\n"),
                "a.swift::function::total()",
                "b.swift",
                "func run(total: Int) -> Int {\n    return total\n}\nfunc walk() {\n    let total = 1\n    use(total)\n}\n",
            ),
        ] {
            assert_eq!(
                possible_lines(&[target, (file, source)], id)?,
                Vec::<String>::new(),
                "{file}"
            );
        }
        Ok(())
    }

    #[test]
    fn a_name_of_two_sources_around_a_scope_is_a_possible_caller() -> Result<()> {
        let build = "pub fn build() {}\n";
        let imports = "#[cfg(unix)]\nuse unix::build;\n#[cfg(windows)]\nuse windows::build;\n";
        let in_file = format!(
            "mod unix;\nmod windows;\n{imports}mod tests {{\n    use super::*;\n    fn t() {{ build(); }}\n}}\n"
        );
        let apart = format!("mod unix;\nmod windows;\nmod tests;\n{imports}");
        for (lib, tests, expected) in [
            (&in_file, "", "lib.rs:9"),
            (&apart, "use super::*;\nfn t() { build(); }\n", "tests.rs:2"),
        ] {
            let files = [
                ("lib.rs", lib.as_str()),
                ("unix.rs", build),
                ("windows.rs", build),
                ("tests.rs", tests),
            ];
            // One is a caller, and the other may be.
            let possible = ["unix.rs::function::build", "windows.rs::function::build"]
                .map(|id| possible_lines(&files, id));
            let [unix, windows] = possible;
            let mut calls = [unix?, windows?].concat();
            calls.retain(|line| line == expected);
            assert_eq!(calls, [expected]);
        }
        Ok(())
    }

    #[test]
    fn a_local_named_as_a_member_of_a_scope_is_no_possible_caller() -> Result<()> {
        for (file, source, id) in [
            (
                "shop.ts",
                "namespace Shop {\n  export function pay() {}\n  function f(pay: () => void) { pay(); }\n}\n",
                "shop.ts::internal_module::Shop::pay",
            ),
            (
                "shop.rs",
                "mod shop {\n    pub fn pay() {}\n    fn f(pay: fn()) { pay(); }\n}\n",
                "shop.rs::module::shop::pay",
            ),
        ] {
            assert_eq!(possible_lines(&[(file, source)], id)?, [""; 0], "{file}");
        }
        Ok(())
    }

    #[test]
    fn a_use_of_an_imported_namespace_is_known() -> Result<()> {
        let files = [
            (
                "shop.ts",
                "export namespace Shop { export function pay() {} }\n",
            ),
            (
                "cart.ts",
                "import { Shop } from './shop';\nfunction f() { Shop.pay(); }\n",
            ),
            ("other.ts", "export class Shop {}\n"),
        ];
        let lines = possible_lines(&files, "other.ts::class::Shop")?;
        assert!(!lines.contains(&"cart.ts:2".to_owned()), "{lines:?}");
        Ok(())
    }

    /// What only looks like a local, or may be the entity after all.
    #[test]
    fn a_use_where_no_local_surely_holds_is_a_possible_caller() -> Result<()> {
        for (target, id, file, source, lines) in [
            (
                ("a.go", "package a\n\nfunc total() {}\n"),
                "a.go::function::total",
                "b.go",
                "package b\n\nfunc run() {\n\tif x {\n\t\ttotal := 1\n\t\tprintln(total)\n\t}\n\ttotal()\n}\n",
                vec!["b.go:8"],
            ),
            (
                ("a.py", "def total():\n    pass\n"),
                "a.py::function::total",
                "b.py",
                "def run():\n    x = [total for total in all]\n    total()\n\n\ndef walk():\n    class Cart:\n        total = 1\n\n        def go(self):\n            total()\n",
                vec!["b.py:11", "b.py:2", "b.py:3", "b.py:8"],
            ),
            (
                ("a.ts", "export class Cart { total() {} }\n"),
                "a.ts::class::Cart::total",
                "b.ts",
                "export function run(cart: any) {\n  const { total } = cart;\n  return total;\n}\nexport function walk() {\n  { const total = 1; }\n  total();\n}\n",
                vec!["b.ts:2", "b.ts:7"],
            ),
            (
                ("a.c", "void total(void) {}\n"),
                "a.c::function::total()",
                "b.c",
                "void run(void) {\n    int apply(int total);\n    total();\n    int total(void);\n    total();\n}\n",
                vec!["b.c:2", "b.c:3", "b.c:4", "b.c:5"],
            ),
        ] {
            assert_eq!(
                possible_lines(&[target, (file, source)], id)?,
                lines,
                "{file}"
            );
        }
        Ok(())
    }

    #[test]
    fn a_use_of_another_entity_of_the_name_is_no_possible_caller() -> Result<()> {
        let files = [
            ("a.py", "def total():\n    pass\n"),
            (
                "b.py",
                "def total():\n    pass\n\n\ndef run():\n    total()\n    cart.total()\n",
            ),
            (
                "c.py",
                "try:\n    from a import total\nexcept ImportError:\n    from b import total\n\n\ndef run():\n    total()\n",
            ),
        ];
        assert_eq!(
            possible_lines(&files, "a.py::function::total")?,
            ["b.py:7", "c.py:8"],
            "a member of an unknown value, and a name of two imports"
        );
        Ok(())
    }

    /// The file that includes a header can define its macros first.
    #[test]
    fn a_use_of_a_macro_can_be_of_any_definition() -> Result<()> {
        let files = [
            (
                "cart.h",
                "#include \"base.h\"\n#ifndef LIMIT\n#define LIMIT 1\n#endif\ninline int limit() { return LIMIT; }\n",
            ),
            ("base.h", "#pragma once\n"),
            ("a.cpp", "#define LIMIT 2\n#include \"cart.h\"\n"),
        ];
        let lines = possible_lines(&files, "a.cpp::macro::LIMIT")?;
        assert!(lines.contains(&"cart.h:5".to_owned()), "{lines:?}");
        Ok(())
    }

    #[test]
    fn the_uses_of_an_entity_in_a_function_are_not_a_local_s() -> Result<()> {
        let files = [(
            "a.go",
            "package a\n\nfunc run() int {\n\tvar total = 1\n\treturn total\n}\n",
        )];
        assert_eq!(
            possible_lines(&files, "a.go::function::run::total")?,
            ["a.go:5"]
        );
        Ok(())
    }

    #[test]
    fn the_declaration_of_another_entity_of_the_name_is_no_possible_caller() -> Result<()> {
        let files = [
            ("a.rs", "pub struct Total(u32);\n"),
            ("b.rs", "/// A sum.\npub struct Total(u64);\n"),
            ("c.rs", "pub struct Total(Box<Total>);\n"),
        ];
        assert_eq!(possible_lines(&files, "a.rs::struct::Total")?, ["c.rs:1"]);
        Ok(())
    }

    #[test]
    fn typescript_dependents_by_depth_tests_and_value_references() -> Result<()> {
        let direct = impact_of("consumers", "src/cart.ts::function::formatPrice", 1)?;
        assert_eq!(
            dependent_ids(&direct),
            [
                ("src/checkout.ts::function::onAdd", 1),
                ("src/events.ts::function::lazyFormat", 1),
                ("src/quick-add.ts::function::submit", 1),
            ]
        );
        // Tests reach the entity at any depth, whatever depth was asked; the
        // `cart` suite holds a listed test, so it is left out.
        assert_eq!(
            test_ids(&direct),
            [
                ("src/cart.spec.ts::test_suite::cart::formats prices", true),
                ("src/checkout.spec.ts::test::renders", false),
            ]
        );
        assert!(!direct.verdict.complete());
        assert_eq!(reason_codes(&direct), [ReasonCode::ValueRefs]);
        assert_eq!(
            direct.verdict.possible_callers,
            [PossibleCaller {
                name: "register".to_owned(),
                kind: "function".to_owned(),
                file: "src/events.ts".to_owned(),
                line: 8,
                sites: vec![Site {
                    kind: Kind::ValueRef,
                    line: 9,
                    via: None,
                }],
            }]
        );

        let deeper = impact_of("consumers", "src/cart.ts::function::formatPrice", 2)?;
        assert_eq!(
            dependent_ids(&deeper).last(),
            Some(&("src/checkout.ts::function::render", 2))
        );
        // `renders` (depth 3) is a test, so unlimited adds no dependent.
        let unlimited = impact_of("consumers", "src/cart.ts::function::formatPrice", 0)?;
        assert_eq!(dependent_ids(&unlimited), dependent_ids(&deeper));
        assert_eq!(test_ids(&unlimited), test_ids(&direct));
        Ok(())
    }

    #[test]
    fn rust_test_functions_are_tests_inside_src_too() -> Result<()> {
        let impact = impact_of("rust_consumers", "src/cart.rs::function::format_price", 1)?;
        assert_eq!(
            dependent_ids(&impact),
            [
                ("src/cart.rs::impl::std::fmt::Display for Cart::fmt", 1),
                ("src/cart.rs::module::tests::helper", 1),
                ("src/checkout.rs::function::on_add", 1),
            ]
        );
        assert_eq!(
            test_ids(&impact),
            [
                ("src/cart.rs::module::tests::formats_two_decimals", true),
                ("tests/checkout.rs::function::prices_render", true),
                ("src/cart.rs::module::tests::uses_the_helper", false),
            ]
        );
        assert!(impact.verdict.complete(), "{:?}", reason_codes(&impact));
        Ok(())
    }

    #[test]
    fn go_test_benchmark_and_example_functions_are_tests() -> Result<()> {
        let impact = impact_of("go_consumers", "cart/cart.go::function::FormatPrice", 1)?;
        assert_eq!(
            dependent_ids(&impact),
            [
                ("cart/cart.go::type::Cart::Label", 1),
                ("checkout/checkout.go::function::Receipt", 1),
            ]
        );
        assert_eq!(
            test_ids(&impact),
            [
                ("cart/cart_test.go::function::TestFormatPrice", true),
                ("cart/cart_test.go::function::BenchmarkFormatPrice", true),
                ("cart/cart_test.go::function::ExampleFormatPrice", true),
            ]
        );
        assert!(impact.verdict.complete());
        Ok(())
    }

    #[test]
    fn go_interface_spec_callers_reach_the_methods_that_have_them() -> Result<()> {
        let impact = impact_of("go_consumers", "cart/cart.go::type::Cart::Total", 1)?;
        // `Sum` calls it through `Priced`, whose spec `Total` dispatches to
        // it: transparent, not listed, its callers are at depth 1.
        assert_eq!(
            dependent_ids(&impact),
            [
                ("cart/cart.go::type::Cart::Label", 1),
                ("checkout/checkout.go::function::Receipt", 1),
                ("checkout/checkout.go::function::Sum", 1),
            ]
        );
        // `Sum` calls it through `Priced`: resolved by dispatch.
        assert!(impact.verdict.complete(), "{:?}", reason_codes(&impact));
        assert!(impact.verdict.possible_callers.is_empty());
        Ok(())
    }

    #[test]
    fn python_testcase_methods_are_tests() -> Result<()> {
        let impact = impact_of("py_consumers", "cart/cart.py::class::Cart::total", 0)?;
        assert_eq!(
            dependent_ids(&impact),
            [
                ("cart/cart.py::class::Cart::label", 1),
                ("checkout/checkout.py::function::receipt", 1),
            ]
        );
        assert_eq!(
            test_ids(&impact),
            [("tests/test_cart.py::class::TestCart::test_total", true)]
        );
        assert_eq!(reason_codes(&impact), [ReasonCode::UntypedMemberCalls]);
        let caller = impact.verdict.possible_callers.first();
        assert_eq!(
            caller.map(|caller| (caller.name.as_str(), caller.line)),
            Some(("tally", 8))
        );
        Ok(())
    }

    #[test]
    fn lua_calls_through_required_tables_are_resolved() -> Result<()> {
        let local = impact_of("lua_consumers", "lua/cart/init.lua::function::round", 1)?;
        assert_eq!(
            dependent_ids(&local),
            [("lua/cart/init.lua::function::M:total", 1)]
        );
        // `cart.format_price` is resolved through `require`; the spec's call
        // is a member call on an untyped receiver at module level.
        let exported = impact_of(
            "lua_consumers",
            "lua/cart/init.lua::function::M.format_price",
            1,
        )?;
        assert_eq!(
            dependent_ids(&exported),
            [("lua/checkout/init.lua::function::M.receipt", 1)]
        );
        assert_eq!(
            test_ids(&exported),
            [("spec/cart_spec.lua::function::helper", true)]
        );
        assert_eq!(reason_codes(&exported), [ReasonCode::UntypedMemberCalls]);
        Ok(())
    }

    #[test]
    fn an_unknown_entity_has_no_impact() -> Result<()> {
        let directory = fixture("consumers")?;
        let repository = Repository::open(&every_language(), directory.path());
        assert_eq!(repository.impact("src/cart.ts::function::gone", 1)?, None);
        Ok(())
    }

    /// A tree with a Go type in `state.go` and its methods in `vouch.go`.
    fn go_methods_beside_their_type() -> Result<TempDir> {
        let directory = TempDir::new()?;
        fs::write(
            directory.path().join("state.go"),
            "package app\n\ntype State struct{}\n",
        )?;
        fs::write(
            directory.path().join("vouch.go"),
            "package app\n\nfunc (s *State) Vouch() int {\n\treturn 1\n}\n\nfunc (s *State) Page() int {\n\treturn s.Vouch()\n}\n\nfunc Use(s *State) int {\n\treturn s.Vouch()\n}\n",
        )?;
        Ok(directory)
    }

    #[test]
    fn go_methods_beside_their_type_carry_their_file_ids() -> Result<()> {
        let directory = go_methods_beside_their_type()?;
        let impact = Repository::open(&every_language(), directory.path())
            .impact("vouch.go::type::State::Vouch", 1)?
            .context("Vouch not found")?;
        assert_eq!(impact.entity.id, "vouch.go::type::State::Vouch");
        assert_eq!(impact.entity.file, "vouch.go");
        let mut dependents = dependent_ids(&impact);
        dependents.sort_unstable();
        assert_eq!(
            dependents,
            [
                ("vouch.go::function::Use", 1),
                ("vouch.go::type::State::Page", 1),
            ]
        );
        Ok(())
    }

    #[test]
    fn grep_reads_text_files_of_any_language_but_not_binary_or_excluded_ones() -> Result<()> {
        let directory = TempDir::new()?;
        fs::create_dir(directory.path().join("node_modules"))?;
        for (path, content) in [
            ("notes.txt", &b"a\r\nneedle\r\n"[..]),
            ("node_modules/lib.txt", b"needle\n"),
            ("image.bin", b"needle\0"),
            ("logo.png", b"needle\n"),
        ] {
            fs::write(directory.path().join(path), content)?;
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink("notes.txt", directory.path().join("link.txt"))?;
        let hits = Repository::open(&every_language(), directory.path()).grep("^needle$")?;
        assert_eq!(
            hits,
            [GrepHit {
                file: "notes.txt".to_owned(),
                line: 2
            }]
        );
        Ok(())
    }

    #[test]
    fn a_call_in_a_file_too_long_to_parse_still_makes_the_verdict_incomplete() -> Result<()> {
        let directory = TempDir::new()?;
        fs::write(directory.path().join("a.py"), "def target(): pass\n")?;
        let long_line = format!("target(){}", " ".repeat(6 * 1024 * 1024 + 1));
        fs::write(directory.path().join("long.py"), format!("{long_line}\n"))?;
        let impact = Repository::open(&every_language(), directory.path())
            .impact("a.py::function::target", 1)?
            .context("target")?;
        assert_eq!(reason_codes(&impact), [ReasonCode::UnresolvedCalls]);
        Ok(())
    }

    #[test]
    fn config_that_names_code_leaves_the_verdict_incomplete_but_prose_does_not() -> Result<()> {
        let directory = TempDir::new()?;
        fs::write(directory.path().join("a.py"), "def target_run(): pass\n")?;
        fs::write(
            directory.path().join("README.md"),
            "Call `target_run()`; see getattr(o, 'target_' + name).\n",
        )?;
        let repository = Repository::open(&every_language(), directory.path());
        let id = "a.py::function::target_run";
        let impact = repository.impact(id, 1)?.context("target_run")?;
        assert!(impact.verdict.complete(), "{:?}", reason_codes(&impact));
        fs::write(
            directory.path().join("serverless.yml"),
            "functions:\n  run:\n    handler: a.target_run\n",
        )?;
        let impact = Repository::open(&every_language(), directory.path())
            .impact(id, 1)?
            .context("target_run")?;
        assert_eq!(reason_codes(&impact), [ReasonCode::StringKeys]);
        assert!(impact.dependents.is_empty());
        Ok(())
    }

    #[test]
    fn the_entity_at_an_interface_spec_is_the_interface() -> Result<()> {
        let directory = fixture("go_consumers")?;
        let repository = Repository::open(&every_language(), directory.path());
        let at = repository.entity_at("cart/cart.go", 6)?.context("entity")?;
        assert_eq!(at.id, "cart/cart.go::type::Priced");
        Ok(())
    }

    #[test]
    fn grep_lists_matching_lines_by_file() -> Result<()> {
        let directory = fixture("consumers")?;
        let repository = Repository::open(&every_language(), directory.path());
        let hits: Vec<(String, usize)> = repository
            .grep(r"\bformatPrice\b")?
            .into_iter()
            .map(|hit| (hit.file, hit.line))
            .collect();
        let files: Vec<&str> = hits.iter().map(|(file, _)| file.as_str()).collect();
        let mut sorted = files.clone();
        sorted.sort_unstable();
        assert_eq!(files, sorted);
        assert!(hits.contains(&("src/cart.ts".to_owned(), 1)), "{hits:?}");
        assert!(repository.grep(r"\bnothingMentionsThis\b")?.is_empty());
        assert!(repository.grep("(").is_err());
        Ok(())
    }
}
