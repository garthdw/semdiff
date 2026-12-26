import { Cart } from "./cart";

registerCurrency("EUR");
registerCurrency("USD");

export function total(cart: Cart): number {
  return cart.items.length;
}

start();
