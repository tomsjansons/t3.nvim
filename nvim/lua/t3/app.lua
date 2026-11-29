-- The T3 app: one tab with the thread list on the left, the chat top right and its reply
-- below (8 rows).
--
--   * `open(key)` shows a thread's chat and reply in the right-hand windows (made again if
--     closed); buffers stay when you switch threads, so drafts survive;
--   * the last `vim.g.t3_max_followed` (6) threads shown are followed; older ones get
--     `thread.close` (their buffers stay; showing one again replays it);
--   * `viewing{key, focused}` tells the daemon which chat has focus (none: null);
--   * a `focus{key}` event (an inbox jump) shows that thread with the reply focused, and asks
--     its questions when it needs you;
--   * when the shown thread turns needs_you, its questions are asked, unless you are typing
--     in its reply: then its bar says so.
--
-- As `main` (opts.main, or $T3CODE_NVIM_ROLE=main: the T3 tab of `t3code-nvim up`) it takes the whole tab;
-- otherwise it opens in a new one.
local client = require("t3.client")
local list = require("t3.list")
local chat_mod = require("t3.chat")
local reply = require("t3.reply")
local proto = require("t3.proto")

local A = {}

A.lru = {}    -- followed keys, most recently shown first
A.drafts = {} -- "t3-new://…" -> draft {ibuf, env, project}

local function t3() return require("t3") end
local function conn() return t3().conn() end

local function win_ok(w) return w and vim.api.nvim_win_is_valid(w) and vim.api.nvim_win_get_tabpage(w) == A.tab end
local function tab_ok() return A.tab and vim.api.nvim_tabpage_is_valid(A.tab) end

--- The list's width: vim.g.t3_list_width, "NN%" of the editor (default "30%") or columns.
function A.list_width()
  local w = vim.g.t3_list_width or "30%"
  if type(w) == "string" and w:match("^%d+%%$") then
    return math.max(20, math.floor(vim.o.columns * tonumber(w:match("%d+")) / 100))
  end
  return tonumber(w) or math.floor(vim.o.columns * 0.3)
end

local function scratch(lines, name)
  local b = vim.api.nvim_create_buf(false, true)
  vim.api.nvim_buf_set_lines(b, 0, -1, false, lines)
  vim.bo[b].modifiable = false
  vim.bo[b].bufhidden = "hide"
  if name then pcall(vim.api.nvim_buf_set_name, b, name) end
  return b
end

local function blank_chat()
  if not (A.blank and vim.api.nvim_buf_is_valid(A.blank)) then
    A.blank = scratch({ "", "  Pick a thread on the left (j/k, <CR>), or n for a new one. g? for help." }, "t3://none")
  end
  return A.blank
end

local function set_buf(w, b)
  if vim.api.nvim_win_get_buf(w) ~= b then vim.api.nvim_win_set_buf(w, b) end
end

--- Make sure the tab has its three windows, making again any that was closed.
function A.layout()
  if not tab_ok() then return false end
  local back = vim.api.nvim_get_current_win()
  local cur_tab = vim.api.nvim_get_current_tabpage()
  if cur_tab ~= A.tab then vim.api.nvim_set_current_tabpage(A.tab) end
  local function from(w, cmd)
    vim.api.nvim_set_current_win(w)
    vim.cmd(cmd)
    return vim.api.nvim_get_current_win()
  end
  if not (win_ok(A.list_win) or win_ok(A.chat_win) or win_ok(A.reply_win)) then
    A.list_win = vim.api.nvim_tabpage_get_win(A.tab)
  end
  if not win_ok(A.list_win) then
    A.list_win = from(win_ok(A.chat_win) and A.chat_win or A.reply_win, "topleft vsplit")
  end
  if not win_ok(A.chat_win) then
    if win_ok(A.reply_win) then
      A.chat_win = from(A.reply_win, "aboveleft split")
    else
      A.chat_win = from(A.list_win, "botright vsplit")
    end
    set_buf(A.chat_win, blank_chat())
  end
  if not win_ok(A.reply_win) then
    A.reply_win = from(A.chat_win, "belowright 8split")
    set_buf(A.reply_win, blank_chat())
  end
  set_buf(A.list_win, list.buffer())
  list.setup_win(A.list_win)
  pcall(vim.api.nvim_win_set_width, A.list_win, A.list_width())
  pcall(vim.api.nvim_win_set_height, A.reply_win, 8)
  vim.wo[A.reply_win].winfixheight = true
  if vim.api.nvim_win_is_valid(back) then
    vim.api.nvim_set_current_win(back)
  elseif vim.api.nvim_tabpage_is_valid(cur_tab) then
    vim.api.nvim_set_current_tabpage(cur_tab)
  end
  return true
