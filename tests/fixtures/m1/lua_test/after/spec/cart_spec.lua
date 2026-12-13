local cart = require("cart")

local function item(price)
  return { price = price, quantity = 1 }
end

describe("cart", function()
  it("adds an item", function()
    local items = cart.add({}, item(3))
    assert.equals(1, #items)
  end)

  it("rejects a negative price", function()
    assert.has_error(function() cart.add({}, item(-1)) end)
  end)

  it("formats a price", function()
    assert.equals("$1.50", cart.format_price(1.5))
  end)
end)
