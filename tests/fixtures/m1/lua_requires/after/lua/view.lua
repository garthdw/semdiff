local cart = require("shop.cart")
local util = require("util")
local fmt = require("fmt")

local M = {}

function M.show(amount)
  return util.pad(cart.format_price(amount))
end

return M
