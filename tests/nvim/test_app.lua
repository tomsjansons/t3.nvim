-- The T3 app (list, layout, new thread, snooze, questions, focus) against the in-process fake
-- daemon.
local T = dofile(vim.fn.fnamemodify(debug.getinfo(1, "S").source:sub(2), ":p:h") .. "/helpers.lua")
local Fake = require("fake_daemon")
local client = require("t3.client")
local list = require("t3.list")
local app = require("t3.app")
local t3 = require("t3")
local chat_mod = require("t3.chat")

vim.cmd("runtime plugin/t3.lua")

local NOW = list.parse_iso("2026-11-29T12:00:00Z")
list.now = function() return NOW end
list.preview_ms = 30

local function iso(t) return os.date("!%Y-%m-%dT%H:%M:%SZ", t) end

local function row(tid, state, o)
  o = o or {}
  return vim.tbl_extend("force", {
    env = "L",
    threadId = tid,
    title = "title " .. tid,
    state = state,
    updatedAt = iso(NOW - (o.age or 60)),
    project = "proj",
    env_label = "here",
    env_local = true,
    link = "https://t3.example/t/" .. tid,
  }, o.extra or {})
end

local LOCAL = { id = "L", label = "here", ["local"] = true, skipped = 0, legacy = false }

local live, notes, real_select, real_input, real_open = {}, nil, vim.ui.select, vim.ui.input, vim.ui.open

--- A fake daemon whose list.sub answers with `rows` (and `envs`).
local function setup(rows, envs, fake_opts)
  local dir = T.tmpdir()
  local fake = Fake.start(dir .. "/sock", fake_opts)
  vim.g.t3_drafts_dir = dir .. "/drafts"
  fake.rows, fake.envs = rows or {}, envs or { LOCAL }
  fake:on("list.sub", function(_, conn)
    vim.schedule(function()
      conn:event("threads", { full = fake.rows })
      conn:event("envs", { envs = fake.envs })
    end)
  end)
  local c = client.new({
    socket = dir .. "/sock",
    bin = T.root .. "/tests/nvim/fake_t3code-nvim.sh",
    version = "0.2.0+100",
    idle_close_ms = 0,
  })
  client.set(c)
  table.insert(live, fake)
  notes = T.capture_notify()
  return fake, c
end

T.after_each = function()
  vim.cmd("stopinsert")
  app.reset()
  for _, chat in pairs(t3._chats()) do
    for _, b in ipairs({ chat.tbuf, chat.ibuf }) do
      if vim.api.nvim_buf_is_valid(b) then pcall(vim.api.nvim_buf_delete, b, { force = true }) end
    end
  end
  client.set(nil)
  for _, f in ipairs(live) do
    pcall(f.stop, f)
  end
  live = {}
  vim.ui.select, vim.ui.input, vim.ui.open = real_select, real_input, real_open
  vim.g.t3_max_followed = nil
  vim.g.t3_drafts_dir = nil
  vim.fn.delete(require("t3.recent").path())
  pcall(vim.cmd, "silent! tabonly!")
end

