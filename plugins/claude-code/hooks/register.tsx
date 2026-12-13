import { atom, read, update } from 'claude-code'
import type { EngineInterface, Register } from 'claude-code'

import type { FileRow, Repository, Scope, Selection, View } from '../types'
import { parseAnsi, splitIndent } from './ansi'
import type { Span } from './ansi'
import { expandHome, parentFolder, repositoriesWritten, repositoryRoot } from './repositories'
import { BASE_BRANCHES, loadPlainRows, loadView, rowsSelected } from './semdiff'

const PANE = { id: 'semdiff', title: 'semdiff' }
const SETTLE_MS = 300
// A deeper indent would leave wrapped code too little room in a narrow pane.
const MAX_INDENT = 24
const EDITING_TOOLS = ['Edit', 'Write', 'NotebookEdit', 'Bash']
const SCOPES: { value: Scope; label: string; empty: string }[] = [
  { value: 'branch', label: 'Default branch', empty: 'No changes since the default branch.' },
  { value: 'uncommitted', label: 'Last commit', empty: 'No uncommitted changes.' },
]
const STATUS_COLORS: Record<string, string> = {
  added: 'success',
  untracked: 'success',
  deleted: 'error',
  renamed: 'warning',
}

const selection = atom(
  { plugin: 'semdiff', key: 'selection' } as const,
  { root: null, scope: 'branch', path: null } as Selection,
  { shape: 'selection-4' },
)
const view = atom({ plugin: 'semdiff', key: 'view' } as const, null as View | null, {
  shape: 'view-4',
})

// The other repositories that have a tab, or had one that was closed.
const repositories = atom({ plugin: 'semdiff', key: 'repositories' } as const, [] as Repository[], {
  shape: 'repositories-1',
})

const nameOf = (root: string) => root.split('/').at(-1) ?? root

let latestRefresh = 0

