export function formatPrice(cents: number, currency = "$"): string {
  return currency + (cents / 100).toFixed(2);
}

export class Cart {
  items: number[] = [];

  addItem(price: number, quantity = 1): void {
    this.items.push(price * quantity);
  }
}
