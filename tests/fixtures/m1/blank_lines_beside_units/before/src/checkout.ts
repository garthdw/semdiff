export function addBetween(cart: Cart) {
  cart.open();

  cart.close();
}

export function addAtEnd(cart: Cart) {
  cart.load();
}

export function addAtStart(cart: Cart) {
  cart.send();
}

export function addAboveEdit(cart: Cart) {
  cart.scan();

  cart.discount(5);
}

export function editGainsBlank(cart: Cart) {
  cart.lock();
  cart.charge(1);
}

export function addTwoBlanks(cart: Cart) {
  cart.begin();


  cart.finish();
}

export function removeBetween(cart: Cart) {
  cart.fetch();

  cart.trace();

  cart.store();
}
