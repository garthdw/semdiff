---
title: semdiff
description: A diff viewer for git that shows which functions, classes and keys changed, and stages them one at a time.
page_type: overview
weight: 0
---

# semdiff

semdiff is a diff viewer for git that understands code. It parses both versions of a file, pairs up the functions, classes and methods, and shows what changed inside each one.

![A semdiff of a shopping cart: each changed function has its own heading, with only the changed words in colour](media/cart.png)

A line-based diff shows a renamed method as a deletion and an addition. semdiff shows it as one line: `removeItem → deleteItem, renamed`. Moves and reformatted code collapse in the same way, which leaves the changes that need reading.

## Getting started

1. [Install semdiff](installation.md).
2. Run `semdiff` in a git repository with unstaged changes.
3. Read [Reading a diff](reading-a-diff.md) to learn what each symbol means.

To stage changes from the diff, [set up poorgit](poorgit.md). To follow what an agent changes, [add semdiff to Claude Code](claude-code.md).

## Using semdiff

- [Installation](installation.md): Homebrew, prebuilt binaries and Cargo.
- [Reading a diff](reading-a-diff.md): the markers, headings and colours.
- [Staging](staging.md): how semdiff splits a change into pieces that you can stage.
- [Consumers](consumers.md): who uses the code you changed, and how far to trust the answer.
- [Use semdiff in poorgit](poorgit.md): the configuration and the keys.
- [Use semdiff in Claude Code](claude-code.md): a pane that lists what Claude changed.

## Reference

- [Configuration](configuration.md): the config file and choosing a file's language.
- [Command line](command-line.md): commands, flags and environment variables.
- [JSON output](json.md): the reports for scripts and editors.
- [Languages](languages.md): what counts as an entity in each language.

## Working on semdiff

- [Architecture](architecture.md): how semdiff works inside, and why.
- [Contributing](contributing/_index.md): the rendering rules, the tests and adding a language.
