function addItem(cart: string[], item: string): void {
  cart.push(item);
}

/** Removes the item. */
function removeItem(cart: string[], item: string): void {
  cart.splice(cart.indexOf(item), 1);
}

/** Empties the cart. */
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
