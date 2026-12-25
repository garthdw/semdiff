export function checkout(cart: Cart) {
  pay({ id: 1, total: cart.total, retries: 2 });
  close(cart);
}
