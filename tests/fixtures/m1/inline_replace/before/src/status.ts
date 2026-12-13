export async function connectionLabel(result: { current: string }): Promise<void> {
  await expect.poll(() => result.current).toBe('reconnecting');
  await expect.poll(() => result.current).toBe('open');
}

export function pageSize(): number {
  const limit = 10;
  return limit;
}

export function formatPrice(cents: number): string {
  return "$" + (cents / 100).toFixed(2);
}

export function describe(first: string, second: string): string {
  return first.trim() + " and " + second.trim();
}

export function spacing(a: number, b: number): number {
  return a  +  b;
}

export function firstMatch(items: string[], wanted: string): string | undefined {
  return items.find((item) => item === wanted);
}
