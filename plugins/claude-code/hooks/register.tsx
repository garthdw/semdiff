import { atom, read, update } from 'claude-code'
import type { EngineInterface, Register } from 'claude-code'

import type { EntityRow, FileRow, Repository, Scope, Selection, View } from '../types'
import { parseAnsi, splitIndent } from './ansi'
import type { Span } from './ansi'
import { expandHome, parentFolder, repositoriesWritten, repositoryRoot } from './repositories'
import { BASE_BRANCHES, loadPlainRows, loadView, rowsSelected, sectionsOf } from './semdiff'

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
const TRANSLUCENT = '#80808033'
const TRANSPARENT = '#0000'
const SIGN_COLORS: Record<string, string> = { '+': 'success', '-': 'error' }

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

function splitLast(text: string, separator: string) {
  const start = text.lastIndexOf(separator)
  const end = start === -1 ? 0 : start + separator.length

  return [text.slice(0, end), text.slice(end)] as const
}

const nameOf = (path: string) => splitLast(path, '/')[1]

// Claude deletes clones and worktrees that it has finished with.
async function dropDeletedRepositories($: EngineInterface) {
  const open = (await read($, repositories)).filter(({ isClosed }) => !isClosed)
  // A worktree's `.git` is a file, so this doesn't ask for a folder.
  const exists = await Promise.all(open.map(({ root }) => $.fs.exists(`${root}/.git`)))
  const deleted = open.filter((_, index) => !exists[index]).map(({ root }) => root)
  if (deleted.length === 0) return

  await update($, repositories, known => known.filter(({ root }) => !deleted.includes(root)))
  await update($, selection, current =>
    current.root !== null && deleted.includes(current.root)
      ? { ...current, root: null, path: null }
      : current,
  )
}

async function loadSelected($: EngineInterface) {
  await dropDeletedRepositories($)

  return loadView($, await read($, selection))
}

let latestRefresh = 0

