-- t3.nvim: a T3 Code thread as two buffers.
--   top:    the transcript (markdown, read-only, follows the thread live)
--   bottom: your reply (a normal buffer: edit as usual, :w sends it)
-- Everything T3 (sign-in, linked machines, polling) lives in the t3z daemon (`t3z serve`),
-- which this talks to over its socket (t3.client). This only draws.
--
-- Modules: client (the socket), proto (names, errors, versions), chat (transcript), reply
-- (the reply buffer), ask (questions), image (kitty images).
local client = require("t3.client")
local proto = require("t3.proto")
local chat_mod = require("t3.chat")
local reply = require("t3.reply")

local M = {}

local chats = {}  -- buffer number (transcript or input) -> chat
local by_key = {} -- key -> chat

--- The t3z binary: $T3Z_BIN, the repo's release build, its debug build, or `t3z` on PATH.
M.bin = client.bin

local listening -- the shared client's global handlers are installed

local function conn()
  local c = client.get()
  if listening ~= c then
    listening = c
    c:on_status(function()
      for _, chat in pairs(by_key) do chat_mod.redraw_bars(chat) end
    end)
    -- messages about no thread shown here (login, machines, other threads)
    c:on("info", function(p)
      vim.notify("t3: " .. p.msg, vim.log.levels.INFO)
      local url = M._login_pending and p.msg:match("(https?://%S+)")
      if url then
        M._login_pending = false
        pcall(vim.ui.open, url)
      end
    end)
    c:on("error", function(p)
      vim.notify("t3: " .. proto.message_for({ kind = p.code, message = p.msg, tool = p.tool }), vim.log.levels.ERROR)
    end)
  end
  return c
end

M.conn = conn

