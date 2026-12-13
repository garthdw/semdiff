local M = {}

function M.total(items)
  return #items
end

function M:name()
  return "cart"
end

return M
