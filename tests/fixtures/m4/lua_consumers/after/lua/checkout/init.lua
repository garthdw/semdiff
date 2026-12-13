local cart = require("cart")

local M = {}

function M.receipt(amount)
  return "total " .. cart.format_price(amount)
end

return M
