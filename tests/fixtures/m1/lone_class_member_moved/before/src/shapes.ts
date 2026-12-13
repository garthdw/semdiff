export class Square {
  area(side: number): number {
    return side * side;
  }

  perimeter(side: number): number {
    return 4 * side;
  }
}

export class Circle {
  label(): string {
    return "shape";
  }
}
