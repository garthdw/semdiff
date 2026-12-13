export class Cart {
  private items: number[] = [];

  total(): number {
    return this.items.length;
  }

  remove(): void {
    this.items.pop();
  }

  add(): void {
    this.items.push(1);
  }

  clear(): void {
    this.items = [];
  }
}
