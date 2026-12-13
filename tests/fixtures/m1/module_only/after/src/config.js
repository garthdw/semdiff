import { readFileSync } from "fs";
import { join } from "path";

const limit = 20;

export function load(path) {
  return readFileSync(path, "utf8");
}

init(1);
