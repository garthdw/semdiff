local M = { sub = {} }

function M.sub.parse(text)
  return tonumber(text)
end

function M.sub:render(value)
  return tostring(value)
end

function M.top()
  return M.sub.parse("1")
end

return M
