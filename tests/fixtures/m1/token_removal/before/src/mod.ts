import { log, warn } from "./log";

export function run(items: string[], verbose: boolean): void {
  log("start", items.length);
  warn("careful" + items.join(","));
}
