//! Pure rendering of a report to text (optionally ANSI): no I/O.

use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::Hash;
use std::ops::{Range, RangeInclusive};
use std::str::FromStr;

use anyhow::bail;
use osc1717e::{Breadcrumb, Entity, Line, LineKind, Record};
use serde::Deserialize;
use similar::DiffTag;

use crate::highlight::{self, FileHighlights};
use crate::images::{self, Drawing, ImageMode, Picture};
use crate::impact::ImpactSummary;
use crate::languages::{self, Language, LanguagePlugin};
use crate::line_diff::line_diff;
use crate::model::{
    ChangeKind, ChangeUnit, ChangedTokens, EntityChange, FileChange, FileStatus, LinePair,
    LineRange, NestedMember, Report, Span, TokenRange, UnitKind, module_id,
};
use crate::staging::StagePlan;
use crate::tokens::{is_word, patience};
use crate::{FastMap, FastSet, completeness};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    Dark,
    Light,
}

impl FromStr for Theme {
    type Err = anyhow::Error;

    fn from_str(name: &str) -> anyhow::Result<Self> {
        match name {
            "dark" => Ok(Self::Dark),
            "light" => Ok(Self::Light),
            _ => bail!("unknown theme {name}, expected dark or light"),
        }
    }
}

/// The glyphs of the file header's change symbols.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Icons {
    #[default]
    Plain,
    /// Octicons from a Nerd Font.
    Nerd,
}

impl FromStr for Icons {
    type Err = anyhow::Error;

    fn from_str(name: &str) -> anyhow::Result<Self> {
        match name {
            "plain" => Ok(Self::Plain),
            "nerd" => Ok(Self::Nerd),
            _ => bail!("unknown icons {name}, expected plain or nerd"),
        }
    }
}

/// Which lines get syntax highlighting when colour is on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SyntaxMode {
    Off,
    /// Entire new files, entire added entities and dimmed context lines.
    #[default]
    Added,
    /// Everything in `Added`, plus changed lines on subtle red/green
    /// backgrounds.
    All,
}

impl FromStr for SyntaxMode {
    type Err = anyhow::Error;

    fn from_str(name: &str) -> anyhow::Result<Self> {
        match name {
            "off" => Ok(Self::Off),
            "added" => Ok(Self::Added),
            "all" => Ok(Self::All),
            _ => bail!("unknown syntax {name}, expected off, added or all"),
        }
    }
}

/// Which side of a change comes first where both are whole lines.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChangedLines {
    #[default]
    RemovedFirst,
    AddedFirst,
}

impl FromStr for ChangedLines {
    type Err = anyhow::Error;

    fn from_str(name: &str) -> anyhow::Result<Self> {
        match name {
            "removed-first" => Ok(Self::RemovedFirst),
            "added-first" => Ok(Self::AddedFirst),
            _ => bail!("unknown order {name}, expected removed-first or added-first"),
        }
    }
}

/// A colour written `#rrggbb`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct Rgb(pub(crate) u8, pub(crate) u8, pub(crate) u8);

impl TryFrom<String> for Rgb {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        // `from_str_radix` alone would accept a sign: `#+12345`.
        let digits = text.strip_prefix('#').filter(|digits| {
            digits.len() == 6 && digits.chars().all(|digit| digit.is_ascii_hexdigit())
        });
        let channels = digits
            .and_then(|digits| u32::from_str_radix(digits, 16).ok())
            .map(u32::to_be_bytes);
        match channels {
            Some([_, red, green, blue]) => Ok(Self(red, green, blue)),
            _ => Err(format!("invalid colour `{text}`, expected #rrggbb")),
        }
    }
}

impl Rgb {
    pub(crate) fn sgr(self, selector: u8) -> String {
        format!("{selector}8;2;{};{};{}", self.0, self.1, self.2)
    }
}

/// The theme's `default` SGR parameters, or the configured `color` with
/// `selector` 3 (foreground) or 4 (background).
fn overridden(default: Cow<'static, str>, color: Option<Rgb>, selector: u8) -> Cow<'static, str> {
    color.map_or(default, |color| color.sgr(selector).into())
}

/// Replacements for the theme's colours: the foreground tints a whole line,
/// the emphasis is the background of changed tokens. Moved lines and the
/// change words of a moved or renamed entity's header take the moved and
/// renamed foregrounds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Colors {
    pub removed_foreground: Option<Rgb>,
    pub removed_background: Option<Rgb>,
    pub removed_emphasis: Option<Rgb>,
    pub added_foreground: Option<Rgb>,
    pub added_background: Option<Rgb>,
    pub added_emphasis: Option<Rgb>,
    pub moved_foreground: Option<Rgb>,
    pub renamed_foreground: Option<Rgb>,
}

/// Which kinds of entity are shown as one line instead of their body: an
/// entity whose body did not change as just its header (one not collapsed
/// shows its body like a modified entity), a deleted one as its first line
/// and a line count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Collapse {
    pub renamed: bool,
    pub formatting: bool,
    pub moved: bool,
    pub deleted: bool,
}

impl Default for Collapse {
    fn default() -> Self {
        Self {
            renamed: true,
            formatting: true,
            moved: true,
            deleted: false,
        }
    }
}

impl Collapse {
    fn collapses(self, change: ChangeKind) -> bool {
        match change {
            ChangeKind::Renamed => self.renamed,
            ChangeKind::FormattingOnly => self.formatting,
            ChangeKind::Moved => self.moved,
            _ => false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RenderOptions {
    pub color: bool,
    pub theme: Theme,
    pub colors: Colors,
    pub icons: Icons,
    pub collapse: Collapse,
    /// Changed tokens get a background; without it they get the line's colour
    /// and the rest of a line with changed tokens keeps the terminal's.
    pub emphasis: bool,
    /// Syntax-highlight entire new files, entire added entities and context
    /// lines (or all lines with red/green backgrounds) when colour is on.
    pub syntax: SyntaxMode,
    pub changed_lines: ChangedLines,
    /// Columns available for the file header's entity list.
    pub width: usize,
    /// Unchanged lines kept around each change; the rest are elided.
    pub context: usize,
    /// Announce OSC 1717 and state, before each row, which diff line it shows.
    pub osc1717: bool,
    /// The file's header line and its entity list, for a viewer that shows
    /// the path itself. A binary file's header is all it has, so it stays.
    pub file_header: bool,
    /// Consumer badges for the entity headers, by entity id.
    pub impact: HashMap<String, ImpactSummary>,
    /// How an image file is previewed under its header.
    pub images: ImageMode,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            color: false,
            theme: Theme::Dark,
            colors: Colors::default(),
            icons: Icons::Plain,
            collapse: Collapse::default(),
            emphasis: true,
            syntax: SyntaxMode::Added,
            changed_lines: ChangedLines::RemovedFirst,
            width: 120,
            context: 3,
            osc1717: false,
            file_header: true,
            impact: HashMap::new(),
            images: ImageMode::Off,
        }
    }
}

const DIM: &str = "2";
const DEFAULT_FOREGROUND: &str = "39";
const BOLD: &str = "1";

/// SGR parameters: `foreground` tints a whole line, `emphasis` is the
/// background of changed tokens.
struct Tint {
    foreground: Cow<'static, str>,
    emphasis: Cow<'static, str>,
}

impl Tint {
    fn with(self, foreground: Option<Rgb>, emphasis: Option<Rgb>) -> Self {
        Self {
            foreground: overridden(self.foreground, foreground, 3),
            emphasis: overridden(self.emphasis, emphasis, 4),
        }
    }
}

/// A line that only lost tokens keeps the terminal's own colour, so that
/// its struck-through removals are the only colour on it.
const LOST_FOREGROUND: &str = DEFAULT_FOREGROUND;

struct Tints {
    removed: Tint,
    added: Tint,
    moved: Cow<'static, str>,
    renamed: Cow<'static, str>,
}

struct SyntaxBackgrounds {
    removed_line: Cow<'static, str>,
    removed_token: Cow<'static, str>,
    added_line: Cow<'static, str>,
    added_token: Cow<'static, str>,
}

struct Palette {
    removed: Tint,
    added: Tint,
    /// A moved block's lines: faint where it was, full where it is, with the
    /// removed and added emphasis for punctuation a closer changed.
    moved_from: Tint,
    moved_to: Tint,
    moved: Cow<'static, str>,
    renamed: Cow<'static, str>,
    /// Subtle red/green backgrounds for `SyntaxMode::All`.
    syntax_bg: SyntaxBackgrounds,
    /// Changed spans get their tint's emphasis background; otherwise they take
    /// its foreground and the rest of their line the terminal's.
    span_background: bool,
}

impl Palette {
    fn new(theme: Theme, colors: &Colors, emphasis: bool) -> Self {
        let base = match theme {
            Theme::Dark => DARK,
            Theme::Light => LIGHT,
        };
        let (removed_line, removed_token, added_line, added_token) = match theme {
            Theme::Dark => (
                "48;2;139;28;28",
                "48;2;96;34;42",
                "48;2;43;86;55",
                "48;2;36;82;52",
            ),
            Theme::Light => (
                "48;2;255;235;233",
                "48;2;255;206;203",
                "48;2;230;255;236",
                "48;2;172;238;187",
            ),
        };
        let removed_line = overridden(Cow::Borrowed(removed_line), colors.removed_background, 4);
        let added_line = overridden(Cow::Borrowed(added_line), colors.added_background, 4);
        let syntax_bg = SyntaxBackgrounds {
            removed_token: if emphasis {
                overridden(Cow::Borrowed(removed_token), colors.removed_emphasis, 4)
            } else {
                removed_line.clone()
            },
            added_token: if emphasis {
                overridden(Cow::Borrowed(added_token), colors.added_emphasis, 4)
            } else {
                added_line.clone()
            },
            removed_line,
            added_line,
        };
        let removed = base
            .removed
            .with(colors.removed_foreground, colors.removed_emphasis);
        let added = base
            .added
            .with(colors.added_foreground, colors.added_emphasis);
        let moved = overridden(base.moved, colors.moved_foreground, 3);
        Self {
            moved_from: Tint {
                foreground: format!("{DIM};{moved}").into(),
                emphasis: removed.emphasis.clone(),
            },
            moved_to: Tint {
                foreground: moved.clone(),
                emphasis: added.emphasis.clone(),
            },
            removed,
            added,
            moved,
            renamed: overridden(base.renamed, colors.renamed_foreground, 3),
            syntax_bg,
            span_background: emphasis,
        }
    }

    fn span_start<'t>(&self, tint: &'t Tint) -> &'t str {
        if self.span_background {
            &tint.emphasis
        } else {
            &tint.foreground
        }
    }

    /// The foreground of the rest of a line drawn in `line` that has spans.
    fn spanned_foreground<'l>(&self, line: &'l str) -> &'l str {
        if self.span_background {
            line
        } else {
            DEFAULT_FOREGROUND
        }
    }

    /// Ends a span, back to `rest`, the foreground of the rest of its line.
    fn span_end<'l>(&self, rest: &'l str) -> &'l str {
        if self.span_background { "49" } else { rest }
    }
}

const DARK: Tints = Tints {
    removed: Tint {
        foreground: Cow::Borrowed("38;2;255;153;153"),
        emphasis: Cow::Borrowed("48;2;163;48;60"),
    },
    added: Tint {
        foreground: Cow::Borrowed("38;2;152;224;152"),
        emphasis: Cow::Borrowed("48;2;46;139;74"),
    },
    moved: Cow::Borrowed("38;2;229;192;123"),
    renamed: Cow::Borrowed("38;2;86;182;194"),
};

const LIGHT: Tints = Tints {
    removed: Tint {
        foreground: Cow::Borrowed("38;2;150;24;32"),
        emphasis: Cow::Borrowed("48;2;255;160;160"),
    },
    added: Tint {
        foreground: Cow::Borrowed("38;2;20;100;40"),
        emphasis: Cow::Borrowed("48;2;150;220;160"),
    },
    moved: Cow::Borrowed("38;2;154;103;0"),
    renamed: Cow::Borrowed("38;2;14;116;144"),
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Removed,
    Added,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Change {
    Removed,
    Added,
    /// A line that only gained tokens, shown once as its new text.
    Gained,
    /// A line that only lost tokens, shown once as its old text.
    Lost,
}

impl Change {
    fn marker(self) -> char {
        match self {
            Self::Removed => '-',
            Self::Added => '+',
            Self::Gained | Self::Lost => '~',
        }
    }

    fn side(self) -> Side {
        match self {
            Self::Removed | Self::Lost => Side::Removed,
            Self::Added | Self::Gained => Side::Added,
        }
    }
}

/// `old` and `new` are 1-based line numbers on each side, where the row has
/// one.
pub(crate) enum Row<'a> {
    Context {
        text: &'a str,
        old: usize,
        new: usize,
        /// The old lines after `old` the row stands for too, in order, where a
        /// reflow hid more old lines than it has rows for.
        hidden: Vec<usize>,
        /// The first line of an entity where it moved to, marked `›`.
        moved: bool,
    },
    Changed {
        change: Change,
        text: &'a str,
        spans: Vec<Range<usize>>,
        old: Option<usize>,
        new: Option<usize>,
    },
    /// A line that lost and gained spans, shown once with them in place: the
    /// text before the first span, then the spans and the text between and
    /// after them. `old` and `new` are the line's number on each side.
    Replaced {
        before: &'a str,
        pieces: Vec<Piece<'a>>,
        old: usize,
        new: usize,
        /// The old lines after `old` that were joined into the row's.
        hidden: Vec<usize>,
    },
    Elided(usize),
    /// In place of the lines of a member shown as an entity of its own: its
    /// name and how it changed (`area, moved to Circle` inside an entity added
    /// or deleted whole, `find, changed below` inside a changed one), and the
    /// ids of the `children` whose blocks go in its place.
    Member {
        label: &'a str,
        children: &'a [String],
    },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Piece<'a> {
    Unchanged(&'a str),
    Removed(&'a str),
    Added(&'a str),
}

impl<'a> Row<'a> {
    fn context(text: &'a str, old: usize, new: usize) -> Self {
        Self::Context {
            text,
            old,
            new,
            hidden: Vec::new(),
            moved: false,
        }
    }

    /// Whether the row shows a change, rather than unchanged or hidden lines.
    fn is_change(&self) -> bool {
        match self {
            Self::Context { .. } | Self::Elided(_) | Self::Member { .. } => false,
            Self::Changed { .. } | Self::Replaced { .. } => true,
        }
    }

    fn is_blank(&self) -> bool {
        match self {
            Self::Context { text, .. } | Self::Changed { text, .. } => text.trim().is_empty(),
            Self::Replaced { .. } | Self::Elided(_) | Self::Member { .. } => false,
        }
    }

    /// The (old, new) line numbers of the row; `None` for a `⋯` row.
    fn lines(&self) -> Option<(Option<usize>, Option<usize>)> {
        match *self {
            Self::Context { old, new, .. } => Some((Some(old), Some(new))),
            Self::Changed { old, new, .. } => Some((old, new)),
            Self::Replaced { old, new, .. } => Some((Some(old), Some(new))),
            Self::Elided(_) | Self::Member { .. } => None,
        }
    }
}

/// The name of the block each hunk of a line diff is in, by the index of the
/// hunk's first row, and the lines to say with it.
type HunkBlocks = FastMap<usize, (String, Option<RangeInclusive<usize>>)>;

/// A block's rendered rows, and its runs of rows between `⋯` rows.
#[derive(Default)]
struct Block {
    lines: Vec<String>,
    runs: Vec<RowRun>,
    /// How many rows at the start place the entity under its parent.
    placed: usize,
    /// The rows naming children with blocks of their own: (row, child ids).
    members: Vec<(usize, Vec<String>)>,
    /// The indentation its rows of text share, before any is stripped.
    indentation: Option<String>,
    /// The width of its change-unit labels, 0 without a margin.
    margin: usize,
}

/// For each block (by index), its member rows: the blocks that go in a
/// row's place, or `None` to keep the row.
type Nesting = FastMap<usize, Vec<(usize, Option<Vec<usize>>)>>;

/// New-side syntax highlights for a file (kept as a wrapper so `SyntaxMode::All`
/// can still tint deleted files without a new side).
struct FileSyntax {
    new: Option<FileHighlights>,
}

/// Syntax highlighting applied to a block's rows: dimmed on context lines,
/// default-background on entire new files / added entities (`whole_added`),
/// and subtle red/green backgrounds on changed lines (`changes`, with syntax
/// foregrounds on added lines and monochrome text on removed lines).
#[derive(Clone, Copy)]
struct RowHighlights<'a> {
    new: Option<&'a FileHighlights>,
    whole_added: bool,
    changes: bool,
}

impl<'a> RowHighlights<'a> {
    fn of(syntax: &'a FileSyntax, whole_added: bool, changes: bool) -> Self {
        Self {
            new: syntax.new.as_ref(),
            whole_added,
            changes,
        }
    }
}

/// What every entity block of a file is built from.
#[derive(Clone, Copy)]
struct FileView<'a> {
    file: &'a FileChange,
    tags: Tags<'a>,
    plan: Option<&'a StagePlan>,
    module: &'a str,
    orphans: &'a [LinePair],
    comments: languages::Comments,
    old_lines: &'a [&'a str],
    new_lines: &'a [&'a str],
    language: Option<Language>,
    /// The spans of the changed entities other than the module, old and new.
    holders: &'a [Holders; 2],
    /// Syntax highlights for the file's sides.
    highlights: Option<&'a FileSyntax>,
}

/// An entity's block as the file shows it.
struct ShownBlock<'a> {
    entity: &'a EntityChange,
    header: String,
    /// The breadcrumb and line records its first row keeps when its header is
    /// hidden and its rows are drawn inline in its parent.
    line_records: String,
    rows: Vec<String>,
    /// The new line of its first change.
    first_change: Option<usize>,
    members: Vec<(usize, Vec<String>)>,
    /// The records that give its rows back to it after a child's block: its
    /// stage record (for a row without one of its own) and its breadcrumb.
    resume: (String, String),
    /// The indentation its rows of text share, before any is stripped.
    indentation: Option<String>,
    /// The width of its change-unit labels, 0 without a margin.
    margin: usize,
}

/// A run of a block's rows with no `⋯` row in it.
struct RowRun {
    rows: Range<usize>,
    /// The new line of its first change (where a removed line would be, for
    /// one).
    first_change: Option<usize>,
    /// The new lines its rows show (old ones when it only removes).
    lines: Option<RangeInclusive<usize>>,
    /// Each row's (old, new) lines.
    row_lines: Vec<(Option<usize>, Option<usize>)>,
}

/// Both sides of a file and the runs of lines that git's own line diff
/// changes, as 1-based half-open ranges (old, new).
pub(crate) struct FileLines {
    changes: Vec<(Range<usize>, Range<usize>)>,
    /// The changed lines that are blank, (old, new).
    blank_changes: (FastSet<usize>, FastSet<usize>),
    /// The entity that stages each changed line (old, new), when the file has
    /// a stage plan to say so: the one whose edit takes in the line's first
    /// non-blank byte, or its start when it is blank.
    /// With the owner's change unit that stages the line.
    line_owners: Option<(LineOwners, LineOwners)>,
    /// The changed blank lines (old, new) between statements, with the
    /// entity and change unit that stage each.
    blank_line_owners: (LineOwners, LineOwners),
    /// The added, deleted or moved entity that takes along each blank line
    /// (old, new) that git keeps: a row can show one as changed all the same.
    kept_blank_owners: (FastMap<usize, String>, FastMap<usize, String>),
    /// The breadcrumbs of the file's changed entities by id: an edit of any
    /// other entity (a member reindented with its class) has no rows of its
    /// own.
    changed: FastMap<String, String>,
    /// The changed lines (old, new) that no edit takes in and whose entity
    /// has nothing to stage: git's alignment slid them out of a neighbour.
    /// Each with the entity that stages an identical line next to it, when
    /// one does (git took one copy of a repeated line for the other).
    stray_lines: (StrayLines, StrayLines),
    /// The blank changed lines each entity stages, when the file has a stage
    /// plan to say so.
    slid_owners: Option<FastMap<String, SlidLines>>,
    /// The last line of the side without a final line break, when git
    /// changes it only to add or drop that break (or to append a line).
    relined_end: Option<RelinedEnd>,
    /// The lines that end in a carriage return, (old, new): `lines()` drops
    /// it from their text.
    carriage_returns: (FastSet<usize>, FastSet<usize>),
    /// The changed entities that a syntax error keeps from being staged: no
    /// row stages them.
    refused: FastSet<String>,
}

/// A line that is the same text on both sides but gained (or lost) the line
/// break after it, as the last line of the file.
#[derive(Clone, Copy)]
struct RelinedEnd {
    old: usize,
    new: usize,
    gained: bool,
}

impl RelinedEnd {
    /// `unbroken`, (number, text), is the last line of the side without a
    /// final line break (the old side when the break was `gained`); its twin
    /// is the line of the same text, but for indentation, among `others`, the
    /// other side's changed lines.
    fn between<'a>(
        unbroken: (usize, &str),
        mut others: impl Iterator<Item = (usize, &'a str)>,
        gained: bool,
    ) -> Option<Self> {
        let (number, text) = unbroken;
        let (twin, _) = others.find(|&(_, other)| other.trim_start() == text.trim_start())?;
        let (old, new) = if gained {
            (number, twin)
        } else {
            (twin, number)
        };
        Some(Self { old, new, gained })
    }

    /// From both sides' text and git's changed lines, (old, new) ranges.
    fn of_texts(
        old_text: &str,
        new_text: &str,
        changes: &[(Range<usize>, Range<usize>)],
    ) -> Option<Self> {
        fn unbroken(text: &str) -> Option<(usize, &str)> {
            (!text.is_empty() && !text.ends_with('\n'))
                .then(|| text_lines(text).enumerate().last())
                .flatten()
                .map(|(index, line)| (index + 1, line))
        }
        fn numbered<'a>(
            text: &'a str,
            range: &Range<usize>,
        ) -> impl Iterator<Item = (usize, &'a str)> {
            text_lines(text)
                .enumerate()
                .skip(range.start.saturating_sub(1))
                .take(range.len())
                .map(|(index, line)| (index + 1, line))
        }
        let gained = || {
            let last = unbroken(old_text)?;
            let (_, new) = changes.iter().find(|(old, _)| old.contains(&last.0))?;
            Self::between(last, numbered(new_text, new), true)
        };
        let lost = || {
            let last = unbroken(new_text)?;
            let (old, _) = changes.iter().find(|(_, new)| new.contains(&last.0))?;
            Self::between(last, numbered(old_text, old), false)
        };
        gained().or_else(lost)
    }
}

type StrayLines = FastMap<usize, Option<String>>;

/// A text's lines without their carriage returns: `str::lines` keeps the one
/// ending a last line that has no line feed.
fn text_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
}

type LineOwners = FastMap<usize, (String, Option<usize>)>;

/// The blank lines between statements that `changes` has on a side, with what
/// stages each. A statement is staged with the blank lines above it, but git
/// slides an added or removed block as far down as it goes, so that the blank
/// line above it counts as unchanged and the one below it as changed. Their
/// order stays, so git's blank lines pair up with the ones staging changes.
/// One that git keeps, since it moved past a line that git changes instead,
/// has a changed row all the same.
fn blank_line_owners(
    plan: &StagePlan,
    text: &str,
    changes: &[(Range<usize>, Range<usize>)],
    is_new: bool,
) -> LineOwners {
    let lines: Vec<&str> = text_lines(text).collect();
    let is_blank = |line: usize| {
        line.checked_sub(1)
            .and_then(|index| lines.get(index))
            .is_some_and(|text| text.trim().is_empty())
    };
    let blank_lines = plan.blank_lines(is_new);
    let mut owners: LineOwners = blank_lines
        .staged
        .iter()
        .filter(|(line, (owner, _))| {
            !changes
                .iter()
                .any(|(old, new)| (if is_new { new } else { old }).contains(line))
                // A refused entity is staged by git's lines, which leave
                // this one out.
                && plan.refusal(owner).is_none()
        })
        .map(|&(line, (owner, unit))| (line, (owner.to_owned(), unit)))
        .collect();
    for (old, new) in changes {
        let changed = if is_new { new } else { old };
        let shown: Vec<usize> = changed
            .clone()
            .filter(|&line| {
                is_blank(line) && !blank_lines.inside.iter().any(|range| range.contains(&line))
            })
            .collect();
        let mut start = changed.start;
        while is_blank(start - 1) {
            start -= 1;
        }
        let staged: Vec<_> = blank_lines
            .staged
            .iter()
            .filter(|(line, _)| (start..changed.end).contains(line))
            .collect();
        // Otherwise git pairs the lines of the change in another way.
        if shown.len() == staged.len() {
            owners.extend(
                shown
                    .into_iter()
                    .zip(staged)
                    .map(|(line, (_, (owner, unit)))| (line, ((*owner).to_owned(), *unit))),
            );
        }
    }
    owners
}

/// The side (new or not) and line of a row that shows one side only.
fn one_sided(old: Option<usize>, new: Option<usize>) -> Option<(bool, usize)> {
    match (old, new) {
        (Some(line), None) => Some((false, line)),
        (None, Some(line)) => Some((true, line)),
        _ => None,
    }
}

/// git's changed lines of each side that one entity stages outside the lines of
/// its units, ascending: blank lines, and what they moved past.
#[derive(Default)]
struct SlidLines {
    old: Vec<usize>,
    new: Vec<usize>,
}

