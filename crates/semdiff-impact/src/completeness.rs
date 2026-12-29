//! Is a caller set complete? Ported from sem-cli 0.30.1 (Ataraxy Labs,
//! MIT OR Apache-2.0, licences in `third-party/`) `commands/completeness.rs`.
//!
//! The graph resolves the calls it can pin. Every code mention of the name
//! (comments and docstrings excluded) that is neither the definition nor
//! inside a resolved caller is unexplained: a call through an alias, import or
//! untyped receiver, the name used as a value or a string key. Dispatch and
//! registration decorators and `getattr` with a literal prefix also reach a
//! definition without a resolvable call. `complete` holds only when none of
//! those exist.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use regex::Regex;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use xxhash_rust::xxh3::xxh3_64;

use semdiff_core::Languages;
use semdiff_lang_api::Language;
use semdiff_lang_api::tokens::{is_identifier, occurrences};

/// How a line mentions the name. The order is the strength used to pick one
/// mention per line and to sort possible callers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// `x = Owner.name` / `x = name`: an alias the resolver does not follow.
    Alias,
    /// `name(...)` not bound by the resolver (alias, import, scope).
    Call,
    /// `obj.name(...)` with a receiver the resolver could not type.
    MemberCall,
    /// `'name'` as a whole string literal: getattr, registries, dispatch tables.
    StringKey,
    /// The name passed or stored as a value (callback, registry, `obj.name`).
    ValueRef,
    /// `from m import name` / `import name as x`: binds, does not call.
    Import,
    /// Another definition of the same name (an override, a sibling class).
    Definition,
    /// Never found by the scan: a mention the caller found by searching for
    /// the name itself, for a language whose calls the graph cannot follow.
    NameMatch,
}

impl Kind {
    fn counts_as_caller(self) -> bool {
        !matches!(self, Kind::Import | Kind::Definition)
    }

