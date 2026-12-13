import { describe, expect, it } from "vitest";
import { formatPrice } from "./cart";

describe("cart", () => {
  it("formats prices", () => {
    expect(formatPrice(150)).toBe("$1.50");
  });
});
