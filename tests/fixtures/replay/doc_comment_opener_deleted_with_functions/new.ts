function addItem(cart: string[], item: string): void {
  cart.push(item);
}

/**
 * The number of items in the cart.
 */
function total(cart: string[]): number {
  return cart.length;
}
