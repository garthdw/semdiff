use std::fmt;
use std::ops::RangeInclusive;

use serde::{Deserialize, Serialize};

pub const SCHEMA_VERSION: u32 = 1;

/// One side of a diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Side {
    Old,
    New,
}

impl Side {
    pub(crate) const BOTH: [Self; 2] = [Self::Old, Self::New];

    pub(crate) fn other(self) -> Self {
        self.pick(Self::New, Self::Old)
    }

    pub(crate) fn pick<T>(self, old: T, new: T) -> T {
        match self {
            Self::Old => old,
            Self::New => new,
        }
    }
}

/// What to do with a change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageDirection {
    /// Add it to the side that lacks it.
    Stage,
    /// Take it away from the side it is on.
    Unstage,
}

/// Something that each side of a diff has.
#[derive(Debug, Default)]
pub(crate) struct Sides<T> {
    pub(crate) old: T,
    pub(crate) new: T,
}

impl<T> Sides<T> {
    pub(crate) fn of(mut each: impl FnMut(Side) -> T) -> Self {
        Self {
            old: each(Side::Old),
            new: each(Side::New),
        }
    }

    pub(crate) fn get(&self, side: Side) -> &T {
        side.pick(&self.old, &self.new)
    }

    pub(crate) fn get_mut(&mut self, side: Side) -> &mut T {
        side.pick(&mut self.old, &mut self.new)
    }
}

