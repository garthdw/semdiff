import type { EngineInterface } from 'claude-code'

import type { Body, EntityRow, FileRow, Selection, View } from '../types'
import { repositoryRoot } from './repositories'

// State and a drawing each hold about 100,000 characters.
const MAX_FILES = 150
const MAX_ENTITIES = 6
const MAX_LINES = 800
const MAX_CHARACTERS = 60_000

type Span = { startLine: number }

type Entity = {
  change: string
  moved: boolean
  formattingOnly: boolean
  breadcrumb: string[]
  oldBreadcrumb?: string[]
  oldSpan?: Span
  newSpan?: Span
}

type Report = {
  files: { path: string; oldPath?: string; status: string; entities: Entity[] }[]
  unmerged?: string[]
}

export const BASE_BRANCHES = ['origin/HEAD', 'origin/main', 'origin/master', 'main', 'master']

const SIGNS: Record<string, string> = { added: '+', deleted: '-', renamed: '→', moved: '↕' }

async function run($: EngineInterface, argv: string[], init: { cwd?: string; stdin?: string } = {}) {
  const ran = await $.process.run(argv, init).catch((error: unknown) => {
    if (argv[0] === 'semdiff' && String(error).includes('ENOENT')) {
      throw new Error(
        'semdiff is not on your PATH. Install it with `brew install garthdw/tap/semdiff`, then press Refresh.',
      )
    }
    throw error
  })

  if (ran.exitCode !== 0) {
    throw new Error(ran.stderr.trim() || `${argv[0]} exited with ${ran.exitCode}`)
  }
  if (ran.isStdoutTruncated) throw new Error('The diff is too large to show here.')

  return ran.stdout
}

function entityRow(entity: Entity): EntityRow {
  // The first crumb is the file's path, which the row sits under already.
  const name = entity.breadcrumb.slice(1).join(' › ')
  const oldName = entity.oldBreadcrumb?.slice(1).join(' › ')

  return {
    sign: SIGNS[entity.change] ?? '~',
    name: oldName && oldName !== name ? `${oldName} → ${name}` : name,
    note: [entity.moved && 'moved', entity.formattingOnly && 'formatting only']
      .filter(Boolean)
      .join(', '),
    line: (entity.newSpan ?? entity.oldSpan)?.startLine ?? null,
  }
}

async function branchPoint($: EngineInterface, cwd: string) {
  for (const branch of BASE_BRANCHES) {
    const base = await $.process.run(['git', 'merge-base', 'HEAD', branch], { cwd })
    if (base.exitCode === 0) return base.stdout.trim()
  }

  return null
}

async function diffText(
  $: EngineInterface,
  file: FileRow,
  revision: string,
  cwd: string,
  color: 'always' | 'never',
) {
  const argv = ['semdiff', `--color=${color}`, '--images=never', '--no-header']

  if (file.status === 'untracked') {
    const text = await $.fs.read(`${cwd}/${file.path}`)
    if (text.includes('\0')) return 'Binary file'

    return run($, [...argv, '--stdin'], {
      cwd,
      stdin: JSON.stringify({ path: file.path, old: null, new: text }),
    })
  }

  // semdiff reads pathspecs as globs, so `[id].tsx` would match `i.tsx` too.
  const paths = [file.path, file.oldPath]
    .filter(path => path !== null)
    .map(path => path.replace(/[\\*?[\]]/g, '\\$&'))

  return run($, [...argv, revision, '--', ...paths], { cwd })
}

const rowsOf = (text: string) => text.replace(/^\n+|\s+$/g, '').split('\n')

function clip(path: string, text: string): Body {
  const lines = rowsOf(text)
  const shown: string[] = []
  let characters = 0

  for (const line of lines.slice(0, MAX_LINES)) {
    characters += line.length + 1
    if (characters > MAX_CHARACTERS) break
    shown.push(line)
  }

  return { path, text: shown.join('\n'), hiddenLines: lines.length - shown.length }
}

async function comparison($: EngineInterface, selection: Selection) {
  const cwd = (
    await run($, ['git', '-C', selection.root ?? '.', 'rev-parse', '--show-toplevel'])
  ).trim()

  const base = selection.scope === 'branch' ? await branchPoint($, cwd) : 'HEAD'

  return { cwd, revision: base ?? 'HEAD', isBaseMissing: base === null }
}

/** A file's diff without colours, where semdiff marks changed words with brackets. */
export async function loadPlainRows($: EngineInterface, selection: Selection, file: FileRow) {
  const { cwd, revision } = await comparison($, selection)

  return rowsOf(await diffText($, file, revision, cwd, 'never'))
}

/** The rows of each changed entity, from its heading on. A new file's text has no heading. */
export function sectionsOf(rows: string[]) {
  const isHeading = (row: string | undefined) => row?.startsWith('── ') ?? false
  const starts = rows.flatMap((row, index) => (index === 0 || isHeading(row) ? [index] : []))

  return starts.map((first, index) => ({
    first,
    end: starts[index + 1] ?? rows.length,
    hasHeading: isHeading(rows[first]),
  }))
}

/** The rows that a selection covers. A surface can break a selection's lines in other places. */
export function rowsSelected(rows: string[], selection: string) {
  const wanted = selection.replace(/\s/g, '')
  const owners = rows.flatMap((row, index) => row.replace(/\s/g, '').split('').map(() => index))
  const start = rows.join('').replace(/\s/g, '').indexOf(wanted)
  const first = owners[start]
  const last = owners[start + wanted.length - 1]

  return wanted === '' || first === undefined || last === undefined ? null : { first, last }
}

export async function loadView($: EngineInterface, selection: Selection): Promise<View> {
  const { cwd, revision, isBaseMissing } = await comparison($, selection)
  const [json, untracked] = await Promise.all([
    run($, ['semdiff', '--json', revision], { cwd }),
    run($, ['git', 'ls-files', '--others', '--exclude-standard', '-z'], { cwd }),
  ])
  const report: Report = JSON.parse(json)

  const files: FileRow[] = [
    ...report.files.map(file => ({
      path: file.path,
      oldPath: file.oldPath ?? null,
      status: file.status,
      entityCount: file.entities.length,
      entities: file.entities.slice(0, MAX_ENTITIES).map(entityRow),
    })),
    ...untracked
      .split('\0')
      .filter(Boolean)
      .map(path => ({ path, oldPath: null, status: 'untracked', entityCount: 0, entities: [] })),
  ]
  const selected = files.find(file => file.path === selection.path)

  return {
    root: cwd,
    sessionRoot: selection.root === null ? cwd : await repositoryRoot($, '.'),
    files: files.slice(0, MAX_FILES),
    hiddenFiles: Math.max(0, files.length - MAX_FILES),
    unmerged: report.unmerged ?? [],
    isBaseMissing,
    body: selected ? clip(selected.path, await diffText($, selected, revision, cwd, 'always')) : null,
    error: null,
  }
}