end

-- ── following ───────────────────────────────────────────────────────────────

--- How many threads stay followed.
function A.max_followed() return tonumber(vim.g.t3_max_followed) or 6 end

--- Keys followed by the app (the list colours their glyphs).
function A.open_keys()
  local s = {}
  for _, k in ipairs(A.lru) do s[k] = true end
  return s
end

local function shown_elsewhere(chat)
  for _, w in ipairs(vim.fn.win_findbuf(chat.tbuf)) do
    if w ~= A.chat_win then return true end
  end
  return false
end

--- `key` was just shown: first in the LRU; the oldest past the limit are unfollowed (unless
--- some other window shows them).
function A.touch(key)
  for i, k in ipairs(A.lru) do
    if k == key then table.remove(A.lru, i); break end
  end
  table.insert(A.lru, 1, key)
  local chats = t3()._chats()
  local i = #A.lru
  while #A.lru > A.max_followed() and i > 1 do
    local k = A.lru[i]
    local chat = chats[k]
    if not chat or not shown_elsewhere(chat) then
      table.remove(A.lru, i)
      if chat then t3().unfollow(chat) end
    end
    i = i - 1
  end
end

--- Show a thread in the right-hand windows. opts: { focus (the reply), insert }.
function A.show(key, opts)
  opts = opts or {}
  if not tab_ok() then A.start() end
  A.layout()
  local chat = t3().chat_for(key)
  A.current = key
  set_buf(A.chat_win, chat.tbuf)
  chat_mod.setup_win(A.chat_win)
  set_buf(A.reply_win, chat.ibuf)
  reply.setup_win(A.reply_win)
  A.touch(key)
  chat_mod.redraw_bars(chat)
  list.redraw()
  if opts.focus then
    vim.api.nvim_set_current_tabpage(A.tab)
    vim.api.nvim_set_current_win(A.reply_win)
    if opts.insert then vim.cmd("startinsert") end
  end
  A.viewing()
  return chat
end

--- Open a thread: shown, the reply focused (in insert with opts.insert).
function A.open(key, opts)
  return A.show(key, vim.tbl_extend("force", { focus = true }, opts or {}))
end

--- Preview a thread (focus stays where it is).
function A.preview(key)
  return A.show(key, { focus = false })
end

-- ── questions ───────────────────────────────────────────────────────────────

--- Whether you are typing in the chat's reply (insert mode there).
function A.typing(chat)
  local mode = vim.api.nvim_get_mode().mode
  return mode:sub(1, 1) == "i" and vim.api.nvim_get_current_buf() == chat.ibuf
end

--- Whether the current window shows the chat or its reply.
local function looking_at(chat)
  local b = vim.api.nvim_get_current_buf()
  return b == chat.tbuf or b == chat.ibuf
end

--- Ask the thread's questions now if you are looking at it (its chat or reply window has
--- focus) and not typing in its reply; otherwise say so in its reply's bar.
function A.maybe_ask(chat)
  if A.typing(chat) or not looking_at(chat) then
    chat.ask_hint = true
    chat_mod.redraw_bars(chat)
    return
  end
  chat.client:request("questions", { key = chat.key }, function(err)
    if err then vim.notify("t3: questions: " .. proto.message_for(err), vim.log.levels.ERROR) end
  end)
end

local function state_of(key)
  local chat = t3()._chats()[key]
  local st = chat and chat.status and chat.status.state
  if st then return st end
  local row = list.rows[key]
  return row and row.state
end