/// The id of the module entity of the file at `path`.
pub(crate) fn module_id(path: &str) -> String {
    format!("{path}::module::imports")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum FileStatus {
    Added,
    Deleted,
    Modified,
    Renamed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ChangeKind {
    Added,
    Deleted,
    Modified,
    Renamed,
    Moved,
    FormattingOnly,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityChange {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_id: Option<String>,
    /// Entity type (`function`, `method`, `class`, ...) or `module`
    /// for the synthetic entity holding changes outside any entity.
    pub kind: String,
    pub change: ChangeKind,
    pub renamed: bool,
    pub moved: bool,
    /// Moved to another parent; a parent renamed in place keeps its members.
    /// Not part of the JSON schema.
    #[serde(skip)]
    pub reparented: bool,
    pub formatting_only: bool,
    /// Only the order of an order-insensitive list changed (also
    /// `formatting_only`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub reordered: bool,
    /// The entity (outside its child entities) contains a syntax error on
    /// either side, so there is no token diff: `changed_tokens` is empty and
    /// renderers should fall back to a line diff.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub parse_error: bool,
    /// File path followed by the names of the entity's ancestors and the
    /// entity itself, on the new side (old side for deleted entities).
    pub breadcrumb: Vec<String>,
    /// Present only when it differs from `breadcrumb` (renamed or reparented).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_breadcrumb: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_span: Option<Span>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_span: Option<Span>,
    pub changed_tokens: ChangedTokens,
    /// Sorted, disjoint 1-based lines of other entities inside this one's new
    /// and old span. Not part of the JSON schema.
    #[serde(skip)]
    pub nested_lines: Vec<RangeInclusive<usize>>,
    #[serde(skip)]
    pub old_nested_lines: Vec<RangeInclusive<usize>>,
    /// Of an entity added or deleted whole, the members its nested lines
    /// belong to. Not part of the JSON schema.
    #[serde(skip)]
    pub members: Vec<NestedMember>,
}

/// A member of an entity added or deleted whole that is shown as an entity
/// of its own, on that entity's side.
#[derive(Debug, Clone)]
pub struct NestedMember {
    pub id: String,
    pub name: String,
    pub start_line: usize,
}

/// 1-based inclusive lines on each side (old, new).
pub type LinePair = (Option<RangeInclusive<usize>>, Option<RangeInclusive<usize>>);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Span {
    /// 1-based, inclusive.
    pub start_line: usize,
    pub end_line: usize,
    pub start_byte: usize,
    /// Exclusive.
    pub end_byte: usize,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangedTokens {
    pub old: Vec<TokenRange>,
    pub new: Vec<TokenRange>,
}

/// A run of adjacent changed tokens, including the whitespace between them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenRange {
    pub start_byte: usize,
    pub end_byte: usize,
    /// 1-based.
    pub start_line: usize,
    /// 0-based byte offset within the line.
    pub start_column: usize,
    pub end_line: usize,
    pub end_column: usize,
}

/// What `semdiff entities` prints: the stageable entities of each changed file.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntitiesReport {
    pub schema_version: u32,
    pub files: Vec<StagingFile>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StagingFile {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub status: FileStatus,
    /// False when entities of this file cannot be staged through
    /// `semdiff patch` (unsupported language, binary, syntax errors whose
    /// effect on the entity boundaries is unclear, or an alignment semdiff
    /// could not prove coherent); `warnings` says why. When it is true,
    /// `warnings` says whether syntax errors keep some entities from being
    /// staged.
    pub stageable: bool,
    pub warnings: Vec<StagingWarning>,
    pub entities: Vec<StagingEntity>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StagingEntity {
    pub id: String,
    pub kind: String,
    pub change: ChangeKind,
    pub breadcrumb: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_span: Option<Span>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_span: Option<Span>,
    /// The runs of lines that git's own diff changes inside the entity's
    /// spans, hidden lines included: what an `e` record states for the entity.
    pub lines: Vec<LineRun>,
    /// Empty when the entity can only be staged as a whole (added, deleted,
    /// moved or renamed without a body change).
    pub units: Vec<ChangeUnit>,
    pub warnings: Vec<StagingWarning>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LineRun {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old: Option<LineRange>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new: Option<LineRange>,
}

/// 1-based, inclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LineRange {
    pub start_line: usize,
    pub end_line: usize,
}

impl LineRange {
    pub fn inclusive(self) -> RangeInclusive<usize> {
        self.start_line..=self.end_line
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum UnitKind {
    /// The signature: the entity's text before its body's first statement
    /// and after its last.
    Header,
    /// A run of adjacent changed statements in the body.
    Statements,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeUnit {
    /// 1-based, the `N` of `semdiff patch --unit N`.
    pub index: usize,
    pub kind: UnitKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_lines: Option<LineRange>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_lines: Option<LineRange>,
    /// tree-sitter node kinds of the statements, old then new.
    pub statement_kinds: Vec<String>,
}

impl ChangeUnit {
    pub(crate) fn lines(&self) -> LinePair {
        (
            self.old_lines.map(LineRange::inclusive),
            self.new_lines.map(LineRange::inclusive),
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum WarningKind {
    /// `unit` uses an identifier that `related_unit` introduces.
    UsesIntroduced,
    /// `unit` removes an identifier that `related_unit` still uses.
    RemovesStillUsed,
    /// Staging `unit` alone (the whole entity when absent) leaves a syntax
    /// error in the index that neither side has.
    SyntaxError,
    /// The file cannot be staged entity by entity, or, of an entity, a
    /// syntax error keeps it from being staged.
    Unstageable,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StagingWarning {
    pub kind: WarningKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub related_unit: Option<usize>,
    /// The entity `related_unit` belongs to, when it is not the same one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub related_entity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identifier: Option<String>,
    pub message: String,
}

/// The line `semdiff patch` prints to stderr for a warning.
impl fmt::Display for StagingWarning {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self.kind {
            WarningKind::UsesIntroduced => "usesIntroduced",
            WarningKind::RemovesStillUsed => "removesStillUsed",
            WarningKind::SyntaxError => "syntaxError",
            WarningKind::Unstageable => "unstageable",
        };
        write!(formatter, "warning: {kind}: {}", self.message)
    }
}

impl StagingWarning {
    fn new(kind: WarningKind, message: String) -> Self {
        Self {
            kind,
            unit: None,
            related_unit: None,
            related_entity: None,
            identifier: None,
            message,
        }
    }

    pub(crate) fn unstageable(reason: String) -> Self {
        Self::new(WarningKind::Unstageable, reason)
    }

    /// `unit` is `None` for the whole entity.
    pub(crate) fn syntax_error(unit: Option<usize>) -> Self {
        let message = match unit {
            Some(unit) => format!("staging only u{unit} leaves a syntax error in the index"),
            None => "staging this entity alone leaves a syntax error in the index".to_owned(),
        };
        Self {
            unit,
            ..Self::new(WarningKind::SyntaxError, message)
        }
    }

    /// `module` is the id and display name of the entity holding `declaring`
    /// when it is not the entity of `user`.
    pub(crate) fn uses_introduced(
        user: usize,
        declaring: usize,
        identifier: &str,
        module: Option<(&str, &str)>,
    ) -> Self {
        let place = module.map_or(String::new(), |(_, name)| format!(" of {name}"));
        Self {
            unit: Some(user),
            related_unit: Some(declaring),
            related_entity: module.map(|(id, _)| id.to_owned()),
            identifier: Some(identifier.to_owned()),
            ..Self::new(
                WarningKind::UsesIntroduced,
                format!("u{user} uses `{identifier}`, introduced in u{declaring}{place}"),
            )
        }
    }

    /// `other` names the entity holding `user` when it is not the entity of
    /// `removing`.
    pub(crate) fn removes_still_used(
        removing: usize,
        user: usize,
        identifier: &str,
        other: Option<&str>,
    ) -> Self {
        let place = other.map_or(String::new(), |other| format!(" of {other}"));
        Self {
            unit: Some(removing),
            related_unit: Some(user),
            related_entity: other.map(str::to_owned),
            identifier: Some(identifier.to_owned()),
            ..Self::new(
                WarningKind::RemovesStillUsed,
                format!("u{removing} removes `{identifier}`, still used by u{user}{place}"),
            )
        }
    }
}

/// What a badge says about one entity: direct consumers, direct tests,
/// places that may call it, and whether the counts come from a name search.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImpactSummary {
    pub consumers: usize,
    pub tests: usize,
    pub possible: usize,
    pub approximate: bool,
}

fn plural(count: usize, noun: &str) -> String {
    format!("{count} {noun}{}", if count == 1 { "" } else { "s" })
}

impl ImpactSummary {
    /// The text after `↳ `, or `None` when there is nothing to say.
    pub fn badge(&self, deleted: bool) -> Option<String> {
        let mut parts = Vec::new();
        if self.consumers > 0 {
            let approximate = if self.approximate { "~" } else { "" };
            let still = match (deleted, self.consumers) {
                (false, _) => "",
                (true, 1) => " still references it",
                (true, _) => " still reference it",
            };
            parts.push(format!(
                "{approximate}{}{still}",
                plural(self.consumers, "consumer")
            ));
        }
        if self.tests > 0 {
            parts.push(plural(self.tests, "test"));
        }
        if self.possible > 0 {
            let count = if self.possible > 99 {
                "99+".to_owned()
            } else {
                self.possible.to_string()
            };
            parts.push(format!("{count} possible"));
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }
}

/// `Cart › removeItem<arrow>deleteItem`: the breadcrumb without the path. An
/// entity moved to another parent names both chains, `a › x<arrow>b › x`.
pub(crate) fn chain(entity: &EntityChange, arrow: &str) -> String {
    let names = entity.breadcrumb.get(1..).unwrap_or_default();
    if let Some(old) = moved_from(entity) {
        return format!("{}{arrow}{}", old.join(" › "), names.join(" › "));
    }
    let mut names = names.to_vec();
    if entity.renamed
        && let Some(old_name) = entity.old_breadcrumb.as_ref().and_then(|old| old.last())
        && let Some(name) = names.last_mut()
    {
        *name = format!("{old_name}{arrow}{name}");
    }
    names.join(" › ")
}

/// The old names, its ancestors' first, of an entity moved to another
/// parent.
fn moved_from(entity: &EntityChange) -> Option<&[String]> {
    entity
        .reparented
        .then(|| entity.old_breadcrumb.as_deref()?.get(1..))
        .flatten()
}
