export function env(
  source = process.env,
): Env {
  const paths = dir ? shelfPaths(dir) : undefined;
  return {
    QUIET: '1',
  } as Env;
}