    fn words(self) -> &'static str {
        match self {
            Kind::Alias => "alias assignment",
            Kind::Call => "call by bare name not bound by the resolver (alias, import or scope)",
            Kind::MemberCall => {
                "member call with an untyped receiver (may be another class's member)"
            }
            Kind::StringKey => {
                "string literal equal to the name (getattr, registry or dispatch table)"
            }
            Kind::ValueRef => "name used as a value (callback, registry, attribute access)",
            Kind::Import => "import",
            Kind::Definition => "another definition of the same name",
            Kind::NameMatch => "mention of the name",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Mention {
    pub file: String,
    pub line: usize,
    pub kind: Kind,
    pub text: String,
    /// For `Kind::Alias` / `import … as x`: the alias name.
    pub alias: Option<String>,
    /// For a mention found by following an alias: the alias name.
    pub via: Option<String>,
}

/// The entity holding mentions the graph could not resolve.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PossibleCaller {
    /// `Owner.name`, or `<module level>`.
    pub name: String,
    pub kind: String,
    pub file: String,
    /// The entity's first line (0 at module level).
    pub line: usize,
    pub sites: Vec<Site>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Site {
    pub kind: Kind,
    pub line: usize,
    /// For a mention of an alias of the name: the alias.
    #[serde(skip_serializing)]
    pub via: Option<String>,
}

/// docs/json.md says what each means. In alphabetical order, which is the order
/// that reasons from decorators are listed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasonCode {
    Alias,
    Attribute,
    Constructor,
    Dispatch,
    DynamicGetattr,
    NameSearch,
    NotChecked,
    Registered,
    StringKeys,
    Textual,
    UnresolvedCalls,
    UntypedMemberCalls,
    ValueRefs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Reason {
    pub code: ReasonCode,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    /// None when the caller set is complete.
    pub incomplete_because: Vec<Reason>,
    pub possible_callers: Vec<PossibleCaller>,
}

impl Verdict {
    pub fn complete(&self) -> bool {
        self.incomplete_because.is_empty()
    }
}

/// Byte class of a source position.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Code,
    Comment,
    Str,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Family {
    Python,
    /// Ruby, Perl and similar: `#` comments.
    Hash,
    /// `#` comments, and commands called without brackets.
    Shell,
    CLike,
    Rust,
    /// Config that names code (handlers, scripts): a name in it counts as a
    /// string key, whatever the syntax.
    Data,
    Other,
}

fn family(path: &str, language: Option<Language>) -> Family {
    // A language of ours decides by its own extension, so that one chosen by
    // `.gitattributes` or a `#!` line counts; other files go by theirs.
    let extension = language
        .and_then(|language| language.info().extensions.first().copied())
        .or_else(|| path.rsplit_once('.').map(|(_, extension)| extension));
    match extension.unwrap_or_default() {
        "py" | "pyi" | "pyx" => Family::Python,
        "rb" | "pl" | "r" | "ex" | "exs" => Family::Hash,
        "sh" | "bash" => Family::Shell,
        "rs" => Family::Rust,
        "json" | "jsonc" | "yml" | "yaml" | "toml" => Family::Data,
        "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "go" | "java" | "kt" | "kts" | "c" | "h"
        | "cc" | "cpp" | "hpp" | "cs" | "swift" | "scala" | "dart" | "php" | "vue" | "svelte" => {
            Family::CLike
        }
        _ => Family::Other,
    }
}

/// Per-byte classes plus string-literal content spans.
struct Lexed {
    class: Vec<Class>,
    /// (content start, content end) of each string literal.
    strings: Vec<(usize, usize)>,
}

fn mark(class: &mut [Class], range: Range<usize>, value: Class) {
    if let Some(bytes) = class.get_mut(range) {
        bytes.fill(value);
    }
}

fn lex(family: Family, source: &[u8]) -> Lexed {
    let length = source.len();
    let mut class = vec![Class::Code; length];
    let mut strings = Vec::new();
    if matches!(family, Family::Other | Family::Data) {
        return Lexed { class, strings };
    }
    let at = |index: usize| source.get(index).copied();
    let mut index = 0;
    while let Some(byte) = at(index) {
        let line_comment = match family {
            Family::Python | Family::Hash | Family::Shell => byte == b'#',
            Family::CLike | Family::Rust => byte == b'/' && at(index + 1) == Some(b'/'),
            Family::Other | Family::Data => false,
        };
        if line_comment {
            let end = source
                .get(index..)
                .and_then(|rest| rest.iter().position(|&byte| byte == b'\n'))
                .map_or(length, |offset| index + offset);
            mark(&mut class, index..end, Class::Comment);
            index = end;
            continue;
        }
        if matches!(family, Family::CLike | Family::Rust)
            && byte == b'/'
            && at(index + 1) == Some(b'*')
        {
            let start = index;
            index += 2;
            while index < length && !(at(index) == Some(b'*') && at(index + 1) == Some(b'/')) {
                index += 1;
            }
            index = (index + 2).min(length);
            mark(&mut class, start..index, Class::Comment);
            continue;
        }
        let quote = match (family, byte) {
            (_, b'"') => true,
            // Lifetimes and chars: not names.
            (Family::Rust, b'\'') => false,
            (_, b'\'') => true,
            (Family::CLike, b'`') => true,
            _ => false,
        };
        if quote {
            let start = index;
            let triple = family == Family::Python
                && at(index + 1) == Some(byte)
                && at(index + 2) == Some(byte);
            let raw_prefix = family == Family::Python
                && start
                    .checked_sub(1)
                    .and_then(at)
                    .is_some_and(|before| matches!(before, b'r' | b'R'));
            let quote_bytes = [byte];
            let (open_length, close): (usize, &[u8]) = if triple {
                (3, if byte == b'"' { b"\"\"\"" } else { b"'''" })
            } else {
                (1, &quote_bytes)
            };
            index += open_length;
            let content_start = index;
            let mut content_end = length;
            while let Some(current) = at(index) {
                if current == b'\\' && !raw_prefix {
                    index += 2;
                    continue;
                }
                if source
                    .get(index..)
                    .is_some_and(|rest| rest.starts_with(close))
                {
                    content_end = index;
                    index += close.len();
                    break;
                }
                if !triple && byte != b'`' && current == b'\n' {
                    // An unterminated single-line string stops at the line end.
                    content_end = index;
                    break;
                }
                index += 1;
            }
            let end = index.min(length);
            mark(&mut class, start..end, Class::Str);
            strings.push((content_start, content_end.min(length)));
            continue;
        }
        index += 1;
    }
    Lexed { class, strings }
}

/// The runs of identifier bytes of a text, as sorted hashes: a collision
/// only adds a file that `scan_file` reads anyway.
pub(crate) struct Words(Vec<u64>);

impl Words {
    pub(crate) fn of(source: &str) -> Self {
        let mut hashes: Vec<u64> = source
            .split(|character: char| !character.is_ascii() || !is_identifier(character as u8))
            .filter(|word| !word.is_empty())
            .map(Self::hash)
            .collect();
        hashes.sort_unstable();
        hashes.dedup();
        Self(hashes)
    }

    pub(crate) fn hash(word: &str) -> u64 {
        xxh3_64(word.as_bytes())
    }

    /// Whether a word whose `hash` is `hash` is among them.
    pub(crate) fn contains(&self, hash: u64) -> bool {
        self.0.binary_search(&hash).is_ok()
    }
}

/// One byte string of little-endian hashes: postcard writes a `u64` as a
/// varint of up to ten bytes, decoded one at a time.
impl Serialize for Words {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let bytes: Vec<u8> = self.0.iter().flat_map(|hash| hash.to_le_bytes()).collect();
        serializer.serialize_bytes(&bytes)
    }
}

impl<'de> Deserialize<'de> for Words {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let bytes = <&[u8]>::deserialize(deserializer)?;
        let (chunks, rest) = bytes.as_chunks::<8>();
        if !rest.is_empty() {
            return Err(D::Error::invalid_length(bytes.len(), &"whole hashes"));
        }
        let hashes: Vec<u64> = chunks.iter().copied().map(u64::from_le_bytes).collect();
        // `contains` searches them.
        if !hashes.is_sorted() {
            return Err(D::Error::custom("unsorted word hashes"));
        }
        Ok(Self(hashes))
    }
}

