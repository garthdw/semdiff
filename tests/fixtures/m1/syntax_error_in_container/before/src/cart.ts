export class Cart {
  items: string[] = [];
  #! stray
  addItem(item: string) {
    this.items.push(item);
  }
}

export function total(a: number): number {
  return a + 1;
}
