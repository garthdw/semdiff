export function load() {
  return new Cart().load();
}

export class Cart {
  load() {
    const limit = 20;
    return fetchItems(limit);
  }
}
