// Doc comments here are the `--help` text, which shows backticks as they are.
#![allow(clippy::doc_markdown)]

mod config;

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use clap::error::ErrorKind;
use clap::parser::ValueSource;
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use semdiff_core::{
    DiffSource, FileOrder, Languages, PatchRequest, StageDirection, StagingWarning,
};
use semdiff_impact::repository::Repository;
use semdiff_render::{
    ChangedLines, ContentsDiff, ExternalDiff, Icons, ImageMode, RenderOptions, SyntaxMode, Theme,
};
use serde::Serialize;

use config::Config;

#[derive(Clone, Copy, ValueEnum)]
enum ColorChoice {
    Always,
    Never,
    Auto,
}

#[derive(Clone, Copy, ValueEnum)]
enum ImagesChoice {
    Auto,
    Kitty,
    Blocks,
    Never,
}

#[derive(Parser)]
#[command(version, about = "Entity-aware diff for git changes")]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,

    /// Compare the index against HEAD (or against <commit>)
    #[arg(long)]
    staged: bool,

    /// Print the versioned JSON schema
    #[arg(long)]
    json: bool,

    /// Render the unified diff on stdin (`git diff`, `git show`), for use as a pager
    #[arg(long)]
    pager: bool,

    /// Render one file's two versions, read from stdin as JSON
    /// {"path": string, "old": string | null, "new": string | null}; null is a
    /// side that does not exist (a created or deleted file). Needs no repository
    #[arg(long)]
    stdin: bool,

    #[arg(long, value_enum, default_value_t = ColorChoice::Auto)]
    color: ColorChoice,

    /// Image previews: kitty graphics, half blocks or none. auto picks kitty in
    /// kitty or Ghostty (or when $SEMDIFF_GRAPHICS=kitty), else blocks with colour
    #[arg(long, value_enum, default_value_t = ImagesChoice::Auto)]
    images: ImagesChoice,

    /// Colour palette: dark or light [default: dark]
    #[arg(long)]
    theme: Option<Theme>,

    /// File header symbols: plain or nerd (Nerd Font icons) [default: plain]
    #[arg(long)]
    icons: Option<Icons>,

    /// Config file [default: $SEMDIFF_CONFIG, else $XDG_CONFIG_HOME/semdiff/config.toml or ~/.config/semdiff/config.toml]
    #[arg(long, value_name = "PATH", global = true)]
    config: Option<PathBuf>,

    /// Columns for the file header's entity list [default: $COLUMNS or 120]
    #[arg(long)]
    width: Option<usize>,

    /// Unchanged lines to keep around each change [default: 3]
    #[arg(short = 'U', long)]
    context: Option<usize>,

    /// Give changed tokens a background [default: on]
    #[arg(long, overrides_with = "no_emphasis")]
    emphasis: bool,

    /// Colour changed tokens with their line's colour instead of a background
    /// (changed whitespace keeps one)
    #[arg(long, overrides_with = "emphasis")]
    no_emphasis: bool,

    /// Syntax highlighting: off, added (new files, added entities, context), all (also changed lines with red/green backgrounds) or faded (no backgrounds, faded removals) [default: added]
    #[arg(long, overrides_with = "no_syntax")]
    syntax: Option<SyntaxMode>,

    /// Disable syntax highlighting (same as --syntax=off)
    #[arg(long, overrides_with = "syntax")]
    no_syntax: bool,

    /// Which side of a change comes first where both are whole lines: removed-first or added-first [default: removed-first]
    #[arg(long, value_name = "ORDER")]
    changed_lines: Option<ChangedLines>,

    /// Order of the files: path, or dependency (the code that the other changes
    /// use first, then tests, then prose and generated files) [default: path]
    #[arg(long, conflicts_with_all = ["pager", "stdin"])]
    order: Option<FileOrder>,

    /// Leave out each file's header line and entity list, for a viewer that shows the path itself
    #[arg(long)]
    no_header: bool,

    /// <commit>, <from>..<to> or <from>...<to> (from their merge base)
    positional: Vec<String>,

    /// Limit the diff to these paths
    #[arg(last = true)]
    pathspecs: Vec<String>,
}

