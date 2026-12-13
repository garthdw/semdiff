# semdiff for Claude Code

This plugin opens a pane beside the chat with the repository's changes, listed by function, class and key. semdiff draws each diff. The pane refreshes after Claude edits a file or runs a command.

[Use semdiff in Claude Code](../../docs/claude-code.md) covers the installation, the pane and its setting.

## Change the plugin

| Path | Holds |
| --- | --- |
| `hooks/register.tsx` | The pane, the command and what refreshes them |
| `hooks/semdiff.ts` | The calls to semdiff, and what the pane shows from them |
| `hooks/repositories.ts` | The search for repositories that Claude's shell commands wrote to |
| `hooks/ansi.ts` | The conversion of semdiff's colours to styled text |
| `types/index.d.ts` | The values that the pane keeps for a session |

Check a change from the root of the repository with `just test-plugin`. To try it, start Claude Code with the plugin loaded from the checkout:

```sh
claude --plugin-dir plugins/claude-code
```

Raise `version` in `.claude-plugin/plugin.json` with each change to the plugin, or people who have it keep their old copy. CI checks this, except for changes to only the tests, this README or `tsconfig.json`.
