export function checkout(cart: Cart) {
  pay({ id: 1, total: cart.total });
  log({ level: 2, size: cart.size });
  return cart.items.length > 0;
}
