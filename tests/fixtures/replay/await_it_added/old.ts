describe('merge', async () => {
  it('keeps names', async () => {
    expect(await merge(a)).toEqual(b);
  });
});
