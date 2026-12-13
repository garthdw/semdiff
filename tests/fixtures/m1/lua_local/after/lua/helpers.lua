local function trim(s)
  return (s:gsub("^%s+", ""):gsub("%s+$", ""))
end

local function shout(s)
  return s:upper() .. "!"
end

local function whisper(s)
  return s:lower()
end

return { trim = trim, shout = shout, whisper = whisper }
