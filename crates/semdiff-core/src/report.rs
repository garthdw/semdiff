//! The report of a diff, with what rendering and staging need besides its
//! JSON.

use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize, Serializer};

use crate::git::ImageSource;
use crate::model::{EntityChange, FileStatus};
use semdiff_lang_api::Language;
use semdiff_staging::StagePlan;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub schema_version: u32,
    pub files: Vec<FileChange>,
    /// Paths with merge conflicts, which git shows itself.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unmerged: Vec<String>,
}

/// The order of a report's files.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum FileOrder {
    #[default]
    Path,
    /// What the other files use first: `order_by_dependency` of `semdiff-impact`.
    Dependency,
}

impl FromStr for FileOrder {
    type Err = anyhow::Error;

    fn from_str(name: &str) -> anyhow::Result<Self> {
        match name {
            "path" => Ok(Self::Path),
            "dependency" => Ok(Self::Dependency),
            _ => anyhow::bail!("unknown order {name}, expected path or dependency"),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileChange {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub status: FileStatus,
    #[serde(flatten)]
    pub mode: FileMode,
    /// Empty unless `supported`.
    pub entities: Vec<EntityChange>,
    /// Text of each side, for rendering. `None` when the file does not exist
    /// on that side, or when it is binary. Not part of the JSON schema.
    #[serde(skip)]
    pub old_text: Option<Arc<str>>,
    #[serde(skip)]
    pub new_text: Option<Arc<str>>,
    /// Where each side of an image (`images::previews` it), SVG included,
    /// is read to render it. Not part of the JSON schema.
    #[serde(skip)]
    pub old_image: Option<ImageSource>,
    #[serde(skip)]
    pub new_image: Option<ImageSource>,
    /// Git file modes of each side, when known. Not part of the JSON schema.
    #[serde(skip)]
    pub old_mode: Option<u32>,
    #[serde(skip)]
    pub new_mode: Option<u32>,
}

impl FileChange {
    /// Whether semdiff diffs the file at entity level.
    pub fn supported(&self) -> bool {
        matches!(self.mode, FileMode::Entities { .. })
    }

    /// Whether some entities or the module region contain syntax errors; see
    /// `EntityChange::parse_error`.
    pub fn parse_errors(&self) -> bool {
        matches!(
            self.mode,
            FileMode::Entities {
                parse_errors: true,
                ..
            }
        )
    }

    pub fn minified(&self) -> bool {
        matches!(self.mode, FileMode::LineDiff(FallbackReason::Minified(_)))
    }

    pub fn language_name(&self) -> Option<&'static str> {
        self.language().map(|language| language.info().name)
    }

    pub fn language(&self) -> Option<Language> {
        self.mode.language()
    }

    /// How the file's entities can be staged, or why they cannot.
    pub fn plan(&self) -> Result<&StagePlan, &Unstageable> {
        match &self.mode {
            FileMode::Binary | FileMode::LineDiff(FallbackReason::Unsupported) => {
                Err(&Unstageable::Unsupported)
            }
            FileMode::LineDiff(FallbackReason::Minified(_)) => Err(&Unstageable::Minified),
            FileMode::LineDiff(FallbackReason::ParseTimedOut(_)) => {
                Err(&Unstageable::ParseTimedOut)
            }
            FileMode::Entities { plan, .. } => plan.as_deref(),
        }
    }
}

/// The level at which a file is diffed.
#[derive(Debug)]
pub enum FileMode {
    /// Binary, a symlink or submodule, or not UTF-8: there is no text to show.
    Binary,
    LineDiff(FallbackReason),
    Entities {
        language: Language,
        parse_errors: bool,
        plan: Result<Box<StagePlan>, Unstageable>,
    },
}

/// Why a file with text is not diffed at entity level.
#[derive(Debug)]
pub enum FallbackReason {
    /// No enabled language takes it.
    Unsupported,
    /// A side is minified.
    Minified(Language),
    /// A side took longer than `PARSE_BUDGET` to parse.
    ParseTimedOut(Language),
}

/// Why no entity of a file can be staged.
#[derive(Debug)]
pub enum Unstageable {
    Unsupported,
    Minified,
    ParseTimedOut,
    SyntaxErrors,
    /// Planning failed, with this message.
    Unplanned(String),
}

impl fmt::Display for Unstageable {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Unsupported => "unsupported language or binary file",
            Self::Minified => "a side is minified",
            Self::ParseTimedOut => "a side is too slow to parse",
            Self::SyntaxErrors => "a side has syntax errors, so entity boundaries are unreliable",
            Self::Unplanned(message) => message,
        })
    }
}

impl FileMode {
    fn language(&self) -> Option<Language> {
        match self {
            Self::Binary | Self::LineDiff(FallbackReason::Unsupported) => None,
            Self::LineDiff(
                FallbackReason::Minified(language) | FallbackReason::ParseTimedOut(language),
            )
            | Self::Entities { language, .. } => Some(*language),
        }
    }
}

/// `FileMode` as the JSON schema has it.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FileModeFields {
    binary: bool,
    supported: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    parse_errors: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    parse_timed_out: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    minified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    language: Option<&'static str>,
}

impl Serialize for FileMode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        FileModeFields {
            binary: matches!(self, Self::Binary),
            supported: matches!(self, Self::Entities { .. }),
            parse_errors: matches!(
                self,
                Self::Entities {
                    parse_errors: true,
                    ..
                }
            ),
            parse_timed_out: matches!(self, Self::LineDiff(FallbackReason::ParseTimedOut(_))),
            minified: matches!(self, Self::LineDiff(FallbackReason::Minified(_))),
            language: self.language().map(|language| language.info().name),
        }
        .serialize(serializer)
    }
}
