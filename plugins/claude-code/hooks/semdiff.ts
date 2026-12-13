import type { EngineInterface } from 'claude-code'

import type { Body, EntityRow, FileRow, Selection, View } from '../types'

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

const BASE_BRANCHES = ['origin/HEAD', 'origin/main', 'origin/master', 'main', 'master']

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

async function baseRevision($: EngineInterface, scope: Selection['scope'], cwd: string) {
  if (scope === 'uncommitted') return 'HEAD'

  for (const branch of BASE_BRANCHES) {
    const base = await $.process.run(['git', 'merge-base', 'HEAD', branch], { cwd })
    if (base.exitCode === 0) return base.stdout.trim()
  }

  throw new Error(`No base branch found. Looked for ${BASE_BRANCHES.join(', ')}.`)
}

async function diffText($: EngineInterface, file: FileRow, revision: string, cwd: string) {
  const argv = ['semdiff', '--color', 'always', '--images', 'never', '--no-header']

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

function clip(path: string, text: string): Body {
  const lines = text.replace(/^\n+|\s+$/g, '').split('\n')
  const shown: string[] = []
  let characters = 0

  for (const line of lines.slice(0, MAX_LINES)) {
    characters += line.length + 1
    if (characters > MAX_CHARACTERS) break
    shown.push(line)
  }

  return { path, text: shown.join('\n'), hiddenLines: lines.length - shown.length }
}

export async function loadView($: EngineInterface, selection: Selection): Promise<View> {
  const cwd = (
    await run($, ['git', '-C', selection.folder, 'rev-parse', '--show-toplevel'])
  ).trim()
  const revision = await baseRevision($, selection.scope, cwd)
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
    files: files.slice(0, MAX_FILES),
    hiddenFiles: Math.max(0, files.length - MAX_FILES),
    unmerged: report.unmerged ?? [],
    body: selected ? clip(selected.path, await diffText($, selected, revision, cwd)) : null,
    error: null,
  }
}
