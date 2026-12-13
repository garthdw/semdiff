import { keep } from "./keep";

export class Greeter {
  greet(name: string): string {
    return "hello " + name + keep;
  }
}
