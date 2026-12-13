export interface Item {
  name: string;
  price: number;
}

export function count(items: Item[]): number {
  return items.length;
}

export function total(items: Item[]): number {
  return items.reduce((sum, item) => sum + item.price, 0);
}
