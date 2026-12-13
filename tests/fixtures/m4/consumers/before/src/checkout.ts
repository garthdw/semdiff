import { Cart, formatPrice, legacyTotal } from "./cart";

export function onAdd(cart: Cart, price: number): string {
  cart.addItem(price);
  return formatPrice(price);
}

export function summary(prices: number[]): number {
  return legacyTotal(prices);
}

export function render(cart: Cart): string {
  return onAdd(cart, 1);
}