fn line_bounds(source: &[u8], at: usize) -> (usize, usize) {
    let start = source
        .get(..at)
        .unwrap_or_default()
        .iter()
        .rposition(|&byte| byte == b'\n')
        .map_or(0, |position| position + 1);
    let end = source
        .get(at..)
        .unwrap_or_default()
        .iter()
        .position(|&byte| byte == b'\n')
        .map_or(source.len(), |position| at + position);
    (start, end)
}

fn previous_non_space(source: &[u8], at: usize, floor: usize) -> Option<u8> {
    source
        .get(floor..at)
        .unwrap_or_default()
        .iter()
        .rev()
        .find(|byte| !byte.is_ascii_whitespace())
        .copied()
}

fn next_non_space(source: &[u8], at: usize) -> Option<u8> {
    source
        .get(at..)
        .unwrap_or_default()
        .iter()
        .find(|byte| !matches!(byte, b' ' | b'\t'))
        .copied()
}

/// `x = …name` (the whole right-hand side is a dotted path ending in the name).
fn alias_lhs(line: &str, name: &str) -> Option<String> {
    let (lhs, rhs) = line.split_once('=')?;
    if rhs.starts_with('=')
        || lhs.ends_with(['!', '<', '>', '=', '+', '-', '*', '/', '|', '&', '%', ':'])
    {
        return None;
    }
    let lhs = lhs.trim();
    let lhs = lhs
        .strip_prefix("const ")
        .or_else(|| lhs.strip_prefix("let "))
        .or_else(|| lhs.strip_prefix("var "))
        .unwrap_or(lhs)
        .trim();
    let rhs = rhs.trim().trim_end_matches(';').trim();
    let rhs_ok =
        (rhs == name || rhs.ends_with(&format!(".{name}")) || rhs.ends_with(&format!("::{name}")))
            && rhs
                .bytes()
                .all(|byte| is_identifier(byte) || byte == b'.' || byte == b':');
    let lhs_ok = !lhs.is_empty() && lhs.bytes().all(|byte| is_identifier(byte) || byte == b'.');
    (rhs_ok && lhs_ok).then(|| lhs.rsplit('.').next().unwrap_or(lhs).to_owned())
}

/// `from m import name as x`, `import name as x`, `use a::name as x;`, `{ name as x }`.
fn import_alias(line: &str, name: &str) -> Option<String> {
    let pattern = format!("{name} as ");
    let at = line.find(&pattern)?;
    let rest = line.get(at + pattern.len()..)?;
    let alias: String = rest
        .bytes()
        .take_while(|&byte| is_identifier(byte))
        .map(char::from)
        .collect();
    (!alias.is_empty()).then_some(alias)
}

/// What the name at `at..end` of a shell script is: nothing when it is part of
/// a longer word (`lib/log.sh`) or a variable (`$log`), a definition (`log()`,
/// `function log`), a call where a command goes, else a value
/// (`trap log EXIT`).
fn shell_mention(source: &str, at: usize, end: usize, line_start: usize) -> Option<Kind> {
    let bytes = source.as_bytes();
    let in_word = |byte: &u8| byte.is_ascii_alphanumeric() || b"_./-$".contains(byte);
    let before = source.get(line_start..at).unwrap_or_default();
    if before.as_bytes().last().is_some_and(in_word)
        || bytes.get(end).is_some_and(in_word)
        || before.ends_with("${")
    {
        return None;
    }
    let before = before.trim_end();
    let after = source.get(end..).unwrap_or_default().trim_start();
    let ends_with_word = |word: &str| {
        before
            .strip_suffix(word)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with([' ', '\t', ';', '&', '|']))
    };
    if ends_with_word("function") || after.starts_with("()") {
        return Some(Kind::Definition);
    }
    let command_position = before.is_empty()
        || before.ends_with([';', '&', '|', '(', '{', '`', '!'])
        || ["then", "do", "else", "if", "elif", "while", "until"]
            .into_iter()
            .any(ends_with_word);
    Some(if command_position {
        Kind::Call
    } else {
        Kind::ValueRef
    })
}

fn is_import_line(trimmed: &str) -> bool {
    trimmed.starts_with("from ")
        || trimmed.starts_with("import ")
        || trimmed.starts_with("use ")
        || trimmed.starts_with("export {")
        || trimmed.starts_with("export *")
        || (trimmed.contains("require(") && trimmed.contains("const "))
}

