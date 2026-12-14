import type { On, RenderSurface } from 'claude-code'
import type { Engine } from 'claude-code/testing'
import { expect, mock, test } from 'claude-code/testing'

import { parseAnsi, splitIndent } from '../hooks/ansi'
import { foldersNamedIn } from '../hooks/repositories'
import { rowsSelected } from '../hooks/semdiff'

const PANE = {
  plugin: 'semdiff',
  component: 'Pane',
  requestId: 'semdiff',
  surface: 'desktop',
  props: {
    title: 'semdiff',
    isFocused: false,
    bodyColumns: 80,
    placement: 'dock',
    scroll: { offset: 0, bodyRows: 40 },
    view: {},
  },
} as const

const REPORT = {
  schemaVersion: 1,
  files: [
    {
      path: 'src/[id].ts',
      status: 'modified',
      entities: [
        {
          change: 'renamed',
          moved: true,
          formattingOnly: false,
          breadcrumb: ['src/[id].ts', 'Cart', 'total'],
          oldBreadcrumb: ['src/[id].ts', 'Cart', 'sum'],
          newSpan: { startLine: 12 },
        },
      ],
    },
  ],
}

type Ran = { argv: readonly string[]; cwd?: string; stdin?: string }

function world(
  on: On,
  {
    untracked = '',
    failure = '',
    surfaces = ['desktop'] as RenderSurface[],
    isSemdiffMissing = false,
    branches = ['origin/HEAD'],
    repositories = ['/repo', '/other', '/home/me/shop'],
    written = {} as Record<string, number>,
    selected = undefined as string | undefined,
    diff = '+ added line',
    pane = { isOpen: false, isShown: true },
  } = {},
) {
  const ran: Ran[] = []
  const opened: string[] = []
  const filled: string[] = []
  const answer = (stdout: string) => ({
    value: { exitCode: 0, stdout, stderr: '', isStdoutTruncated: false, isStderrTruncated: false },
  })

  on('command.register', () => ({ value: { command: 'semdiff' } }))
  on('ui.open', (_, e) => {
    opened.push(e.id)
    pane.isOpen = true

    return { value: { isPlaced: true } }
  })
  on('ui.close', () => {
    pane.isOpen = false

    return { value: undefined }
  })
  on('ui.selection', () => ({ value: selected === undefined ? undefined : { text: selected } }))
  on('prompt.fill', (_, e) => {
    filled.push(e.text)

    return { isFilled: true, text: e.text, cursor: e.text.length }
  })
  on('session.cwd', () => ({ value: '/repo' }))
  on('session.info', () => ({ value: { transcriptPath: '', scratchpadDir: '/tmp/scratchpad' } }) as never)
  on('env.get', () => ({ value: '/home/me' }))
  on('session.surfaces', () => ({ value: surfaces }))
  on('session.attach', (_, e) => ({ clientId: e.clientId }))
  on('command.run', () => ({ text: '' }))
  on('ui.panes', () => ({
    value: pane.isOpen
      ? [{ id: 'semdiff', title: 'semdiff', isShown: pane.isShown, isFocused: false, isPlaced: true }]
      : [],
  }))
  on('session.start', (_, e) => ({ cwd: e.cwd }))
  on('tool.call', () => ({ result: {} }) as never)
  on('fs.stat', (_, e) => ({
    value: { kind: 'file', size: 1, isLink: false, mtimeMs: written[e.path] ?? 0 },
  }))
  on('fs.exists', (_, e) => ({
    value: repositories.some(root => e.path === `${root}/.git`),
  }))
  on('fs.read', () => ({ value: 'let a = "\\n"\n' }))
  on('process.run', (_, e) => {
    ran.push({ argv: e.argv, cwd: e.init?.cwd, stdin: e.init?.stdin })
    if (e.argv.includes('--show-toplevel')) {
      const folder = e.argv[e.argv.indexOf('-C') + 1]

      const path = folder === '.' ? '/repo' : folder
      const root = repositories.find(one => path === one || path?.startsWith(`${one}/`))

      return root
        ? answer(`${root}\n`)
        : { value: { ...answer('').value, exitCode: 128, stderr: 'not a git repository' } }
    }
    if (e.argv.includes('merge-base')) {
      return branches.includes(e.argv.at(-1) ?? '')
        ? answer('abc123\n')
        : { value: { ...answer('').value, exitCode: 128, stderr: 'Not a valid object name' } }
    }
    if (e.argv.includes('ls-files')) return answer(untracked)
    if (e.argv.includes('status')) {
      const root = `${e.argv[e.argv.indexOf('-C') + 1]}/`
      const paths = Object.keys(written).filter(path => path.startsWith(root))

      return answer(paths.map(path => ` M ${path.slice(root.length)}\0`).join(''))
    }
    if (isSemdiffMissing) return { deny: 'ENOENT: Executable not found in $PATH: "semdiff"' }
    if (failure) {
      return { value: { ...answer('').value, exitCode: 1, stderr: failure } }
    }
    if (e.argv.includes('--json')) return answer(JSON.stringify(REPORT))

    if (e.argv.includes('--color=never')) return answer(`${diff}\n`)

    return answer(`\x1b[38;2;94;255;108m${diff}\x1b[0m\n`)
  })

  return { ran, opened, filled }
}