impl FileLines {
    /// `␍` gained or lost between the old and new line.
    fn carriage_return(&self, old: usize, new: usize) -> Option<Piece<'static>> {
        let (before, after) = (
            self.carriage_returns.0.contains(&old),
            self.carriage_returns.1.contains(&new),
        );
        (before != after).then_some(if after {
            Piece::Added("␍")
        } else {
            Piece::Removed("␍")
        })
    }

    /// The changes are git's own (xdiff, indent heuristic), because those are
    /// the line identities poorgit's patches use.
    pub(crate) fn new(
        old_text: &str,
        new_text: &str,
        plan: Option<&StagePlan>,
        entities: &[EntityChange],
    ) -> Self {
        let one_based = |lines: Range<u32>| lines.start as usize + 1..lines.end as usize + 1;
        let changes: Vec<_> = line_diff(old_text, new_text)
            .1
            .hunks()
            .map(|hunk| (one_based(hunk.before), one_based(hunk.after)))
            .collect();
        let blank_changes = |text: &str, is_old: bool| {
            let lines: Vec<&str> = text_lines(text).collect();
            changes
                .iter()
                .flat_map(|(old, new)| if is_old { old.clone() } else { new.clone() })
                .filter(|line| {
                    lines
                        .get(line.wrapping_sub(1))
                        .is_some_and(|text| text.trim().is_empty())
                })
                .collect()
        };
        let blank_changes = (
            blank_changes(old_text, true),
            blank_changes(new_text, false),
        );
        let line_owners = plan.map(|plan| {
            let owners = |text: &str, is_new: bool| {
                let blanks: &FastSet<usize> = if is_new {
                    &blank_changes.1
                } else {
                    &blank_changes.0
                };
                let mut start = 0;
                let starts: Vec<(usize, &str)> = text
                    .split_inclusive('\n')
                    .map(|line| {
                        start += line.len();
                        (start - line.len(), line)
                    })
                    .collect();
                let at = |number: usize| {
                    let &(start, line) =
                        number.checked_sub(1).and_then(|index| starts.get(index))?;
                    let indent = if blanks.contains(&number) {
                        0
                    } else {
                        line.len() - line.trim_start().len()
                    };
                    Some((start + indent, line.trim()))
                };
                // The entity staging the nearest identical line next to
                // `number`, either way.
                let twin_owner = |number: usize, text: &str| {
                    [1, -1].into_iter().find_map(|step: isize| {
                        let mut other = number;
                        loop {
                            other = other.checked_add_signed(step)?;
                            let (byte, other_text) = at(other)?;
                            if other_text != text || text.is_empty() {
                                return None;
                            }
                            if let Some(owner) = plan.owner_at(is_new, byte) {
                                return Some(owner.to_owned());
                            }
                        }
                    })
                };
                let mut owned = FastMap::default();
                let mut stray = FastMap::default();
                for number in changes
                    .iter()
                    .flat_map(|(old, new)| if is_new { new.clone() } else { old.clone() })
                {
                    let Some((byte, text)) = at(number) else {
                        continue;
                    };
                    let indentation = || {
                        let &(start, _) = starts.get(number - 1)?;
                        plan.indentation_owner_at(is_new, start)
                    };
                    match plan.owner_and_unit_at(is_new, byte).or_else(indentation) {
                        Some((owner, unit)) => {
                            owned.insert(number, (owner.to_owned(), unit));
                        }
                        None if plan.stages_nothing_at(is_new, byte) => {
                            stray.insert(number, twin_owner(number, text));
                        }
                        None => {}
                    }
                }
                (owned, stray)
            };
            let ((old_owned, old_stray), (new_owned, new_stray)) =
                (owners(old_text, false), owners(new_text, true));
            ((old_owned, new_owned), (old_stray, new_stray))
        });
        let blank_line_owners = plan.map_or_default(|plan| {
            (
                blank_line_owners(plan, old_text, &changes, false),
                blank_line_owners(plan, new_text, &changes, true),
            )
        });
        let kept_blank_owners = plan.map_or_default(|plan| {
            // Placing or removing an entity takes along the blank lines above
            // it. Changing one in place does not.
            let placed: FastSet<&str> = entities
                .iter()
                .filter(|entity| {
                    entity.moved || matches!(entity.change, ChangeKind::Added | ChangeKind::Deleted)
                })
                .map(|entity| entity.id.as_str())
                .collect();
            let owners = |text: &str, is_new: bool, changed: &FastSet<usize>| {
                let mut start = 0;
                (1..)
                    .zip(text.split_inclusive('\n'))
                    .filter_map(|(number, line)| {
                        let at = start;
                        start += line.len();
                        if !line.trim().is_empty() || changed.contains(&number) {
                            return None;
                        }
                        let owner = plan.owner_at(is_new, at)?;
                        placed.contains(owner).then(|| (number, owner.to_owned()))
                    })
                    .collect()
            };
            (
                owners(old_text, false, &blank_changes.0),
                owners(new_text, true, &blank_changes.1),
            )
        });
        let (line_owners, stray_lines) = match line_owners {
            Some((owners, stray)) => (Some(owners), stray),
            None => (None, (FastMap::default(), FastMap::default())),
        };
        let relined_end = RelinedEnd::of_texts(old_text, new_text, &changes);
        let carriage_returns = |text: &str| {
            text.split('\n')
                .enumerate()
                .filter(|(_, line)| line.ends_with('\r'))
                .map(|(index, _)| index + 1)
                .collect()
        };
        let carriage_returns = (carriage_returns(old_text), carriage_returns(new_text));
        let mut lines = Self {
            carriage_returns,
            blank_changes,
            changes,
            line_owners,
            blank_line_owners,
            kept_blank_owners,
            changed: entities
                .iter()
                .map(|entity| (entity.id.clone(), chain(entity, " → ")))
                .collect(),
            stray_lines,
            slid_owners: None,
            relined_end,
            refused: plan.map_or_default(|plan| {
                entities
                    .iter()
                    .filter(|entity| plan.refusal(&entity.id).is_some())
                    .map(|entity| entity.id.clone())
                    .collect()
            }),
        };
        lines.slid_owners = plan.map(|plan| {
            let mut owned = lines.slid_owners();
            // A statement that only a blank line moved past is in no unit's
            // lines, though git can change it and keep the blank line.
            for (owner, old, new) in plan.kept_statement_lines() {
                if lines.is_changed(Some(old), Some(new)) {
                    let slid = owned.entry(owner.to_owned()).or_default();
                    slid.old.push(old);
                    slid.new.push(new);
                }
            }
            for slid in owned.values_mut() {
                for side in [&mut slid.old, &mut slid.new] {
                    side.sort_unstable();
                    side.dedup();
                }
            }
            owned
        });
        lines
    }

    fn refuses(&self, entity: &str) -> bool {
        self.refused.contains(entity)
    }

    /// The entity that stages a row's line, its new one first.
    fn row_owner(&self, old: Option<usize>, new: Option<usize>) -> Option<(&str, Option<usize>)> {
        new.and_then(|line| self.owner_and_unit(true, line))
            .or_else(|| old.and_then(|line| self.owner_and_unit(false, line)))
    }

    fn owner(&self, is_new: bool, line: usize) -> Option<&str> {
        self.owner_and_unit(is_new, line).map(|(owner, _)| owner)
    }

    /// The entity that stages the line, and its change unit that does.
    fn owner_and_unit(&self, is_new: bool, line: usize) -> Option<(&str, Option<usize>)> {
        let (old, new) = self.line_owners.as_ref()?;
        (if is_new { new } else { old })
            .get(&line)
            .map(|(owner, unit)| (owner.as_str(), *unit))
    }

    /// The change unit of `entity` that stages a row of one blank line.
    fn blank_row_unit(
        &self,
        entity: &str,
        old: Option<usize>,
        new: Option<usize>,
    ) -> Option<usize> {
        let (is_new, line) = one_sided(old, new)?;
        let (owner, unit) = self.blank_line_owner(is_new, line)?;
        unit.filter(|_| owner == entity)
    }

    /// Gives each blank changed row that git keeps and no unit has yet the
    /// unit of `entity` that stages a blank line beside it, with only removed
    /// and added rows between: that line is context, but one blank line is
    /// like another, so staging the unit changes what the row shows.
    fn label_slid_blanks(&self, entity: &str, rows: &[Row], unit_of: &mut [Option<usize>]) {
        // A refused entity is staged by git's lines, which leave these out.
        if self.refuses(entity) {
            return;
        }
        let mut taken: FastSet<usize> = FastSet::default();
        for (index, row) in rows.iter().enumerate() {
            if unit_of.get(index) != Some(&None) || self.kept_blank(row).is_none() {
                continue;
            }
            let Some((is_new, _)) = row.lines().and_then(|(old, new)| one_sided(old, new)) else {
                continue;
            };
            let staged_beside = |mut beside: Box<dyn Iterator<Item = usize>>| {
                beside.find_map(|at| {
                    let row = rows.get(at)?;
                    match *row {
                        Row::Changed { old, new, .. } if one_sided(old, new).is_some() => None,
                        Row::Context { old, new, .. } if row.is_blank() => {
                            let line = if is_new { new } else { old };
                            match self.blank_line_owner(is_new, line) {
                                Some((owner, Some(unit))) if owner == entity => {
                                    (!taken.contains(&at)).then_some(Some((at, *unit)))
                                }
                                _ => Some(None),
                            }
                        }
                        _ => Some(None),
                    }
                })?
            };
            if let Some((at, unit)) = staged_beside(Box::new((0..index).rev()))
                .or_else(|| staged_beside(Box::new(index + 1..rows.len())))
            {
                taken.insert(at);
                if let Some(slot) = unit_of.get_mut(index) {
                    *slot = Some(unit);
                }
            }
        }
    }

    fn blank_line_owner(&self, is_new: bool, line: usize) -> Option<&(String, Option<usize>)> {
        let (old, new) = &self.blank_line_owners;
        (if is_new { new } else { old }).get(&line)
    }

    /// The changed entity that stages a row of one blank line, with its
    /// breadcrumb.
    fn blank_row_owner(&self, old: Option<usize>, new: Option<usize>) -> Option<(&str, &str)> {
        let (is_new, line) = one_sided(old, new)?;
        let (old_blanks, new_blanks) = &self.blank_changes;
        let owner = if (if is_new { new_blanks } else { old_blanks }).contains(&line) {
            let (owner, _) = self.slid_owners.as_ref()?.iter().find(|(_, lines)| {
                (if is_new { &lines.new } else { &lines.old })
                    .binary_search(&line)
                    .is_ok()
            })?;
            owner
        } else {
            let (old, new) = &self.kept_blank_owners;
            (if is_new { new } else { old }).get(&line)?
        };
        let breadcrumb = self.changed.get(owner)?;
        Some((owner, breadcrumb))
    }

    /// The blank changed lines, and the stray lines of a change that only
    /// adds or only removes, by the entity `semdiff patch` stages
    /// them with: the one whose edit takes in the line. git slides lines
    /// within such a change (the blank line after an added function, where
    /// the function's own is the one before it; an unchanged function's `}`
    /// that git pairs with the added one's at the end of a file without a
    /// final line break), so a line no edit takes in goes with the nearest
    /// line of its change that one does, the one above on a tie, else with
    /// the entity staging an identical line next to it.
    fn slid_owners(&self) -> FastMap<String, SlidLines> {
        let (old_blanks, new_blanks) = &self.blank_changes;
        // Each changed line of one side, whether it may slide (blank, or
        // stray) and who stages it.
        let owners = |numbers: &Range<usize>, is_new: bool, one_sided: bool| {
            let (blanks, stray) = if is_new {
                (new_blanks, &self.stray_lines.1)
            } else {
                (old_blanks, &self.stray_lines.0)
            };
            numbers
                .clone()
                .map(|number| {
                    let slides =
                        blanks.contains(&number) || one_sided && stray.contains_key(&number);
                    let owner = self
                        .blank_line_owner(is_new, number)
                        .map(|(owner, _)| owner.as_str())
                        .or_else(|| self.owner(is_new, number));
                    (number, slides, owner)
                })
                .collect::<Vec<_>>()
        };
        let mut owned: FastMap<String, SlidLines> = FastMap::default();
        for (old, new) in &self.changes {
            let one_sided = old.is_empty() || new.is_empty();
            let (old_side, new_side) =
                (owners(old, false, one_sided), owners(new, true, one_sided));
            let slid = |&(_, slides, _): &(usize, bool, Option<&str>)| slides;
            if !old_side.iter().chain(&new_side).any(slid) {
                continue;
            }
            fn nearest<'o>(
                side: &[(usize, bool, Option<&'o str>)],
                number: usize,
            ) -> Option<&'o str> {
                side.iter()
                    .filter_map(|&(other, _, owner)| Some((other.abs_diff(number), owner?)))
                    .min_by_key(|&(distance, _)| distance)
                    .map(|(_, owner)| owner)
            }
            for (side, other, is_new) in
                [(&old_side, &new_side, false), (&new_side, &old_side, true)]
            {
                let stray = if is_new {
                    &self.stray_lines.1
                } else {
                    &self.stray_lines.0
                };
                for &(number, _, owner) in side.iter().filter(|line| slid(line)) {
                    let Some(owner) = owner
                        .or_else(|| nearest(side, number))
                        .or_else(|| other.iter().find_map(|&(.., owner)| owner))
                        .or_else(|| stray.get(&number).and_then(Option::as_deref))
                    else {
                        continue;
                    };
                    let lines = owned.entry(owner.to_owned()).or_default();
                    if is_new {
                        lines.new.push(number);
                    } else {
                        lines.old.push(number);
                    }
                }
            }
        }
        owned
    }

    /// The runs of git's changed lines that belong to the entity, clipped to
    /// them (1-based, half-open); hidden lines included. An entity added or
    /// deleted whole uses its own span (minus separately shown members) and
    /// the lines it stages next to it (`whole_lines`), since git can pair its
    /// closing line with a neighbour's. An entity with change
    /// units owns only their lines, as `semdiff patch --entity` changes only
    /// those (not its children's or other entities'). Blank lines go with
    /// the entity that stages them (see `slid_owners`).
    pub(crate) fn runs_of(
        &self,
        entity: &EntityChange,
        units: &[LinePair],
    ) -> Vec<(Range<usize>, Range<usize>)> {
        if matches!(entity.change, ChangeKind::Added | ChangeKind::Deleted) {
            let own_runs = |span: &Option<Span>, nested: &[RangeInclusive<usize>], is_new: bool| {
                let Some(span) = span else {
                    return Vec::new();
                };
                let mut runs: Vec<Range<usize>> = Vec::new();
                for line in self.whole_lines(&entity.id, span, is_new).filter(|&line| {
                    !contains_line(nested, line)
                        || self.owner(is_new, line) == Some(entity.id.as_str())
                }) {
                    match runs.last_mut() {
                        Some(last) if last.end == line => last.end += 1,
                        _ => runs.push(line..line + 1),
                    }
                }
                runs
            };
            let runs = match entity.change {
                ChangeKind::Added => {
                    let mut runs = self.runs_in(self.owned_lines(false, entity), None);
                    runs.extend(
                        own_runs(&entity.new_span, &entity.nested_lines, true)
                            .into_iter()
                            .map(|new| (0..0, new)),
                    );
                    runs
                }
                ChangeKind::Deleted => {
                    let mut runs = self.runs_in(None, self.owned_lines(true, entity));
                    runs.extend(
                        own_runs(&entity.old_span, &entity.old_nested_lines, false)
                            .into_iter()
                            .map(|old| (old, 0..0)),
                    );
                    runs
                }
                _ => Vec::new(),
            };
            return self.without_members(runs, entity);
        }
        let mut runs: Vec<(Range<usize>, Range<usize>)> = Vec::new();
        if !units.is_empty() && !entity.moved {
            for (old, new) in units
                .iter()
                .flat_map(|(old, new)| self.runs_in(old.clone(), new.clone()))
            {
                match runs.last_mut() {
                    Some((last_old, last_new))
                        if last_old.end == old.start && last_new.end == new.start =>
                    {
                        last_old.end = old.end;
                        last_new.end = new.end;
                    }
                    _ => runs.push((old, new)),
                }
            }
            runs = self.without_members(runs, entity);
        } else {
            let lines =
                |span: &Option<Span>| span.as_ref().map(|span| span.start_line..=span.end_line);
            runs = self.runs_in(
                lines(&entity.old_span).or_else(|| self.owned_lines(false, entity)),
                lines(&entity.new_span).or_else(|| self.owned_lines(true, entity)),
            );
            if entity.moved {
                runs = self.without_members(runs, entity);
            }
        }
        if let Some(blank) = self
            .slid_owners
            .as_ref()
            .and_then(|owners| owners.get(&entity.id))
        {
            // (this side, other side) of a run or change.
            let sides = |(old, new): &(Range<usize>, Range<usize>), is_new: bool| {
                if is_new {
                    (new.clone(), old.clone())
                } else {
                    (old.clone(), new.clone())
                }
            };
            for (lines, is_new) in [(&blank.old, false), (&blank.new, true)] {
                for &line in lines {
                    if runs.iter().any(|run| sides(run, is_new).0.contains(&line)) {
                        continue;
                    }
                    // A line next to a run's joins it; else it pairs with a
                    // run of its change that has no lines on its side.
                    let change = self
                        .changes
                        .iter()
                        .map(|change| sides(change, is_new))
                        .find(|(own, _)| own.contains(&line));
                    let joined = runs
                        .iter()
                        .position(|run| {
                            let (own, _) = sides(run, is_new);
                            !own.is_empty() && (own.end == line || own.start == line + 1)
                        })
                        .or_else(|| {
                            runs.iter().position(|run| {
                                let (own, other) = sides(run, is_new);
                                own.is_empty()
                                    && change.as_ref().is_some_and(|(_, change_other)| {
                                        change_other.contains(&other.start)
                                    })
                            })
                        });
                    let index = joined.unwrap_or_else(|| {
                        runs.push((0..0, 0..0));
                        runs.len() - 1
                    });
                    let Some(run) = runs.get_mut(index) else {
                        continue;
                    };
                    let own = if is_new { &mut run.1 } else { &mut run.0 };
                    *own = if Range::is_empty(own) {
                        line..line + 1
                    } else {
                        own.start.min(line)..own.end.max(line + 1)
                    };
                }
            }
        }
        runs
    }

    /// From the first to the last line of a side that `entity` stages. One
    /// that was put around others indents them anew, so it has lines on the
    /// side that it is not on.
    fn owned_lines(&self, is_new: bool, entity: &EntityChange) -> Option<RangeInclusive<usize>> {
        let (old, new) = self.line_owners.as_ref()?;
        let owned = (if is_new { new } else { old })
            .iter()
            .filter(|(_, (owner, _))| *owner == entity.id)
            .map(|(line, _)| *line);
        let (first, last) = owned.fold(None, |range: Option<(usize, usize)>, line| {
            Some(range.map_or((line, line), |(first, last)| {
                (first.min(line), last.max(line))
            }))
        })?;
        Some(first..=last)
    }

    /// The lines that an entity added or deleted whole shows on its side: its
    /// span, and past either end each changed line with code that it
    /// stages, with the changed blank lines between.
    fn whole_lines(&self, entity: &str, span: &Span, is_new: bool) -> RangeInclusive<usize> {
        let owner = |line: usize| {
            let (old, new) = self.line_owners.as_ref()?;
            (if is_new { new } else { old })
                .get(&line)
                .map(|(owner, _)| owner.as_str())
        };
        let (old_blanks, new_blanks) = &self.blank_changes;
        let blanks = if is_new { new_blanks } else { old_blanks };
        let blank =
            |line: usize| blanks.contains(&line) && owner(line).is_none_or(|owner| owner == entity);
        let staged = |line: usize| !blanks.contains(&line) && owner(line) == Some(entity);
        // The furthest line with code that `entity` stages, stepping from
        // `from` over blank lines.
        let reach = |from: usize, step: isize| {
            let mut reached = from;
            let mut line = from;
            while let Some(next) = line.checked_add_signed(step).filter(|&next| next > 0) {
                if staged(next) {
                    reached = next;
                } else if !blank(next) {
                    break;
                }
                line = next;
            }
            reached
        };
        reach(span.start_line, -1)..=reach(span.end_line, 1)
    }

    /// The runs of an entity without the lines that another changed entity
    /// stages: a member that moved out of or into it, or one that changed on
    /// its own between lines of one of its units.
    fn without_members(
        &self,
        runs: Vec<(Range<usize>, Range<usize>)>,
        entity: &EntityChange,
    ) -> Vec<(Range<usize>, Range<usize>)> {
        let own_line = |is_new: bool, line: usize| {
            self.owner(is_new, line)
                .is_none_or(|owner| owner == entity.id || !self.changed.contains_key(owner))
        };
        let own_pieces = |lines: &Range<usize>, is_new: bool| {
            let mut pieces: Vec<Range<usize>> = Vec::new();
            for line in lines.clone().filter(|&line| own_line(is_new, line)) {
                match pieces.last_mut() {
                    Some(last) if last.end == line => last.end += 1,
                    _ => pieces.push(line..line + 1),
                }
            }
            pieces
        };
        let mut kept = Vec::new();
        for (old, new) in runs {
            let (old_pieces, new_pieces) = (own_pieces(&old, false), own_pieces(&new, true));
            let whole = |pieces: &[Range<usize>], lines: &Range<usize>| {
                lines.is_empty() || pieces == std::slice::from_ref(lines)
            };
            if whole(&old_pieces, &old) && whole(&new_pieces, &new) {
                kept.push((old, new));
                continue;
            }
            kept.extend(
                old_pieces
                    .into_iter()
                    .map(|piece| (piece, new.start..new.start)),
            );
            kept.extend(
                new_pieces
                    .into_iter()
                    .map(|piece| (old.start..old.start, piece)),
            );
        }
        kept
    }

    /// The blank lines (old, new) that moved along above a moved entity:
    /// removed above its old place, added above its new one, and staged with
    /// it.
    fn blanks_moved_along<'e>(
        &'e self,
        entities: &'e [EntityChange],
    ) -> impl Iterator<Item = (usize, usize)> + 'e {
        let (old_blanks, new_blanks) = &self.blank_changes;
        entities
            .iter()
            .filter(|entity| entity.moved)
            .filter_map(|entity| entity.old_span.as_ref().zip(entity.new_span.as_ref()))
            .flat_map(move |(old, new)| {
                (1..old.start_line)
                    .rev()
                    .zip((1..new.start_line).rev())
                    .take_while(|(old, new)| old_blanks.contains(old) && new_blanks.contains(new))
            })
    }

    /// git's changed lines outside the spans of every entity but `module`:
    /// what a module entity whose own tokens did not change (a final
    /// newline) stands for.
    pub(crate) fn outside(&self, entities: &[EntityChange], module: &str) -> Vec<LinePair> {
        // The stretches of `range` that no other entity's span covers.
        let keep = |range: &Range<usize>, span: fn(&EntityChange) -> Option<&Span>| {
            let mut kept: Vec<RangeInclusive<usize>> = Vec::new();
            for line in range.clone().filter(|line| {
                !entities
                    .iter()
                    .filter(|entity| entity.id != module)
                    .filter_map(span)
                    .any(|span| (span.start_line..=span.end_line).contains(line))
            }) {
                match kept.last_mut() {
                    Some(last) if *last.end() + 1 == line => *last = *last.start()..=line,
                    _ => kept.push(line..=line),
                }
            }
            kept
        };
        self.changes
            .iter()
            .flat_map(|(old, new)| {
                let removed = keep(old, |entity| entity.old_span.as_ref())
                    .into_iter()
                    .map(|lines| (Some(lines), None));
                let added = keep(new, |entity| entity.new_span.as_ref())
                    .into_iter()
                    .map(|lines| (None, Some(lines)));
                removed.chain(added).collect::<Vec<LinePair>>()
            })
            .collect()
    }

    fn runs_in(
        &self,
        old_lines: Option<RangeInclusive<usize>>,
        new_lines: Option<RangeInclusive<usize>>,
    ) -> Vec<(Range<usize>, Range<usize>)> {
        let clip = |range: &Range<usize>, lines: &Option<RangeInclusive<usize>>| {
            lines.as_ref().map_or(0..0, |lines| {
                let start = range.start.max(*lines.start());
                start..range.end.min(lines.end() + 1).max(start)
            })
        };
        self.changes
            .iter()
            .map(|(old, new)| (clip(old, &old_lines), clip(new, &new_lines)))
            .filter(|(old, new)| !old.is_empty() || !new.is_empty())
            .collect()
    }

    fn is_changed(&self, old: Option<usize>, new: Option<usize>) -> bool {
        let in_old =
            old.is_none_or(|line| self.changes.iter().any(|(range, _)| range.contains(&line)));
        let in_new =
            new.is_none_or(|line| self.changes.iter().any(|(_, range)| range.contains(&line)));
        in_old && in_new
    }

    fn is_stray(&self, old: Option<usize>, new: Option<usize>) -> bool {
        old.is_some_and(|line| self.stray_lines.0.contains_key(&line))
            || new.is_some_and(|line| self.stray_lines.1.contains_key(&line))
    }

    /// The old line of an unchanged new line; `None` for a changed one.
    fn old_of(&self, new: usize) -> Option<usize> {
        let mut shift: isize = 0;
        for (old_lines, new_lines) in &self.changes {
            if new_lines.contains(&new) {
                return None;
            }
            if new_lines.start > new {
                break;
            }
            shift += old_lines.len().cast_signed() - new_lines.len().cast_signed();
        }
        new.checked_add_signed(shift)
    }

    /// The (old, new) lines of the blank line that a row marks as changed
    /// although git keeps it and nothing stages it.
    fn kept_blank(&self, row: &Row) -> Option<(usize, usize)> {
        let Row::Changed { text, old, new, .. } = row else {
            return None;
        };
        let (is_new, line) = one_sided(*old, *new).filter(|_| text.trim().is_empty())?;
        if self.blank_line_owner(is_new, line).is_some() {
            return None;
        }
        if is_new {
            Some((self.old_of(line)?, line))
        } else {
            (!self.is_changed(Some(line), None)).then(|| (line, self.new_of(line)))
        }
    }

    /// `diff_rows`, but with a blank line that git keeps as context. One blank
    /// line is like another, so the row diff can pair it with the wrong one,
    /// and draw the lines between out of order. Not where a line of code is
    /// paired across it.
    fn rows_with_kept_blanks<'a>(
        &self,
        old: Run<'a, '_>,
        new: Run<'a, '_>,
        emphasis: &Emphasis,
    ) -> Vec<Row<'a>> {
        let rows = diff_rows(old, new, emphasis);
        let split = rows.iter().find_map(|row| {
            let (old_line, new_line) = self.kept_blank(row)?;
            let old_at = old_line.checked_sub(old.number)?;
            let new_at = new_line.checked_sub(new.number)?;
            let text = *new.lines.get(new_at)?;
            let crossed = rows.iter().any(|row| match row.lines() {
                Some((Some(old), Some(new))) => {
                    !row.is_blank() && (old < old_line) != (new < new_line)
                }
                _ => false,
            });
            (old_at < old.lines.len() && !crossed)
                .then(|| (old_at, new_at, Row::context(text, old_line, new_line)))
        });
        let Some((old_at, new_at, kept)) = split else {
            return rows;
        };
        let mut rows =
            self.rows_with_kept_blanks(old.slice(0..old_at), new.slice(0..new_at), emphasis);
        rows.push(kept);
        rows.extend(self.rows_with_kept_blanks(
            old.slice(old_at + 1..old.lines.len()),
            new.slice(new_at + 1..new.lines.len()),
            emphasis,
        ));
        rows
    }

    /// Where an old line sits among the new lines: its change's first new
    /// line, or the new line it is unchanged as.
    fn new_of(&self, old: usize) -> usize {
        let mut shift: isize = 0;
        for (old_lines, new_lines) in &self.changes {
            if old_lines.contains(&old) {
                return new_lines.start;
            }
            if old_lines.start > old {
                break;
            }
            shift += new_lines.len().cast_signed() - old_lines.len().cast_signed();
        }
        old.checked_add_signed(shift).unwrap_or(old)
    }

    /// Where a deleted line sits among the new lines, as git's hunk header
    /// states it: the hunk's first new line, or for a pure deletion the line
    /// before it (what poorgit's own parser reads from a raw diff).
    fn new_position(&self, old: usize) -> usize {
        self.changes
            .iter()
            .find(|(range, _)| range.contains(&old))
            .map_or_else(
                || self.new_of(old),
                |(_, new)| {
                    if new.is_empty() {
                        new.start.saturating_sub(1)
                    } else {
                        new.start
                    }
                },
            )
    }
}

#[derive(Clone, Copy)]
struct Tags<'a> {
    path: &'a str,
    lines: Option<&'a FileLines>,
    entity: Option<EntityTag<'a>>,
    /// The same whether or not the rows are tagged with it, for what has to
    /// look alike in both views.
    staged: Option<EntityTag<'a>>,
    /// Added or deleted whole.
    whole: bool,
    /// Bytes of indentation to strip from the rows in place of their own
    /// deep-block rule: their block is composed with others that strip it.
    dedent: Option<usize>,
    /// The least width of the change-unit labels, so the rows line up with
    /// those of the blocks theirs are composed with.
    margin: usize,
}

impl Tags<'_> {
    /// The entity's change unit that stages a row. A unit can lie between the
    /// lines of another (text edited between two tags that changed), so where
    /// several contain the row, the one the plan stages its line with counts.
    fn unit_of(&self, old: Option<usize>, new: Option<usize>) -> Option<usize> {
        let entity = self.entity?;
        let mut containing = entity
            .units
            .iter()
            .filter(|unit| unit_contains(unit, old, new))
            .map(|unit| unit.index);
        let first = containing.next()?;
        let staging = self
            .lines
            .and_then(|lines| lines.row_owner(old, new))
            .filter(|(owner, _)| *owner == entity.id)
            .and_then(|(_, unit)| unit);
        containing
            .find(|&unit| staging == Some(unit))
            .or(Some(first))
    }

    fn units_of(&self, rows: &[Row]) -> Vec<Option<usize>> {
        let mut unit_of: Vec<Option<usize>> = rows
            .iter()
            .map(|row| {
                let (old, new) = row.lines()?;
                self.unit_of(old, new)
                    .or_else(|| self.lines?.blank_row_unit(self.entity?.id, old, new))
            })
            .collect();
        if let Some((lines, entity)) = self.lines.zip(self.entity) {
            lines.label_slid_blanks(entity.id, rows, &mut unit_of);
        }
        unit_of
    }
}

/// The entity whose rows are being tagged, when it can be staged.
#[derive(Clone, Copy)]
struct EntityTag<'a> {
    id: &'a str,
    units: &'a [ChangeUnit],
    /// A declaration inside a statement, staged with that statement.
    inside_statement: bool,
}

/// A line or unit number for a record. git counts lines in `u32` too, so it always fits.
fn record_number(number: usize) -> u32 {
    u32::try_from(number).unwrap_or(u32::MAX)
}

fn record_range(range: &Range<usize>) -> Option<RangeInclusive<u32>> {
    (!range.is_empty()).then(|| record_number(range.start)..=record_number(range.end - 1))
}

/// Whether the first of the row's records is an entity record of its own.
fn starts_with_entity(row: &str) -> bool {
    matches!(osc1717e::records(row).next(), Some(Record::Entity(_)))
}

/// Where the emphasis on paired lines comes from.
enum Emphasis<'e> {
    /// Changed token ranges per line, for old and new.
    Tokens {
        old: &'e [Vec<Range<usize>>],
        new: &'e [Vec<Range<usize>>],
        /// Lines (without indentation) that are unchanged on both sides, so
        /// where they are not aligned they merely moved or were re-indented.
        moved: FastSet<&'e str>,
        /// The old and new name of a renamed field.
        renamed: Option<(&'e str, &'e str)>,
    },
    /// A word diff of each pair.
    Words,
}

/// Consecutive lines of one side.
#[derive(Clone, Copy)]
struct Run<'a, 'b> {
    lines: &'b [&'a str],
    /// Index of the first line among the lines that `Emphasis` covers.
    index: usize,
    /// 1-based line number of the first line.
    number: usize,
}

impl Run<'_, '_> {
    fn slice(self, range: Range<usize>) -> Self {
        Self {
            lines: self.lines.get(range.clone()).unwrap_or_default(),
            index: self.index + range.start,
            number: self.number + range.start,
        }
    }
}

/// A file whose contents are not available, as the hunks of its diff.
pub(crate) struct HunkFile {
    pub path: String,
    pub old_path: Option<String>,
    pub status: FileStatus,
    pub hunks: Vec<Hunk>,
    /// Both sides' text, to name the scope of each hunk; empty where the
    /// repository does not have them.
    pub old_text: String,
    pub new_text: String,
}

/// One hunk of a unified diff.
pub(crate) struct Hunk {
    pub old_start: usize,
    pub new_start: usize,
    pub lines: Vec<HunkLine>,
}

pub(crate) struct HunkLine {
    pub origin: Origin,
    pub text: String,
    /// git's `\ No newline at end of file` follows the line.
    pub no_newline: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum Origin {
    Context,
    Added,
    Removed,
}

/// What a mode of input has to show, in order.
pub(crate) enum Item<'a> {
    File(&'a FileChange),
    /// Passed through as it is.
    Text(&'a str),
}

pub fn render(report: &Report, options: &RenderOptions) -> String {
    render_items(
        report.files.iter().map(Item::File),
        options,
        report.files.len() > 1,
    )
}

/// `paths`: more than one file is shown, so block headers name theirs.
pub(crate) fn render_items<'a>(
    items: impl IntoIterator<Item = Item<'a>>,
    options: &RenderOptions,
    paths: bool,
) -> String {
    let mut writer = ItemWriter::new(options, paths);
    for item in items {
        writer.push(item);
    }
    writer.finish()
}

/// The output of items rendered one at a time, so that a caller need hold
/// no more than the item it is on. Files are separated by a blank line,
/// unless other text lies between them.
pub(crate) struct ItemWriter<'a> {
    renderer: Renderer<'a>,
    output: String,
    after_file: bool,
}

impl<'a> ItemWriter<'a> {
    /// `paths`: whether block headers name their file, as they do when the
    /// output shows more than one.
    pub(crate) fn new(options: &'a RenderOptions, paths: bool) -> Self {
        let mut output = String::new();
        if options.osc1717 {
            output.push_str(osc1717e::HANDSHAKE);
        }
        Self {
            renderer: Renderer::new(options, paths),
            output,
            after_file: false,
        }
    }

    pub(crate) fn push(&mut self, item: Item) {
        match item {
            Item::File(file) => {
                let lines = self.renderer.file(file);
                self.push_file(lines);
            }
            Item::Text(text) => self.push_text(text),
        }
    }

    pub(crate) fn push_text(&mut self, text: &str) {
        self.output.push_str(text);
        self.after_file = false;
    }

    /// A line outside any file diff, with the bar of a diffstat's in colour.
    pub(crate) fn push_line(&mut self, line: &str) {
        let Some((start, added, removed)) = diffstat_bar(line) else {
            self.push_text(line);
            return;
        };
        self.output.push_str(start);
        let palette = &self.renderer.palette;
        for (tint, bar) in [(&palette.added, added), (&palette.removed, removed)] {
            if !bar.is_empty() {
                let bar = self.renderer.paint(&tint.foreground, bar);
                self.output.push_str(&bar);
            }
        }
        self.push_text("\n");
    }

    /// A file's lines from a `Renderer` with the writer's options, which a
    /// caller can run on other threads.
    pub(crate) fn push_file(&mut self, mut lines: Vec<String>) {
        lines.push(String::new());
        if self.after_file {
            self.output.push('\n');
        }
        self.output.push_str(&lines.join("\n"));
        self.after_file = true;
    }

    pub(crate) fn finish(self) -> String {
        self.output
    }
}

/// A line that `git diff --stat` writes for a file, such as ` a.rs | 3 ++-`, cut
/// into what is before its bar, the `+`s and the `-`s. A commit message, which
/// may quote one, is indented further.
fn diffstat_bar(line: &str) -> Option<(&str, &str, &str)> {
    let line = line.strip_suffix('\n')?;
    if line.strip_prefix(' ')?.starts_with(' ') {
        return None;
    }
    let (_, change) = line.rsplit_once(" | ")?;
    let (count, bar) = change.trim_start().split_once(' ')?;
    let removed = bar.trim_start_matches('+');
    if count.parse::<usize>().is_err() || removed.contains(|c| c != '-') {
        return None;
    }
    let (start, _) = line.split_at_checked(line.len() - bar.len())?;
    let (added, _) = bar.split_at_checked(bar.len() - removed.len())?;
    Some((start, added, removed))
}

/// The most rows an image preview takes.
const PREVIEW_ROWS: usize = 16;
/// Columns between the old and new previews.
const PREVIEW_GAP: usize = 3;

struct ImageView {
    stats: String,
    preview: Vec<String>,
}

pub(crate) struct Renderer<'a> {
    options: &'a RenderOptions,
    palette: Palette,
    /// Whether block headers name their file: only where there are others.
    paths: bool,
}

impl<'a> Renderer<'a> {
    pub(crate) fn new(options: &'a RenderOptions, paths: bool) -> Self {
        Self {
            options,
            palette: Palette::new(options.theme, &options.colors, options.emphasis),
            paths,
        }
    }

    fn header(&self, path: &str, old_path: Option<&str>, details: &str) -> String {
        let name = match old_path {
            Some(old_path) => format!("{old_path} → {path}"),
            None => path.to_owned(),
        };
        format!(
            "{}{}{}",
            self.diff_line(LineKind::FileHeader, None, None, path),
            self.paint(BOLD, &name),
            self.paint(DIM, &format!(" · {details}"))
        )
    }

    /// Says so when a file cannot be staged by entity, rather than leave rows
    /// that silently cannot.
    fn stage_note(&self, file: &FileChange) -> String {
        match &file.plan {
            Err(reason) if self.options.osc1717 => format!(" · no entity records: {reason}"),
            _ => String::new(),
        }
    }

    fn record(&self, record: &Record) -> String {
        if self.options.osc1717 {
            record.escape_sequence()
        } else {
            String::new()
        }
    }

    fn diff_line(
        &self,
        kind: LineKind,
        new: Option<usize>,
        old: Option<usize>,
        path: &str,
    ) -> String {
        self.record(&Record::Line(Line {
            kind,
            new_line: new.map(record_number),
            old_line: old.map(record_number),
            path: path.to_owned(),
        }))
    }

    fn span(&self, new: &Range<usize>, old: &Range<usize>, path: &str) -> String {
        self.record(&Record::Span(osc1717e::Span {
            new_lines: record_range(new),
            old_lines: record_range(old),
            path: path.to_owned(),
        }))
    }

    /// The header's records, and the line records an inline first row keeps.
    fn entity_records(
        &self,
        tags: &Tags,
        entity: &EntityChange,
        collapsed: bool,
    ) -> (String, String) {
        // A unit with no lines (a move), or the only unit of an entity shown
        // without rows, is staged from the header row; the units of a
        // collapsed entity with several are staged together, as the entity.
        let units = tags.entity.map_or(&[][..], |entity| entity.units);
        let header_unit = match units {
            [unit] if collapsed => Some(unit),
            _ if collapsed => None,
            _ => units.iter().find(|unit| {
                unit.kind == UnitKind::Header
                    && unit.old_lines.is_none()
                    && unit.new_lines.is_none()
            }),
        };
        let line_records = self.line_records(tags, entity);
        let header = self.stage_record(tags, header_unit.map(|unit| unit.index)) + &line_records;
        (header, line_records)
    }

    /// The breadcrumb record and one `e` record per run of git's changed
    /// lines that falls inside the entity's spans, hidden lines included.
    fn line_records(&self, tags: &Tags, entity: &EntityChange) -> String {
        let unit_lines: Vec<LinePair> = tags
            .entity
            .into_iter()
            .flat_map(|entity| entity.units)
            .map(ChangeUnit::lines)
            .collect();
        let spans = tags
            .lines
            .into_iter()
            .flat_map(|lines| lines.runs_of(entity, &unit_lines));
        self.breadcrumb_record(tags, entity)
            + &spans
                .map(|(old, new)| self.span(&new, &old, tags.path))
                .collect::<String>()
    }

    /// Which entity (and change unit) a row belongs to, for staging it with
    /// `semdiff patch`.
    fn stage_record(&self, tags: &Tags, unit: Option<usize>) -> String {
        let Some(entity) = tags
            .entity
            .filter(|entity| tags.lines.is_none_or(|lines| !lines.refuses(entity.id)))
        else {
            return String::new();
        };
        self.stage_record_of(entity.id, unit, tags.path)
    }

    /// The header's name chain, so a viewer can name the entity of its rows
    /// without splitting the id, whose names may themselves contain `::`.
    fn breadcrumb_record(&self, tags: &Tags, entity: &EntityChange) -> String {
        let Some(tag) = tags.entity else {
            return String::new();
        };
        self.breadcrumb_record_of(tag.id, &chain(entity, " → "), tags.path)
    }

    fn breadcrumb_record_of(&self, id: &str, breadcrumb: &str, path: &str) -> String {
        self.record(&Record::Breadcrumb(Breadcrumb {
            id: id.to_owned(),
            breadcrumb: breadcrumb.to_owned(),
            path: path.to_owned(),
        }))
    }

    fn stage_record_of(&self, id: &str, unit: Option<usize>, path: &str) -> String {
        self.record(&Record::Entity(Entity {
            unit: unit.map(record_number),
            id: id.to_owned(),
            path: path.to_owned(),
        }))
    }

