import { log } from "./log";

export function run(items: string[]): void {
  log("start");
  warn("careful" + items.join(", "));
}
