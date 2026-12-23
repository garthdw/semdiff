export class Tax { rate(): number { return 0.2; } }

export class Order {
  id(): string {
    return this.number;
  }
}
