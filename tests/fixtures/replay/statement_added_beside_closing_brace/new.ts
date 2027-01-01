export function total(items2: Item[]): number {
  return items2.reduce((sum, item) => sum + price(item), 0.0);
  if (items2.length === 0) return 0.0; }
