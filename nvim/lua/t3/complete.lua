-- Completion in the reply buffer, from the thread's own machine and worktree (the daemon's
-- `complete` request reads them there, locally or over SSH):
--
--   /name   at the start of a line: t3code-nvim's own commands (/answer, /stop, …) and the
--           skills and slash commands the thread's provider has (project, user, plugins)
--   $name   Codex skills (Codex threads)
--   @path   files and folders in the thread's worktree (else its project root), relative to it
--
-- The menu opens as you type and narrows (fuzzy) with every key; <Tab>/<S-Tab> move in it,
-- <C-y> takes the item. Listings are cached per thread for a while; `omnifunc` (<C-x><C-o>)
-- works too. `vim.g.t3_complete = false` turns the automatic menu off.
local proto = require("t3.proto")

local M = {}

--- t3code-nvim's own reply commands (t3.init's M.command), shown first under `/`.
M.LOCAL = {
  { name = "answer", info = "Answer the thread's questions" },
  { name = "stop", info = "Stop the running turn" },
  { name = "settle", info = "Settle the thread" },
  { name = "open", info = "Open the thread in the browser" },
  { name = "verbose", info = "Show or hide reasoning" },
  { name = "v", info = "Show or hide reasoning" },
  { name = "more", info = "Load older history" },
}
M.is_local = {}
for _, c in ipairs(M.LOCAL) do
  M.is_local[c.name] = true
end

--- How long a listing is reused (ms).
M.TTL = { files = 20000, commands = 60000 }
--- At most this many menu items.
M.MAX = 150

local cache = {} -- "<key>\0<what>" -> { at, items?, err?, waiting = {fn…} }

local function now() return (vim.uv or vim.loop).now() end

