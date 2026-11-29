-- End to end: require('t3').open against the real daemon (`t3z serve --foreground`) and a fake
-- T3 (the t3z-mcp `fake_server` example). Needs T3Z_E2E_BIN (the t3z binary) and
-- T3Z_E2E_FAKE (the fake_server binary); run.sh builds both. Skipped without them.
local T = dofile(vim.fn.fnamemodify(debug.getinfo(1, "S").source:sub(2), ":p:h") .. "/helpers.lua")
local client = require("t3.client")
local t3 = require("t3")

local BIN, FAKE = vim.env.T3Z_E2E_BIN, vim.env.T3Z_E2E_FAKE
if not (BIN and FAKE and vim.fn.executable(BIN) == 1 and vim.fn.executable(FAKE) == 1) then
  io.stdout:write("skip test_e2e: set T3Z_E2E_BIN and T3Z_E2E_FAKE (tests/nvim/run.sh does)\n")
  os.exit(0)
end

local procs = {}
T.after_each = function()
  client.set(nil)
  for _, p in ipairs(procs) do pcall(p.kill, p, 15) end
  procs = {}
end

local function iso_now() return os.date("!%Y-%m-%dT%H:%M:%S.000Z") end

local function item(tid, pos, typ, text)
  return { itemId = tid .. "-" .. pos, position = pos, type = typ, status = "completed", text = text }
end

local function write_world(path, items)
  local world = {
    env = "L",
    threads = { { threadId = "t1", title = "e2e thread", status = "completed", latestRunId = "r1",
                  updatedAt = iso_now(), pendingBackgroundTasks = false, projectId = "p1", itemCount = #items } },
    items = { t1 = items },
  }
  vim.fn.writefile({ vim.json.encode(world) }, path)
end

T.test("a thread opened on the real daemon shows its lines and follows new ones", function()
  local dir = T.tmpdir()
  local world = dir .. "/world.json"
  local items = { item("t1", 0, "user_message", "hello from e2e"), item("t1", 1, "assistant_message", "hi there") }
  write_world(world, items)
  vim.fn.writefile({ "tok-e2e" }, dir .. "/token")

  local origin
  local fake = vim.system({ FAKE, "--token", "tok-e2e", "--world", world }, {
    stdin = true,
    stdout = function(_, data) if data and not origin then origin = data:match("(http://%S+)") end end,
  })
  table.insert(procs, fake)
  T.wait(function() return origin end, "the fake's origin")

  local sock = dir .. "/sock"
  local daemon = vim.system({ BIN, "serve", "--foreground", "--socket", sock }, {
    env = {
      T3Z_TEST = "1", T3Z_SERVER_URL = origin, T3Z_TOKEN_FILE = dir .. "/token", T3Z_CACHE_DIR = dir .. "/cache",
      T3Z_T3_SETTINGS = dir .. "/settings.json", T3Z_HOSTS_FILE = dir .. "/hosts.json",
      T3Z_SPOOL_DIR = dir .. "/spool", T3Z_SOCKET = sock,
    },
    stderr = function() end,
  })
  table.insert(procs, daemon)
  T.wait(function() return vim.uv.fs_stat(sock) ~= nil end, "the daemon's socket", 10000)

  -- never spawn: a daemon started from here would not get the fake's environment
  client.set(client.new({ socket = sock, bin = BIN, spawn = false }))
  local notes = T.capture_notify()
  local chat = t3.open({ thread = "t1" }) -- no env: the local machine's, from `status`
  local function has(text)
    for _, l in ipairs(T.lines(chat.tbuf)) do if l:find(text, 1, true) then return true end end
    return false
  end
  T.wait(function() return has("hi there") end, "the transcript", 15000)
  T.eq(chat.key, "L:t1")
  T.ok(has("hello from e2e"), vim.inspect(T.lines(chat.tbuf)))
  T.wait(function() return chat.meta and chat.meta.title == "e2e thread" end, "the meta")

  table.insert(items, item("t1", 2, "assistant_message", "a later line"))
  write_world(world, items)
  T.wait(function() return has("a later line") end, "the live follow", 15000)
  for _, n in ipairs(notes) do
    if n.level == vim.log.levels.ERROR then error("unexpected error: " .. n.msg) end
  end
end)

T.run()
