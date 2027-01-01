---
title: Configuration
description: Every setting in semdiff's config file, and how a repository chooses a file's language.
page_type: reference
weight: 60
---

# Configuration

semdiff works without a config file. To create one and open it in your editor, run:

```sh
$EDITOR "$(semdiff config init)"
```

The new file holds every setting, commented out, so nothing changes until you uncomment a line. Command-line flags win over the file.

## File location

semdiff reads the first of these that applies:

1. The path given with `--config`.
2. The path in `$SEMDIFF_CONFIG`, unless it is empty.
3. `$XDG_CONFIG_HOME/semdiff/config.toml`.
4. `~/.config/semdiff/config.toml`.

A path you name yourself must exist. If a default file is missing, semdiff uses its defaults. An unknown setting or an invalid value is an error that names the file and the setting.

## Display

These settings go at the top of the file, before any `[table]`:

| Setting | Default | Flag | Description |
|---------|---------|------|-------------|
| `theme` | `"dark"` | `--theme` | Colours for a `"dark"` or `"light"` background. |
| `context` | `3` | `--context` | Unchanged lines to keep around each change. |
| `icons` | `"plain"` | `--icons` | Symbols in a file's list of entities. `"nerd"` needs a [Nerd Font](https://www.nerdfonts.com). |
| `emphasis` | `true` | `--emphasis`, `--no-emphasis` | Gives changed words a coloured background. With `false`, only their text has a colour, and an edited line joins the `-` and `+` lines around it. |
| `syntax` | `"added"` | `--syntax`, `--no-syntax` | `"off"`, `"added"` (new files, added entities and context lines), `"all"` (also changed lines with red/green backgrounds), or `"faded"` (no backgrounds, faded red strikethrough removals, dimmed unchanged syntax on `~` lines). |
| `changed_lines` | `"removed-first"` | `--changed-lines` | `"added-first"` puts `+` lines above the `-` lines that they replace. |
| `order` | `"path"` | `--order` | `"dependency"` puts the files that the other changes use first. See [The order of files](reading-a-diff.md#the-order-of-files). |

## Try the settings

On the site, change the settings below the example to see their effect, then copy the lines into your config file. If the file already has a `[colors]` table, add the colours to that one. The example is the change from the [home page](_index.md):

```semdiff {settings=true}
src/cart.ts · TypeScript · 9 entities

  ↕ Cart › clear   → Cart › removeItem⇢deleteItem   ≡ Cart › total

── module L1–2
  import { Item } from "./item";
~ import { log{+, warn+} } from "./log";

── L4–6
~ export function formatPrice(cents: number{+, currency = "$"+}): string {
~   return {+currency+}[-"$"-] + (cents / 100).toFixed(2);
  }

── L8–10 deleted
- export function legacyTotal(items: Item[]): number {
-   return items.reduce((sum, item) => sum + item.price, 0);
- }

── Cart › clear moved L35 → L11, unchanged

── Cart L15–22
~   addItem(item: Item{+, quantity = 1+}): void {
~     if ([-item.-]quantity <= 0) {
-       throw new Error("invalid quantity");
+       warn("invalid quantity for " + item.name);
+       return;
      }
~     this.items.push({+{ ...+}item{+, quantity }+});
~     log("added "[- + item.name-]);
    }

── Cart › removeItem → deleteItem L24–26 renamed, body unchanged
── Cart › total L28–32 formatting only

── Cart L34–40
    summary(): string {
‹     const names = this.items.map((item) => item.name);
      if (this.items.length === 0) {
        return "empty";
      }
›     const names = this.items.map((item) => item.name);
      return names.join(", ");
    }

── Cart L42–44 added
+   isEmpty(): boolean {
+     return this.items.length === 0;
+   }
```

## Languages

In the `[languages]` table, set a language to `false` to show its files as plain line diffs:

```toml
[languages]
python = false
```

[Languages](languages.md) lists the names.

## Colours

Each setting in the `[colors]` table replaces one of the theme's colours, written as `"#rrggbb"`:

| Setting | Dark theme | Applies to |
|---------|------------|------------|
| `removed_foreground` | `#ff9999` | Text of removed lines, and the `~` of a line that only lost text. |
| `removed_background` | `#8b1c1c` | Background of removed lines (with `syntax = "all"`). |
| `removed_emphasis` | `#a3303c` | Background of removed words. |
| `added_foreground` | `#98e098` | Text of added lines. |
| `added_background` | `#2b5637` | Background of added lines (with `syntax = "all"`). |
| `added_emphasis` | `#2e8b4a` | Background of added words. |
| `mixed_foreground` | `#ff9e57` | The `~` of a line that both lost and gained text. |
| `moved_foreground` | `#e5c07b` | Moved lines, and the heading of a moved entity. |
| `renamed_foreground` | `#56b6c2` | The heading of a renamed entity. |

## Collapsing

The `[collapse]` table decides which entities shrink to a heading or a single line:

| Setting | Default | Description |
|---------|---------|-------------|
| `renamed` | `true` | Entities whose name changed and nothing else. |
| `formatting` | `true` | Entities whose formatting changed and nothing else. |
| `moved` | `true` | Entities that moved without changing. |
| `deleted` | `false` | Deleted entities, shown as their first line and a line count. |

## Updating the file

`semdiff config migrate` adds the settings that your file doesn't have yet, such as those from a newer version of semdiff. It adds them commented out, lists them, and changes nothing else.

## The whole file

This is the file that `semdiff config init` writes:

```toml
# semdiff config. Uncomment a line to change it; command-line flags override it.

# theme = "dark"          # dark | light (as --theme)
# context = 3             # unchanged lines kept around each change (as -U)
# icons = "plain"         # plain | nerd: file header change symbols; nerd needs a Nerd Font
# emphasis = true         # false: changed tokens take their line's colour, not a background
# order = "path"          # path | dependency (as --order): dependency puts files that the other changes use first; not for a diff on stdin
# changed_lines = "removed-first"   # removed-first | added-first (as --changed-lines): which side of a change comes first
# syntax = "added"        # off | added | all | faded (as --syntax): added highlights new files, added entities and context; all also highlights changed lines with red/green backgrounds; faded drops backgrounds and fades removed lines

[languages]               # turn off a compiled-in language: it is diffed as plain lines
# python = false          # typescript, tsx, javascript, flow, rust, go, python, lua, json, yaml, markdown, ferric-content, toml, css, html, swift, shell, csharp, cpp, just, make, wgsl, dockerfile

[colors]                  # #rrggbb, replaces the theme's colour
# removed_foreground = "#ff9999"   # tint of removed lines
# removed_background = "#8b1c1c"   # background of removed lines (with syntax = "all")
# removed_emphasis = "#a3303c"     # background of removed tokens
# added_foreground = "#98e098"
# added_background = "#2b5637"     # background of added lines (with syntax = "all")
# added_emphasis = "#2e8b4a"
# mixed_foreground = "#ff9e57"     # `~` of a line that both lost and gained text
# moved_foreground = "#e5c07b"     # moved lines; header words of a move
# renamed_foreground = "#56b6c2"   # header words of a rename

[collapse]                # true shows one line instead of the body
# renamed = true          # rename-only entities: the header line
# formatting = true       # formatting-only entities
# moved = true            # move-only entities in their parent
# deleted = false         # deleted entities: their first line and a line count
```

## Choosing a file's language

semdiff picks a language by file extension, or by file name for files such as `justfile` and `Makefile`. Any other file without an extension, such as `bin/deploy`, takes the language of the program its `#!` line runs: `sh`, `bash` or `dash` for Shell, `python` for Python, `node` for JavaScript, `lua` or `luajit` for Lua, `just` for Just, `make` or `gmake` for Make. A repository can override both in its `.gitattributes`:

```gitattributes
*.conf        semdiff=yaml
*.jsonc       linguist-language=JSON
generated/**  -semdiff
```

| Attribute | Effect |
|-----------|--------|
| `semdiff=<name>` | Uses that language, by its name in [Languages](languages.md). |
| `linguist-language=<name>` | Uses the language GitHub shows, if semdiff supports it. `semdiff` wins when a file has both. |
| `-semdiff` | Goes back to the file name or extension, or the `#!` line. |

semdiff reports an unknown `semdiff` name on stderr, and then uses the file name or extension. It reads the `.gitattributes` files in your working tree, `.git/info/attributes` and the file named by `core.attributesFile`.
