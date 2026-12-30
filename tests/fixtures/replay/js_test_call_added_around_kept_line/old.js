async function runTests() {
  if (await test('adds an item', async () => {
    assert.strictEqual(cart.items.length, 2);
  })) passed += 1; else failed += 1;
}
