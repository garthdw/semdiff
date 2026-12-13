export async function connectionLabel(result: { current: string }): Promise<void> {
  await expect.poll(() => result.current).toBe('connecting');
  await expect.poll(() => result.current).toBe('connected');
}

export function pageSize(): number {
  const limit = 20;
  return limit;
}

export function formatPrice(cents: number, currency: string): string {
  return currency + (cents / 100).toFixed(2);
}

export function describe(first: string, second: string): string {
  return first.toLowerCase() + " and " + second.toUpperCase();
}

export function spacing(a: number, b: number): number {
  return a + b;
}

export function firstMatch(items: string[], wanted: string): string | undefined {
  return items.findLast((item) => item === wanted);
}
