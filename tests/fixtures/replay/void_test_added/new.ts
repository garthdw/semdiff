describe('merge', () => {
  void test('keeps names', () => {
    expect(merge(a)).toEqual(b);
  });

  void test('compares dates', () => {
    expect(merge(c)).toEqual(d);
  });
});
