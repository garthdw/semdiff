local M = {
  name = "cart",
  retries = 5,
  verbose = false,
}

M.version = "1.1.0"
M.defaults = { currency = "EUR" }

function M.currency()
  return M.defaults.currency
end

return M
