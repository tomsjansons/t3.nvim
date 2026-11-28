-- t3.nvim: a T3 Code thread as two buffers.
--   top:    the transcript (markdown, read-only, follows the thread live)
--   bottom: your reply (a normal buffer: edit as usual, :w sends it)
-- Everything T3 (sign-in, linked machines, polling) lives in `t3z bridge`, which this
-- talks to in JSON lines. This file only draws.
local M = {}

local here = debug.getinfo(1, "S").source:sub(2)
local ROOT = vim.fn.fnamemodify(here, ":p:h:h:h:h") -- nvim/lua/t3/init.lua -> repo root

--- The t3z binary: $T3Z_BIN, the repo's release build, or `t3z` on PATH.
local function t3z_bin()
  for _, p in ipairs({ vim.env.T3Z_BIN or "", ROOT .. "/target/release/t3z", ROOT .. "/target/debug/t3z" }) do
    if p ~= "" and vim.fn.executable(p) == 1 then return p end
  end
  return vim.fn.exepath("t3z") ~= "" and vim.fn.exepath("t3z") or "t3z"
end
local chats = {} -- buffer number (transcript or input) -> chat
local IMG_LINE = "^%s*!%[(.-)%]%((.-)%)%s*$" -- ![name](path): attachments in the reply, images in the transcript

local STATE_HL = {
  needs_you = "DiagnosticWarn", limited = "DiagnosticWarn", failed = "DiagnosticError",
  done = "DiagnosticOk", running = "DiagnosticInfo", waiting = "DiagnosticInfo",
  idle = "Comment", settled = "Comment",
}

local function esc(s) return (tostring(s or ""):gsub("%%", "%%%%")) end

local function winbar(chat)
  local st, meta = chat.status or {}, chat.meta or {}
  local where = meta.machine and (meta.local_ and "" or ("  " .. meta.machine)) or ""
  local detail = (st.detail and st.detail ~= "") and ("  %#Comment#" .. esc(st.detail)) or ""
  return string.format("%%#%s# %s %s %%* %%#Title#%s%%*%%#Comment#%s%%*%s",
    STATE_HL[st.state or "idle"] or "Comment", st.glyph or "○", esc(st.label or "…"),
    esc(meta.title or "T3"), esc(where), detail)
end

local function redraw_bars(chat)
  for _, win in ipairs(vim.api.nvim_list_wins()) do
    local buf = vim.api.nvim_win_get_buf(win)
    if buf == chat.tbuf then
      vim.wo[win].winbar = winbar(chat)
    elseif buf == chat.ibuf then
      vim.wo[win].winbar = "%#Comment# reply · :w send · :T3Answer · :T3Stop · :T3Settle · :T3Open%*"
    end
  end
end

local function append(chat, lines)
  local buf = chat.tbuf
  if not vim.api.nvim_buf_is_valid(buf) then return end
  local count = vim.api.nvim_buf_line_count(buf)
  local empty = count == 1 and vim.api.nvim_buf_get_lines(buf, 0, 1, false)[1] == ""
  -- follow the end only in windows that were already at the end
  local follow = {}
  for _, win in ipairs(vim.fn.win_findbuf(buf)) do
    if vim.api.nvim_win_get_cursor(win)[1] >= count - 1 then table.insert(follow, win) end
  end
  vim.bo[buf].modifiable = true
  vim.api.nvim_buf_set_lines(buf, empty and 0 or -1, -1, false, lines)
  vim.bo[buf].modifiable = false
  local last = vim.api.nvim_buf_line_count(buf)
  for _, win in ipairs(follow) do vim.api.nvim_win_set_cursor(win, { last, 0 }) end
  -- new image lines need space reserved; any append can move the visible ones
  local has_img = false
  for _, l in ipairs(lines) do if l:match(IMG_LINE) then has_img = true; break end end
  if vim.g.t3_images ~= false then require("t3.image").refresh(buf, has_img) end
