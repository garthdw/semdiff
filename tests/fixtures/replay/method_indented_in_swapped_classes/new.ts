export class Basket {
    total() {
      return sum(this.prices);
    }
}
export class Wishlist {
  total() {
    return sum(this.prices);
  }
}