--- The local environment's id, from the daemon's `status` (it knows the machines once it has
--- read T3's environment list; until then this asks again, for up to 5 s).
local function local_env(c, cb, tries)
  tries = tries or 0
  c:request("status", nil, function(err, st)
    if err then return cb(nil, err) end
    for _, e in ipairs(type(st) == "table" and st.envs or {}) do
      if e["local"] then return cb(e.id) end
    end
    if tries >= 20 then return cb(nil, { kind = "transport", message = "the daemon doesn't know this machine yet (is T3 running?)" }) end
    vim.defer_fn(function() local_env(c, cb, tries + 1) end, 250)
  end)
end

local function subscribe(chat)
  by_key[chat.key] = chat
  pcall(vim.api.nvim_buf_set_name, chat.ibuf, "t3-reply://" .. chat.key)
  chat.client:open(chat.key, { history = 60, osc = chat.dedicated and true or false }, function(method, ev)
    chat_mod.on_event(chat, method, ev)
  end)
end

local function show(chat)
  vim.api.nvim_win_set_buf(0, chat.tbuf)
  local iwin = vim.fn.bufwinid(chat.ibuf)
  if iwin == -1 then
    vim.cmd("botright 8split")
    vim.api.nvim_win_set_buf(0, chat.ibuf)
  else
    vim.api.nvim_set_current_win(iwin)
  end
  chat_mod.redraw_bars(chat)
end

--- Open a thread. opts: { thread, env?, key?, keep?, dedicated?, tag? }
---   key        "<env>:<thread>" instead of thread + env; with neither env nor key, this machine
---   keep       it was opened on purpose while settled: don't close on `settled`
---   dedicated  this Neovim exists only for the chat (the board's panes): quit when it's
---              settled, and carry its inbox signals (`thread.open{osc}`)
---   tag        the board's short tag for the pane (its name follows the thread's state)
function M.open(opts)
  if type(opts) == "string" then opts = { thread = opts } end
  local env, thread = opts.env, opts.thread
  if opts.key then env, thread = proto.split_key(opts.key) end
  if not thread or thread == "" then
    return vim.notify("t3: which thread?", vim.log.levels.ERROR)
  end
  local key = env and proto.key(env, thread) or nil
  local existing = key and by_key[key]
  if existing and vim.api.nvim_buf_is_valid(existing.tbuf) and vim.api.nvim_buf_is_valid(existing.ibuf) then
    show(existing)
    vim.cmd("startinsert")
    return existing
  end

  local c = conn()
  local chat = { thread = thread, env = env, key = key, keep = opts.keep, dedicated = opts.dedicated,
                 tag = opts.tag, client = c }
  chat_mod.create(chat)
  reply.create(chat, M.command)
  chats[chat.tbuf], chats[chat.ibuf] = chat, chat

  vim.api.nvim_create_autocmd("BufWipeout", {
    buffer = chat.tbuf,
    callback = function()
      chat.closed = true
      chats[chat.tbuf] = nil
      if chat.ibuf then chats[chat.ibuf] = nil end
      if chat.key and by_key[chat.key] == chat then
        by_key[chat.key] = nil
        chat.client:close_thread(chat.key)
      end
    end,
  })

  chat_mod.redraw_bars(chat)
  if key then
    subscribe(chat)
  else
    local_env(c, function(id, err)
      if not id then
        return vim.notify("t3: " .. proto.message_for(err), vim.log.levels.ERROR)
      end
      if chat.closed then return end
      chat.env, chat.key = id, proto.key(id, thread)
      local other = by_key[chat.key]
      if other and other ~= chat then return show(other) end
      subscribe(chat)
    end)
  end
  vim.cmd("startinsert")
  return chat
end

local function current()
  local chat = chats[vim.api.nvim_get_current_buf()]
  if not chat then vim.notify("t3: not in a T3 chat", vim.log.levels.WARN) end
  return chat
end

--- :T3Attach <file>
function M.attach(path)
  local chat = current()
  if not chat then return end
  path = vim.fn.fnamemodify(vim.fn.expand(path), ":p")
  if vim.fn.filereadable(path) == 0 then
    return vim.notify("t3: no such file: " .. path, vim.log.levels.ERROR)
  end
  reply.add_attachment(chat, path)
end

--- :T3Paste (the clipboard's image)
function M.paste()
  local chat = current()
  if chat and not reply.paste_image(chat) then vim.notify("t3: no image on the clipboard", vim.log.levels.WARN) end
end

local function report(what)
  return function(err)
    if err then vim.notify("t3: " .. what .. ": " .. proto.message_for(err), vim.log.levels.ERROR) end
  end
end

--- A chat command (:T3Answer, :T3Stop, …, or `/name` in the reply).
function M.command(name, chat)
  chat = chat or current()
  if not chat then return end
  if name == "open" then
    local link = chat.meta and chat.meta.link
    if link and link:match("^https?://") then vim.ui.open(link) else vim.notify("t3: no web link", vim.log.levels.WARN) end
    return
  end
  if not chat.key then return vim.notify("t3: not connected to the thread yet", vim.log.levels.WARN) end
  local c, key = chat.client, chat.key
  if name == "answer" then
    c:request("questions", { key = key }, report("questions"))
  elseif name == "settle" or name == "stop" then
    c:request(name, { key = key }, report(name))
  elseif name == "v" or name == "verbose" then
    c:request("verbose", { key = key }, report("verbose"))
  elseif name == "more" then
    M.more(chat)
  else
    vim.notify("t3: unknown command /" .. name, vim.log.levels.WARN)
  end
end

--- :T3More: older history above what the chat shows.
function M.more(chat)
  chat = chat or current()
  if not chat or not chat.key then return end
  if chat.more_first == 0 then return vim.notify("t3: that's the start of the thread", vim.log.levels.INFO) end
  chat.client:request("thread.more", { key = chat.key, before = chat.more_first or 0 }, function(err, res)
    if err then return report("more")(err) end
    chat.more_first = res.first or 0
    if #(res.lines or {}) == 0 then return vim.notify("t3: that's the start of the thread", vim.log.levels.INFO) end
    chat_mod.prepend(chat, res.lines)
  end)
end

--- :T3Login: the daemon runs T3's sign-in; its URL (an `info` event) opens in the browser.
function M.login()
  M._login_pending = true
  conn():request("login", nil, function(err)
    M._login_pending = false
    if err then vim.notify("t3: login: " .. proto.message_for(err), vim.log.levels.ERROR) end
  end, { timeout_ms = 15 * 60 * 1000 })
end

--- The T3 app. For now only its role: `app{main = true}` makes this Neovim the daemon's `main`
--- client (focus requests come here).
-- TODO(06): the list, layout, new thread, settle, snooze presets.
function M.app(opts)
  opts = opts or {}
  if opts.main then conn():set_role("main") end
end

M._chats = function() return by_key end

return M
