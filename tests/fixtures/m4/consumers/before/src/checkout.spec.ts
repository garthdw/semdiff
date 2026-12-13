import { expect, it } from "vitest";
import { render } from "./checkout";
import { Cart } from "./cart";

it("renders", () => {
  expect(render(new Cart())).toBe("$0.01");
});