    fn paint(&self, style: &str, text: &str) -> String {
        if self.options.color {
            format!("\x1b[{style}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }

    fn tagged_row(
        &self,
        tags: &Tags,
        row: &Row,
        margin: &str,
        unit: Option<usize>,
        moved: bool,
        highlights: Option<RowHighlights<'_>>,
    ) -> String {
        let rendered = match (highlights, row) {
            (
                Some(RowHighlights {
                    new: Some(file),
                    whole_added: true,
                    ..
                }),
                Row::Changed {
                    change: Change::Added,
                    text,
                    spans,
                    new: Some(line_number),
                    ..
                },
            ) if spans.is_empty() && !moved => {
                let marker_fg = &self.palette.added.foreground;
                let prefix = format!("\x1b[{marker_fg}m+\x1b[{DEFAULT_FOREGROUND}m ");
                self.highlighted_line(&prefix, text, *line_number, file, false)
            }
            (
                Some(RowHighlights {
                    new, changes: true, ..
                }),
                Row::Changed {
                    change,
                    text,
                    spans,
                    new: new_line,
                    ..
                },
            ) if !moved => {
                let syntax = match change.side() {
                    Side::Removed => None,
                    Side::Added => new.zip(*new_line),
                };
                self.highlighted_changed(*change, text, spans, syntax)
            }
            (
                Some(RowHighlights {
                    new: Some(file),
                    changes: true,
                    ..
                }),
                Row::Replaced {
                    before,
                    pieces,
                    new,
                    ..
                },
            ) => self.highlighted_replaced(before, pieces, *new, file),
            (
                Some(RowHighlights {
                    new: Some(file), ..
                }),
                Row::Context {
                    text,
                    new,
                    moved: false,
                    ..
                },
            ) => self.highlighted_line(&format!("\x1b[{DIM}m  "), text, *new, file, true),
            _ => self.row(row, moved),
        };
        let shown = format!("{margin}{rendered}");
        match row {
            Row::Elided(_) => return shown,
            // Keeps the entity's selection in a viewer unbroken across the row.
            Row::Member { .. } => return self.stage_record(tags, unit) + &shown,
            _ => {}
        }
        let stage = row
            .lines()
            .and_then(|(old, new)| {
                self.stage_record_elsewhere(tags, old, new).or_else(|| {
                    unit.is_none()
                        .then(|| self.blank_row_records(tags, old, new))
                        .flatten()
                })
            })
            .unwrap_or_else(|| self.stage_record(tags, unit));
        stage + &self.line_record(tags, row, unit) + &shown
    }

    /// The `s` record of a line that another entity stages: a member that
    /// moved out of or into an entity staged whole is staged on its own, also
    /// from the entity's rows; a declaration inside a statement, with the
    /// unit of that statement.
    fn stage_record_elsewhere(
        &self,
        tags: &Tags,
        old: Option<usize>,
        new: Option<usize>,
    ) -> Option<String> {
        let entity = tags
            .entity
            .filter(|entity| tags.whole || entity.inside_statement)?;
        let lines = tags.lines?;
        let (owner, unit) = lines
            .row_owner(old, new)
            .filter(|(owner, _)| !lines.refuses(owner))?;
        let unit = unit.filter(|_| entity.inside_statement);
        (owner != entity.id).then(|| self.stage_record_of(owner, unit, tags.path))
    }

    /// The records of a blank line beside a nested entity that is staged with
    /// it. Its breadcrumb too, as the row can come before the entity's header.
    fn blank_row_records(
        &self,
        tags: &Tags,
        old: Option<usize>,
        new: Option<usize>,
    ) -> Option<String> {
        let entity = tags.entity?;
        let lines = tags.lines?;
        let (owner, breadcrumb) = lines
            .blank_row_owner(old, new)
            .filter(|(owner, _)| *owner != entity.id && !lines.refuses(owner))?;
        Some(
            self.stage_record_of(owner, None, tags.path)
                + &self.breadcrumb_record_of(owner, breadcrumb, tags.path),
        )
    }

    /// The records of the new line `new` and of the old lines `old` and
    /// `hidden` it stands for, one for each run of them.
    fn joined_span(&self, old: usize, hidden: &[usize], new: usize, path: &str) -> String {
        let mut runs: Vec<(usize, usize)> = vec![(old, old)];
        for &line in hidden {
            match runs.last_mut() {
                Some((_, last)) if *last + 1 == line => *last = line,
                _ => runs.push((line, line)),
            }
        }
        let mut shown = new..new + 1;
        runs.into_iter()
            .map(|(first, last)| {
                let new = std::mem::take(&mut shown);
                self.span(&new, &(first..last + 1), path)
            })
            .collect()
    }

    /// The record naming the line of git's diff that the row stands for.
    fn line_record(&self, tags: &Tags, row: &Row, unit: Option<usize>) -> String {
        let path = tags.path;
        let (change, old, new) = match *row {
            // A line drawn as context because only its layout changed (code
            // re-indented inside a new block, a list reflowed onto several
            // lines) is still a change to git; a stray line that git aligned
            // with a neighbour's brace stays context.
            Row::Context {
                old,
                new,
                ref hidden,
                moved,
                ..
            } => {
                // A line the entity shares with a child (the first line of a
                // compact YAML item) is the child's to stage.
                let childs = tags.lines.zip(tags.entity).is_some_and(|(lines, entity)| {
                    lines
                        .row_owner(Some(old), Some(new))
                        .and_then(|(owner, _)| owner.strip_prefix(entity.id))
                        .is_some_and(|rest| rest.starts_with("::"))
                });
                let outside_units = tags
                    .entity
                    .is_some_and(|entity| !entity.units.is_empty() && unit.is_none());
                // A line that a moved member shares with the class it left or
                // went to has a row of its own there.
                let has_own_row = |old, new| {
                    moved
                        && tags.lines.zip(tags.entity).is_some_and(|(lines, entity)| {
                            lines
                                .row_owner(old, new)
                                .is_some_and(|(owner, _)| owner != entity.id)
                        })
                };
                let changed = |old, new| {
                    !childs
                        && !has_own_row(old, new)
                        && !outside_units
                        && tags.lines.is_some_and(|lines| {
                            lines.is_changed(old, new) && !lines.is_stray(old, new)
                        })
                };
                match (changed(Some(old), None), changed(None, Some(new))) {
                    (true, true) => {
                        return self.joined_span(old, hidden, new, path);
                    }
                    (false, true) if unit.is_some() => {
                        return self.joined_span(old, hidden, new, path);
                    }
                    (false, true) => (Change::Added, None, Some(new)),
                    // The old line may be one a reflow hid, not the row's text.
                    (true, false) => return self.span(&(0..0), &(old..old + 1), path),
                    (false, false) => {
                        return self.diff_line(LineKind::Context, Some(new), None, path);
                    }
                }
            }
            Row::Elided(_) | Row::Member { .. } => return String::new(),
            Row::Replaced {
                old,
                new,
                ref hidden,
                ..
            } if !hidden.is_empty() => return self.joined_span(old, hidden, new, path),
            Row::Replaced { old, new, .. } => (Change::Gained, Some(old), Some(new)),
            Row::Changed {
                change, old, new, ..
            } => (change, old, new),
        };
        // A row that semdiff's own line diff makes a change but git's does not
        // (the line-diff fallback of a broken entity) has no identity to state;
        // a whole-added/deleted entity or a change unit states every one of its lines.
        if !tags.whole
            && unit.is_none()
            && !tags.lines.is_none_or(|lines| lines.is_changed(old, new))
        {
            return String::new();
        }
        match (change, old, new) {
            (Change::Removed, Some(old), _) | (Change::Lost, Some(old), None) => {
                let position = tags.lines.map_or(old, |lines| lines.new_position(old));
                self.diff_line(LineKind::Deleted, Some(position), Some(old), path)
            }
            (Change::Added, _, Some(new)) | (Change::Gained, None, Some(new)) => {
                self.diff_line(LineKind::Added, Some(new), None, path)
            }
            (Change::Gained | Change::Lost, Some(old), Some(new)) => {
                self.span(&(new..new + 1), &(old..old + 1), path)
            }
            _ => String::new(),
        }
    }

    /// `moved`: a changed row of a block that moved, marked `‹` where it
    /// was and `›` where it is.
    fn row(&self, row: &Row, moved: bool) -> String {
        match row {
            Row::Context {
                text, moved: true, ..
            } => self.marked(Change::Added, true, text, &[]),
            Row::Context { text, .. } => self.paint(DIM, &format!("  {text}")),
            Row::Elided(count) => {
                let noun = if *count == 1 { "line" } else { "lines" };
                self.paint(DIM, &format!("  ⋯ {count} unchanged {noun}"))
            }
            Row::Member { label, .. } => self.paint(DIM, &format!("  ⋯ {label}")),
            Row::Changed {
                change,
                text,
                spans,
                ..
            } => self.marked(*change, moved, text, spans),
            Row::Replaced { before, pieces, .. } => self.replaced(before, pieces),
        }
    }

    /// Neutral tint, like a loss-only line: neither colour dominates.
    fn replaced(&self, before: &str, pieces: &[Piece]) -> String {
        if !self.options.color {
            let mut line = format!("~ {before}");
            for piece in added_first(pieces) {
                match piece {
                    Piece::Unchanged(text) => line.push_str(text),
                    Piece::Removed(text) => line.push_str(&format!("[-{text}-]")),
                    Piece::Added(text) => line.push_str(&format!("{{+{text}+}}")),
                }
            }
            return line;
        }
        let palette = &self.palette;
        let rest = palette.spanned_foreground(LOST_FOREGROUND);
        let mut line = format!("\x1b[{rest}m~ {before}");
        let mut struck = false;
        // A foreground cannot show whitespace, so a span of it has its
        // background either way, which the next piece then clears.
        let mut background = false;
        for piece in added_first(pieces) {
            let (tint, text) = match piece {
                Piece::Unchanged(text) => (None, text),
                Piece::Removed(text) => (Some(&palette.removed), text),
                Piece::Added(text) => (Some(&palette.added), text),
            };
            let whitespace = tint.filter(|_| text.trim().is_empty() && !palette.span_background);
            let start = match (whitespace, tint) {
                (Some(tint), _) => tint.emphasis.to_string(),
                (None, Some(tint)) => palette.span_start(tint).to_owned(),
                (None, None) => palette.span_end(rest).to_owned(),
            };
            let start = if background && whitespace.is_none() {
                format!("49;{start}")
            } else {
                start
            };
            background = whitespace.is_some();
            let strike = match (struck, matches!(piece, Piece::Removed(_))) {
                (false, true) => ";9",
                (true, false) => ";29",
                _ => "",
            };
            struck = matches!(piece, Piece::Removed(_));
            line.push_str(&format!("\x1b[{start}{strike}m{text}"));
        }
        line.push_str("\x1b[0m");
        line
    }

    fn marked(&self, change: Change, moved: bool, text: &str, spans: &[Range<usize>]) -> String {
        let palette = &self.palette;
        let (marker, tint) = match (moved, change.side()) {
            (true, Side::Removed) => ('‹', &palette.moved_from),
            (true, Side::Added) => ('›', &palette.moved_to),
            (false, Side::Removed) => (change.marker(), &palette.removed),
            (false, Side::Added) => (change.marker(), &palette.added),
        };
        // The line's foreground and that of the rest of it when it has spans.
        let foregrounds = self.options.color.then(|| {
            let line = if change == Change::Lost {
                LOST_FOREGROUND
            } else {
                &tint.foreground
            };
            (line, self.palette.spanned_foreground(line))
        });
        let (open, close) = if let Some((_, rest)) = foregrounds {
            let (strike_on, strike_off) = if change == Change::Lost {
                (";9", ";29")
            } else {
                ("", "")
            };
            (
                format!("\x1b[{}{strike_on}m", self.palette.span_start(tint)),
                format!("\x1b[{}{strike_off}m", self.palette.span_end(rest)),
            )
        } else if change.side() == Side::Removed {
            ("[-".to_owned(), "-]".to_owned())
        } else {
            ("{+".to_owned(), "+}".to_owned())
        };
        let spans = if foregrounds.is_none() && has_markers(text) {
            &[]
        } else {
            spans
        };
        let mut body = String::new();
        let mut cursor = 0;
        let mut painted = false;
        for span in spans {
            let start = span.start.max(cursor).min(text.len());
            let end = span.end.min(text.len());
            if start >= end {
                continue;
            }
            let start = start_after_operator_gap(text, cursor, start);
            body.push_str(text.get(cursor..start).unwrap_or_default());
            let span_text = text.get(start..end).unwrap_or_default();
            // As in `replaced`, a foreground cannot show whitespace.
            if foregrounds.is_some() && !palette.span_background && span_text.trim().is_empty() {
                body.push_str(&format!(
                    "\x1b[{}m{span_text}\x1b[49m{close}",
                    tint.emphasis
                ));
            } else {
                body.push_str(&open);
                body.push_str(span_text);
                body.push_str(&close);
            }
            painted = true;
            cursor = end;
        }
        body.push_str(text.get(cursor..).unwrap_or_default());
        match foregrounds {
            Some((line, rest)) if painted && rest != line => {
                format!("\x1b[{line}m{marker}\x1b[{rest}m {body}\x1b[0m")
            }
            Some((line, _)) => format!("\x1b[{line}m{marker} {body}\x1b[0m"),
            None => format!("{marker} {body}"),
        }
    }

    fn highlighted_line(
        &self,
        prefix: &str,
        text: &str,
        line_number: usize,
        highlights: &FileHighlights,
        dim: bool,
    ) -> String {
        if text.is_empty() {
            if dim {
                return format!("\x1b[{DIM}m  \x1b[0m");
            }
            return format!("\x1b[{}m+ \x1b[0m", self.palette.added.foreground);
        }
        let Some((original_len, spans)) = highlights.line(line_number) else {
            return format!("{prefix}{text}\x1b[0m");
        };
        let reset = |previous: highlight::Highlight| {
            if dim && previous == highlight::Highlight::Strong {
                // `22` clears both bold and dim, so re-enable dim right after.
                "22;2"
            } else {
                previous.reset_sgr()
            }
        };
        let removed = original_len.saturating_sub(text.len());
        let mut line = prefix.to_owned();
        let mut cursor = 0;
        let mut active: Option<highlight::Highlight> = None;
        for (span, style) in spans {
            let start = span
                .start
                .saturating_sub(removed)
                .max(cursor)
                .min(text.len());
            let end = span.end.saturating_sub(removed).min(text.len());
            if start >= end {
                continue;
            }
            if cursor < start {
                if let Some(previous) = active.take() {
                    line.push_str(&format!("\x1b[{}m", reset(previous)));
                }
                line.push_str(text.get(cursor..start).unwrap_or_default());
            }
            if active != Some(*style) {
                match active {
                    Some(previous) if previous.is_attribute() || style.is_attribute() => {
                        line.push_str(&format!(
                            "\x1b[{};{}m",
                            reset(previous),
                            style.sgr(self.options.theme)
                        ));
                    }
                    _ => line.push_str(&format!("\x1b[{}m", style.sgr(self.options.theme))),
                }
                active = Some(*style);
            }
            line.push_str(text.get(start..end).unwrap_or_default());
            cursor = end;
        }
        if cursor < text.len() {
            if let Some(previous) = active {
                line.push_str(&format!("\x1b[{}m", reset(previous)));
            }
            line.push_str(text.get(cursor..).unwrap_or_default());
        }
        line.push_str("\x1b[0m");
        line
    }

    /// Renders a changed line (`-`, `+`, or `~` gain/loss) with red/green
    /// backgrounds (`SyntaxMode::All`), applying syntax foregrounds on added
    /// lines and monochrome text on removed lines.
    fn highlighted_changed(
        &self,
        change: Change,
        text: &str,
        spans: &[Range<usize>],
        highlights: Option<(&FileHighlights, usize)>,
    ) -> String {
        let marker = change.marker();
        let (marker_fg, line_bg, token_bg) = match change {
            Change::Removed => (
                &*self.palette.removed.foreground,
                Some(&*self.palette.syntax_bg.removed_line),
                &*self.palette.syntax_bg.removed_token,
            ),
            Change::Added => (
                &*self.palette.added.foreground,
                Some(&*self.palette.syntax_bg.added_line),
                &*self.palette.syntax_bg.added_token,
            ),
            Change::Gained => (
                &*self.palette.added.foreground,
                None,
                &*self.palette.syntax_bg.added_token,
            ),
            Change::Lost => (
                LOST_FOREGROUND,
                None,
                &*self.palette.syntax_bg.removed_token,
            ),
        };
        let mut line = match line_bg {
            Some(bg) => format!("\x1b[{bg};{marker_fg}m{marker}\x1b[{DEFAULT_FOREGROUND}m "),
            None => format!("\x1b[{marker_fg}m{marker}\x1b[{DEFAULT_FOREGROUND}m "),
        };
        if text.is_empty() {
            line.push_str("\x1b[0m");
            return line;
        }
        let (removed, syntax_spans) = highlights
            .and_then(|(file, line_number)| file.line(line_number))
            .map_or((0, &[][..]), |(original_len, spans)| {
                (original_len.saturating_sub(text.len()), spans)
            });

        // Adjust changed spans the same way `marked` does.
        let mut change_spans: Vec<Range<usize>> = Vec::with_capacity(spans.len());
        let mut cursor = 0;
        for span in spans {
            let start = span.start.max(cursor).min(text.len());
            let end = span.end.min(text.len());
            if start < end {
                let start = start_after_operator_gap(text, cursor, start);
                change_spans.push(start..end);
                cursor = end;
            }
        }

        let mut adjusted_syntax: Vec<(Range<usize>, highlight::Highlight)> =
            Vec::with_capacity(syntax_spans.len());
        for (span, style) in syntax_spans {
            let start = span.start.saturating_sub(removed).min(text.len());
            let end = span.end.saturating_sub(removed).min(text.len());
            if start < end {
                adjusted_syntax.push((start..end, *style));
            }
        }

        let mut boundaries =
            Vec::with_capacity(2 + (adjusted_syntax.len() + change_spans.len()) * 2);
        boundaries.push(0);
        boundaries.push(text.len());
        for (range, _) in &adjusted_syntax {
            boundaries.push(range.start);
            boundaries.push(range.end);
        }
        for range in &change_spans {
            boundaries.push(range.start);
            boundaries.push(range.end);
        }
        boundaries.sort_unstable();
        boundaries.dedup();

        let strike_changed = change == Change::Lost;
        let base_bg = line_bg.unwrap_or("49");
        let mut active_fg: Option<highlight::Highlight> = None;
        let mut in_change = false;
        let mut syntax_index = 0;
        let mut change_index = 0;

        for window in boundaries.windows(2) {
            let [start, end] = *window else { continue };
            if start >= end {
                continue;
            }
            while adjusted_syntax
                .get(syntax_index)
                .is_some_and(|(range, _)| range.end <= start)
            {
                syntax_index += 1;
            }
            while change_spans
                .get(change_index)
                .is_some_and(|range| range.end <= start)
            {
                change_index += 1;
            }
            let next_fg = adjusted_syntax
                .get(syntax_index)
                .filter(|(range, _)| range.start <= start && start < range.end)
                .map(|(_, style)| *style);
            let next_change = change_spans
                .get(change_index)
                .is_some_and(|range| range.start <= start && start < range.end);

            let mut codes: Vec<&str> = Vec::new();
            if next_change != in_change {
                codes.push(if next_change { token_bg } else { base_bg });
                if strike_changed {
                    codes.push(if next_change { "9" } else { "29" });
                }
                in_change = next_change;
            }
            if next_fg != active_fg {
                match (active_fg, next_fg) {
                    (Some(previous), None) => codes.push(previous.reset_sgr()),
                    (Some(previous), Some(style))
                        if previous.is_attribute() || style.is_attribute() =>
                    {
                        codes.push(previous.reset_sgr());
                        codes.push(style.sgr(self.options.theme));
                    }
                    (_, Some(style)) => codes.push(style.sgr(self.options.theme)),
                    (None, None) => {}
                }
                active_fg = next_fg;
            }
            if !codes.is_empty() {
                line.push_str(&format!("\x1b[{}m", codes.join(";")));
            }
            line.push_str(text.get(start..end).unwrap_or_default());
        }
        line.push_str("\x1b[0m");
        line
    }

    /// Renders an inline-replaced (`~`) line with syntax foregrounds for new-side
    /// text and subtle red/green backgrounds for removed and added pieces.
    fn highlighted_replaced(
        &self,
        before: &str,
        pieces: &[Piece],
        new_line: usize,
        highlights: &FileHighlights,
    ) -> String {
        let new_len: usize = before.len()
            + pieces
                .iter()
                .map(|piece| match piece {
                    Piece::Unchanged(text) | Piece::Added(text) => text.len(),
                    Piece::Removed(_) => 0,
                })
                .sum::<usize>();
        let (removed, syntax_spans) = highlights
            .line(new_line)
            .map_or((0, &[][..]), |(original_len, spans)| {
                (original_len.saturating_sub(new_len), spans)
            });

        let mut line = format!("\x1b[{DEFAULT_FOREGROUND}m~ ");
        let mut active_fg: Option<highlight::Highlight> = None;
        let theme = self.options.theme;

        let push_highlighted = |line: &mut String,
                                active_fg: &mut Option<highlight::Highlight>,
                                slice: &str,
                                offset: usize| {
            let slice_start = removed + offset;
            let slice_end = slice_start + slice.len();
            let mut cursor = slice_start;
            for (span, style) in syntax_spans {
                if span.end <= slice_start {
                    continue;
                }
                if span.start >= slice_end {
                    break;
                }
                let start = span.start.max(cursor);
                let end = span.end.min(slice_end);
                if start >= end {
                    continue;
                }
                if cursor < start {
                    if let Some(previous) = active_fg.take() {
                        line.push_str(&format!("\x1b[{}m", previous.reset_sgr()));
                    }
                    line.push_str(
                        slice
                            .get(cursor - slice_start..start - slice_start)
                            .unwrap_or_default(),
                    );
                }
                if *active_fg != Some(*style) {
                    match *active_fg {
                        Some(previous) if previous.is_attribute() || style.is_attribute() => {
                            line.push_str(&format!(
                                "\x1b[{};{}m",
                                previous.reset_sgr(),
                                style.sgr(theme)
                            ));
                        }
                        _ => line.push_str(&format!("\x1b[{}m", style.sgr(theme))),
                    }
                    *active_fg = Some(*style);
                }
                line.push_str(
                    slice
                        .get(start - slice_start..end - slice_start)
                        .unwrap_or_default(),
                );
                cursor = end;
            }
            if cursor < slice_end {
                if let Some(previous) = active_fg.take() {
                    line.push_str(&format!("\x1b[{}m", previous.reset_sgr()));
                }
                line.push_str(slice.get(cursor - slice_start..).unwrap_or_default());
            }
        };

        let mut new_offset = 0;
        push_highlighted(&mut line, &mut active_fg, before, new_offset);
        new_offset += before.len();

        let added_bg = &*self.palette.syntax_bg.added_token;
        let removed_bg = &*self.palette.syntax_bg.removed_token;
        let removed_fg = &*self.palette.removed.foreground;

        for piece in added_first(pieces) {
            match piece {
                Piece::Unchanged(text) => {
                    push_highlighted(&mut line, &mut active_fg, text, new_offset);
                    new_offset += text.len();
                }
                Piece::Added(text) => {
                    line.push_str(&format!("\x1b[{added_bg}m"));
                    push_highlighted(&mut line, &mut active_fg, text, new_offset);
                    line.push_str("\x1b[49m");
                    new_offset += text.len();
                }
                Piece::Removed(text) => {
                    if let Some(previous) = active_fg.take() {
                        line.push_str(&format!("\x1b[{}m", previous.reset_sgr()));
                    }
                    line.push_str(&format!(
                        "\x1b[{removed_bg};{removed_fg};9m{text}\x1b[49;{DEFAULT_FOREGROUND};29m"
                    ));
                }
            }
        }
        line.push_str("\x1b[0m");
        line
    }

    fn file_syntax(
        &self,
        language: Option<Language>,
        new_text: &str,
        status: FileStatus,
    ) -> Option<FileSyntax> {
        if !self.options.color || self.options.syntax == SyntaxMode::Off {
            return None;
        }
        let new = (status != FileStatus::Deleted && !new_text.is_empty())
            .then(|| language.and_then(|language| highlight::highlight_file(language, new_text)))
            .flatten();
        (new.is_some() || self.options.syntax == SyntaxMode::All).then_some(FileSyntax { new })
    }

    /// `one_block`: the rows are one entity's, so moved blocks are marked
    /// (`moved_rows`) and the block dedents as a whole; a file's line diff
    /// spans unrelated hunks, and each dedents on its own.
    fn rows(
        &self,
        tags: &Tags,
        mut rows: Vec<Row>,
        one_block: bool,
        highlights: Option<RowHighlights<'_>>,
    ) -> Block {
        let indentation = if one_block {
            dedent_deep_rows(&mut rows, tags.dedent)
        } else {
            for hunk in rows.split_mut(|row| matches!(row, Row::Elided(_))) {
                dedent_deep_rows(hunk, None);
            }
            None
        };
        let units = tags.entity.map_or(&[][..], |entity| entity.units);
        let unit_of = tags.units_of(&rows);
        let staged_by = Tags {
            entity: tags.staged,
            ..*tags
        }
        .units_of(&rows);
        let moved = if one_block {
            moved_rows(&rows)
        } else {
            vec![false; rows.len()]
        };
        unemphasise_one_sided_runs(&mut rows, &moved);
        unemphasise_mostly_changed(&mut rows);
        unemphasise_unmatched(&mut rows);
        // Rows of one part are next to each other in the file.
        let parts = if one_block {
            row_parts(&rows, &moved, &unit_of, tags.lines)
        } else {
            Vec::new()
        };
        let mut placed: Vec<PlacedRow> = rows
            .into_iter()
            .zip(unit_of)
            .zip(staged_by)
            .zip(moved)
            .map(|(((row, unit), staged_by), moved)| PlacedRow {
                row,
                unit,
                staged_by,
                moved,
            })
            .collect();
        if one_block {
            for part in &parts {
                let part = placed.get_mut(part.clone()).unwrap_or_default();
                order_changed_rows(part, self.options);
            }
        } else {
            order_changed_rows(&mut placed, self.options);
        }
        let ((rows, unit_of), moved): ((Vec<Row>, Vec<_>), Vec<_>) = placed
            .into_iter()
            .map(|placed| ((placed.row, placed.unit), placed.moved))
            .unzip();
        let (margins, margin) = self.unit_margins(units, &unit_of, tags.margin);
        let runs = parts
            .into_iter()
            .filter_map(|part| row_run(part, &rows, &moved, tags.lines))
            .collect();
        Block {
            lines: rows
                .iter()
                .zip(&margins)
                .zip(&unit_of)
                .zip(&moved)
                .map(|(((row, margin), unit), moved)| {
                    self.tagged_row(tags, row, margin, *unit, *moved, highlights)
                })
                .collect(),
            runs,
            placed: 0,
            members: rows
                .iter()
                .enumerate()
                .filter_map(|(index, row)| match row {
                    Row::Member { children, .. } if !children.is_empty() => {
                        Some((index, children.to_vec()))
                    }
                    _ => None,
                })
                .collect(),
            indentation,
            margin,
        }
    }

    /// The change-unit column in front of each row, only when records are
    /// requested and the entity has units: `u1 ─` for a one-row unit,
    /// `u2 ┌`, `│`, `└` for a longer one. Where git's line order interleaves
    /// two units, each unbroken run of a unit's rows gets a bracket of its own.
    /// `least`: the width of the labels at least, for rows composed with
    /// others'. The width, 0 without a margin.
    fn unit_margins(
        &self,
        units: &[ChangeUnit],
        unit_of: &[Option<usize>],
        least: usize,
    ) -> (Vec<String>, usize) {
        let own = units
            .iter()
            .map(|unit| unit.index)
            .max()
            .filter(|_| self.options.osc1717)
            .map_or(0, |widest| widest.to_string().len() + 1);
        let width = own.max(least);
        if width == 0 {
            return (vec![String::new(); unit_of.len()], 0);
        }
        // The first and last row of each run of a unit's rows that no other
        // unit's row interrupts, and the run each row of a unit is in.
        let mut runs: Vec<(usize, usize, usize)> = Vec::new();
        let mut run_of = vec![None; unit_of.len()];
        for (position, unit) in unit_of.iter().enumerate() {
            let Some(unit) = *unit else {
                continue;
            };
            match runs.last_mut() {
                Some((last_unit, _, last)) if *last_unit == unit => *last = position,
                _ => runs.push((unit, position, position)),
            }
            if let Some(slot) = run_of.get_mut(position) {
                *slot = Some(runs.len() - 1);
            }
        }
        let margins = run_of
            .iter()
            .enumerate()
            .map(|(position, run)| {
                let (label, glyph) = match run.and_then(|run| runs.get(run)) {
                    Some(&(unit, first, last)) if first == last => (format!("u{unit}"), '─'),
                    Some(&(unit, first, _)) if first == position => (format!("u{unit}"), '┌'),
                    Some(&(_, _, last)) if last == position => (String::new(), '└'),
                    Some(_) => (String::new(), '│'),
                    None if runs
                        .iter()
                        .any(|&(_, first, last)| first < position && position < last) =>
                    {
                        (String::new(), '│')
                    }
                    None => (String::new(), ' '),
                };
                self.paint(DIM, &format!("{label:<width$} {glyph} "))
            })
            .collect();
        (margins, width)
    }

    /// `old` and `new`: the file's lines, to name the scope of each hunk;
    /// empty where they are not known.
    fn line_diff_file(
        &self,
        tags: &Tags,
        old_path: Option<&str>,
        details: &str,
        preview: Vec<String>,
        (rows, scopes): (Vec<Row>, HunkBlocks),
        highlights: Option<RowHighlights<'_>>,
    ) -> Vec<String> {
        let mut lines = if self.options.file_header {
            vec![self.header(tags.path, old_path, details), String::new()]
        } else {
            Vec::new()
        };
        if !preview.is_empty() {
            lines.extend(preview);
            lines.push(String::new());
        }
        for (index, row) in self
            .rows(tags, rows, false, highlights)
            .lines
            .into_iter()
            .enumerate()
        {
            if let Some((scope, shown)) = scopes.get(&index) {
                let span = shown
                    .as_ref()
                    .map_or_default(|shown| self.paint(DIM, &format!(" {}", span_label(shown))));
                lines.push(self.breadcrumb(tags.path, scope) + &span);
            }
            lines.push(row);
        }
        lines
    }

    /// An image file's stats for its header and its preview rows (none
    /// without colour or with `ImageMode::Off`). `None` when the file is no
    /// image or neither side reads as one.
    fn image_view(&self, file: &FileChange) -> Option<ImageView> {
        fn side<'bytes>(
            path: &str,
            bytes: Option<&'bytes [u8]>,
        ) -> Option<(usize, Option<Picture<'bytes>>)> {
            let bytes = bytes?;
            let picture =
                images::format_of(path).and_then(|format| images::probe(bytes, format).ok());
            Some((bytes.len(), picture))
        }
        // A side that no longer reads, such as a working-tree file deleted
        // since the diff, has no image to show, as a side without one.
        let old_bytes = file.old_image.as_ref().and_then(|image| image.read().ok());
        let new_bytes = file.new_image.as_ref().and_then(|image| image.read().ok());
        let old = side(
            file.old_path.as_deref().unwrap_or(&file.path),
            old_bytes.as_deref(),
        );
        let new = side(&file.path, new_bytes.as_deref());
        let describe = |picture: &Option<Picture>| {
            picture
                .as_ref()
                .map_or_else(|| "unreadable".to_owned(), Picture::describe)
        };
        let stats = match (&old, &new) {
            (Some((old_size, old_picture)), Some((new_size, new_picture)))
                if old_picture.is_some() || new_picture.is_some() =>
            {
                let new_label = match (old_picture, new_picture) {
                    (Some(old_picture), Some(new_picture))
                        if old_picture.format == new_picture.format =>
                    {
                        format!("{}×{}", new_picture.width, new_picture.height)
                    }
                    _ => describe(new_picture),
                };
                format!(
                    "{} → {new_label} · {} → {}",
                    describe(old_picture),
                    images::size_label(*old_size),
                    images::size_label(*new_size)
                )
            }
            (Some((size, Some(picture))), None) | (None, Some((size, Some(picture)))) => {
                format!("{} · {}", picture.describe(), images::size_label(*size))
            }
            _ => return None,
        };
        let preview = if self.options.images == ImageMode::Off {
            Vec::new()
        } else {
            self.preview(
                old.and_then(|(_, picture)| picture),
                new.and_then(|(_, picture)| picture),
            )
        };
        Some(ImageView { stats, preview })
    }

    /// The pictures side by side, old on the left under an `old` / `new`
    /// label when both exist.
    fn preview(&self, old: Option<Picture>, new: Option<Picture>) -> Vec<String> {
        let both = old.is_some() && new.is_some();
        let panel = if both {
            self.options.width.saturating_sub(PREVIEW_GAP) / 2
        } else {
            self.options.width
        };
        let draw = |picture: Option<Picture>| {
            let Some(picture) = picture else {
                return (0, Drawing::default());
            };
            let (columns, rows) = picture.cells(panel, PREVIEW_ROWS);
            match picture.draw(self.options.images, columns, rows, self.options.theme) {
                Ok(drawing) => (columns, drawing),
                Err(error) => {
                    let message: String = format!("preview failed: {error}")
                        .chars()
                        .take(panel)
                        .collect();
                    let drawing = Drawing {
                        commands: Vec::new(),
                        rows: vec![self.paint(DIM, &message)],
                    };
                    (message.chars().count(), drawing)
                }
            }
        };
        let ((left_columns, left), (_, right)) = (draw(old), draw(new));
        let mut lines = if both {
            let gap = " ".repeat(PREVIEW_GAP);
            let label = format!(
                "{}{}{gap}{}",
                self.paint(&self.palette.removed.foreground, "old"),
                " ".repeat(panel.saturating_sub("old".len())),
                self.paint(&self.palette.added.foreground, "new")
            );
            let left_padding = " ".repeat(panel.saturating_sub(left_columns));
            let rows = (0..left.rows.len().max(right.rows.len())).map(|row| {
                let right = right.rows.get(row).map_or("", String::as_str);
                match left.rows.get(row) {
                    Some(left) => format!("{left}{left_padding}{gap}{right}"),
                    None => format!("{}{gap}{right}", " ".repeat(panel)),
                }
            });
            std::iter::once(label).chain(rows).collect()
        } else {
            [left.rows, right.rows].concat()
        };
        // One image's chunks must reach the terminal with no other graphics
        // command between them: old's, then new's, all on the first line.
        if let Some(first) = lines.first_mut() {
            first.insert_str(0, &[left.commands, right.commands].concat().concat());
        }
        lines
    }

    pub(crate) fn hunk_file(&self, file: &HunkFile) -> Vec<String> {
        let old_lines: Vec<&str> = text_lines(&file.old_text).collect();
        let new_lines: Vec<&str> = text_lines(&file.new_text).collect();
        let rows = hunk_rows(&file.hunks, old_lines.len());
        let scopes = hunk_scopes(&rows, &old_lines, &new_lines);
        self.line_diff_file(
            &Tags {
                path: &file.path,
                lines: None,
                entity: None,
                staged: None,
                whole: false,
                dedent: None,
                margin: 0,
            },
            file.old_path.as_deref(),
            &format!("line diff{}", state(file.status)),
            Vec::new(),
            (rows, scopes),
            None,
        )
    }

    /// An entity's block, or its blocks when it is the module, whose runs of
    /// lines between other entities are unrelated; none when its changes are
    /// all its children's.
    fn entity_blocks<'file>(
        &self,
        view: &FileView<'file>,
        entity: &'file EntityChange,
    ) -> Vec<ShownBlock<'file>> {
        let FileView {
            file,
            tags,
            plan,
            module,
            orphans,
            comments,
            old_lines,
            new_lines,
            language,
            holders,
            highlights,
        } = *view;
        // An entity that a syntax error keeps from being staged has none.
        let units = plan
            .filter(|_| {
                entity.id == module || tags.lines.is_none_or(|lines| !lines.refuses(&entity.id))
            })
            .map(|plan| plan.change_units(&entity.id));
        let staged = units.as_deref().map(|units| EntityTag {
            id: &entity.id,
            units,
            inside_statement: plan.is_some_and(|plan| plan.is_inside_statement(&entity.id)),
        });
        let tags = Tags {
            // The module's rows are its units in both views.
            entity: staged.filter(|_| self.options.osc1717 || entity.id == module),
            staged,
            whole: matches!(entity.change, ChangeKind::Added | ChangeKind::Deleted),
            ..tags
        };
        // A module entity whose own tokens did not change shows git's
        // changed lines outside the other entities: moved statements,
        // whitespace, the file's end.
        let quiet = entity.id == module
            && !entity.parse_error
            && entity.changed_tokens.old.is_empty()
            && entity.changed_tokens.new.is_empty();
        let whitespace: Vec<LinePair> = if quiet {
            // Whitespace, the file's end and the module's units; another
            // line there is an unchanged entity's that git aligns with its
            // twin.
            let units = plan.map(|plan| plan.change_units(module));
            let (old_moved_along, new_moved_along): (FastSet<usize>, FastSet<usize>) = tags
                .lines
                .into_iter()
                .flat_map(|lines| lines.blanks_moved_along(&file.entities))
                .unzip();
            let owned = |text: &[&str], old: Option<usize>, new: Option<usize>| {
                let line = old.or(new).unwrap_or_default();
                let moved_along = old.is_some_and(|line| old_moved_along.contains(&line))
                    || new.is_some_and(|line| new_moved_along.contains(&line));
                line == text.len()
                    || !moved_along
                        && text
                            .get(line.wrapping_sub(1))
                            .is_none_or(|text| text.trim().is_empty())
                    || units
                        .as_ref()
                        .is_none_or(|units| units.iter().any(|unit| unit_contains(unit, old, new)))
            };
            tags.lines
                .map_or_default(|lines| lines.outside(&file.entities, module))
                .into_iter()
                .flat_map(|(old, new)| {
                    let removed = old
                        .into_iter()
                        .flatten()
                        .filter(|&line| owned(old_lines, Some(line), None))
                        .map(|line| (Some(line..=line), None));
                    let added = new
                        .into_iter()
                        .flatten()
                        .filter(|&line| owned(new_lines, None, Some(line)))
                        .map(|line| (None, Some(line..=line)));
                    removed.chain(added).collect::<Vec<LinePair>>()
                })
                .collect()
        } else if entity.id == module {
            orphans.to_vec()
        } else {
            Vec::new()
        };
        let unit_rows = (entity.id == module)
            .then(|| {
                self.module_rows(
                    &tags,
                    entity,
                    &file.entities,
                    old_lines,
                    new_lines,
                    highlights,
                )
            })
            .flatten()
            .or_else(|| {
                moved_in_list(entity, language).then(|| {
                    self.moved_into_rows(&tags, entity, &file.entities, new_lines, true, highlights)
                })
            });
        let Block {
            lines: mut body,
            runs,
            placed,
            members,
            indentation,
            margin,
        } = unit_rows.unwrap_or_else(|| {
            self.body(
                &tags,
                entity,
                &file.entities,
                &whitespace,
                old_lines,
                new_lines,
                is_field_kind(entity, language),
                highlights,
            )
        });
        // Its changes are its children's blocks.
        if body.is_empty() && entity.change == ChangeKind::Modified {
            return Vec::new();
        }
        // A first row, past the comments above the entity, that names it
        // says what the header's last name would.
        let comment_lines = leading_comment_lines(entity, old_lines, new_lines, comments);
        let own_rows = body.get(placed..).unwrap_or(&body);
        let named_by_first_row = entity.id != module
            && !entity.renamed
            && !entity.reparented
            // Without its name its parent would seem to have moved.
            && !entity.moved
            // An index would match any row showing the same number.
            && entity.kind != "item"
            && entity
                .breadcrumb
                .last()
                .is_some_and(|name| {
                    let name = language.map_or(name.as_str(), |language| language.written_name(name));
                    first_rows_name(own_rows, comment_lines, name)
                });
        let (records, line_records) = self.entity_records(&tags, entity, body.is_empty());
        let resume = (
            self.stage_record(&tags, None),
            self.breadcrumb_record(&tags, entity),
        );
        let [old_holders, new_holders] = holders;
        let holds_changes = old_holders.holds(entity.old_span.as_ref())
            || new_holders.holds(entity.new_span.as_ref());
        let header = |has_whitespace: bool, shown: Option<&RangeInclusive<usize>>| {
            self.entity_header(
                &file.path,
                entity,
                has_whitespace,
                named_by_first_row,
                holds_changes,
                shown,
            )
        };
        if entity.id != module || runs.is_empty() {
            let has_whitespace = entity.id == module && !orphans.is_empty();
            return vec![ShownBlock {
                entity,
                header: records + &header(has_whitespace, None),
                line_records,
                rows: body,
                first_change: None,
                members,
                resume,
                indentation,
                margin,
            }];
        }
        // The module's lines between other entities are unrelated: each
        // run of them is a block of its own, whose header has the lines
        // it shows. Each header names and stages the module; the first
        // also has the records of its changed lines.
        let mut parts = Vec::new();
        for run in runs.into_iter().rev() {
            let rows = body.split_off(run.rows.start);
            let has_whitespace = run.row_lines.iter().any(|&(old, new)| {
                orphans.iter().any(|(old_lines, new_lines)| {
                    let holds = |lines: &Option<RangeInclusive<usize>>, line: Option<usize>| {
                        lines
                            .as_ref()
                            .zip(line)
                            .is_some_and(|(lines, line)| lines.contains(&line))
                    };
                    holds(old_lines, old) || holds(new_lines, new)
                })
            });
            let run_members = members
                .iter()
                .filter(|(row, _)| run.rows.contains(row))
                .map(|(row, ids)| (row - run.rows.start, ids.clone()))
                .collect();
            parts.push(ShownBlock {
                entity,
                header: header(has_whitespace, run.lines.as_ref()),
                line_records: String::new(),
                rows: rows.into_iter().take(run.rows.len()).collect(),
                first_change: run.first_change,
                members: run_members,
                resume: resume.clone(),
                indentation: None,
                margin,
            });
        }
        parts.reverse();
        let mut records = Some(records);
        for part in &mut parts {
            let header_records = records
                .take()
                .unwrap_or_else(|| format!("{}{}", part.resume.0, part.resume.1));
            part.header = header_records + &part.header;
        }
        parts
    }