const OPENS = { options: { openOnDesktop: true } }
const START = { cwd: '/repo', surface: 'desktop', isInteractive: true } as const

const reportRevision = (ran: Ran[]) =>
  ran.findLast(({ argv }) => argv.includes('--json'))?.argv.at(-1)

const runCommand = ($: Engine, command: string, args: string) =>
  $.command.run({
    command,
    args,
    origin: { kind: 'composer' },
    presentation: { isFullscreen: false, columns: 80 },
  })

async function openPane($: Engine, folder = '') {
  await $.session.start(START)
  await runCommand($, 'semdiff', folder)
}

test('lists entities, and opens a file in semdiff’s own colours', async ($, on) => {
  const { ran } = world(on)
  await openPane($)
  const ui = await $.ui.mount(PANE)

  expect((await ui.find({ type: 'Text', text: /Cart/ }))?.text).toBe(
    '→ Cart › sum → Cart › total L12 (moved)',
  )

  await ui.press({ key: 'file:src/[id].ts' })
  expect(await ui.find({ type: 'Text', text: /added line/ })).toBeDefined()
  expect(ran.at(-1)?.argv.slice(-3)).toEqual(['abc123', '--', 'src/\\[id\\].ts'])
  await ui.unmount()
})

test('compares with the default branch until the last commit is picked', async ($, on) => {
  const { ran } = world(on)
  await openPane($)
  const ui = await $.ui.mount(PANE)
  expect(reportRevision(ran)).toBe('abc123')

  await ui.select({ key: 'scope', value: 'uncommitted' })
  expect(reportRevision(ran)).toBe('HEAD')
  await ui.unmount()
})

test('shows an untracked file as added text', async ($, on) => {
  const { ran } = world(on, { untracked: 'new.ts\0' })
  await openPane($)
  const ui = await $.ui.mount(PANE)

  await ui.press({ key: 'file:new.ts' })
  expect(JSON.parse(ran.at(-1)?.stdin ?? '')).toEqual({
    path: 'new.ts',
    old: null,
    new: 'let a = "\\n"\n',
  })
  await ui.unmount()
})

test('a burst of edits refreshes once', async ($, on) => {
  const clock = mock.clock(on)
  const { ran } = world(on)
  const reports = () => ran.filter(({ argv }) => argv.includes('--json')).length
  await openPane($)
  expect(reports()).toBe(1)

  await $.tool.call({ tool: 'Bash', command: 'a' })
  await $.tool.call({ tool: 'Bash', command: 'b' })
  await clock.advance(1000)
  expect(reports()).toBe(2)
})

test('shows why semdiff failed', async ($, on) => {
  world(on, { failure: 'no such revision' })
  await openPane($)
  const ui = await $.ui.mount(PANE)

  expect(await ui.find({ type: 'Text', text: /no such revision/ })).toBeDefined()
  await ui.unmount()
})

test('parses nested styles and drops control characters', async () => {
  expect(parseAnsi('\x1b[2m a\x1b[0m\x1b[38;2;1;2;255;9mb\x1b[39;29mc\x07\n')).toEqual([
    [
      { text: ' a', dimColor: true },
      { text: 'b', color: '#0102ff', strikethrough: true },
      { text: 'c' },
    ],
    [],
  ])
})