end

local function send(chat, msg)
  if chat.job then vim.fn.chansend(chat.job, vim.json.encode(msg) .. "\n") end
end

-- answer the agent's questions one by one with vim.ui.select / vim.ui.input
local function ask(chat, requests)
  if #requests == 0 then
    vim.notify("t3: nothing to answer (permission approvals need :T3Open)", vim.log.levels.INFO)
    return
  end
  local req = table.remove(requests, 1)
  local answers, i = {}, 0
  local function next_q()
    i = i + 1
    local q = req.questions[i]
    if not q then
      send(chat, { cmd = "answer", requestId = req.requestId, answers = answers })
      if #requests > 0 then ask(chat, requests) end
      return
    end
    local key = q.id or q.question
    local prompt = (q.header and (q.header .. ": ") or "") .. (q.question or "")
    local labels = {}
    for _, o in ipairs(q.options or {}) do table.insert(labels, o.label) end
    if #labels == 0 then
      vim.ui.input({ prompt = prompt .. " " }, function(v)
        if v and v ~= "" then answers[key] = v; next_q() end
      end)
      return
    end
    table.insert(labels, "Other…")
    vim.ui.select(labels, { prompt = prompt }, function(choice)
      if not choice then return end
      if choice == "Other…" then
        vim.ui.input({ prompt = prompt .. " " }, function(v)
          if v and v ~= "" then answers[key] = v; next_q() end
        end)
      else
        answers[key] = choice
        next_q()
      end
    end)
  end
  next_q()
end

local function on_event(chat, ev)
  if ev.t == "append" then
    append(chat, ev.lines)
  elseif ev.t == "meta" then
    ev.local_ = ev["local"]
    chat.meta = ev
    pcall(vim.api.nvim_buf_set_name, chat.tbuf, "t3://" .. (ev.machine or "") .. "/" .. (ev.title or ""))
    redraw_bars(chat)
  elseif ev.t == "state" then
    chat.status = ev
    if chat.meta then chat.meta.title = ev.title end
    redraw_bars(chat)
  elseif ev.t == "osc" then
    -- Zellij's inbox reads these from the pane's terminal. 0.12+: nvim_ui_send hands raw
    -- bytes to the TUI (your Lua runs in a separate --embed process with no terminal).
    local seq = "\27]" .. ev.seq .. "\7"
    if vim.api.nvim_ui_send then pcall(vim.api.nvim_ui_send, seq) else pcall(vim.api.nvim_chan_send, 2, seq) end
  elseif ev.t == "image" then -- a remote image finished copying: reserve its space and draw it
    if vim.g.t3_images ~= false then require("t3.image").refresh(chat.tbuf, true) end
  elseif ev.t == "questions" then
    ask(chat, ev.requests or {})
  elseif ev.t == "info" then
    vim.notify("t3: " .. ev.msg, vim.log.levels.INFO)
  elseif ev.t == "error" then
    vim.notify("t3: " .. ev.msg, vim.log.levels.ERROR)
  elseif ev.t == "settled" then
    vim.notify("t3: thread settled", vim.log.levels.INFO)
    if chat.dedicated then vim.defer_fn(function() vim.cmd("qall!") end, 1500) end
  end
end

local function start(chat)
  local partial = ""
  local cmd = { t3z_bin(), "bridge", chat.thread }
  if chat.env then vim.list_extend(cmd, { "--env", chat.env }) end
  if chat.keep then table.insert(cmd, "--keep") end
  chat.job = vim.fn.jobstart(cmd, {
    on_stdout = function(_, data)
      data[1] = partial .. data[1]
      partial = table.remove(data)
      for _, line in ipairs(data) do
        local ok, ev = pcall(vim.json.decode, line)
        if ok and type(ev) == "table" then on_event(chat, ev) end
      end
    end,
    on_exit = function(_, code)
      chat.job = nil
      if code ~= 0 and code ~= 143 then vim.notify("t3: bridge exited (" .. code .. ")", vim.log.levels.WARN) end
    end,
  })
