local M = {}

local function round(amount)
  return math.floor(amount * 100 + 0.5) / 100
end

--- Formats an amount as dollars.
function M.format_money(amount)
  return string.format("$%.2f", amount)
end

function M.add(items, item)
  table.insert(items, item)
  return items
end

function M:total()
  local sum = 0
  for _, item in ipairs(self.items) do
    sum = sum + item.price * item.quantity
  end
  return round(sum)
end

return M
