-- The chat buffer: the thread's transcript (markdown, read-only, drawn by t3.render from the
-- daemon's `item` and `transition` events), following the thread live, and its winbar. One chat
-- per thread key; its events come from the daemon connection. `chat.entries` keeps what was
-- drawn, in order, so `/v` (reasoning on or off) can draw it all again.
local proto = require("t3.proto")
local render = require("t3.render")

local C = {}

C.IMG_LINE = "^%s*!%[(.-)%]%((.-)%)%s*$" -- ![name](path): attachments in the reply, images in the transcript

local STATE_HL = {
  needs_you = "DiagnosticWarn",
  limited = "DiagnosticWarn",
  failed = "DiagnosticError",
  done = "DiagnosticOk",
  running = "DiagnosticInfo",
  waiting = "DiagnosticInfo",
  idle = "Comment",
  settled = "Comment",
}

C.STATE_HL = STATE_HL

--- Called with (chat, method, ev, prev_state) after every event a chat handles (the app
--- listens: state changes, focus). Set by t3.app.
C.hooks = {}

local function esc(s) return (tostring(s or ""):gsub("%%", "%%%%")) end

function C.winbar(chat)
  local st, meta = chat.status or {}, chat.meta or {}
  if chat.gone then
    st = { state = "failed", glyph = "✗", label = "GONE", detail = "T3 no longer has this thread" }
  end
  local where = meta.machine and (meta.local_ and "" or ("  " .. meta.machine)) or ""
  local detail = (st.detail and st.detail ~= "") and ("  %#Comment#" .. esc(st.detail)) or ""
  local conn = chat.client and chat.client:status_text() or ""
  conn = conn ~= "" and ("%#DiagnosticWarn# " .. esc(conn) .. " %*") or ""
  return string.format(
    "%s%%#%s# %s %s %%* %%#Title#%s%%*%%#Comment#%s%%*%s",
    conn,
    STATE_HL[st.state or "idle"] or "Comment",
    st.glyph or "○",
    esc(st.label or "…"),
    esc(meta.title or "T3"),
    esc(where),
    detail
  )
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
  for _, l in ipairs(lines) do
    if l:match(C.IMG_LINE) then return true end
  end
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
  for _, win in ipairs(follow) do
    vim.api.nvim_win_set_cursor(win, { last, 0 })
  end
  -- new image lines need space reserved; any append can move the visible ones
  refresh_images(chat, has_image(lines))
end

