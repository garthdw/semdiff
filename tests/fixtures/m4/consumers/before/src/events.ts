const table: Record<string, unknown> = {};

export async function lazyFormat(cents: number): Promise<string> {
  const { formatPrice } = await import("./cart");
  return formatPrice(cents);
}

export function register(name: string): void {
  table[name] = formatPrice;
}