    pub(crate) fn file(&self, file: &FileChange) -> Vec<String> {
        let old_path = file.old_path.as_deref();
        let image = self.image_view(file);
        if file.binary {
            let Some(ImageView { stats, preview }) = image else {
                return vec![self.header(&file.path, old_path, "binary file changed")];
            };
            let details = format!("{stats}{}", state(file.status));
            let mut lines = vec![self.header(&file.path, old_path, &details)];
            if !preview.is_empty() {
                lines.push(String::new());
                lines.extend(preview);
            }
            return lines;
        }
        let old_text = file.old_text.as_deref().unwrap_or_default();
        let new_text = file.new_text.as_deref().unwrap_or_default();
        let old_lines: Vec<&str> = text_lines(old_text).collect();
        let comments = file
            .language
            .and_then(languages::by_name)
            .map_or_default(LanguagePlugin::comments);
        let new_lines: Vec<&str> = text_lines(new_text).collect();
        let source = FileLines::new(old_text, new_text, file.plan.as_ref().ok(), &file.entities);
        let tags = Tags {
            path: &file.path,
            lines: Some(&source),
            entity: None,
            staged: None,
            whole: false,
            dedent: None,
            margin: 0,
        };
        // A file added or deleted whole has no other side for entities to
        // explain, so its entity blocks would only repeat its lines. One with
        // syntax errors has no entities where their boundaries were unreliable.
        let whole = matches!(file.status, FileStatus::Added | FileStatus::Deleted);
        let unreliable = file.parse_errors && file.entities.is_empty() && !whole;
        if !file.supported || whole || unreliable {
            let rows = window(
                mark_whitespace(
                    mark_relined_end(
                        diff_rows(
                            Run {
                                lines: &old_lines,
                                index: 0,
                                number: 1,
                            },
                            Run {
                                lines: &new_lines,
                                index: 0,
                                number: 1,
                            },
                            &Emphasis::Words,
                        ),
                        source.relined_end,
                    ),
                    &old_lines,
                    &new_lines,
                    Some(&source),
                    |_| true,
                ),
                self.options.context,
                (&[], &[]),
                &[],
                None,
            );
            let (stats, preview) = image
                .map_or_default(|ImageView { stats, preview }| (format!("{stats} · "), preview));
            let details = format!(
                "{stats}{}{}",
                match file.language {
                    Some(language) if file.minified => {
                        format!("{} · minified, line diff", language_label(language))
                    }
                    Some(language) if file.parse_timed_out => {
                        format!(
                            "{} · too slow to parse, line diff",
                            language_label(language)
                        )
                    }
                    Some(language) if unreliable => {
                        format!("{} · syntax error, line diff", language_label(language))
                    }
                    Some(language) if file.supported => language_label(language).to_owned(),
                    _ => "line diff".to_owned(),
                },
                state(file.status)
            );
            let in_data = file
                .language
                .and_then(languages::by_name)
                .is_some_and(LanguagePlugin::is_data);
            let scoped_rows = if unreliable && in_data {
                enclose_in_blocks(rows, &old_lines, &new_lines)
            } else {
                let scopes = hunk_scopes(&rows, &old_lines, &new_lines);
                (rows, scopes)
            };
            let highlights = file
                .supported
                .then(|| {
                    self.file_syntax(
                        file.language.and_then(languages::by_name),
                        new_text,
                        file.status,
                    )
                })
                .flatten();
            let row_highlights = highlights.as_ref().map(|syntax| {
                RowHighlights::of(
                    syntax,
                    file.status == FileStatus::Added,
                    self.options.syntax == SyntaxMode::All,
                )
            });
            return self.line_diff_file(
                &tags,
                old_path,
                &details,
                preview,
                scoped_rows,
                row_highlights,
            );
        }

        let mut lines: Vec<String> = self
            .options
            .file_header
            .then(|| self.file_header(file))
            .into_iter()
            .collect();
        // Entities whose block shows no rows, listed under the file header;
        // the other blocks name theirs.
        let mut rowless: Vec<&EntityChange> = Vec::new();
        let plan = file.plan.as_ref().ok();
        let orphans = plan.map_or_default(StagePlan::orphan_lines);
        let module = module_id(&file.path);
        let start = |entity: &EntityChange| {
            entity
                .new_span
                .as_ref()
                .map(|span| span.start_line)
                .or_else(|| {
                    let old = entity.old_span.as_ref()?.start_line;
                    Some(source.new_of(old))
                })
        };
        let language = file.language.and_then(languages::by_name);
        // A move in a list keeps the header that says where it came from.
        let is_field = |entity: &EntityChange| {
            is_field_kind(entity, language) && !moved_in_list(entity, language)
        };
        let groups = field_groups(&file.entities, &module, is_field, start);
        let holders = [false, true].map(|is_new| {
            Holders::new(
                file.entities
                    .iter()
                    .filter(|entity| entity.id != module)
                    .filter_map(|entity| {
                        if is_new {
                            &entity.new_span
                        } else {
                            &entity.old_span
                        }
                        .as_ref()
                    }),
            )
        });
        let highlights = self.file_syntax(language, new_text, file.status);
        let view = FileView {
            file,
            tags,
            plan,
            module: &module,
            orphans: &orphans,
            comments,
            old_lines: &old_lines,
            new_lines: &new_lines,
            language,
            holders: &holders,
            highlights: highlights.as_ref(),
        };
        let mut blocks: Vec<ShownBlock> = Vec::new();
        for entity in &file.entities {
            blocks.extend(self.entity_blocks(&view, entity));
        }
        // The module's blocks go where the first change each shows is, so
        // that the blocks read down the file; its span is the whole file.
        let (module_blocks, mut ordered): (Vec<_>, Vec<_>) = blocks
            .into_iter()
            .partition(|block| block.entity.id == module);
        for block in module_blocks {
            let to = block.first_change.map_or(0, |first| {
                ordered
                    .iter()
                    .position(|other| {
                        other
                            .first_change
                            .or_else(|| start(other.entity))
                            .is_some_and(|line| line >= first)
                    })
                    .unwrap_or(ordered.len())
            });
            ordered.insert(to, block);
        }
        // A group's block, where its first field's would be, has a row for
        // each field (its block goes there) and `⋯` rows between them.
        for group in &groups {
            let mut fields: Vec<&EntityChange> = file
                .entities
                .iter()
                .filter(|entity| parent_id(entity) == Some(group.id.as_str()))
                .collect();
            fields.sort_by_key(|field| start(field));
            // Its fields' blocks' margins line up with the widest.
            let margin = ordered
                .iter()
                .filter(|block| parent_id(block.entity) == Some(group.id.as_str()))
                .map(|block| block.margin)
                .max()
                .unwrap_or_default();
            let (blank, _) = self.unit_margins(&[], &[None], margin);
            let blank = blank.into_iter().next().unwrap_or_default();
            let mut rows = Vec::new();
            let mut members = Vec::new();
            let mut end: Option<usize> = None;
            for field in fields {
                let first = start(field);
                let gap = end
                    .zip(first)
                    .map_or(0, |(end, first)| first.saturating_sub(end + 1));
                if gap > 0 {
                    rows.push(blank.clone() + &self.row(&Row::Elided(gap), false));
                }
                members.push((rows.len(), vec![field.id.clone()]));
                rows.push(String::new());
                // A deleted field takes no new line.
                end = field
                    .new_span
                    .as_ref()
                    .map(|span| span.end_line)
                    .or_else(|| first.map(|first| first.saturating_sub(1)));
            }
            let group_tags = Tags {
                entity: Some(EntityTag {
                    id: &group.id,
                    units: &[],
                    inside_statement: false,
                }),
                whole: false,
                ..view.tags
            };
            let breadcrumb = self.breadcrumb_record(&group_tags, group);
            let at = ordered
                .iter()
                .position(|block| parent_id(block.entity) == Some(group.id.as_str()))
                .unwrap_or(ordered.len());
            ordered.insert(
                at,
                ShownBlock {
                    entity: group,
                    header: breadcrumb.clone()
                        + &self.entity_header(&file.path, group, false, false, false, None),
                    line_records: String::new(),
                    rows,
                    first_change: None,
                    members,
                    resume: (String::new(), breadcrumb),
                    indentation: None,
                    margin,
                },
            );
        }
        // A child's block goes in its parent's, indented, in place of the row
        // naming it.
        let block_of: FastMap<&str, usize> = ordered
            .iter()
            .enumerate()
            .filter(|(_, block)| block.entity.id != module)
            .map(|(index, block)| (block.entity.id.as_str(), index))
            .collect();
        // A child whose own block is hidden (its changes are all its
        // children's) stands for the outermost of those children's blocks.
        let resolve = |id: &str| -> Vec<usize> {
            if let Some(&index) = block_of.get(id) {
                return vec![index];
            }
            let inside_of = |index: usize, outer: &str| {
                ordered.get(index).is_some_and(|block| {
                    block
                        .entity
                        .id
                        .strip_prefix(outer)
                        .is_some_and(|rest| rest.starts_with("::"))
                })
            };
            let inside: Vec<usize> = (0..ordered.len())
                .filter(|&index| inside_of(index, id))
                .collect();
            inside
                .iter()
                .copied()
                .filter(|&index| {
                    !inside.iter().any(|&outer| {
                        outer != index
                            && ordered
                                .get(outer)
                                .is_some_and(|block| inside_of(index, &block.entity.id))
                    })
                })
                .collect()
        };
        // Each member row of each block: the blocks that go in its place, or
        // `None` to keep the row (no block names its children). A block goes
        // in one place only.
        let mut claimed: FastSet<usize> = FastSet::default();
        let mut nesting: Nesting = FastMap::default();
        for (index, block) in ordered.iter().enumerate() {
            for (row, ids) in &block.members {
                let resolved: Vec<usize> = ids.iter().flat_map(|id| resolve(id)).collect();
                let children = (!resolved.is_empty()).then(|| {
                    resolved
                        .into_iter()
                        .filter(|&child| child != index && claimed.insert(child))
                        .collect()
                });
                nesting.entry(index).or_default().push((*row, children));
            }
        }
        let children_of = |index: usize| {
            nesting
                .get(&index)
                .into_iter()
                .flatten()
                .flat_map(|(_, children)| children.iter().flatten().copied())
        };
        // A field's block with rows is rows of its parent's, which is not the
        // module's.
        let inline: FastSet<usize> = (0..ordered.len())
            .filter(|&parent| {
                ordered
                    .get(parent)
                    .is_some_and(|block| block.entity.id != module)
            })
            .flat_map(children_of)
            .filter(|&child| {
                ordered
                    .get(child)
                    .is_some_and(|block| is_field(block.entity) && !block.rows.is_empty())
            })
            .collect();
        // Blocks shown as one dedent as one, by what they all share, and line
        // up their change-unit margins.
        for root in (0..ordered.len()).filter(|root| !inline.is_empty() && !claimed.contains(root))
        {
            let mut members = vec![root];
            let mut next = 0;
            while let Some(&index) = members.get(next) {
                next += 1;
                members.extend(children_of(index).filter(|child| inline.contains(child)));
            }
            let strip = members
                .iter()
                .filter_map(|&index| ordered.get(index)?.indentation.as_deref())
                .reduce(|shared, indentation| {
                    shared
                        .get(..shared_prefix_length(shared, indentation))
                        .unwrap_or_default()
                })
                .map_or(0, deep_length);
            let margin = members
                .iter()
                .filter_map(|&index| ordered.get(index).map(|block| block.margin))
                .max()
                .unwrap_or_default();
            for index in members {
                let Some(entity) = ordered
                    .get(index)
                    .filter(|block| {
                        block.margin != margin
                            || block
                                .indentation
                                .as_deref()
                                .is_some_and(|own| deep_length(own) != strip)
                    })
                    .map(|block| block.entity)
                else {
                    continue;
                };
                let view = FileView {
                    tags: Tags {
                        dedent: Some(strip),
                        margin,
                        ..view.tags
                    },
                    ..view
                };
                if let (Some(rebuilt), Some(slot)) = (
                    self.entity_blocks(&view, entity).into_iter().next(),
                    ordered.get_mut(index),
                ) {
                    *slot = rebuilt;
                }
            }
        }
        fn show<'a>(
            index: usize,
            ordered: &[ShownBlock<'a>],
            nesting: &Nesting,
            inline: &FastSet<usize>,
            lines: &mut Vec<String>,
            rowless: &mut Vec<&'a EntityChange>,
        ) {
            let Some(block) = ordered.get(index) else {
                return;
            };
            // Shown inline, its first row takes its header's line records.
            let shown_inline = inline.contains(&index);
            if !shown_inline {
                lines.push(block.header.clone());
            }
            if block.rows.is_empty() {
                rowless.push(block.entity);
            }
            let members = nesting.get(&index).map_or(&[][..], Vec::as_slice);
            let mut after_child = shown_inline;
            let mut line_records = shown_inline.then_some(block.line_records.as_str());
            for (row_index, row) in block.rows.iter().enumerate() {
                let children = members
                    .iter()
                    .find(|(member_row, _)| *member_row == row_index)
                    .and_then(|(_, children)| children.as_ref());
                let Some(children) = children else {
                    let (stage, breadcrumb) = &block.resume;
                    let stage = if starts_with_entity(row) { "" } else { stage };
                    if after_child {
                        let breadcrumb = line_records.take().unwrap_or(breadcrumb.as_str());
                        lines.push(format!("{stage}{breadcrumb}{row}"));
                    } else {
                        lines.push(row.clone());
                    }
                    after_child = false;
                    continue;
                };
                for &child in children {
                    let mut child_lines = Vec::new();
                    show(child, ordered, nesting, inline, &mut child_lines, rowless);
                    if inline.contains(&child) {
                        lines.extend(child_lines);
                    } else {
                        lines.extend(child_lines.iter().map(|line| indented(line)));
                    }
                    after_child = true;
                }
            }
        }
        let mut previous_collapsed = false;
        for (index, block) in ordered.iter().enumerate() {
            if claimed.contains(&index) {
                continue;
            }
            if !lines.is_empty() && (!previous_collapsed || !block.rows.is_empty()) {
                lines.push(String::new());
            }
            previous_collapsed = block.rows.is_empty();
            show(index, &ordered, &nesting, &inline, &mut lines, &mut rowless);
        }
        if self.options.file_header && !rowless.is_empty() {
            let list = std::iter::once(String::new()).chain(self.entity_list(&rowless));
            lines.splice(1..1, list);
        }
        lines
    }

    /// The path, language and entity count.
    fn file_header(&self, file: &FileChange) -> String {
        let count = file.entities.len();
        let noun = if count == 1 { "entity" } else { "entities" };
        let language = file.language.map_or("", language_label);
        self.header(
            &file.path,
            file.old_path.as_deref(),
            &format!(
                "{language} · {count} {noun}{}{}",
                state(file.status),
                self.stage_note(file)
            ),
        )
    }

    fn entity_list(&self, entities: &[&EntityChange]) -> Vec<String> {
        let mut lines: Vec<String> = Vec::new();
        let mut current = String::new();
        // Of `current` as shown, without its colour codes.
        let mut width = 0;
        // A type and its `impl` read the same: one item says both.
        let mut listed = FastSet::default();
        for entity in entities {
            let item = format!(
                "{} {}",
                symbol(entity.change, self.options.icons),
                chain(entity, "⇢")
            );
            if !listed.insert(item.clone()) {
                continue;
            }
            let item_width = item.chars().count();
            if !current.is_empty() && width + 3 + item_width > self.options.width {
                lines.push(std::mem::take(&mut current));
                width = 0;
            }
            current.push_str(if current.is_empty() { "  " } else { "   " });
            width += if width == 0 { 2 } else { 3 } + item_width;
            let style = match entity.change {
                ChangeKind::Added => Some(&*self.palette.added.foreground),
                ChangeKind::Deleted => Some(&*self.palette.removed.foreground),
                ChangeKind::Moved => Some(&*self.palette.moved),
                ChangeKind::Renamed => Some(&*self.palette.renamed),
                ChangeKind::FormattingOnly => Some(DIM),
                ChangeKind::Modified => None,
            };
            match style {
                Some(style) => current.push_str(&self.paint(style, &item)),
                None => current.push_str(&item),
            }
        }
        lines.push(current);
        lines
    }

    fn entity_header(
        &self,
        path: &str,
        entity: &EntityChange,
        has_whitespace: bool,
        named_by_first_row: bool,
        holds_changes: bool,
        shown: Option<&RangeInclusive<usize>>,
    ) -> String {
        let moved = entity
            .moved
            .then(|| entity.old_span.as_ref().zip(entity.new_span.as_ref()))
            .flatten();
        let palette = &self.palette;
        let mut words: Vec<(Cow<str>, &str)> = Vec::new();
        if entity.renamed {
            words.push(("renamed".into(), &palette.renamed));
        }
        if let Some((old, new)) = moved {
            words.push((
                format!("moved L{} → L{}", old.start_line, new.start_line).into(),
                &palette.moved,
            ));
        }
        if entity.reordered {
            words.push(("reordered".into(), DIM));
        } else if entity.formatting_only {
            words.push(("formatting only".into(), DIM));
        } else if matches!(entity.change, ChangeKind::Renamed | ChangeKind::Moved) && !holds_changes
        {
            // `unchanged` takes the colour of the change words before it.
            let style: &str = match words.last() {
                Some((_, style)) => style,
                None => DIM,
            };
            let unchanged = if entity.renamed {
                "body unchanged"
            } else {
                "unchanged"
            };
            words.push((unchanged.into(), style));
        }
        match entity.change {
            ChangeKind::Added => words.push(("added".into(), DIM)),
            ChangeKind::Deleted => words.push(("deleted".into(), DIM)),
            _ => {}
        }
        if entity.parse_error {
            words.push(("syntax error, line diff".into(), DIM));
        }
        if has_whitespace {
            words.push(("whitespace between entities".into(), DIM));
        }
        let span = shown
            .cloned()
            .or_else(|| {
                let span = entity.new_span.as_ref().or(entity.old_span.as_ref())?;
                Some(span.start_line..=span.end_line)
            })
            .filter(|_| moved.is_none())
            .map(|lines| (format!(" {}", span_label(&lines)), DIM));
        let words = words.into_iter().enumerate().map(|(index, (word, style))| {
            let separator = if index == 0 { " " } else { ", " };
            (format!("{separator}{word}"), style)
        });
        // Neighbouring pieces of one colour are painted as one.
        let mut runs: Vec<(String, &str)> = Vec::new();
        for (text, style) in span.into_iter().chain(words) {
            match runs.last_mut() {
                Some((run, last)) if *last == style => run.push_str(&text),
                _ => runs.push((text, style)),
            }
        }
        let tail: String = runs
            .iter()
            .map(|(text, style)| self.paint(style, text))
            .collect();
        let badge = self
            .options
            .impact
            .get(&entity.id)
            .and_then(|summary| summary.badge(entity.change == ChangeKind::Deleted))
            .map_or_default(|text| self.paint(DIM, &format!("  ↳ {text}")));
        let chain = if named_by_first_row {
            entity
                .breadcrumb
                .get(1..entity.breadcrumb.len().saturating_sub(1))
                .unwrap_or_default()
                .join(" › ")
        } else {
            chain(entity, " → ")
        };
        format!("{}{tail}{badge}", self.breadcrumb(path, &chain))
    }

    /// `── path › chain`, the start of a block's header, without whichever
    /// is empty or, with one file, its path.
    fn breadcrumb(&self, path: &str, chain: &str) -> String {
        let lead = match (self.paths, chain.is_empty()) {
            (true, true) => format!("── {path}"),
            (true, false) => format!("── {path} › "),
            (false, true) => "──".to_owned(),
            (false, false) => "── ".to_owned(),
        };
        if chain.is_empty() {
            return self.paint(DIM, &lead);
        }
        format!("{}{}", self.paint(DIM, &lead), self.paint(BOLD, chain))
    }

    /// The module entity's rows in the view that stages by unit: each unit's
    /// lines, and git's changed lines outside every entity that no unit
    /// covers, with the unchanged lines between them as context. Built from
    /// the units rather than the token diff, so that what a unit shows is
    /// what it stages even where equal lines (two identical comments) let the
    /// token diff and staging pair them differently.
    #[allow(clippy::too_many_arguments)]
    fn module_rows(
        &self,
        tags: &Tags,
        entity: &EntityChange,
        entities: &[EntityChange],
        old_text: &[&str],
        new_text: &[&str],
        highlights: Option<&FileSyntax>,
    ) -> Option<Block> {
        let entity_tag = tags.entity?;
        let lines = tags.lines?;
        if entity_tag.units.is_empty() || entity.parse_error {
            return None;
        }
        // A blank line git changes right above a unit's lines is staged with
        // that unit (it is the lead of the unit's statement).
        let extend = |range: Option<LineRange>, text: &[&str], old: bool| {
            range.map(|mut range| {
                while range.start_line > 1 {
                    let above = range.start_line - 1;
                    let (old_line, new_line) = if old {
                        (Some(above), None)
                    } else {
                        (None, Some(above))
                    };
                    let blank = text
                        .get(above - 1)
                        .is_some_and(|text| text.trim().is_empty());
                    let taken = entity_tag
                        .units
                        .iter()
                        .any(|unit| unit_contains(unit, old_line, new_line));
                    if !blank || taken || !lines.is_changed(old_line, new_line) {
                        break;
                    }
                    range.start_line = above;
                }
                range
            })
        };
        let mut extended: Vec<ChangeUnit> = entity_tag
            .units
            .iter()
            .map(|unit| ChangeUnit {
                index: unit.index,
                kind: unit.kind,
                old_lines: extend(unit.old_lines, old_text, true),
                new_lines: extend(unit.new_lines, new_text, false),
                statement_kinds: unit.statement_kinds.clone(),
            })
            .collect();
        // The line break the last line gained or lost is staged with the unit
        // that reaches the end of the file: that line, when it is the
        // module's own (not the end of a class), is in the unit.
        if let Some(RelinedEnd {
            old: old_line,
            new: new_line,
            ..
        }) = lines.relined_end
            && !contains_line(&entity.nested_lines, new_line)
            && let Some(unit) = extended.iter_mut().find(|unit| {
                unit.new_lines
                    .is_some_and(|range| range.end_line == new_text.len())
            })
        {
            let widen = |range: Option<LineRange>, line: usize| {
                Some(range.map_or(
                    LineRange {
                        start_line: line,
                        end_line: line,
                    },
                    |range| LineRange {
                        start_line: range.start_line.min(line),
                        end_line: range.end_line.max(line),
                    },
                ))
            };
            unit.old_lines = widen(unit.old_lines, old_line);
            unit.new_lines = widen(unit.new_lines, new_line);
        }
        let units = extended.as_slice();
        let tags = &Tags {
            entity: Some(EntityTag {
                units,
                ..entity_tag
            }),
            ..*tags
        };
        let covered = |old: Option<usize>, new: Option<usize>| {
            units.iter().any(|unit| unit_contains(unit, old, new))
        };
        // A line git changes that no unit stages, beside one a unit does, is
        // one staging keeps where git pairs it otherwise (two imports swapped:
        // git moves one, the units the other). Each is paired, in order, with
        // the same text on the other side, so that it shows as kept and the
        // line moved past it as moved.
        let unstaged = |span: Option<&Span>, nested: &[RangeInclusive<usize>], old: bool| {
            let side = |line: usize| {
                if old {
                    (Some(line), None)
                } else {
                    (None, Some(line))
                }
            };
            let text = if old { old_text } else { new_text };
            span.map_or_else(Vec::new, |span| {
                (span.start_line..=span.end_line)
                    .filter(|&line| {
                        let (old_line, new_line) = side(line);
                        let beside_unit = [line - 1, line + 1].into_iter().any(|beside| {
                            let (old_line, new_line) = side(beside);
                            covered(old_line, new_line)
                        });
                        !contains_line(nested, line)
                            && lines.is_changed(old_line, new_line)
                            && !covered(old_line, new_line)
                            && beside_unit
                            && text.get(line - 1).is_some_and(|text| has_code(text))
                    })
                    .collect::<Vec<usize>>()
            })
        };
        let old_unstaged = unstaged(entity.old_span.as_ref(), &entity.old_nested_lines, true);
        let mut kept_pairs: Vec<(usize, usize)> = Vec::new();
        let mut from = 0;
        for new in unstaged(entity.new_span.as_ref(), &entity.nested_lines, false) {
            let text = new_text.get(new - 1);
            if let Some(offset) = old_unstaged
                .get(from..)
                .and_then(|rest| rest.iter().position(|&old| old_text.get(old - 1) == text))
                && let Some(&old) = old_unstaged.get(from + offset)
            {
                kept_pairs.push((old, new));
                from += offset + 1;
            }
        }
        // A removed line right after a kept line staging pairs sits after
        // that line; elsewhere, where git has it.
        let new_of = |old: usize| {
            (1..old)
                .rev()
                .take_while(|&line| lines.is_changed(Some(line), None))
                .find_map(|line| kept_pairs.iter().find(|&&(kept, _)| kept == line))
                .map_or_else(|| lines.new_of(old), |&(_, new)| new + 1)
        };
        // Each segment: where it sits among the new lines, its lines, and
        // whether it is whitespace no entity explains.
        let mut segments: Vec<(usize, LinePair, bool)> = units
            .iter()
            .map(|unit| {
                let old = unit.old_lines.map(LineRange::inclusive);
                let new = unit.new_lines.map(LineRange::inclusive);
                let at = new.as_ref().map_or_else(
                    || old.as_ref().map_or(0, |old| new_of(*old.start())),
                    |new| *new.start(),
                );
                let whitespace =
                    unit.kind == UnitKind::Statements && unit.statement_kinds.is_empty();
                (at, (old, new), whitespace)
            })
            .collect();
        // The end of the file is the module's change that no unit stages; any
        // other line git changes outside the units is whitespace staged with
        // an item, or a line of an unchanged entity git aligns elsewhere.
        let shown = |text: &[&str], line: usize| {
            line == text.len()
                && text
                    .get(line.wrapping_sub(1))
                    .is_some_and(|text| !text.trim().is_empty())
        };
        for (old, new) in lines.outside(entities, &entity.id) {
            for line in old.into_iter().flatten() {
                let kept = kept_pairs.iter().any(|&(old, _)| old == line);
                if !covered(Some(line), None) && !kept && shown(old_text, line) {
                    segments.push((new_of(line), (Some(line..=line), None), false));
                }
            }
            for line in new.into_iter().flatten() {
                let kept = kept_pairs.iter().any(|&(_, new)| new == line);
                if !covered(None, Some(line)) && !kept && shown(new_text, line) {
                    segments.push((line, (None, Some(line..=line)), false));
                }
            }
        }
        segments.sort_by_key(|(at, (_, new), _)| (*at, new.is_some()));
        let in_segment = |line: usize| {
            segments
                .iter()
                .any(|(_, (_, new), _)| new.as_ref().is_some_and(|new| new.contains(&line)))
        };
        // Context is within the module's span; `window` folds the lines of
        // the other entities in it.
        let own = |line: usize| {
            entity
                .new_span
                .as_ref()
                .is_some_and(|span| (span.start_line..=span.end_line).contains(&line))
        };
        let context = |from: usize, to: usize| {
            (from..to).filter_map(|line| {
                if in_segment(line) || !own(line) {
                    return None;
                }
                Some(Row::context(
                    new_text.get(line.checked_sub(1)?).copied()?,
                    // Another entity's line is only counted when folded.
                    lines
                        .old_of(line)
                        .or_else(|| {
                            kept_pairs
                                .iter()
                                .find(|&&(_, kept)| kept == line)
                                .map(|&(old, _)| old)
                        })
                        .or_else(|| contains_line(&entity.nested_lines, line).then_some(line))?,
                    line,
                ))
            })
        };
        let whole = |text: &[&str]| Span {
            start_line: 1,
            end_line: text.len(),
            start_byte: 0,
            end_byte: 0,
        };
        let tokens = &entity.changed_tokens;
        let old_spans = line_spans(&tokens.old, Some(&whole(old_text)), old_text);
        let new_spans = line_spans(&tokens.new, Some(&whole(new_text)), new_text);
        let emphasis = Emphasis::Tokens {
            old: &old_spans,
            new: &new_spans,
            moved: FastSet::default(),
            renamed: None,
        };
        fn run<'a, 'b>(text: &'b [&'a str], range: Option<&RangeInclusive<usize>>) -> Run<'a, 'b> {
            let (start, end) = range.map_or((1, 0), |range| (*range.start(), *range.end()));
            Run {
                lines: text
                    .get(start.saturating_sub(1)..end.min(text.len()))
                    .unwrap_or_default(),
                index: start.saturating_sub(1),
                number: start,
            }
        }
        // A declaration inside one of the module's statements (indented, and
        // starting in a unit after its first line or right after its last,
        // where it is staged apart from the statement) is named where that
        // statement shows; the module's top-level entities are blocks of
        // their own.
        let children = changed_inside(entity, entities, |side, lines| {
            let (text, unit_lines): (_, fn(&ChangeUnit) -> Option<LineRange>) = match side {
                Side::Added => (new_text, |unit| unit.new_lines),
                Side::Removed => (old_text, |unit| unit.old_lines),
            };
            let indented = lines
                .start()
                .checked_sub(1)
                .and_then(|index| text.get(index))
                .is_some_and(|line| line.starts_with(char::is_whitespace));
            indented
                && units
                    .iter()
                    .filter_map(unit_lines)
                    .any(|unit| (unit.start_line + 1..=unit.end_line + 1).contains(lines.start()))
        });
        let mut rows = Vec::new();
        // New lines of the segments in which only whitespace changed.
        let mut relaid: Vec<RangeInclusive<usize>> = Vec::new();
        let mut next = 1;
        for (at, (old, new), whitespace) in &segments {
            rows.extend(context(next, *at));
            next = next.max(*at);
            let (old_run, new_run) = (run(old_text, old.as_ref()), run(new_text, new.as_ref()));
            let has_spans = |spans: &[Vec<Range<usize>>], run: &Run| {
                (0..run.lines.len()).any(|offset| {
                    spans
                        .get(run.index + offset)
                        .is_some_and(|spans| !spans.is_empty())
                })
            };
            // Lines a unit changes that the token diff paired elsewhere still
            // show as changed.
            let segment_emphasis =
                if has_spans(&old_spans, &old_run) || has_spans(&new_spans, &new_run) {
                    &emphasis
                } else {
                    relaid.extend(new.clone());
                    &Emphasis::Words
                };
            // Whitespace on a line of code (an entity's line end) shows as
            // that, not as whatever else changed on the line.
            let line_ends =
                (*whitespace && old_run.lines.len() == new_run.lines.len()).then(|| {
                    (old_run.number..)
                        .zip(old_run.lines)
                        .zip((new_run.number..).zip(new_run.lines))
                        .map(|((old, old_line), (new, new_line))| {
                            line_end_row(
                                old_line,
                                new_line,
                                old,
                                new,
                                lines.carriage_return(old, new),
                            )
                            .unwrap_or_else(|| Row::context(new_line, old, new))
                        })
                        .collect::<Vec<_>>()
                });
            rows.extend(line_ends.unwrap_or_else(|| diff_rows(old_run, new_run, segment_emphasis)));
            // A declaration staged apart from its statement has no rows here.
            for child in &children {
                let segment = match child.side {
                    Side::Added => new,
                    Side::Removed => old,
                };
                if segment
                    .as_ref()
                    .is_some_and(|segment| segment.end() + 1 == *child.lines.start())
                {
                    rows.push(child.row());
                }
            }
            if let Some(new) = new {
                next = next.max(new.end() + 1);
            }
        }
        rows.extend(context(next, new_text.len() + 1));
        let rows = window(
            mark_whitespace(
                mark_relined_end(
                    unchanged_by_git(rows, lines, &kept_pairs),
                    lines.relined_end,
                ),
                old_text,
                new_text,
                Some(lines),
                |line| contains_line(&relaid, line),
            ),
            self.options.context,
            (&entity.old_nested_lines, &entity.nested_lines),
            &children,
            tags.lines.filter(|_| self.options.osc1717),
        );
        Some(self.rows(
            tags,
            rows,
            true,
            highlights.map(|syntax| {
                RowHighlights::of(syntax, false, self.options.syntax == SyntaxMode::All)
            }),
        ))
    }

    /// Where a member moved into another parent, or within a list
    /// (`in_list`), now sits, its body unchanged: the parent's opening line,
    /// in a list the sibling above, the member's first line and the line
    /// after it. A parent shown as a change of its own already places the member,
    /// so the header alone says the move.
    fn moved_into_rows(
        &self,
        tags: &Tags,
        entity: &EntityChange,
        entities: &[EntityChange],
        new_text: &[&str],
        in_list: bool,
        highlights: Option<&FileSyntax>,
    ) -> Block {
        let (Some(old_span), Some(new_span)) = (&entity.old_span, &entity.new_span) else {
            return Block::default();
        };
        let Some(mut rows) = opener_rows(tags, entities, new_span, new_text, in_list) else {
            return Block::default();
        };
        rows.extend(
            text_line(new_text, new_span.start_line).map(|text| Row::Context {
                text,
                old: old_span.start_line,
                new: new_span.start_line,
                hidden: Vec::new(),
                moved: true,
            }),
        );
        let rest = new_span.end_line - new_span.start_line;
        if rest > 0 {
            rows.push(Row::Elided(rest));
        }
        rows.extend(line_after(tags, new_span.end_line, new_text));
        self.rows(
            tags,
            rows,
            true,
            highlights.map(|syntax| {
                RowHighlights::of(syntax, false, self.options.syntax == SyntaxMode::All)
            }),
        )
    }

    /// The lines of an entity added or deleted whole, `first` the number of
    /// the first, as added or removed rows, between `before` and `after`;
    /// the lines of each of its `members`, shown as entities of their own, as
    /// one `Row::Member` in their place.
    #[allow(clippy::too_many_arguments)]
    fn whole_rows<'text>(
        &self,
        tags: &Tags,
        lines: &[&'text str],
        first: usize,
        entity: &EntityChange,
        entities: &[EntityChange],
        (before, after): (Vec<Row<'text>>, Option<Row<'text>>),
        highlights: Option<RowHighlights<'_>>,
    ) -> Block {
        let change = match entity.change {
            ChangeKind::Deleted => Change::Removed,
            _ => Change::Added,
        };
        let side = change.side();
        let nested = match side {
            Side::Added => &entity.nested_lines,
            Side::Removed => &entity.old_nested_lines,
        };
        let members = member_labels(&entity.members, entities, side);
        let placed = before.len();
        let mut rows = before;
        for (number, text) in (first..).zip(lines) {
            if !contains_line(nested, number) {
                let (old, new) = match side {
                    Side::Added => (None, Some(number)),
                    Side::Removed => (Some(number), None),
                };
                rows.push(Row::Changed {
                    change,
                    text,
                    spans: Vec::new(),
                    old,
                    new,
                });
            }
            rows.extend(
                members
                    .iter()
                    .filter(|(start, _)| *start == number)
                    .map(|(_, label)| Row::Member {
                        label,
                        children: &[],
                    }),
            );
        }
        rows.extend(after);
        Block {
            placed,
            ..self.rows(tags, rows, true, highlights)
        }
    }

    /// `is_field`: the entity's kind is one of `LanguagePlugin::field_kinds`.
    #[allow(clippy::too_many_arguments)]
    fn body(
        &self,
        tags: &Tags,
        entity: &EntityChange,
        entities: &[EntityChange],
        whitespace: &[LinePair],
        old_text: &[&str],
        new_text: &[&str],
        is_field: bool,
        highlights: Option<&FileSyntax>,
    ) -> Block {
        // A renamed field is a row of its parent's block: its key's change
        // shows there.
        let collapse = Collapse {
            renamed: self.options.collapse.renamed && !is_field,
            ..self.options.collapse
        };
        let (old_span, new_span) = (entity.old_span.as_ref(), entity.new_span.as_ref());
        let old_lines = span_lines(old_text, old_span);
        let new_lines = span_lines(new_text, new_span);
        let (old_first, new_first) = (first_line(old_span), first_line(new_span));
        // The span of an entity added or deleted whole, with the lines that it
        // stages next to it.
        let whole_span = |span: Option<&Span>, is_new: bool| {
            span.map(|span| {
                tags.lines.map_or(span.start_line..=span.end_line, |lines| {
                    lines.whole_lines(&entity.id, span, is_new)
                })
            })
        };
        match entity.change {
            ChangeKind::Deleted if !collapse.deleted => {
                let lines = whole_span(old_span, false);
                self.whole_rows(
                    tags,
                    range_lines(old_text, lines.as_ref()),
                    lines.map_or(old_first, |lines| *lines.start()),
                    entity,
                    entities,
                    Default::default(),
                    highlights.map(|syntax| {
                        RowHighlights::of(syntax, false, self.options.syntax == SyntaxMode::All)
                    }),
                )
            }
            ChangeKind::Deleted => {
                let Some(first) = old_lines.first() else {
                    return Block::default();
                };
                let shown = (old_first..old_first + old_lines.len())
                    .filter(|&line| !contains_line(&entity.old_nested_lines, line))
                    .count();
                let text = match shown {
                    1 => (*first).to_owned(),
                    count => format!("{first} … {count} lines"),
                };
                let mut row = Row::Changed {
                    change: Change::Removed,
                    text: &text,
                    spans: Vec::new(),
                    old: Some(old_first),
                    new: None,
                };
                // A deleted entity has no units, so its header record stages
                // it whole, unless a statement of another entity stages it.
                let stage = self
                    .stage_record_elsewhere(tags, Some(old_first), None)
                    .filter(|_| tags.entity.is_some_and(|tag| tag.inside_statement))
                    .unwrap_or_else(|| self.stage_record(tags, None));
                let indentation = dedent_deep_rows(std::slice::from_mut(&mut row), tags.dedent);
                let (margins, margin) = self.unit_margins(&[], &[None], tags.margin);
                let margin_text = margins.into_iter().next().unwrap_or_default();
                Block {
                    lines: vec![
                        stage
                            + &self.line_records(tags, entity)
                            + &margin_text
                            + &self.row(&row, false),
                    ],
                    runs: Vec::new(),
                    placed: 0,
                    members: Vec::new(),
                    indentation,
                    margin,
                }
            }
            ChangeKind::Added => {
                // A parent git adds is a change shown elsewhere.
                let mut before = new_span
                    .and_then(|span| opener_rows(tags, entities, span, new_text, false))
                    .unwrap_or_default();
                if !matches!(before.first(), Some(Row::Context { .. })) {
                    before.clear();
                }
                // Rows that place the entity already show what is above it.
                let lines = whole_span(new_span, true).map(|lines| {
                    if before.is_empty() {
                        lines
                    } else {
                        new_first..=*lines.end()
                    }
                });
                let after = lines
                    .as_ref()
                    .filter(|_| !before.is_empty())
                    .and_then(|lines| line_after(tags, *lines.end(), new_text));
                let around = (before, after);
                self.whole_rows(
                    tags,
                    range_lines(new_text, lines.as_ref()),
                    lines.map_or(new_first, |lines| *lines.start()),
                    entity,
                    entities,
                    around,
                    highlights.map(|syntax| {
                        RowHighlights::of(syntax, true, self.options.syntax == SyntaxMode::All)
                    }),
                )
            }
            ChangeKind::Moved if entity.reparented => {
                self.moved_into_rows(tags, entity, entities, new_text, false, highlights)
            }
            change if collapse.collapses(change) => Block::default(),
            ChangeKind::Modified
            | ChangeKind::Renamed
            | ChangeKind::Moved
            | ChangeKind::FormattingOnly => {
                let old = Run {
                    lines: old_lines,
                    index: 0,
                    number: old_first,
                };
                let new = Run {
                    lines: new_lines,
                    index: 0,
                    number: new_first,
                };
                let changed_inside = changed_inside(entity, entities, |side, lines| {
                    let outer = match side {
                        Side::Added => new_span,
                        Side::Removed => old_span,
                    };
                    outer.is_some_and(|outer| {
                        outer.start_line <= *lines.start() && *lines.end() <= outer.end_line
                    })
                });
                let unit_of = |old, new| tags.unit_of(old, new);
                let (rows, split) = if entity.parse_error {
                    (diff_rows(old, new, &Emphasis::Words), FastSet::default())
                } else {
                    let tokens = &entity.changed_tokens;
                    let old_spans = line_spans(&tokens.old, old_span, old_lines);
                    let new_spans = line_spans(&tokens.new, new_span, new_lines);
                    let moved = moved_lines(old_lines, &old_spans, new_lines, &new_spans);
                    // A move that staging splits across units shows both ends,
                    // so each unit has its rows. Only a line that occurs once
                    // on each side has ends that can be told apart.
                    let mut split: FastSet<&str> = moved
                        .iter()
                        .filter(|&(_, &once)| once)
                        .map(|(&text, _)| text)
                        .collect();
                    let unit_of_text = |side: Side| -> FastMap<&str, usize> {
                        let (lines, first) = match side {
                            Side::Removed => (old_lines, old_first),
                            Side::Added => (new_lines, new_first),
                        };
                        (first..)
                            .zip(lines)
                            .map(|(number, line)| (number, line.trim()))
                            .filter(|(_, text)| split.contains(text))
                            .filter_map(|(number, text)| {
                                let unit = match side {
                                    Side::Removed => unit_of(Some(number), None),
                                    Side::Added => unit_of(None, Some(number)),
                                };
                                Some((text, unit?))
                            })
                            .collect()
                    };
                    let (old_units, new_units) =
                        (unit_of_text(Side::Removed), unit_of_text(Side::Added));
                    split.retain(|text| old_units.get(text) != new_units.get(text));
                    let moved = moved
                        .into_keys()
                        .filter(|text| !split.contains(text))
                        .collect();
                    let renamed = entity
                        .old_breadcrumb
                        .as_ref()
                        .and_then(|old| old.last())
                        .zip(entity.breadcrumb.last())
                        .filter(|_| is_field && entity.renamed)
                        .map(|(old, new)| (old.as_str(), new.as_str()));
                    let emphasis = Emphasis::Tokens {
                        old: &old_spans,
                        new: &new_spans,
                        moved,
                        renamed,
                    };
                    let rows = match tags.lines {
                        Some(lines) => lines.rows_with_kept_blanks(old, new, &emphasis),
                        None => diff_rows(old, new, &emphasis),
                    };
                    (rows, split)
                };
                // A split move is a removal and an addition, wherever the
                // token diff paired its ends; so is a changed or context line
                // whose ends are staged by different units.
                let mut whole = Vec::with_capacity(rows.len());
                for row in rows {
                    match row {
                        Row::Changed {
                            old: Some(old),
                            new: Some(new),
                            ..
                        } if unit_of(Some(old), None) != unit_of(None, Some(new)) => {
                            whole.push(whole_line(Side::Removed, old_text, old));
                            whole.push(whole_line(Side::Added, new_text, new));
                        }
                        Row::Replaced {
                            old,
                            new,
                            ref hidden,
                            ..
                        } if std::iter::once(&old)
                            .chain(hidden)
                            .any(|&old| unit_of(Some(old), None) != unit_of(None, Some(new))) =>
                        {
                            for &line in std::iter::once(&old).chain(hidden) {
                                whole.push(whole_line(Side::Removed, old_text, line));
                            }
                            whole.push(whole_line(Side::Added, new_text, new));
                        }
                        Row::Context {
                            text,
                            old,
                            new,
                            hidden,
                            ..
                        } if split.contains(text.trim())
                            || matches!(
                                (unit_of(Some(old), None), unit_of(None, Some(new))),
                                (Some(old_unit), Some(new_unit)) if old_unit != new_unit
                            ) =>
                        {
                            // The old lines the row stands for, a reflow's
                            // hidden ones too, are drawn as they were.
                            for line in std::iter::once(old).chain(hidden) {
                                insert_removed(&mut whole, old_text, line);
                            }
                            whole.push(whole_line(Side::Added, new_text, new));
                        }
                        row => whole.push(row),
                    }
                }
                let relined_end = tags.lines.and_then(|lines| lines.relined_end);
                let rows = mark_relined_end(whole, relined_end);
                let rows = if entity.parse_error {
                    mark_whitespace(rows, old_text, new_text, tags.lines, |_| true)
                } else {
                    rows
                };
                let mut rows = window(
                    rows,
                    self.options.context,
                    (&entity.old_nested_lines, &entity.nested_lines),
                    &changed_inside,
                    tags.lines.filter(|_| self.options.osc1717),
                );
                let whitespace_rows = whitespace
                    .iter()
                    .flat_map(|(old, new)| [(old, Change::Removed), (new, Change::Added)])
                    .flat_map(|(lines, change)| {
                        let removed = change == Change::Removed;
                        lines
                            .iter()
                            .flat_map(Clone::clone)
                            .map(move |line| Row::Changed {
                                change,
                                text: if removed { old_text } else { new_text }
                                    .get(line.wrapping_sub(1))
                                    .copied()
                                    .unwrap_or_default(),
                                spans: Vec::new(),
                                old: removed.then_some(line),
                                new: (!removed).then_some(line),
                            })
                    })
                    .collect();
                // Each in its place among the other rows.
                for row in mark_relined_end(whitespace_rows, relined_end) {
                    let at = row_position(&row, tags.lines);
                    let before = rows
                        .iter()
                        .position(|other| row_position(other, tags.lines) > at)
                        .unwrap_or(rows.len());
                    rows.insert(before, row);
                }
                // A block whose changes are all its children's is theirs.
                if !changed_inside.is_empty() && !rows.iter().any(Row::is_change) {
                    return Block::default();
                }
                self.rows(
                    tags,
                    rows,
                    true,
                    highlights.map(|syntax| {
                        RowHighlights::of(syntax, false, self.options.syntax == SyntaxMode::All)
                    }),
                )
            }
        }
    }
}