end

-- Attachments live in the reply as markdown image lines: ![name](path). Visible, deletable,
-- movable like any text; on :w they're taken out of the message and sent as files.

local function add_attachment(chat, path, name)
  name = name or vim.fn.fnamemodify(path, ":t")
  local win = vim.fn.bufwinid(chat.ibuf)
  local row = win ~= -1 and vim.api.nvim_win_get_cursor(win)[1] or vim.api.nvim_buf_line_count(chat.ibuf)
  local cur = vim.api.nvim_buf_get_lines(chat.ibuf, row - 1, row, false)[1] or ""
  local line = "![" .. name .. "](" .. path .. ")"
  if cur == "" then -- fill an empty line, then leave an empty one below for typing
    vim.api.nvim_buf_set_lines(chat.ibuf, row - 1, row, false, { line, "" })
  else
    vim.api.nvim_buf_set_lines(chat.ibuf, row, row, false, { line, "" })
    row = row + 1
  end
  if win ~= -1 then vim.api.nvim_win_set_cursor(win, { row + 1, 0 }) end
end

--- Save the clipboard's image (if it holds one) to /tmp/t3z and attach it. Returns true if it did.
local function paste_image(chat)
  local wayland = vim.env.WAYLAND_DISPLAY and vim.fn.executable("wl-paste") == 1
  local list = wayland and { "wl-paste", "--list-types" } or { "xclip", "-selection", "clipboard", "-t", "TARGETS", "-o" }
  if vim.fn.executable(list[1]) == 0 then return false end
  local types = vim.fn.systemlist(list)
  local mime
  for _, want in ipairs({ "image/png", "image/jpeg", "image/webp", "image/gif" }) do
    if vim.tbl_contains(types, want) then mime = want; break end
  end
  if not mime then return false end
  vim.fn.mkdir("/tmp/t3z", "p")
  local path = string.format("/tmp/t3z/paste-%s-%04d.%s", os.date("%H%M%S"), math.random(9999),
    mime:match("/(%w+)"):gsub("jpeg", "jpg"))
  local get = wayland and { "wl-paste", "--no-newline", "--type", mime } or { "xclip", "-selection", "clipboard", "-t", mime, "-o" }
  local cmd = table.concat(vim.tbl_map(vim.fn.shellescape, get), " ") .. " > " .. vim.fn.shellescape(path)
  vim.fn.system({ "sh", "-c", cmd })
  if vim.fn.getfsize(path) <= 0 then return false end
  add_attachment(chat, path, "pasted image")
  return true
end

