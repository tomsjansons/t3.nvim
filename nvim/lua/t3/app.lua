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

A.lru = {} -- followed keys, most recently shown first
A.drafts = {} -- "t3-new://…" -> draft {name, ibuf, env, project, request_id, updated}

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
    A.blank = scratch({ "", "  Pick a thread on the left (j/k, <CR>), or N for a new one. g? for help." }, "t3://none")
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
  for _, k in ipairs(A.lru) do
    s[k] = true
  end
  if A.current_draft then s[A.current_draft] = true end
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
    if k == key then
      table.remove(A.lru, i)
      break
    end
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

--- Show a thread in the right-hand windows. opts: { focus (the reply; "chat": the transcript),
--- insert (with the reply focused) }.
function A.show(key, opts)
  opts = opts or {}
  if not tab_ok() then A.start() end
  A.layout()
  local chat = t3().chat_for(key)
  A.current, A.current_draft = key, nil
  set_buf(A.chat_win, chat.tbuf)
  chat_mod.setup_win(A.chat_win)
  set_buf(A.reply_win, chat.ibuf)
  reply.setup_win(A.reply_win)
  A.touch(key)
  chat_mod.redraw_bars(chat)
  if opts.focus then
    vim.api.nvim_set_current_tabpage(A.tab)
    if opts.focus == "chat" then
      vim.api.nvim_set_current_win(A.chat_win)
    else
      vim.api.nvim_set_current_win(A.reply_win)
      if opts.insert then vim.cmd("startinsert") end
    end
  end
  list.redraw() -- after the focus moves: the list's cursor then goes to this thread
  A.viewing()
  return chat
end

--- Open a thread: shown, the reply focused (in insert with opts.insert), or the transcript
--- with opts.focus = "chat". A draft always opens on its reply.
function A.open(key, opts)
  if A.is_draft_key(key) then
    local d = A.drafts[key]
    return d and A.show_draft(d, { focus = true })
  end
  return A.show(key, vim.tbl_extend("keep", opts or {}, { focus = true }))
end

--- Preview a thread (focus stays where it is).
function A.preview(key)
  if A.is_draft_key(key) then
    local d = A.drafts[key]
    return d and A.show_draft(d, { focus = false })
  end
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
  if method == "focus" then return A.on_focus(chat.key) end
  if
    method == "state"
    and chat.key == A.current
    and prev ~= nil
    and prev ~= "needs_you"
    and ev.state == "needs_you"
  then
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
--
-- A new thread's first message is a draft: a `t3-new://<env>/<project>` buffer (one per
-- machine and project). Drafts with text are listed under DRAFTS in the thread list and kept
-- on disk (`vim.g.t3_drafts_dir`, default stdpath("state")/t3code-nvim/drafts, one JSON file each),
-- so they survive closing Neovim; a draft goes once its thread starts or you discard it.

A.SAVE_MS = 400

function A.is_draft_key(key) return type(key) == "string" and key:match("^t3%-new://") ~= nil end

function A.drafts_dir() return vim.g.t3_drafts_dir or (vim.fn.stdpath("state") .. "/t3code-nvim/drafts") end

local function draft_file(name)
  local base = name:gsub("^t3%-new://", ""):gsub("[^%w%-.]", function(ch) return string.format("%%%02X", ch:byte()) end)
  return A.drafts_dir() .. "/" .. base .. ".json"
end

local function draft_lines(d)
  if not (d.ibuf and vim.api.nvim_buf_is_valid(d.ibuf)) then return {} end
  return vim.api.nvim_buf_get_lines(d.ibuf, 0, -1, false)
end

local function draft_empty(d) return vim.trim(table.concat(draft_lines(d), "\n")) == "" end

local function iso_now() return os.date("!%Y-%m-%dT%H:%M:%SZ") end