--- The listing for a chat's thread: cb(items) now if cached, else after the daemon answers
--- (cb(nil) when it can't be had). Returns the items if they are cached.
function M.fetch(chat, what, cb)
  if not chat.key then return nil end
  local id = chat.key .. "\0" .. what
  local e = cache[id]
  if e and e.items and now() - e.at < M.TTL[what] then return e.items end
  if e and e.err and now() - e.at < 5000 then return nil end -- don't hammer a failing machine
  if e and e.waiting then
    if cb then table.insert(e.waiting, cb) end
    return e.items -- stale ones meanwhile
  end
  local stale = e and e.items
  e = { at = now(), items = stale, waiting = { cb } }
  cache[id] = e
  chat.client:request("complete", { key = chat.key, what = what }, function(err, res)
    local waiting = e.waiting
    e.waiting = nil
    e.at = now()
    if err then
      e.err = err
      if not e.told then
        e.told = true
        vim.notify("t3: completion: " .. proto.message_for(err), vim.log.levels.WARN)
      end
    else
      e.err = nil
      e.items = type(res) == "table" and res.items or {}
      e.cwd = res and res.cwd
      e.truncated = res and res.truncated
    end
    for _, fn in ipairs(waiting or {}) do
      pcall(fn, e.items)
    end
  end, { timeout_ms = 30000 })
  return stale
end

--- Forget cached listings (all, or one thread's).
function M.clear(key)
  for id in pairs(cache) do
    if not key or id:sub(1, #key + 1) == key .. "\0" then cache[id] = nil end
  end
end

--- What is being completed at the cursor: trigger ("/", "$" or "@"), the typed text after
--- it, and the 0-based byte column where the trigger is. nil when nothing is.
function M.context(line, col)
  local before = line:sub(1, col)
  local lead, word = before:match("^(%s*)/([%w_:%.%-]*)$")
  if lead then return "/", word, #lead end
  local pre, trig, rest = before:match("^(.-)([@$])([^%s@$]*)$")
  if trig and (pre == "" or pre:match("%s$")) then
    if trig == "$" and not rest:match("^[%w_:%.%-]*$") then return nil end
    return trig, rest, #pre
  end
end

local function kind_letter(k) return ({ file = "f", dir = "d", skill = "s", command = "c" })[k] or "" end

local function to_item(word, abbr, kind, menu, info)
  return { word = word, abbr = abbr, kind = kind, menu = menu, info = info or "", icase = 1, dup = 0, empty = 0 }
end

--- The menu for `trigger` + `typed` from a listing (nil: still loading).
function M.items(trigger, typed, listing)
  local cands = {}
  if trigger == "/" then
    for _, c in ipairs(M.LOCAL) do
      table.insert(cands, { word = "/" .. c.name, kind = "command", info = c.info, source = "t3" })
    end
    for _, it in ipairs(listing or {}) do
      if it.word:sub(1, 1) == "/" and not M.is_local[it.word:sub(2)] then table.insert(cands, it) end
    end
  elseif trigger == "$" then
    for _, it in ipairs(listing or {}) do
      if it.word:sub(1, 1) == "$" then table.insert(cands, it) end
    end
  else
    cands = listing or {}
  end
  local picked
  if typed == "" then
    if trigger == "@" then
      -- nothing typed yet: the top level first
      picked = {}
      for _, it in ipairs(cands) do
        local w = it.word:gsub("/$", "")
        if not w:find("/", 1, true) then table.insert(picked, it) end
      end
      table.sort(picked, function(a, b)
        if (a.kind == "dir") ~= (b.kind == "dir") then return a.kind == "dir" end
        return a.word < b.word
      end)
    else
      picked = cands
    end
  else
    local key = trigger == "@" and "word" or "name"
    if key == "name" then
      for _, it in ipairs(cands) do
        it.name = it.word:sub(2)
      end
    end
    local ok, res = pcall(vim.fn.matchfuzzy, cands, typed, { key = key, limit = M.MAX })
    picked = ok and res or {}
  end
  local out = {}
  for i, it in ipairs(picked) do
    if i > M.MAX then break end
    local word = trigger == "@" and ("@" .. it.word) or it.word
    table.insert(out, to_item(word, word, kind_letter(it.kind), it.source or it.kind, it.info))
  end
  return out
end

local function listing_for(chat, trigger, refresh)
  return M.fetch(chat, trigger == "@" and "files" or "commands", refresh)
end

--- Show (or update) the menu for what is at the cursor in `buf`.
local function refresh(chat, buf)
  if vim.api.nvim_get_current_buf() ~= buf or not vim.fn.mode():match("^i") then return end
  local row, col = unpack(vim.api.nvim_win_get_cursor(0))
  local line = vim.api.nvim_buf_get_lines(buf, row - 1, row, false)[1] or ""
  local trigger, typed, start = M.context(line, col)
  if not trigger then return end
  typed = typed or ""
  if trigger == "/" and row > 1 then
    -- a command is the message's first word
    local above = vim.api.nvim_buf_get_lines(buf, 0, row - 1, false)
    for _, l in ipairs(above) do
      if l:find("%S") then return end
    end
  end
  local listing = listing_for(chat, trigger, function()
    vim.schedule(function() refresh(chat, buf) end)
  end)
  if trigger ~= "/" and not listing then return end -- loading; shown when it comes
  local items = M.items(trigger, typed, listing)
  -- the word is already complete: no menu for it
  if #items == 0 or (#items == 1 and items[1].word == trigger .. typed and not typed:match("/$")) then
    if vim.fn.pumvisible() == 1 then vim.fn.complete(start + 1, {}) end
    return
  end
  vim.fn.complete(start + 1, items)
end

--- Show the menu for what is at the cursor now (what typing does; for mappings and tests).
function M.refresh_current()
  local buf = vim.api.nvim_get_current_buf()
  if M.chats[buf] then refresh(M.chats[buf], buf) end
end

--- omnifunc for the reply buffer.
function M.omnifunc(findstart, base)
  local buf = vim.api.nvim_get_current_buf()
  local chat = M.chats[buf]
  local row, col = unpack(vim.api.nvim_win_get_cursor(0))
  local line = vim.api.nvim_buf_get_lines(buf, row - 1, row, false)[1] or ""
  local trigger, _, start = M.context(line, col)
  if findstart == 1 then return trigger and start or -3 end
  if not chat or not trigger then return {} end
  local typed = base:sub(2)
  local listing = listing_for(chat, trigger)
  if not listing and trigger ~= "/" then
    -- wait a little for the first listing
    vim.wait(3000, function() return listing_for(chat, trigger) ~= nil end, 20)
    listing = listing_for(chat, trigger)
  end
  return M.items(trigger, typed, listing)
end

M.chats = setmetatable({}, { __mode = "v" })

--- Completion for a reply buffer of `chat` (one with a thread key, or one that gets one).
function M.attach(buf, chat)
  M.chats[buf] = chat
  vim.bo[buf].omnifunc = "v:lua.require't3.complete'.omnifunc"
  pcall(function() vim.bo[buf].completeopt = "menuone,noselect,popup" end)
  local group = vim.api.nvim_create_augroup("t3_complete_" .. buf, { clear = true })
  local function changed(ev)
    if vim.g.t3_complete == false then return end
    -- while moving in the menu, the selected item is inserted: leave the menu be
    if ev.event == "TextChangedP" and vim.fn.complete_info({ "selected" }).selected ~= -1 then return end
    refresh(chat, buf)
  end
  vim.api.nvim_create_autocmd({ "TextChangedI", "TextChangedP" }, { group = group, buffer = buf, callback = changed })
  vim.api.nvim_create_autocmd("InsertEnter", {
    group = group,
    buffer = buf,
    callback = function()
      -- warm the caches, so the first menu is quick
      if vim.g.t3_complete ~= false and chat.key then
        M.fetch(chat, "commands")
        M.fetch(chat, "files")
      end
    end,
  })
  vim.api.nvim_create_autocmd(
    "BufWipeout",
    { group = group, buffer = buf, callback = function() M.chats[buf] = nil end }
  )
  local function pum(key, fallback)
    return function() return vim.fn.pumvisible() == 1 and vim.keycode(key) or vim.keycode(fallback) end
  end
  vim.keymap.set("i", "<Tab>", pum("<C-n>", "<Tab>"), { buffer = buf, expr = true, desc = "T3: next completion" })
  vim.keymap.set(
    "i",
    "<S-Tab>",
    pum("<C-p>", "<S-Tab>"),
    { buffer = buf, expr = true, desc = "T3: previous completion" }
  )
end

return M
