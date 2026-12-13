describe('merge', async () => {
  it('keeps names', async () => {
    expect(await merge(a)).toEqual(b);
  });

  await it('compares dates', async () => {
    expect(await merge(c)).toEqual(d);
  });
});
