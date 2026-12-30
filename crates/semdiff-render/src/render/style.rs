//! How a diff looks: the options a user sets, and the colours they give.

use std::borrow::Cow;
use std::str::FromStr;

use anyhow::bail;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::Deserialize;

use semdiff_core::model::ChangeKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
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
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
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
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SyntaxMode {
    Off,
    /// Entire new files, entire added entities and dimmed context lines.
    #[default]
    Added,
    /// Everything in `Added`, plus changed lines on subtle red/green
    /// backgrounds.
    All,
    /// Everything in `Added`, plus faded red strikethrough removals, green `+`
    /// over syntax highlighting for additions, and dimmed syntax around
    /// changed inline spans (no backgrounds).
    Faded,
}

impl SyntaxMode {
    pub(super) fn tints_changes(self) -> bool {
        matches!(self, Self::All | Self::Faded)
    }
}

impl FromStr for SyntaxMode {
    type Err = anyhow::Error;

    fn from_str(name: &str) -> anyhow::Result<Self> {
        match name {
            "off" => Ok(Self::Off),
            "added" => Ok(Self::Added),
            "all" => Ok(Self::All),
            "faded" => Ok(Self::Faded),
            _ => bail!("unknown syntax {name}, expected off, added, all or faded"),
        }
    }
}

/// Which side of a change comes first where both are whole lines.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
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
pub struct Rgb(pub u8, pub u8, pub u8);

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

impl JsonSchema for Rgb {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("Rgb")
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "pattern": "^#[0-9a-fA-F]{6}$",
            "description": "A colour written `#rrggbb`."
        })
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
/// the emphasis is the background of changed tokens. The marker of a line that
/// both lost and gained text takes the mixed foreground. Moved lines and the
/// change words of a moved or renamed entity's header take the moved and
/// renamed foregrounds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Colors {
    pub removed_foreground: Option<Rgb>,
    pub removed_background: Option<Rgb>,
    pub removed_emphasis: Option<Rgb>,
    pub added_foreground: Option<Rgb>,
    pub added_background: Option<Rgb>,
    pub added_emphasis: Option<Rgb>,
    pub mixed_foreground: Option<Rgb>,
    pub moved_foreground: Option<Rgb>,
    pub renamed_foreground: Option<Rgb>,
}

/// Which kinds of entity are shown as one line instead of their body: an
/// entity whose body did not change as just its header (one not collapsed
/// shows its body like a modified entity), a deleted one as its first line
/// and a line count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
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
    pub(super) fn collapses(self, change: ChangeKind) -> bool {
        match change {
            ChangeKind::Renamed => self.renamed,
            ChangeKind::FormattingOnly => self.formatting,
            ChangeKind::Moved => self.moved,
            _ => false,
        }
    }
}

pub(super) const DIM: &str = "2";

pub(super) const DEFAULT_FOREGROUND: &str = "39";

pub(super) const BOLD: &str = "1";

/// SGR parameters: `foreground` tints a whole line, `emphasis` is the
/// background of changed tokens.
pub(super) struct Tint {
    pub(super) foreground: Cow<'static, str>,
    pub(super) emphasis: Cow<'static, str>,
}

impl Tint {
    fn with(self, foreground: Option<Rgb>, emphasis: Option<Rgb>) -> Self {
        Self {
            foreground: overridden(self.foreground, foreground, 3),
            emphasis: overridden(self.emphasis, emphasis, 4),
        }
    }
}

/// The text of a line that only lost tokens keeps the terminal's own colour,
/// so that only its marker and struck-through removals have one.
pub(super) const LOST_FOREGROUND: &str = DEFAULT_FOREGROUND;

struct Tints {
    removed: Tint,
    added: Tint,
    mixed: Cow<'static, str>,
    moved: Cow<'static, str>,
    renamed: Cow<'static, str>,
}

pub(super) struct SyntaxBackgrounds {
    pub(super) removed_line: Cow<'static, str>,
    pub(super) removed_token: Cow<'static, str>,
    pub(super) added_line: Cow<'static, str>,
    pub(super) added_token: Cow<'static, str>,
}

pub(super) struct Palette {
    pub(super) removed: Tint,
    pub(super) added: Tint,
    /// The marker of a line that both lost and gained text.
    pub(super) mixed: Cow<'static, str>,
    /// A moved block's lines: faint where it was, full where it is, with the
    /// removed and added emphasis for punctuation a closer changed.
    pub(super) moved_from: Tint,
    pub(super) moved_to: Tint,
    pub(super) moved: Cow<'static, str>,
    pub(super) renamed: Cow<'static, str>,
    /// Subtle red/green backgrounds for `SyntaxMode::All`.
    pub(super) syntax_bg: SyntaxBackgrounds,
    /// Changed spans get their tint's emphasis background; otherwise they take
    /// its foreground and the rest of their line the terminal's.
    pub(super) span_background: bool,
}

impl Palette {
    pub(super) fn new(theme: Theme, colors: &Colors, emphasis: bool) -> Self {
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
            mixed: overridden(base.mixed, colors.mixed_foreground, 3),
            moved,
            renamed: overridden(base.renamed, colors.renamed_foreground, 3),
            syntax_bg,
            span_background: emphasis,
        }
    }

    pub(super) fn span_start<'t>(&self, tint: &'t Tint) -> &'t str {
        if self.span_background {
            &tint.emphasis
        } else {
            &tint.foreground
        }
    }

    /// The foreground of the rest of a line drawn in `line` that has spans.
    pub(super) fn spanned_foreground<'l>(&self, line: &'l str) -> &'l str {
        if self.span_background {
            line
        } else {
            DEFAULT_FOREGROUND
        }
    }

    /// Ends a span, back to `rest`, the foreground of the rest of its line.
    pub(super) fn span_end<'l>(&self, rest: &'l str) -> &'l str {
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
    mixed: Cow::Borrowed("38;2;255;158;87"),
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
    mixed: Cow::Borrowed("38;2;188;76;0"),
    moved: Cow::Borrowed("38;2;154;103;0"),
    renamed: Cow::Borrowed("38;2;14;116;144"),
};
