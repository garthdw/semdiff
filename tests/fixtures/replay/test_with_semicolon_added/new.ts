describe('merge', () => {
  test('keeps names', () => {
    expect(merge(a)).toEqual(b);
  });

  test('compares dates', () => {
    expect(merge(c)).toEqual(d);
  });
});