fn text_line<'a>(text: &[&'a str], line: usize) -> Option<&'a str> {
    text.get(line.wrapping_sub(1)).copied()
}

/// The rows that place an entity under its parent: the parent's opening
/// line, the nearest line above that is less indented (past the `where` and
/// `{` lines that can follow a header), and `⋯` to the entity. Context where
/// git keeps it, `+` where git adds it; none where the gap holds lines git
/// changes, as `⋯` calls them unchanged. `None` where a parent added whole
/// already places the entity. `with_sibling`: the first line of the sibling
/// above shows too.
fn opener_rows<'a>(
    tags: &Tags,
    entities: &[EntityChange],
    span: &Span,
    new_text: &[&'a str],
    with_sibling: bool,
) -> Option<Vec<Row<'a>>> {
    let old_of = |new: usize| tags.lines.and_then(|lines| lines.old_of(new));
    let indent = |text: &str| text.len() - text.trim_start().len();
    let member_indent = text_line(new_text, span.start_line).map_or(0, indent);
    let opener = (1..span.start_line).rev().find_map(|line| {
        text_line(new_text, line)
            .filter(|text| {
                let trimmed = text.trim();
                !trimmed.is_empty()
                    && indent(text) < member_indent
                    && !trimmed.starts_with('{')
                    && trimmed != "where"
            })
            .map(|text| (line, text))
    });
    let added_whole = |line: usize| {
        entities.iter().any(|other| {
            other.change == ChangeKind::Added
                && other
                    .new_span
                    .as_ref()
                    .is_some_and(|span| (span.start_line..=span.end_line).contains(&line))
        })
    };
    if opener.is_some_and(|(line, _)| old_of(line).is_none() && added_whole(line)) {
        return None;
    }
    let sibling = (opener.map_or(0, |(line, _)| line) + 1..span.start_line)
        .rev()
        .find(|&line| {
            with_sibling
                && text_line(new_text, line)
                    .is_some_and(|text| indent(text) == member_indent && has_code(text))
        });
    let mut rows = Vec::new();
    // At the top level nothing opens the list.
    let first = opener.or_else(|| {
        let line = sibling?;
        Some((line, text_line(new_text, line)?))
    });
    // Blank lines that came with the entity aside.
    if let Some((line, text)) = first.filter(|(line, _)| {
        tags.lines.is_some()
            && (line + 1..span.start_line).all(|gap| {
                old_of(gap).is_some()
                    || text_line(new_text, gap).is_some_and(|text| text.trim().is_empty())
            })
    }) {
        rows.push(match old_of(line) {
            Some(old) => Row::context(text, old, line),
            None => Row::Changed {
                change: Change::Added,
                text,
                spans: Vec::new(),
                old: None,
                new: Some(line),
            },
        });
        let mut kept = 0;
        for gap in line + 1..span.start_line {
            let old = old_of(gap);
            if old.is_some() && sibling != Some(gap) {
                kept += 1;
                continue;
            }
            if kept > 0 {
                rows.push(Row::Elided(std::mem::take(&mut kept)));
            }
            rows.extend(text_line(new_text, gap).map(|text| match old {
                Some(old) => Row::context(text, old, gap),
                None => Row::Changed {
                    change: Change::Added,
                    text,
                    spans: Vec::new(),
                    old: None,
                    new: Some(gap),
                },
            }));
        }
        if kept > 0 {
            rows.push(Row::Elided(kept));
        }
    }
    Some(rows)
}

/// The line after `last`, as context, where git keeps it, unless it is blank
/// or only opens the next sibling (`{` of an array's next object).
fn line_after<'a>(tags: &Tags, last: usize, new_text: &[&'a str]) -> Option<Row<'a>> {
    let after = last + 1;
    let text = text_line(new_text, after).filter(|text| {
        let trimmed = text.trim();
        !trimmed.is_empty() && !trimmed.chars().all(|character| "{[(".contains(character))
    })?;
    let old = tags.lines.and_then(|lines| lines.old_of(after))?;
    Some(Row::context(text, old, after))
}

fn state(status: FileStatus) -> &'static str {
    match status {
        FileStatus::Added => " · new file",
        FileStatus::Deleted => " · deleted file",
        FileStatus::Modified | FileStatus::Renamed => "",
    }
}

fn first_line(span: Option<&Span>) -> usize {
    span.map_or(1, |span| span.start_line)
}

/// Where a highlight starting at `start` should begin. One that opens with
/// an operator takes in the whitespace before it, so `{+ + x+}` is not read as
/// `{++ x+}`; indentation and a previous highlight's edge are left alone.
fn start_after_operator_gap(text: &str, cursor: usize, start: usize) -> usize {
    let opens_with_operator = text
        .get(start..)
        .and_then(|rest| rest.chars().next())
        .is_some_and(|first| {
            !first.is_alphanumeric() && !first.is_whitespace() && !"_\"'`([{<".contains(first)
        });
    let before = text.get(cursor..start).unwrap_or_default();
    let trimmed = before.trim_end_matches([' ', '\t']);
    if opens_with_operator && trimmed.len() < before.len() && !trimmed.trim().is_empty() {
        cursor + trimmed.len()
    } else {
        start
    }
}

impl Emphasis<'_> {
    fn is_tokens(&self) -> bool {
        matches!(self, Self::Tokens { .. })
    }

    fn spans(&self, side: Side, index: usize) -> &[Range<usize>] {
        let lines = match (self, side) {
            (Self::Tokens { old, .. }, Side::Removed) => old,
            (Self::Tokens { new, .. }, Side::Added) => new,
            (Self::Words, _) => return &[],
        };
        lines.get(index).map_or(&[], Vec::as_slice)
    }

    /// A line with code on it, none of it changed.
    fn untouched(&self, side: Side, index: usize, line: &str) -> bool {
        self.is_tokens() && !line.trim().is_empty() && self.spans(side, index).is_empty()
    }

    /// A line with an identifier or literal on it, none of it changed.
    fn unchanged_code(&self, side: Side, index: usize, line: &str) -> bool {
        self.untouched(side, index, line) && has_code(line)
    }

    /// An unchanged line that also sits, unchanged, on the other side.
    fn moved(&self, side: Side, index: usize, line: &str) -> bool {
        matches!(self, Self::Tokens { moved, .. } if moved.contains(line.trim()))
            && self.untouched(side, index, line)
    }

    /// A line changed through and through.
    fn whole(&self, side: Side, index: usize, line: &str) -> bool {
        !self.spans(side, index).is_empty() && self.unpaired_spans(side, index, line).is_empty()
    }

    /// Spans for a line with no counterpart: a line that is changed through
    /// and through needs no emphasis.
    fn unpaired_spans(&self, side: Side, index: usize, line: &str) -> Vec<Range<usize>> {
        let spans = self.spans(side, index);
        let mut cursor = 0;
        let whole_line = line
            .char_indices()
            .filter(|(_, character)| !character.is_whitespace())
            .all(|(position, _)| {
                while spans.get(cursor).is_some_and(|span| span.end <= position) {
                    cursor += 1;
                }
                spans
                    .get(cursor)
                    .is_some_and(|span| span.contains(&position))
            });
        if whole_line {
            Vec::new()
        } else {
            spans.to_vec()
        }
    }
}

/// Below this many columns of indentation shared by all of a block's rows,
/// the rows keep it: code at ordinary depth keeps its look.
const DEEP_INDENT: usize = 16;

/// Strips the indentation all non-blank rows of a deep block share, so its
/// changes do not start far to the right (nested config); their relative
/// indentation stays. `forced`: the bytes to strip instead, for a block
/// composed with others. The shared indentation, `None` with no text.
fn dedent_deep_rows(rows: &mut [Row<'_>], forced: Option<usize>) -> Option<String> {
    let shared = rows
        .iter()
        .filter_map(|row| match row {
            Row::Context { text, .. } | Row::Changed { text, .. } => {
                Some(*text).filter(|text| !text.trim().is_empty())
            }
            // Only indentation when the line's first token changed.
            Row::Replaced { before, .. } => Some(*before),
            Row::Elided(_) | Row::Member { .. } => None,
        })
        .map(indentation_of)
        .reduce(|shared, indentation| {
            shared
                .get(..shared_prefix_length(shared, indentation))
                .unwrap_or_default()
        });
    let strip = forced.unwrap_or_else(|| shared.map_or(0, deep_length));
    if strip > 0 {
        strip_indentation(rows, strip);
    }
    shared.map(str::to_owned)
}

/// The length of `indentation` when it is deep enough to strip, else 0.
fn deep_length(indentation: &str) -> usize {
    let columns = indentation
        .chars()
        .fold(0, |column, character| match character {
            '\t' => (column / TAB_WIDTH + 1) * TAB_WIDTH,
            _ => column + 1,
        });
    if columns < DEEP_INDENT {
        0
    } else {
        indentation.len()
    }
}

/// Strips up to `strip` bytes of each row's indentation.
fn strip_indentation(rows: &mut [Row<'_>], strip: usize) {
    let cut = |text: &mut &str| {
        let removed = indentation_of(text).len().min(strip);
        *text = text.get(removed..).unwrap_or(text);
        removed
    };
    for row in rows.iter_mut() {
        match row {
            Row::Context { text, .. } | Row::Replaced { before: text, .. } => {
                cut(text);
            }
            Row::Changed { text, spans, .. } => {
                let removed = cut(text);
                for span in spans.iter_mut() {
                    *span = span.start.saturating_sub(removed)..span.end.saturating_sub(removed);
                }
            }
            Row::Elided(_) | Row::Member { .. } => {}
        }
    }
}

const TAB_WIDTH: usize = 8;

fn indentation_of(text: &str) -> &str {
    let length = text.len() - text.trim_start_matches([' ', '\t']).len();
    text.get(..length).unwrap_or_default()
}

/// Compared byte by byte so a tab never stands in for spaces.
fn shared_prefix_length(left: &str, right: &str) -> usize {
    left.bytes()
        .zip(right.bytes())
        .take_while(|(left, right)| left == right)
        .count()
}

/// Unified rows for hunks, from `git diff`. Unchanged lines between hunks,
/// and after the last one (of `old_line_count`), are only known by count.
pub(crate) fn hunk_rows(hunks: &[Hunk], old_line_count: usize) -> Vec<Row<'_>> {
    let emphasis = Emphasis::Words;
    let mut rows = Vec::new();
    let mut next_old_line = 1;
    // The last hunk's changed lines with their numbers, for the end of file.
    let mut changed: Vec<(Side, usize, &HunkLine)> = Vec::new();
    for hunk in hunks {
        let gap = hunk.old_start.saturating_sub(next_old_line);
        if gap > 0 {
            rows.push(Row::Elided(gap));
        }
        let (mut old_number, mut new_number) = (hunk.old_start, hunk.new_start);
        let (mut removed, mut added) = (Vec::new(), Vec::new());
        changed.clear();
        for line in &hunk.lines {
            let text = line.text.as_str();
            match line.origin {
                Origin::Removed => {
                    removed.push(text);
                    changed.push((Side::Removed, old_number, line));
                    old_number += 1;
                }
                Origin::Added => {
                    added.push(text);
                    changed.push((Side::Added, new_number, line));
                    new_number += 1;
                }
                Origin::Context => {
                    rows.extend(replace_run(
                        &removed, &added, old_number, new_number, &emphasis,
                    ));
                    removed.clear();
                    added.clear();
                    rows.push(Row::context(text, old_number, new_number));
                    old_number += 1;
                    new_number += 1;
                }
            }
        }
        rows.extend(replace_run(
            &removed, &added, old_number, new_number, &emphasis,
        ));
        next_old_line = old_number;
    }
    let mut rows = mark_relined_end(rows, hunk_relined_end(&changed));
    let trailing = old_line_count.saturating_sub(next_old_line.saturating_sub(1));
    if !hunks.is_empty() && trailing > 0 {
        rows.push(Row::Elided(trailing));
    }
    rows
}

/// The last line that only gained or lost its line break, from the last
/// hunk's changed lines: one side's copy is followed by git's `\ No newline
/// at end of file`.
fn hunk_relined_end(changed: &[(Side, usize, &HunkLine)]) -> Option<RelinedEnd> {
    let &(side, number, line) = changed.iter().find(|(_, _, line)| line.no_newline)?;
    let others = changed
        .iter()
        .filter(|(other, ..)| *other != side)
        .map(|(_, number, line)| (*number, line.text.as_str()));
    RelinedEnd::between((number, &line.text), others, side == Side::Removed)
}

/// `old_end` and `new_end` are the numbers of the lines after the run.
fn replace_run<'a>(
    removed: &[&'a str],
    added: &[&'a str],
    old_end: usize,
    new_end: usize,
    emphasis: &Emphasis,
) -> Vec<Row<'a>> {
    let old = Run {
        lines: removed,
        index: 0,
        number: old_end - removed.len(),
    };
    let new = Run {
        lines: added,
        index: 0,
        number: new_end - added.len(),
    };
    replace_rows(old, new, emphasis)
}

fn diff_rows<'a>(old: Run<'a, '_>, new: Run<'a, '_>, emphasis: &Emphasis) -> Vec<Row<'a>> {
    let mut rows = Vec::new();
    // Aligning on the lines without their changed tokens pairs a line with
    // its edited self, instead of lumping neighbouring edits into one block.
    let keys = |run: Run<'a, '_>, side: Side| -> (Vec<_>, Vec<_>) {
        run.lines
            .iter()
            .enumerate()
            .map(|(offset, line)| line_keys(line, emphasis.spans(side, run.index + offset), side))
            .unzip()
    };
    let ((old_keys, old_trimmed), (new_keys, new_trimmed)) =
        (keys(old, Side::Removed), keys(new, Side::Added));
    let plain = |keys: &[(Cow<'a, str>, bool)]| -> Vec<Cow<'a, str>> {
        keys.iter().map(|(key, _)| key.clone()).collect()
    };
    let (old_plain, new_plain) = (plain(&old_keys), plain(&new_keys));
    let whole = vec![(DiffTag::Replace, 0..old.lines.len(), 0..new.lines.len())];
    let operations = if emphasis.is_tokens() {
        // Lines that kept tokens anchor the alignment first: a fully changed
        // line is told apart by its side, so it pairs with an identical one
        // only between the same anchors, and a block that moved past an
        // unchanged one is not paired across it.
        let anchors = |keys: &[(Cow<'a, str>, bool)], side: u8| -> Vec<(u8, Cow<'a, str>)> {
            keys.iter()
                .map(|(key, changed)| (if *changed { side } else { 0 }, key.clone()))
                .collect()
        };
        let anchored = align(whole, &anchors(&old_keys, 1), &anchors(&new_keys, 2));
        let plain = align(anchored, &old_plain, &new_plain);
        // Last, so that it only pairs lines nothing else did.
        let trimmed = align(plain, &old_trimmed, &new_trimmed);
        // A value swapped at the end of a line may move its `,` or `;`
        // across lines (an argument extracted into a statement), and a removed
        // span leaves its space: before a closer (`'a' [-as any-],`), or beside
        // the one after it (`f(a) [-else-] {`). A line changed whole keys only
        // with itself, as in `line_key`.
        let bare = |keys: &[(Cow<'a, str>, bool)], trimmed: &[Cow<'a, str>], side: char| {
            keys.iter()
                .zip(trimmed)
                .map(|((_, whole), key)| {
                    if *whole {
                        format!("{side}{key}")
                    } else {
                        without_loose_space(key.trim_end_matches(SEPARATORS))
                    }
                })
                .collect::<Vec<String>>()
        };
        align(
            trimmed,
            &bare(&old_keys, &old_trimmed, '-'),
            &bare(&new_keys, &new_trimmed, '+'),
        )
    } else {
        // A line whose last separator changed as its neighbours did pairs
        // with its old self (`"strict": true` and `"strict": true,`).
        let bare = |keys: &[Cow<'a, str>]| -> Vec<String> {
            keys.iter()
                .map(|key| key.trim_end().trim_end_matches(SEPARATORS).to_owned())
                .collect()
        };
        let plain = align(whole, &old_plain, &new_plain);
        align(plain, &bare(&old_plain), &bare(&new_plain))
    };
    // Lines with no counterpart that neighbour each other read as one block,
    // removed before added; a paired line keeps its rows together.
    let (mut removed, mut added) = (Vec::new(), Vec::new());
    for (tag, old_range, new_range) in operations {
        let old_run = old.slice(old_range.clone());
        let new_run = new.slice(new_range.clone());
        match tag {
            DiffTag::Delete => removed.extend(unpaired(old_run, Side::Removed, emphasis, false)),
            DiffTag::Insert => added.extend(unpaired(new_run, Side::Added, emphasis, false)),
            DiffTag::Equal | DiffTag::Replace => {
                rows.append(&mut removed);
                rows.append(&mut added);
                let equal = old_plain.get(old_range) == new_plain.get(new_range);
                if equal && !emphasis.is_tokens() {
                    rows.extend(context_rows(old_run, new_run));
                } else {
                    rows.extend(replace_rows(old_run, new_run, emphasis));
                }
            }
        }
    }
    rows.append(&mut removed);
    rows.append(&mut added);
    rows
}

/// `operations` with each run that is not equal aligned again by `old_keys`
/// and `new_keys`.
fn align<T: Hash + Eq + Ord>(
    operations: Vec<(DiffTag, Range<usize>, Range<usize>)>,
    old_keys: &[T],
    new_keys: &[T],
) -> Vec<(DiffTag, Range<usize>, Range<usize>)> {
    let mut aligned = Vec::new();
    for (tag, old_range, new_range) in operations {
        if tag == DiffTag::Equal {
            aligned.push((tag, old_range, new_range));
            continue;
        }
        let (old_run, new_run) = (
            old_keys.get(old_range.clone()).unwrap_or_default(),
            new_keys.get(new_range.clone()).unwrap_or_default(),
        );
        aligned.extend(patience(old_run, new_run).into_iter().map(|operation| {
            let (old_inner, new_inner) = (operation.old_range(), operation.new_range());
            (
                operation.tag(),
                old_range.start + old_inner.start..old_range.start + old_inner.end,
                new_range.start + new_inner.start..new_range.start + new_inner.end,
            )
        }));
    }
    aligned
}

/// The new lines of an unchanged run.
fn context_rows<'a>(old: Run<'a, '_>, new: Run<'a, '_>) -> impl Iterator<Item = Row<'a>> {
    new.lines
        .iter()
        .enumerate()
        .map(move |(offset, &text)| Row::context(text, old.number + offset, new.number + offset))
}

/// A line of a run that is no change of its own: moved, or only reflowed.
/// Its removed side is hidden, its added side shown as context. A line of
/// brackets alone counts here, though it cannot by itself make a region a
/// reflow (`replace_rows`).
fn is_hidden(emphasis: &Emphasis, side: Side, index: usize, text: &str, reflowed: bool) -> bool {
    emphasis.moved(side, index, text) || (reflowed && emphasis.untouched(side, index, text))
}

/// Rows for lines with no counterpart on the other side. A line whose tokens
/// all matched ones on the other side only moved or was reflowed: it is
/// context where it is now, and gone from where it was.
/// `reflowed`: the other side of the region has unchanged lines too, so
/// these are the same code laid out differently.
fn unpaired<'a>(
    run: Run<'a, '_>,
    side: Side,
    emphasis: &Emphasis,
    reflowed: bool,
) -> impl Iterator<Item = Row<'a>> {
    run.lines
        .iter()
        .enumerate()
        .filter_map(move |(offset, &text)| {
            let number = run.number + offset;
            let index = run.index + offset;
            if is_hidden(emphasis, side, index, text, reflowed) {
                return match side {
                    Side::Removed => None,
                    Side::Added => Some(Row::context(text, number, number)),
                };
            }
            let spans = emphasis.unpaired_spans(side, run.index + offset, text);
            Some(match side {
                Side::Removed => Row::Changed {
                    change: Change::Removed,
                    text,
                    spans,
                    old: Some(number),
                    new: None,
                },
                Side::Added => Row::Changed {
                    change: Change::Added,
                    text,
                    spans,
                    old: None,
                    new: Some(number),
                },
            })
        })
}

/// Which rows belong to a block that moved: a run of removed rows changed
/// whole (no partial edits) whose lines, without their indentation, are
/// those of such a run of added rows elsewhere, with some code in it beyond
/// brackets and blank lines. A closer may differ by its trailing `,` or `;`
/// (an argument extracted into a statement), whichever of its brackets the
/// token diff marks, and either run may go on with
/// lines of brackets the other has not. A run right before or after an equal
/// one is a reindent, not a move, unless a lone line kept its indentation.
fn moved_rows(rows: &[Row]) -> Vec<bool> {
    // A row whose line changed in part is an edit, not a moved line, unless
    // it is a closer: it has only punctuation to change.
    let changed_whole = |row: &Row| match row {
        Row::Changed { spans, text, .. } => {
            line_key(text, spans).1 || spans.is_empty() || !has_code(text)
        }
        _ => false,
    };
    let texts: Vec<&str> = rows
        .iter()
        .map(|row| match row {
            // A lone separator is still not a blank line.
            Row::Changed { text, .. } if !has_code(text) => {
                let trimmed = text.trim();
                Some(trimmed.trim_end_matches(SEPARATORS))
                    .filter(|closer| !closer.is_empty())
                    .unwrap_or(trimmed)
            }
            Row::Changed { text, .. } => text.trim(),
            _ => "",
        })
        .collect();
    // (side, first row, end row) of each run of rows on one side.
    let mut runs: Vec<(Side, usize, usize)> = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let Some(side) = one_side(row).filter(|_| changed_whole(row)) else {
            continue;
        };
        match runs.last_mut() {
            Some((last_side, _, end)) if *last_side == side && *end == index => *end += 1,
            _ => runs.push((side, index, index + 1)),
        }
    }
    let lines_of = |start: usize, end: usize| texts.get(start..end).unwrap_or_default();
    let mut moved = vec![false; rows.len()];
    let mut taken = vec![false; runs.len()];
    for &(side, start, end) in &runs {
        if side != Side::Removed {
            continue;
        }
        let lines = lines_of(start, end);
        // The rows the two runs share, when the rest of each is brackets.
        let shared = |&(other, from, to): &(Side, usize, usize)| {
            if other != Side::Added {
                return None;
            }
            let other_lines = lines_of(from, to);
            let count = lines
                .iter()
                .zip(other_lines)
                .take_while(|(line, other_line)| line == other_line)
                .count();
            let any_code = |lines: &[&str]| lines.iter().any(|line| has_code(line));
            (any_code(lines.get(..count).unwrap_or_default())
                && !any_code(lines.get(count..).unwrap_or_default())
                && !any_code(other_lines.get(count..).unwrap_or_default()))
            .then_some(count)
        };
        // An equal run right beside it: the same lines reindented.
        if runs
            .iter()
            .any(|run| (run.1 == end || run.2 == start) && shared(run).is_some())
        {
            continue;
        }
        let found = runs.iter().enumerate().find_map(|(added_at, run)| {
            if taken.get(added_at).copied().unwrap_or(true) {
                return None;
            }
            shared(run).map(|count| (added_at, run.1, count))
        });
        let Some((added_at, added_start, count)) = found else {
            continue;
        };
        if let Some(slot) = taken.get_mut(added_at) {
            *slot = true;
        }
        for from in [start, added_start] {
            for row in moved.get_mut(from..from + count).unwrap_or_default() {
                *row = true;
            }
        }
    }
    // Lines that moved apart in another order (two swapped imports): a line
    // left over once on each side is a move too, unless its runs touch and
    // its indentation changed (a reindent).
    // Per text: each leftover row with the (start, end) of its run.
    type Leftover = (usize, (usize, usize));
    let mut leftovers: FastMap<&str, (Vec<Leftover>, Vec<Leftover>)> = FastMap::default();
    for &(side, start, end) in &runs {
        for index in start..end {
            let (Some(&text), Some(false)) = (texts.get(index), moved.get(index).copied()) else {
                continue;
            };
            if !has_code(text) {
                continue;
            }
            let (removed, added) = leftovers.entry(text).or_default();
            match side {
                Side::Removed => removed.push((index, (start, end))),
                Side::Added => added.push((index, (start, end))),
            }
        }
    }
    for (removed, added) in leftovers.values() {
        let (&[(removed, removed_run)], &[(added, added_run)]) =
            (removed.as_slice(), added.as_slice())
        else {
            continue;
        };
        let touching = removed_run.1 == added_run.0 || added_run.1 == removed_run.0;
        let full_text = |index: usize| match rows.get(index) {
            Some(Row::Changed { text, .. }) => Some(*text),
            _ => None,
        };
        if touching && full_text(removed) != full_text(added) {
            continue;
        }
        for index in [removed, added] {
            if let Some(row) = moved.get_mut(index) {
                *row = true;
            }
        }
    }
    moved
}

/// The rows of a block's runs: it splits at a `⋯` row and where its rows skip
/// lines (other entities', whitespace between them), except inside a move
/// with one end shown or a change unit. A run of context alone, with no line
/// git changes, joins the run beside it.
fn row_parts(
    rows: &[Row],
    moved: &[bool],
    unit_of: &[Option<usize>],
    lines: Option<&FileLines>,
) -> Vec<Range<usize>> {
    let mut parts: Vec<Range<usize>> = Vec::new();
    let mut start = 0;
    // Moved lines with one end shown so far, by text.
    let mut open: FastMap<&str, isize> = FastMap::default();
    // The last new line the rows have reached since a `⋯` or member row.
    let mut reached: Option<usize> = None;
    for index in 0..=rows.len() {
        let row = rows.get(index);
        let separator = matches!(row, Some(Row::Elided(_) | Row::Member { .. }));
        // A removed line sits above the new line git removes it at; with no
        // line map it has no place in the new file.
        let (old, new) = row.and_then(Row::lines).unwrap_or_default();
        let at = match (new, old, lines) {
            (Some(new), ..) => Some(new),
            (None, Some(old), Some(lines)) => Some(lines.new_of(old).saturating_sub(1)),
            _ => None,
        };
        let skips = reached
            .zip(at)
            .is_some_and(|(reached, at)| at > reached + 1);
        let unit_around = index
            .checked_sub(1)
            .and_then(|before| unit_of.get(before).copied().flatten())
            .filter(|unit| {
                let after = if separator { index + 1 } else { index };
                unit_of.get(after) == Some(&Some(*unit))
            });
        let elided = matches!(row, Some(Row::Elided(_)));
        if row.is_none() || (elided || skips) && open.is_empty() && unit_around.is_none() {
            parts.push(start..index);
            start = if elided { index + 1 } else { index };
        }
        if let (Some(Row::Changed { text, .. }), Some(true)) = (row, moved.get(index)) {
            let count = open.entry(text.trim()).or_default();
            *count += if row.and_then(one_side) == Some(Side::Removed) {
                1
            } else {
                -1
            };
            if *count == 0 {
                open.remove(text.trim());
            }
        }
        reached = if separator { None } else { reached.max(at) };
    }
    let has_change = |part: &Range<usize>| {
        rows.get(part.clone())
            .unwrap_or_default()
            .iter()
            .any(|row| match row {
                Row::Context { new, .. } => lines.is_some_and(|lines| lines.old_of(*new).is_none()),
                row => row.is_change(),
            })
    };
    // Context alone joins the run it touches, the one above first.
    let mut merged: Vec<Range<usize>> = Vec::new();
    let mut held: Option<Range<usize>> = None;
    for part in parts.into_iter().filter(|part| !part.is_empty()) {
        if has_change(&part) {
            let start = held
                .take()
                .filter(|held| held.end == part.start)
                .map_or(part.start, |held| held.start);
            merged.push(start..part.end);
        } else if let Some(last) = merged.last_mut().filter(|last| last.end == part.start) {
            last.end = part.end;
        } else {
            held = Some(part);
        }
    }
    merged
}

fn row_run(
    range: Range<usize>,
    rows: &[Row],
    moved: &[bool],
    lines: Option<&FileLines>,
) -> Option<RowRun> {
    let part = rows.get(range.clone())?;
    let part_moved = moved.get(range.clone())?;
    // A moved line is where its `›` end is; another removed one where
    // git removes it.
    let first_change = part
        .iter()
        .zip(part_moved)
        .filter(|(row, moved)| {
            row.is_change() && !(**moved && one_side(row) == Some(Side::Removed))
        })
        .filter_map(|(row, _)| row_position(row, lines))
        .min()
        .or_else(|| part.iter().filter_map(|row| row_position(row, lines)).min());
    // The new lines it shows; the old ones when it only removes.
    let side_lines = |new: bool| {
        let shown = part.iter().filter_map(|row| {
            let (old_line, new_line) = row.lines()?;
            if new { new_line } else { old_line }
        });
        shown
            .clone()
            .min()
            .zip(shown.max())
            .map(|(first, last)| first..=last)
    };
    Some(RowRun {
        rows: range,
        first_change,
        lines: side_lines(true).or_else(|| side_lines(false)),
        row_lines: part.iter().filter_map(Row::lines).collect(),
    })
}

/// Where a row is in the new file: a removed one where git removes it.
fn row_position(row: &Row, lines: Option<&FileLines>) -> Option<usize> {
    let (old, new) = row.lines()?;
    new.or_else(|| old.map(|old| lines.map_or(old, |lines| lines.new_of(old))))
}

/// A module's removed and added rows of a line git keeps (its old line is
/// the new one, by git's own diff) as the unchanged line it is: the token
/// diff can pair the rows around it so that it shows as removed and added
/// again. A line git changes stays as it is, and so does one a kept line
/// sits between the copies of: a line of `kept_pairs`, (old, new) lines that
/// staging keeps where git changes them, which the line moved past.
/// `moved_rows` marks a moved one.
fn unchanged_by_git<'a>(
    mut rows: Vec<Row<'a>>,
    lines: &FileLines,
    kept_pairs: &[(usize, usize)],
) -> Vec<Row<'a>> {
    while let Some((removed, added, old, new)) = kept_pair(&rows, lines, kept_pairs) {
        let (first, last) = (removed.min(added), removed.max(added));
        let Some(Row::Changed { text, .. }) = rows.get(added) else {
            break;
        };
        let kept = Row::context(text, old, new);
        // The rows between the two copies go where git has them: above the
        // kept line or below it.
        let (mut above, below): (Vec<_>, Vec<_>) = rows
            .drain(first..=last)
            .enumerate()
            .filter(|(offset, _)| ![removed, added].contains(&(first + offset)))
            .map(|(_, row)| row)
            .partition(|row| match row {
                Row::Changed {
                    old: Some(line),
                    change: Change::Removed,
                    ..
                } => *line < old,
                Row::Changed {
                    new: Some(line), ..
                } => *line < new,
                Row::Context { old: line, .. } | Row::Replaced { old: line, .. } => *line < old,
                _ => true,
            });
        above.push(kept);
        above.extend(below);
        rows.splice(first..first, above);
    }
    rows
}

