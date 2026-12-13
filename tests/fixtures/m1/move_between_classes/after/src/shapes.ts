export class Circle {
  area(): number {
    return Math.PI * this.radius ** 2;
  }

  describe(): string {
    return "round";
  }
}

export class Square {
  area(): number {
    return this.side ** 2;
  }

  scale(factor: number): void {
    this.radius *= factor;
  }
}
