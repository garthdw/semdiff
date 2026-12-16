export function legacy(): number {
  const make = create<import("./shapes").Shape>();
  return make.size;
}

export function area(width: number, height: number): number {
  return width * height;
}

export function total(a: number, b: number): number {
  const sum = a + b;
  return sum + 1;
}
