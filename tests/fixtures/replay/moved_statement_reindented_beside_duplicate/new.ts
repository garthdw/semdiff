  export function checkout(cart: Cart) {
    close(cart);
    pay({ id: 1, total: cart.total, retries: 2 });
    pay({ id: 1, total: cart.total, retries: 2 });
  }
