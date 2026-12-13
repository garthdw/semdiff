export function load(id: string): string {
  const value = fetchValue(id);
  return value.trim();
}
