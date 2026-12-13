export class Store {
  fetchAll(ids) {
    return ids.map((id) => this.cache.get(id));
  }

  size() {
    return this.cache.size;
  }
}
