import { Item } from "./item";
import { log } from "./log";

export function formatPrice(cents: number): string {
  return "$" + (cents / 100).toFixed(2);
}

export function legacyTotal(items: Item[]): number {
  return items.reduce((sum, item) => sum + item.price, 0);
}

export class Cart {
  private items: Item[] = [];

  addItem(item: Item): void {
    if (item.quantity <= 0) {
      throw new Error("invalid quantity");
    }
    this.items.push(item);
    log("added " + item.name);
  }

  removeItem(name: string): void {
    this.items = this.items.filter((item) => item.name !== name);
  }

  total(): number {
    let sum = 0;
    for (const item of this.items) {
      sum += item.price * item.quantity;
    }
    return sum;
  }

  clear(): void {
    this.items = [];
  }

  summary(): string {
    const names = this.items.map((item) => item.name);
    if (this.items.length === 0) {
      return "empty";
    }
    return names.join(", ");
  }
}