async function refresh($: EngineInterface) {
  const ticket = ++latestRefresh
  const loaded = await loadView($, await read($, selection)).catch(
    (error: unknown): View => ({
      root: null,
      sessionRoot: null,
      files: [],
      hiddenFiles: 0,
      unmerged: [],
      isBaseMissing: false,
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

async function showRepository($: EngineInterface, root: string) {
  if (root === (await repositoryRoot($, '.'))) return select($, { root: null, path: null })

  await update($, repositories, known => [
    ...known.filter(one => one.root !== root),
    { root, isClosed: false },
  ])
  await select($, { root, path: null })
}

async function closeRepository($: EngineInterface, root: string) {
  await update($, repositories, known =>
    known.map(one => (one.root === root ? { root, isClosed: true } : one)),
  )
  if ((await read($, selection)).root === root) await select($, { root: null, path: null })
}

// A closed tab stays closed, so that Claude's next edit doesn't bring it back.
const addRepositories = ($: EngineInterface, roots: string[]) =>
  update($, repositories, known => [
    ...known,
    ...roots
      .filter(root => !known.some(one => one.root === root))
      .map(root => ({ root, isClosed: false })),
  ])

async function addRepositoriesWritten($: EngineInterface, command: string, since: number) {
  const known = (await read($, repositories)).map(({ root }) => root)
  const written = await repositoriesWritten($, command, since, known)
  if (written.length > 0) await addRepositories($, written)
}

async function addToChat($: EngineInterface, file: FileRow, shown: View) {
  const path = shown.root === shown.sessionRoot ? file.path : `${shown.root}/${file.path}`
  const selected = await $.ui.selection()
  const coloured = parseAnsi(shown.body?.text ?? '').map(spans =>
    spans.map(span => span.text).join(''),
  )
  const range = selected ? rowsSelected(coloured, selected.text) : null
  // Without colours, a row can't show which words are old, so quote semdiff's plain output.
  const rows = range
    ? (await loadPlainRows($, await read($, selection), file)).slice(range.first, range.last + 1)
    : []
  const quote = rows.length > 0 ? `:\n\`\`\`diff\n${rows.join('\n')}\n\`\`\`\n` : ' '

  await $.prompt.fill({ text: `\`${path}\`${quote}`, mode: 'insert' })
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
  if ((await repositoryRoot($, '.')) === null) return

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
    if (folder) {
      const root = await repositoryRoot($, expandHome(folder, (await $.env.get('HOME')) ?? '~'))
      if (root === null) return { text: `${folder} is not in a git repository.` }

      await $.ui.open(PANE)
      await showRepository($, root)
    } else {
      await $.ui.open(PANE)
      await refresh($)
    }

    return { text: 'semdiff pane opened.' }
  })

  on('command.run', { command: 'cd' }, async ($, e, next) => {
    const ran = await next(e)
    // This hook still runs in the old folder; the timer's refresh reads the new one.
    refreshSoon($)

    return ran
  })

  on('tool.call', async ($, e, next) => {
    const since = e.tool === 'Bash' ? await $.clock.now() : 0
    const ran = await next(e)
    if (EDITING_TOOLS.includes(e.tool)) refreshSoon($)

    if (e.tool === 'Edit' || e.tool === 'Write') {
      const root = await repositoryRoot($, parentFolder(e.file_path))
      if (root !== null) await addRepositories($, [root])
    } else if (e.tool === 'Bash') {
      // The search runs git several times, which shouldn't hold up the command's result.
      $.clock.after(0, () => addRepositoriesWritten($, e.command, since))
    }

    return ran
  })

  on('turn.complete', ($, e, next) => {
    refreshSoon($)

    return next(e)
  })

  on('ui.render', { component: 'Pane', requestId: PANE.id }, async ($, e) => {
    const { Box, Button, Select, Text } = $.ui.resolve(e)
    const selected = await read($, selection)
    const shown = await read($, view)
    const others = (await read($, repositories)).filter(
      ({ root, isClosed }) => !isClosed && root !== shown?.sessionRoot,
    )
    const count = shown ? shown.files.length + shown.hiddenFiles : 0

    const shownScope = shown?.isBaseMissing ? 'uncommitted' : selected.scope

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

    const styled = (spans: Span[]) => (
      <Text>
        {spans.length === 0
          ? ' '
          : spans.map(({ text, ...style }) => <Text {...style}>{text}</Text>)}
      </Text>
    )

    const tab = (root: string | null, name: string) => (
      <Button
        key={`tab:${root ?? 'session'}`}
        label={name}
        variant={root === selected.root ? 'primary' : 'secondary'}
        onPress={() => select($, { root, path: null })}
      />
    )

    const diff = (file: FileRow) => {
      if (shown?.body?.path !== file.path) return <Text dimColor>Loading…</Text>

      return (
        <Box flexDirection="column">
          <Box>
            <Button key="add-to-chat" label="Add to chat" onPress={() => addToChat($, file, shown)} />
          </Box>
          <Box mono flexDirection="column">
            {parseAnsi(shown.body.text).map(spans => {
              const [indent, code] = splitIndent(spans, MAX_INDENT)

              return (
                <Box>
                  {indent.length > 0 && <Box flexShrink={0}>{styled(indent)}</Box>}
                  <Box flexGrow={1} flexShrink={1} minWidth={0}>
                    {styled(code)}
                  </Box>
                </Box>
              )
            })}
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
        {others.length > 0 && (
          <Box flexWrap="wrap" columnGap={2}>
            {tab(null, shown?.sessionRoot ? nameOf(shown.sessionRoot) : 'Session')}
            {others.map(({ root }) => (
              <Box>
                {tab(root, nameOf(root))}
                <Button
                  key={`close:${root}`}
                  label={`Close ${nameOf(root)}`}
                  plain
                  dimColor
                  onPress={() => closeRepository($, root)}
                >
                  {' ✕'}
                </Button>
              </Box>
            ))}
          </Box>
        )}
        <Box gap={1}>
          <Box key="root" flexShrink={1} minWidth={0}>
            <Text dimColor wrap="truncate-start">
              {shown?.root ?? selected.root ?? ''}
            </Text>
          </Box>
          <Button key="refresh" label="Refresh" dimColor onPress={() => refresh($)} />
        </Box>
        <Select
          key="scope"
          label="Compare with"
          options={SCOPES.map(({ value, label }) => ({ value, label }))}
          value={selected.scope}
          onSelect={value => select($, { scope: value === 'branch' ? 'branch' : 'uncommitted' })}
        />
        {shown === null && <Text dimColor>Loading…</Text>}
        {shown?.error && <Text color="error">{shown.error}</Text>}
        {shown && shown.unmerged.length > 0 && (
          <Text color="warning">{`Merge conflicts: ${shown.unmerged.join(', ')}`}</Text>
        )}
        {shown && !shown.error && count === 0 && (
          <Text dimColor>{SCOPES.find(({ value }) => value === shownScope)?.empty}</Text>
        )}
        {shown?.isBaseMissing && (
          <Text dimColor>
            {`No default branch found, so this shows uncommitted changes. Looked for ${BASE_BRANCHES.join(', ')}.`}
          </Text>
        )}
        {shown?.files.map(file => (
          <Box flexDirection="column">
            {fileCard(file)}
            {file.path === selected.path && diff(file)}
          </Box>
        ))}
        {shown && shown.hiddenFiles > 0 && (
          <Text dimColor>{`${shown.hiddenFiles} more files not shown.`}</Text>
        )}
      </Box>
    )
  })
}
