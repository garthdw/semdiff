---
title: Use semdiff in poorgit
description: Set up semdiff as poorgit's diff view, then stage entities and list consumers from it.
page_type: guide
weight: 50
---

# Use semdiff in poorgit

[poorgit](https://github.com/garthdw/poorgit) is a terminal UI for git. With semdiff as its diff view, you can stage a function or a single statement with one key.

## Prerequisites

- semdiff on your `PATH`. See [Installation](installation.md).
- poorgit:

  ```sh
  brew install garthdw/tap/poorgit
  ```

## Add semdiff to poorgit

1. Open poorgit's configuration file:
   - On Linux: `~/.config/poorgit/config.yml`.
   - On macOS: `~/Library/Application Support/poorgit/config.yml`, or `$XDG_CONFIG_HOME/poorgit/config.yml` if you set that variable.

2. Add semdiff as the first diff renderer, which makes it the default:

   ```yaml
   git:
     diffRenderers:
       - name: semdiff
         colorArg: never
         command: semdiff --pager --color=always --theme={{ colorScheme }} --width={{ width }}
         entityStageCommand: semdiff stage --entity {{ entity }} {% if units %}--unit {{ units }}{% endif %} {% if staged %}--staged --reverse{% endif %} -- {{ path }} {{ oldPath }}
         consumersCommand: semdiff impact --entity {{ entity }} --depth {{ depth }} --json
   ```

3. Start poorgit in a repository with changes, and select a changed file. The diff has semdiff's headings, and a margin that numbers the [change units](staging.md#change-units).

If you see git's plain diff instead, run `semdiff --version` in the same shell to check that poorgit can find it.

## Stage from the diff

Press `0` to focus the diff, then use these keys:

| Key | Action |
|-----|--------|
| `s` | Stages the selected entity, or unstages it in the staged pane. |
| `u` | Stages the selected change unit, or every unit in a range. |
| `a` | Switches between selecting lines, change units and entities. |
| `space` | Stages the selection. |
| `i` | Lists the [consumers](consumers.md) of the entity. `enter` opens one in your editor, and `d` goes further. |

poorgit shows semdiff's [warnings](staging.md#warnings) in the bar at the bottom.

## Change the context with poorgit's keys

In the setup above, poorgit's `{` and `}` keys have no effect on how many unchanged lines semdiff shows. To make them work, add semdiff as an external diff as well:

```yaml
    - name: semdiff-ext
      type: extDiff
      command: semdiff --color=always --theme={{ colorScheme }} --width={{ width }} --context={{ diffContext }}
      entityStageCommand: semdiff stage --entity {{ entity }} {% if units %}--unit {{ units }}{% endif %} {% if staged %}--staged --reverse{% endif %} -- {{ path }} {{ oldPath }}
      consumersCommand: semdiff impact --entity {{ entity }} --depth {{ depth }} --json
```

Press `|` in poorgit to switch between renderers.

## Settings that matter

| Setting | Why it is there |
|---------|-----------------|
| `colorArg: never` | Git's colours hide the lines that semdiff reads to find each file. |
| `--color=always` | poorgit reads semdiff's output through a pipe or a pseudo-terminal, where `auto` can turn colours off. |
| `--theme`, `--context` | They follow poorgit, and win over semdiff's config file. Remove them to use the [config file](configuration.md) instead. |
| `entityStageCommand` | Staging by entity and by unit needs it. A poorgit older than 0.4.0 has only `entityPatchCommand`: give it the same command with `semdiff patch` in place of `semdiff stage`. |
| `consumersCommand` | The list of consumers needs it. |

poorgit's [diff renderer guide](https://github.com/garthdw/poorgit/blob/main/docs/diff-renderers.md) describes every setting and template value.
