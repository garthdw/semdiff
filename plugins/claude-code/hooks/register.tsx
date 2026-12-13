import { atom, read, update } from 'claude-code'
import type { EngineInterface, Register } from 'claude-code'

import type { FileRow, Scope, Selection, View } from '../types'
import { parseAnsi } from './ansi'
import { loadView } from './semdiff'

const PANE = { id: 'semdiff', title: 'semdiff' }
const SETTLE_MS = 300
const EDITING_TOOLS = ['Edit', 'Write', 'NotebookEdit', 'Bash']
const SCOPES: { scope: Scope; label: string; empty: string }[] = [
  { scope: 'uncommitted', label: 'Uncommitted', empty: 'No uncommitted changes.' },
  { scope: 'branch', label: 'Branch', empty: 'No changes since the default branch.' },
]
const STATUS_COLORS: Record<string, string> = {
  added: 'success',
  untracked: 'success',
  deleted: 'error',
  renamed: 'warning',
}

const selection = atom(
  { plugin: 'semdiff', key: 'selection' } as const,
  { folder: '.', scope: 'uncommitted', path: null } as Selection,
  { shape: 'selection-2' },
)
const view = atom({ plugin: 'semdiff', key: 'view' } as const, null as View | null, {
  shape: 'view-2',
})

let latestRefresh = 0

async function refresh($: EngineInterface) {
  const ticket = ++latestRefresh
  const loaded = await loadView($, await read($, selection)).catch(
    (error: unknown): View => ({
      root: null,
      files: [],
      hiddenFiles: 0,
      unmerged: [],
      body: null,
      error: error instanceof Error ? error.message : String(error),
    }),
  )

  // A slower, older load must not replace what a later one found.
  if (ticket === latestRefresh) await update($, view, () => loaded)
}

async function select($: EngineInterface, change: Partial<Selection>) {
  await update($, selection, current => ({ ...current, ...change }))
  await refresh($)
}

async function absoluteFolder($: EngineInterface, folder: string) {
  // `.` stays as it is, to follow a session that moves to another folder.
  if (folder === '.' || folder.startsWith('/')) return folder
  if (/^~(\/|$)/.test(folder)) return `${await $.env.get('HOME')}${folder.slice(1)}`

  return `${await $.session.cwd()}/${folder}`
}

let pending: { cancel: () => void } | undefined
function refreshSoon($: EngineInterface) {
  pending?.cancel()
  pending = $.clock.after(SETTLE_MS, async () => {
    const panes = await $.ui.panes()
    if (panes.some(pane => pane.id === PANE.id)) await refresh($)
  })
}

let hasOpened = false
async function openOnDesktop($: EngineInterface) {
  const surfaces = await $.session.surfaces()
  // The app can also attach to a terminal's session, where the pane would open too.
  if (hasOpened || !surfaces.includes('desktop') || surfaces.includes('terminal')) return

  // Set before the next wait, and kept, so attaching again leaves a closed pane closed.
  hasOpened = true
  const repository = await $.process.run(['git', 'rev-parse', '--show-toplevel'])
  if (repository.exitCode !== 0) return

  await $.ui.open(PANE)
  await refresh($)
}

