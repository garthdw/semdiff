local M = {}

-- Adds two numbers.
--- @param a number
function M.add(a, b)
  return a + b
end

--[[
  Subtracts.
]]
function M.sub(a, b)
  return a - b
end

-- detached

function M.mul(a, b)
  return a * b
end

return M
