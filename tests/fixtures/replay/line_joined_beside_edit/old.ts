function check(items: Item[]): void {
  start(1);
  items.forEach((item) => {
    const why = describe(item, "a long enough reason");
  });
}
