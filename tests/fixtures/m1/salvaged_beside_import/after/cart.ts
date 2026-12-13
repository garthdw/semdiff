import { price, tax } from "./price";
export function total(items: Item[]): number {
  return items.reduce((sum, item) => sum + price(item), 0);
}
