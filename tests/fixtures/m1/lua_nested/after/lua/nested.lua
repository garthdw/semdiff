local M = { sub = {} }

function M.sub.parse(text)
  return tonumber(text, 10)
end

function M.sub:render(value)
  return string.format('%s', value)
end

function M.top()
  return M.sub.parse("1")
end

return M