#[derive(Subcommand)]
enum Command {
    /// List the changed entities of a file and their change units
    Entities {
        /// Read the staged diff instead of the unstaged one
        #[arg(long)]
        staged: bool,

        /// Print JSON (the only format)
        #[arg(long, required = true)]
        json: bool,

        /// The file (both paths of a staged rename)
        #[arg(last = true, required = true)]
        pathspecs: Vec<String>,
    },
    /// Print a patch for `git apply --cached` that stages one entity, or some
    /// of its change units; with --staged --reverse it unstages them. For
    /// staging, deprecated in favour of `stage`
    Patch(EntityChange),
    /// Stage one entity, or some of its change units, by writing the index;
    /// with --staged --reverse it unstages them
    Stage(EntityChange),
    /// Who consumes an entity, or each entity a diff changes
    #[command(group(clap::ArgGroup::new("target").required(true).args(["entity", "diff", "warm"])))]
    Impact {
        /// Entity id, from `semdiff entities` or `semdiff --json`
        #[arg(long)]
        entity: Option<String>,

        /// One report per entity changed by <range>, `--staged` or the unstaged diff
        #[arg(long)]
        diff: bool,

        /// Fill the cache that backs the consumer badges (what a render starts in the background)
        #[arg(long)]
        warm: bool,

        /// Compare the index against HEAD (or against <range>), with --diff
        #[arg(long, requires = "diff")]
        staged: bool,

        /// <commit>, <from>..<to> or <from>...<to>, with --diff
        #[arg(requires = "diff")]
        range: Option<String>,

        /// How far dependents reach (1 is direct only, 0 is unlimited)
        #[arg(long, default_value_t = 1)]
        depth: usize,

        /// Print JSON (the only format)
        #[arg(long, required_unless_present = "warm")]
        json: bool,
    },
    /// Work with the config file
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
}

/// The entity change that `patch` and `stage` work on.
#[derive(clap::Args)]
struct EntityChange {
    /// Entity id, from `semdiff entities`
    #[arg(long)]
    entity: String,

    /// Change unit numbers (1-based) instead of the whole entity
    #[arg(long = "unit", num_args = 1.., value_name = "N")]
    units: Vec<usize>,

    /// Take the change away from the side it is on
    #[arg(long)]
    reverse: bool,

    /// Work on the staged diff (HEAD to index) instead of the unstaged one
    #[arg(long)]
    staged: bool,

    /// The file (both paths of a staged rename)
    #[arg(last = true, required = true)]
    pathspecs: Vec<String>,
}

impl EntityChange {
    fn direction(&self) -> StageDirection {
        if self.reverse {
            StageDirection::Unstage
        } else {
            StageDirection::Stage
        }
    }

    fn request(&self) -> PatchRequest {
        PatchRequest {
            entity: self.entity.clone(),
            units: self.units.clone(),
            direction: self.direction(),
        }
    }

    fn report(&self, warnings: &[StagingWarning], also: &[String]) {
        for warning in warnings {
            eprintln!("{warning}");
        }
        for entity in also {
            let does = match self.direction() {
                StageDirection::Stage => "stages",
                StageDirection::Unstage => "unstages",
            };
            eprintln!("also {does}: {entity}");
        }
    }
}

#[derive(Subcommand)]
enum ConfigCommand {
    /// Write a config file with every setting commented out, where semdiff
    /// reads it ($SEMDIFF_CONFIG or the default path), and print its path
    Init {
        /// Replace an existing file
        #[arg(long)]
        force: bool,

        /// Print the file instead of writing it, e.g. to compare with your own
        #[arg(long, conflicts_with = "force")]
        print: bool,
    },
    /// Add the settings that `config init` writes and the config file lacks,
    /// commented out, keeping everything in it, and print its path
    Migrate,
}

