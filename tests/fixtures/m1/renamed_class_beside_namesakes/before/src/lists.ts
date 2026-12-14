export class Wishlist {
  owner: User;

  total() {
    return sum(this.prices);
  }
}

export class Basket {
  coupon: Coupon;
  currency: string;

  total() {
    return sum(this.prices);
  }
}
