-- End to end: require('t3').open against the real daemon (`t3code-nvim serve --foreground`) and a fake
-- T3 (the t3code-nvim-mcp `fake_server` example). Needs T3CODE_NVIM_E2E_BIN (the t3code-nvim binary) and
-- T3CODE_NVIM_E2E_FAKE (the fake_server binary); run.sh builds both. Skipped without them.
local T = dofile(vim.fn.fnamemodify(debug.getinfo(1, "S").source:sub(2), ":p:h") .. "/helpers.lua")
local client = require("t3.client")
local t3 = require("t3")
local app = require("t3.app")
local list = require("t3.list")
vim.cmd("runtime plugin/t3.lua")

local BIN, FAKE = vim.env.T3CODE_NVIM_E2E_BIN, vim.env.T3CODE_NVIM_E2E_FAKE
if not (BIN and FAKE and vim.fn.executable(BIN) == 1 and vim.fn.executable(FAKE) == 1) then
  io.stdout:write("skip test_e2e: set T3CODE_NVIM_E2E_BIN and T3CODE_NVIM_E2E_FAKE (tests/nvim/run.sh does)\n")
  os.exit(0)
end

local procs = {}
T.after_each = function()
  vim.cmd("stopinsert")
  app.reset()
  for _, chat in pairs(t3._chats()) do
    for _, b in ipairs({ chat.tbuf, chat.ibuf }) do
      if vim.api.nvim_buf_is_valid(b) then pcall(vim.api.nvim_buf_delete, b, { force = true }) end
    end
  end
  client.set(nil)
  for _, p in ipairs(procs) do
    pcall(p.kill, p, 15)
  end
  procs = {}
end

local function iso_now() return os.date("!%Y-%m-%dT%H:%M:%S.000Z") end

local function item(tid, pos, typ, text)
  return { itemId = tid .. "-" .. pos, position = pos, type = typ, status = "completed", text = text }
end

local function write_world(path, items, status)
  local world = {
    env = "L",
    threads = {
      {
        threadId = "t1",
        title = "e2e thread",
        status = status or "completed",
        latestRunId = status == "running" and "r2" or "r1",
        updatedAt = iso_now(),
        pendingBackgroundTasks = false,
        projectId = "p1",
        itemCount = #items,
      },
    },
    items = { t1 = items },
  }
  vim.fn.writefile({ vim.json.encode(world) }, path)
end

local function world_items()
  return { item("t1", 0, "user_message", "hello from e2e"), item("t1", 1, "assistant_message", "hi there") }
end

--- A fake T3 and a real daemon on a socket in a temp dir.
local function start(items, status)
  local dir = T.tmpdir()
  local env = { dir = dir, world = dir .. "/world.json", sock = dir .. "/sock", calls = dir .. "/calls.jsonl" }
  write_world(env.world, items, status)
  vim.fn.writefile({ "tok-e2e" }, dir .. "/token")
  local origin
  local fake = vim.system({ FAKE, "--token", "tok-e2e", "--world", env.world, "--log", env.calls }, {
    stdin = true,
    stdout = function(_, data)
      if data and not origin then origin = data:match("(http://%S+)") end
    end,
  })
  table.insert(procs, fake)
  T.wait(function() return origin end, "the fake's origin")
  env.origin = origin
  function env.daemon()
    os.remove(env.sock .. ".probe")
    local d = vim.system({ BIN, "serve", "--foreground", "--socket", env.sock }, {
      env = {
        T3CODE_NVIM_TEST = "1",
        T3CODE_NVIM_SERVER_URL = origin,
        T3CODE_NVIM_TOKEN_FILE = dir .. "/token",
        T3CODE_NVIM_CACHE_DIR = dir .. "/cache",
        T3CODE_NVIM_T3_SETTINGS = dir .. "/settings.json",
        T3CODE_NVIM_HOSTS_FILE = dir .. "/hosts.json",
        T3CODE_NVIM_SPOOL_DIR = dir .. "/spool",
        T3CODE_NVIM_SOCKET = env.sock,
        T3CODE_NVIM_CONFIG = dir .. "/t3code-nvim.toml",
      },
      stderr = function(_, data)
        if data then env.log = (env.log or "") .. data end
      end,
    })
    table.insert(procs, d)
    return d
  end
  env.d = env.daemon()
  T.wait(function() return vim.uv.fs_stat(env.sock) ~= nil end, "the daemon's socket", 10000)
  -- never spawn: a daemon started from here would not get the fake's environment
  client.set(client.new({ socket = env.sock, bin = BIN, spawn = false, max_backoff_ms = 500 }))
  return env
end

local function count(chat, text)
  local n = 0
  for _, l in ipairs(T.lines(chat.tbuf)) do
    if l:find(text, 1, true) then n = n + 1 end
  end
  return n
end

local function no_errors(notes)
  for _, n in ipairs(notes) do
    if n.level == vim.log.levels.ERROR then error("unexpected error: " .. n.msg) end
  end
end

