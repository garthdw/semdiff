local M = {}

local function round(amount)
  return math.floor(amount * 100 + 0.5) / 100
end

function M.format_price(amount)
  return string.format("$%.2f", amount)
end

function M:total()
  local sum = 0
  for _, item in ipairs(self.items) do
    sum = sum + item.price * item.quantity
  end
  return sum
end

function M.unused()
  return nil
end

function M.tally(items)
  return M.total({ items = items })
end

return M
