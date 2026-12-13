export class Square {
  area2(): number {
    return this.side ** 2;
  }
}

export class Circle {
  area2(): number {
    return Math.PI * this.radius ** 2;
  }

  describe(): string {
    return "circle";
  }

  scale(factor: number): void {
    this.radius *= factor;
  }
}