test('opens by itself once the desktop app attaches, when asked to', OPENS, async ($, on) => {
  const surfaces: RenderSurface[] = []
  const { opened } = world(on, { surfaces })
  await $.session.start({ ...START, surface: null })
  expect(opened).toEqual([])

  surfaces.push('desktop')
  await $.session.attach({ surface: 'desktop', clientId: 'app' })
  await $.session.attach({ surface: 'desktop', clientId: 'app' })
  expect(opened).toEqual(['semdiff'])
})

test('stays closed in a terminal, even with the app attached to it', OPENS, async ($, on) => {
  const { opened } = world(on, { surfaces: ['terminal', 'desktop'] })
  await $.session.start({ ...START, surface: 'terminal' })
  await $.session.attach({ surface: 'desktop', clientId: 'app' })

  expect(opened).toEqual([])
})

test('stays closed until asked by default', async ($, on) => {
  const { opened } = world(on)
  await $.session.start(START)
  await $.session.attach({ surface: 'desktop', clientId: 'app' })

  expect(opened).toEqual([])
})

test('says how to install semdiff when it is missing', async ($, on) => {
  world(on, { isSemdiffMissing: true })
  await openPane($)
  const ui = await $.ui.mount(PANE)

  expect(
    await ui.find({ type: 'Text', text: /brew install garthdw\/tap\/semdiff/ }),
  ).toBeDefined()
  await ui.unmount()
})

test('finds the base branch without a remote', async ($, on) => {
  const { ran } = world(on, { branches: ['master'] })
  await openPane($)

  expect(reportRevision(ran)).toBe('abc123')
})

test('compares with the last commit when there is no default branch', async ($, on) => {
  const { ran } = world(on, { branches: [] })
  await openPane($)
  const ui = await $.ui.mount(PANE)

  expect(reportRevision(ran)).toBe('HEAD')
  expect(await ui.find({ type: 'Text', text: /No default branch found/ })).toBeDefined()
  await ui.unmount()
})

const reportFolder = (ran: Ran[]) => ran.findLast(({ argv }) => argv.includes('--json'))?.cwd
const edit = ($: Engine, file_path: string) =>
  $.tool.call({ tool: 'Edit', file_path, old_string: 'a', new_string: 'b' })

test('opens a tab for the folder it is given', async ($, on) => {
  const pane = { isOpen: false, isShown: true }
  const { ran } = world(on, { pane })

  for (const [folder, root] of [
    ['', '/repo'],
    ['~/shop/src', '/home/me/shop'],
    ['', '/home/me/shop'],
    ['.', '/repo'],
  ] as const) {
    await openPane($, folder)
    expect(reportFolder(ran)).toBe(root)

    const ui = await $.ui.mount(PANE)
    expect((await ui.find({ key: 'root' }))?.text).toBe(root)
    await ui.unmount()
    pane.isOpen = false
  }
})

test('opens without adding to the transcript', async ($, on) => {
  const { opened } = world(on)
  await $.session.start(START)

  expect((await runCommand($, 'semdiff', ''))?.text).toBeUndefined()
  expect(opened).toEqual(['semdiff'])
})

test('closes the pane when it is on screen', async ($, on) => {
  const pane = { isOpen: false, isShown: true }
  const { opened } = world(on, { pane })
  await openPane($)

  expect((await runCommand($, 'semdiff', ''))?.text).toBeUndefined()
  expect(pane.isOpen).toBe(false)

  await runCommand($, 'semdiff', '')
  expect(pane.isOpen).toBe(true)
  expect(opened).toEqual(['semdiff', 'semdiff'])
})

test('keeps the pane open when it is behind another one', async ($, on) => {
  const pane = { isOpen: true, isShown: false }
  const { opened } = world(on, { pane })
  await openPane($)

  expect(pane.isOpen).toBe(true)
  expect(opened).toEqual(['semdiff'])
})

test('keeps the pane open when it is given a folder', async ($, on) => {
  const pane = { isOpen: true, isShown: true }
  const { ran } = world(on, { pane })
  await openPane($, '/other')

  expect(pane.isOpen).toBe(true)
  expect(reportFolder(ran)).toBe('/other')
})