export const register: Register = (on, { openOnDesktop: opensOnDesktop }) => {
  on('session.start', async ($, e, next) => {
    await $.command.register({
      name: 'semdiff',
      description: 'Show the changes by entity in a pane',
      argumentHint: '[folder]',
    })
    const started = await next(e)
    if (opensOnDesktop) await openOnDesktop($)
    // A reload, which `/cd` causes, keeps the pane open but drops the refresh it was due.
    refreshSoon($)

    return started
  })

  // The desktop app joins a session after it has started.
  on('session.attach', { surface: 'desktop' }, async ($, e, next) => {
    if (opensOnDesktop) await openOnDesktop($)

    return next(e)
  })

  on('command.run', { command: 'semdiff' }, async ($, e) => {
    const folder = e.args.trim()
    await $.ui.open(PANE)
    await select($, folder ? { folder: await absoluteFolder($, folder), path: null } : {})

    return { text: 'semdiff pane opened.' }
  })

  on('command.run', { command: 'cd' }, async ($, e, next) => {
    const ran = await next(e)
    // This hook still runs in the old folder; the timer's refresh reads the new one.
    refreshSoon($)

    return ran
  })

  on('tool.call', async ($, e, next) => {
    const ran = await next(e)
    if (EDITING_TOOLS.includes(e.tool)) refreshSoon($)

    return ran
  })

  on('turn.complete', ($, e, next) => {
    refreshSoon($)

    return next(e)
  })

  on('ui.render', { component: 'Pane', requestId: PANE.id }, async ($, e) => {
    const { Box, Button, Text } = $.ui.resolve(e)
    const selected = await read($, selection)
    const shown = await read($, view)
    const count = shown ? shown.files.length + shown.hiddenFiles : 0

    if (e.props.placement === 'widget') {
      return <Text>{count === 1 ? '1 file changed' : `${count} files changed`}</Text>
    }

    const fileCard = (file: FileRow) => {
      const isOpen = file.path === selected.path

      return (
        <Button
          key={`file:${file.path}`}
          label={file.path}
          plain
          onPress={() => select($, { path: isOpen ? null : file.path })}
        >
          <Box flexDirection="column">
            <Text wrap="truncate-start">
              <Text dimColor>{isOpen ? '▾ ' : '▸ '}</Text>
              <Text weight="semibold">
                {file.oldPath ? `${file.oldPath} → ${file.path}` : file.path}
              </Text>{' '}
              <Text color={STATUS_COLORS[file.status] ?? 'inactive'}>{file.status}</Text>
            </Text>
            {!isOpen &&
              file.entities.map(entity => (
                <Text dimColor wrap="truncate-end">
                  {`    ${entity.sign} ${entity.name}`}
                  {entity.line === null ? '' : ` L${entity.line}`}
                  {entity.note && ` (${entity.note})`}
                </Text>
              ))}
            {!isOpen && file.entityCount > file.entities.length && (
              <Text dimColor>{`    ${file.entityCount - file.entities.length} more`}</Text>
            )}
          </Box>
        </Button>
      )
    }

    const diff = (path: string) => {
      if (shown?.body?.path !== path) return <Text dimColor>Loading…</Text>

      return (
        <Box flexDirection="column">
          <Box mono flexDirection="column" overflowX="scroll">
            {parseAnsi(shown.body.text).map(spans => (
              <Text>
                {spans.length === 0
                  ? ' '
                  : spans.map(({ text, ...style }) => <Text {...style}>{text}</Text>)}
              </Text>
            ))}
          </Box>
          {shown.body.hiddenLines > 0 && (
            <Text dimColor>
              {`${shown.body.hiddenLines} more lines. Run semdiff in a terminal to see them all.`}
            </Text>
          )}
        </Box>
      )
    }

    return (
      <Box flexDirection="column" gap={1}>
        <Box key="root">
          <Text dimColor wrap="truncate-start">
            {shown?.root ?? selected.folder}
          </Text>
        </Box>
        <Box gap={1}>
          {SCOPES.map(({ scope, label }) => (
            <Button
              key={`scope:${scope}`}
              label={label}
              variant={scope === selected.scope ? 'primary' : 'secondary'}
              onPress={() => select($, { scope })}
            />
          ))}
          <Button key="refresh" label="Refresh" dimColor onPress={() => refresh($)} />
        </Box>
        {shown === null && <Text dimColor>Loading…</Text>}
        {shown?.error && <Text color="error">{shown.error}</Text>}
        {shown && shown.unmerged.length > 0 && (
          <Text color="warning">{`Merge conflicts: ${shown.unmerged.join(', ')}`}</Text>
        )}
        {shown && !shown.error && count === 0 && (
          <Text dimColor>{SCOPES.find(({ scope }) => scope === selected.scope)?.empty}</Text>
        )}
        {shown?.files.map(file => (
          <Box flexDirection="column">
            {fileCard(file)}
            {file.path === selected.path && diff(file.path)}
          </Box>
        ))}
        {shown && shown.hiddenFiles > 0 && (
          <Text dimColor>{`${shown.hiddenFiles} more files not shown.`}</Text>
        )}
      </Box>
    )
  })
}
