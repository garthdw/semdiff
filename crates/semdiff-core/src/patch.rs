//! What `entities`, `patch` and `stage` do with the plan of a diffed file.

use std::ops::Range;

use anyhow::{Result, anyhow, bail};
use gix::diff::blob::UnifiedDiff;
use gix::diff::blob::unified_diff::{ConsumeHunk, ContextSize, DiffLineKind, HunkHeader};

use crate::file_lines::FileLines;
use crate::git::FileSide;
use crate::line_diff::line_diff;
use crate::model::{
    ChangeUnit, LinePair, LineRange, LineRun, StageDirection, StagingEntity, StagingFile,
    StagingWarning,
};
use crate::report::FileChange;
use crate::staging::StagePlan;

/// The entities of a file that can be staged, and how.
pub(crate) fn staging_file(file: &FileChange) -> StagingFile {
    let plan = file.plan.as_ref().ok();
    let lines = FileLines::new(
        file.old_text.as_deref().unwrap_or_default(),
        file.new_text.as_deref().unwrap_or_default(),
        plan,
        &file.entities,
    );
    let names = plan.map_or_default(StagePlan::names);
    let entities = file
        .entities
        .iter()
        .map(|entity| {
            let units = plan.map_or_default(|plan| plan.change_units(&entity.id));
            let unit_lines: Vec<LinePair> = units.iter().map(ChangeUnit::lines).collect();
            StagingEntity {
                id: entity.id.clone(),
                kind: entity.kind.clone(),
                change: entity.change,
                breadcrumb: entity.breadcrumb.clone(),
                old_span: entity.old_span.clone(),
                new_span: entity.new_span.clone(),
                lines: lines
                    .runs_of(entity, &unit_lines)
                    .into_iter()
                    .map(|(old, new)| LineRun {
                        old: line_range(&old),
                        new: line_range(&new),
                    })
                    .collect(),
                units,
                warnings: plan.map_or_default(|plan| match plan.refusal(&entity.id) {
                    Some(message) => vec![StagingWarning::Unstageable { message }],
                    None => plan.warnings(&entity.id, &names),
                }),
            }
        })
        .collect();
    let warning = match &file.plan {
        Err(reason) => Some(reason.clone()),
        Ok(_) if file.parse_errors => {
            Some("a side has syntax errors, so the entities they touch can't be staged".to_owned())
        }
        Ok(_) => None,
    };
    StagingFile {
        path: file.path.clone(),
        old_path: file.old_path.clone(),
        status: file.status,
        stageable: plan.is_some(),
        warnings: warning
            .map(|message| StagingWarning::Unstageable { message })
            .into_iter()
            .collect(),
        entities,
    }
}

fn line_range(range: &Range<usize>) -> Option<LineRange> {
    (!range.is_empty()).then(|| LineRange {
        start_line: range.start,
        end_line: range.end - 1,
    })
}

/// What to put in the index (or take out of it).
pub struct PatchRequest {
    pub entity: String,
    /// 1-based change units; empty for the whole entity.
    pub units: Vec<usize>,
    pub direction: StageDirection,
}

pub struct StagedPatch {
    pub text: String,
    /// The hazards of the change this patch makes to the index.
    pub warnings: Vec<StagingWarning>,
    /// The other entities whose changes it stages (or unstages) too, as the
    /// file would break without them.
    pub also: Vec<String>,
    /// The file's text after the patch, `None` if it removes the file: what
    /// `stage` writes to the index.
    pub result: Option<String>,
}

/// A patch for `git apply` (`--cached` to stage or unstage): the text the
/// file has now (the old side, or the new one when unstaging) against that
/// text with the chosen changes applied or removed.
pub(crate) fn patch(file: &FileChange, request: &PatchRequest) -> Result<StagedPatch> {
    let staged = staged(file, request)?;
    Ok(StagedPatch {
        text: staged.patch_text()?,
        warnings: staged.warnings,
        also: staged.also,
        result: staged.text,
    })
}

/// The file as the index has it now (`base`), and as the request leaves it.
pub(crate) struct Staged<'a> {
    pub base: FileSide<'a>,
    pub path: &'a str,
    pub text: Option<String>,
    pub mode: Option<u32>,
    pub warnings: Vec<StagingWarning>,
    pub also: Vec<String>,
}

impl Staged<'_> {
    pub fn result(&self) -> FileSide<'_> {
        FileSide {
            path: self.path,
            text: self.text.as_deref(),
            mode: self.mode,
        }
    }

    pub fn patch_text(&self) -> Result<String> {
        unified_diff(&self.base, &self.result())
    }
}