/// Classify every mention of `name` in one file, but for those at the offsets
/// that `is_known` says are another's. One mention per line, the strongest
/// kind on that line.
pub(crate) fn scan_file(
    path: &str,
    source: &str,
    name: &str,
    languages: &Languages,
    is_known: impl Fn(usize) -> bool,
) -> Vec<Mention> {
    let bytes = source.as_bytes();
    let mut found = occurrences(bytes, name);
    found.retain(|&at| !is_known(at));
    if found.is_empty() {
        return Vec::new();
    }
    let language = languages.lookup_text(path, bytes);
    // A manifest in no language of ours (`go.mod`) names no code.
    if language.is_none() && languages.is_manifest(path) {
        return Vec::new();
    }
    let family = family(path, language);
    let lexed = lex(family, bytes);
    let mut by_line: BTreeMap<usize, Mention> = BTreeMap::new();
    let mut line_number = 1;
    let mut scanned_to = 0;
    for at in found {
        let passed = bytes.get(scanned_to..at).unwrap_or_default();
        line_number += memchr::memchr_iter(b'\n', passed).count();
        scanned_to = at;
        let (line_start, line_end) = line_bounds(bytes, at);
        let Some(line_text) = source.get(line_start..line_end) else {
            continue;
        };
        let trimmed = line_text.trim_start();
        let kind = match lexed.class.get(at) {
            None | Some(Class::Comment) => continue,
            Some(Class::Str) => {
                let whole = lexed
                    .strings
                    .iter()
                    .any(|&(start, end)| start == at && end == at + name.len());
                if !whole {
                    // Prose in a docstring or message.
                    continue;
                }
                Kind::StringKey
            }
            Some(Class::Code) if family == Family::Shell => {
                match shell_mention(source, at, at + name.len(), line_start) {
                    Some(kind) => kind,
                    None => continue,
                }
            }
            Some(Class::Code) if family == Family::Data => {
                if trimmed.starts_with('#') {
                    continue;
                }
                Kind::StringKey
            }
            Some(Class::Code) => {
                let previous = previous_non_space(bytes, at, line_start);
                let next = next_non_space(bytes, at + name.len());
                let before = source.get(line_start..at).unwrap_or_default();
                let before_trimmed = before.trim_end();
                if is_import_line(trimmed)
                    || language
                        .and_then(|language| language.graph())
                        .is_some_and(|graph| graph.is_import_line(trimmed))
                {
                    Kind::Import
                } else if ["def", "class", "fn", "function", "func", "async def"]
                    .iter()
                    .any(|keyword| before_trimmed.ends_with(keyword))
                {
                    Kind::Definition
                } else if alias_lhs(line_text, name).is_some()
                    && !before.contains(name)
                    && line_text.trim_end().ends_with(name)
                {
                    Kind::Alias
                } else if next == Some(b'=')
                    && source.get(at + name.len()..).is_some_and(|rest| {
                        let rest = rest.trim_start();
                        rest.starts_with('=') && !rest.starts_with("==")
                    })
                    && alias_lhs(line_text, name).is_some()
                {
                    // The left-hand side of `name = Owner.name`: the right-hand
                    // mention classifies the line.
                    continue;
                } else if previous == Some(b'.')
                    || (previous == Some(b':') && before_trimmed.ends_with("::"))
                {
                    if next == Some(b'(') {
                        Kind::MemberCall
                    } else {
                        Kind::ValueRef
                    }
                } else if previous != Some(b'@') && next == Some(b'(') {
                    Kind::Call
                } else {
                    Kind::ValueRef
                }
            }
        };
        let alias = match kind {
            Kind::Alias => alias_lhs(line_text, name),
            Kind::Import => import_alias(line_text, name),
            _ => None,
        };
        let mention = Mention {
            file: path.to_owned(),
            line: line_number,
            kind,
            text: line_text.trim().chars().take(160).collect(),
            alias,
            via: None,
        };
        if by_line
            .get(&line_number)
            .is_none_or(|old| old.kind > mention.kind)
        {
            by_line.insert(line_number, mention);
        }
    }
    by_line.into_values().collect()
}

/// Decorators written on (or just above) a definition's first line.
pub(crate) fn decorators(source: &str, start_line: usize) -> Vec<String> {
    let lines: Vec<&str> = source.lines().collect();
    if start_line == 0 || start_line > lines.len() {
        return Vec::new();
    }
    let is_decorator = |line: &&&str| line.trim_start().starts_with('@');
    let mut found = Vec::new();
    // The entity span may or may not include its decorators.
    let mut index = start_line - 1;
    while let Some(line) = lines.get(index).filter(is_decorator) {
        found.push(line.trim().to_owned());
        index += 1;
    }
    let mut above = start_line - 1;
    while let Some(line) = above
        .checked_sub(1)
        .and_then(|index| lines.get(index))
        .filter(is_decorator)
    {
        found.push(line.trim().to_owned());
        above -= 1;
    }
    found
}

