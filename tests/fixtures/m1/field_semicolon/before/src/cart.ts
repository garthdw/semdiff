export class Cart {
  private items: number[] = [];

  add(): void {
    this.items.push(1);
  }

  remove(): void {
    this.items.pop();
  }

  total(): number {
    return this.items.length;
  }

  clear(): void {
    this.items = [];
  }
}
