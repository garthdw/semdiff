import { readFileSync } from "fs";

const limit = 10;

export function load(path) {
  return readFileSync(path, "utf8");
}

init();
