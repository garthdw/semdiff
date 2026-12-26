---
title: Command line
description: Every command, flag and environment variable that semdiff accepts.
page_type: reference
weight: 70
---

# Command line

```text
semdiff [OPTIONS] [<commit> | <from>..<to> | <from>...<to>] [-- <paths>...]
```

Without a command, semdiff shows a diff. Like git, it compares the working tree with the index unless you say otherwise.

| Example | Shows |
|---------|-------|
| `semdiff` | Unstaged changes. |
| `semdiff --staged` | Staged changes. |
| `semdiff HEAD~3` | Everything since that commit, with changes you haven't committed. |
| `semdiff main..feature` | The differences between two branches. |
| `semdiff main...feature` | What `feature` changed since it branched off `main`. |
| `semdiff --order=dependency main...feature` | The same, with the code that the other changes use first. |
| `semdiff -- src/` | Unstaged changes under `src/`. |

Also like git, semdiff compares files in the working tree as git would store them. It applies the line endings, the encoding and the clean filters that your configuration and `.gitattributes` set.

semdiff exits with 0 when it succeeds, whether or not there are changes. It exits with a different code and a message on stderr when it fails.

## Options

| Option | Default | Description |
|--------|---------|-------------|
| `--staged` | off | Compares the index with `HEAD`, or with the commit you name. |
| `-U`, `--context <n>` | `3` | Keeps `n` unchanged lines around each change. |
| `--color <when>` | `auto` | Colours the output `always`, `never` or only in a terminal (`auto`). |
| `--theme <theme>` | `dark` | Uses colours for a `dark` or `light` background. |
| `--emphasis`, `--no-emphasis` | on | Gives changed words a background, or only colours their text. |
| `--syntax <mode>`, `--no-syntax` | `added` | Syntax-highlights `added` (new files, added entities and context), `all` (also changed lines with red/green backgrounds), `faded` (no backgrounds, faded red strikethrough removals, dimmed unchanged syntax on `~` lines) or `off`. |
| `--changed-lines <order>` | `removed-first` | Puts removed lines above the lines that replace them, or below them with `added-first`. |
| `--icons <set>` | `plain` | Uses `plain` symbols, or `nerd` for Nerd Font icons. |
| `--images <mode>` | `auto` | Draws images with `kitty` graphics, as coloured `blocks` or `never`. |
| `--order <order>` | `path` | Orders files by `path`, or by [`dependency`](reading-a-diff.md#the-order-of-files). Not with `--pager` or `--stdin`. |
| `--width <n>` | `$COLUMNS`, or `120` | Wraps the list of entities at the top of a file to `n` columns. |
| `--no-header` | off | Leaves out the line that names each file, and its list of entities. |
| `--config <path>` | see [Configuration](configuration.md#file-location) | Reads this config file. |
| `--json` | off | Prints a [JSON report](json.md#diff-report) instead of text. |
| `--pager` | off | Reads a diff made by git on stdin. See [Input from other programs](#input-from-other-programs). |
| `--stdin` | off | Reads both versions of one file on stdin. See [Input from other programs](#input-from-other-programs). |

## Input from other programs

**A diff from git.** With `--pager`, semdiff reads the output of `git diff` or `git show` and renders the files in it. It passes everything else through, such as the commit message, and colours the bars of a `--stat`. Git's colours must be off:

```sh
git show HEAD --color=never | semdiff --pager
```

**A call from git.** When git runs semdiff as an external diff, semdiff recognises git's arguments and renders that pair of files:

```sh
GIT_EXTERNAL_DIFF="semdiff --color=always" git diff
```

**Two versions of a file.** With `--stdin`, semdiff reads a JSON object, for callers such as editors that hold the text in memory. Use `null` for a version that doesn't exist. The path decides the language, and nothing needs to exist on disk:

```sh
printf '%s' '{"path": "a.py", "old": "x = 1\n", "new": "x = 2\n"}' | semdiff --stdin
```

## semdiff entities

```text
semdiff entities --json [--staged] -- <path> [<old-path>]
```

Lists the changed entities of a file with their [change units](staging.md#change-units), as a [JSON report](json.md#entities-report). Use it to find the IDs and numbers that `semdiff stage` takes. For a staged rename, give both paths.

## semdiff stage

```text
semdiff stage --entity <id> [--unit <n>...] [--staged --reverse] -- <path> [<old-path>]
```

Stages one entity, or some of its change units, by writing the index. With `--staged --reverse`, it unstages them:

```sh
semdiff stage --entity 'src/cart.ts::class::Cart::addItem' --unit 2 -- src/cart.ts
```

The index ends up as `git apply --cached` would leave it with the patch from `semdiff patch`. Like `git apply`, `stage` fails when another process holds `index.lock`, or when the file changed in the index since semdiff read it. For an index in version 4, or one that holds resolve-undo data from a resolved conflict, it runs `git apply --cached` itself, as semdiff can't yet write those.

It prints nothing on success. [Warnings](staging.md#warnings) and `also stages:` lines go to stderr. IDs and unit numbers can change after each change you stage, so list them again before the next one.

## semdiff patch

```text
semdiff patch --entity <id> [--unit <n>...] [--staged] [--reverse] -- <path> [<old-path>]
```

Deprecated for staging: use [`semdiff stage`](#semdiff-stage), which writes the index without a patch. A later release removes `patch`.

Prints a patch that stages one entity, or some of its change units. Apply it with `git apply --cached`:

```sh
semdiff patch --entity 'src/cart.ts::class::Cart::addItem' --unit 2 -- src/cart.ts \
  | git apply --cached
```

| Flags | The patch |
|-------|-----------|
| none | Stages the change. |
| `--staged --reverse` | Unstages it. Apply this with plain `git apply --cached` too. |
| `--reverse` | Discards it from the working tree. Apply this with `git apply`. |

The patch goes to stdout. [Warnings](staging.md#warnings) and `also stages:` lines go to stderr. IDs and unit numbers can change after each patch you apply, so list them again before the next one.

## semdiff impact

```text
semdiff impact --entity <id> [--depth <n>] --json
semdiff impact --diff [<range>] [--staged] [--depth <n>] --json
semdiff impact --warm
```

Lists the [consumers](consumers.md) of an entity as a [JSON report](json.md#impact-report). With `--diff`, it reports on every entity that the diff changes.

| Option | Default | Description |
|--------|---------|-------------|
| `--depth <n>` | `1` | Follows consumers of consumers up to `n` steps. `0` sets no limit. |
| `--warm` | off | Prepares the counts that appear in headings, and prints nothing. |

For a range such as `main...feature`, consumers come from the last commit of the range, so you don't need to check it out. Otherwise they come from your working tree, also with `--staged` or a single commit.

## semdiff config

| Command | Description |
|---------|-------------|
| `semdiff config init` | Writes a config file with every setting commented out, and prints its path. It keeps a file that exists, unless you pass `--force`. |
| `semdiff config init --print` | Prints that file instead of writing it. |
| `semdiff config migrate` | Adds the settings that your config file doesn't have yet, commented out. |

## Environment variables

| Variable | Description |
|----------|-------------|
| `SEMDIFF_CONFIG` | The config file to read, unless you pass `--config`. |
| `SEMDIFF_NO_WARM` | When set, semdiff doesn't count consumers in the background. |
| `SEMDIFF_GRAPHICS` | Set it to `kitty` if the program that shows semdiff's output supports kitty graphics. |
| `COLUMNS` | The default for `--width`. |
| `OSC1717` | Set it to `V1` to add [row records](contributing/row-records.md) for programs such as poorgit. |