T.test("a thread opened on the real daemon shows its lines and follows new ones", function()
  local items = world_items()
  local env = start(items)
  local notes = T.capture_notify()
  local chat = t3.open({ thread = "t1" }) -- no env: the local machine's, from `status`
  T.wait(function() return count(chat, "hi there") > 0 end, "the transcript", 15000)
  T.eq(chat.key, "L:t1")
  T.eq(count(chat, "hello from e2e"), 1, vim.inspect(T.lines(chat.tbuf)))
  T.wait(function() return chat.meta and chat.meta.title == "e2e thread" end, "the meta")

  table.insert(items, item("t1", 2, "assistant_message", "a later line"))
  write_world(env.world, items)
  T.wait(function() return count(chat, "a later line") > 0 end, "the live follow", 15000)
  no_errors(notes)
end)

T.test("the thread's notifier pane gets the turn's escapes from the real daemon", function()
  local items = world_items()
  local env = start(items)
  local notes = T.capture_notify()
  local chat = t3.open({ thread = "t1", env = "L", keep = true })
  T.wait(function() return count(chat, "hi there") > 0 end, "the transcript", 15000)
  local out = ""
  local pane = vim.system({ BIN, "notify-pane", "L:t1", "--socket", env.sock }, {
    stdout = function(_, data)
      if data then out = out .. data end
    end,
  })
  table.insert(procs, pane)
  T.wait(function() return out:find("connected", 1, true) end, "the pane to connect", 10000)
  write_world(env.world, items, "running")
  local ok = vim.wait(15000, function() return out:find("\27]133;C\7", 1, true) ~= nil end, 50)
  if not ok then error("no 133;C: " .. vim.inspect(out) .. "\n" .. (env.log or "")) end
  T.ok(out:find("\27]133;A\7\27", 1, true) or out:find("\27]133;A\7", 1, true))
  T.ok(out:find("\27]133;E;t3: e2e thread\7", 1, true), "the turn's label")
  T.ok(out:find("e2e thread", 1, true), "its card")
  no_errors(notes)
end)

T.test("the daemon dies and comes back: the chat reconnects and replays once", function()
  local items = world_items()
  local env = start(items)
  local notes = T.capture_notify()
  local chat = t3.open({ thread = "t1", env = "L" })
  T.wait(function() return count(chat, "hi there") > 0 end, "the transcript", 15000)
  env.d:kill(9)
  env.d:wait()
  T.wait(function() return chat.client.state ~= "up" end, "the drop")
  table.insert(items, item("t1", 2, "assistant_message", "said while it was down"))
  write_world(env.world, items)
  env.d = env.daemon()
  local ok = vim.wait(20000, function() return count(chat, "said while it was down") > 0 end, 50)
  if not ok then
    error(
      "no replay: "
        .. chat.client.state
        .. " "
        .. tostring(chat.client.msg)
        .. "\n"
        .. (env.log or "")
        .. vim.inspect(notes)
        .. vim.inspect(T.lines(chat.tbuf))
    )
  end
  T.eq(chat.client.state, "up")
  T.eq(count(chat, "hi there"), 1, "replayed, not doubled: " .. vim.inspect(T.lines(chat.tbuf)))
  T.eq(count(chat, "hello from e2e"), 1)
  no_errors(notes)
end)

--- The state-changing calls the fake T3 got.
local function fake_calls(env)
  local out = {}
  for _, l in ipairs(vim.fn.filereadable(env.calls) == 1 and vim.fn.readfile(env.calls) or {}) do
    table.insert(out, vim.json.decode(l))
  end
  return out
end

T.test(":T3 shows the fake T3's threads, and S settles through the real daemon", function()
  local env = start(world_items())
  local notes = T.capture_notify()
  vim.cmd("T3")
  T.wait(function() return list.line_of("L:t1") ~= nil end, "the list row", 15000)
  local lines = T.lines(list.buf)
  T.eq(lines[1], " DONE")
  T.match(lines[2], "^ ✓ e2e thr.* proj · %d+s$")
  T.eq(vim.api.nvim_get_current_win(), app.list_win)
  -- <CR> opens it: the chat shows the transcript and has focus
  vim.api.nvim_win_set_cursor(app.list_win, { list.line_of("L:t1"), 0 })
  vim.api.nvim_feedkeys(vim.keycode("<CR>"), "mx", false)
  T.wait(function() return t3._chats()["L:t1"] ~= nil end, "the chat")
  local chat = t3._chats()["L:t1"]
  T.wait(function() return count(chat, "hi there") > 0 end, "the transcript", 15000)
  T.eq(vim.api.nvim_get_current_win(), app.chat_win)
  -- S in the list settles through the real daemon
  vim.api.nvim_set_current_win(app.list_win)
  vim.api.nvim_win_set_cursor(app.list_win, { list.line_of("L:t1"), 0 })
  vim.api.nvim_feedkeys("S", "mx", false)
  T.wait(function()
    for _, c in ipairs(fake_calls(env)) do
      if c.tool == "t3_thread_organize" then return true end
    end
  end, "the settle at the fake", 15000)
  local c = fake_calls(env)[1]
  T.eq({ c.tool, c.args.action, c.args.threadId }, { "t3_thread_organize", "settle", "t1" })
  T.wait(function() return T.notified(notes, "settled: e2e thread") end, "the daemon's note")
  no_errors(notes)
end)

T.run()
