import { price } from "./price";

export function total(items: Item[]): number {
  if (items.length === 0) return 0.0;
  return items.reduce((sum, item) => sum + price(item), 0.0); }
