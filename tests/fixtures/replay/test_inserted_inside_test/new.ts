test("parseRecipe - basic soups", () => {
  expect(parseRecipe("a")).toEqual({
    source: "raw",
  })
})
test("parseRecipe - hot+spicy and cold+spicy", () => {
  expect(parseRecipe("\x00")).toEqual({
  })
  for (const dishName of validDishNames) {
  }
})
