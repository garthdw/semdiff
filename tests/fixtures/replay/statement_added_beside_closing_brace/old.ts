export function total(items: Item[]): number {
  return items.reduce((sum, item) => sum + price(item), 0.0); }