--- Write a draft to disk (an empty one's file goes).
function A.save_draft(d)
  if d.save_timer then d.save_timer:stop() end
  local file = draft_file(d.name)
  if draft_empty(d) then return os.remove(file) end
  vim.fn.mkdir(A.drafts_dir(), "p")
  local env, project = d.env, d.project
  local ok, json = pcall(vim.json.encode, {
    name = d.name,
    request_id = d.request_id,
    updated = d.updated,
    lines = draft_lines(d),
    env = { id = env.id, label = env.label, ["local"] = env["local"] == true },
    project = { id = project.id, title = project.title, workspaceRoot = project.workspaceRoot },
  })
  if ok then pcall(vim.fn.writefile, { json }, file) end
end

local function save_soon(d)
  d.updated = iso_now()
  d.save_timer = d.save_timer or vim.uv.new_timer()
  d.save_timer:stop()
  d.save_timer:start(
    A.SAVE_MS,
    0,
    vim.schedule_wrap(function()
      if A.drafts[d.name] ~= d then return end
      A.save_draft(d)
      list.redraw()
    end)
  )
end

--- A draft's holder and buffer (`lines`, `request_id`, `updated` when restored).
local function new_draft(env, project, o)
  o = o or {}
  local name = "t3-new://" .. env.id .. "/" .. project.id
  -- the id T3 dedupes launches by: kept until it starts, so a retry can't start a second one
  local d = {
    name = name,
    env = env,
    project = project,
    draft = true,
    updated = o.updated or iso_now(),
    request_id = o.request_id
      or string.format("t3code-nvim-%d-%x-%04x", vim.uv.os_getpid(), vim.uv.hrtime(), math.random(0, 0xffff)),
  }
  reply.make_buffer(d, name, function() A.launch(d) end)
  if o.lines then
    vim.api.nvim_buf_set_lines(d.ibuf, 0, -1, false, o.lines)
    vim.bo[d.ibuf].modified = false
  end
  d.tick = vim.b[d.ibuf].changedtick
  vim.api.nvim_create_autocmd({ "TextChanged", "TextChangedI" }, {
    buffer = d.ibuf,
    callback = function()
      local tick = vim.b[d.ibuf].changedtick
      if tick == d.tick then return end
      d.tick = tick
      save_soon(d)
    end,
  })
  A.drafts[name] = d
  return d
end

local function drop_draft(d)
  if d.save_timer then
    pcall(d.save_timer.stop, d.save_timer)
    pcall(d.save_timer.close, d.save_timer)
    d.save_timer = nil
  end
  if A.drafts[d.name] == d then A.drafts[d.name] = nil end
  os.remove(draft_file(d.name))
end

--- Load the drafts left on disk (once per app).
function A.restore_drafts()
  if A.restored then return end
  A.restored = true
  for _, file in ipairs(vim.fn.glob(A.drafts_dir() .. "/*.json", true, true)) do
    local ok, x = pcall(function() return vim.json.decode(table.concat(vim.fn.readfile(file), "\n")) end)
    if
      ok
      and type(x) == "table"
      and type(x.env) == "table"
      and type(x.project) == "table"
      and type(x.env.id) == "string"
      and type(x.project.id) == "string"
      and type(x.lines) == "table"
    then
      local name = "t3-new://" .. x.env.id .. "/" .. x.project.id
      if not A.drafts[name] then
        x.env.label = x.env.label or x.env.id
        new_draft(x.env, x.project, { lines = x.lines, request_id = x.request_id, updated = x.updated })
      end
    end
  end
end

--- Drafts with text, newest first, as the list shows them: { key, title, where, env_local, updated }.
function A.draft_rows()
  local out = {}
  for name, d in pairs(A.drafts) do
    if vim.api.nvim_buf_is_valid(d.ibuf) and not draft_empty(d) then
      local text = reply.split(draft_lines(d))
      local first = vim.split(text, "\n", { plain = true })[1] or ""
      out[#out + 1] = {
        key = name,
        title = first ~= "" and first or "(attachments)",
        project = d.project.title or d.project.id,
        env_label = d.env.label,
        env_local = d.env["local"] == true,
        updatedAt = d.updated,
      }
    end
  end
  table.sort(out, function(a, b)
    if a.updatedAt ~= b.updatedAt then return a.updatedAt > b.updatedAt end
    return a.key < b.key
  end)
  return out
end

--- Show a draft in the right-hand windows. opts: { focus (the reply, in insert) }.
function A.show_draft(d, opts)
  opts = opts or {}
  if not tab_ok() then A.start() end
  A.layout()
  local env, project = d.env, d.project
  local title = project.title or project.id
  if not (d.info and vim.api.nvim_buf_is_valid(d.info)) then
    d.info = scratch({
      "",
      "  New thread on " .. env.label .. " · " .. title,
      "",
      "  Write the first message below; :w starts it.",
      "  ![name](path) lines attach files; Ctrl+V pastes an image.",
      "  It's kept under DRAFTS in the list until it starts (d there discards it).",
    }, d.name .. " (about)")
  end
  A.current, A.current_draft = nil, d.name
  set_buf(A.chat_win, d.info)
  set_buf(A.reply_win, d.ibuf)
  reply.setup_win(A.reply_win)
  vim.wo[A.chat_win].winbar = "%#Title# new thread %*%#Comment#" .. env.label .. " · " .. title .. "%*"
  vim.wo[A.reply_win].winbar = "%#Comment# first message · :w starts the thread%*"
  if opts.focus then
    vim.api.nvim_set_current_tabpage(A.tab)
    vim.api.nvim_set_current_win(A.reply_win)
    vim.cmd("startinsert")
  end
  list.redraw()
  A.viewing()
  return d
end

--- Write a new thread's first message: its draft (made if there is none for this machine and
--- project) in the reply window, focused; :w launches it (attachment lines as in a reply) and
--- then shows the new thread.
function A.draft(env, project)
  A.restore_drafts()
  local d = A.drafts["t3-new://" .. env.id .. "/" .. project.id]
  if not (d and vim.api.nvim_buf_is_valid(d.ibuf)) then d = new_draft(env, project) end
  return A.show_draft(d, { focus = true })
