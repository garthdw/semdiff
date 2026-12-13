import { log } from "./log";

export function total(a: number, b: number): number {
  log("total");
  return a + b;
}

register(total, 10);
