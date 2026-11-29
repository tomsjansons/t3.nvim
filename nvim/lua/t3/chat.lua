-- The chat buffer: the daemon's transcript (markdown, read-only), following the thread live,
-- and its winbar. One chat per thread key; its events come from the daemon connection.
local proto = require("t3.proto")

local C = {}

C.IMG_LINE = "^%s*!%[(.-)%]%((.-)%)%s*$" -- ![name](path): attachments in the reply, images in the transcript

local STATE_HL = {
  needs_you = "DiagnosticWarn", limited = "DiagnosticWarn", failed = "DiagnosticError",
  done = "DiagnosticOk", running = "DiagnosticInfo", waiting = "DiagnosticInfo",
  idle = "Comment", settled = "Comment",
}

C.STATE_HL = STATE_HL

--- Called with (chat, method, ev, prev_state) after every event a chat handles (the app
--- listens: state changes, focus). Set by t3.app.
C.hooks = {}

local function esc(s) return (tostring(s or ""):gsub("%%", "%%%%")) end

--- Write raw bytes to the terminal Neovim runs in (Zellij reads its inbox signals there).
--- 0.12+: nvim_ui_send hands them to the TUI (Lua runs in a separate --embed process).
function C.ui_send(s)
  if vim.api.nvim_ui_send then pcall(vim.api.nvim_ui_send, s) else pcall(vim.api.nvim_chan_send, 2, s) end
end

function C.winbar(chat)
  local st, meta = chat.status or {}, chat.meta or {}
  local where = meta.machine and (meta.local_ and "" or ("  " .. meta.machine)) or ""
  local detail = (st.detail and st.detail ~= "") and ("  %#Comment#" .. esc(st.detail)) or ""
  local conn = chat.client and chat.client:status_text() or ""
  conn = conn ~= "" and ("%#DiagnosticWarn# " .. esc(conn) .. " %*") or ""
  return string.format("%s%%#%s# %s %s %%* %%#Title#%s%%*%%#Comment#%s%%*%s", conn,
    STATE_HL[st.state or "idle"] or "Comment", st.glyph or "○", esc(st.label or "…"),
    esc(meta.title or "T3"), esc(where), detail)
end

C.REPLY_BAR = "%#Comment# reply · :w send · :T3Answer · :T3Stop · :T3Settle · :T3Open%*"
--- The reply's bar while a question waits and you were typing (the app didn't interrupt you).
C.ASK_HINT = "%#DiagnosticWarn# ◆ question: A / :T3Answer %*" .. C.REPLY_BAR

function C.redraw_bars(chat)
  for _, win in ipairs(vim.api.nvim_list_wins()) do
    local buf = vim.api.nvim_win_get_buf(win)
    if buf == chat.tbuf then
      vim.wo[win].winbar = C.winbar(chat)
    elseif buf == chat.ibuf then
      vim.wo[win].winbar = chat.ask_hint and C.ASK_HINT or C.REPLY_BAR
    end
  end
end

local function has_image(lines)
  for _, l in ipairs(lines) do if l:match(C.IMG_LINE) then return true end end
  return false
end

local function refresh_images(chat, has_img)
  if vim.g.t3_images ~= false then pcall(require("t3.image").refresh, chat.tbuf, has_img) end
end

--- Add lines at the end, following the end only in windows that were already there.
function C.append(chat, lines)
  local buf = chat.tbuf
  if not vim.api.nvim_buf_is_valid(buf) then return end
  local count = vim.api.nvim_buf_line_count(buf)
  local empty = count == 1 and vim.api.nvim_buf_get_lines(buf, 0, 1, false)[1] == ""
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
  refresh_images(chat, has_image(lines))
end

