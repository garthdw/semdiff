import { log, warn } from "./log";

export function total(a: number, b: number): number {
  log("total");
  return a + b + 1;
}

register(total, 20);