/// The first removed row with an added row of the same text where git keeps
/// the line, with no line of `kept_pairs` between them: (removed index,
/// added index, old line, new line).
fn kept_pair<'a>(
    rows: &[Row<'a>],
    lines: &FileLines,
    kept_pairs: &[(usize, usize)],
) -> Option<(usize, usize, usize, usize)> {
    let unemphasised = |row: &Row<'a>, side: Change| match row {
        Row::Changed {
            change,
            text,
            spans,
            old,
            new,
        } if *change == side && spans.is_empty() => Some((*text, *old, *new)),
        _ => None,
    };
    // Each added row, by its new line: (index, text).
    let added: FastMap<usize, (usize, &str)> = rows
        .iter()
        .enumerate()
        .filter_map(|(index, row)| {
            let (text, _, new) = unemphasised(row, Change::Added)?;
            Some((new?, (index, text)))
        })
        .collect();
    rows.iter().enumerate().find_map(|(index, row)| {
        let (text, old, _) = unemphasised(row, Change::Removed)?;
        let old = old?;
        let new = lines.new_of(old);
        let &(partner, added_text) = added.get(&new)?;
        // A line kept between the copies is one the line moved past.
        let moved_past = rows
            .get(index.min(partner)..index.max(partner))
            .is_some_and(|between| {
                between.iter().any(|row| {
                    matches!(row, Row::Context { old, new, .. } if kept_pairs.contains(&(*old, *new)))
                })
            });
        (added_text == text && lines.old_of(new) == Some(old) && !moved_past)
            .then_some((index, partner, old, new))
    })
}

/// A row with what has to follow it when it changes places.
struct PlacedRow<'a> {
    row: Row<'a>,
    /// The unit it is tagged with, and the one that stages it in either view.
    unit: Option<usize>,
    staged_by: Option<usize>,
    moved: bool,
}

impl PlacedRow<'_> {
    fn is(&self, side: Side) -> bool {
        one_side(&self.row) == Some(side)
    }

    fn has_emphasis(&self) -> bool {
        !self.moved && matches!(&self.row, Row::Changed { spans, .. } if !spans.is_empty())
    }
}

/// Puts the sides of each block of removed and added rows in the order of
/// `changed_lines`, so that rewritten code reads as a whole old and a whole new
/// version. Lines that pair within it share only scraps, and their emphasis
/// means nothing apart.
fn order_changed_rows(rows: &mut [PlacedRow], options: &RenderOptions) {
    for block in changed_blocks(rows, options.emphasis) {
        let block = rows.get_mut(block).unwrap_or_default();
        if !block.is_sorted_by_key(|row| row.is(Side::Added)) {
            block.sort_by_key(|row| row.is(Side::Added));
            for placed in block.iter_mut() {
                if let Row::Changed { spans, .. } = &mut placed.row {
                    spans.clear();
                }
            }
        }
        if options.changed_lines == ChangedLines::AddedFirst {
            block.sort_by_key(|row| row.is(Side::Removed));
        }
    }
}

/// The blocks of removed and added rows that each read as one change. An edited
/// line beside the rewritten code of its statement, with emphasis on both its
/// rows, is a block of its own where emphasis is drawn (`emphasis`) to say what
/// differs. All other rows that touch are one block, except for moved rows
/// outside a statement.
fn changed_blocks(rows: &[PlacedRow], emphasis: bool) -> Vec<Range<usize>> {
    let edited = |pair: &[PlacedRow]| {
        emphasis
            && matches!(pair, [old, new] if old.is(Side::Removed) && new.is(Side::Added))
            && pair.iter().all(PlacedRow::has_emphasis)
    };
    let mut blocks: Vec<Range<usize>> = Vec::new();
    // Where the last block ends, while it can still grow.
    let mut open_end = None;
    for run in statement_runs(rows) {
        let statement = rows.get(run.clone()).unwrap_or_default();
        let above = 2 * statement
            .as_chunks::<2>()
            .0
            .iter()
            .take_while(|pair| edited(pair.as_slice()))
            .count();
        let rest = statement.get(above..).unwrap_or_default();
        let below = 2 * rest
            .as_rchunks::<2>()
            .1
            .iter()
            .rev()
            .take_while(|pair| edited(pair.as_slice()))
            .count();
        let rewritten = run.start + above..run.end - below;
        let pairs = |lines: Range<usize>| lines.step_by(2).map(|start| start..start + 2);

        blocks.extend(pairs(run.start..rewritten.start));
        if !rewritten.is_empty() {
            let is_statement = statement.iter().any(|row| !row.moved);
            match blocks.last_mut() {
                Some(block) if is_statement && open_end == Some(rewritten.start) => {
                    block.end = rewritten.end;
                }
                _ => blocks.push(rewritten.clone()),
            }
            open_end = is_statement.then_some(rewritten.end);
        }
        blocks.extend(pairs(rewritten.end..run.end));
    }
    blocks
}

/// The runs of neighbouring removed and added rows, ended where no change unit
/// goes on below. A moved row is in a run only between the rows of a unit.
fn statement_runs(rows: &[PlacedRow]) -> Vec<Range<usize>> {
    let changed = |row: &PlacedRow| one_side(&row.row).is_some();
    let last_of: FastMap<usize, usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| changed(row) && !row.moved)
        .filter_map(|(index, row)| Some((row.staged_by?, index)))
        .collect();
    let mut runs = Vec::new();
    let mut start = 0;
    // The last row of the units met so far.
    let mut reached = 0;
    for (index, row) in rows.iter().enumerate() {
        if !changed(row) {
            start = index + 1;
            continue;
        }
        if let Some(last) = row
            .staged_by
            .filter(|_| !row.moved)
            .and_then(|unit| last_of.get(&unit))
        {
            reached = reached.max(*last);
        }
        let goes_on = rows.get(index + 1).is_some_and(|next| {
            let without_unit = |row: &PlacedRow| row.staged_by.is_none() && !row.moved;
            changed(next) && (reached > index || without_unit(row) && without_unit(next))
        });
        if !goes_on {
            runs.push(start..index + 1);
            start = index + 1;
        }
    }
    runs
}

/// Clears the emphasis of a run of removed or added rows with no row of the
/// other side: with no counterpart shown, the marker says what changed. A
/// row, not `moved`, whose change is only separators and brackets beside a
/// kept identifier or literal is a line a reflow carried over: it is a `~`
/// row showing that instead (`second{+,+}`).
fn unemphasise_one_sided_runs(rows: &mut [Row], moved: &[bool]) {
    let mut next = 0;
    // A joined line is a change of both sides, which bounds a run.
    let one_sided = |row: &Row| matches!(row, Row::Changed { .. } | Row::Replaced { .. });
    for run in rows.chunk_by_mut(|one, other| one_sided(one) && one_sided(other)) {
        let start = next;
        next += run.len();
        // A `~` row shows both sides of its line.
        let Some(sides) = run.iter().map(one_side).collect::<Option<Vec<Side>>>() else {
            continue;
        };
        if sides.windows(2).any(|pair| pair.first() != pair.last()) {
            continue;
        }
        for (at, row) in run.iter_mut().enumerate() {
            let moved = moved.get(start + at).copied().unwrap_or_default();
            if let Row::Changed {
                change,
                text,
                spans,
                ..
            } = row
            {
                if !moved && only_brackets_changed(text, spans) {
                    *change = match change.side() {
                        Side::Removed => Change::Lost,
                        Side::Added => Change::Gained,
                    };
                } else {
                    spans.clear();
                }
            }
        }
    }
}

/// Clears the emphasis of removed and added rows that are mostly change:
/// highlights there mark most of the line, and the few characters they
/// leave read as kept when the line was in fact replaced. A removed row
/// right above an added one reads as one line changed, so the two are
/// judged together.
fn unemphasise_mostly_changed(rows: &mut [Row]) {
    let mut rest = rows;
    loop {
        match rest {
            [
                Row::Changed {
                    change: Change::Removed,
                    text: old_text,
                    spans: old_spans,
                    ..
                },
                Row::Changed {
                    change: Change::Added,
                    text: new_text,
                    spans: new_spans,
                    ..
                },
                after @ ..,
            ] => {
                let (changed, kept) =
                    pair_changed_and_kept(old_text, old_spans, new_text, new_spans);
                if swamped(changed, kept)
                    || (starts_changed(old_text, old_spans) && starts_changed(new_text, new_spans))
                {
                    old_spans.clear();
                    new_spans.clear();
                }
                rest = after;
            }
            [
                Row::Changed {
                    change: Change::Removed | Change::Added,
                    text,
                    spans,
                    ..
                },
                after @ ..,
            ] => {
                let (changed, kept) = changed_and_kept(text, spans);
                if swamped(changed, kept) {
                    spans.clear();
                }
                rest = after;
            }
            [_, after @ ..] => rest = after,
            [] => break,
        }
    }
}

/// Clears the emphasis of one side of a run of changed rows when no row of
/// the other side has any: what it leaves unmarked reads as kept, and the
/// other side shows it nowhere.
fn unemphasise_unmatched(rows: &mut [Row]) {
    for run in rows.chunk_by_mut(|one, other| one_side(one).is_some() && one_side(other).is_some())
    {
        let marked = |side: Side| {
            run.iter().any(|row| {
                one_side(row) == Some(side)
                    && matches!(row, Row::Changed { spans, .. } if !spans.is_empty())
            })
        };
        if marked(Side::Removed) == marked(Side::Added) {
            continue;
        }
        for row in run {
            if let Row::Changed { spans, .. } = row {
                spans.clear();
            }
        }
    }
}

/// Whether `spans` of `text` hold separators and brackets only, at least
/// one of them, while the rest of it holds an identifier or literal.
fn only_brackets_changed(text: &str, spans: &[Range<usize>]) -> bool {
    let mut changed_any = false;
    let mut kept_word = false;
    let mut from = 0;
    for span in spans {
        let (Some(before), Some(changed)) = (text.get(from..span.start), text.get(span.clone()))
        else {
            return false;
        };
        if !changed
            .chars()
            .all(|character| character.is_whitespace() || ",;()[]{}<>".contains(character))
        {
            return false;
        }
        changed_any |= !changed.trim().is_empty();
        kept_word |= is_word(before.trim_start());
        from = span.end;
    }
    changed_any && (kept_word || is_word(text.get(from..).unwrap_or_default().trim_start()))
}

/// The side of a removed or added row; none for context, `~` and the like.
fn one_side(row: &Row) -> Option<Side> {
    match row {
        Row::Changed {
            change: change @ (Change::Removed | Change::Added),
            ..
        } => Some(change.side()),
        _ => None,
    }
}

/// What a closer may gain or lose and still be the same line of a move.
const SEPARATORS: [char; 2] = [',', ';'];

/// The lines with an identifier or literal that no token of changed on either
/// side, of which both sides have as many. Lines of closing brackets and the
/// like say nothing about what moved. A side with more copies than the other
/// added or removed one beside a copy that stayed, which is no move. With
/// each, whether it occurs just once on each side, changed or not.
fn moved_lines<'a>(
    old_lines: &[&'a str],
    old_spans: &[Vec<Range<usize>>],
    new_lines: &[&'a str],
    new_spans: &[Vec<Range<usize>>],
) -> FastMap<&'a str, bool> {
    // Per line text: (untouched copies, all copies).
    let count = |lines: &[&'a str], spans: &[Vec<Range<usize>>]| {
        let mut counts: FastMap<&'a str, (usize, usize)> = FastMap::default();
        for (index, line) in lines.iter().enumerate() {
            if has_code(line) {
                let (untouched, all) = counts.entry(line.trim()).or_default();
                *all += 1;
                if spans.get(index).is_none_or(Vec::is_empty) {
                    *untouched += 1;
                }
            }
        }
        counts
    };
    let new_counts = count(new_lines, new_spans);
    count(old_lines, old_spans)
        .into_iter()
        .filter_map(|(line, (old_untouched, old_all))| {
            let &(new_untouched, new_all) = new_counts.get(line)?;
            (old_untouched > 0 && old_untouched == new_untouched)
                .then_some((line, old_all == 1 && new_all == 1))
        })
        .collect()
}

/// Whether a line has an identifier or literal on it, not brackets alone.
fn has_code(line: &str) -> bool {
    line.chars().any(char::is_alphanumeric)
}

/// The line without its highlighted spans; the whole line when nothing else
/// is left, so that fully changed lines never pair up with each other, and
/// whether that is so. Indentation is ignored: re-indented lines are still
/// the same line.
fn line_key<'a>(line: &'a str, spans: &[Range<usize>]) -> (Cow<'a, str>, bool) {
    if spans.is_empty() {
        return (Cow::Borrowed(line.trim_start()), false);
    }
    let mut key = String::new();
    let mut cursor = 0;
    for span in spans {
        key.push_str(line.get(cursor..span.start.max(cursor)).unwrap_or_default());
        cursor = span.end.max(cursor);
    }
    key.push_str(line.get(cursor..).unwrap_or_default());
    if key.trim().is_empty() {
        (Cow::Borrowed(line), true)
    } else {
        (Cow::Owned(key.trim_start().to_owned()), false)
    }
}

/// `line_key`, and the key of the line's last alignment, which pairs what
/// is left: without trailing whitespace, so that a new line that only gained
/// words at its end (`a` and `a {+b+}`) pairs with its old self. Earlier
/// alignments keep that space, so that `a {` still pairs with `a b`. An old
/// line that lost its last token (`a {` and `a`) keeps it here too, so that
/// it still keys apart.
fn line_keys<'a>(
    line: &'a str,
    spans: &[Range<usize>],
    side: Side,
) -> ((Cow<'a, str>, bool), Cow<'a, str>) {
    let anchor = line_key(line, spans);
    let lost_last = side == Side::Removed
        && spans
            .last()
            .is_some_and(|span| span.end >= line.trim_end().len());
    let gap = if lost_last || anchor.0.trim_end() == anchor.0 {
        anchor.0.clone()
    } else {
        Cow::Owned(anchor.0.trim_end().to_owned())
    };
    (anchor, gap)
}

/// The line `number` of `lines` as a row removed or added whole.
fn whole_line<'a>(side: Side, lines: &[&'a str], number: usize) -> Row<'a> {
    let (change, old, new) = match side {
        Side::Removed => (Change::Removed, Some(number), None),
        Side::Added => (Change::Added, None, Some(number)),
    };
    Row::Changed {
        change,
        text: text_line(lines, number).unwrap_or_default(),
        spans: Vec::new(),
        old,
        new,
    }
}

/// Puts the old line `number` into the changed rows `rows` end with, in its
/// place among their removed ones: below the line before it, else above the
/// first after it.
fn insert_removed<'a>(rows: &mut Vec<Row<'a>>, old_text: &[&'a str], number: usize) {
    let start = rows
        .iter()
        .rposition(|row| one_side(row).is_none())
        .map_or(0, |before| before + 1);
    let removed = rows
        .iter()
        .enumerate()
        .skip(start)
        .filter_map(|(index, row)| match row {
            Row::Changed { old: Some(old), .. } => Some((index, *old)),
            _ => None,
        });
    let at = removed
        .clone()
        .find(|&(_, old)| old + 1 == number)
        .map(|(index, _)| index + 1)
        .or_else(|| {
            removed
                .clone()
                .find(|&(_, old)| old > number)
                .map(|(index, _)| index)
        })
        .unwrap_or(rows.len());
    rows.insert(at, whole_line(Side::Removed, old_text, number));
}

/// The characters of `text` outside `spans`, whitespace aside, and where each
/// is.
fn kept_characters(text: &str, spans: &[Range<usize>]) -> impl Iterator<Item = (usize, char)> {
    text.char_indices().filter(|(at, character)| {
        !character.is_whitespace() && !spans.iter().any(|span| span.contains(at))
    })
}

/// Whether `words` are in `text`, not as part of longer words; brackets and
/// separators alone have to be all of it.
fn holds_words(text: &str, words: &str) -> bool {
    if !has_code(words) {
        return text.trim() == words;
    }
    let in_word = |character: Option<char>| {
        character.is_some_and(|character| character.is_alphanumeric() || character == '_')
    };
    text.match_indices(words).any(|(at, _)| {
        let (before, after) = (text.get(..at), text.get(at + words.len()..));
        !in_word(before.and_then(|before| before.chars().next_back()))
            && !in_word(after.and_then(|after| after.chars().next()))
    })
}

/// How many changes a line laid out anew may mark: with more, what it kept is
/// scraps between them.
const MAX_RELAID_CHANGES: usize = 4;

/// What an old line lost, in a run laid out over other lines.
struct Lost<'a> {
    text: &'a str,
    /// How many characters the run kept before it.
    at: usize,
    /// Whether whitespace or a line break was before it, and after it.
    spaced: (bool, bool),
}

/// Rows for one old line split over several, or several joined onto one: the
/// new lines, each with what it gained and lost in place. `None` where the
/// run mostly changed, or kept its code in another order.
fn relaid_rows<'a>(
    old: Run<'a, '_>,
    new: Run<'a, '_>,
    emphasis: &Emphasis,
) -> Option<Vec<Row<'a>>> {
    let (split, joined) = (old.lines.len() == 1, new.lines.len() == 1);
    if !emphasis.is_tokens()
        || split == joined
        || old
            .lines
            .iter()
            .chain(new.lines)
            .any(|line| has_markers(line))
        || (starts_changed(old.lines.first()?, emphasis.spans(Side::Removed, old.index))
            && starts_changed(new.lines.first()?, emphasis.spans(Side::Added, new.index)))
    {
        return None;
    }
    let (mut old_kept, mut lost) = (Vec::new(), Vec::new());
    for (offset, &line) in old.lines.iter().enumerate() {
        let spans = emphasis.spans(Side::Removed, old.index + offset);
        let kept: Vec<(usize, char)> = kept_characters(line, spans).collect();
        for span in spans {
            let removed = line.get(span.clone())?;
            // A space that is content (between two HTML elements) is all there
            // is to show.
            let (start, end) = if removed.trim().is_empty() {
                (span.start, span.end)
            } else {
                (
                    span.end - removed.trim_start().len(),
                    span.start + removed.trim_end().len(),
                )
            };
            let outside = |text: &str, character: Option<char>| {
                text.is_empty() || character.is_none_or(char::is_whitespace)
            };
            let (before, after) = (line.get(..start)?, line.get(end..)?);
            lost.push(Lost {
                text: line.get(start..end)?,
                at: old_kept.len() + kept.iter().take_while(|(at, _)| *at < start).count(),
                spaced: (
                    outside(before, before.chars().next_back()),
                    outside(after, after.chars().next()),
                ),
            });
        }
        old_kept.extend(kept.into_iter().map(|(_, character)| character));
    }

    let new_lines: Vec<RelaidLine> = new
        .lines
        .iter()
        .enumerate()
        .map(|(offset, &text)| {
            RelaidLine::new(text, emphasis.spans(Side::Added, new.index + offset))
        })
        .collect();
    if !new_lines
        .iter()
        .flat_map(|line| line.kept.iter().map(|(_, character)| character))
        .eq(&old_kept)
    {
        return None;
    }
    // What is both lost and gained moved to another line, which the token diff
    // did not see: marking it lost would say that it is gone.
    let moved = lost.iter().any(|lost| {
        new_lines.iter().any(|line| {
            line.added
                .iter()
                .filter_map(|span| line.text.get(span.clone()))
                .any(|added| holds_words(added, lost.text))
        })
    });
    if moved {
        return None;
    }
    let visible = |text: &str| text.chars().filter(|one| !one.is_whitespace()).count();
    let gained: usize = new_lines
        .iter()
        .filter(|line| line.keeps_word)
        .map(|line| changed_and_kept(line.text, line.added).0)
        .sum();
    if gained + lost.iter().map(|lost| visible(lost.text)).sum::<usize>() >= old_kept.len() {
        return None;
    }

    let hidden: Vec<usize> = (old.number + 1..old.number + old.lines.len()).collect();
    let mut rows = Vec::with_capacity(new_lines.len());
    let mut lost = lost.as_slice();
    let mut start = 0;
    for (offset, line) in new_lines.iter().enumerate() {
        let number = new.number + offset;
        let end = start + line.kept.len();
        // What was lost at a line break shows at the end of the line before
        // it, unless the next line has new text in its place.
        let replaced_below = new_lines
            .get(offset + 1)
            .is_some_and(|next| next.keeps_word && starts_changed(next.text, next.added));
        let own = if line.keeps_word {
            lost.partition_point(|lost| lost.at < end || lost.at == end && !replaced_below)
        } else {
            0
        };
        let (own, later) = lost.split_at(own);
        lost = later;
        rows.push(if joined || !own.is_empty() {
            let (before, pieces) = line.pieces(own, start);
            // A replaced text and its replacement are one change.
            let changes = pieces
                .iter()
                .filter(|piece| !matches!(piece, Piece::Unchanged(_)))
                .count()
                - pieces
                    .windows(2)
                    .filter(|pair| matches!(pair, [Piece::Removed(_), Piece::Added(_)]))
                    .count();
            if changes > MAX_RELAID_CHANGES {
                return None;
            }
            Row::Replaced {
                before,
                pieces,
                old: old.number,
                new: number,
                hidden: hidden.clone(),
            }
        } else if line.added.is_empty() && !line.kept.is_empty() {
            Row::context(line.text, old.number, number)
        } else {
            let (change, spans, old) = if line.keeps_word {
                (Change::Gained, line.added.to_vec(), Some(old.number))
            } else {
                (Change::Added, Vec::new(), None)
            };
            Row::Changed {
                change,
                text: line.text,
                spans,
                old,
                new: Some(number),
            }
        });
        start = end;
    }
    lost.is_empty().then_some(rows)
}

/// A new line of a run laid out over other lines.
struct RelaidLine<'a, 'b> {
    text: &'a str,
    added: &'b [Range<usize>],
    kept: Vec<(usize, char)>,
    /// Whether it kept an identifier or literal, not punctuation alone.
    keeps_word: bool,
}

impl<'a, 'b> RelaidLine<'a, 'b> {
    fn new(text: &'a str, added: &'b [Range<usize>]) -> Self {
        let kept: Vec<(usize, char)> = kept_characters(text, added).collect();
        let keeps_word = kept
            .iter()
            .any(|(_, character)| character.is_alphanumeric() || *character == '_');
        Self {
            text,
            added,
            kept,
            keeps_word,
        }
    }

