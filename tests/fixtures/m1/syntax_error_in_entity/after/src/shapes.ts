export function legacy(): number {
  const make = create<import("./shapes").Shape>();
  return make.size * 2;
}

export function total(a: number): number {
  return a + 2;
}