--- Add older lines at the top (thread.more), keeping the view where it was.
function C.prepend(chat, lines)
  local buf = chat.tbuf
  if #lines == 0 or not vim.api.nvim_buf_is_valid(buf) then return end
  local empty = vim.api.nvim_buf_line_count(buf) == 1 and vim.api.nvim_buf_get_lines(buf, 0, 1, false)[1] == ""
  local views = {}
  for _, win in ipairs(vim.fn.win_findbuf(buf)) do
    views[win] = vim.api.nvim_win_get_cursor(win)
  end
  vim.bo[buf].modifiable = true
  vim.api.nvim_buf_set_lines(buf, 0, empty and -1 or 0, false, lines)
  vim.bo[buf].modifiable = false
  if not empty then
    for win, cur in pairs(views) do
      pcall(vim.api.nvim_win_set_cursor, win, { cur[1] + #lines, cur[2] })
    end
  end
  refresh_images(chat, has_image(lines))
end

--- Empty the transcript (a `reset`: the replay follows).
function C.clear(chat)
  chat.entries = {}
  local buf = chat.tbuf
  if not vim.api.nvim_buf_is_valid(buf) then return end
  vim.bo[buf].modifiable = true
  vim.api.nvim_buf_set_lines(buf, 0, -1, false, { "" })
  vim.bo[buf].modifiable = false
  chat.more_first = nil
  -- a page still on its way belongs to the old transcript
  chat.more_gen = (chat.more_gen or 0) + 1
  chat.more_loading = nil
  refresh_images(chat, false)
end

--- One entry's lines (nil: it shows nothing) at this verbosity. An entry is an item or
--- { transition = label }.
local function entry_lines(e, verbose)
  if e.transition then return render.transition(e.transition) end
  return render.item(e, { verbose = verbose })
end

--- Every entry's lines, and the line each starts on (1-based) and its line count.
local function layout(chat, verbose)
  local lines, at = {}, {}
  for i, e in ipairs(chat.entries or {}) do
    local l = entry_lines(e, verbose) or {}
    at[i] = { start = #lines + 1, n = #l }
    vim.list_extend(lines, l)
  end
  return lines, at
end

--- Add an entry at the end (draws it).
function C.add(chat, e)
  chat.entries = chat.entries or {}
  table.insert(chat.entries, e)
  local lines = entry_lines(e, chat.verbose)
  if lines then C.append(chat, lines) end
end

--- Add older items at the top (thread.more); how many lines that drew.
function C.add_older(chat, items)
  chat.entries = chat.entries or {}
  local lines = {}
  for i, it in ipairs(items) do
    table.insert(chat.entries, i, it)
    vim.list_extend(lines, entry_lines(it, chat.verbose) or {})
  end
  C.prepend(chat, lines)
  return #lines
end

--- Show or hide reasoning: the transcript is drawn again; each window's cursor stays on the
--- entry it was on (one at the end stays at the end).
function C.set_verbose(chat, on)
  if not on == not chat.verbose then return end
  local _, old = layout(chat, chat.verbose)
  chat.verbose = on or nil
  local lines, new = layout(chat, chat.verbose)
  local buf = chat.tbuf
  if not vim.api.nvim_buf_is_valid(buf) then return end
  local count = vim.api.nvim_buf_line_count(buf)
  local cursors = {}
  for _, win in ipairs(vim.fn.win_findbuf(buf)) do
    cursors[win] = vim.api.nvim_win_get_cursor(win)
  end
  vim.bo[buf].modifiable = true
  vim.api.nvim_buf_set_lines(buf, 0, -1, false, #lines > 0 and lines or { "" })
  vim.bo[buf].modifiable = false
  local last = vim.api.nvim_buf_line_count(buf)
  for win, cur in pairs(cursors) do
    local row = last
    if cur[1] < count - 1 then
      for i = #old, 1, -1 do
        local o = old[i]
        if o.n > 0 and o.start <= cur[1] then
          local n = new[i]
          row = n.n > 0 and n.start + math.min(cur[1] - o.start, n.n - 1) or n.start
          break
        end
      end
    end
    pcall(vim.api.nvim_win_set_cursor, win, { math.max(1, math.min(row, last)), 0 })
  end
  refresh_images(chat, has_image(lines))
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
    chat.gone = nil -- a replay follows: the daemon says again if it still is
    C.clear(chat)
  elseif method == "item" then
    C.add(chat, ev.item)
  elseif method == "transition" then
    C.add(chat, { transition = ev.label })
  elseif method == "meta" then
    ev.local_ = ev["local"]
    chat.meta = ev
    pcall(vim.api.nvim_buf_set_name, chat.tbuf, "t3://" .. (ev.machine or "") .. "/" .. (ev.title or ""))
    C.redraw_bars(chat)
  elseif method == "state" then
    chat.status = ev
    if ev.state ~= "settled" then chat.settled = false end
    if ev.state ~= "needs_you" then chat.ask_hint = nil end
    if chat.meta and ev.title then chat.meta.title = ev.title end
    C.redraw_bars(chat)
  elseif method == "image" then -- a remote image finished copying: reserve its space and draw it
    refresh_images(chat, true)
  elseif method == "questions" then
    if chat.ask_hint then
      chat.ask_hint = nil
      C.redraw_bars(chat)
    end
    require("t3.ask").run(chat, ev.requests or {}, { secrets = ev.secrets })
  elseif method == "info" then
    vim.notify("t3: " .. ev.msg, vim.log.levels.INFO)
  elseif method == "error" then
    -- the daemon stopped following it: T3 no longer has the thread
    if ev.code == "not_found" then
      chat.gone = true
      C.redraw_bars(chat)
    end
    vim.notify("t3: " .. proto.message_for({ kind = ev.code, message = ev.msg, tool = ev.tool }), vim.log.levels.ERROR)
  elseif method == "settled" then
    -- with `keep` (opened on purpose while settled) it isn't announced
    if chat.keep then return end
    chat.settled = true
    vim.notify("t3: thread settled", vim.log.levels.INFO)
  end
end

--- The transcript window's options.
function C.setup_win(win)
  for opt, v in pairs({
    wrap = true,
    linebreak = true,
    number = false,
    relativenumber = false,
    signcolumn = "no",
    foldenable = false,
  }) do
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
