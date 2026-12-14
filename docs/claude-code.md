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

3. Start a new session in a git repository with changes, and run `/semdiff`. The pane opens with the changed files. Run `/semdiff` again to close it.

A plugin that you install in the terminal also loads in the desktop app's local sessions.

## Read the changes

Each file lists up to six changed entities. Select a file to open its diff, and select it again to close the diff. [Reading a diff](reading-a-diff.md) explains the symbols. Long lines wrap.

**Compare with** sets what the pane compares the working tree with:

| Choice | Compares with |
|--------|---------------|
| **Default branch** | The commit where the branch left the default branch. The pane starts with this choice. |
| **Last commit** | `HEAD`, which shows uncommitted changes. |

In a repository without a default branch, the pane compares with the last commit and says so. Both comparisons include untracked files. The pane refreshes by itself after Claude edits a file or runs a command. Press **Refresh** after you edit a file yourself.

The pane shows up to 150 files, and 800 lines of each diff. To read the rest, run `semdiff` in a terminal.

## Ask Claude about a change

1. Open a file's diff, and point at the entity that you want to ask about.
2. Press **Add to chat** on the entity's heading. The message box gets the file's path and a quote of that entity's changes.

To quote other lines, select them and press **Add to chat** above the diff. Without a selection, that button adds only the path. A new file's diff has no headings, so select the lines there.

## Work with several repositories

The pane starts with the repository that the session is in. When you move the session with `/cd`, the pane follows.

When Claude changes a file in another repository or worktree, the pane adds a tab for it. It leaves out repositories in Claude's scratchpad, the session's folder for temporary files. To add a tab yourself, pass a folder:

```text
/semdiff ~/projects/shop
```

To close a tab, press its **✕**. It stays closed until you pass its folder to `/semdiff` again. The session's own repository has the **session** label. You can't close its tab. To return to it, select the tab or run `/semdiff .`.

After you or Claude delete a repository or worktree, its tab goes away at the next refresh.

For a shell command, the pane looks only in the repositories whose folders the command names. It misses a repository that a script writes to, and a command that runs in the background.

## Change the colours

The pane uses the colours and the other settings in semdiff's [config file](configuration.md). If Claude Code has a light theme, set `theme = "light"` there.

## Open the pane automatically

In the desktop app, the pane can open when a session starts in a git repository. To turn this on, install the plugin with its setting:

```sh
claude plugin install semdiff@semdiff --config openOnDesktop=true
```

In the terminal, the pane opens only when you run `/semdiff`.