async function refresh($: EngineInterface) {
  const ticket = ++latestRefresh
  const loaded = await loadSelected($).catch(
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
async function addRepositories($: EngineInterface, roots: string[]) {
  const { scratchpadDir } = await $.session.info()
  const lasting = roots.filter(
    root => scratchpadDir === undefined || !`${root}/`.startsWith(`${scratchpadDir}/`),
  )

  await update($, repositories, known => [
    ...known,
    ...lasting
      .filter(root => !known.some(one => one.root === root))
      .map(root => ({ root, isClosed: false })),
  ])
}

async function addRepositoriesWritten($: EngineInterface, command: string, since: number) {
  const known = (await read($, repositories)).map(({ root }) => root)
  const written = await repositoriesWritten($, command, since, known)
  if (written.length > 0) await addRepositories($, written)
}

const textOf = (spans: Span[]) => spans.map(span => span.text).join('')

async function fillPrompt($: EngineInterface, file: FileRow, shown: View, rows: string[]) {
  const path = shown.root === shown.sessionRoot ? file.path : `${shown.root}/${file.path}`
  const text = rows.join('\n').trimEnd()

  await $.prompt.fill({
    text: `\`${path}\`${text ? `:\n\`\`\`diff\n${text}\n\`\`\`\n` : ' '}`,
    mode: 'insert',
  })
}

// Without colours, a row can't show which words are old, so quotes use semdiff's plain output.
async function quoteSelection($: EngineInterface, file: FileRow, shown: View) {
  const selected = await $.ui.selection()
  const range = selected
    ? rowsSelected(parseAnsi(shown.body?.text ?? '').map(textOf), selected.text)
    : null
  const rows = range ? await loadPlainRows($, await read($, selection), file) : []

  await fillPrompt($, file, shown, range ? rows.slice(range.first, range.last + 1) : [])
}

async function quoteSection($: EngineInterface, file: FileRow, shown: View, first: number) {
  // The pane can cut off a long section's end, so find it again in the full diff.
  const rows = await loadPlainRows($, await read($, selection), file)
  const section = sectionsOf(rows).find(one => one.first === first)

  await fillPrompt($, file, shown, rows.slice(first, section?.end))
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
      description: 'Show or hide the changes by entity in a pane',
      argumentHint: '[folder]',
      immediate: true,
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
    } else if ((await $.ui.panes()).some(pane => pane.id === PANE.id && pane.isShown)) {
      await $.ui.close({ id: PANE.id })
    } else {
      await $.ui.open(PANE)
      await refresh($)
    }

    return {}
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
    const changedFiles = count === 1 ? '1 file changed' : `${count} files changed`
    if (e.props.placement === 'widget') return <Text>{changedFiles}</Text>

    const isDesktop = e.surface === 'desktop'
    const tileColor = isDesktop ? TRANSLUCENT : 'userMessageBackground'
    const tile = (isSelected: boolean) => ({
      // The desktop app rounds only a Box that has a border, and draws a Button's hover itself.
      // In a terminal, a border would add two rows.
      ...(isDesktop
        ? { borderStyle: 'round', borderColor: isSelected ? 'promptBorder' : TRANSPARENT }
        : { hover: { backgroundColor: tileColor } }),
      ...(isSelected && { backgroundColor: tileColor }),
    })
    // This goes inside a Button, so that its focus ring and hover cover the whole tile.
    const tilePadding = { paddingX: 'sm', paddingY: 'xs' } as const

    const entityRow = ({ sign, name, line, note }: EntityRow) => {
      const [parents, own] = splitLast(name, ' › ')

      return (
        <Text wrap="truncate-end">
          <Text color={SIGN_COLORS[sign] ?? 'warning'}>{sign}</Text> <Text dimColor>{parents}</Text>
          {own}
          <Text dimColor>
            {line === null ? '' : ` L${line}`}
            {note && ` (${note})`}
          </Text>
        </Text>
      )
    }

    const fileCard = (file: FileRow) => {
      const isOpen = file.path === selected.path
      const [folder, name] = splitLast(file.path, '/')

      return (
        <Button
          key={`file:${file.path}`}
          label={file.path}
          plain
          onPress={() => select($, { path: isOpen ? null : file.path })}
        >
          <Box key="tile" flexDirection="column" {...tile(isOpen)} {...tilePadding}>
            <Text wrap="truncate-end">
              <Text dimColor>{isOpen ? '▾ ' : '▸ '}</Text>
              <Text weight="semibold">{name}</Text>{' '}
              <Text color={STATUS_COLORS[file.status] ?? 'inactive'}>{file.status}</Text>{' '}
              <Text dimColor size="footnote">
                {folder}
                {file.oldPath && ` from ${file.oldPath}`}
              </Text>
            </Text>
            {!isOpen && file.entities.length > 0 && (
              <Box flexDirection="column" paddingLeft={2}>
                {file.entities.map(entityRow)}
                {file.entityCount > file.entities.length && (
                  <Text dimColor>{`${file.entityCount - file.entities.length} more`}</Text>
                )}
              </Box>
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

    const tab = (root: string | null, name: string) => {
      const isSelected =
        root === selected.root || (root === null && selected.root === shown?.sessionRoot)

      return (
        <Box key={`tile:${root ?? 'session'}`} padding={0} {...tile(isSelected)}>
          <Button
            key={`tab:${root ?? 'session'}`}
            label={root === null ? `${name} session` : name}
            plain
            onPress={() => select($, { root, path: null })}
          >
            <Box alignItems="center" columnGap="xs" {...tilePadding}>
              <Text weight={isSelected ? 'semibold' : 'regular'} dimColor={!isSelected}>
                {name}
              </Text>
              {root === null && (
                <Text dimColor size="footnote">
                  session
                </Text>
              )}
            </Box>
          </Button>
          {root !== null && (
            <Button
              key={`close:${root}`}
              label={`Close ${name}`}
              plain
              onPress={() => closeRepository($, root)}
            >
              <Box {...tilePadding}>
                <Text dimColor>✕</Text>
              </Box>
            </Button>
          )}
        </Box>
      )
    }

    const diffRow = (spans: Span[]) => {
      const [indent, code] = splitIndent(spans, MAX_INDENT)

      return (
        <Box>
          {indent.length > 0 && <Box flexShrink={0}>{styled(indent)}</Box>}
          <Box flexGrow={1} flexShrink={1} minWidth={0}>
            {styled(code)}
          </Box>
        </Box>
      )
    }

    const diff = (file: FileRow) => {
      if (shown?.body?.path !== file.path) return <Text dimColor>Loading…</Text>

      const rows = parseAnsi(shown.body.text)

      return (
        <Box flexDirection="column">
          <Box alignItems="center" columnGap="md" paddingX="sm" paddingY="xs">
            <Button key="add-to-chat" label="Add to chat" onPress={() => quoteSelection($, file, shown)} />
            <Text dimColor size="footnote">
              Select lines first to quote them.
            </Text>
          </Box>
          <Box mono flexDirection="column">
            {sectionsOf(rows.map(textOf)).map(({ first, end, hasHeading }) => (
              <Box key={`section:${first}`} flexDirection="column">
                {hasHeading && (
                  <Box columnGap={2}>
                    <Box flexShrink={1} minWidth={0}>
                      {styled(rows[first] ?? [])}
                    </Box>
                    {/* One row high, so that showing it doesn't move the code below. */}
                    <Box flexShrink={0} display="none" hover={{ display: 'flex' }}>
                      <Button
                        key={`quote:${first}`}
                        label="Add to chat"
                        plain
                        onPress={() => quoteSection($, file, shown, first)}
                      >
                        {/* Around a Box, the desktop app's button takes the diff's font. */}
                        <Box>
                          <Text color="suggestion">Add to chat</Text>
                        </Box>
                      </Button>
                    </Box>
                  </Box>
                )}
                {rows.slice(hasHeading ? first + 1 : first, end).map(diffRow)}
              </Box>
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
        {others.length > 0 && (
          <Box flexWrap="wrap" columnGap="xs" rowGap="xs">
            {tab(null, shown?.sessionRoot ? nameOf(shown.sessionRoot) : 'Session')}
            {others.map(({ root }) => tab(root, nameOf(root)))}
          </Box>
        )}
        <Box flexDirection="column" rowGap="xs">
          <Box alignItems="center" columnGap="xs">
            <Select
              key="scope"
              label="Compare with"
              options={SCOPES.map(({ value, label }) => ({ value, label }))}
              value={selected.scope}
              onSelect={value => select($, { scope: value === 'branch' ? 'branch' : 'uncommitted' })}
            />
            <Button key="refresh" label="Refresh" plain onPress={() => refresh($)}>
              <Box key="tile" {...tile(false)} {...tilePadding}>
                <Text dimColor>↻ Refresh</Text>
              </Box>
            </Button>
          </Box>
          <Box columnGap={1}>
            <Text dimColor size="footnote">{`${changedFiles} in`}</Text>
            <Box key="root" flexShrink={1} minWidth={0}>
              <Text dimColor size="footnote" wrap="truncate-start">
                {shown?.root ?? selected.root ?? ''}
              </Text>
            </Box>
          </Box>
        </Box>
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
        <Box flexDirection="column" rowGap={isDesktop ? 'xs' : 1}>
          {shown?.files.map(file => (
            <Box flexDirection="column">
              {fileCard(file)}
              {file.path === selected.path && diff(file)}
            </Box>
          ))}
        </Box>
        {shown && shown.hiddenFiles > 0 && (
          <Text dimColor>{`${shown.hiddenFiles} more files not shown.`}</Text>
        )}
      </Box>
    )
  })
}
