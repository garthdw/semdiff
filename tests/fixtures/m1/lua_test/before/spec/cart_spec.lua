local cart = require("cart")

local function item(price)
  return { price = price, quantity = 1 }
end

describe("cart", function()
  it("adds an item", function()
    local items = cart.add({}, item(2))
    assert.equals(1, #items)
  end)

  it("formats a price", function()
    assert.equals("$1.00", cart.format_price(1))
  end)
end)
