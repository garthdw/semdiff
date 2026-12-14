export class Cart {
  coupon: Coupon;
  currency: string;

  total() {
    return sum(this.prices);
  }
}
