-- The thread list `t3://threads`: the daemon's rows (`threads` {full | upsert/remove}),
-- grouped in state order, one line per thread, with machine problems (`envs`) and a sign-in
-- hint below. Its keys act on the thread under the cursor; moving previews it in the app's
-- chat window. Holds no T3 logic: visibility (settled, snoozed; subagents never) is the daemon's
-- (`list.sub{all}`), and every action is a request.
--
--   ◆ fix the login bug ………… devbox/web · 5m
--
-- The pure parts (L.sorted, L.render, L.parse_iso, L.ago) take everything as arguments.
local proto = require("t3.proto")

local L = {}

-- ── pure: order, groups, lines ──────────────────────────────────────────────

--- State order (t3code_nvim_model::State::ALL) and group labels; running and waiting share WORKING.
L.ORDER = { needs_you = 1, limited = 2, failed = 3, done = 4, running = 5, waiting = 6, idle = 7, settled = 8 }
L.GROUP = {
  needs_you = "NEEDS YOU",
  limited = "LIMITED",
  failed = "FAILED",
  done = "DONE",
  running = "WORKING",
  waiting = "WORKING",
  idle = "IDLE",
  settled = "SETTLED",
}
L.DRAFT_GLYPH = "✎"
L.UNSENT_MARK = "✎ " -- before a thread's meta when its reply holds unsent text
L.GLYPH = {
  needs_you = "◆",
  limited = "!",
  failed = "✗",
  done = "✓",
  running = "●",
  waiting = "◌",
  idle = "○",
  settled = "·",
}
--- Highlight per state (headers, and the glyph of a thread open in the app).
L.HL = {
  needs_you = "T3NeedsYou",
  limited = "T3Limited",
  failed = "T3Failed",
  done = "T3Done",
  running = "T3Working",
  waiting = "T3Working",
  idle = "T3Idle",
  settled = "T3Settled",
}

local function state_of(row)
  local s = row.state
  return L.ORDER[s] and s or "idle"
end

local function days_from_civil(y, m, d)
  y = m <= 2 and y - 1 or y
  local era = math.floor(y / 400)
  local yoe = y - era * 400
  local mp = (m + 9) % 12
  local doy = math.floor((153 * mp + 2) / 5) + d - 1
  local doe = yoe * 365 + math.floor(yoe / 4) - math.floor(yoe / 100) + doy
  return era * 146097 + doe - 719468
end

--- An RFC 3339 timestamp as Unix seconds (fractions dropped), or nil.
function L.parse_iso(s)
  if type(s) ~= "string" then return nil end
  local y, mo, d, h, mi, sec, rest = s:match("^(%d%d%d%d)-(%d%d)-(%d%d)[Tt ](%d%d):(%d%d):(%d%d)(.*)$")
  if not y then return nil end
  rest = rest:gsub("^%.%d+", "")
  local off = 0
  if rest == "Z" or rest == "z" then
    off = 0
  else
    local sign, oh, om = rest:match("^([+-])(%d%d):?(%d%d)$")
    if not sign then return nil end
    off = (tonumber(oh) * 3600 + tonumber(om) * 60) * (sign == "+" and 1 or -1)
  end
  local days = days_from_civil(tonumber(y), tonumber(mo), tonumber(d))
  return days * 86400 + tonumber(h) * 3600 + tonumber(mi) * 60 + tonumber(sec) - off
end

--- How long before `now` (Unix seconds) that was: 5s, 3m, 2h, 4d (t3code_nvim_model::time::ago).
function L.ago(s, now)
  local t = L.parse_iso(s)
  if not t then return "" end
  local secs = now - t
  for _, u in ipairs({ { "d", 86400 }, { "h", 3600 }, { "m", 60 } }) do
    if secs >= u[2] then return math.floor(secs / u[2]) .. u[1] end
  end
  return math.max(0, math.floor(secs)) .. "s"
end

function L.is_snoozed(row, now)
  local t = L.parse_iso(row.snoozedUntil)
  return t ~= nil and t > now
