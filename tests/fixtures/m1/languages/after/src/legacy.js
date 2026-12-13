export class Store {
  loadAll(ids, fallback) {
    return ids.map((id) => this.cache.get(id) ?? fallback);
  }

  size() {
    return this.cache.size;
  }
}
