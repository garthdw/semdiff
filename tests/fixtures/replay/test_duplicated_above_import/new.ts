test("adds up the prices", () => {
  expect(totalLabel([100, 250])).toBe("$3.50");
});

import { totalLabel } from "./cart";
test("adds up the prices", () => {
  expect(totalLabel([100, 250])).toBe("$3.50");
});