end

--- A row's key.
function L.key_of(row)
  if type(row.env) ~= "string" or type(row.threadId) ~= "string" then return nil end
  return proto.key(row.env, row.threadId)
end

--- rows (key -> row) in list order: state order, newest first, then by key.
function L.sorted(rows)
  local out = {}
  for k, r in pairs(rows) do
    out[#out + 1] = { key = k, row = r, t = L.parse_iso(r.updatedAt) or math.huge }
  end
  table.sort(out, function(a, b)
    local sa, sb = L.ORDER[state_of(a.row)], L.ORDER[state_of(b.row)]
    if sa ~= sb then return sa < sb end
    if a.t ~= b.t then return a.t > b.t end
    return a.key < b.key
  end)
  return out
end

local function width_of(s) return vim.fn.strdisplaywidth(s) end

--- `s` cut to `w` display cells, with "…" when cut.
function L.fit(s, w)
  s = (tostring(s or ""):gsub("%s+", " "))
  if w <= 0 then return "" end
  if width_of(s) <= w then return s end
  local out = ""
  for _, ch in ipairs(vim.fn.split(s, "\\zs")) do
    if width_of(out .. ch) > w - 1 then break end
    out = out .. ch
  end
  return out .. "…"
end

--- The list's lines. state: { rows (key -> row), now, width, multi (several machines),
--- open (key -> true: followed in the app), unsent (key -> true: a reply not sent yet), envs,
--- need_login, show_all, drafts ({key, title,
--- project, env_label, env_local, updatedAt}: new threads not started yet, listed first) }. Returns
--- { lines, keys (line -> key), hls ({line, col_start, col_end, group}), footer ({text, hl}) }.
function L.render(st)
  local width = math.max(20, st.width or 40) - 1
  local lines, keys, hls = {}, {}, {}
  local function where_of(r)
    local where = r.project or ""
    if st.multi and not r.env_local then
      local m = r.env_label or r.env or ""
      where = where == "" and m or (m .. "/" .. where)
    end
    return where
  end
  local function row_line(glyph, title, meta)
    title = L.fit(title, math.max(8, width - width_of(meta) - 4))
    local head = " " .. glyph .. " " .. title
    local pad = math.max(1, width - width_of(head) - width_of(meta))
    return head .. string.rep(" ", pad) .. meta
  end
  if st.drafts and #st.drafts > 0 then
    lines[#lines + 1] = " DRAFTS"
    hls[#hls + 1] = { #lines, 0, -1, "T3Draft" }
    for _, d in ipairs(st.drafts) do
      local meta = L.fit(where_of(d), math.max(8, math.floor(width / 3))) .. " · " .. L.ago(d.updatedAt, st.now)
      local line = row_line(L.DRAFT_GLYPH, d.title or "", meta)
      lines[#lines + 1] = line
      keys[#lines] = d.key
      hls[#hls + 1] = { #lines, 1, 1 + #L.DRAFT_GLYPH, st.open and st.open[d.key] and "T3Draft" or "T3Dim" }
      hls[#hls + 1] = { #lines, #line - #meta, -1, "T3Meta" }
    end
  end
  local last
  for _, e in ipairs(L.sorted(st.rows or {})) do
    local r, state = e.row, state_of(e.row)
    local group = L.GROUP[state]
    if group ~= last then
      if #lines > 0 then lines[#lines + 1] = "" end
      lines[#lines + 1] = " " .. group
      hls[#hls + 1] = { #lines, 0, -1, L.HL[state] }
      last = group
    end
    local snoozed = L.is_snoozed(r, st.now)
    local mark = st.unsent and st.unsent[e.key] and L.UNSENT_MARK or ""
    local meta = mark
      .. (snoozed and "zz " or "")
      .. L.fit(where_of(r), math.max(8, math.floor(width / 3)))
      .. " · "
      .. L.ago(r.updatedAt, st.now)
    local glyph = L.GLYPH[state]
    local line = row_line(glyph, r.title ~= nil and r.title ~= vim.NIL and r.title or "untitled", meta)
    lines[#lines + 1] = line
    keys[#lines] = e.key
    hls[#hls + 1] = { #lines, 1, 1 + #glyph, st.open and st.open[e.key] and L.HL[state] or "T3Dim" }
    hls[#hls + 1] = { #lines, #line - #meta, -1, "T3Meta" }
    if mark ~= "" then hls[#hls + 1] = { #lines, #line - #meta, #line - #meta + #mark, "T3Draft" } end
  end
  if #lines == 0 then
    lines = { "", "  Nothing open. Press N to start a thread." }
    hls[#hls + 1] = { 2, 0, -1, "T3Dim" }
  end
  local footer = {}
  if st.need_login then footer[#footer + 1] = { " not signed in — :T3Login", "T3Failed" } end
  for _, e in ipairs(st.envs or {}) do
    if e.error and e.error ~= vim.NIL then
      footer[#footer + 1] = { L.fit(" ✗ " .. e.label .. ": " .. e.error, width), "T3Failed" }
    elseif (tonumber(e.skipped) or 0) > 0 then
      footer[#footer + 1] = {
        L.fit(" ! " .. e.label .. ": " .. e.skipped .. " threads unreadable (old T3), run `t3 update` there", width),
        "T3Limited",
      }
    elseif e.loading then
      footer[#footer + 1] = { L.fit(" … " .. e.label .. ": loading", width), "T3Dim" }
    end
  end
  footer[#footer + 1] = { " g? help" .. (st.show_all and " · all" or ""), "T3Dim" }
  return { lines = lines, keys = keys, hls = hls, footer = footer }
end

-- ── the buffer ──────────────────────────────────────────────────────────────

local ns = vim.api.nvim_create_namespace("t3.list")

local function define_highlights()
  for group, link in pairs({
    T3NeedsYou = "DiagnosticWarn",
    T3Limited = "DiagnosticWarn",
    T3Failed = "DiagnosticError",
    T3Done = "DiagnosticOk",
    T3Working = "DiagnosticInfo",
    T3Idle = "Comment",
    T3Settled = "Comment",
    T3Meta = "Comment",
    T3Dim = "Comment",
    T3Draft = "Special",
    -- the selected row: CursorLine is too faint in many colorschemes
    T3Cursor = "Visual",
  }) do
    vim.api.nvim_set_hl(0, group, { link = link, default = true })
  end
end

--- The list's state (one list per Neovim).
L.rows = {} -- key -> row
L.envs = {} -- the last `envs`
L.show_all = false
L.need_login = false
L.keys = {} -- line -> key, as drawn
L.ctx = nil -- the app: { client(), open(key, opts), preview(key), open_keys(), shown() (the key in its chat window), draft(env, project), drafts(), discard(key) }
L.preview_ms = 250
L.tick_ms = 30000 -- redraw this often while shown: ages, snoozes that end

--- t3code-nvim's own `snooze.presets` choices (t3code_nvim_proto::response::{UNSNOOZE, CUSTOM}).
L.UNSNOOZE, L.CUSTOM = "t3code-nvim:unsnooze", "t3code-nvim:custom"

--- For tests: the current time in Unix seconds.
L.now = function() return os.time() end

local function valid(b) return b and vim.api.nvim_buf_is_valid(b) end

local function wins() return valid(L.buf) and vim.fn.win_findbuf(L.buf) or {} end

--- The line a key is drawn on.
function L.line_of(key)
  for line, k in pairs(L.keys) do
    if k == key then return line end
  end
end

--- Redraw. In a list window you are not in, the cursor goes to the thread the app shows (it
--- moves between groups as its state changes, and a launched draft becomes a thread). Otherwise
--- the cursor stays on its thread; when that thread went, on the row now where it was.
function L.redraw()
  if not valid(L.buf) then return end
  local ws = wins()
  local width = 40
  if ws[1] then width = vim.api.nvim_win_get_width(ws[1]) end
  local before = {}
  for _, w in ipairs(ws) do
    local line = vim.api.nvim_win_get_cursor(w)[1]
    before[w] = { key = L.keys[line], line = line }
  end
  local open = {}
  if L.ctx and L.ctx.open_keys then open = L.ctx.open_keys() end
  local multi = #L.envs > 1
  local drafts = L.ctx and L.ctx.drafts and L.ctx.drafts() or nil
  local ok, unsent = pcall(function() return require("t3.unsent").keys() end)
  local out = L.render({
    rows = L.rows,
    now = L.now(),
    width = width,
    multi = multi,
    open = open,
    unsent = ok and unsent or nil,
    envs = L.envs,
    need_login = L.need_login,
    show_all = L.show_all,
    drafts = drafts,
  })
  -- row order before, to find where a removed key's neighbour is
  local old_keys = L.keys
  L.keys = out.keys
  L.footer = out.footer
  vim.bo[L.buf].modifiable = true
  vim.api.nvim_buf_set_lines(L.buf, 0, -1, false, out.lines)
  vim.bo[L.buf].modifiable = false
  vim.api.nvim_buf_clear_namespace(L.buf, ns, 0, -1)
  for _, h in ipairs(out.hls) do
    pcall(vim.api.nvim_buf_set_extmark, L.buf, ns, h[1] - 1, h[2], {
      end_col = h[3] >= 0 and h[3] or #out.lines[h[1]],
      hl_group = h[4],
      strict = false,
    })
  end
  local virt = {}
  for _, f in ipairs(out.footer) do
    virt[#virt + 1] = { { f[1], f[2] } }
  end
  vim.api.nvim_buf_set_extmark(L.buf, ns, #out.lines - 1, 0, { virt_lines = virt })
  local shown = L.ctx and L.ctx.shown and L.ctx.shown() or nil
  local cur_win = vim.api.nvim_get_current_win()
  for _, w in ipairs(ws) do
    local b = before[w]
    local line = w ~= cur_win and shown and L.line_of(shown) or nil
    if line then
      L.last_key = shown
    else
      line = b.key and L.line_of(b.key)
    end
    if not line then
      -- its thread went: the row that is now nearest where it was (by row index)
      local idx = 0
      for l = 1, b.line do
        if old_keys[l] then idx = idx + 1 end
      end
      line = L.nth_row(math.max(1, idx))
    end
    if line then
      pcall(vim.api.nvim_win_set_cursor, w, { line, 0 })
      if w == cur_win then L.last_key = L.keys[line] end
    end
  end
  L.cur_key_cache = nil
end

--- The line of the n-th row (or the last one).
function L.nth_row(n)
  local lines = {}
  for line in pairs(L.keys) do
    lines[#lines + 1] = line
  end
  table.sort(lines)
  return lines[math.min(n, #lines)]
end

--- The key under the cursor (of the list's window), if a row is there.
function L.current_key()
  local w = vim.fn.bufwinid(L.buf or -1)
  if w == -1 then return nil end
  return L.keys[vim.api.nvim_win_get_cursor(w)[1]]
end

function L.current_row()
  local k = L.current_key()
  return k and L.rows[k], k
end

--- Move the cursor `n` rows (negative: up), skipping headers and blank lines.
function L.move(n)
  local w = vim.api.nvim_get_current_win()
  local line = vim.api.nvim_win_get_cursor(w)[1]
  local last = vim.api.nvim_buf_line_count(L.buf)
  local step = n < 0 and -1 or 1
  for _ = 1, math.abs(n) do
    local l = line + step
    while l >= 1 and l <= last and not L.keys[l] do
      l = l + step
    end
    if l < 1 or l > last then break end
    line = l
  end
  vim.api.nvim_win_set_cursor(w, { line, 0 })
  L.on_cursor()
end

local preview_timer

--- The cursor moved (by a key, the mouse, a search): onto a row if it landed elsewhere, and
--- preview that row after a pause.
function L.on_cursor()
  local w = vim.api.nvim_get_current_win()
  if vim.api.nvim_win_get_buf(w) ~= L.buf then return end
  local line = vim.api.nvim_win_get_cursor(w)[1]
  if not L.keys[line] then
    local last = vim.api.nvim_buf_line_count(L.buf)
    local down, up = line + 1, line - 1
    while down <= last and not L.keys[down] do
      down = down + 1
    end
    while up >= 1 and not L.keys[up] do
      up = up - 1
    end
    local to = (down <= last and down) or (up >= 1 and up) or nil
    if not to then return end
    vim.api.nvim_win_set_cursor(w, { to, 0 })
    line = to
  end
  local key = L.keys[line]
  if key == L.last_key then return end
  L.last_key = key
  if preview_timer then preview_timer:stop() end
  preview_timer = preview_timer or vim.uv.new_timer()
  preview_timer:start(
    L.preview_ms,
    0,
    vim.schedule_wrap(function()
      if L.current_key() == key and L.ctx and L.ctx.preview then L.ctx.preview(key) end
    end)
  )
end

-- ── events ──────────────────────────────────────────────────────────────────

function L.on_threads(p)
  if p.full then
    L.rows = {}
    for _, r in ipairs(p.full) do
      local k = L.key_of(r)
      if k then L.rows[k] = r end
    end
  else
    for _, r in ipairs(p.upsert or {}) do
      local k = L.key_of(r)
      if k then L.rows[k] = r end
    end
    for _, k in ipairs(p.remove or {}) do
      L.rows[k] = nil
    end
  end
  L.need_login = false
  L.redraw()
end

function L.on_envs(p)
  L.envs = p.envs or {}
  L.need_login = false
  L.redraw()
end

local function client() return L.ctx.client() end

local function report(what)
  return function(err)
    if err then
      if err.kind == "need_login" then
        L.need_login = true
        L.redraw()
      end
      vim.notify("t3: " .. what .. ": " .. proto.message_for(err), vim.log.levels.ERROR)
    end
  end
end

--- (Re)subscribe with the current `show_all`.
function L.subscribe()
  client():request("list.sub", { all = L.show_all }, function(err)
    if err then return report("list")(err) end
    L.subscribed = true
  end)
end

--- Listen to the client's list events (once per client).
function L.attach(c)
  if L.attached == c then return end
  L.attached = c
  c:hold("list", true)
  c:on("threads", function(p)
    if L.attached == c then L.on_threads(p) end
  end)
  c:on("envs", function(p)
    if L.attached == c then L.on_envs(p) end
  end)
  c:on("error", function(p)
    if L.attached == c and p.key == nil and p.code == "need_login" then
      L.need_login = true
      L.redraw()
    end
  end)
  local was_up = c.state == "up"
  c:on_status(function(state)
    if L.attached ~= c then return end
    -- a new connection has no list subscription: ask again
    if state == "up" and not was_up and L.subscribed then L.subscribe() end
    was_up = state == "up"
  end)
  L.subscribe()
end

-- ── actions ─────────────────────────────────────────────────────────────────

--- Whether a list key is a draft's (a new thread not started yet), not a thread's.
function L.is_draft(key) return type(key) == "string" and key:match("^t3%-new://") ~= nil end

local function with_row(fn)
  return function()
    local row, key = L.current_row()
    if L.is_draft(key) then
      return vim.notify(
        "t3: that's a draft: <CR> to write it (:w starts the thread), d to discard it",
        vim.log.levels.WARN
      )
    end
    if not row then return vim.notify("t3: no thread here", vim.log.levels.WARN) end
    fn(row, key)
  end
end

L.actions = {}

local open_thread = with_row(function(_, key) L.ctx.open(key, { focus = "chat" }) end)
L.actions.open = function()
  local key = L.current_key()
  if L.is_draft(key) then return L.ctx.open(key, { focus = true, insert = true }) end
  open_thread()
end

--- d on a draft: discard it, after asking.
L.actions.discard = function()
  local key = L.current_key()
  if not L.is_draft(key) then return vim.notify("t3: d discards a draft; this isn't one", vim.log.levels.WARN) end
  vim.ui.select({ "Discard", "Keep" }, { prompt = "Discard this draft?" }, function(choice)
    if choice == "Discard" and L.ctx.discard then L.ctx.discard(key) end
  end)
end

L.actions.settle = with_row(function(row, key)
  local settled = row.state == "settled" or row.settled == true
  if settled then return client():request("unsettle", { key = key }, report("unsettle")) end
  require("t3.settle").settle(client(), key, row.title)
end)

--- The snooze picker: T3's presets (resolved by the daemon), Unsnooze when snoozed, and a
--- custom span.
L.actions.snooze = with_row(function(_, key)
  client():request("snooze.presets", { key = key }, function(err, res)
    if err then return report("snooze")(err) end
    local choices = (res and res.choices) or {}
    vim.ui.select(choices, {
      prompt = "Snooze until",
      format_item = function(c) return c.id == L.CUSTOM and "Custom: hours from now…" or c.label end,
    }, function(choice)
      if not choice then return end
      if choice.id == L.UNSNOOZE then
        client():request("unsnooze", { key = key }, report("unsnooze"))
      elseif choice.id == L.CUSTOM then
        vim.ui.input({ prompt = "Snooze for (hours, or 90m / 2d): " }, function(v)
          if not v or vim.trim(v) == "" then return end
          client():request("snooze", { key = key, span = vim.trim(v) }, report("snooze"))
        end)
      else
        client():request("snooze", { key = key, preset_id = choice.id }, report("snooze"))
      end
    end)
  end)
end)

L.actions.toggle_all = function()
  L.show_all = not L.show_all
  L.subscribe()
  L.redraw()
end

L.actions.refetch = function() L.subscribe() end

--- The http(s) URL in a link T3 gives: plain, or markdown `[title](url)`.
function L.url_of(link)
  if type(link) ~= "string" then return nil end
  link = vim.trim(link)
  local md = link:match("%[[^%]]*%]%((https?://[^%s%)]+)%)")
  if md then return md end
  return link:match("^https?://%S+$")
end

L.actions.web = with_row(function(row)
  local url = L.url_of(row.link)
  if url then
    vim.ui.open(url)
  else
    vim.notify("t3: no web link for this thread", vim.log.levels.WARN)
  end
end)

L.actions.answer = with_row(function(_, key) client():request("questions", { key = key }, report("questions")) end)

L.actions.retitle = with_row(function(_, key) client():request("retitle", { key = key }, report("retitle")) end)

L.actions.stop = with_row(function(_, key) client():request("stop", { key = key }, report("stop")) end)

--- The thread's terminal session (t3.term): every pane a shell on its machine, in its worktree.
L.actions.term = with_row(function(_, key) require("t3.term").open(client(), key) end)

--- New thread: pick the machine (unreachable ones are listed with why, and can't be picked),
--- then the project, then write the first message in a `t3-new://` buffer. The first list also
--- offers the last machine + project pairs threads were started on (t3.recent) whose machine
--- can be reached; picking one goes straight to the draft. With one reachable machine and no
--- such pair, the first list is skipped.
L.actions.new = function()
  local reachable, items = {}, {}
  for _, e in ipairs(L.envs) do
    local bad = (e.error ~= nil and e.error ~= vim.NIL) and ("unreachable: " .. e.error)
      or (e.loading and "loading" or nil)
    if not bad then reachable[#reachable + 1] = e end
    items[#items + 1] = { env = e, bad = bad }
  end
  if #reachable == 0 then
    return vim.notify(
      "t3: no machine can be reached" .. (#L.envs == 0 and " (no machines known yet)" or ""),
      vim.log.levels.ERROR
    )
  end
  local function pick_project(env)
    client():request("projects", { env = env.id }, function(err, res)
      if err then return report("projects")(err) end
      local projects = vim.list_slice((res and res.projects) or {}, 1)
      local function title(p) return tostring(p.title or p.id or ""):lower() end
      table.sort(projects, function(a, b)
        if title(a) ~= title(b) then return title(a) < title(b) end
        return tostring(a.id) < tostring(b.id)
      end)
      if #projects == 0 then return vim.notify("t3: no projects on " .. env.label, vim.log.levels.WARN) end
      vim.ui.select(projects, {
        prompt = "Project on " .. env.label,
        format_item = function(p) return (p.title or p.id) .. (p.workspaceRoot and ("  " .. p.workspaceRoot) or "") end,
      }, function(p)
        if p then L.ctx.draft(env, p) end
      end)
    end)
  end
  local by_id, recents = {}, {}
  for _, e in ipairs(reachable) do
    by_id[e.id] = e
  end
  for _, r in ipairs(require("t3.recent").load()) do
    local env = by_id[r.env]
    if env then
      table.insert(recents, { env = env, project = { id = r.project, title = r.title, workspaceRoot = r.root } })
    end
  end
  if #reachable == 1 and #recents == 0 then return pick_project(reachable[1]) end
  local first = vim.list_extend(vim.list_slice(recents, 1), items)
  local function pick_machine()
    vim.ui.select(first, {
      prompt = #recents > 0 and "New thread" or "Machine",
      format_item = function(it)
        if it.project then
          return "↺ "
            .. (it.project.title or it.project.id)
            .. " · "
            .. it.env.label
            .. (it.project.workspaceRoot and ("  " .. it.project.workspaceRoot) or "")
        end
        return it.env.label .. (it.env["local"] and " (this machine)" or "") .. (it.bad and ("  — " .. it.bad) or "")
      end,
    }, function(it)
      if not it then return end
      if it.project then return L.ctx.draft(it.env, it.project) end
      if it.bad then
        vim.notify("t3: " .. it.env.label .. " can't be used now: " .. it.bad, vim.log.levels.WARN)
        return vim.schedule(pick_machine)
      end
      pick_project(it.env)
    end)
  end
  pick_machine()
end

L.HELP = {
  " T3 threads",
  "",
  " j/k ↑/↓ C-n/C-p  move (previews the thread)",
  " <CR> / l         open (the chat; a draft: its reply)",
  " S                settle / unsettle",
  " z                snooze (T3's presets)",
  " a                show all (settled, snoozed)",
  " N                new thread (kept under DRAFTS until :w starts it)",
  " d                discard the draft under the cursor",
  " o                open in the browser",
  " A                answer its questions",
  " C-s              stop the running turn",
  " r                regenerate its title",
  " t                terminal session (shells on its machine)",
  " R                refetch",
  " g?               this help (q to close)",
}

L.actions.help = function()
  local buf = vim.api.nvim_create_buf(false, true)
  vim.api.nvim_buf_set_lines(buf, 0, -1, false, L.HELP)
  vim.bo[buf].modifiable = false
  vim.bo[buf].bufhidden = "wipe"
  local w = 0
  for _, l in ipairs(L.HELP) do
    w = math.max(w, vim.fn.strdisplaywidth(l))
  end
  local win = vim.api.nvim_open_win(buf, true, {
    relative = "editor",
    style = "minimal",
    border = "rounded",
    width = w + 2,
    height = #L.HELP,
    row = math.max(0, math.floor((vim.o.lines - #L.HELP) / 2) - 1),
    col = math.max(0, math.floor((vim.o.columns - w) / 2)),
  })
  L.help_win = win
  for _, k in ipairs({ "q", "<Esc>", "g?" }) do
    vim.keymap.set("n", k, function() pcall(vim.api.nvim_win_close, win, true) end, { buffer = buf, nowait = true })
  end
  vim.api.nvim_create_autocmd(
    "WinLeave",
    { buffer = buf, once = true, callback = function() pcall(vim.api.nvim_win_close, win, true) end }
  )
end

L.KEYS = {
  ["<CR>"] = "open",
  l = "open",
  S = "settle",
  z = "snooze",
  a = "toggle_all",
  N = "new",
  o = "web",
  A = "answer",
  ["<C-s>"] = "stop",
  r = "retitle",
  t = "term",
  R = "refetch",
  ["g?"] = "help",
  d = "discard",
}

--- The list buffer (made once).
function L.buffer()
  if valid(L.buf) then return L.buf end
  define_highlights()
  local buf = vim.api.nvim_create_buf(false, true)
  L.buf = buf
  pcall(vim.api.nvim_buf_set_name, buf, "t3://threads")
  vim.bo[buf].buftype = "nofile"
  vim.bo[buf].bufhidden = "hide"
  vim.bo[buf].swapfile = false
  vim.bo[buf].filetype = "t3"
  vim.bo[buf].modifiable = false
  local o = { buffer = buf, nowait = true, silent = true }
  for lhs, action in pairs(L.KEYS) do
    vim.keymap.set(
      "n",
      lhs,
      function() L.actions[action]() end,
      vim.tbl_extend("force", o, { desc = "T3: " .. action })
    )
  end
  for lhs, d in pairs({ j = 1, k = -1, ["<Down>"] = 1, ["<Up>"] = -1, ["<C-n>"] = 1, ["<C-p>"] = -1 }) do
    vim.keymap.set("n", lhs, function() L.move(d * vim.v.count1) end, o)
  end
  local g = vim.api.nvim_create_augroup("t3.list", { clear = true })
  vim.api.nvim_create_autocmd("CursorMoved", { group = g, buffer = buf, callback = L.on_cursor })
  vim.api.nvim_create_autocmd("BufWinEnter", { group = g, buffer = buf, callback = L.start_ticking })
  vim.api.nvim_create_autocmd("BufWinLeave", {
    group = g,
    buffer = buf,
    callback = function()
      vim.schedule(function()
        if #wins() == 0 then L.stop_ticking() end
      end)
    end,
  })
  vim.api.nvim_create_autocmd({ "WinResized", "VimResized" }, {
    group = g,
    callback = function()
      if #wins() > 0 then L.redraw() end
    end,
  })
  L.redraw()
  return buf
end

local tick

--- While the list is shown, redraw it every `tick_ms` ("5m" ages, snoozes that end); the
--- timer stops once no window shows it.
function L.start_ticking()
  if tick then return end
  tick = vim.uv.new_timer()
  tick:start(
    L.tick_ms,
    L.tick_ms,
    vim.schedule_wrap(function()
      if #wins() == 0 then return L.stop_ticking() end
      L.redraw()
    end)
  )
end

function L.stop_ticking()
  if tick then
    pcall(tick.stop, tick)
    pcall(tick.close, tick)
    tick = nil
  end
end

--- Whether the redraw timer runs (tests).
function L.ticking() return tick ~= nil end

--- The list window's options.
function L.setup_win(win)
  L.start_ticking()
  for opt, v in pairs({
    cursorline = true,
    winfixwidth = true,
    number = false,
    relativenumber = false,
    signcolumn = "no",
    wrap = false,
    list = false,
    foldenable = false,
    spell = false,
  }) do
    vim.wo[win][opt] = v
  end
  vim.wo[win].winhighlight = "CursorLine:T3Cursor"
  vim.wo[win].winbar = "%#Title# T3 %*"
end

--- Forget everything (tests).
function L.reset()
  L.stop_ticking()
  if valid(L.buf) then pcall(vim.api.nvim_buf_delete, L.buf, { force = true }) end
  L.buf, L.rows, L.envs, L.keys, L.show_all, L.need_login = nil, {}, {}, {}, false, false
  L.attached, L.subscribed, L.last_key, L.ctx = nil, nil, nil, nil
end

return L
