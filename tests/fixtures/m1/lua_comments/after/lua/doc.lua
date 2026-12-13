local M = {}

-- Adds two numbers together.
--- @param a number
--- @param b number
function M.add(a, b)
  return a + b
end

--[[
  Subtracts the second from the first.
]]
function M.sub(a, b)
  return a - b
end

-- detached, still

function M.mul(a, b)
  return a * b
end

return M