fn main() -> Result<()> {
    let (args, external) = parse_arguments();
    // A missing or broken file must not stop `config init` from writing one.
    let languages = Languages::new(semdiff_languages::ALL);
    let (config, languages) = if matches!(args.command, Some(Command::Config { .. })) {
        (Config::default(), languages)
    } else {
        Config::resolve(args.config.as_deref(), languages)?
    };
    let output = match args.command {
        Some(Command::Config {
            command: ConfigCommand::Init { print: true, .. },
        }) => Config::TEMPLATE.to_owned(),
        Some(Command::Config {
            command: ConfigCommand::Init { force, .. },
        }) => {
            let path = config_file(&args)?;
            if !Config::write_template(&path, force)? {
                eprintln!("{} already exists; --force replaces it", path.display());
            }
            format!("{}\n", path.display())
        }
        Some(Command::Config {
            command: ConfigCommand::Migrate,
        }) => {
            let path = config_file(&args)?;
            let Some(added) = Config::migrate(&path)? else {
                bail!(
                    "no config at {}; `semdiff config init` writes one",
                    path.display()
                );
            };
            if added.is_empty() {
                eprintln!("nothing to add");
            } else {
                eprintln!("added, commented out: {}", added.join(", "));
            }
            format!("{}\n", path.display())
        }
        Some(Command::Entities {
            staged, pathspecs, ..
        }) => to_json(&semdiff_core::entities(
            &languages,
            Path::new("."),
            staged,
            &pathspecs,
        )?)?,
        Some(Command::Patch(change)) => {
            let staged_patch = semdiff_core::patch(
                &languages,
                Path::new("."),
                change.staged,
                &change.request(),
                &change.pathspecs,
            )?;
            change.report(&staged_patch.warnings, &staged_patch.also);
            staged_patch.text
        }
        Some(Command::Stage(change)) => {
            // The other two take a change out of the working tree, or add a
            // staged one to HEAD: neither is an index write.
            ensure!(
                change.staged == change.reverse,
                "stage unstages with --staged and --reverse together, and stages with neither"
            );
            let report = semdiff_core::stage(
                &languages,
                Path::new("."),
                &change.request(),
                &change.pathspecs,
            )?;
            change.report(&report.warnings, &report.also);
            String::new()
        }
        Some(Command::Impact {
            entity,
            diff,
            warm,
            staged,
            range,
            depth,
            ..
        }) => match (entity, diff, warm) {
            (Some(entity), ..) => {
                let repository = Repository::discover(&languages, Path::new("."))?;
                let output = to_json(&semdiff_impact::impact_entity(&repository, &entity, depth)?)?;
                // Freeing the whole graph takes a noticeable part of the run,
                // and the process exits right after.
                std::mem::forget(repository);
                output
            }
            (_, true, _) => {
                let source = DiffSource::from_args(staged, range.as_deref())?;
                let repository = Repository::of_diff(&languages, Path::new("."), &source)?;
                let report =
                    semdiff_impact::impact_diff(&repository, Path::new("."), &source, depth)?;
                std::mem::forget(repository);
                for failure in &report.failures {
                    eprintln!("warning: impact skipped {}: {}", failure.id, failure.error);
                }
                to_json(&report)?
            }
            _ => {
                semdiff_impact::warm_impact_cache(&languages, Path::new("."))?;
                String::new()
            }
        },
        None => diff_output(&args, external, config, &languages)?,
    };
    match std::io::stdout().write_all(output.as_bytes()) {
        // A pager or `head` that stops reading early is not a failure.
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        result => Ok(result?),
    }
}

