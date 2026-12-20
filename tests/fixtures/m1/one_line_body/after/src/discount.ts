export class Discount {
  constructor(private percent: number) {}

  apply(price: number): number {
    return price - (price * this.percent) / 100;
  }

  label(): string {
    const percent = this.percent;
    return `${percent}% off`;
  }
}