local function start_app(rows, envs)
  local fake, c = setup(rows, envs)
  app.start()
  T.wait(
    function() return #fake:got("list.sub") > 0 and next(list.rows) ~= nil or (rows and #rows == 0) end,
    "the rows"
  )
  T.wait(function() return #list.envs > 0 end, "the envs")
  return fake, c
end

local function lines() return T.lines(list.buf) end

local function cursor_key() return list.keys[vim.api.nvim_win_get_cursor(app.list_win)[1]] end

local function goto_key(key)
  vim.api.nvim_set_current_win(app.list_win)
  vim.api.nvim_win_set_cursor(app.list_win, { list.line_of(key), 0 })
  list.last_key = key
end

local function press(keys) vim.api.nvim_feedkeys(vim.keycode(keys), "mx", false) end

local function last(fake, method)
  local got = fake:got(method)
  return got[#got] and got[#got].params
end

-- ── pure rendering ──────────────────────────────────────────────────────────

T.test("rows group in state order, newest first, with headers and right-aligned meta", function()
  local rows = {}
  for _, r in ipairs({
    row("a", "idle", { age = 10 }),
    row("b", "done", { age = 300 }),
    row("c", "needs_you", { age = 7200 }),
    row("d", "running"),
    row("e", "waiting", { age = 5 }),
    row("f", "done", { age = 30 }),
    row("g", "failed"),
    row("h", "limited"),
  }) do
    rows["L:" .. r.threadId] = r
  end
  local out = list.render({ rows = rows, now = NOW, width = 50 })
  local heads, order = {}, {}
  for i, l in ipairs(out.lines) do
    if out.keys[i] then
      table.insert(order, out.keys[i])
    elseif l ~= "" then
      table.insert(heads, vim.trim(l))
    end
  end
  T.eq(heads, { "NEEDS YOU", "LIMITED", "FAILED", "DONE", "WORKING", "IDLE" })
  T.eq(
    order,
    { "L:c", "L:h", "L:g", "L:f", "L:b", "L:d", "L:e", "L:a" },
    "running before waiting, as t3code_nvim_model::list::visible"
  )
  local c = out.lines[2]
  T.match(c, "^ ◆ title c +proj · 2h$")
  T.eq(vim.fn.strdisplaywidth(c), 49, "fits the window: " .. c)
  T.eq(out.footer[#out.footer][1], " g? help")
end)

T.test("a thread with an unsent reply is marked ✎", function()
  local rows =
    { ["L:a"] = row("a", "done"), ["L:b"] = row("b", "idle", { extra = { snoozedUntil = iso(NOW + 3600) } }) }
  local out = list.render({ rows = rows, now = NOW, width = 50, unsent = { ["L:a"] = true, ["L:b"] = true } })
  T.match(out.lines[2], "^ ✓ title a +✎ proj · 1m$")
  T.match(out.lines[5], "✎ zz proj · 1m$")
  T.eq(vim.fn.strdisplaywidth(out.lines[2]), 49)
  local marked = false
  for _, h in ipairs(out.hls) do
    if h[1] == 2 and h[4] == "T3Draft" and out.lines[2]:sub(h[2] + 1, h[3]) == list.UNSENT_MARK then marked = true end
  end
  T.ok(marked, "the mark is highlighted")
  T.ok(not list.render({ rows = rows, now = NOW, width = 50 }).lines[2]:find("✎"), "none without unsent text")
end)

T.test("snoozed rows say zz, other machines prefix the project, settled rows have their group", function()
  local rows = {
    ["L:a"] = row("a", "done", { extra = { snoozedUntil = iso(NOW + 3600) } }),
    ["far:b"] = row("b", "settled", { extra = { env = "far", env_label = "box", env_local = false } }),
    ["L:c"] = row("c", "done", { extra = { snoozedUntil = iso(NOW - 60) } }),
  }
  local out = list.render({
    rows = rows,
    now = NOW,
    width = 60,
    multi = true,
    show_all = true,
    envs = {
      LOCAL,
      { id = "far", label = "box", error = "connection refused" },
      { id = "old", label = "old", skipped = 3 },
    },
  })
  local text = table.concat(out.lines, "\n")
  T.match(out.lines[list.line_of and 2 or 2], "zz proj · 1m$")
  T.match(text, " SETTLED\n ·")
  T.match(text, "box/proj · 1m")
  T.ok(not out.lines[3]:find("zz"), "a snooze that passed: " .. out.lines[3])
  T.eq(out.footer[1][1], " ✗ box: connection refused")
  T.match(out.footer[2][1], "^ ! old: 3 threads unreadable")
  T.eq(out.footer[3][1], " g? help · all")
  -- a long title is cut, the meta stays
  local long = list.render({
    rows = { ["L:x"] = row("x", "idle", { extra = { title = string.rep("word ", 30) } }) },
    now = NOW,
    width = 40,
  })
  T.match(long.lines[2], "…%s+proj · 1m$")
  T.eq(vim.fn.strdisplaywidth(long.lines[2]), 39)
end)

-- ── the list buffer ─────────────────────────────────────────────────────────

T.test(":T3 opens the app in a new tab: list left, chat and reply right", function()
  setup({ row("a", "needs_you"), row("b", "idle") })
  local tabs = #vim.api.nvim_list_tabpages()
  vim.cmd("T3")
  T.wait(function() return list.line_of("L:a") ~= nil end, "the rows")
  T.eq(#vim.api.nvim_list_tabpages(), tabs + 1)
  T.eq(vim.api.nvim_get_current_win(), app.list_win)
  T.eq(vim.api.nvim_buf_get_name(list.buf), "t3://threads")
  T.eq(vim.bo[list.buf].buftype, "nofile")
  T.eq(vim.bo[list.buf].modifiable, false)
  T.eq(vim.bo[list.buf].filetype, "t3")
  T.eq(vim.wo[app.list_win].cursorline, true)
  T.eq(vim.wo[app.list_win].winhighlight, "CursorLine:T3Cursor")
  T.eq(vim.wo[app.list_win].winfixwidth, true)
  T.eq(vim.api.nvim_win_get_height(app.reply_win), 8)
  T.eq(vim.wo[app.reply_win].winfixheight, true)
  T.eq(vim.api.nvim_win_get_width(app.list_win), math.floor(vim.o.columns * 0.3))
  local lw = vim.api.nvim_win_get_position(app.list_win)
  local cw = vim.api.nvim_win_get_position(app.chat_win)
  local rw = vim.api.nvim_win_get_position(app.reply_win)
  T.ok(cw[2] > lw[2] and rw[1] > cw[1], "layout")
  T.eq(lines()[1], " NEEDS YOU")
  -- :T3 again goes back to it
  vim.cmd("tabprevious")
  vim.cmd("T3")
  T.eq(#vim.api.nvim_list_tabpages(), tabs + 1)
  T.eq(vim.api.nvim_get_current_tabpage(), app.tab)
end)

T.test("upserts and removes keep the cursor on its thread", function()
  local fake =
    start_app({ row("a", "idle", { age = 10 }), row("b", "idle", { age = 20 }), row("c", "idle", { age = 30 }) })
  goto_key("L:b")
  local conn = fake:last()
  -- a newer row lands above: the cursor follows b
  conn:event("threads", { upsert = { row("z", "needs_you") } })
  T.wait(function() return list.line_of("L:z") end, "the upsert")
  T.eq(cursor_key(), "L:b")
  -- b changes group
  conn:event("threads", { upsert = { row("b", "done", { age = 20 }) } })
  T.wait(function() return list.rows["L:b"].state == "done" end, "b done")
  T.eq(cursor_key(), "L:b")
  -- b goes: the row now in its place
  goto_key("L:a")
  conn:event("threads", { remove = { "L:a" } })
  T.wait(function() return not list.line_of("L:a") end, "the remove")
  T.ok(cursor_key() ~= nil, "on a row")
  T.ok(vim.tbl_contains({ "L:c", "L:b" }, cursor_key()), cursor_key())
  -- a full list replaces it all
  conn:event("threads", { full = { row("q", "idle") } })
  T.wait(function() return list.line_of("L:q") and not list.line_of("L:z") end, "the full")
  T.eq(cursor_key(), "L:q")
end)

T.test("in a list window you are not in, the cursor follows the shown thread across groups", function()
  local fake =
    start_app({ row("a", "done", { age = 10 }), row("b", "done", { age = 20 }), row("c", "idle", { age = 30 }) })
  goto_key("L:a")
  app.open("L:c", { insert = false })
  T.eq(vim.api.nvim_get_current_win(), app.reply_win)
  T.eq(cursor_key(), "L:c")
  local conn = fake:last()
  -- c starts working, then is done, then works again: the cursor moves with it
  for _, st in ipairs({ "running", "done", "running" }) do
    conn:event("threads", { upsert = { row("c", st, { age = 1 }) } })
    T.wait(function() return list.rows["L:c"].state == st end, "c " .. st)
    T.eq(cursor_key(), "L:c", st)
  end
  -- a new row lands above it: still on c
  conn:event("threads", { upsert = { row("z", "needs_you") } })
  T.wait(function() return list.line_of("L:z") end, "the upsert")
  T.eq(cursor_key(), "L:c")
  -- in the list itself, the cursor is yours: it stays where you put it
  goto_key("L:b")
  conn:event("threads", { upsert = { row("c", "done", { age = 1 }) } })
  T.wait(function() return list.rows["L:c"].state == "done" end, "c done")
  T.eq(cursor_key(), "L:b")
end)

T.test("j/k, arrows and C-n/C-p skip headers; moving previews after a pause, focus stays", function()
  local fake = start_app({ row("a", "needs_you"), row("b", "done"), row("c", "idle") })
  goto_key("L:a")
  press("j")
  T.eq(cursor_key(), "L:b")
  press("<Down>")
  T.eq(cursor_key(), "L:c")
  press("j") -- the end: stays
  T.eq(cursor_key(), "L:c")
  press("<C-p>")
  T.eq(cursor_key(), "L:b")
  press("k")
  T.eq(cursor_key(), "L:a")
  press("<Up>")
  T.eq(cursor_key(), "L:a")
  press("2<C-n>")
  T.eq(cursor_key(), "L:c")
  -- gg lands on a header: snapped onto the first row
  press("gg")
  vim.api.nvim_exec_autocmds("CursorMoved", { buffer = list.buf }) -- headless: no main loop to fire it
  T.wait(function() return cursor_key() == "L:a" end, "snapped onto a row")
  -- the preview: the last row stopped on, shown in the chat window
  T.wait(function() return #fake:got("thread.open") > 0 end, "a preview")
  T.sleep(80)
  local opened = vim.tbl_map(function(f) return f.params.key end, fake:got("thread.open"))
  T.eq(opened[#opened], "L:a")
  T.eq(vim.api.nvim_get_current_win(), app.list_win, "focus stays in the list")
  T.eq(vim.api.nvim_win_get_buf(app.chat_win), t3._chats()["L:a"].tbuf)
end)

T.test("<CR> on a thread opens it with the chat focused, in normal mode", function()
  start_app({ row("a", "idle"), row("b", "done") })
  goto_key("L:b")
  press("<CR>")
  T.eq(app.current, "L:b")
  T.eq(vim.api.nvim_get_current_win(), app.chat_win, "the transcript has focus")
  T.eq(vim.api.nvim_win_get_buf(app.chat_win), t3._chats()["L:b"].tbuf)
  T.eq(vim.api.nvim_get_mode().mode, "n")
  -- l does the same
  vim.api.nvim_set_current_win(app.list_win)
  goto_key("L:a")
  press("l")
  T.eq(app.current, "L:a")
  T.eq(vim.api.nvim_get_current_win(), app.chat_win)
end)

T.test("keys map to requests: S settles or unsettles, a lists all, C-s stops, A asks, o opens the link", function()
  local fake = start_app({ row("a", "idle"), row("s", "settled") })
  goto_key("L:a")
  press("S")
  T.wait(function() return last(fake, "settle") end, "settle")
  T.eq(last(fake, "settle"), { key = "L:a" })
  goto_key("L:s")
  press("S")
  T.wait(function() return last(fake, "unsettle") end, "unsettle")
  T.eq(last(fake, "unsettle"), { key = "L:s" })
  goto_key("L:a")
  press("<C-s>")
  T.wait(function() return last(fake, "stop") end, "stop")
  T.eq(last(fake, "stop"), { key = "L:a" })
  press("r")
  T.wait(function() return last(fake, "retitle") end, "retitle")
  T.eq(last(fake, "retitle"), { key = "L:a" })
  press("A")
  T.wait(function() return last(fake, "questions") end, "questions")
  T.eq(last(fake, "questions"), { key = "L:a" })
  local opened
  vim.ui.open = function(u) opened = u end
  press("o")
  T.eq(opened, "https://t3.example/t/a")
  -- T3's links can be markdown; anything without an http(s) URL is refused
  T.eq(list.url_of("[fix it](https://t3.example/t/x)"), "https://t3.example/t/x")
  T.eq(list.url_of("file:///etc/passwd"), nil)
  T.eq(list.url_of("[x](javascript:alert(1))"), nil)
  list.rows["L:a"].link = "[title a](https://t3.example/md/a)"
  press("o")
  T.eq(opened, "https://t3.example/md/a")
  list.rows["L:a"].link = nil
  press("o")
  T.ok(T.notified(notes, "no web link"), "said so")
  press("a")
  T.wait(function() return #fake:got("list.sub") == 2 end, "a re-sub")
  T.eq(last(fake, "list.sub"), { all = true })
  T.match(list.footer[#list.footer][1], "all")
  press("a")
  T.wait(function() return #fake:got("list.sub") == 3 end, "back")
  T.eq(last(fake, "list.sub"), { all = false })
  press("R")
  T.wait(function() return #fake:got("list.sub") == 4 end, "R refetches")
  -- t: the thread's terminal session (term.open); outside Zellij it says what to run
  fake:on(
    "term.open",
    function(p) return { session = "t3@here-" .. p.key:sub(3), created = true, attach = "zellij attach t3@here-a" } end
  )
  goto_key("L:a")
  vim.env.SSH_AUTH_SOCK = nil
  press("t")
  T.wait(function() return last(fake, "term.open") end, "term.open")
  T.eq(last(fake, "term.open"), { key = "L:a" })
  T.wait(function() return T.notified(notes, "zellij attach t3@here%-a") end, "the command to run")
  -- the help float
  press("g?")
  T.ok(list.help_win and vim.api.nvim_win_is_valid(list.help_win), "help")
  T.match(table.concat(T.lines(vim.api.nvim_win_get_buf(list.help_win)), "\n"), "snooze")
  press("q")
  T.ok(not vim.api.nvim_win_is_valid(list.help_win), "q closes it")
  -- a failure is shown
  fake:on(
    "settle",
    function() return nil, { code = -32006, message = "nope", data = { kind = "t3", tool = "t3_thread_organize" } } end
  )
  goto_key("L:a")
  press("S")
  T.wait(function() return T.notified(notes, "settle: t3_thread_organize: nope") end, "the error")
end)

T.test("z: T3's presets from snooze.presets, Unsnooze, and Custom → a span", function()
  local fake = start_app({ row("a", "done", { extra = { snoozedUntil = iso(NOW + 600) } }) })
  fake:on("snooze.presets", function(p)
    T.eq(p, { key = "L:a" })
    return {
      choices = {
        { id = "t3code-nvim:unsnooze", label = "Unsnooze" },
        { id = "after:60", label = "1 hour  13:00", ["until"] = "2026-11-29T13:00:00Z" },
        { id = "at:tomorrow:09:00", label = "Tomorrow  Mon 09:00", ["until"] = "2026-11-30T07:00:00Z" },
        { id = "t3code-nvim:custom", label = "Custom: hours…" },
      },
    }
  end)
  local shown, pick
  vim.ui.select = function(items, o, cb)
    shown = vim.tbl_map(o.format_item, items)
    for _, it in ipairs(items) do
      if it.id == pick then return cb(it) end
    end
    cb(nil)
  end
  goto_key("L:a")
  pick = "at:tomorrow:09:00"
  press("z")
  T.wait(function() return last(fake, "snooze") end, "snooze")
  T.eq(shown, { "Unsnooze", "1 hour  13:00", "Tomorrow  Mon 09:00", "Custom: hours from now…" })
  T.eq(last(fake, "snooze"), { key = "L:a", preset_id = "at:tomorrow:09:00" })
  pick = "t3code-nvim:unsnooze"
  press("z")
  T.wait(function() return last(fake, "unsnooze") end, "unsnooze")
  T.eq(last(fake, "unsnooze"), { key = "L:a" })
  pick = "t3code-nvim:custom"
  vim.ui.input = function(_, cb) cb(" 3 ") end
  press("z")
  T.wait(function() return #fake:got("snooze") == 2 end, "custom")
  T.eq(last(fake, "snooze"), { key = "L:a", span = "3" })
  -- cancelling sends nothing; an error is shown
  pick = nil
  press("z")
  T.sleep(50)
  T.eq(#fake:got("snooze"), 2)
  fake:on(
    "snooze",
    function() return nil, { code = -32600, message = "not a duration: soon", data = { kind = "bad_request" } } end
  )
  pick = "t3code-nvim:custom"
  vim.ui.input = function(_, cb) cb("soon") end
  press("z")
  T.wait(function() return T.notified(notes, "not a duration: soon") end, "the error")
end)

T.test("n with one reachable machine skips the machine picker; :w launches, then opens the thread", function()
  local fake, c = start_app(
    { row("a", "idle") },
    { LOCAL, { id = "far", label = "box", ["local"] = false, error = "offline" } }
  )
  local timeouts = {}
  local real_request = c.request
  c.request = function(self, method, params, cb, opts)
    if method == "launch" then table.insert(timeouts, opts and opts.timeout_ms) end
    return real_request(self, method, params, cb, opts)
  end
  fake:on("projects", function(p)
    T.eq(p, { env = "L" })
    return {
      projects = {
        { id = "p1", title = "web", workspaceRoot = "/w/web" },
        { id = "p2", title = "Api" },
        { id = "p3", title = "zeta" },
      },
    }
  end)
  local prompts = {}
  vim.ui.select = function(items, o, cb)
    table.insert(prompts, o.prompt)
    T.eq(vim.tbl_map(o.format_item, items), { "Api", "web  /w/web", "zeta" }, "sorted by title, any case")
    cb(items[2])
  end
  -- the first launch fails (a timeout, say): the draft stays, modified; the retry reuses its id
  local launches = 0
  fake:on("launch", function()
    launches = launches + 1
    if launches == 1 then return nil, { code = -32005, message = "timed out", data = { kind = "transport" } } end
    return { key = "L:t-new" }
  end)
  press("N")
  T.wait(
    function() return vim.api.nvim_buf_get_name(vim.api.nvim_get_current_buf()):match("t3%-new://L/p1$") end,
    "the draft"
  )
  T.eq(prompts, { "Project on here" })
  T.eq(vim.api.nvim_get_current_win(), app.reply_win)
  local draft = vim.api.nvim_get_current_buf()
  local img = T.tmpdir() .. "/shot.png"
  vim.fn.writefile({ "png" }, img)
  vim.api.nvim_buf_set_lines(draft, 0, -1, false, { "fix the bug" })
  -- :T3Attach works in a draft too
  vim.cmd("stopinsert")
  vim.api.nvim_win_set_cursor(app.reply_win, { 1, 10 })
  vim.cmd("T3Attach " .. img)
  T.eq(T.lines(draft), { "fix the bug![shot.png](" .. img .. ")" })
  vim.cmd("write")
  T.wait(function() return T.notified(notes, "not started: timed out") end, "the failure")
  T.eq(vim.bo[draft].modified, true, "still unsent")
  T.ok(vim.api.nvim_buf_is_valid(draft))
  local first = last(fake, "launch")
  vim.cmd("write")
  T.wait(function() return #fake:got("launch") == 2 end, "the retry")
  local p = last(fake, "launch")
  T.match(p.client_request_id, "^t3code%-nvim%-")
  T.eq(p.client_request_id, first.client_request_id, "the retry reuses the id")
  p.client_request_id = nil
  T.eq(p, { env = "L", project = "p1", message = "fix the bug", files = { { path = img, name = "shot.png" } } })
  T.eq(timeouts, { 330000, 330000 }, "with files: past the daemon's op deadline (300 s + grace)")
  T.ok(app.LAUNCH_TIMEOUT_MS >= 130000, "without: past 120 s + grace")
  T.wait(function() return app.current == "L:t-new" end, "the new thread shown")
  T.wait(function() return last(fake, "thread.open") end, "followed")
  T.eq(last(fake, "thread.open").key, "L:t-new")
  T.eq(vim.api.nvim_win_get_buf(app.reply_win), t3._chats()["L:t-new"].ibuf)
  T.ok(not vim.api.nvim_buf_is_valid(draft), "the draft went")
end)

T.test("n with several machines: unreachable ones are listed with why and can't be picked", function()
  local envs = {
    LOCAL,
    { id = "far", label = "box", ["local"] = false },
    { id = "dead", label = "old", ["local"] = false, error = "no route" },
  }
  local fake = start_app({}, envs)
  fake:on("projects", function() return { projects = { { id = "p9", title = "infra" } } } end)
  local calls, answers = {}, { 3, 2, 1 }
  vim.ui.select = function(items, o, cb)
    table.insert(calls, { prompt = o.prompt, items = vim.tbl_map(o.format_item, items) })
    cb(items[table.remove(answers, 1)])
  end
  press("N")
  T.wait(function() return #calls == 3 end, "machine, machine again, project")
  T.eq(calls[1].items, { "here (this machine)", "box", "old  — unreachable: no route" })
  T.ok(T.notified(notes, "old can't be used now: unreachable: no route"), "why")
  T.eq(calls[2].prompt, "Machine")
  T.eq(calls[3].prompt, "Project on box")
  T.eq(last(fake, "projects"), { env = "far" })
  T.wait(
    function() return vim.api.nvim_buf_get_name(vim.api.nvim_get_current_buf()):match("t3%-new://far/p9$") end,
    "the draft"
  )
  -- an empty message isn't launched
  vim.cmd("stopinsert")
  vim.cmd("write")
  T.eq(#fake:got("launch"), 0)
end)

T.test(
  "drafts: a new thread's text is listed under DRAFTS, kept on disk, reopened from the list, discarded with d",
  function()
    local fake = start_app({ row("a", "idle") })
    fake:on("projects", function() return { projects = { { id = "p1", title = "web" } } } end)
    vim.ui.select = function(items, _, cb) cb(items[1]) end
    press("N")
    T.wait(
      function() return vim.api.nvim_buf_get_name(vim.api.nvim_get_current_buf()):match("t3%-new://L/p1$") end,
      "the draft"
    )
    vim.cmd("stopinsert")
    local draft = vim.api.nvim_get_current_buf()
    T.ok(not vim.tbl_contains(lines(), " DRAFTS"), "an empty draft isn't listed")
    vim.api.nvim_buf_set_lines(draft, 0, -1, false, { "refactor the parser", "carefully" })
    vim.api.nvim_exec_autocmds("TextChanged", { buffer = draft })
    T.wait(function() return list.line_of("t3-new://L/p1") ~= nil end, "the DRAFTS row")
    T.eq(lines()[1], " DRAFTS")
    T.match(lines()[2], "^ ✎ refactor.*web · %d+s$")
    T.eq(lines()[4], " IDLE")
    local file = vim.g.t3_drafts_dir .. "/L%2Fp1.json"
    T.wait(function() return vim.fn.filereadable(file) == 1 end, "the draft on disk")
    local saved = vim.json.decode(table.concat(vim.fn.readfile(file), "\n"))
    T.eq(saved.lines, { "refactor the parser", "carefully" })
    -- away to a thread, back to the draft from the list
    app.open("L:a")
    T.eq(app.current, "L:a")
    goto_key("t3-new://L/p1")
    press("<CR>")
    vim.cmd("stopinsert")
    T.eq(vim.api.nvim_get_current_win(), app.reply_win)
    T.eq(vim.api.nvim_win_get_buf(app.reply_win), draft)
    -- thread keys on a draft say what it is
    goto_key("t3-new://L/p1")
    press("S")
    T.ok(T.notified(notes, "that's a draft"))
    T.eq(#fake:got("settle"), 0)
    -- a new Neovim: the draft comes back from disk, with its launch id
    app.reset()
    pcall(vim.api.nvim_buf_delete, draft, { force = true })
    app.start()
    T.wait(function() return list.line_of("t3-new://L/p1") ~= nil end, "the restored draft")
    T.wait(function() return #list.envs > 0 end, "the envs")
    local d = app.drafts["t3-new://L/p1"]
    T.eq(T.lines(d.ibuf), { "refactor the parser", "carefully" })
    T.eq(d.request_id, saved.request_id)
    -- N on the same project goes back to it
    press("N")
    T.wait(function() return vim.api.nvim_get_current_buf() == d.ibuf end, "the same draft")
    vim.cmd("stopinsert")
    -- d discards it, after asking
    goto_key("t3-new://L/p1")
    local asked
    vim.ui.select = function(items, o, cb)
      asked = o.prompt
      cb(items[1])
    end
    press("d")
    T.eq(asked, "Discard this draft?")
    T.ok(list.line_of("t3-new://L/p1") == nil, "gone from the list")
    T.ok(vim.fn.filereadable(file) == 0, "gone from disk")
    T.ok(not vim.api.nvim_buf_is_valid(d.ibuf))
  end
)

T.test("n offers the last 3 machine + project pairs started, then the machines", function()
  local recent = require("t3.recent")
  local envs = {
    LOCAL,
    { id = "far", label = "box", ["local"] = false },
    { id = "dead", label = "old", ["local"] = false, error = "no route" },
  }
  local fake = start_app({}, envs)
  recent.add({ id = "dead", label = "old" }, { id = "p0", title = "gone" })
  recent.add(envs[2], { id = "p8", title = "infra" })
  recent.add(LOCAL, { id = "p1", title = "web", workspaceRoot = "/w/web" })
  recent.add(envs[2], { id = "p8", title = "infra" })
  recent.add(LOCAL, { id = "p2", title = "api" })
  T.eq(#recent.load(), 3, "only 3 kept")
  local calls = {}
  vim.ui.select = function(items, o, cb)
    table.insert(calls, { prompt = o.prompt, items = vim.tbl_map(o.format_item, items) })
    cb(items[2])
  end
  press("N")
  T.wait(
    function() return vim.api.nvim_buf_get_name(vim.api.nvim_get_current_buf()):match("t3%-new://far/p8$") end,
    "the draft"
  )
  T.eq(#calls, 1, "straight to the draft")
  T.eq(calls[1].prompt, "New thread")
  T.eq(calls[1].items, {
    "↺ api · here",
    "↺ infra · box",
    "↺ web · here  /w/web",
    "here (this machine)",
    "box",
    "old  — unreachable: no route",
  })
  T.eq(#fake:got("projects"), 0)
  -- a launch puts its pair first
  fake:on("launch", function() return { key = "far:t-new" } end)
  vim.api.nvim_buf_set_lines(0, 0, -1, false, { "go" })
  vim.cmd("stopinsert")
  vim.cmd("write")
  T.wait(function() return app.current == "far:t-new" end, "launched")
  T.eq(vim.tbl_map(function(r) return r.env .. "/" .. r.project end, recent.load()), { "far/p8", "L/p2", "L/p1" })
end)

T.test("n with one reachable machine still shows the list when it has a recent pair", function()
  local fake = start_app({}, { LOCAL })
  require("t3.recent").add(LOCAL, { id = "p1", title = "web" })
  fake:on("projects", function() return { projects = { { id = "p2", title = "api" } } } end)
  local calls = {}
  vim.ui.select = function(items, o, cb)
    table.insert(calls, { prompt = o.prompt, items = vim.tbl_map(o.format_item, items) })
    cb(items[#items])
  end
  press("N")
  T.wait(function() return #calls == 2 end, "list, then projects")
  T.eq(calls[1].items, { "↺ web · here", "here (this machine)" })
  T.eq(calls[2].prompt, "Project on here")
end)

-- ── following, viewing, focus, questions ────────────────────────────────────

T.test("only the last t3_max_followed threads stay followed; showing an evicted one replays it", function()
  vim.g.t3_max_followed = 2
  local fake =
    start_app({ row("a", "idle", { age = 1 }), row("b", "idle", { age = 2 }), row("c", "idle", { age = 3 }) })
  fake:on("thread.open", function(p, conn)
    vim.schedule(
      function()
        conn:event("item", { key = p.key, seq = 1, item = { type = "assistant_message", text = "line of " .. p.key } })
      end
    )
  end)
  app.open("L:a")
  local a = t3._chats()["L:a"]
  T.wait(function() return T.lines(a.tbuf)[1] == "line of L:a" end, "a's line")
  app.open("L:b")
  T.eq(#fake:got("thread.close"), 0)
  app.open("L:c")
  T.wait(function() return #fake:got("thread.close") == 1 end, "an eviction")
  T.eq(last(fake, "thread.close"), { key = "L:a" })
  T.eq(app.lru, { "L:c", "L:b" })
  T.ok(vim.api.nvim_buf_is_valid(a.tbuf) and vim.api.nvim_buf_is_valid(a.ibuf), "buffers kept")
  -- the list colours followed threads only
  T.ok(app.open_keys()["L:b"] and not app.open_keys()["L:a"])
  app.open("L:a")
  T.wait(function() return #fake:got("thread.close") == 2 end, "b evicted")
  T.eq(last(fake, "thread.close"), { key = "L:b" })
  local opens = vim.tbl_filter(function(f) return f.params.key == "L:a" end, fake:got("thread.open"))
  T.eq(#opens, 2, "followed again")
  T.eq(opens[2].params.since, nil, "a full replay")
  T.wait(function() return vim.deep_equal(T.lines(a.tbuf), { "line of L:a", "", "" }) end, "replayed once")
end)

T.test("viewing follows focus: the chat's key in its windows, null elsewhere and when Neovim loses focus", function()
  local fake = start_app({ row("a", "idle") })
  local function views()
    return vim.tbl_map(function(f) return f.params end, fake:got("viewing"))
  end
  T.wait(function() return #views() > 0 end, "a first viewing")
  T.eq(views()[#views()], { focused = false })
  app.open("L:a")
  T.wait(function() return vim.deep_equal(views()[#views()], { key = "L:a", focused = true }) end, "the reply focused")
  vim.api.nvim_set_current_win(app.chat_win)
  T.sleep(30)
  T.eq(views()[#views()], { key = "L:a", focused = true }, "the chat window counts too")
  local n = #views()
  vim.api.nvim_set_current_win(app.list_win)
  T.wait(function() return #views() == n + 1 end, "the list")
  T.eq(views()[#views()], { focused = false })
  vim.api.nvim_set_current_win(app.reply_win)
  T.wait(function() return views()[#views()].key == "L:a" end, "back")
  vim.api.nvim_exec_autocmds("FocusLost", {})
  T.wait(function() return views()[#views()].focused == false end, "focus lost")
  T.eq(views()[#views()], { key = "L:a", focused = false }, "still on screen, unfocused")
  vim.api.nvim_exec_autocmds("FocusGained", {})
  T.wait(function() return views()[#views()].focused == true end, "focus gained")
  T.eq(views()[#views()], { key = "L:a", focused = true })
  -- no repeats while nothing changes
  n = #views()
  vim.api.nvim_exec_autocmds("BufEnter", {})
  T.sleep(30)
  T.eq(#views(), n)
end)

T.test("a focus event shows the thread with its reply focused, and asks when it needs you", function()
  local fake = start_app({ row("a", "idle"), row("q", "needs_you") })
  local conn = fake:last()
  conn:event("focus", { key = "L:a", seq = 1 })
  T.wait(function() return app.current == "L:a" end, "a shown")
  T.eq(vim.api.nvim_get_current_win(), app.reply_win)
  T.eq(#fake:got("questions"), 0)
  vim.cmd("stopinsert")
  local asked
  fake:on("questions", function(p, c)
    vim.schedule(
      function()
        c:event("questions", {
          key = p.key,
          seq = 9,
          requests = {
            {
              request_id = "r1",
              questions = {
                { id = "q1", question = "Which?", options = { { label = "This" }, { label = "That" } } },
              },
            },
          },
        })
      end
    )
  end)
  vim.ui.select = function(items, _, cb)
    asked = items
    cb("That")
  end
  conn:event("focus", { key = "L:q", seq = 1 })
  T.wait(function() return last(fake, "answer") end, "the answer")
  T.eq(app.current, "L:q")
  T.eq(asked, { "This", "That", "Other…" })
  T.eq(last(fake, "answer"), { key = "L:q", request_id = "r1", answers = { q1 = "That" } })
  -- focus for a followed thread comes through its chat: the same
  conn:event("focus", { key = "L:a", seq = 2 })
  T.wait(function() return app.current == "L:a" end, "a again")
end)

T.test("the shown thread turning needs_you asks, unless you are typing in its reply", function()
  local fake = start_app({ row("a", "running") })
  fake:on("thread.open", function(p, conn)
    vim.schedule(
      function() conn:event("state", { key = p.key, seq = 1, state = "running", glyph = "●", label = "WORKING" }) end
    )
  end)
  local chat = app.open("L:a", { insert = false })
  T.wait(function() return chat.status and chat.status.state == "running" end, "running")
  local conn = fake:last()
  conn:event("state", { key = "L:a", seq = 2, state = "needs_you", glyph = "◆", label = "NEEDS YOU" })
  T.wait(function() return #fake:got("questions") == 1 end, "asked")
  -- now typing: no questions, a hint in the reply's bar
  conn:event("state", { key = "L:a", seq = 3, state = "running", glyph = "●", label = "WORKING" })
  T.wait(function() return chat.status.state == "running" end, "running again")
  vim.api.nvim_set_current_win(app.reply_win)
  -- insert mode in the reply (headless -l has no main loop to stay in insert mode: as it
  -- reads it, with the mode stubbed)
  local real_mode = vim.api.nvim_get_mode
  vim.api.nvim_get_mode = function() return { mode = "i", blocking = false } end
  local ok, err = pcall(function()
    conn:event("state", { key = "L:a", seq = 4, state = "needs_you", glyph = "◆", label = "NEEDS YOU" })
    T.wait(function() return chat.ask_hint end, "the hint")
  end)
  vim.api.nvim_get_mode = real_mode
  if not ok then error(err) end
  T.eq(#fake:got("questions"), 1, "not asked while typing")
  T.match(vim.wo[app.reply_win].winbar, "question: A / :T3Answer")
  -- leaving needs_you clears it
  conn:event("state", { key = "L:a", seq = 5, state = "running", glyph = "●", label = "WORKING" })
  T.wait(function() return not chat.ask_hint end, "cleared")
  chat_mod.redraw_bars(chat)
  T.ok(not vim.wo[app.reply_win].winbar:find("question"), "the bar is back")
  vim.cmd("stopinsert")
end)

T.test("asked twice for the same request (a replay of its states): one form, gone once answered", function()
  local fake = start_app({ row("a", "needs_you") })
  local states = { "running", "needs_you", "running", "needs_you" }
  fake:on("thread.open", function(p, conn)
    vim.schedule(function()
      for i, st in ipairs(states) do
        conn:event("state", { key = p.key, seq = i, state = st, glyph = "", label = st })
      end
    end)
  end)
  fake:on("questions", function(p, c)
    vim.schedule(
      function()
        c:event("questions", {
          key = p.key,
          seq = 9,
          requests = {
            {
              request_id = "r1",
              questions = {
                { id = "q1", question = "Which?", options = { { label = "This" }, { label = "That" } } },
              },
            },
          },
        })
      end
    )
  end)
  local function forms()
    return vim.tbl_filter(
      function(w) return vim.api.nvim_buf_get_name(vim.api.nvim_win_get_buf(w)):match("^t3://answer%-form/") ~= nil end,
      vim.api.nvim_list_wins()
    )
  end
  app.open("L:a", { focus = "chat" })
  T.wait(function() return #fake:got("questions") == 2 end, "asked twice")
  T.wait(function() return #forms() == 1 end, "a form")
  T.sleep(50)
  T.eq(#forms(), 1, "only one")
  local w = forms()[1]
  local buf = vim.api.nvim_win_get_buf(w)
  local ls = vim.api.nvim_buf_get_lines(buf, 0, -1, false)
  for i, l in ipairs(ls) do
    if l == "- [ ] That" then vim.api.nvim_buf_set_lines(buf, i - 1, i, false, { "- [x] That" }) end
  end
  vim.api.nvim_set_current_win(w)
  vim.cmd("write")
  T.wait(function() return last(fake, "answer") end, "the answer")
  T.eq(last(fake, "answer"), { key = "L:a", request_id = "r1", answers = { q1 = "That" } })
  T.sleep(50)
  T.eq(#forms(), 0, "no form left")
  T.eq(#fake:got("answer"), 1)
end)

T.test("need_login: the list says so, and :T3Login signs in", function()
  local fake = setup()
  fake:on(
    "list.sub",
    function()
      return nil, { code = -32001, message = "T3 refused t3code-nvim's sign-in", data = { kind = "need_login" } }
    end
  )
  app.start()
  T.wait(function() return list.need_login end, "need_login")
  T.eq(list.footer[1][1], " not signed in — :T3Login")
  local marks = vim.api.nvim_buf_get_extmarks(list.buf, -1, 0, -1, { details = true })
  local virt = {}
  for _, m in ipairs(marks) do
    for _, vl in ipairs(m[4].virt_lines or {}) do
      table.insert(virt, vl[1][1])
    end
  end
  T.ok(vim.tbl_contains(virt, " not signed in — :T3Login"), vim.inspect(virt))
  fake:on("list.sub", function(_, conn)
    vim.schedule(function() conn:event("threads", { full = { row("a", "idle") } }) end)
  end)
  vim.cmd("T3Login")
  T.wait(function() return #fake:got("login") == 1 end, "login")
  T.wait(function() return #fake:got("list.sub") == 2 end, "signed in: the list subscribes again")
  T.wait(function() return list.line_of("L:a") end, "the rows")
  T.ok(not list.need_login, "cleared")
end)

T.test("machines still loading: shown in the footer, not offered for N", function()
  local loading = { id = "far", label = "box", ["local"] = false, loading = true }
  local fake = start_app({ row("a", "idle") }, { LOCAL, loading })
  T.ok(
    vim.tbl_contains(vim.tbl_map(function(f) return f[1] end, list.footer), " … box: loading"),
    vim.inspect(list.footer)
  )
  fake:on("projects", function() return { projects = { { id = "p1", title = "web" } } } end)
  local prompts = {}
  vim.ui.select = function(items, o, cb)
    table.insert(prompts, o.prompt)
    cb(nil)
  end
  press("N")
  T.wait(function() return #prompts == 1 end, "a prompt")
  T.eq(prompts, { "Project on here" }, "one machine usable: no machine picker")
end)

T.test("the list redraws on a timer while shown, and the timer stops when it isn't", function()
  local old = list.tick_ms
  list.tick_ms = 40
  local ok, err = pcall(function()
    start_app({ row("a", "idle", { extra = { snoozedUntil = iso(NOW + 60) } }) })
    T.ok(list.ticking(), "ticking")
    list.rows["L:a"].state = "idle"
    T.match(T.lines(list.buf)[2], "zz")
    -- time passes: the snooze ends and the age grows without any event
    local real = list.now
    list.now = function() return NOW + 120 end
    T.wait(function() return not T.lines(list.buf)[2]:find("zz") end, "redrawn")
    T.match(T.lines(list.buf)[2], "· 3m$")
    list.now = real
    vim.cmd("tabclose")
    T.wait(function() return not list.ticking() end, "stopped")
  end)
  list.tick_ms = old
  if not ok then error(err) end
end)

T.test("a needs_you thread you aren't looking at gets a hint, not a picker", function()
  local fake = start_app({ row("a", "running") })
  fake:on("thread.open", function(p, conn)
    vim.schedule(
      function() conn:event("state", { key = p.key, seq = 1, state = "running", glyph = "●", label = "WORKING" }) end
    )
  end)
  local chat = app.preview("L:a")
  T.wait(function() return chat.status and chat.status.state == "running" end, "running")
  T.eq(vim.api.nvim_get_current_win(), app.list_win)
  fake:last():event("state", { key = "L:a", seq = 2, state = "needs_you", glyph = "◆", label = "NEEDS YOU" })
  T.wait(function() return chat.ask_hint end, "the hint")
  T.eq(#fake:got("questions"), 0)
  T.match(vim.wo[app.reply_win].winbar, "question")
end)

T.test("a reconnect subscribes the list again", function()
  local fake, c = start_app({ row("a", "idle") })
  T.eq(#fake:got("list.sub"), 1)
  fake:last():close()
  T.wait(function() return #fake:got("list.sub") == 2 end, "re-sub", 8000)
  T.eq(c.state, "up")
end)

T.test("closed windows come back when a thread is opened", function()
  start_app({ row("a", "idle") })
  vim.api.nvim_win_close(app.reply_win, true)
  vim.api.nvim_win_close(app.chat_win, true)
  local chat = app.open("L:a")
  T.ok(vim.api.nvim_win_is_valid(app.chat_win) and vim.api.nvim_win_is_valid(app.reply_win))
  T.eq(vim.api.nvim_win_get_buf(app.chat_win), chat.tbuf)
  T.eq(vim.api.nvim_win_get_buf(app.reply_win), chat.ibuf)
  T.eq(vim.api.nvim_win_get_height(app.reply_win), 8)
end)

T.test("t inside Zellij switches this client to the thread's session; :T3Term finds the thread", function()
  local term = require("t3.term")
  local fake = start_app({ row("a", "idle"), row("b", "idle") })
  fake:on("term.open", function(p) return { session = "t3@here-" .. p.key:sub(3), created = false, attach = "x" } end)
  local ran = {}
  vim.env.SSH_AUTH_SOCK = nil
  local real_system, real_in = term.system, term.in_zellij
  term.system = function(cmd, cb)
    table.insert(ran, cmd)
    cb({ code = 0 })
  end
  term.in_zellij = function() return true end
  local ok, err = pcall(function()
    goto_key("L:b")
    press("t")
    T.wait(function() return #ran == 1 end, "switch-session")
    T.eq(ran[1], { "zellij", "action", "switch-session", "t3@here-b" })
    -- :T3Term <thread id> on this machine, and <env>:<thread>
    vim.cmd("T3Term a")
    T.wait(function() return #ran == 2 end, ":T3Term a")
    T.eq(last(fake, "term.open"), { key = "L:a" })
    vim.env.SSH_AUTH_SOCK = "/run/agent.sock"
    vim.cmd("T3Term L:b")
    T.wait(function() return #ran == 3 end, ":T3Term L:b")
    T.eq(last(fake, "term.open"), { key = "L:b", ssh_auth_sock = "/run/agent.sock" }, "the agent goes along")
    vim.env.SSH_AUTH_SOCK = nil
    -- in the list without an argument: the row under the cursor
    vim.api.nvim_set_current_win(app.list_win)
    goto_key("L:a")
    vim.cmd("T3Term")
    T.wait(function() return #ran == 4 end, ":T3Term in the list")
    T.eq(ran[4], { "zellij", "action", "switch-session", "t3@here-a" })
    -- a failed switch says so
    term.system = function(cmd, cb)
      table.insert(ran, cmd)
      cb({ code = 1, stderr = "no such session" })
    end
    press("t")
    T.wait(function() return T.notified(notes, "no such session") end, "the failure")
    -- the daemon's errors are shown
    fake:on(
      "term.open",
      function() return nil, { code = -32000, message = "zellij could not create it", data = { kind = "transport" } } end
    )
    press("t")
    T.wait(function() return T.notified(notes, "zellij could not create it") end, "the error")
  end)
  term.system, term.in_zellij = real_system, real_in
  if not ok then error(err, 0) end
end)

T.test("term.key_of: keys, thread ids on the chat's or this machine", function()
  local term = require("t3.term")
  local envs = { { id = "L", ["local"] = true }, { id = "R" } }
  T.eq(term.key_of("R:th:1", envs, nil), "R:th:1")
  T.eq(term.key_of("th:1", envs, nil), "L:th:1")
  T.eq(term.key_of("th", envs, "R"), "R:th")
  T.eq(term.key_of("th", {}, nil), "th")
end)

T.run()
