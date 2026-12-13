import { price } from "./price";
export functon total(items: Item[]): number {
  return items.reduce((sum, item) => sum + price(item), 0);
}
export const rate = 2;
