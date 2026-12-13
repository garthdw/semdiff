export function area(width: number, height: number): number {
  return width * height;
}

export class Circle {
  radius = 1;

  diameter(): number {
    return this.radius * 2;
  }
}
