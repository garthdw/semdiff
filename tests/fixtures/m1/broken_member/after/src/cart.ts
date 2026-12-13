export class Cart {
  addItem(item: Item { peek() {
    this.items.push(item);
  }

  total() {
    return this.items.length;
  }

  clear() {
    this.items = [];
  }
}

export function checkout(cart: Cart) {
  return cart.total();
}
