export type Scope = 'uncommitted' | 'branch'

// No `root` is the session's own repository, which changes as the session moves.
export type Selection = { root: string | null; scope: Scope; path: string | null }

export type Repository = { root: string; isClosed: boolean }

export type EntityRow = { sign: string; name: string; note: string; line: number | null }

export type FileRow = {
  path: string
  oldPath: string | null
  status: string
  entityCount: number
  entities: EntityRow[]
}

export type Body = { path: string; text: string; hiddenLines: number }

export type View = {
  root: string | null
  sessionRoot: string | null
  files: FileRow[]
  hiddenFiles: number
  unmerged: string[]
  isBaseMissing: boolean
  body: Body | null
  error: string | null
}

declare module 'claude-code' {
  interface PluginState {
    semdiff: {
      selection: Shaped<Selection>
      view: Shaped<View | null>
      repositories: Shaped<Repository[]>
    }
  }
}