local function on_write(chat)
  local lines = vim.api.nvim_buf_get_lines(chat.ibuf, 0, -1, false)
  local files, keep = {}, {}
  for _, l in ipairs(lines) do
    local name, path = l:match(IMG_LINE)
    if path and vim.fn.filereadable(vim.fn.expand(path)) == 1 then
      table.insert(files, { path = vim.fn.expand(path), name = name ~= "" and name or nil })
    else
      table.insert(keep, l)
    end
  end
  local text = vim.trim(table.concat(keep, "\n"))
  vim.bo[chat.ibuf].modified = false
  if text == "" and #files == 0 then return end
  local slash = #files == 0 and text:match("^/(%w+)%s*$")
  if slash then
    M.command(slash, chat)
  else
    send(chat, { cmd = "send", text = text, files = #files > 0 and files or nil })
    vim.notify("t3: sent" .. (#files > 0 and (" with " .. #files .. " attachment(s)") or ""), vim.log.levels.INFO)
  end
  vim.api.nvim_buf_set_lines(chat.ibuf, 0, -1, false, { "" })
  vim.bo[chat.ibuf].modified = false
end

--- Open a thread. opts: { thread, env?, keep?, dedicated? }
--- dedicated = this Neovim exists only for the chat (the board's panes): quit when it's settled.
function M.open(opts)
  if type(opts) == "string" then opts = { thread = opts } end
  local chat = { thread = opts.thread, env = opts.env, keep = opts.keep, dedicated = opts.dedicated }

  chat.tbuf = vim.api.nvim_create_buf(false, true)
  vim.bo[chat.tbuf].filetype = "markdown"
  vim.bo[chat.tbuf].modifiable = false
  vim.bo[chat.tbuf].bufhidden = "hide"
  vim.api.nvim_win_set_buf(0, chat.tbuf)
  local twin = vim.api.nvim_get_current_win()
  for opt, v in pairs({ wrap = true, linebreak = true, number = false, relativenumber = false,
                         signcolumn = "no", foldenable = false }) do
    vim.wo[twin][opt] = v
  end

  vim.cmd("botright 8split")
  chat.ibuf = vim.api.nvim_create_buf(false, false)
  vim.api.nvim_win_set_buf(0, chat.ibuf)
  vim.bo[chat.ibuf].buftype = "acwrite"
  vim.bo[chat.ibuf].filetype = "markdown"
  pcall(vim.api.nvim_buf_set_name, chat.ibuf, "t3-reply://" .. chat.thread)
  vim.bo[chat.ibuf].modified = false
  local iwin = vim.api.nvim_get_current_win()
  vim.wo[iwin].number = false
  vim.wo[iwin].relativenumber = false
  vim.wo[iwin].winfixheight = true

  chats[chat.tbuf], chats[chat.ibuf] = chat, chat
  vim.api.nvim_create_autocmd("BufWriteCmd", { buffer = chat.ibuf, callback = function() on_write(chat) end })
  vim.api.nvim_create_autocmd("BufWipeout", {
    buffer = chat.tbuf,
    callback = function() if chat.job then vim.fn.jobstop(chat.job) end end,
  })
  -- Ctrl+V in the reply: paste a clipboard image as an attachment, else the usual Ctrl+V
  vim.keymap.set("i", "<C-v>", function()
    if not paste_image(chat) then vim.api.nvim_feedkeys(vim.keycode("<C-v>"), "n", false) end
  end, { buffer = chat.ibuf, desc = "T3: paste clipboard image (else literal insert)" })

  if vim.g.t3_images ~= false then require("t3.image").attach(chat.tbuf) end
  redraw_bars(chat)
  start(chat)
  vim.cmd("startinsert")
  return chat
end

local function current()
  local chat = chats[vim.api.nvim_get_current_buf()]
  if not chat then vim.notify("t3: not in a T3 chat", vim.log.levels.WARN) end
  return chat
end

--- :T3Attach <file>  /  :T3Paste (clipboard image)
function M.attach(path)
  local chat = current()
  if not chat then return end
  path = vim.fn.fnamemodify(vim.fn.expand(path), ":p")
  if vim.fn.filereadable(path) == 0 then
    return vim.notify("t3: no such file: " .. path, vim.log.levels.ERROR)
  end
  add_attachment(chat, path)
end

function M.paste()
  local chat = current()
  if chat and not paste_image(chat) then vim.notify("t3: no image on the clipboard", vim.log.levels.WARN) end
end

function M.command(name, chat)
  chat = chat or current()
  if not chat then return end
  if name == "answer" then
    send(chat, { cmd = "questions" })
  elseif name == "settle" or name == "stop" then
    send(chat, { cmd = name })
  elseif name == "v" or name == "verbose" then
    send(chat, { cmd = "verbose" })
  elseif name == "open" then
    local link = chat.meta and chat.meta.link
    if link and link:match("^https?://") then vim.ui.open(link) else vim.notify("t3: no web link", vim.log.levels.WARN) end
  else
    vim.notify("t3: unknown command /" .. name, vim.log.levels.WARN)
  end
end

return M
