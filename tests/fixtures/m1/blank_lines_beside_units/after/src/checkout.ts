export function addBetween(cart: Cart) {
  cart.open();

  cart.weigh();

  cart.label();

  cart.close();
}

export function addAtEnd(cart: Cart) {
  cart.load();

  cart.count();

  cart.sort();
}

export function addAtStart(cart: Cart) {
  cart.pack();

  cart.seal();

  cart.send();
}

export function addAboveEdit(cart: Cart) {
  cart.scan();

  cart.round();

  cart.discount(10);
}

export function editGainsBlank(cart: Cart) {
  cart.lock();
  cart.verify();

  cart.charge(2);
}

export function addTwoBlanks(cart: Cart) {
  cart.begin();


  cart.audit();


  cart.finish();
}

export function removeBetween(cart: Cart) {
  cart.fetch();

  cart.store();
}
