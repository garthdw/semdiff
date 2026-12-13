local M = {}

function M.sum(a, b)
  local total = a + b
  if total > 10 then
    total = 10
  end
  return total
end

return M
