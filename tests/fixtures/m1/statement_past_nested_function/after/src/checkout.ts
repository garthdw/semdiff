export function checkout(cart: Cart) {
  const format = (price: number) => {
    return price.toFixed(2);
  };
  const total = cart.total();
  log(format(total));
}
