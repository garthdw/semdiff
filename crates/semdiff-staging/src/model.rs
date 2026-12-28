use std::fmt;
use std::ops::RangeInclusive;

use serde::Serialize;

/// One side of a diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Side {
    Old,
    New,
}

impl Side {
    pub const BOTH: [Self; 2] = [Self::Old, Self::New];

    #[must_use]
    pub fn other(self) -> Self {
        self.pick(Self::New, Self::Old)
    }

    pub fn pick<T>(self, old: T, new: T) -> T {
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
pub struct Sides<T> {
    pub old: T,
    pub new: T,
}

impl<T> Sides<T> {
    pub fn of(mut each: impl FnMut(Side) -> T) -> Self {
        Self {
            old: each(Side::Old),
            new: each(Side::New),
        }
    }

    pub fn get(&self, side: Side) -> &T {
        side.pick(&self.old, &self.new)
    }

    pub fn get_mut(&mut self, side: Side) -> &mut T {
        side.pick(&mut self.old, &mut self.new)
    }
}

/// 1-based inclusive lines on each side (old, new).
pub type LinePair = (Option<RangeInclusive<usize>>, Option<RangeInclusive<usize>>);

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

#[derive(Debug, Clone, Serialize)]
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
    /// The old and the new lines are the two ends of a move.
    #[serde(skip)]
    pub moved: bool,
}

impl ChangeUnit {
    pub fn lines(&self) -> LinePair {
        (
            self.old_lines.map(LineRange::inclusive),
            self.new_lines.map(LineRange::inclusive),
        )
    }
}

/// One aligned stretch of an entity's (or module's) container, in rendering
/// order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Segment<'a> {
    pub kind: SegmentKind<'a>,
    /// 1-based inclusive lines on the old side, if present.
    pub old_lines: Option<LineRange>,
    /// 1-based inclusive lines on the new side, if present.
    pub new_lines: Option<LineRange>,
    /// The entity that owns/stages this segment.
    pub owner: Option<&'a str>,
    /// 1-based change unit within `owner`, when staged as a unit.
    pub unit: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentKind<'a> {
    Edited,
    /// Each end of a move is its own entry, already in rendering order.
    Moved {
        side: Side,
    },
    Kept,
    Blank,
    Delimiter,
    /// Child entity slot inside this container, replacing `nested_lines` /
    /// `changed_inside` lookup.
    Child {
        entity: &'a str,
    },
}

/// A hazard of staging something. docs/json.md lists the fields.
#[derive(Debug, Clone, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum StagingWarning {
    /// `unit` uses an identifier that `related_unit` introduces.
    UsesIntroduced(UnitDependency),
    /// `unit` removes an identifier that `related_unit` still uses.
    RemovesStillUsed(UnitDependency),
    /// Staging `unit` alone (the whole entity when absent) leaves a syntax
    /// error in the index that neither side has.
    SyntaxError {
        #[serde(skip_serializing_if = "Option::is_none")]
        unit: Option<usize>,
        message: String,
    },
    /// The file cannot be staged entity by entity, or, of an entity, a
    /// syntax error keeps it from being staged.
    Unstageable { message: String },
}

/// Two units that share an identifier, so that one needs the other.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnitDependency {
    pub unit: usize,
    pub related_unit: usize,
    /// The entity `related_unit` belongs to, when it is not the same one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub related_entity: Option<String>,
    pub identifier: String,
    pub message: String,
}

/// The line `semdiff patch` prints to stderr for a warning.
impl fmt::Display for StagingWarning {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (kind, message) = match self {
            Self::UsesIntroduced(found) => ("usesIntroduced", &found.message),
            Self::RemovesStillUsed(found) => ("removesStillUsed", &found.message),
            Self::SyntaxError { message, .. } => ("syntaxError", message),
            Self::Unstageable { message } => ("unstageable", message),
        };
        write!(formatter, "warning: {kind}: {message}")
    }
}

impl StagingWarning {
    /// `unit` is `None` for the whole entity.
    pub fn syntax_error(unit: Option<usize>) -> Self {
        let message = match unit {
            Some(unit) => format!("staging only u{unit} leaves a syntax error in the index"),
            None => "staging this entity alone leaves a syntax error in the index".to_owned(),
        };
        Self::SyntaxError { unit, message }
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
        Self::UsesIntroduced(UnitDependency {
            unit: user,
            related_unit: declaring,
            related_entity: module.map(|(id, _)| id.to_owned()),
            identifier: identifier.to_owned(),
            message: format!("u{user} uses `{identifier}`, introduced in u{declaring}{place}"),
        })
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
        Self::RemovesStillUsed(UnitDependency {
            unit: removing,
            related_unit: user,
            related_entity: other.map(str::to_owned),
            identifier: identifier.to_owned(),
            message: format!("u{removing} removes `{identifier}`, still used by u{user}{place}"),
        })
    }
}
