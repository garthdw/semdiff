import type { On, RenderSurface } from 'claude-code'
import type { Engine } from 'claude-code/testing'
import { expect, mock, test } from 'claude-code/testing'

import { parseAnsi } from '../hooks/ansi'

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
  } = {},
) {
  const ran: Ran[] = []
  const opened: string[] = []
  const answer = (stdout: string) => ({
    value: { exitCode: 0, stdout, stderr: '', isStdoutTruncated: false, isStderrTruncated: false },
  })

  on('command.register', () => ({ value: { command: 'semdiff' } }))
  on('ui.open', (_, e) => {
    opened.push(e.id)

    return { value: { isPlaced: true } }
  })
  on('session.cwd', () => ({ value: '/repo' }))
  on('env.get', () => ({ value: '/home/me' }))
  on('session.surfaces', () => ({ value: surfaces }))
  on('session.attach', (_, e) => ({ clientId: e.clientId }))
  on('command.run', () => ({ text: '' }))
  on('ui.panes', () => ({ value: [{ id: 'semdiff', title: 'semdiff', isShown: true, isFocused: false, isPlaced: true }] }) as never)
  on('session.start', (_, e) => ({ cwd: e.cwd }))
  on('tool.call', () => ({ result: {} }) as never)
  on('fs.read', () => ({ value: 'let a = "\\n"\n' }))
  on('process.run', (_, e) => {
    ran.push({ argv: e.argv, cwd: e.init?.cwd, stdin: e.init?.stdin })
    if (e.argv.includes('--show-toplevel')) {
      const folder = e.argv[e.argv.indexOf('-C') + 1]

      return answer(folder === '.' ? '/repo\n' : `${folder}\n`)
    }
    if (e.argv.includes('merge-base')) {
      return branches.includes(e.argv.at(-1) ?? '')
        ? answer('abc123\n')
        : { value: { ...answer('').value, exitCode: 128, stderr: 'Not a valid object name' } }
    }
    if (e.argv.includes('ls-files')) return answer(untracked)
    if (isSemdiffMissing) return { deny: 'ENOENT: Executable not found in $PATH: "semdiff"' }
    if (failure) {
      return { value: { ...answer('').value, exitCode: 1, stderr: failure } }
    }
    if (e.argv.includes('--json')) return answer(JSON.stringify(REPORT))

    return answer('\x1b[38;2;94;255;108m+ added line\x1b[0m\n')
  })

  return { ran, opened }
}

const OPENS = { options: { openOnDesktop: true } }
const START = { cwd: '/repo', surface: 'desktop', isInteractive: true } as const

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
    '    → Cart › sum → Cart › total L12 (moved)',
  )

  await ui.press({ key: 'file:src/[id].ts' })
  expect(await ui.find({ type: 'Text', text: /added line/ })).toBeDefined()
  expect(ran.at(-1)?.argv.slice(-3)).toEqual(['HEAD', '--', 'src/\\[id\\].ts'])
  await ui.unmount()
})

test('compares a branch with where it left the default branch', async ($, on) => {
  const { ran } = world(on)
  await openPane($)
  const ui = await $.ui.mount(PANE)

  await ui.press({ key: 'scope:branch' })
  expect(ran.some(({ argv }) => argv.includes('--json') && argv.includes('abc123'))).toBe(true)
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
  const ui = await $.ui.mount(PANE)

  await ui.press({ key: 'scope:branch' })
  expect(ran.some(({ argv }) => argv.includes('--json') && argv.includes('abc123'))).toBe(true)
  await ui.unmount()
})

test('says which base branches it looked for', async ($, on) => {
  world(on, { branches: [] })
  await openPane($)
  const ui = await $.ui.mount(PANE)

  await ui.press({ key: 'scope:branch' })
  expect(await ui.find({ type: 'Text', text: /No base branch found/ })).toBeDefined()
  await ui.unmount()
})

test('shows the repository of the folder it is given, until given another', async ($, on) => {
  const { ran } = world(on)
  const reportFolder = () => ran.findLast(({ argv }) => argv.includes('--json'))?.cwd

  for (const [folder, root] of [
    ['', '/repo'],
    ['~/other', '/home/me/other'],
    ['', '/home/me/other'],
    ['../sibling', '/repo/../sibling'],
    ['.', '/repo'],
  ] as const) {
    await openPane($, folder)
    expect(reportFolder()).toBe(root)

    const ui = await $.ui.mount(PANE)
    expect((await ui.find({ key: 'root' }))?.text).toBe(root)
    await ui.unmount()
  }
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
  const { ran } = world(on)

  await $.session.start(START)
  await clock.advance(1000)
  expect(ran.filter(({ argv }) => argv.includes('--json')).length).toBe(1)
})
