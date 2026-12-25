export class Basket {
  total() {
    return sum(this.prices);
  };
  currency: string;

  coupon: Coupon
}
