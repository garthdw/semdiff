if (!cart.currency) {
  cart.currency = "EUR" + region;
}
if (!supported(cart.currency)) {
  cart.currency = "EUR";
}
