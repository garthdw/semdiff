export class Circle {
  area(side: number): number {
    return side * side;
  }
}

export class Triangle {
  label(): string {
    return "shape";
  }

  sides(): number {
    return 3;
  }
}
