export class Basket {
  load() {
    const limit = 10;
    return fetchItems(limit);
  }
}
