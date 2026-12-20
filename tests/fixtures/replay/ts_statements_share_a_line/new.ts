test('checkout passes its options', () => {
  for (const total of [5, 50, 500]) {
    const args = checkout(total);
    expect(args[0]).toBe('-p');
    expect(args.slice(1, 3)).toEqual(['--currency', 'EUR']);
    expect(args.slice(3, 5)).toEqual(['--total', String(total)]);expect(args.at(-1)).toBe('--json');expect(args).toHaveLength(6);
    expect(log).toHaveBeenCalled();
  }
});
