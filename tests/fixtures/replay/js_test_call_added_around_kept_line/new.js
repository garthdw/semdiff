async function runTests() {
  if (await test('adds an item', async () => {
  })) passed += 1; else failed += 1;
  if (await test('keeps the order of the items', async () => {
    assert.strictEqual(cart.items.length, 2);
  })) passed += 1; else failed += 1;
}
