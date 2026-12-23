import { totalLabel } from "./cart";

export function showCart(prices: number[]): void {
  console.log(totalLabel(prices));
}