/// git appends its own arguments to an external diff command, so they are
/// split off before clap can read a path as a subcommand or a flag. An
/// unmerged path comes alone, which only git's environment tells apart from
/// a revision.
fn parse_arguments() -> (Args, Option<ExternalDiff>) {
    let arguments: Vec<OsString> = std::env::args_os().collect();
    for length in [9, 7] {
        let Some(split) = arguments
            .len()
            .checked_sub(length)
            .filter(|&split| split > 0)
        else {
            continue;
        };
        let tail: Option<Vec<String>> = arguments
            .get(split..)
            .unwrap_or_default()
            .iter()
            .map(|argument| argument.to_str().map(str::to_owned))
            .collect();
        if let Some(external) = tail.as_deref().and_then(ExternalDiff::parse) {
            return (
                parse(arguments.get(..split).unwrap_or_default()),
                Some(external),
            );
        }
    }
    if std::env::var_os("GIT_DIFF_PATH_COUNTER").is_some()
        && let [head @ .., path] = arguments.as_slice()
        && !head.is_empty()
        && let Some(path) = path.to_str()
    {
        return (parse(head), Some(ExternalDiff::Unmerged(path.to_owned())));
    }
    (parse(&arguments), None)
}

/// A top-level flag before a subcommand is the subcommand's only if it is
/// global (`--config`); any other is the diff's, which the subcommand would
/// silently ignore, so it is a usage error.
fn parse(arguments: &[OsString]) -> Args {
    let mut command = Args::command();
    let matches = command
        .try_get_matches_from_mut(arguments)
        .unwrap_or_else(|error| error.exit());
    let misplaced = matches.subcommand_name().and_then(|subcommand| {
        command
            .get_arguments()
            .find(|argument| {
                !argument.is_global_set()
                    && matches.value_source(argument.get_id().as_str())
                        == Some(ValueSource::CommandLine)
            })
            .map(|argument| {
                format!("{argument} does not apply to `{subcommand}`; give it after the subcommand, if it takes one")
            })
    });
    if let Some(message) = misplaced {
        command.error(ErrorKind::ArgumentConflict, message).exit();
    }
    Args::from_arg_matches(&matches).unwrap_or_else(|error| error.exit())
}

fn config_file(args: &Args) -> Result<PathBuf> {
    Config::path(args.config.as_deref()).context(
        "no config path: pass --config PATH or set $SEMDIFF_CONFIG, $XDG_CONFIG_HOME or $HOME",
    )
}

fn to_json(value: &impl Serialize) -> Result<String> {
    Ok(serde_json::to_string_pretty(value)? + "\n")
}

/// The text-render options from the flags and config, without consumer badges.
fn render_options(args: &Args, config: Config) -> RenderOptions {
    let defaults = RenderOptions::default();
    let color = match args.color {
        ColorChoice::Always => true,
        ColorChoice::Never => false,
        ColorChoice::Auto => std::io::stdout().is_terminal(),
    };
    RenderOptions {
        color,
        images: match args.images {
            ImagesChoice::Kitty => ImageMode::Kitty,
            ImagesChoice::Blocks => ImageMode::Blocks,
            ImagesChoice::Never => ImageMode::Off,
            ImagesChoice::Auto if kitty_graphics() => ImageMode::Kitty,
            ImagesChoice::Auto if color => ImageMode::Blocks,
            ImagesChoice::Auto => ImageMode::Off,
        },
        theme: args.theme.or(config.theme).unwrap_or(defaults.theme),
        colors: config.colors,
        icons: args.icons.or(config.icons).unwrap_or(defaults.icons),
        collapse: config.collapse,
        emphasis: if args.emphasis {
            Some(true)
        } else if args.no_emphasis {
            Some(false)
        } else {
            config.emphasis
        }
        .unwrap_or(defaults.emphasis),
        syntax: if args.no_syntax {
            Some(SyntaxMode::Off)
        } else {
            args.syntax.or(config.syntax)
        }
        .unwrap_or(defaults.syntax),
        changed_lines: args
            .changed_lines
            .or(config.changed_lines)
            .unwrap_or(defaults.changed_lines),
        width: args
            .width
            .or_else(|| std::env::var("COLUMNS").ok()?.parse().ok())
            .unwrap_or(defaults.width),
        context: args.context.or(config.context).unwrap_or(defaults.context),
        osc1717: std::env::var(osc1717e::ENV_VAR)
            .is_ok_and(|versions| osc1717e::is_requested_by(&versions)),
        file_header: !args.no_header,
        impact: HashMap::new(),
    }
}