test('refuses a folder outside every repository', async ($, on) => {
  const { opened } = world(on)
  await $.session.start(START)

  expect((await runCommand($, 'semdiff', '/outside'))?.text).toBe(
    '/outside is not in a git repository.',
  )
  expect(opened).toEqual([])
})

test('refreshes when the session moves to another folder', async ($, on) => {
  const clock = mock.clock(on)
  const { ran } = world(on)
  const reports = () => ran.filter(({ argv }) => argv.includes('--json')).length
  await openPane($)

  await runCommand($, 'cd', '/other')
  await clock.advance(1000)
  expect(reports()).toBe(2)
})

test('refreshes a pane that was open before the plugin reloaded', async ($, on) => {
  const clock = mock.clock(on)
  const { ran } = world(on, { pane: { isOpen: true, isShown: true } })

  await $.session.start(START)
  await clock.advance(1000)
  expect(ran.filter(({ argv }) => argv.includes('--json')).length).toBe(1)
})

test('adds a tab for another repository that Claude edits', async ($, on) => {
  const { ran } = world(on)
  await openPane($)
  const ui = await $.ui.mount(PANE)

  await edit($, '/repo/src/a.ts')
  await edit($, '/outside/notes.md')
  expect(await ui.find({ key: 'tab:session' })).toBeUndefined()

  await edit($, '/other/src/b.ts')
  expect((await ui.find({ key: 'tab:session' }))?.text).toBe('repo session')
  expect((await ui.find({ key: 'tab:/other' }))?.text).toBe('other')
  expect(reportFolder(ran)).toBe('/repo')

  await ui.press({ key: 'tab:/other' })
  expect(reportFolder(ran)).toBe('/other')
  await ui.press({ key: 'tab:session' })
  expect(reportFolder(ran)).toBe('/repo')
  await ui.unmount()
})

test('closes a tab until it is asked for again', async ($, on) => {
  const { ran } = world(on)
  await openPane($, '/other')
  const ui = await $.ui.mount(PANE)

  await ui.press({ key: 'close:/other' })
  expect(reportFolder(ran)).toBe('/repo')
  await edit($, '/other/src/b.ts')
  expect(await ui.find({ key: 'tab:/other' })).toBeUndefined()

  await runCommand($, 'semdiff', '/other')
  expect(await ui.find({ key: 'tab:/other' })).toBeDefined()
  await ui.unmount()
})

test('adds a tab for a repository that a shell command wrote to', async ($, on) => {
  const clock = mock.clock(on)
  const written: Record<string, number> = { '/other/old.ts': clock.now() - 5000 }
  world(on, { written })
  await openPane($)
  const ui = await $.ui.mount(PANE)

  await $.tool.call({ tool: 'Bash', command: 'cat /other/old.ts' })
  await clock.advance(1000)
  expect(await ui.find({ key: 'tab:/other' })).toBeUndefined()

  written['/other/new.ts'] = clock.now()
  await $.tool.call({ tool: 'Bash', command: 'cd /other && echo hi > new.ts' })
  await clock.advance(1000)
  expect(await ui.find({ key: 'tab:/other' })).toBeDefined()
  await ui.unmount()
})

test('adds a tab for a scratchpad repository only when asked', async ($, on) => {
  const clock = mock.clock(on)
  const written: Record<string, number> = {}
  world(on, { written, repositories: ['/repo', '/tmp/scratchpad/clone', '/tmp/scratchpad-tools'] })
  await openPane($)
  const ui = await $.ui.mount(PANE)

  written['/tmp/scratchpad/clone/a.ts'] = clock.now()
  await $.tool.call({ tool: 'Bash', command: 'echo hi > /tmp/scratchpad/clone/a.ts' })
  await clock.advance(1000)
  await edit($, '/tmp/scratchpad/clone/a.ts')
  expect(await ui.find({ key: 'tab:/tmp/scratchpad/clone' })).toBeUndefined()

  await edit($, '/tmp/scratchpad-tools/a.ts')
  expect(await ui.find({ key: 'tab:/tmp/scratchpad-tools' })).toBeDefined()

  await runCommand($, 'semdiff', '/tmp/scratchpad/clone')
  expect(await ui.find({ key: 'tab:/tmp/scratchpad/clone' })).toBeDefined()
  await ui.unmount()
})

