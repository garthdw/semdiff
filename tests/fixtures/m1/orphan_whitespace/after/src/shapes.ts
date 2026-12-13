export function area(w: number, h: number): number {
  return w * h;
}

export function perimeter(w: number, h: number): number {
  return 2 * (w + h);
}
export function diagonal(w: number, h: number): number {
  return Math.sqrt(w * w + h * h);
}

export class Box {
  open(): void {}

  close(): void {}
}
