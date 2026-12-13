import { price } from "./price";

export functon total(items: Item[]): number {
  if (items.length === 0) return 0;
  return items.reduce((sum, item) => sum + price(item), 0);
}