--- An inbox jump: show the thread with its reply focused; ask its questions if it needs you.
function A.on_focus(key)
  if not proto.split_key(key) then return end
  if not tab_ok() then A.start() end
  local chat = A.open(key, { insert = false })
  if state_of(key) == "needs_you" then
    A.maybe_ask(chat)
  else
    vim.cmd("startinsert")
  end
end

local function on_chat_event(chat, method, ev, prev)
  if method == "focus" then
    return A.on_focus(chat.key)
  end
  if method == "state" and chat.key == A.current and prev ~= nil and prev ~= "needs_you" and ev.state == "needs_you" then
    A.maybe_ask(chat)
  end
end

-- ── viewing ─────────────────────────────────────────────────────────────────

--- Tell the daemon which chat has focus (only when that changes).
--- When Neovim itself loses focus, the chat stays the one on screen, unfocused.
function A.viewing()
  local chat = t3().chat_of(vim.api.nvim_get_current_buf())
  local key = chat and not chat.unfollowed and chat.key or nil
  local focused = key ~= nil and not A.focus_lost
  local sig = (key or "") .. "|" .. tostring(focused)
  if sig == A.last_viewing then return end
  A.last_viewing = sig
  conn():request("viewing", { key = key, focused = focused }, function() end)
end

-- ── a new thread ────────────────────────────────────────────────────────────

--- Write a new thread's first message: a `t3-new://<env>/<project>` buffer in the reply
--- window; :w launches it (attachment lines as in a reply) and then shows the new thread.
function A.draft(env, project)
  if not tab_ok() then A.start() end
  A.layout()
  local name = "t3-new://" .. env.id .. "/" .. project.id
  local d = A.drafts[name]
  if not (d and vim.api.nvim_buf_is_valid(d.ibuf)) then
    -- the id T3 dedupes launches by: kept until it starts, so a retry can't start a second one
    d = { env = env, project = project, draft = true,
          request_id = string.format("t3code-nvim-%d-%x-%04x", vim.uv.os_getpid(), vim.uv.hrtime(), math.random(0, 0xffff)) }
    reply.make_buffer(d, name, function() A.launch(d) end)
    A.drafts[name] = d
  end
  local title = project.title or project.id
  d.info = d.info or scratch({ "", "  New thread on " .. env.label .. " · " .. title, "",
    "  Write the first message below; :w starts it.",
    "  ![name](path) lines attach files; Ctrl+V pastes an image." }, name .. " (about)")
  A.current = nil
  set_buf(A.chat_win, d.info)
  set_buf(A.reply_win, d.ibuf)
  reply.setup_win(A.reply_win)
  vim.wo[A.chat_win].winbar = "%#Title# new thread %*%#Comment#" .. env.label .. " · " .. title .. "%*"
  vim.wo[A.reply_win].winbar = "%#Comment# first message · :w starts the thread%*"
  vim.api.nvim_set_current_tabpage(A.tab)
  vim.api.nvim_set_current_win(A.reply_win)
  vim.cmd("startinsert")
  A.viewing()
  return d
end

--- :w in a draft: `launch`, then show the new thread.
function A.launch(d)
  local lines = vim.api.nvim_buf_get_lines(d.ibuf, 0, -1, false)
  local text, files = reply.split(lines)
  if text == "" and #files == 0 then return vim.notify("t3: write the first message first", vim.log.levels.WARN) end
  if d.launching then return end
  d.launching = true
  vim.notify("t3: starting the thread…", vim.log.levels.INFO)
  local params = { env = d.env.id, project = d.project.id, message = text, files = #files > 0 and files or nil,
                   client_request_id = d.request_id }
  -- past the daemon's own deadline (an op with files: 300 s + 10 s grace; a launch: 120 + 10)
  local timeout = #files > 0 and A.LAUNCH_FILES_TIMEOUT_MS or A.LAUNCH_TIMEOUT_MS
  conn():request("launch", params, function(err, res)
    d.launching = false
    if err then return vim.notify("t3: not started: " .. proto.message_for(err), vim.log.levels.ERROR) end
    if vim.api.nvim_buf_is_valid(d.ibuf) then vim.bo[d.ibuf].modified = false end
    local key = res and res.key
    require("t3.recent").add(d.env, d.project)
    if not proto.split_key(key) then return vim.notify("t3: started, but no thread came back", vim.log.levels.WARN) end
    for name, x in pairs(A.drafts) do
      if x == d then A.drafts[name] = nil end
    end
    A.open(key, { insert = false })
    for _, b in ipairs({ d.ibuf, d.info }) do
      if b and vim.api.nvim_buf_is_valid(b) then pcall(vim.api.nvim_buf_delete, b, { force = true }) end
    end
  end, { timeout_ms = timeout })