    /// The line as a `~` row shows it, with each of `lost` in its place: the
    /// text before the first change, and the pieces from there. `start`: how
    /// many characters the run kept before the line.
    fn pieces(&self, lost: &[Lost<'a>], start: usize) -> (&'a str, Vec<Piece<'a>>) {
        let text = self.text;
        // Each change by where it goes, a lost text before what replaced it.
        let mut changes: Vec<(usize, Option<&Lost<'a>>, Range<usize>)> = self
            .added
            .iter()
            .map(|span| (span.start, None, span.clone()))
            .collect();
        for lost in lost {
            let index = lost.at.saturating_sub(start);
            let before = index
                .checked_sub(1)
                .and_then(|index| self.kept.get(index))
                .map_or(0, |(at, character)| at + character.len_utf8());
            let after = self
                .kept
                .get(index)
                .map_or(text.trim_end().len(), |(at, _)| *at);
            let at = self
                .added
                .iter()
                .find(|span| span.start >= before && span.end <= after)
                .map_or(after, |span| span.start);
            changes.push((at, Some(lost), at..at));
        }
        changes.sort_by_key(|(at, lost, _)| (*at, lost.is_none()));

        let replaced = |at: usize| self.added.iter().any(|span| span.start == at);
        let mut pieces: Vec<Piece> = Vec::new();
        let mut cursor = 0;
        for (at, lost, span) in changes {
            if at > cursor {
                pieces.push(Piece::Unchanged(text.get(cursor..at).unwrap_or_default()));
            }
            cursor = span.end.max(cursor);
            let Some(lost) = lost else {
                pieces.push(Piece::Added(text.get(span).unwrap_or_default()));
                continue;
            };
            let previous = pieces.last().and_then(|piece| match piece {
                Piece::Unchanged(text) | Piece::Removed(text) | Piece::Added(text) => {
                    text.chars().next_back()
                }
            });
            let apart = |left: Option<char>, right: Option<char>| {
                left.zip(right).is_some_and(|(left, right)| {
                    !left.is_whitespace()
                        && !right.is_whitespace()
                        && !OPENERS.contains(&left)
                        && !CLOSERS.contains(&right)
                })
            };
            if lost.spaced.0 && !replaced(at) && apart(previous, lost.text.chars().next()) {
                pieces.push(Piece::Unchanged(" "));
            }
            pieces.push(Piece::Removed(lost.text));
            let next = text.get(at..).and_then(|rest| rest.chars().next());
            if lost.spaced.1
                && !replaced(at)
                && next != Some('>')
                && apart(lost.text.chars().next_back(), next)
            {
                pieces.push(Piece::Unchanged(" "));
            }
        }
        if cursor < text.len() {
            pieces.push(Piece::Unchanged(text.get(cursor..).unwrap_or_default()));
        }
        let mut pieces = renumbered_words(only_growth(pieces));
        let before = match pieces.first() {
            Some(Piece::Unchanged(text)) => {
                let text = *text;
                pieces.remove(0);
                text
            }
            _ => "",
        };
        (before, pieces)
    }
}

/// How many lines of each run come before the first line break that both
/// have at the same place in the code they kept, between two siblings.
/// Siblings laid out anew next to each other are one run, and an old line of
/// the second belongs below the new lines of the first.
fn shared_line_break(old: Run, new: Run, emphasis: &Emphasis) -> Option<(usize, usize)> {
    if !emphasis.is_tokens() {
        return None;
    }
    // The code kept up to the end of each line.
    let kept = |side, run: Run| -> Vec<String> {
        let mut kept = String::new();
        run.lines
            .iter()
            .enumerate()
            .map(|(offset, line)| {
                let spans = emphasis.spans(side, run.index + offset);
                kept.extend(kept_characters(line, spans).map(|(_, character)| character));
                kept.clone()
            })
            .collect()
    };
    let (old_kept, new_kept) = (kept(Side::Removed, old), kept(Side::Added, new));
    if old_kept.last() != new_kept.last() {
        return None;
    }
    // A line indented as the first one starts a sibling of it.
    let starts_sibling = |run: Run, line: usize| {
        let indentation = |line: &str| line.len() - line.trim_start().len();
        run.lines.get(line).map(|line| indentation(line))
            == run.lines.first().map(|line| indentation(line))
    };
    (1..old.lines.len())
        .filter(|&line| starts_sibling(old, line))
        .find_map(|old_line| {
            let kept = old_kept.get(old_line - 1).filter(|kept| !kept.is_empty())?;
            let new_line = (1..new.lines.len())
                .find(|&line| starts_sibling(new, line) && new_kept.get(line - 1) == Some(kept))?;
            Some((old_line, new_line))
        })
}

/// Rows for a run of old lines replaced by new lines.
fn replace_rows<'a>(old: Run<'a, '_>, new: Run<'a, '_>, emphasis: &Emphasis) -> Vec<Row<'a>> {
    let by_tokens = emphasis.is_tokens();
    let no_spans = |side, run: Run| {
        (0..run.lines.len()).all(|offset| emphasis.spans(side, run.index + offset).is_empty())
    };
    if by_tokens && no_spans(Side::Removed, old) && no_spans(Side::Added, new) {
        // Only formatting changed.
        let mut rows: Vec<Row> = context_rows(old, new).collect();
        // The last line stands for the old lines joined into it too.
        if let Some(Row::Context { hidden, .. }) = rows.last_mut() {
            hidden.extend(old.number + new.lines.len()..old.number + old.lines.len());
        }
        return rows;
    }
    // An unchanged line is not the counterpart of one that is all new.
    let mismatched =
        old.lines
            .iter()
            .zip(new.lines)
            .enumerate()
            .any(|(offset, (&old_text, &new_text))| {
                let (old_index, new_index) = (old.index + offset, new.index + offset);
                let (old_whole, new_whole) = (
                    emphasis.whole(Side::Removed, old_index, old_text),
                    emphasis.whole(Side::Added, new_index, new_text),
                );
                (old_whole && emphasis.untouched(Side::Added, new_index, new_text))
                    || (new_whole && emphasis.untouched(Side::Removed, old_index, old_text))
            });
    if old.lines.len() != new.lines.len() || mismatched {
        if let Some((old_split, new_split)) = shared_line_break(old, new, emphasis) {
            let (old_end, new_end) = (old.lines.len(), new.lines.len());
            let mut rows = replace_rows(old.slice(0..old_split), new.slice(0..new_split), emphasis);
            rows.extend(replace_rows(
                old.slice(old_split..old_end),
                new.slice(new_split..new_end),
                emphasis,
            ));
            return rows;
        }
        if let Some(rows) = relaid_rows(old, new, emphasis) {
            return rows;
        }
        let unchanged = |side, run: Run| {
            run.lines
                .iter()
                .enumerate()
                .any(|(offset, line)| emphasis.unchanged_code(side, run.index + offset, line))
        };
        let reflowed = unchanged(Side::Removed, old) && unchanged(Side::Added, new);
        // Where the old lines lost a word and no new line shows a change of
        // its own, context rows would call the lines they were joined into
        // unchanged right beside what those lost.
        let lost_word = old.lines.iter().enumerate().any(|(offset, line)| {
            emphasis
                .spans(Side::Removed, old.index + offset)
                .iter()
                .any(|span| line.get(span.clone()).is_some_and(has_code))
        });
        let edited = new.lines.iter().enumerate().any(|(offset, line)| {
            let spans = emphasis.spans(Side::Added, new.index + offset);
            !spans.is_empty() && changed_and_kept(line, spans).1 > 0
        });
        let reflowed = reflowed && (edited || !lost_word);
        // The old lines a reflow hides are the ones its context rows stand
        // for, in order, so that their records state git's change.
        let mut hidden_lines = old
            .lines
            .iter()
            .enumerate()
            .filter(|&(offset, text)| {
                is_hidden(emphasis, Side::Removed, old.index + offset, text, reflowed)
            })
            .map(|(offset, _)| old.number + offset);
        let mut last_hidden = None;
        let mut new_rows: Vec<Row> = unpaired(new, Side::Added, emphasis, reflowed)
            .map(|row| match row {
                Row::Context { text, new, .. } => {
                    let old = hidden_lines.next().or(last_hidden).unwrap_or(new);
                    last_hidden = Some(old);
                    Row::context(text, old, new)
                }
                row => row,
            })
            .collect();
        // Hidden lines past the last context row are its too.
        if let Some(Row::Context { hidden, .. }) = new_rows
            .iter_mut()
            .rev()
            .find(|row| matches!(row, Row::Context { .. }))
        {
            hidden.extend(hidden_lines);
        }
        return unpaired(old, Side::Removed, emphasis, reflowed)
            .chain(new_rows)
            .collect();
    }

    let mut rows = Vec::new();
    for (offset, (&old_text, &new_text)) in old.lines.iter().zip(new.lines).enumerate() {
        let (old_spans, new_spans) = match emphasis {
            Emphasis::Tokens { .. } => (
                emphasis.spans(Side::Removed, old.index + offset).to_vec(),
                emphasis.spans(Side::Added, new.index + offset).to_vec(),
            ),
            Emphasis::Words => word_spans(old_text, new_text),
        };
        let (old_number, new_number) = (old.number + offset, new.number + offset);
        let lost_only = new_spans.is_empty() && !old_spans.is_empty();
        // A token diff leaves a line without spans when only its layout
        // changed; a word diff, when its text is equal.
        let gained_only = old_spans.is_empty() && (by_tokens || !new_spans.is_empty());
        let renamed = match emphasis {
            Emphasis::Tokens { renamed, .. } => *renamed,
            Emphasis::Words => None,
        };
        if let Some(row) = replaced_row(
            old_text, new_text, &old_spans, &new_spans, old_number, new_number, renamed,
        ) {
            rows.push(row);
            continue;
        }
        if old_text == new_text || lost_only || gained_only {
            rows.push(
                if old_text == new_text || (new_spans.is_empty() && old_spans.is_empty()) {
                    Row::context(new_text, old_number, new_number)
                } else if lost_only {
                    Row::Changed {
                        change: Change::Lost,
                        text: old_text,
                        spans: with_dangling_space(old_text, old_spans, new_text),
                        old: Some(old_number),
                        new: Some(new_number),
                    }
                } else {
                    Row::Changed {
                        change: Change::Gained,
                        text: new_text,
                        spans: with_dangling_space(new_text, new_spans, old_text),
                        old: Some(old_number),
                        new: Some(new_number),
                    }
                },
            );
        } else {
            // Each line's pair together, so that it reads as one line changed.
            rows.push(Row::Changed {
                change: Change::Removed,
                text: old_text,
                spans: old_spans,
                old: Some(old_number),
                new: None,
            });
            rows.push(Row::Changed {
                change: Change::Added,
                text: new_text,
                spans: new_spans,
                old: None,
                new: Some(new_number),
            });
        }
    }
    rows
}

/// How many characters, whitespace aside, a pair of lines changes on both
/// sides and how many the old line keeps.
fn pair_changed_and_kept(
    old_text: &str,
    old_spans: &[Range<usize>],
    new_text: &str,
    new_spans: &[Range<usize>],
) -> (usize, usize) {
    let (removed, kept) = changed_and_kept(old_text, old_spans);
    let (added, _) = changed_and_kept(new_text, new_spans);
    (removed + added, kept)
}

/// Whether the line's first visible character is in a span: a pair whose
/// heads both changed (`log(id);`, `if (id) {`) is one statement replaced by
/// another, whatever tokens they share.
fn starts_changed(text: &str, spans: &[Range<usize>]) -> bool {
    let start = text.len() - text.trim_start().len();
    spans.iter().any(|span| span.contains(&start))
}

/// Whether highlights would hide what a line kept: its changes are at
/// least twice the rest, which is left as scraps between them.
fn swamped(changed: usize, kept: usize) -> bool {
    changed >= 2 * kept
}

/// How many characters of `text`, whitespace aside, `spans` cover and how
/// many they leave.
fn changed_and_kept(text: &str, spans: &[Range<usize>]) -> (usize, usize) {
    let visible = |text: &str| {
        text.chars()
            .filter(|character| !character.is_whitespace())
            .count()
    };
    let changed = spans
        .iter()
        .map(|span| visible(text.get(span.clone()).unwrap_or_default()))
        .sum::<usize>();
    (changed, visible(text).saturating_sub(changed))
}

const OPENERS: [char; 2] = ['(', '['];
const CLOSERS: [char; 5] = [',', ';', ')', ']', '}'];

/// `text` without the whitespace right before a `,`, `;` or closing bracket,
/// and with one space for any other run of it.
fn without_loose_space(text: &str) -> String {
    let mut bare = String::with_capacity(text.len());
    let mut spaced = false;
    for character in text.chars() {
        if character.is_whitespace() {
            spaced = true;
            continue;
        }
        if spaced && !CLOSERS.contains(&character) {
            bare.push(' ');
        }
        spaced = false;
        bare.push(character);
    }
    if spaced {
        bare.push(' ');
    }
    bare
}

/// `spans` with each taking the whitespace before it where a `,`, `;` or
/// closing bracket follows it and `other`, the line without the spans, has
/// no such whitespace left dangling (`'a'[- as any-],`).
fn with_dangling_space(text: &str, spans: Vec<Range<usize>>, other: &str) -> Vec<Range<usize>> {
    let mut previous_end = 0;
    let widened: Vec<Range<usize>> = spans
        .iter()
        .map(|span| {
            let followed = text
                .get(span.end..)
                .is_some_and(|rest| rest.starts_with(CLOSERS));
            let before = text.get(..span.start).unwrap_or_default();
            let start = before.trim_end().len().max(previous_end);
            previous_end = span.end;
            if followed && !before.trim().is_empty() {
                start..span.end
            } else {
                span.clone()
            }
        })
        .collect();
    let mut rest = String::new();
    let mut cursor = 0;
    for span in &widened {
        rest.push_str(text.get(cursor..span.start).unwrap_or_default());
        cursor = span.end;
    }
    rest.push_str(text.get(cursor..).unwrap_or_default());
    if rest.trim() == other.trim() {
        widened
    } else {
        spans
    }
}

/// `spans` with the `,` and `;` that end the line changed too, those past
/// the ones `other` ends with: a span that reaches them takes them, or they
/// are a span of their own.
fn with_trailing_separators(text: &str, spans: &[Range<usize>], other: &str) -> Vec<Range<usize>> {
    let ending = |line: &'_ str| -> (usize, String) {
        let trimmed = line.trim_end();
        let kept = trimmed.trim_end_matches(SEPARATORS).len();
        (kept, trimmed.get(kept..).unwrap_or_default().to_owned())
    };
    let ((kept, separators), (_, other_separators)) = (ending(text), ending(other));
    let shared = separators
        .chars()
        .zip(other_separators.chars())
        .take_while(|(left, right)| left == right)
        .count();
    let changed = kept + shared..kept + separators.len();
    if changed.is_empty() {
        return spans.to_vec();
    }
    let mut spans = spans.to_vec();
    match spans.iter().position(|span| span.end >= changed.start) {
        Some(index) => match spans.get_mut(index) {
            Some(span) if span.start <= changed.start => span.end = span.end.max(changed.end),
            _ => spans.insert(index, changed),
        },
        None => spans.push(changed),
    }
    spans
}

/// The row for a pair of lines that lost and gained spans and are otherwise
/// the same text: one span replaced by another, or more changes that the
/// unchanged text outweighs, so that the line still reads as itself.
fn replaced_row<'a>(
    old_text: &'a str,
    new_text: &'a str,
    old_spans: &[Range<usize>],
    new_spans: &[Range<usize>],
    old: usize,
    new: usize,
    renamed: Option<(&str, &str)>,
) -> Option<Row<'a>> {
    // The rows can align a line the token diff moved with its copy; it is
    // context there, not replaced by itself.
    if old_text == new_text
        || old_spans.is_empty()
        || new_spans.is_empty()
        || has_markers(old_text)
        || has_markers(new_text)
    {
        return None;
    }
    // The token diff can match a line's last `,` or `;` elsewhere when the
    // value before it was swapped (`context: {+eventContext,+}`).
    let (pieces, old_spans, new_spans) =
        if let Some(pieces) = interleaved(old_text, new_text, old_spans, new_spans) {
            (pieces, old_spans.to_vec(), new_spans.to_vec())
        } else {
            let old_spans = with_trailing_separators(old_text, old_spans, new_text);
            let new_spans = with_trailing_separators(new_text, new_spans, old_text);
            let pieces = interleaved(old_text, new_text, &old_spans, &new_spans)?;
            (pieces, old_spans, new_spans)
        };
    let (old_spans, new_spans) = (&old_spans[..], &new_spans[..]);
    // A `,` or `;` that changed at the end of the line goes with its one
    // replaced span.
    let significant = |text: &str, spans: &[Range<usize>]| {
        let end = text.trim_end().len();
        spans
            .iter()
            .filter(|span| {
                let trailing_separators = span.end >= end
                    && text.get((*span).clone()).is_some_and(|spanned| {
                        !spanned.is_empty() && spanned.trim_matches(SEPARATORS).is_empty()
                    });
                !trailing_separators
            })
            .count()
    };
    let one_replaced_span = significant(old_text, old_spans) == 1
        && significant(new_text, new_spans) == 1
        && pieces
            .windows(2)
            .any(|pair| matches!(pair, [Piece::Removed(_), Piece::Added(_)]));
    let (changed, kept) = pair_changed_and_kept(old_text, old_spans, new_text, new_spans);
    if !one_replaced_span && !names_replaced(&pieces) && changed >= kept {
        return None;
    }
    // The key of a renamed field may be the only word on its line.
    let renames_key = renamed.is_some_and(|(old_name, new_name)| {
        pieces.windows(2).any(|pair| {
            matches!(pair, [Piece::Removed(old), Piece::Added(new)]
                if *old == old_name && *new == new_name)
        })
    });
    let pieces = only_growth(pieces);
    // A line that kept no word was replaced whole, not changed inside.
    let keeps_text = pieces.iter().any(|piece| {
        matches!(piece, Piece::Unchanged(text)
            if text.chars().any(|character| character.is_alphanumeric() || character == '_'))
    });
    if !keeps_text && !renames_key {
        return None;
    }
    let mut pieces = renumbered_words(pieces);
    let before = match pieces.first() {
        Some(Piece::Unchanged(text)) => {
            let text = *text;
            pieces.remove(0);
            text
        }
        _ => "",
    };
    Some(Row::Replaced {
        before,
        pieces,
        old,
        new,
        hidden: Vec::new(),
    })
}

/// Whether each change of the line is a name replaced by a name, around
/// the same punctuation: one statement with renamed parts
/// (`{+s+}[-c-].{+Side+}[-Radius-] *= factor`), not another statement. It
/// renames at most one name more than it keeps, or it reads as rewritten.
fn names_replaced(pieces: &[Piece]) -> bool {
    let is_name = |text: &str| {
        !text.is_empty()
            && text
                .chars()
                .all(|character| character.is_alphanumeric() || character == '_')
    };
    let kept_words: usize = pieces
        .iter()
        .map(|piece| match piece {
            Piece::Unchanged(text) => text
                .split(|character: char| !character.is_alphanumeric() && character != '_')
                .filter(|word| !word.is_empty())
                .count(),
            _ => 0,
        })
        .sum();
    // A changed first word followed by a space is a keyword or a statement's
    // head (`if` to `while`), whose change makes another statement.
    let indentation = match pieces.first() {
        Some(Piece::Unchanged(text)) if text.trim().is_empty() => 1,
        _ => 0,
    };
    if let Some([Piece::Removed(_), Piece::Added(_), Piece::Unchanged(after)]) =
        pieces.get(indentation..indentation + 3)
        && after.starts_with(char::is_whitespace)
    {
        return false;
    }
    let mut renamed = 0;
    let mut rest = pieces;
    loop {
        match rest {
            [Piece::Removed(old), Piece::Added(new), after @ ..]
                if is_name(old) && is_name(new) =>
            {
                renamed += 1;
                rest = after;
            }
            [Piece::Unchanged(_), after @ ..] => rest = after,
            [] => return renamed <= kept_words + 1,
            _ => return false,
        }
    }
}

/// The pieces as shown: each replaced span's new text before its old text,
/// so the line reads as it is now.
fn added_first<'p, 'a>(pieces: &'p [Piece<'a>]) -> Vec<&'p Piece<'a>> {
    let mut ordered = Vec::with_capacity(pieces.len());
    let mut index = 0;
    while let Some(piece) = pieces.get(index) {
        if let (Piece::Removed(_), Some(added @ Piece::Added(_))) = (piece, pieces.get(index + 1)) {
            ordered.extend([added, piece]);
            index += 2;
        } else {
            ordered.push(piece);
            index += 1;
        }
    }
    ordered
}

/// Whether `text` holds the plain notation's markers, which more of them
/// would make ambiguous.
fn has_markers(text: &str) -> bool {
    ["[-", "-]", "{+", "+}"]
        .iter()
        .any(|marker| text.contains(marker))
}

/// A replaced span whose new text starts or ends with its old text (`3` to
/// `33`), or the reverse, as the text it gained or lost beside what it kept.
fn only_growth(pieces: Vec<Piece<'_>>) -> Vec<Piece<'_>> {
    let mut grown = Vec::with_capacity(pieces.len());
    let mut pieces = pieces.into_iter().peekable();
    while let Some(piece) = pieces.next() {
        let (Piece::Removed(old), Some(Piece::Added(new))) = (&piece, pieces.peek()) else {
            grown.push(piece);
            continue;
        };
        let (old, new) = (*old, *new);
        let split = if let Some(gained) = new.strip_prefix(old) {
            [Piece::Unchanged(old), Piece::Added(gained)]
        } else if let Some(gained) = new.strip_suffix(old) {
            [Piece::Added(gained), Piece::Unchanged(old)]
        } else if let Some(lost) = old.strip_prefix(new) {
            [Piece::Unchanged(new), Piece::Removed(lost)]
        } else if let Some(lost) = old.strip_suffix(new) {
            [Piece::Removed(lost), Piece::Unchanged(new)]
        } else {
            grown.push(piece);
            continue;
        };
        pieces.next();
        grown.extend(split);
    }
    grown
}

/// Each word replaced by itself with another number at its end (`es2020` to
/// `es2022`) as the word and the digits they share, then the digits that
/// changed.
fn renumbered_words(pieces: Vec<Piece<'_>>) -> Vec<Piece<'_>> {
    let mut split = Vec::with_capacity(pieces.len());
    let mut pieces = pieces.into_iter().peekable();
    while let Some(piece) = pieces.next() {
        if let (Piece::Removed(old), Some(Piece::Added(new))) = (&piece, pieces.peek())
            && let Some(kept) = renumbered(old, new)
        {
            let (old, new) = (*old, *new);
            pieces.next();
            split.extend([
                Piece::Unchanged(&new[..kept]),
                Piece::Removed(&old[kept..]),
                Piece::Added(&new[kept..]),
            ]);
        } else {
            split.push(piece);
        }
    }
    split
}

/// Of a word whose number at its end changed, how many bytes the two keep
/// at their start: the word and the digits they share. `None` for a number
/// (`1.5`, `0x10`), which reads as a whole.
fn renumbered(old: &str, new: &str) -> Option<usize> {
    let stem = |word: &str| {
        word.trim_end_matches(|character: char| character.is_ascii_digit())
            .len()
    };
    let length = stem(old);
    let word = old.get(..length)?;
    if !word.starts_with(|character: char| character.is_alphabetic() || character == '_')
        || length != stem(new)
        || new.get(..length) != Some(word)
    {
        return None;
    }
    let shared_digits = old
        .bytes()
        .zip(new.bytes())
        .skip(length)
        .take_while(|(left, right)| left == right)
        .count();
    let kept = length + shared_digits;
    (kept < old.len() && kept < new.len()).then_some(kept)
}

/// Shows a line in a line diff, which ignores whitespace, whose only change
/// git sees is its carriage return or its indentation as a `~` row marking
/// it (`␍`, or the indentation gained or lost after what both keep), not as
/// an unchanged line; a row marking a relined end (`⏎`) gets these marks
/// too.
fn mark_whitespace<'a>(
    rows: Vec<Row<'a>>,
    old_text: &[&'a str],
    new_text: &[&'a str],
    lines: Option<&FileLines>,
    marked: impl Fn(usize) -> bool,
) -> Vec<Row<'a>> {
    let Some(lines) = lines else {
        return rows;
    };
    let return_piece = |old: usize, new: usize| lines.carriage_return(old, new);
    rows.into_iter()
        .map(|row| match row {
            Row::Replaced {
                ref pieces,
                old,
                new,
                ..
            } if matches!(pieces[..], [Piece::Added("⏎") | Piece::Removed("⏎")]) => {
                let end = return_piece(old, new)
                    .into_iter()
                    .chain(pieces.clone())
                    .collect();
                whitespace_row(old_text, new_text, old, new, end).unwrap_or(row)
            }
            Row::Context {
                old,
                new,
                ref hidden,
                ..
            } if hidden.is_empty() && marked(new) && lines.is_changed(Some(old), Some(new)) => {
                let end = return_piece(old, new).into_iter().collect();
                whitespace_row(old_text, new_text, old, new, end).unwrap_or(row)
            }
            row => row,
        })
        .collect()
}

/// The `~` row of the whitespace gained or lost at the end of a line, and of
/// its carriage return; `None` for neither.
fn line_end_row<'a>(
    old_line: &'a str,
    new_line: &'a str,
    old: usize,
    new: usize,
    carriage_return: Option<Piece<'a>>,
) -> Option<Row<'a>> {
    let (old_end, new_end) = (
        old_line.get(old_line.trim_end().len()..)?,
        new_line.get(new_line.trim_end().len()..)?,
    );
    let mut pieces: Vec<Piece> = if old_end == new_end {
        Vec::new()
    } else {
        [Piece::Removed(old_end), Piece::Added(new_end)]
            .into_iter()
            .filter(|piece| !matches!(piece, Piece::Removed("") | Piece::Added("")))
            .collect()
    };
    pieces.extend(carriage_return);
    (!pieces.is_empty()).then_some(Row::Replaced {
        before: new_line.trim_end(),
        pieces,
        old,
        new,
        hidden: Vec::new(),
    })
}

/// The `~` row of a line whose only change is its indentation or what `end`
/// marks after its text (its carriage return or line break); `None` for
/// another change or none.
fn whitespace_row<'a>(
    old_text: &[&'a str],
    new_text: &[&'a str],
    old: usize,
    new: usize,
    end: Vec<Piece<'a>>,
) -> Option<Row<'a>> {
    let old_line = *old_text.get(old.checked_sub(1)?)?;
    let new_line = *new_text.get(new.checked_sub(1)?)?;
    let reindented = old_line != new_line && old_line.trim_start() == new_line.trim_start();
    if !reindented {
        return (!end.is_empty()).then_some(Row::Replaced {
            before: new_line,
            pieces: end,
            old,
            new,
            hidden: Vec::new(),
        });
    }
    let indentation = |line: &str| line.len() - line.trim_start().len();
    let (old_indentation, new_indentation) = (indentation(old_line), indentation(new_line));
    let mut shared =
        shared_prefix_length(old_line, new_line).min(old_indentation.min(new_indentation));
    while !new_line.is_char_boundary(shared) {
        shared -= 1;
    }
    let mut pieces = vec![
        Piece::Removed(old_line.get(shared..old_indentation)?),
        Piece::Added(new_line.get(shared..new_indentation)?),
        Piece::Unchanged(new_line.get(new_indentation..)?),
    ];
    pieces.extend(end);
    pieces.retain(|piece| match piece {
        Piece::Unchanged(text) | Piece::Removed(text) | Piece::Added(text) => !text.is_empty(),
    });
    Some(Row::Replaced {
        before: new_line.get(..shared)?,
        pieces,
        old,
        new,
        hidden: Vec::new(),
    })
}

/// The last line that gained or lost its line break as one row marking the
/// break (`⏎`), instead of a removed and an added copy of itself or (in a line
/// diff, which ignores line breaks) an unchanged line.
fn mark_relined_end(mut rows: Vec<Row<'_>>, relined: Option<RelinedEnd>) -> Vec<Row<'_>> {
    let Some(RelinedEnd {
        old: old_line,
        new: new_line,
        gained,
    }) = relined
    else {
        return rows;
    };
    let relined = |text| Row::Replaced {
        before: text,
        pieces: vec![if gained {
            Piece::Added("⏎")
        } else {
            Piece::Removed("⏎")
        }],
        old: old_line,
        new: new_line,
        hidden: Vec::new(),
    };
    for row in &mut rows {
        match row {
            Row::Replaced {
                pieces,
                new,
                hidden,
                ..
            } if *new == new_line && hidden.contains(&old_line) => {
                pieces.push(if gained {
                    Piece::Added("⏎")
                } else {
                    Piece::Removed("⏎")
                });
                return rows;
            }
            Row::Context { text, old, new, .. } if (*old, *new) == (old_line, new_line) => {
                *row = relined(*text);
                return rows;
            }
            _ => {}
        }
    }
    let removed = rows.iter().position(|row| {
        matches!(row, Row::Changed { change: Change::Removed, old: Some(old), .. } if *old == old_line)
    });
    let added = rows.iter().position(|row| {
        matches!(row, Row::Changed { change: Change::Added, new: Some(new), .. } if *new == new_line)
    });
    if let (Some(removed), Some(added)) = (removed, added)
        && let (Some(Row::Changed { text: old_text, .. }), Some(Row::Changed { text, .. })) =
            (rows.get(removed), rows.get(added))
        && old_text == text
    {
        let row = relined(*text);
        if let Some(slot) = rows.get_mut(removed) {
            *slot = row;
        }
        rows.remove(added);
    }
    rows
}

/// The two lines as one sequence of unchanged text and the spans each side
/// has in place, removed before added where both start at the same place.
/// `None` when the text outside the spans differs other than in whitespace.
///
/// Whitespace is not a token: whitespace one side has against one of its
/// spans is part of that change (`[-(_, -]pixels`); any other difference in
/// whitespace is formatting, shown as the new line has it, unmarked.
fn interleaved<'a>(
    old_text: &'a str,
    new_text: &'a str,
    old_spans: &[Range<usize>],
    new_spans: &[Range<usize>],
) -> Option<Vec<Piece<'a>>> {
    #[derive(Clone, Copy, PartialEq)]
    enum Kind {
        /// In the old line.
        Unchanged,
        Removed,
        Added,
        /// Whitespace in the new line only, as formatting.
        Spacing,
    }
    let mut ranges: Vec<(Kind, Range<usize>)> = Vec::new();
    let mut push = |kind, range: Range<usize>| match ranges.last_mut() {
        Some((last, last_range)) if *last == kind && last_range.end == range.start => {
            last_range.end = range.end;
        }
        _ => ranges.push((kind, range)),
    };
    // Whether the whitespace at `cursor` belongs to the side's change: it
    // follows the side's last span or runs up to its next one.
    let against_span =
        |text: &str, cursor: usize, last_end: Option<usize>, next: Option<&&Range<usize>>| {
            last_end == Some(cursor)
                || next.is_some_and(|span| {
                    text.get(cursor..span.start)
                        .is_some_and(|gap| gap.chars().all(char::is_whitespace))
                })
        };
    let (mut old_spans, mut new_spans) = (old_spans.iter().peekable(), new_spans.iter().peekable());
    let (mut old_cursor, mut new_cursor) = (0, 0);
    let (mut removed_end, mut added_end) = (None, None);
    loop {
        if let Some(span) = old_spans.next_if(|span| span.start == old_cursor) {
            push(Kind::Removed, span.clone());
            old_cursor = span.end;
            removed_end = Some(old_cursor);
            continue;
        }
        if let Some(span) = new_spans.next_if(|span| span.start == new_cursor) {
            push(Kind::Added, span.clone());
            new_cursor = span.end;
            added_end = Some(new_cursor);
            continue;
        }
        let old_character = old_text.get(old_cursor..)?.chars().next();
        let new_character = new_text.get(new_cursor..)?.chars().next();
        match (old_character, new_character) {
            (None, None) if old_spans.peek().is_none() && new_spans.peek().is_none() => break,
            (Some(old_character), Some(new_character)) if old_character == new_character => {
                let end = old_cursor + old_character.len_utf8();
                push(Kind::Unchanged, old_cursor..end);
                old_cursor = end;
                new_cursor += new_character.len_utf8();
            }
            (Some(old_character), _) if old_character.is_whitespace() => {
                let end = old_cursor + old_character.len_utf8();
                if against_span(old_text, old_cursor, removed_end, old_spans.peek()) {
                    push(Kind::Removed, old_cursor..end);
                    removed_end = Some(end);
                }
                old_cursor = end;
            }
            (_, Some(new_character)) if new_character.is_whitespace() => {
                let end = new_cursor + new_character.len_utf8();
                if against_span(new_text, new_cursor, added_end, new_spans.peek()) {
                    push(Kind::Added, new_cursor..end);
                    added_end = Some(end);
                } else {
                    push(Kind::Spacing, new_cursor..end);
                }
                new_cursor = end;
            }
            _ => return None,
        }
    }
    ranges
        .into_iter()
        .map(|(kind, range)| {
            Some(match kind {
                Kind::Unchanged => Piece::Unchanged(old_text.get(range)?),
                Kind::Removed => Piece::Removed(old_text.get(range)?),
                Kind::Added => Piece::Added(new_text.get(range)?),
                Kind::Spacing => Piece::Unchanged(new_text.get(range)?),
            })
        })
        .collect()
}

fn unit_contains(unit: &ChangeUnit, old: Option<usize>, new: Option<usize>) -> bool {
    let has = |lines: Option<LineRange>, line: Option<usize>| {
        lines
            .zip(line)
            .is_some_and(|(lines, line)| contains_line(&[lines.inclusive()], line))
    };
    has(unit.old_lines, old) || has(unit.new_lines, new)
}

/// Each of `members` (on `side`) as (its first line, label): its name and
/// where it went (`area, moved to Circle`) or came from.
fn member_labels(
    members: &[NestedMember],
    entities: &[EntityChange],
    side: Side,
) -> Vec<(usize, String)> {
    let labels: Vec<(usize, String, Option<usize>)> = members
        .iter()
        .map(|member| {
            let change = entities.iter().find(|entity| {
                let (id, span) = match side {
                    Side::Added => (&entity.id, entity.new_span.as_ref()),
                    Side::Removed => (
                        entity.old_id.as_ref().unwrap_or(&entity.id),
                        entity.old_span.as_ref(),
                    ),
                };
                *id == member.id && span.is_some_and(|span| span.start_line == member.start_line)
            });
            let name = &member.name;
            // The line on the other side, where it went or came from.
            let other_line = change
                .and_then(|change| match side {
                    Side::Added => change.old_span.as_ref(),
                    Side::Removed => change.new_span.as_ref(),
                })
                .map(|span| span.start_line);
            let label = match change {
                None => format!("{name}, unchanged"),
                Some(change) => {
                    let (other, direction) = match side {
                        Side::Added => (
                            change.old_breadcrumb.as_ref().unwrap_or(&change.breadcrumb),
                            "from",
                        ),
                        Side::Removed => (&change.breadcrumb, "to"),
                    };
                    // Past the path; the name only when it differs.
                    let shown = other.len().saturating_sub(usize::from(!change.renamed));
                    let place = other.get(1..shown).unwrap_or_default().join(" › ");
                    if !change.moved {
                        name.clone()
                    } else if place.is_empty() {
                        format!("{name}, moved {direction} the top level")
                    } else {
                        format!("{name}, moved {direction} {place}")
                    }
                }
            };
            (member.start_line, label, other_line)
        })
        .collect();
    // Twins that went to one place say which is which.
    labels
        .iter()
        .map(|(start_line, label, other_line)| {
            let twins = labels.iter().filter(|(_, other, _)| other == label).count();
            match other_line {
                Some(line) if twins > 1 => (*start_line, format!("{label} L{line}")),
                _ => (*start_line, label.clone()),
            }
        })
        .collect()
}

/// The scope of each hunk of a line diff that starts inside one, by the
/// index of the hunk's first row: the lines above its first changed line
/// that open the blocks it is in, outermost first. Lines the hunk shows are
/// left out.
fn hunk_scopes(rows: &[Row], old: &[&str], new: &[&str]) -> HunkBlocks {
    let mut scopes = FastMap::default();
    let mut start = 0;
    for hunk in rows.split(|row| matches!(row, Row::Elided(_))) {
        let hunk_start = start;
        start += hunk.len() + 1;
        let Some(changed) = hunk
            .iter()
            .filter(|row| matches!(row, Row::Changed { .. } | Row::Replaced { .. }))
            .find_map(Row::lines)
        else {
            continue;
        };
        // A removed line's scope is on the old side.
        let on_new = changed.1.is_some();
        let side = |(old, new): (Option<usize>, Option<usize>)| if on_new { new } else { old };
        let (Some(changed), Some(shown)) = (
            side(changed),
            hunk.iter().filter_map(Row::lines).find_map(side),
        ) else {
            continue;
        };
        let lines = if on_new { new } else { old };
        let scope: Vec<&str> = scope_of(lines, changed.saturating_sub(1))
            .into_iter()
            .filter(|&(line, _)| line + 1 < shown)
            .map(|(_, crumb)| crumb)
            .collect();
        if !scope.is_empty() {
            scopes.insert(hunk_start, (scope.join(" › "), None));
        }
    }
    scopes
}

/// The lines above `line` (0-based) that open the blocks it is in,
/// outermost first: each one less indented than every line between it and
/// `line`, that ends in an opener. A less indented line that opens nothing
/// is a scope that cannot be named, so the chain ends below it.
fn scope_of<'a>(lines: &[&'a str], line: usize) -> Vec<(usize, &'a str)> {
    let indent = |text: &str| text.len() - text.trim_start().len();
    // A blank line has no indentation of its own: it is in the block of the
    // line below it.
    let mut current = lines
        .get(line..)
        .unwrap_or_default()
        .iter()
        .find(|text| !text.trim().is_empty())
        .map_or(0, |text| indent(text));
    let mut scope = Vec::new();
    for (index, text) in lines
        .get(..line)
        .unwrap_or_default()
        .iter()
        .enumerate()
        .rev()
    {
        if current == 0 {
            break;
        }
        let trimmed = text.trim();
        if trimmed.is_empty()
            || ["//", "#", "/*", "*", "--", ";"]
                .iter()
                .any(|comment| trimmed.starts_with(comment))
            || indent(text) >= current
        {
            continue;
        }
        let Some(opened) = trimmed.strip_suffix(['{', '[', '(', ':']) else {
            break;
        };
        current = indent(text);
        let crumb = opened
            .trim_end()
            .trim_end_matches(['=', ':'])
            .trim_start_matches(['}', ')', ']'])
            .trim();
        if !crumb.is_empty() {
            scope.push((index, crumb));
        }
    }
    scope.reverse();
    scope
}

/// A data file's line diff with each hunk cut to the block it is in, and
/// those blocks by the index of the hunk's first row, with the new lines it
/// shows: a syntax error leaves no entities to head the hunks
/// (`json_syntax_error`). A hunk starts at the line that opens its
/// innermost block around all its changes, and leaves out less indented lines past its last change.
fn enclose_in_blocks<'a>(
    rows: Vec<Row<'a>>,
    old: &[&str],
    new: &[&str],
) -> (Vec<Row<'a>>, HunkBlocks) {
    let indent = |text: &str| text.len() - text.trim_start().len();
    let mut enclosed: Vec<Row> = Vec::with_capacity(rows.len());
    let mut blocks = FastMap::default();
    let mut rows = rows.into_iter().peekable();
    // Lines cut from the hunk above a `⋯` row, which it counts.
    let mut cut = 0;
    while let Some(row) = rows.next() {
        if let Row::Elided(count) = row {
            enclosed.push(Row::Elided(count + std::mem::take(&mut cut)));
            continue;
        }
        let mut hunk = vec![row];
        while let Some(row) = rows.next_if(|row| !matches!(row, Row::Elided(_))) {
            hunk.push(row);
        }
        let first_change = hunk.iter().find(|row| row.is_change()).and_then(Row::lines);
        // A removed line's block is on the old side.
        let on_new = first_change.is_some_and(|(_, new)| new.is_some());
        let lines = if on_new { new } else { old };
        let line_of = |row: &Row| {
            let (old, new) = row.lines()?;
            if on_new { new } else { old }
        };
        // The block that holds every change.
        let scope = hunk
            .iter()
            .filter(|row| row.is_change())
            .filter_map(line_of)
            .map(|line| scope_of(lines, line.saturating_sub(1)))
            .reduce(|mut shared, scope| {
                let common = shared
                    .iter()
                    .zip(&scope)
                    .take_while(|(shared, other)| shared == other)
                    .count();
                shared.truncate(common);
                shared
            })
            .unwrap_or_default();
        if let Some(&(opener, _)) = scope.last() {
            let start = hunk
                .iter()
                .position(|row| line_of(row) == Some(opener + 1))
                .unwrap_or_default();
            hunk.drain(..start);
            if let Some(Row::Elided(count)) = enclosed.last_mut() {
                *count += start;
            }
            let opener_indent = lines.get(opener).map_or(0, |text| indent(text));
            let last_change = hunk.iter().rposition(Row::is_change).unwrap_or_default();
            let end = hunk
                .iter()
                .enumerate()
                .skip(last_change + 1)
                .find(|(_, row)| {
                    line_of(row)
                        .and_then(|line| text_line(lines, line))
                        .is_some_and(|text| !text.trim().is_empty() && indent(text) < opener_indent)
                })
                .map_or(hunk.len(), |(index, _)| index);
            cut = hunk.len() - end;
            hunk.truncate(end);
            let names: Vec<&str> = scope
                .iter()
                .map(|(_, crumb)| crumb.trim_matches('"'))
                .collect();
            let shown = || hunk.iter().filter_map(|row| row.lines()?.1);
            let span = shown().min().zip(shown().max());
            blocks.insert(
                enclosed.len(),
                (names.join(" › "), span.map(|(first, last)| first..=last)),
            );
        }
        enclosed.append(&mut hunk);
    }
    (enclosed, blocks)
}

