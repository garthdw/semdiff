export function checkout(cart: Cart) {
  const total = cart.total();
  const format = (price: number) => {
    return price.toFixed(2);
  };
  log(format(total));
}
