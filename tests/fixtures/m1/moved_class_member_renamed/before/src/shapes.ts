export class Circle {
  area(): number {
    return Math.PI * this.radius ** 2;
  }

  describe(): string {
    return "circle";
  }

  scale(factor: number): void {
    this.radius *= factor;
  }
}

export class Square {
  area(): number {
    return this.side ** 2;
  }
}