test('drops the tab of a repository that was deleted', async ($, on) => {
  const repositories = ['/repo', '/other', '/home/me/shop']
  const pane = { isOpen: false, isShown: true }
  const { ran } = world(on, { repositories, pane })
  await openPane($, '/home/me/shop')
  await openPane($, '/other')
  const ui = await $.ui.mount(PANE)

  repositories.splice(repositories.indexOf('/other'), 1)
  pane.isOpen = false
  await runCommand($, 'semdiff', '')
  expect(await ui.find({ key: 'tab:/other' })).toBeUndefined()
  expect(await ui.find({ key: 'tab:/home/me/shop' })).toBeDefined()
  expect(reportFolder(ran)).toBe('/repo')
  await ui.unmount()
})

test('finds the folders that a shell command names', async () => {
  const command = [
    'W=~/shop; cd "$HOME/other" && cp ../a.txt /tmp/b',
    "echo 'x' >/repo/c.txt; curl https://example.com/d; ls src/e; cd ..",
  ].join('\n')

  expect(foldersNamedIn(command, '/home/me')).toEqual([
    '/home/me/shop',
    '/home/me/other',
    '../a.txt',
    '/tmp/b',
    '/repo/c.txt',
    '..',
  ])
})

test('splits a row into its indentation and its code', async () => {
  const green = '#00ff00'

  expect(splitIndent([{ text: '+     total(', color: green }, { text: 'cart)' }], 40)).toEqual([
    [{ text: '+     ', color: green }],
    [{ text: 'total(', color: green }, { text: 'cart)' }],
  ])
  expect(splitIndent([{ text: '~ ' }, { text: '    ab' }], 4)).toEqual([
    [{ text: '~ ' }, { text: '  ' }],
    [{ text: '  ab' }],
  ])
  expect(splitIndent([{ text: '── total' }], 40)).toEqual([[], [{ text: '── total' }]])
})

test('adds the selected rows of a diff to the chat', async ($, on) => {
  const { filled } = world(on, { selected: 'added\nline' })
  await openPane($)
  const ui = await $.ui.mount(PANE)

  await ui.press({ key: 'file:src/[id].ts' })
  await ui.press({ key: 'add-to-chat' })
  expect(filled).toEqual(['`src/[id].ts`:\n```diff\n+ added line\n```\n'])
  await ui.unmount()
})

test('adds only the path when the selection is elsewhere', async ($, on) => {
  const { filled } = world(on, { selected: 'something from the chat' })
  await openPane($, '/other')
  const ui = await $.ui.mount(PANE)

  await ui.press({ key: 'file:src/[id].ts' })
  await ui.press({ key: 'add-to-chat' })
  expect(filled).toEqual(['`/other/src/[id].ts` '])
  await ui.unmount()
})

test('adds one changed entity to the chat from its heading', async ($, on) => {
  const diff = ['── Cart › total L1', '+ a', '', '── Cart › sum L9', '- b', '', '── L20', '~ c']
  const { filled } = world(on, { diff: diff.join('\n') })
  await openPane($)
  const ui = await $.ui.mount(PANE)

  await ui.press({ key: 'file:src/[id].ts' })
  await ui.press({ key: 'quote:3' })
  expect(filled).toEqual(['`src/[id].ts`:\n```diff\n── Cart › sum L9\n- b\n```\n'])
  await ui.unmount()
})

test('finds the rows that a selection covers, whatever its line breaks', async () => {
  const rows = ['+ let a = 1', '', '+ let b = 2', '+ let c = 3']

  expect(rowsSelected(rows, 'a =\n 1\n+\nlet b')).toEqual({ first: 0, last: 2 })
  expect(rowsSelected(rows, 'let c')).toEqual({ first: 3, last: 3 })
  expect(rowsSelected(['+ "🚀"', '+ b'], 'b')).toEqual({ first: 1, last: 1 })
  expect(rowsSelected(rows, 'missing')).toBeNull()
  expect(rowsSelected(rows, '  ')).toBeNull()
})