/// A decorator that routes calls through a registry, dispatcher, framework or
/// attribute access rather than a direct call by name.
fn routing_decorator(decorator: &str) -> Option<(ReasonCode, &'static str)> {
    let head = decorator.trim_start_matches('@');
    let head = head.split('(').next().unwrap_or(head);
    let last = head.rsplit('.').next().unwrap_or(head);
    match last {
        "dispatch" | "multimethod" | "multidispatch" => Some((
            ReasonCode::Dispatch,
            "reached through the dispatcher, which picks a registration by argument types at runtime",
        )),
        "register" | "register_lookup" | "register_function" | "register_type" => Some((
            ReasonCode::Registered,
            "registered with a registry and invoked through it",
        )),
        "singledispatch" | "singledispatchmethod" => Some((
            ReasonCode::Dispatch,
            "single-dispatch generic: registrations are reached through it",
        )),
        "overload" => Some((
            ReasonCode::Dispatch,
            "typing overload: the runtime implementation is another definition",
        )),
        "receiver" | "connect" | "listens_for" | "hookimpl" | "hookspec" => Some((
            ReasonCode::Registered,
            "a signal or hook handler, invoked by the framework",
        )),
        "route" | "get" | "post" | "put" | "delete" | "patch" | "websocket" | "api_view"
        | "action" => Some((
            ReasonCode::Registered,
            "a route or view handler, invoked by the framework",
        )),
        "property" | "cached_property" | "setter" | "getter" | "deleter" | "classproperty" => {
            Some((
                ReasonCode::Attribute,
                "a property: read as `obj.name`, not called",
            ))
        }
        "fixture" => Some((
            ReasonCode::Registered,
            "a pytest fixture, injected by parameter name",
        )),
        _ => None,
    }
}

/// `getattr(x, 'prefix' + …)`, `getattr(x, f'prefix{…}')`, `getattr(x,
/// 'prefix%s' % …)`: the literal prefixes a computed attribute name starts
/// with, and their lines.
pub(crate) fn dynamic_prefixes(pattern: &Regex, source: &str) -> Vec<(String, usize)> {
    if !source.contains("getattr(") && !source.contains("hasattr(") {
        return Vec::new();
    }
    let mut found = Vec::new();
    for (index, line) in source.lines().enumerate() {
        if !line.contains("attr(") {
            continue;
        }
        for captures in pattern.captures_iter(line) {
            if let Some(prefix) = captures.get(1) {
                found.push((prefix.as_str().to_owned(), index + 1));
            }
        }
    }
    found
}

pub(crate) const DYNAMIC_PATTERN: &str = r#"(?:getattr|hasattr)\(\s*[^,()]+,\s*(?:[fFrR]{1,2})?['"]([A-Za-z_][A-Za-z0-9_]*)(?:\{|%s|['"]\s*(?:\+|%|\.format))"#;

/// The definition under assessment.
pub(crate) struct Target<'a> {
    pub name: &'a str,
    pub file: &'a str,
    pub span: (usize, usize),
    pub decorators: Vec<String>,
    /// The owning class, for constructors (`__init__`, `__new__`).
    pub owner: Option<&'a str>,
}

/// An entity that encloses a line, for grouping possible callers.
pub(crate) struct Enclosing {
    pub display: String,
    pub entity_type: String,
    pub start_line: usize,
}

/// A dynamic attribute lookup: prefix, file, line.
pub(crate) type DynamicPrefix = (String, String, usize);