--- Add older lines at the top (thread.more), keeping the view where it was.
function C.prepend(chat, lines)
  local buf = chat.tbuf
  if #lines == 0 or not vim.api.nvim_buf_is_valid(buf) then return end
  local empty = vim.api.nvim_buf_line_count(buf) == 1 and vim.api.nvim_buf_get_lines(buf, 0, 1, false)[1] == ""
  local views = {}
  for _, win in ipairs(vim.fn.win_findbuf(buf)) do views[win] = vim.api.nvim_win_get_cursor(win) end
  vim.bo[buf].modifiable = true
  vim.api.nvim_buf_set_lines(buf, 0, empty and -1 or 0, false, lines)
  vim.bo[buf].modifiable = false
  if not empty then
    for win, cur in pairs(views) do pcall(vim.api.nvim_win_set_cursor, win, { cur[1] + #lines, cur[2] }) end
  end
  refresh_images(chat, has_image(lines))
end

--- Empty the transcript (a `reset`: the replay follows).
function C.clear(chat)
  local buf = chat.tbuf
  if not vim.api.nvim_buf_is_valid(buf) then return end
  vim.bo[buf].modifiable = true
  vim.api.nvim_buf_set_lines(buf, 0, -1, false, { "" })
  vim.bo[buf].modifiable = false
  chat.more_first = nil
  refresh_images(chat, false)
end

--- The name the board gives a chat pane (zellij.rs `pane_name`): it finds its panes by the
--- `[tag]` at the end, and the glyph follows the state.
function C.pane_name(chat)
  local st, meta = chat.status or {}, chat.meta or {}
  local title = vim.trim(((st.title or meta.title or "untitled"):gsub("%s+", " ")))
  if vim.fn.strchars(title) > 44 then title = vim.fn.strcharpart(title, 0, 43) .. "…" end
  local where = (meta.machine and meta.local_ == false) and (meta.machine .. ": ") or ""
  return string.format("%s %s%s [%s]", st.glyph or "○", where, title, chat.tag)
end

--- A board-opened pane keeps its Zellij name in step with the thread (the bridge did this).
local function rename_pane(chat)
  local pane = vim.env.ZELLIJ_PANE_ID
  if not (chat.dedicated and chat.tag and pane and pane ~= "" and (vim.env.ZELLIJ or "") ~= "") then return end
  local name = C.pane_name(chat)
  if name == chat.pane_name then return end
  chat.pane_name = name
  pcall(vim.system, { "zellij", "action", "rename-pane", "-p", pane, name }, { stdin = false })
end

--- One event for this chat, from the daemon.
function C.on_event(chat, method, ev)
  local prev = chat.status and chat.status.state
  C.handle(chat, method, ev)
  for _, fn in ipairs(C.hooks) do
    local ok, err = pcall(fn, chat, method, ev, prev)
    if not ok then vim.notify("t3: " .. tostring(err), vim.log.levels.ERROR) end
  end
end

function C.handle(chat, method, ev)
  if method == "reset" then
    C.clear(chat)
  elseif method == "append" then
    C.append(chat, ev.lines)
  elseif method == "meta" then
    ev.local_ = ev["local"]
    chat.meta = ev
    pcall(vim.api.nvim_buf_set_name, chat.tbuf, "t3://" .. (ev.machine or "") .. "/" .. (ev.title or ""))
    C.redraw_bars(chat)
    rename_pane(chat)
  elseif method == "state" then
    chat.status = ev
    if ev.state ~= "settled" then chat.settled = false end
    if ev.state ~= "needs_you" then chat.ask_hint = nil end
    if chat.meta and ev.title then chat.meta.title = ev.title end
    C.redraw_bars(chat)
    rename_pane(chat)
  elseif method == "osc" then
    -- Zellij's inbox reads these from the pane's terminal (this chat is its OSC recipient)
    C.ui_send(ev.data)
  elseif method == "image" then -- a remote image finished copying: reserve its space and draw it
    refresh_images(chat, true)
  elseif method == "questions" then
    if chat.ask_hint then
      chat.ask_hint = nil
      C.redraw_bars(chat)
    end
    require("t3.ask").run(chat, ev.requests or {})
  elseif method == "info" then
    vim.notify("t3: " .. ev.msg, vim.log.levels.INFO)
  elseif method == "error" then
    vim.notify("t3: " .. proto.message_for({ kind = ev.code, message = ev.msg, tool = ev.tool }), vim.log.levels.ERROR)
  elseif method == "settled" then
    -- with `keep` (opened on purpose while settled) the chat stays, as the bridge's --keep did
    if chat.keep then return end
    chat.settled = true
    vim.notify("t3: thread settled", vim.log.levels.INFO)
    if chat.dedicated then
      vim.defer_fn(function()
        if chat.settled and not chat.closed then (C.quit or function() vim.cmd("qall!") end)() end
      end, 1500)
    end
  end
end

--- The transcript window's options.
function C.setup_win(win)
  for opt, v in pairs({ wrap = true, linebreak = true, number = false, relativenumber = false,
                         signcolumn = "no", foldenable = false }) do
    vim.wo[win][opt] = v
  end
end

--- Make the transcript buffer, in the current window unless `in_window` is false.
function C.create(chat, in_window)
  chat.tbuf = vim.api.nvim_create_buf(false, true)
  vim.bo[chat.tbuf].filetype = "markdown"
  vim.bo[chat.tbuf].modifiable = false
  vim.bo[chat.tbuf].bufhidden = "hide"
  if in_window ~= false then
    vim.api.nvim_win_set_buf(0, chat.tbuf)
    C.setup_win(vim.api.nvim_get_current_win())
  end
  if vim.g.t3_images ~= false then pcall(require("t3.image").attach, chat.tbuf) end
  return chat.tbuf
end

return C