pub(crate) fn staged<'a>(file: &'a FileChange, request: &PatchRequest) -> Result<Staged<'a>> {
    let plan = file
        .plan
        .as_ref()
        .map_err(|reason| anyhow!(reason.clone()))?;
    let selected = plan.with_required(
        plan.selection(&request.entity, &request.units)?,
        request.direction,
    );
    if let Some(reason) = plan.refusal_of(&request.entity, &selected) {
        bail!("{}: {reason}", request.entity);
    }
    let mut also: Vec<String> = selected
        .iter()
        .filter_map(|&edit| plan.owners.get(edit))
        .filter(|owner| **owner != request.entity)
        .cloned()
        .collect();
    also.sort();
    also.dedup();
    let composed = match request.direction {
        StageDirection::Stage => selected,
        StageDirection::Unstage => (0..plan.owners.len())
            .filter(|edit| !selected.contains(edit))
            .collect(),
    };
    let result = plan.compose(&composed);

    let mut warnings = plan.applicable_warnings(&request.entity, &request.units, request.direction);
    if plan.leaves_error(&composed) {
        warnings.push(StagingWarning::syntax_error(
            (request.direction == StageDirection::Stage && request.units.len() == 1)
                .then(|| request.units.first().copied())
                .flatten(),
        ));
    }

    let old = FileSide {
        path: file.old_path.as_deref().unwrap_or(&file.path),
        text: file.old_text.as_deref(),
        mode: file.old_mode,
    };
    let new = FileSide {
        path: &file.path,
        text: file.new_text.as_deref(),
        mode: file.new_mode,
    };
    let (base, target) = match request.direction {
        StageDirection::Stage => (old, new),
        StageDirection::Unstage => (new, old),
    };
    // Reaching the other side entirely also reaches its path (a rename), its
    // mode, or its absence (a deleted file).
    let finished = result == target.text.unwrap_or_default();
    let exists = target.text.is_some() || !finished;
    let staged = Staged {
        path: if finished { target.path } else { base.path },
        mode: if finished || base.text.is_none() {
            target.mode
        } else {
            base.mode
        },
        text: exists.then_some(result),
        base,
        warnings,
        also,
    };
    let result = staged.result();
    if base.text.is_some() == result.text.is_some()
        && base.path == result.path
        && base.mode == result.mode
        && base.text.unwrap_or_default() == result.text.unwrap_or_default()
    {
        bail!("{} changes nothing", request.entity);
    }
    Ok(staged)
}

/// Hunks as git writes them.
struct HunkText(String);

impl ConsumeHunk for HunkText {
    type Out = String;

    fn consume_hunk(
        &mut self,
        header: HunkHeader,
        lines: &[(DiffLineKind, &[u8])],
    ) -> std::io::Result<()> {
        // git has a side without lines start at the line before it.
        let range = |start: u32, count: u32| format!("{},{count}", start - u32::from(count == 0));
        self.0 += &format!(
            "@@ -{} +{} @@\n",
            range(header.before_hunk_start, header.before_hunk_len),
            range(header.after_hunk_start, header.after_hunk_len)
        );
        for (kind, line) in lines {
            self.0.push(kind.to_prefix());
            self.0 += &String::from_utf8_lossy(line);
            if !line.ends_with(b"\n") {
                self.0 += "\n\\ No newline at end of file\n";
            }
        }
        Ok(())
    }

    fn finish(self) -> String {
        self.0
    }
}

fn unified_diff(base: &FileSide, result: &FileSide) -> Result<String> {
    let (lines, diff) = line_diff(
        base.text.unwrap_or_default(),
        result.text.unwrap_or_default(),
    );
    let hunks = UnifiedDiff::new(
        &diff,
        &lines,
        HunkText(String::new()),
        ContextSize::symmetrical(3),
    )
    .consume()?;

    let mode = |side: &FileSide| format!("{:o}", side.mode.unwrap_or(0o100644));
    let mut out = format!(
        "diff --git {} {}\n",
        quote(&format!("a/{}", base.path)),
        quote(&format!("b/{}", result.path))
    );
    // git ends a name containing a space with a tab, so `git apply` can tell
    // where the name stops.
    let name = |prefix: &str, path: &str| {
        let quoted = quote(&format!("{prefix}/{path}"));
        if quoted.contains(' ') && !quoted.starts_with('"') {
            format!("{quoted}\t")
        } else {
            quoted
        }
    };
    let (from, to) = match (base.text.is_some(), result.text.is_some()) {
        (false, _) => {
            out += &format!("new file mode {}\n", mode(result));
            ("/dev/null".to_owned(), name("b", result.path))
        }
        (true, false) => {
            out += &format!("deleted file mode {}\n", mode(base));
            (name("a", base.path), "/dev/null".to_owned())
        }
        (true, true) => {
            if base.mode != result.mode {
                out += &format!("old mode {}\nnew mode {}\n", mode(base), mode(result));
            }
            if base.path != result.path {
                out += &format!(
                    "rename from {}\nrename to {}\n",
                    quote(base.path),
                    quote(result.path)
                );
            }
            (name("a", base.path), name("b", result.path))
        }
    };
    if !hunks.is_empty() {
        out += &format!("--- {from}\n+++ {to}\n{hunks}");
    }
    Ok(out)
}

/// git's C-style quoting of a path with bytes it does not print as they are.
fn quote(path: &str) -> String {
    if path
        .bytes()
        .all(|byte| (0x20..0x7f).contains(&byte) && byte != b'"' && byte != b'\\')
    {
        return path.to_owned();
    }
    let mut out = String::from("\"");
    for byte in path.bytes() {
        match byte {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\t' => out.push_str("\\t"),
            0x20..0x7f => out.push(char::from(byte)),
            _ => out.push_str(&format!("\\{byte:03o}")),
        }
    }
    out.push('"');
    out
}
