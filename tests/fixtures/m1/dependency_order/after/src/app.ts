import { totalLabel } from "./cart";

export function showCart(prices: number[], currency: string): void {
  console.log(totalLabel(prices, currency));
}
