export type Scope = 'uncommitted' | 'branch'

export type Selection = { folder: string; scope: Scope; path: string | null }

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
  files: FileRow[]
  hiddenFiles: number
  unmerged: string[]
  body: Body | null
  error: string | null
}

declare module 'claude-code' {
  interface PluginState {
    semdiff: { selection: Shaped<Selection>; view: Shaped<View | null> }
  }
}
