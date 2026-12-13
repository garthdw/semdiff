export function check(r: Result) {
  expect(r).toEqual({
    first: 1,
    second: 2,
    third: 3,
    fourth: 4,
    fifth: 5,
    sixth: 6,
    seventh: 7,
    eighth: 8,
    ninth: 9,
    tenth: 10,
  });
  expect(r).toEqual({
    id: 1,
    name: 'x',
    total: 1,
  });
}
