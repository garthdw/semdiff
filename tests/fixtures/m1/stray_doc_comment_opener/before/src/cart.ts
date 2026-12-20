import { log } from "./log";

function clear(cart: string[]): void {
  cart.length = 0;
}

/**

/**
 * The number of items in the cart.
 */
function total(cart: string[]): number {
  return cart.length;
}
