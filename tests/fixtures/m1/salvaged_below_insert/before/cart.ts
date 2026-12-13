export functon total(items: Item[]): number {
  return items.reduce((sum, item) => sum + item.price, 0);
}
