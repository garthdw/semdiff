export function check(r: Result) {
  expect(r).toEqual({
    id: 1,
    name: 'x',
    total: 2,
  });
}
