---
title: Use semdiff in Claude Code
description: Add a pane to Claude Code that lists changes by entity and refreshes as Claude edits.
page_type: guide
weight: 55
---

# Use semdiff in Claude Code

[Claude Code](https://code.claude.com/docs) is a coding agent. With semdiff's plugin, a pane beside the chat lists the entities that changed, in the terminal and in the desktop app.

## Prerequisites

- semdiff on your `PATH`. See [Installation](installation.md).
- Claude Code. CI tests the plugin with version 2.1.346.

## Install the plugin

1. Add this repository as a marketplace. `--sparse` leaves out semdiff's source code:

   ```sh
   claude plugin marketplace add garthdw/semdiff --sparse .claude-plugin plugins
   ```

2. Install the plugin:

   ```sh
   claude plugin install semdiff@semdiff
   ```

3. Start a new session in a git repository with changes, and run `/semdiff`. The pane opens with the changed files.

A plugin that you install in the terminal also loads in the desktop app's local sessions.

## Read the changes

Each file lists up to six changed entities. Select a file to open its diff, and select it again to close the diff. [Reading a diff](reading-a-diff.md) explains the symbols.

| Button | Action |
|--------|--------|
| **Uncommitted** | Compares the working tree with the last commit. |
| **Branch** | Compares the working tree with the commit where the branch left the default branch. |
| **Refresh** | Reads the changes again. |

Both comparisons include untracked files. The pane refreshes by itself after Claude edits a file or runs a command. Press **Refresh** after you edit a file yourself.

The pane shows up to 150 files, and 800 lines of each diff. To read the rest, run `semdiff` in a terminal.

## Show another repository

The pane shows the repository that the session is in, and names it at the top. When you move the session with `/cd`, the pane follows. To show a repository without moving the session, such as a worktree, pass its folder:

```text
/semdiff ~/projects/shop
```

The pane stays on that repository for the rest of the session. To return to the session's own repository, run `/semdiff .`.

## Change the colours

The pane uses the colours and the other settings in semdiff's [config file](configuration.md). If Claude Code has a light theme, set `theme = "light"` there.

## Open the pane automatically

In the desktop app, the pane can open when a session starts in a git repository. To turn this on, install the plugin with its setting:

```sh
claude plugin install semdiff@semdiff --config openOnDesktop=true
```

In the terminal, the pane opens only when you run `/semdiff`.
