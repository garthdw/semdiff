import { Cart } from "./cart";

export function total(cart: Cart): number {
  return cart.items.length;
}

registerCurrency("EUR");
registerCurrency("USD");

start();
