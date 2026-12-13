export async function load(id: string): Promise<string> {
  const value = await fetchValue(id);
  return value.trim();
}
