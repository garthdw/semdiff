export class Basket {
  coupon: Coupon;
  currency: string;

  total() {
    return sum(this.prices);
  }
}
