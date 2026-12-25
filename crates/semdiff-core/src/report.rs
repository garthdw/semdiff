//! The report of a diff, with what rendering and staging need besides its
//! JSON.

use std::sync::Arc;

use serde::Serialize;

use crate::git::ImageSource;
use crate::model::{EntityChange, FileStatus};
use crate::staging::StagePlan;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub schema_version: u32,
    pub files: Vec<FileChange>,
    /// Paths with merge conflicts, which git shows itself.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unmerged: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileChange {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub status: FileStatus,
    /// Binary, a symlink or submodule, or not UTF-8: there is no text to show.
    pub binary: bool,
    /// False when semdiff cannot diff the file at entity level (unknown
    /// language, not UTF-8, binary); `entities` is then empty.
    pub supported: bool,
    /// Some entities or the module region contain syntax errors; see
    /// `EntityChange::parse_error`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub parse_errors: bool,
    /// A side took longer than `PARSE_BUDGET` to parse, so the file is shown
    /// as a line diff (`supported` is false).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub parse_timed_out: bool,
    /// A side is minified, so the file is shown as a line diff (`supported`
    /// is false).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub minified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<&'static str>,
    pub entities: Vec<EntityChange>,
    /// Text of each side, for rendering. `None` when the file does not exist
    /// on that side, or when `binary`. Not part of the JSON schema.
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
    /// How the file's entities can be staged, or why they cannot. Not part
    /// of the JSON schema.
    #[serde(skip)]
    pub(crate) plan: Result<StagePlan, String>,
}
