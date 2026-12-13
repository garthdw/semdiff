export function formatPrice(cents: number): string {
  return "$" + (cents / 100).toFixed(2);
}

export function legacyTotal(prices: number[]): number {
  return prices.reduce((sum, price) => sum + price, 0);
}

export class Cart {
  items: number[] = [];

  addItem(price: number): void {
    this.items.push(price);
  }
}