end

A.LAUNCH_TIMEOUT_MS = 140 * 1000
A.LAUNCH_FILES_TIMEOUT_MS = 330 * 1000

--- The new thread's draft a buffer is, if any (:T3Attach / :T3Paste work there too).
function A.draft_of(buf)
  for _, d in pairs(A.drafts) do
    if d.ibuf == buf then return d end
  end
end

-- ── start ───────────────────────────────────────────────────────────────────

local listening

local function listen(c)
  if listening == c then return end
  listening = c
  c:on("focus", function(p) A.on_focus(p.key) end)
  -- questions for a thread no chat here follows (A in the list)
  c:on("questions", function(p)
    require("t3.ask").run({ client = c, key = p.key }, p.requests or {})
  end)
  c:on_status(function(state)
    if listening ~= c then return end
    if state == "up" then
      A.last_viewing = nil -- a new connection knows nothing yet
      vim.schedule(A.viewing)
    end
  end)
end

local hooked

--- Open the app. opts: { main? }. Already open: go to its tab.
function A.start(opts)
  opts = opts or {}
  local main = opts.main or vim.env.T3CODE_NVIM_ROLE == "main"
  local c = conn()
  if main then c:set_role("main") end
  listen(c)
  list.ctx = { client = conn, open = A.open, preview = A.preview, open_keys = A.open_keys, draft = A.draft }
  if not hooked then
    hooked = true
    table.insert(chat_mod.hooks, on_chat_event)
    local g = vim.api.nvim_create_augroup("t3.app", { clear = true })
    vim.api.nvim_create_autocmd({ "WinEnter", "BufEnter" }, { group = g, callback = function() A.viewing() end })
    vim.api.nvim_create_autocmd("FocusLost", { group = g, callback = function()
      A.focus_lost = true
      A.viewing()
    end })
    vim.api.nvim_create_autocmd("FocusGained", { group = g, callback = function()
      A.focus_lost = false
      A.viewing()
    end })
  end
  if tab_ok() then
    vim.api.nvim_set_current_tabpage(A.tab)
    A.layout()
    vim.api.nvim_set_current_win(A.list_win)
    return A
  end
  local stray
  if main then
    vim.cmd("silent! only")
  else
    vim.cmd("tabnew")
    stray = vim.api.nvim_get_current_buf()
  end
  A.tab = vim.api.nvim_get_current_tabpage()
  A.list_win = vim.api.nvim_get_current_win()
  A.chat_win, A.reply_win = nil, nil
  set_buf(A.list_win, list.buffer())
  A.layout()
  if stray and vim.api.nvim_buf_is_valid(stray) and vim.api.nvim_buf_get_name(stray) == ""
      and not vim.bo[stray].modified and #vim.fn.win_findbuf(stray) == 0 then
    pcall(vim.api.nvim_buf_delete, stray, {})
  end
  vim.api.nvim_set_current_win(A.list_win)
  list.attach(c)
  A.viewing()
  return A
end

--- Whether the app's tab is open.
function A.is_open() return tab_ok() end

--- Forget everything (tests).
function A.reset()
  if tab_ok() and #vim.api.nvim_list_tabpages() > 1 then pcall(vim.cmd, "tabclose! " .. vim.api.nvim_tabpage_get_number(A.tab)) end
  A.tab, A.list_win, A.chat_win, A.reply_win, A.current = nil, nil, nil, nil, nil
  A.lru, A.drafts, A.last_viewing, A.focus_lost = {}, {}, nil, nil
  listening = nil
  list.reset()
end

A._client = client
return A
