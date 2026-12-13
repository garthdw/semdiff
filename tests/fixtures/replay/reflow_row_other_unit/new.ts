export function env(source = process.env): Env {
  return { ...source, QUIET: '1' } as Env;
}
