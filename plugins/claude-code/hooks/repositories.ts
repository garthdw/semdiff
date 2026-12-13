import type { EngineInterface } from 'claude-code'

const MAX_FOLDERS = 20
const MAX_CHANGED_FILES = 200

const PATH = '[^\\s\'"`;&|<>(){}$]'
const NAMED_FOLDER = new RegExp(
  `(?<=^|[\\s'"=(>])(?:(?:~|\\$HOME|\\$\\{HOME\\}|\\.\\.)(?:/${PATH}*)?(?!${PATH})|/${PATH}+)`,
  'gm',
)

export const parentFolder = (path: string) => path.replace(/\/[^/]*$/, '') || '/'

export const expandHome = (path: string, home: string) =>
  path.replace(/^(?:~|\$HOME|\$\{HOME\})(?=\/|$)/, () => home)

export function foldersNamedIn(command: string, home: string) {
  const named = command.match(NAMED_FOLDER) ?? []

  return [...new Set(named.map(path => expandHome(path, home)))].slice(0, MAX_FOLDERS)
}

export async function repositoryRoot($: EngineInterface, folder: string) {
  const found = await $.process.run(['git', '-C', folder, 'rev-parse', '--show-toplevel'])

  return found.exitCode === 0 ? found.stdout.trim() : null
}

async function hasChangedSince($: EngineInterface, root: string, since: number) {
  // Claude's own git commands would fail if this one held the index lock.
  const status = await $.process.run([
    'git',
    '--no-optional-locks',
    '-C',
    root,
    'status',
    '--porcelain',
    '--no-renames',
    '-z',
  ])
  const present = status.stdout
    .split('\0')
    .filter(entry => entry !== '' && !entry.slice(0, 2).includes('D'))
    .slice(0, MAX_CHANGED_FILES)
  const stats = await Promise.all(present.map(entry => $.fs.stat(`${root}/${entry.slice(3)}`)))

  return stats.some(({ mtimeMs }) => mtimeMs >= since)
}

/** The repositories that a command names and that have files changed since it started. */
export async function repositoriesWritten(
  $: EngineInterface,
  command: string,
  since: number,
  known: string[],
) {
  const folders = foldersNamedIn(command, (await $.env.get('HOME')) ?? '~')
  const roots = await Promise.all(
    folders.map(
      // A command can name a file, or a folder that it has removed since.
      async folder =>
        (await repositoryRoot($, folder)) ?? (await repositoryRoot($, parentFolder(folder))),
    ),
  )
  const written: string[] = []

  for (const root of new Set(roots)) {
    if (root === null || known.includes(root)) continue
    if (await hasChangedSince($, root, since)) written.push(root)
  }

  return written
}
