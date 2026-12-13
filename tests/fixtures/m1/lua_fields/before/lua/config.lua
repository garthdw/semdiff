local M = {
  name = "cart",
  retries = 3,
  verbose = false,
}

M.version = "1.0.0"
M.defaults = { currency = "USD" }

function M.currency()
  return M.defaults.currency
end

return M