end

--- Throw a draft away (its buffers and its file).
function A.discard(name)
  local d = A.drafts[name]
  if not d then return end
  drop_draft(d)
  if A.current_draft == name then
    A.current_draft = nil
    if win_ok(A.chat_win) then
      set_buf(A.chat_win, blank_chat())
      vim.wo[A.chat_win].winbar = ""
    end
    if win_ok(A.reply_win) then
      set_buf(A.reply_win, blank_chat())
      vim.wo[A.reply_win].winbar = ""
    end
  end
  for _, b in ipairs({ d.ibuf, d.info }) do
    if b and vim.api.nvim_buf_is_valid(b) then pcall(vim.api.nvim_buf_delete, b, { force = true }) end
  end
  list.redraw()
end

--- :w in a draft: `launch`, then show the new thread.
function A.launch(d)
  local lines = vim.api.nvim_buf_get_lines(d.ibuf, 0, -1, false)
  local text, files = reply.split(lines)
  if text == "" and #files == 0 then return vim.notify("t3: write the first message first", vim.log.levels.WARN) end
  if d.launching then return end
  d.launching = true
  A.save_draft(d)
  vim.notify("t3: starting the thread…", vim.log.levels.INFO)
  local params = {
    env = d.env.id,
    project = d.project.id,
    message = text,
    files = #files > 0 and files or nil,
    client_request_id = d.request_id,
  }
  -- past the daemon's own deadline (an op with files: 300 s + 10 s grace; a launch: 120 + 10)
  local timeout = #files > 0 and A.LAUNCH_FILES_TIMEOUT_MS or A.LAUNCH_TIMEOUT_MS
  conn():request("launch", params, function(err, res)
    d.launching = false
    if err then return vim.notify("t3: not started: " .. proto.message_for(err), vim.log.levels.ERROR) end
    if vim.api.nvim_buf_is_valid(d.ibuf) then vim.bo[d.ibuf].modified = false end
    local key = res and res.key
    require("t3.recent").add(d.env, d.project)
    if not proto.split_key(key) then return vim.notify("t3: started, but no thread came back", vim.log.levels.WARN) end
    drop_draft(d)
    if A.current_draft == d.name then A.current_draft = nil end
    A.open(key, { insert = false })
    for _, b in ipairs({ d.ibuf, d.info }) do
      if b and vim.api.nvim_buf_is_valid(b) then pcall(vim.api.nvim_buf_delete, b, { force = true }) end
    end
    list.redraw()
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
  c:on(
    "questions",
    function(p) require("t3.ask").run({ client = c, key = p.key }, p.requests or {}, { secrets = p.secrets }) end
  )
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
  A.restore_drafts()
  list.ctx = {
    client = conn,
    open = A.open,
    preview = A.preview,
    open_keys = A.open_keys,
    draft = A.draft,
    drafts = A.draft_rows,
    discard = A.discard,
    shown = function() return A.current or A.current_draft end,
  }
  if not hooked then
    hooked = true
    table.insert(chat_mod.hooks, on_chat_event)
    local g = vim.api.nvim_create_augroup("t3.app", { clear = true })
    vim.api.nvim_create_autocmd({ "WinEnter", "BufEnter" }, { group = g, callback = function() A.viewing() end })
    vim.api.nvim_create_autocmd("FocusLost", {
      group = g,
      callback = function()
        A.focus_lost = true
        A.viewing()
      end,
    })
    vim.api.nvim_create_autocmd("FocusGained", {
      group = g,
      callback = function()
        A.focus_lost = false
        A.viewing()
      end,
    })
    vim.api.nvim_create_autocmd("VimLeavePre", {
      group = g,
      callback = function()
        for _, d in pairs(A.drafts) do
          pcall(A.save_draft, d)
        end
      end,
    })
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
  if
    stray
    and vim.api.nvim_buf_is_valid(stray)
    and vim.api.nvim_buf_get_name(stray) == ""
    and not vim.bo[stray].modified
    and #vim.fn.win_findbuf(stray) == 0
  then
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
  if tab_ok() and #vim.api.nvim_list_tabpages() > 1 then
    pcall(vim.cmd, "tabclose! " .. vim.api.nvim_tabpage_get_number(A.tab))
  end
  A.tab, A.list_win, A.chat_win, A.reply_win, A.current = nil, nil, nil, nil, nil
  for _, d in pairs(A.drafts) do
    if d.save_timer then
      pcall(d.save_timer.stop, d.save_timer)
      pcall(d.save_timer.close, d.save_timer)
    end
  end
  A.lru, A.drafts, A.last_viewing, A.focus_lost, A.restored, A.current_draft = {}, {}, nil, nil, nil, nil
  listening = nil
  list.reset()
end

A._client = client
return A