fn contains_line(ranges: &[RangeInclusive<usize>], line: usize) -> bool {
    let after = ranges.partition_point(|range| *range.end() < line);
    ranges
        .get(after)
        .is_some_and(|range| *range.start() <= line)
}

fn flush_hidden<'a>(windowed: &mut Vec<Row<'a>>, hidden: &mut Vec<Row<'a>>, nested: &mut bool) {
    let run = std::mem::take(hidden);
    // A line of another entity is never shown, even alone.
    let nested = std::mem::take(nested);
    if matches!(run.as_slice(), [Row::Context { .. }]) && !nested {
        windowed.extend(run);
    } else if !run.is_empty() {
        windowed.push(Row::Elided(run.len()));
    }
}

/// Replaces runs of unchanged rows farther than `context` from a change by
/// an `Elided` row, and the unchanged lines of other entities (`nested`) too.
/// A run of one line is shown rather than elided. The lines of a changed
/// entity inside (`changed_inside`, its lines and the row naming it) are
/// that row instead, so that no elision calls them unchanged.
/// `git_lines`: with records, git's changed lines; a context row git changes
/// (a reindented line) is staged by its unit, so it is never folded.
fn window<'a>(
    rows: Vec<Row<'a>>,
    context: usize,
    (old_nested, nested): (&[RangeInclusive<usize>], &[RangeInclusive<usize>]),
    changed_inside: &'a [Inside],
    git_lines: Option<&FileLines>,
) -> Vec<Row<'a>> {
    // Lines changed inside another entity are shown with that entity; one
    // shown in a block of its own is a row naming it, once.
    let mut rows_outside = Vec::with_capacity(rows.len());
    let mut named = None;
    for row in rows {
        let (old_line, new_line) = row.lines().unwrap_or_default();
        let inside = changed_inside.iter().position(|inside| {
            let line = match inside.side {
                Side::Added => new_line,
                Side::Removed => old_line,
            };
            line.is_some_and(|line| inside.lines.contains(&line))
        });
        if let Some(index) = inside {
            if named != Some(index)
                && let Some(inside) = changed_inside.get(index)
            {
                rows_outside.push(inside.row());
            }
            named = Some(index);
            continue;
        }
        let keep = match &row {
            Row::Changed {
                change: Change::Removed,
                old: Some(line),
                ..
            } => !contains_line(old_nested, *line),
            Row::Changed {
                change: Change::Added,
                new: Some(line),
                ..
            } => !contains_line(nested, *line),
            _ => true,
        };
        if keep {
            if !matches!(
                row,
                Row::Changed {
                    change: Change::Removed,
                    ..
                }
            ) {
                named = None;
            }
            rows_outside.push(row);
        }
    }
    let rows = rows_outside;
    let is_nested: Vec<bool> = rows
        .iter()
        .map(|row| {
            !row.is_change()
                && matches!(row, Row::Context { new, .. } if contains_line(nested, *new))
        })
        .collect();
    let changed: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.is_change())
        .map(|(index, _)| index)
        .collect();
    let near_change = |index: usize| {
        let after = changed.partition_point(|&position| position < index);
        changed
            .get(after)
            .is_some_and(|&position| position - index <= context)
            || after
                .checked_sub(1)
                .and_then(|before| changed.get(before))
                .is_some_and(|&position| index - position <= context)
    };
    let mut elided: Vec<bool> = rows
        .iter()
        .zip(&is_nested)
        .enumerate()
        .map(|(index, (row, &in_other_entity))| {
            let staged = matches!(row, Row::Context { old, new, .. }
                if git_lines.is_some_and(|lines| lines.is_changed(Some(*old), Some(*new))));
            matches!(row, Row::Context { .. })
                && !row.is_change()
                && (in_other_entity || (!near_change(index) && !staged))
        })
        .collect();

    // A run of blank lines beside an elision, or partly in it, joins it
    // instead of standing alone.
    let blank = |row: &Row| matches!(row, Row::Context { text, .. } if text.trim().is_empty());
    let mut start = 0;
    while start < rows.len() {
        let length = rows.iter().skip(start).take_while(|row| blank(row)).count();
        if length == 0 {
            start += 1;
            continue;
        }
        let end = start + length;
        let is_elided = |index: usize| elided.get(index) == Some(&true);
        if (start..end).any(is_elided)
            || start.checked_sub(1).is_some_and(is_elided)
            || is_elided(end)
        {
            elided
                .iter_mut()
                .skip(start)
                .take(length)
                .for_each(|flag| *flag = true);
        }
        start = end;
    }

    let mut windowed = Vec::new();
    let mut hidden = Vec::new();
    let mut hidden_nested = false;
    for ((row, elide), nested) in rows.into_iter().zip(elided).zip(is_nested) {
        if elide {
            hidden_nested |= nested;
            hidden.push(row);
        } else {
            flush_hidden(&mut windowed, &mut hidden, &mut hidden_nested);
            windowed.push(row);
        }
    }
    flush_hidden(&mut windowed, &mut hidden, &mut hidden_nested);
    windowed
}

/// Changed byte ranges of a pair of lines, by word.
fn word_spans(old: &str, new: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    let (old_words, new_words) = (words(old), words(new));
    let (mut old_spans, mut new_spans) = (Vec::new(), Vec::new());
    for operation in patience(&slices(old, &old_words), &slices(new, &new_words)) {
        if operation.tag() == DiffTag::Equal {
            continue;
        }
        push_merged(&mut old_spans, bounds(&old_words, operation.old_range()));
        push_merged(&mut new_spans, bounds(&new_words, operation.new_range()));
    }
    (old_spans, new_spans)
}

fn slices<'a>(line: &'a str, ranges: &[Range<usize>]) -> Vec<&'a str> {
    ranges
        .iter()
        .map(|range| line.get(range.clone()).unwrap_or_default())
        .collect()
}

fn bounds(words: &[Range<usize>], indices: Range<usize>) -> Option<Range<usize>> {
    if indices.is_empty() {
        return None;
    }
    let first = words.get(indices.start)?;
    let last = words.get(indices.end - 1)?;
    Some(first.start..last.end)
}

fn push_merged(spans: &mut Vec<Range<usize>>, range: Option<Range<usize>>) {
    let Some(range) = range else {
        return;
    };
    match spans.last_mut() {
        Some(last) if last.end >= range.start => last.end = range.end,
        _ => spans.push(range),
    }
}

/// Runs of word characters and of whitespace; any other character alone.
fn words(text: &str) -> Vec<Range<usize>> {
    #[derive(Clone, Copy, PartialEq)]
    enum Class {
        Word,
        Space,
        Punctuation,
    }
    let mut words: Vec<Range<usize>> = Vec::new();
    let mut previous = None;
    for (start, character) in text.char_indices() {
        let class = if character.is_alphanumeric() || character == '_' {
            Class::Word
        } else if character.is_whitespace() {
            Class::Space
        } else {
            Class::Punctuation
        };
        let end = start + character.len_utf8();
        match words.last_mut() {
            Some(last) if previous == Some(class) && class != Class::Punctuation => last.end = end,
            _ => words.push(start..end),
        }
        previous = Some(class);
    }
    words
}

/// Changed byte ranges per line of an entity, from token ranges.
fn line_spans(
    ranges: &[TokenRange],
    span: Option<&Span>,
    lines: &[&str],
) -> Vec<Vec<Range<usize>>> {
    let mut spans = vec![Vec::new(); lines.len()];
    let Some(span) = span else {
        return spans;
    };
    for range in ranges {
        for line in range.start_line.max(span.start_line)..=range.end_line {
            let index = line - span.start_line;
            let text = lines.get(index).copied().unwrap_or_default();
            let length = text.len();
            // A range spanning lines takes the whitespace between its
            // tokens, but a line's indentation is no part of its change.
            let start = if line == range.start_line {
                range.start_column
            } else {
                length - text.trim_start().len()
            };
            let end = if line == range.end_line {
                range.end_column
            } else {
                length
            };
            if let Some(slot) = spans.get_mut(index) {
                slot.push(start.min(end)..end);
            }
        }
    }
    spans
}

fn span_lines<'a, 'b>(lines: &'b [&'a str], span: Option<&Span>) -> &'b [&'a str] {
    range_lines(
        lines,
        span.map(|span| span.start_line..=span.end_line).as_ref(),
    )
}

/// The text of the 1-based `range` of `lines`.
fn range_lines<'a, 'b>(
    lines: &'b [&'a str],
    range: Option<&RangeInclusive<usize>>,
) -> &'b [&'a str] {
    let Some(range) = range else {
        return &[];
    };
    let rest = lines
        .get(range.start().saturating_sub(1)..)
        .unwrap_or_default();
    let count = (range.end() + 1).saturating_sub(*range.start());
    rest.get(..count).unwrap_or(rest)
}

fn span_label(lines: &RangeInclusive<usize>) -> String {
    if lines.start() == lines.end() {
        format!("L{}", lines.start())
    } else {
        format!("L{}–{}", lines.start(), lines.end())
    }
}

fn symbol(change: ChangeKind, icons: Icons) -> char {
    // Octicons where a `diff-*` icon exists; none says "moved".
    let (plain, nerd) = match change {
        ChangeKind::Added => ('+', '\u{f457}'),
        ChangeKind::Deleted => ('−', '\u{f458}'),
        ChangeKind::Modified => ('*', '\u{f459}'),
        ChangeKind::Renamed => ('→', '\u{f45a}'),
        ChangeKind::Moved => ('↕', '\u{f443}'),
        ChangeKind::FormattingOnly => ('≡', '\u{f474}'),
    };
    match icons {
        Icons::Plain => plain,
        Icons::Nerd => nerd,
    }
}

fn language_label(name: &str) -> &str {
    languages::by_name(name).map_or(name, |language| language.label())
}

/// How a row that names a child says it changed: `added`, `deleted`, or
/// `changed` for the rest, whose own headers say how.
fn change_word(change: ChangeKind) -> &'static str {
    match change {
        ChangeKind::Added => "added",
        ChangeKind::Deleted => "deleted",
        _ => "changed",
    }
}

/// The spans of a file's changed entities on one side, to tell which span
/// holds another: encloses it without being the same span.
struct Holders {
    /// `(start, end)` of each span, ascending.
    spans: Vec<(usize, usize)>,
    /// The soonest end of the spans from each one on.
    soonest_end: Vec<usize>,
}

impl Holders {
    fn new<'a>(spans: impl Iterator<Item = &'a Span>) -> Self {
        let mut spans: Vec<(usize, usize)> =
            spans.map(|span| (span.start_byte, span.end_byte)).collect();
        spans.sort_unstable();
        let mut soonest_end: Vec<usize> = spans
            .iter()
            .rev()
            .scan(usize::MAX, |soonest, &(_, end)| {
                *soonest = end.min(*soonest);
                Some(*soonest)
            })
            .collect();
        soonest_end.reverse();
        Self { spans, soonest_end }
    }

    /// Whether another span lies within `outer`: one that starts with it and
    /// ends sooner (the first such span ends soonest), or one that starts
    /// after it and ends by its end.
    fn holds(&self, outer: Option<&Span>) -> bool {
        #[cfg(test)]
        crate::work::did(crate::work::Work::HoldsChanges);
        let Some(&Span {
            start_byte: start,
            end_byte: end,
            ..
        }) = outer
        else {
            return false;
        };
        let starting_with = self.spans.partition_point(|&(other, _)| other < start);
        let starting_after = self.spans.partition_point(|&(other, _)| other <= start);
        self.spans
            .get(starting_with)
            .is_some_and(|&(other, other_end)| other == start && other_end < end)
            || self
                .soonest_end
                .get(starting_after)
                .is_some_and(|&soonest| soonest <= end)
    }
}

/// Whether the entity's kind is one of `LanguagePlugin::field_kinds`.
fn is_field_kind(entity: &EntityChange, language: Option<Language>) -> bool {
    language.is_some_and(|language| language.field_kinds().contains(&entity.kind.as_str()))
}

/// Whether the entity only moved among siblings whose order counts: the
/// entries of a list, a block that `LanguagePlugin::container_key` names (a
/// menu's buttons), or any of a language's where `siblings_override`.
fn moved_in_list(entity: &EntityChange, language: Option<Language>) -> bool {
    entity.change == ChangeKind::Moved
        && !entity.reparented
        && language.is_some_and(|language| {
            language.siblings_override()
                || language.container_key().is_some_and(|key| {
                    parent_id(entity).and_then(|parent| parent.rsplit("::").next()) == Some(key)
                })
        })
}

/// The id of the entity `entity`'s id is built on.
fn parent_id(entity: &EntityChange) -> Option<&str> {
    entity.id.rsplit_once("::").map(|(parent, _)| parent)
}

/// The breadcrumb of the entity's parent: an array item is an index on its
/// array's name (`include[1]`), not a name after it.
fn parent_breadcrumb(entity: &EntityChange) -> Vec<String> {
    let Some((name, parent)) = entity.breadcrumb.split_last() else {
        return Vec::new();
    };
    let array = (entity.kind == "item")
        .then(|| name.rsplit_once('[').map(|(array, _)| array))
        .flatten()
        .filter(|array| !array.is_empty());
    parent
        .iter()
        .cloned()
        .chain(array.map(str::to_owned))
        .collect()
}

/// The parents of changed fields (`LanguagePlugin::field_kinds`) with no
/// changed entity around them, two or more fields to a parent, to show the
/// fields in one block: unchanged, spanning the fields' new lines.
fn field_groups(
    entities: &[EntityChange],
    module: &str,
    is_field: impl Fn(&EntityChange) -> bool,
    start: impl Fn(&EntityChange) -> Option<usize>,
) -> Vec<EntityChange> {
    let mut groups: Vec<(&str, Vec<&EntityChange>)> = Vec::new();
    for entity in entities.iter().filter(|entity| is_field(entity)) {
        // The path and the parent's name at least.
        let Some(parent) = parent_id(entity).filter(|_| parent_breadcrumb(entity).len() > 1) else {
            continue;
        };
        let changed_around = entities.iter().any(|other| {
            other.id != module
                && entity
                    .id
                    .strip_prefix(other.id.as_str())
                    .is_some_and(|rest| rest.starts_with("::"))
        });
        if changed_around {
            continue;
        }
        match groups.iter_mut().find(|(id, _)| *id == parent) {
            Some((_, fields)) => fields.push(entity),
            None => groups.push((parent, vec![entity])),
        }
    }
    groups
        .into_iter()
        .filter(|(_, fields)| fields.len() > 1)
        .map(|(id, fields)| {
            let first = fields.iter().filter_map(|field| start(field)).min();
            let last = fields
                .iter()
                .filter_map(|field| {
                    field
                        .new_span
                        .as_ref()
                        .map(|span| span.end_line)
                        .or_else(|| start(field))
                })
                .max();
            let breadcrumb = fields
                .first()
                .map_or_else(Vec::new, |field| parent_breadcrumb(field));
            EntityChange {
                id: id.to_owned(),
                old_id: None,
                kind: String::new(),
                change: ChangeKind::Modified,
                renamed: false,
                moved: false,
                reparented: false,
                formatting_only: false,
                reordered: false,
                parse_error: false,
                breadcrumb,
                old_breadcrumb: None,
                old_span: None,
                new_span: first.zip(last).map(|(first, last)| Span {
                    start_line: first,
                    end_line: last.max(first),
                    start_byte: 0,
                    end_byte: 0,
                }),
                changed_tokens: ChangedTokens::default(),
                nested_lines: Vec::new(),
                old_nested_lines: Vec::new(),
                members: Vec::new(),
            }
        })
        .collect()
}

/// Children of an entity with blocks of their own, on one side, that changed
/// alike with no line between them: their lines, and the row naming them.
struct Inside {
    side: Side,
    lines: RangeInclusive<usize>,
    label: String,
    ids: Vec<String>,
}

impl Inside {
    fn row(&self) -> Row<'_> {
        Row::Member {
            label: &self.label,
            children: &self.ids,
        }
    }
}

/// The lines of the changed entities other than `entity` whose lines on a
/// side `contains` takes as its own, outermost only, in order, and the row
/// that names them there: new lines, or old lines (`Side::Removed`) for a
/// child deleted.
fn changed_inside(
    entity: &EntityChange,
    entities: &[EntityChange],
    contains: impl Fn(Side, &RangeInclusive<usize>) -> bool,
) -> Vec<Inside> {
    let mut rows = Vec::new();
    for side in [Side::Removed, Side::Added] {
        let span_of = |change: &EntityChange| match side {
            Side::Added => change.new_span.clone(),
            Side::Removed => change.new_span.is_none().then(|| change.old_span.clone())?,
        };
        let inside: Vec<(RangeInclusive<usize>, &EntityChange)> = entities
            .iter()
            .filter(|other| other.id != entity.id)
            .filter_map(|other| {
                let span = span_of(other)?;
                let lines = span.start_line..=span.end_line;
                contains(side, &lines).then_some((lines, other))
            })
            .collect();
        let mut outermost: Vec<&(RangeInclusive<usize>, &EntityChange)> = inside
            .iter()
            .filter(|(lines, _)| {
                !inside.iter().any(|(other, _)| {
                    other != lines && other.start() <= lines.start() && lines.end() <= other.end()
                })
            })
            .collect();
        outermost.sort_by_key(|(lines, _)| *lines.start());
        // Children with no line between them that changed alike share a row.
        let mut groups: Vec<(RangeInclusive<usize>, Vec<&EntityChange>, &str)> = Vec::new();
        for (lines, other) in outermost {
            let word = change_word(other.change);
            match groups.last_mut() {
                Some((group, members, group_word))
                    if group.end() + 1 == *lines.start() && *group_word == word =>
                {
                    *group = *group.start()..=*lines.end();
                    members.push(other);
                }
                _ => groups.push((lines.clone(), vec![other], word)),
            }
        }
        rows.extend(groups.into_iter().map(|(lines, members, word)| {
            let names: Vec<&str> = members
                .iter()
                .map(|member| member.breadcrumb.last().map_or("", String::as_str))
                .collect();
            Inside {
                side,
                lines,
                label: format!("{}, {word} below", names.join(", ")),
                ids: members.iter().map(|member| member.id.clone()).collect(),
            }
        }));
    }
    rows
}

/// `line` two columns further in (a nested block's, so its extent shows),
/// after the OSC records it starts with.
fn indented(line: &str) -> String {
    let mut at = 0;
    while let Some(rest) = line.get(at..)
        && rest.starts_with("\x1b]")
        && let Some(end) = rest.find('\x07')
    {
        at += end + 1;
    }
    let (records, shown) = line.split_at_checked(at).unwrap_or(("", line));
    format!("{records}  {shown}")
}

/// `row` as the terminal shows it, without colours or OSC records.
fn visible_text(row: &str) -> String {
    let mut text = String::new();
    let mut rest = row;
    while let Some(start) = rest.find('\x1b') {
        text.push_str(&rest[..start]);
        let tail = &rest[start + 1..];
        rest = match tail.strip_prefix(']') {
            Some(record) => record.find('\x07').map_or("", |end| &record[end + 1..]),
            None => tail
                .find(|character: char| character.is_ascii_alphabetic())
                .map_or("", |end| &tail[end + 1..]),
        };
    }
    text.push_str(rest);
    text
}

/// Whether a row of `body` up to the one after its `comment_lines` names
/// `name`, unless a `⋯` row hides the lines before it.
fn first_rows_name(body: &[String], comment_lines: usize, name: &str) -> bool {
    body.iter()
        .map(|row| visible_text(row))
        .take(comment_lines + 1)
        .take_while(|text| !text.trim_start().starts_with('⋯'))
        .any(|text| !completeness::occurrences(text.as_bytes(), name).is_empty())
}

/// How many lines at the start of the entity's span (old for a deleted one)
/// are the comments above it.
fn leading_comment_lines(
    entity: &EntityChange,
    old_lines: &[&str],
    new_lines: &[&str],
    comments: languages::Comments,
) -> usize {
    let (lines, span) = match entity.change {
        ChangeKind::Deleted => (old_lines, entity.old_span.as_ref()),
        _ => (new_lines, entity.new_span.as_ref()),
    };
    let mut in_block = false;
    span_lines(lines, span)
        .iter()
        .take_while(|line| {
            let text = line.trim();
            let opens_block = comments.opens_block(text);
            let comment = in_block || opens_block || text.starts_with(comments.line);
            if in_block || opens_block {
                in_block = !comments.closes_block(text);
            }
            comment
        })
        .count()
}

/// `Cart › removeItem<arrow>deleteItem`: the breadcrumb without the path. An
/// entity moved to another parent names both chains, `a › x<arrow>b › x`.
fn chain(entity: &EntityChange, arrow: &str) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A single span, which clippy reads as a mistyped range in a literal.
    fn one(span: Range<usize>) -> Vec<Range<usize>> {
        vec![span]
    }

    #[test]
    fn a_span_before_a_closer_takes_the_space_it_leaves() {
        let text = "f('a' as any, b)";
        assert_eq!(
            with_dangling_space(text, one(6..12), "f('a', b)"),
            one(5..12)
        );
        let kept = "f(a, b )";
        assert_eq!(with_dangling_space("f(a, b c)", one(7..8), kept), one(7..8));
    }

    #[test]
    fn widened_spans_do_not_overlap() {
        assert_eq!(
            with_dangling_space("x = a b;", vec![4..6, 6..7], "x = ;"),
            [4..6, 6..7]
        );
    }

    #[test]
    fn a_trailing_separator_joins_the_span_only_where_the_other_line_lacks_it() {
        let other = "context: new A({";
        assert_eq!(
            with_trailing_separators("context: value,", &one(9..14), other),
            one(9..15)
        );
        assert_eq!(
            with_trailing_separators("key: d,", &one(5..6), "key: a.b(c),"),
            one(5..6)
        );
        assert_eq!(
            with_trailing_separators("\"v\" ,", &one(1..2), "\"w\""),
            [1..2, 4..5]
        );
        assert_eq!(with_trailing_separators("a,,", &one(0..2), "b"), one(0..3));
        assert_eq!(
            with_trailing_separators("a,  ", &one(2..4), "b"),
            [1..2, 2..4]
        );
        assert_eq!(
            with_trailing_separators("foo(a);,", &one(4..5), "foo(b);"),
            [4..5, 7..8]
        );
    }

    #[test]
    fn loose_spaces_are_dropped() {
        assert_eq!(without_loose_space("f('a' , b )"), "f('a', b)");
        assert_eq!(without_loose_space("a b"), "a b");
        assert_eq!(without_loose_space("f(a)  {"), "f(a) {");
    }

    #[test]
    fn a_blank_changed_line_takes_the_scope_of_the_line_below() {
        let lines = ["menu {", "    quit {", "", "        key: 1;", "    }", "}"];
        assert_eq!(scope_of(&lines, 2), [(0, "menu"), (1, "quit")]);
    }

    #[test]
    fn a_scope_that_cannot_be_named_ends_the_chain() {
        let lines = [
            "menu {",
            "    main { // primary",
            "        items {",
            "            x: 1;",
        ];
        assert_eq!(scope_of(&lines, 3), [(2, "items")]);
    }

    #[test]
    fn a_crumb_drops_the_assignment_or_key_marker_before_its_opener() {
        let lines = ["const config = {", "    \"items\": [", "        1,"];
        assert_eq!(scope_of(&lines, 2), [(0, "const config"), (1, "\"items\"")]);
    }

    fn changed(change: Change, text: &str, span: Option<Range<usize>>) -> Row<'_> {
        let (old, new) = match change.side() {
            Side::Removed => (Some(1), None),
            Side::Added => (None, Some(1)),
        };
        Row::Changed {
            change,
            text,
            spans: span.into_iter().collect(),
            old,
            new,
        }
    }

    fn texts<'a>(rows: &[Row<'a>]) -> Vec<&'a str> {
        rows.iter()
            .filter_map(|row| match row {
                Row::Context { text, .. }
                | Row::Changed { text, .. }
                | Row::Replaced { before: text, .. } => Some(*text),
                Row::Elided(_) | Row::Member { .. } => None,
            })
            .collect()
    }

    fn on_line(change: Change, text: &str, line: usize) -> Row<'_> {
        let (old, new) = match change.side() {
            Side::Removed => (Some(line), None),
            Side::Added => (None, Some(line)),
        };
        Row::Changed {
            change,
            text,
            spans: Vec::new(),
            old,
            new,
        }
    }

    fn signs(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|row| match row {
                Row::Changed { change, text, .. } => {
                    let sign = if change.side() == Side::Removed {
                        '-'
                    } else {
                        '+'
                    };
                    format!("{sign}{text}")
                }
                Row::Context { text, .. } => format!(" {text}"),
                _ => String::new(),
            })
            .collect()
    }

    #[test]
    fn the_line_after_a_deletion_is_the_old_line_after_it() {
        let lines = FileLines::new("A\nB\nC\n", "A\nC\n", None, &[]);
        assert_eq!((lines.old_of(1), lines.old_of(2)), (Some(1), Some(3)));
    }

    #[test]
    fn a_line_git_keeps_is_context_where_git_has_it() {
        let lines = FileLines::new("A\nB\n", "X\nA\n", None, &[]);
        let rows = vec![
            on_line(Change::Removed, "A", 1),
            on_line(Change::Removed, "B", 2),
            on_line(Change::Added, "X", 1),
            on_line(Change::Added, "A", 2),
        ];
        assert_eq!(
            signs(&unchanged_by_git(rows, &lines, &[])),
            ["+X", " A", "-B"]
        );
    }

    #[test]
    fn a_line_git_keeps_stays_moved_past_a_kept_line() {
        let lines = FileLines::new("R\nF\nA\n", "R\nA\nF\n", None, &[]);
        assert_eq!(lines.old_of(2), Some(3), "git keeps A");
        let rows = vec![
            on_line(Change::Added, "A", 2),
            Row::context("F", 2, 3),
            on_line(Change::Removed, "A", 3),
        ];
        assert_eq!(
            signs(&unchanged_by_git(rows, &lines, &[(2, 3)])),
            ["+A", " F", "-A"]
        );
    }

    #[test]
    fn a_line_git_keeps_is_context_with_its_added_copy_first() {
        let lines = FileLines::new("A\nB\n", "A\nC\n", None, &[]);
        let rows = vec![
            on_line(Change::Added, "A", 1),
            on_line(Change::Removed, "A", 1),
            on_line(Change::Removed, "B", 2),
            on_line(Change::Added, "C", 2),
        ];
        assert_eq!(
            signs(&unchanged_by_git(rows, &lines, &[])),
            [" A", "-B", "+C"]
        );
    }

    #[test]
    fn removed_rows_among_added_ones_stay_in_their_run() {
        let lines = FileLines::new("x\nA\nB\ny\n", "x\nC\nD\nE\ny\n", None, &[]);
        let rows = [
            on_line(Change::Removed, "A", 2),
            on_line(Change::Added, "C", 2),
            on_line(Change::Added, "D", 3),
            on_line(Change::Removed, "B", 3),
            on_line(Change::Added, "E", 4),
        ];
        let parts = row_parts(&rows, &[false; 5], &[None; 5], Some(&lines));
        assert_eq!(parts.len(), 1);
    }

    #[test]
    fn context_alone_joins_the_run_below_it() {
        let lines = FileLines::new("a\nb\nc\nd\n", "a\nb\nc\nD\n", None, &[]);
        let rows = [
            Row::context("a", 1, 1),
            on_line(Change::Removed, "d", 4),
            on_line(Change::Added, "D", 4),
        ];
        let parts = row_parts(&rows, &[false; 3], &[None; 3], Some(&lines));
        assert_eq!(parts, vec![Range { start: 0, end: 3 }]);
    }

    #[test]
    fn a_lone_line_beside_its_old_place_moved_unless_reindented() {
        let rows = [
            on_line(Change::Removed, "import a;", 1),
            on_line(Change::Added, "", 1),
            on_line(Change::Added, "import a;", 2),
        ];
        assert_eq!(moved_rows(&rows), [true, false, true]);
        let rows = [
            on_line(Change::Removed, "    x();", 1),
            on_line(Change::Added, "  x();", 1),
        ];
        assert_eq!(moved_rows(&rows), [false, false]);
    }

    #[test]
    fn a_deep_block_loses_the_indentation_its_rows_share() {
        let indent = " ".repeat(20);
        let (open, field) = (format!("{indent}Books {{"), format!("{indent}    gap: 4;"));
        let mut rows = vec![
            Row::context(&open, 1, 1),
            changed(Change::Added, &field, Some(24 + 5..24 + 6)),
        ];
        dedent_deep_rows(&mut rows, None);
        assert_eq!(texts(&rows), ["Books {", "    gap: 4;"]);
        assert_eq!(spans_of(rows.get(1)), vec![Range { start: 9, end: 10 }]);
    }

    #[test]
    fn a_shallow_block_keeps_its_indentation() {
        let mut rows = vec![changed(Change::Added, "        gap: 4;", None)];
        dedent_deep_rows(&mut rows, None);
        assert_eq!(texts(&rows), ["        gap: 4;"]);
    }

    #[test]
    fn a_line_whose_first_token_changed_counts_towards_the_shared_indentation() {
        let indent = " ".repeat(20);
        let (key, field) = (format!("{indent}    "), format!("{indent}gap: 4;"));
        let mut rows = vec![
            Row::context(&field, 1, 1),
            Row::Replaced {
                before: &key,
                pieces: vec![
                    Piece::Removed("type"),
                    Piece::Added("kind"),
                    Piece::Unchanged(": 1;"),
                ],
                old: 2,
                new: 2,
                hidden: Vec::new(),
            },
        ];
        dedent_deep_rows(&mut rows, None);
        assert_eq!(texts(&rows), ["gap: 4;", "    "]);
    }

    #[test]
    fn tabs_count_to_the_next_tab_stop() {
        let mut rows = vec![changed(Change::Added, "\t\tgap: 4;", None)];
        dedent_deep_rows(&mut rows, None);
        assert_eq!(texts(&rows), ["gap: 4;"]);
    }

    #[test]
    fn only_indentation_every_row_starts_with_is_removed() {
        let spaces = " ".repeat(17);
        let (tabbed, spaced) = (format!("\t{}x", " ".repeat(16)), format!("{spaces}x"));
        let mut rows = vec![
            changed(Change::Removed, &tabbed, None),
            changed(Change::Added, &spaced, None),
        ];
        dedent_deep_rows(&mut rows, None);
        assert_eq!(texts(&rows), [tabbed.as_str(), spaced.as_str()]);
    }

    #[test]
    fn a_blank_row_loses_what_indentation_it_has() {
        let indent = " ".repeat(20);
        let field = format!("{indent}gap: 4;");
        let mut rows = vec![
            Row::context("  ", 1, 1),
            changed(Change::Added, &field, None),
        ];
        dedent_deep_rows(&mut rows, None);
        assert_eq!(texts(&rows), ["", "gap: 4;"]);
    }

    fn spans_of(row: Option<&Row>) -> Vec<Range<usize>> {
        match row {
            Some(Row::Changed { spans, .. }) => spans.clone(),
            _ => Vec::new(),
        }
    }

    #[test]
    fn a_one_sided_row_that_only_changed_punctuation_is_a_tilde_row() {
        let mut rows = vec![
            changed(Change::Removed, "  first,", Some(7..8)),
            changed(Change::Removed, "  );", Some(2..3)),
            changed(Change::Removed, "  x = 1;", Some(2..5)),
            changed(Change::Removed, "  !ready &&", Some(2..3)),
            changed(Change::Removed, "  root, \"/\"", Some(6..11)),
            changed(Change::Removed, "  second,", Some(8..9)),
        ];
        unemphasise_one_sided_runs(&mut rows, &[false, false, false, false, false, true]);
        let markers: String = rows
            .iter()
            .map(|row| match row {
                Row::Changed { change, .. } => change.marker(),
                _ => ' ',
            })
            .collect();
        assert_eq!(markers, "~-----");
        assert_eq!(spans_of(rows.first()).first(), Some(&(7..8)));
        assert!(spans_of(rows.get(1)).is_empty());
        assert!(spans_of(rows.get(2)).is_empty());
    }

    #[test]
    fn a_tilde_row_does_not_split_a_run_of_both_sides() {
        let mut rows = vec![
            changed(Change::Removed, "foo(a)", Some(4..5)),
            changed(Change::Gained, "bar(x)", Some(4..5)),
            changed(Change::Added, "foo(b)", Some(4..5)),
        ];
        unemphasise_one_sided_runs(&mut rows, &[]);
        assert_eq!(spans_of(rows.first()).first(), Some(&(4..5)));
        assert_eq!(spans_of(rows.last()).first(), Some(&(4..5)));
    }

    /// `line_key` and the last alignment's key of a line with at most one
    /// changed span.
    fn keys(line: &str, span: Option<Range<usize>>, side: Side) -> (String, String) {
        let ((anchor, _), gap) = line_keys(line, span.as_slice(), side);
        (anchor.into_owned(), gap.into_owned())
    }

    #[test]
    fn a_line_that_gained_words_at_its_end_keys_as_itself_last() {
        let (gained_anchor, gained_gap) = keys(
            "  WHERE customer_id = $1 AND status = $2",
            Some(25..40),
            Side::Added,
        );
        let (old_anchor, old_gap) = keys("  WHERE customer_id = $1", None, Side::Removed);
        assert_eq!(gained_gap, old_gap);
        assert_ne!(gained_anchor, old_anchor);
        assert_eq!(
            keys("  go(a) || stop", Some(8..15), Side::Added).1,
            keys("  go(a) ", None, Side::Removed).1
        );
    }

    #[test]
    fn a_line_that_lost_its_last_token_keys_apart() {
        let (lost_anchor, lost_gap) = keys(
            "    if let Some(long) = arg.long {",
            Some(33..34),
            Side::Removed,
        );
        let (new_anchor, new_gap) = keys("    if let Some(long) = arg.long", None, Side::Added);
        assert_ne!(lost_anchor, new_anchor);
        assert_ne!(lost_gap, new_gap);
    }

    #[test]
    fn a_line_whose_last_token_was_replaced_keys_as_itself_first() {
        let (old_anchor, _) = keys("  parameters: {", Some(14..15), Side::Removed);
        let (new_anchor, _) = keys("  parameters: mainDbParameters,", Some(14..31), Side::Added);
        assert_eq!(old_anchor, new_anchor);
    }

    #[test]
    fn a_lone_separator_is_not_a_blank_line_of_a_move() {
        let rows = vec![
            changed(Change::Removed, "  foo();", None),
            changed(Change::Removed, "  ;", None),
            Row::context("  keep();", 3, 1),
            changed(Change::Added, "  foo();", None),
            changed(Change::Added, "", None),
        ];
        assert_eq!(moved_rows(&rows), [true, false, false, true, false]);
    }

    #[test]
    fn a_range_spanning_lines_leaves_out_their_indentation() {
        let span = Span {
            start_line: 1,
            end_line: 3,
            start_byte: 0,
            end_byte: 0,
        };
        let range = |start_line, start_column, end_line, end_column| TokenRange {
            start_byte: 0,
            end_byte: 0,
            start_line,
            start_column,
            end_line,
            end_column,
        };
        let lines = ["  x(1, 2);", "  start(c);", "  }"];
        let spans = line_spans(
            &[range(1, 5, 2, 9), range(2, 11, 3, 0)],
            Some(&span),
            &lines,
        );
        let counts: Vec<usize> = spans.iter().map(Vec::len).collect();
        assert_eq!(counts, [1, 2, 1]);
        assert_eq!(spans.concat(), [5..10, 2..9, 11..11, 0..0]);
    }
}
