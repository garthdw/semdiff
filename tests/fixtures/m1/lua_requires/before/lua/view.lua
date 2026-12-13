local cart = require("cart")
local util = require("util")

local M = {}

function M.show(amount)
  return util.pad(cart.format_price(amount))
end

return M
