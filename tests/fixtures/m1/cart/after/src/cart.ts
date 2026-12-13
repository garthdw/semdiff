import { Item } from "./item";
import { log, warn } from "./log";

export function formatPrice(cents: number, currency = "$"): string {
  return currency + (cents / 100).toFixed(2);
}

export class Cart {
  private items: Item[] = [];

  clear(): void {
    this.items = [];
  }

  addItem(item: Item, quantity = 1): void {
    if (quantity <= 0) {
      warn("invalid quantity for " + item.name);
      return;
    }
    this.items.push({ ...item, quantity });
    log("added ");
  }

  deleteItem(name: string): void {
    this.items = this.items.filter((item) => item.name !== name);
  }

  total(): number {
    let sum = 0;
    for (const item of this.items) { sum += item.price * item.quantity; }
    return sum;
  }

  summary(): string {
    if (this.items.length === 0) {
      return "empty";
    }
    const names = this.items.map((item) => item.name);
    return names.join(", ");
  }

  isEmpty(): boolean {
    return this.items.length === 0;
  }
}