/// Whether kitty graphics reach a terminal that shows them: a viewer that
/// forwards them says so, otherwise stdout must be kitty or Ghostty itself.
/// A multiplexer (tmux, zellij, screen) inherits kitty's variables but would
/// need passthrough wrapping, and poorgit (`OSC1717`) or a pager would show
/// the commands as text.
fn kitty_graphics() -> bool {
    let variable = |name| std::env::var(name).unwrap_or_default();
    let set = |name| std::env::var_os(name).is_some();
    if variable("SEMDIFF_GRAPHICS") == "kitty" {
        return true;
    }
    std::io::stdout().is_terminal()
        && !["TMUX", "ZELLIJ", "STY", osc1717e::ENV_VAR]
            .into_iter()
            .any(set)
        && (set("KITTY_WINDOW_ID")
            || matches!(variable("TERM").as_str(), "xterm-kitty" | "xterm-ghostty")
            || variable("TERM_PROGRAM") == "ghostty")
}

fn diff_output(
    args: &Args,
    external: Option<ExternalDiff>,
    config: Config,
    languages: &Languages,
) -> Result<String> {
    if args.stdin {
        if args.json
            || args.pager
            || args.staged
            || !args.positional.is_empty()
            || !args.pathspecs.is_empty()
            || external.is_some()
        {
            bail!(
                "--stdin cannot be combined with --json, --pager, --staged, a range, paths or an external diff call"
            );
        }
        let mut input = String::new();
        std::io::stdin().read_to_string(&mut input)?;
        let diff = ContentsDiff::parse(&input).context("invalid --stdin input")?;
        // No repository is involved, so there are no consumer badges to look up.
        return Ok(diff.render(languages, Path::new("."), &render_options(args, config)));
    }

    let order = args.order.or(config.order).unwrap_or_default();
    let options = RenderOptions {
        impact: if args.json {
            HashMap::new()
        } else {
            // Badges are best effort: without our own path there is no warm-up.
            // `SEMDIFF_NO_WARM` is for throwaway repositories, which a detached
            // warm-up would still be writing to while they are deleted.
            semdiff_impact::cached_summaries(
                languages,
                Path::new("."),
                std::env::current_exe()
                    .ok()
                    .filter(|_| {
                        std::env::var_os("SEMDIFF_NO_WARM").is_none_or(|value| value.is_empty())
                    })
                    .as_deref(),
                args.config.as_deref(),
            )
        },
        ..render_options(args, config)
    };

    let external = external.filter(|_| !args.pager);
    if args.json && (args.pager || external.is_some()) {
        bail!("--json cannot be combined with --pager or an external diff call");
    }

    Ok(if args.pager {
        let mut input = String::new();
        std::io::stdin().read_to_string(&mut input)?;
        semdiff_render::render_patch_stream(languages, Path::new("."), &input, &options)
    } else if let Some(external) = external {
        external.render(languages, Path::new("."), &options)?
    } else {
        let revision = match args.positional.as_slice() {
            [] => None,
            [revision] => Some(revision.as_str()),
            _ => bail!("expected at most one <commit>, <from>..<to> or <from>...<to>"),
        };
        let source = DiffSource::from_args(args.staged, revision)?;
        if order == FileOrder::Path && !args.json {
            return semdiff_render::render_diff(
                languages,
                Path::new("."),
                &source,
                &args.pathspecs,
                &options,
            );
        }
        let mut report = semdiff_core::diff(languages, Path::new("."), &source, &args.pathspecs)?;
        if order == FileOrder::Dependency {
            let repository = Repository::of_diff(languages, Path::new("."), &source)?;
            semdiff_impact::order_by_dependency(&repository, &mut report)?;
            // As for `impact`: freeing the graph takes a while.
            std::mem::forget(repository);
        }
        if args.json {
            to_json(&report)?
        } else {
            semdiff_render::render_report(Path::new("."), &source, &report, &options)?
        }
    })
}
