local cart = require("cart")

local function helper(amount)
  return cart.format_price(amount)
end

describe("cart", function()
  it("formats a price", function()
    assert.equals("$1.00", cart.format_price(1))
  end)
end)