/// Build the verdict.
///
/// - `mentions`: every mention of the name in the corpus (`scan_file`);
/// - `alias_mentions`: mentions of alias names found one hop out, with `via` set;
/// - `resolved`: the resolved callers' spans `(file, start, end)`;
/// - `dynamic`: `dynamic_prefixes` over the corpus;
/// - `not_checked`: a reason the scan could not run or was capped.
pub(crate) fn assess(
    target: &Target<'_>,
    mentions: &[Mention],
    alias_mentions: &[Mention],
    resolved: &[(&str, usize, usize)],
    dynamic: &[DynamicPrefix],
    not_checked: Option<String>,
    enclosing: impl Fn(&str, usize) -> Option<Enclosing>,
) -> Verdict {
    let explained = |mention: &Mention| {
        (mention.file == target.file
            && mention.line >= target.span.0
            && mention.line <= target.span.1)
            || resolved.iter().any(|&(file, start, end)| {
                file == mention.file && mention.line >= start && mention.line <= end
            })
    };
    let unexplained: Vec<&Mention> = mentions
        .iter()
        .chain(alias_mentions)
        .filter(|mention| mention.kind.counts_as_caller() && !explained(mention))
        .collect();
    let mut reasons: Vec<Reason> = Vec::new();
    // Aliases first: they explain the bare calls that follow.
    let aliases: BTreeSet<String> = mentions
        .iter()
        .filter(|mention| {
            mention.kind == Kind::Alias || (mention.kind == Kind::Import && mention.alias.is_some())
        })
        .map(|mention| format!("`{}` at {}:{}", mention.text, mention.file, mention.line))
        .collect();
    if !aliases.is_empty() {
        let listed: Vec<String> = aliases.iter().take(3).cloned().collect();
        reasons.push(Reason {
            code: ReasonCode::Alias,
            detail: format!(
                "{} alias(es) of `{}` the resolver does not follow: {}{}",
                aliases.len(),
                target.name,
                listed.join("; "),
                if aliases.len() > 3 { " …" } else { "" }
            ),
        });
    }
    let mut by_kind: BTreeMap<Kind, usize> = BTreeMap::new();
    for mention in &unexplained {
        *by_kind.entry(mention.kind).or_default() += 1;
    }
    for (kind, count) in &by_kind {
        let code = match kind {
            // An alias has its reason above, and the others are no callers.
            Kind::Alias | Kind::Import | Kind::Definition | Kind::NameMatch => continue,
            Kind::Call => ReasonCode::UnresolvedCalls,
            Kind::MemberCall => ReasonCode::UntypedMemberCalls,
            Kind::StringKey => ReasonCode::StringKeys,
            Kind::ValueRef => ReasonCode::ValueRefs,
        };
        reasons.push(Reason {
            code,
            detail: format!("{count} {}", kind.words()),
        });
    }
    // One reason per decorator head (`@dispatch` on 15 registrations is one fact).
    let mut by_head: BTreeMap<(ReasonCode, String), (usize, &'static str, String)> =
        BTreeMap::new();
    for decorator in &target.decorators {
        if let Some((code, why)) = routing_decorator(decorator) {
            let before = |separator| {
                decorator
                    .split(separator)
                    .next()
                    .unwrap_or(decorator)
                    .trim()
                    .to_owned()
            };
            by_head
                .entry((code, before('(')))
                .or_insert((0, why, before('#')))
                .0 += 1;
        }
    }
    for ((code, head), (count, why, example)) in by_head {
        let detail = if count == 1 {
            format!("`{example}`: {why}")
        } else {
            format!("`{head}` on {count} registrations (e.g. `{example}`): {why}")
        };
        reasons.push(Reason { code, detail });
    }
    if let Some(owner) = target.owner
        && matches!(target.name, "__init__" | "__new__" | "constructor")
    {
        reasons.push(Reason {
            code: ReasonCode::Constructor,
            detail: format!(
                "`{}` runs on every construction `{owner}(...)` (and of its subclasses), which the call graph does not follow",
                target.name
            ),
        });
    }
    let dynamic_hits: Vec<&DynamicPrefix> = dynamic
        .iter()
        .filter(|(prefix, _, _)| {
            !prefix.is_empty() && target.name.starts_with(prefix.as_str()) && target.name != prefix
        })
        .collect();
    if let Some((prefix, file, line)) = dynamic_hits.first() {
        let more = if dynamic_hits.len() > 1 {
            format!(" (+{} more)", dynamic_hits.len() - 1)
        } else {
            String::new()
        };
        reasons.push(Reason {
            code: ReasonCode::DynamicGetattr,
            detail: format!(
                "computed attribute lookup `getattr(…, '{prefix}' + …)` at {file}:{line}{more} can reach `{}` with no mention of its name",
                target.name
            ),
        });
    }
    if let Some(why) = not_checked {
        reasons.push(Reason {
            code: ReasonCode::NotChecked,
            detail: why,
        });
    }

    let mut groups: BTreeMap<(String, usize, String), PossibleCaller> = BTreeMap::new();
    for mention in &unexplained {
        let (display, entity_type, start_line) = match enclosing(&mention.file, mention.line) {
            Some(holder) => (holder.display, holder.entity_type, holder.start_line),
            None => ("<module level>".to_owned(), "module".to_owned(), 0),
        };
        groups
            .entry((mention.file.clone(), start_line, display.clone()))
            .or_insert_with(|| PossibleCaller {
                name: display,
                kind: entity_type,
                file: mention.file.clone(),
                line: start_line,
                sites: Vec::new(),
            })
            .sites
            .push(Site {
                kind: mention.kind,
                line: mention.line,
                via: mention.via.clone(),
            });
    }
    let mut possible: Vec<PossibleCaller> = groups.into_values().collect();
    // Aliases and calls first (most actionable), nearest to the definition
    // first (same file, same directory, same top-level package), then by file.
    fn directory(file: &str) -> &str {
        file.rsplit_once('/').map_or("", |(directory, _)| directory)
    }
    fn top(file: &str) -> &str {
        file.split('/').next().unwrap_or("")
    }
    let distance = |file: &str| -> u8 {
        if file == target.file {
            0
        } else if directory(file) == directory(target.file) {
            1
        } else if top(file) == top(target.file)
            && file.matches('/').count() > 0
            && directory(file).starts_with(directory(directory(target.file)))
        {
            2
        } else {
            3
        }
    };
    possible.sort_by_cached_key(|caller| {
        (
            caller.sites.iter().map(|site| site.kind).min(),
            distance(&caller.file),
            caller.file.clone(),
            caller.line,
        )
    });
    Verdict {
        incomplete_because: reasons,
        possible_callers: possible,
    }
}

/// Follow aliases one hop: for every `x = …name` / `import name as x` with
/// `x != name`, the mentions of `x` in the alias's file, tagged `via`.
pub(crate) fn alias_hop(
    mentions: &[Mention],
    name: &str,
    mut scan: impl FnMut(&str, &str) -> Vec<Mention>,
) -> Vec<Mention> {
    let mut found = Vec::new();
    let mut done = BTreeSet::new();
    for mention in mentions {
        let Some(alias) = mention.alias.as_deref() else {
            continue;
        };
        if alias == name
            || !done.insert((
                alias.to_owned(),
                mention.kind == Kind::Import,
                mention.file.clone(),
            ))
        {
            continue;
        }
        // An alias is a binding in its file (a module global, a local, an
        // import): follow it there; importers re-bind and are found by name.
        for mut hop in scan(alias, &mention.file) {
            if (hop.file == mention.file && hop.line == mention.line)
                || matches!(hop.kind, Kind::Definition | Kind::Import)
            {
                continue;
            }
            hop.via = Some(alias.to_owned());
            found.push(hop);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use semdiff_test_support::every_language;

    const PERMUTATIONS: &str = r#"class Permutation(object):
    def __new__(cls, *args):
        return _af_new(list(args))

    @staticmethod
    def _af_new(perm):
        """Internally `_af_new` is used. _af_new(x) builds."""
        p = object.__new__(Permutation)
        return p

    def rmul(self):
        # _af_new is fast
        return _af_new([2])

_af_new = Permutation._af_new
REG = {'_af_new': Permutation._af_new}
"#;

    fn kinds(mentions: &[Mention]) -> Vec<(usize, Kind)> {
        mentions
            .iter()
            .map(|mention| (mention.line, mention.kind))
            .collect()
    }

    #[test]
    fn classifies_alias_calls_strings_and_skips_prose() {
        let mentions = scan_file("p.py", PERMUTATIONS, "_af_new", &every_language(), |_| {
            false
        });
        assert_eq!(
            kinds(&mentions),
            [
                (3, Kind::Call),
                (6, Kind::Definition),
                (13, Kind::Call),
                (15, Kind::Alias),
                (16, Kind::StringKey)
            ]
        );
        assert_eq!(
            mentions.get(3).and_then(|mention| mention.alias.as_deref()),
            Some("_af_new")
        );
    }

    #[test]
    fn verdict_lists_alias_callers_and_is_incomplete() {
        let mentions = scan_file("p.py", PERMUTATIONS, "_af_new", &every_language(), |_| {
            false
        });
        let target = Target {
            name: "_af_new",
            file: "p.py",
            span: (5, 9),
            decorators: vec!["@staticmethod".to_owned()],
            owner: Some("Permutation"),
        };
        let verdict = assess(&target, &mentions, &[], &[], &[], None, |_, line| {
            Some(Enclosing {
                display: format!("line{line}"),
                entity_type: "function".to_owned(),
                start_line: line,
            })
        });
        assert!(!verdict.complete());
        let codes: Vec<ReasonCode> = verdict
            .incomplete_because
            .iter()
            .map(|reason| reason.code)
            .collect();
        assert_eq!(
            codes,
            [
                ReasonCode::Alias,
                ReasonCode::UnresolvedCalls,
                ReasonCode::StringKeys
            ]
        );
        let sites: usize = verdict
            .possible_callers
            .iter()
            .map(|caller| caller.sites.len())
            .sum();
        assert_eq!(sites, 4);
    }

    #[test]
    fn resolved_callers_explain_their_mentions() {
        let source = "def target():\n    return 1\n\ndef a():\n    return target()\n";
        let mentions = scan_file("m.py", source, "target", &every_language(), |_| false);
        let target = Target {
            name: "target",
            file: "m.py",
            span: (1, 2),
            decorators: Vec::new(),
            owner: None,
        };
        let verdict = assess(
            &target,
            &mentions,
            &[],
            &[("m.py", 4, 5)],
            &[],
            None,
            |_, _| None,
        );
        assert!(verdict.complete(), "{:?}", verdict.incomplete_because);
    }

    #[test]
    fn unexplained_mentions_group_by_enclosing_entity_calls_first() {
        let source = "function target() {}\nconst table = { a: target };\nfunction user() {\n  target();\n  other.target();\n}\n";
        let mentions = scan_file("a.ts", source, "target", &every_language(), |_| false);
        let target = Target {
            name: "target",
            file: "a.ts",
            span: (1, 1),
            decorators: Vec::new(),
            owner: None,
        };
        let verdict = assess(&target, &mentions, &[], &[], &[], None, |_, line| {
            (3..=6).contains(&line).then(|| Enclosing {
                display: "user".to_owned(),
                entity_type: "function".to_owned(),
                start_line: 3,
            })
        });
        let site = |line, kind| Site {
            line,
            kind,
            via: None,
        };
        assert_eq!(
            verdict.possible_callers,
            [
                PossibleCaller {
                    name: "user".to_owned(),
                    kind: "function".to_owned(),
                    file: "a.ts".to_owned(),
                    line: 3,
                    sites: vec![site(4, Kind::Call), site(5, Kind::MemberCall)],
                },
                PossibleCaller {
                    name: "<module level>".to_owned(),
                    kind: "module".to_owned(),
                    file: "a.ts".to_owned(),
                    line: 0,
                    sites: vec![site(2, Kind::ValueRef)],
                },
            ]
        );
    }

    #[test]
    fn dynamic_getattr_prefix() -> anyhow::Result<()> {
        let pattern = Regex::new(DYNAMIC_PATTERN)?;
        let source = "def rewrite(self, n):\n    return getattr(self, '_eval_rewrite_as_' + n)()\n";
        assert_eq!(
            dynamic_prefixes(&pattern, source),
            [("_eval_rewrite_as_".to_owned(), 2)]
        );
        let source = "x = getattr(obj, f'_eval_is_{name}', None)\n";
        assert_eq!(
            dynamic_prefixes(&pattern, source),
            [("_eval_is_".to_owned(), 1)]
        );
        let target = Target {
            name: "_eval_is_positive",
            file: "b.py",
            span: (1, 2),
            decorators: Vec::new(),
            owner: None,
        };
        let dynamic = [("_eval_is_".to_owned(), "c.py".to_owned(), 1)];
        let verdict = assess(&target, &[], &[], &[], &dynamic, None, |_, _| None);
        let codes: Vec<ReasonCode> = verdict
            .incomplete_because
            .iter()
            .map(|reason| reason.code)
            .collect();
        assert_eq!(codes, [ReasonCode::DynamicGetattr]);
        Ok(())
    }

    #[test]
    fn decorators_above_or_on_the_span() {
        let source = "@dispatch(Set, Set)\ndef is_subset_sets(a, b):\n    pass\n";
        assert_eq!(decorators(source, 2), ["@dispatch(Set, Set)"]);
        assert_eq!(decorators(source, 1), ["@dispatch(Set, Set)"]);
        assert!(routing_decorator("@dispatch(Set, Set)").is_some());
        assert!(routing_decorator("@staticmethod").is_none());
        assert!(routing_decorator("@is_subset_sets.register(A, B)").is_some());
    }

    #[test]
    fn js_comments_and_template_strings() {
        let source = "// foo() here\nconst x = `foo`;\n/* foo */ foo();\nobj.foo(1);\n";
        assert_eq!(
            kinds(&scan_file("a.ts", source, "foo", &every_language(), |_| {
                false
            })),
            [(2, Kind::StringKey), (3, Kind::Call), (4, Kind::MemberCall)]
        );
    }

    #[test]
    fn rust_lifetimes_are_not_strings() {
        let source = "fn f<'a>(x: &'a str) { foo(x) }\n// foo\n";
        assert_eq!(
            kinds(&scan_file("a.rs", source, "foo", &every_language(), |_| {
                false
            })),
            [(1, Kind::Call)]
        );
    }

    #[test]
    fn a_manifest_that_is_no_code_mentions_nothing() {
        let scan = |path| scan_file(path, "module foo\n", "foo", &every_language(), |_| false);
        assert!(scan("go.mod").is_empty());
        assert_eq!(kinds(&scan("notes.txt")).len(), 1);
    }

    #[test]
    fn a_shell_command_is_a_call_and_a_path_is_no_mention() {
        let source = "log() {\n  :\n}\nfunction log { :; }\nsource lib/log.sh\nlog hi\nok && log hi\nif log; then :; fi\ntrap log EXIT\necho \"$log\" # log\n";
        assert_eq!(
            kinds(&scan_file(
                "run.sh",
                source,
                "log",
                &every_language(),
                |_| false
            )),
            [
                (1, Kind::Definition),
                (4, Kind::Definition),
                (6, Kind::Call),
                (7, Kind::Call),
                (8, Kind::Call),
                (9, Kind::ValueRef),
            ]
        );
    }

    #[test]
    fn unknown_languages_are_not_lexed() {
        let source = "-- foo() in a comment\nlocal x = foo\n";
        assert_eq!(
            kinds(&scan_file(
                "a.lua",
                source,
                "foo",
                &every_language(),
                |_| false
            )),
            [(1, Kind::Call), (2, Kind::ValueRef)]
        );
    }

    #[test]
    fn import_alias_hop() {
        let source = "from p import _af_new as mk\n\ndef g():\n    return mk([1])\n";
        let mentions = scan_file("g.py", source, "_af_new", &every_language(), |_| false);
        assert_eq!(kinds(&mentions), [(1, Kind::Import)]);
        assert_eq!(
            mentions
                .first()
                .and_then(|mention| mention.alias.as_deref()),
            Some("mk")
        );
        let hop = alias_hop(&mentions, "_af_new", |alias, file| {
            assert_eq!(file, "g.py");
            scan_file("g.py", source, alias, &every_language(), |_| false)
        });
        let found: Vec<(usize, Option<&str>)> = hop
            .iter()
            .map(|mention| (mention.line, mention.via.as_deref()))
            .collect();
        assert_eq!(found, [(4, Some("mk"))]);
    }
}
