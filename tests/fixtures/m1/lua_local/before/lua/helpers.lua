local function trim(s)
  return (s:gsub("^%s+", ""))
end

local function shout(s)
  return s:upper()
end

return { trim = trim, shout = shout }
