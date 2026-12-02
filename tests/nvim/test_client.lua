-- t3.client against the in-process fake daemon: framing, hello, the version handshake,
-- spawning, reconnects and resuming.
local T = dofile(vim.fn.fnamemodify(debug.getinfo(1, "S").source:sub(2), ":p:h") .. "/helpers.lua")
local Fake = require("fake_daemon")
local client = require("t3.client")
local proto = require("t3.proto")

local FAKE_BIN = T.root .. "/tests/nvim/fake_t3code-nvim.sh"
local live = {} -- clients and fakes to clean up

local function setup(opts)
  opts = opts or {}
  local dir = T.tmpdir()
  local sock = dir .. "/sock"
  local log = dir .. "/t3code-nvim.log"
  vim.env.FAKE_T3CODE_NVIM_LOG = log
  local notes = {}
  local c = client.new(vim.tbl_extend("force", {
    socket = sock,
    bin = FAKE_BIN,
    version = "0.2.0+100",
    idle_close_ms = 0,
    notify = function(msg, level) table.insert(notes, { msg = msg, level = level }) end,
  }, opts.client or {}))
  table.insert(live, c)
  local fake
  if opts.fake ~= false then
    fake = Fake.start(sock, opts.fake)
    table.insert(live, fake)
  end
  return { c = c, fake = fake, sock = sock, dir = dir, log = log, notes = notes }
end

T.after_each = function()
  for _, x in ipairs(live) do
    if x.disconnect then pcall(x.disconnect, x) end
    if x.stop then pcall(x.stop, x) end
  end
  live = {}
end

local function log_lines(path)
  if vim.fn.filereadable(path) == 0 then return {} end
  return vim.fn.readfile(path)
end

T.test("hello says role, version, protocol and the Zellij pane", function()
  vim.env.ZELLIJ_SESSION_NAME, vim.env.ZELLIJ_PANE_ID = "t3nt-s", "7"
  local s = setup()
  local done
  s.c:request("status", nil, function(err, st) done = { err, st } end)
  T.wait(function() return done end, "status")
  T.eq(done[1], nil)
  local h = s.fake.hellos[1]
  T.eq(h.role, "aux")
  T.eq(h.version, "0.2.0+100")
  T.eq(h.protocol, proto.PROTOCOL)
  T.eq(h.zellij, { session = "t3nt-s", pane_id = 7 })
  T.eq(s.fake.frames[1].method, "hello", "hello comes first")
  T.eq(s.c.state, "up")
  vim.env.ZELLIJ_SESSION_NAME, vim.env.ZELLIJ_PANE_ID = nil, nil
end)

T.test("T3CODE_NVIM_ROLE=main and set_role make a main client", function()
  vim.env.T3CODE_NVIM_ROLE = "main"
  local s = setup()
  vim.env.T3CODE_NVIM_ROLE = nil
  T.eq(s.c.role, "main")
  s.c:request("status", nil, function() end)
  T.wait(function() return #s.fake.hellos == 1 end, "hello")
  T.eq(s.fake.hellos[1].role, "main")
  local s2 = setup()
  s2.c:request("status", nil, function() end)
  T.wait(function() return s2.c.state == "up" end, "up")
  s2.c:set_role("main")
  T.wait(function() return #s2.fake.hellos == 2 end, "a second hello")
  T.eq(s2.fake.hellos[2].role, "main")
end)

T.test("frames split across reads and several frames in one read", function()
  local s = setup()
  local got = {}
  s.fake:on("thread.open", function(_, conn, id)
    conn:reply(id)
    local a = vim.json.encode({
      jsonrpc = "2.0",
      method = "item",
      params = { key = "L:t", seq = 2, item = { type = "assistant_message", text = "one двa" } },
    })
    local b = vim.json.encode({
      jsonrpc = "2.0",
      method = "item",
      params = { key = "L:t", seq = 3, item = { type = "assistant_message", text = "three" } },
    })
    local c = vim.json.encode({
      jsonrpc = "2.0",
      method = "state",
      params = { key = "L:t", seq = 4, state = "idle", glyph = "○", label = "IDLE" },
    })
    local all = a .. "\n" .. b .. "\n" .. c .. "\n"
    -- byte-wise cuts, one inside a multibyte character, and two frames in one write
    local cuts = { 7, 40, #a + 3, #a + #b + 10 }
    local from = 1
    for i, cut in ipairs(cuts) do
      local piece = all:sub(from, cut)
      vim.defer_fn(function() conn:raw(piece) end, i * 15)
      from = cut + 1
    end
    vim.defer_fn(function() conn:raw(all:sub(from)) end, 100)
    return Fake.NO_REPLY
  end)
  s.c:open("L:t", { history = 60 }, function(m, p) table.insert(got, { m, p.seq }) end)
  T.wait(function() return #got == 3 end, "three events")
  T.eq(got, { { "item", 2 }, { "item", 3 }, { "state", 4 } })
  T.eq(s.c:last_seq("L:t"), 4)
end)

T.test("unknown and malformed events are ignored", function()
  local s = setup()
  local got = {}
  s.fake:on("thread.open", function(_, conn)
    vim.schedule(function()
      conn:event("brand-new", { key = "L:t", seq = 1 })
      conn:event("item", { key = "L:t", item = { type = "assistant_message", text = "no seq" } })
      conn:event("item", { key = "L:t", seq = 2 })
      conn:raw("not json\n")
      conn:event("item", { key = "L:t", seq = 3, item = { type = "assistant_message", text = "fine" } })
    end)
  end)
  s.c:open("L:t", {}, function(m, p) table.insert(got, p.item.text) end)
  T.wait(function() return #got == 1 end, "the good event")
  T.sleep(50)
  T.eq(got, { "fine" })
end)

T.test("no daemon: t3code-nvim serve --detach is started and the call goes through", function()
  local s = setup({ fake = false })
  local done
  s.c:request("status", nil, function(err, st) done = { err, st } end)
  T.wait(function() return #log_lines(s.log) > 0 end, "a spawn")
  T.eq(log_lines(s.log)[1], "serve --detach --socket " .. s.sock)
  T.eq(done, nil)
  local fake = Fake.start(s.sock)
  table.insert(live, fake)
  T.wait(function() return done end, "status after the spawn", 8000)
  T.eq(done[1], nil)
  T.eq(done[2].version, "0.2.0+100")
end)

T.test("an older daemon is replaced: shutdown{graceful}, respawn, hello again", function()
  local s = setup({ client = { version = "0.2.0+200" }, fake = { version = "0.2.0+100" } })
  local done
  s.c:request("status", nil, function(err, st) done = { err, st } end)
  T.wait(function() return s.fake.stopped end, "the old daemon to stop")
  local sd = s.fake:got("shutdown")
  T.eq(#sd, 1)
  T.eq(sd[1].params, { graceful = true })
  T.wait(function() return #log_lines(s.log) > 0 end, "a spawn")
  local fake2 = Fake.start(s.sock, { version = "0.2.0+200" })
  table.insert(live, fake2)
  T.wait(function() return done end, "the call, on the new daemon", 8000)
  T.eq(done[1], nil)
  T.eq(done[2].version, "0.2.0+200")
  T.eq(s.c.state, "up")
  T.eq(#s.notes, 0, "no fuss")
end)

T.test("a newer daemon: told once to restart Neovim, nothing shut down", function()
  local s = setup({ client = { version = "0.2.0+200" }, fake = { version = "0.2.0+300" } })
  local errs = {}
  s.c:request("status", nil, function(err) table.insert(errs, err) end)
  T.wait(function() return #errs == 1 end, "the call to fail")
  T.eq(errs[1].kind, "version")
  T.eq(s.c.state, "outdated")
  T.eq(#s.fake:got("shutdown"), 0)
  T.eq(#s.notes, 1)
  T.match(
    s.notes[1].msg,
    "^t3: t3code%-nvim was updated: the daemon runs 0%.2%.0%+300, this Neovim speaks for 0%.2%.0%+200 %(.*fake_t3code%-nvim%.sh%); restart Neovim$"
  )
  s.c:request("status", nil, function(err) table.insert(errs, err) end)
  T.eq(#errs, 2)
  T.eq(errs[2].kind, "version")
  T.eq(#s.notes, 1, "only once")
  T.match(s.c:status_text(), "restart Neovim")
end)

T.test("reconnect after EOF: hello again, reopen with since = last seq", function()
  local s = setup()
  local got, status = {}, {}
  s.c:on_status(function(st) table.insert(status, st) end)
  s.fake:on("thread.open", function(p, conn)
    if not p.since then
      vim.schedule(function()
        conn:event("reset", { key = "L:t", seq = 0 })
        conn:event("item", { key = "L:t", seq = 3, item = { type = "assistant_message", text = "a" } })
        conn:event("transition", { key = "L:t", seq = 5, state = "done", label = "b" })
      end)
    else
      vim.schedule(
        function() conn:event("item", { key = "L:t", seq = 6, item = { type = "assistant_message", text = "c" } }) end
      )
    end
  end)
  s.c:open(
    "L:t",
    { history = 60 },
    function(m, p) table.insert(got, m .. ":" .. (p.item and p.item.text or p.label or "")) end
  )
  T.wait(function() return #got == 3 end, "the first replay")
  -- a call in flight when the daemon goes fails
  local failed
  s.fake:on("settle", function() return Fake.NO_REPLY end)
  s.c:request("settle", { key = "L:t" }, function(err) failed = err end)
  T.wait(function() return #s.fake:got("settle") == 1 end, "the settle to arrive")
  s.fake:conn(1):close()
  T.wait(function() return failed end, "the pending call to fail")
  T.eq(failed.kind, "transport")
  T.wait(function() return #got == 4 end, "the resumed event")
  T.eq(got, { "reset:", "item:a", "transition:b", "item:c" })
  local opens = s.fake:got("thread.open")
  T.eq(#opens, 2)
  T.eq(opens[1].params, { key = "L:t", history = 60 })
  T.eq(opens[2].params, { key = "L:t", history = 60, since = 5 })
  T.eq(#s.fake.hellos, 2)
  T.ok(vim.tbl_contains(status, "reconnecting"), vim.inspect(status))
  T.eq(s.c.state, "up")
end)

T.test("daemon restart while away: ENOENT, respawn, replay from the start", function()
  local s = setup()
  local got = {}
  s.c:open("L:t", {}, function(m, p) table.insert(got, p.seq) end)
  T.wait(function() return #s.fake:got("thread.open") == 1 end, "open")
  s.fake:last():event("item", { key = "L:t", seq = 9, item = { type = "assistant_message", text = "x" } })
  T.wait(function() return #got == 1 end, "event")
  s.fake:stop()
  T.wait(function() return #log_lines(s.log) > 0 end, "a spawn")
  local fake2 = Fake.start(s.sock)
  fake2.pid = 2 -- another daemon: its seqs aren't the first one's, so no `since`
  table.insert(live, fake2)
  T.wait(function() return #fake2:got("thread.open") == 1 end, "the reopen", 8000)
  T.eq(fake2:got("thread.open")[1].params.since, nil)
end)

T.test("a connection-wide reset reopens every chat", function()
  local s = setup()
  local got = {}
  s.c:open("L:a", {}, function(m, p) table.insert(got, m) end)
  s.c:open("L:b", {}, function(m, p) table.insert(got, m) end)
  T.wait(function() return #s.fake:got("thread.open") == 2 end, "opens")
  s.fake:last():event("item", { key = "L:a", seq = 4, item = { type = "assistant_message", text = "x" } })
  s.fake:last():event("reset", vim.empty_dict())
  T.wait(function() return #s.fake:got("thread.open") == 4 end, "reopens")
  local since = {}
  for _, f in ipairs(s.fake:got("thread.open")) do
    since[f.params.key] = f.params.since
  end
  T.eq(since, { ["L:a"] = 4 })
end)

T.test("thread.close, and an idle aux client hangs up", function()
  local s = setup({ client = { idle_close_ms = 100 } })
  s.c:open("L:t", {}, function() end)
  T.wait(function() return #s.fake:got("thread.open") == 1 end, "open")
  s.c:close_thread("L:t")
  T.wait(function() return #s.fake:got("thread.close") == 1 end, "close")
  T.eq(s.fake:got("thread.close")[1].params, { key = "L:t" })
  T.wait(function() return s.fake:conn(1).closed end, "the hang-up")
  T.eq(s.c.state, "idle")
  T.sleep(200)
  T.eq(#s.fake.conns, 1, "no reconnect")
end)

T.test("error replies carry kind, message and tool", function()
  local s = setup()
  s.fake:on(
    "send",
    function()
      return nil, { code = -32004, message = "denied", data = { kind = "mode_denied", tool = "t3_thread_send" } }
    end
  )
  s.fake:on("stop", function() return nil, { code = -32601, message = "unknown method" } end)
  local e1, e2
  s.c:request("send", { key = "L:t", text = "x" }, function(err) e1 = err end)
  s.c:request("stop", { key = "L:t" }, function(err) e2 = err end)
  T.wait(function() return e1 and e2 end, "errors")
  T.eq({ e1.kind, e1.message, e1.tool }, { "mode_denied", "denied", "t3_thread_send" })
  T.eq(e2.kind, "bad_request")
end)

T.test("version_of runs --print-version once per binary path and mtime", function()
  local dir = T.tmpdir()
  vim.env.XDG_CACHE_HOME = dir .. "/cache"
  local bin = dir .. "/t3code-nvim"
  vim.fn.writefile({ "#!/bin/sh", "echo x >> " .. dir .. "/calls", "echo 1.2.3+42" }, bin)
  vim.fn.setfperm(bin, "rwxr-xr-x")
  T.eq(client.version_of(bin), "1.2.3+42")
  T.eq(client.version_of(bin), "1.2.3+42")
  T.eq(#vim.fn.readfile(dir .. "/calls"), 1)
  vim.fn.writefile({ "#!/bin/sh", "echo x >> " .. dir .. "/calls", "echo 1.2.4+43" }, bin)
  vim.uv.fs_utime(bin, os.time() + 5, os.time() + 5)
  T.eq(client.version_of(bin), "1.2.4+43")
  T.eq(#vim.fn.readfile(dir .. "/calls"), 2)
  T.ok(vim.fn.filereadable(dir .. "/cache/nvim/t3code-nvim-version.json") == 1, "cached on disk")
  local v, why = client.version_of(dir .. "/missing")
  T.eq(v, nil)
  T.match(why, "no t3code%-nvim binary")
end)

T.test("the version is read once and kept: a rebuild makes this Neovim outdated", function()
  local dir = T.tmpdir()
  vim.env.XDG_CACHE_HOME = dir .. "/cache"
  local bin = dir .. "/t3code-nvim"
  vim.fn.writefile({ "#!/bin/sh", "echo 0.2.0+100" }, bin)
  vim.fn.setfperm(bin, "rwxr-xr-x")
  local s = setup({ client = { version = false, bin = bin } })
  s.c.version = nil
  s.c:request("status", nil, function() end)
  T.wait(function() return s.c.state == "up" end, "up")
  T.eq(s.c.version, "0.2.0+100")
  -- rebuilt (newer) on disk; the daemon restarts as the new build
  vim.fn.writefile({ "#!/bin/sh", "echo 0.2.0+200" }, bin)
  vim.uv.fs_utime(bin, os.time() + 5, os.time() + 5)
  s.fake:stop()
  local fake2 = Fake.start(s.sock, { version = "0.2.0+200" })
  table.insert(live, fake2)
  s.c:open("L:t", {}, function() end)
  T.wait(function() return s.c.state == "outdated" end, "outdated", 8000)
  T.eq(fake2.hellos[1].version, "0.2.0+100", "still the version it was loaded with")
  T.eq(#fake2:got("shutdown"), 0)
end)

T.test("a call made with no daemon fails at its deadline", function()
  local s = setup({ fake = false, client = { spawn = false } })
  local err
  local t0 = vim.uv.now()
  s.c:request("status", nil, function(e) err = e end, { timeout_ms = 150 })
  T.wait(function() return err end, "the failure", 3000)
  T.eq(err.kind, "transport")
  T.ok(vim.uv.now() - t0 < 1000, "at its deadline, not the backoff's")
  T.eq(#s.c.queue, 0)
end)

T.test("an old daemon that refuses to stop: give up, say so", function()
  local s = setup({ client = { version = "0.2.0+200" }, fake = { version = "0.2.0+100" } })
  s.fake:on("shutdown", function() return nil, { code = -32005, message = "busy", data = { kind = "transport" } } end)
  local err
  s.c:request("status", nil, function(e) err = e end)
  T.wait(function() return err end, "the failure")
  T.eq(s.c.state, "down")
  T.match(s.notes[1].msg, "didn't stop for this Neovim's 0%.2%.0%+200")
end)

T.test("a frame near 1 MiB in many pieces arrives; one over it drops the connection", function()
  local s = setup()
  local got
  s.fake:on("thread.open", function(_, conn)
    local big = string.rep("x", 900 * 1024)
    local line = vim.json.encode({
      jsonrpc = "2.0",
      method = "item",
      params = { key = "L:t", seq = 1, item = { type = "assistant_message", text = big } },
    }) .. "\n"
    vim.schedule(function()
      for i = 1, #line, 8192 do
        conn:raw(line:sub(i, i + 8191))
      end
    end)
  end)
  s.c:open("L:t", {}, function(m, p) got = p.item.text end)
  T.wait(function() return got end, "the big frame")
  T.eq(#got, 900 * 1024)
  vim.schedule(function()
    local c = s.fake:conn(1)
    for _ = 1, 140 do
      c:raw(string.rep("y", 8192))
    end
  end)
  T.wait(function() return #s.fake.hellos == 2 end, "a new connection")
end)

T.test("a missing binary: chats keep retrying until it is there", function()
  local dir = T.tmpdir()
  vim.env.XDG_CACHE_HOME = dir .. "/cache"
  local bin = dir .. "/t3code-nvim"
  local s = setup({ client = { bin = bin, max_backoff_ms = 200 } })
  s.c.version = nil
  s.c:open("L:t", {}, function() end)
  T.wait(function() return s.c.state == "down" end, "down")
  T.match(s.notes[1].msg, "no t3code%-nvim binary")
  vim.fn.writefile({ "#!/bin/sh", "echo 0.2.0+100" }, bin)
  vim.fn.setfperm(bin, "rwxr-xr-x")
  T.wait(function() return #s.fake:got("thread.open") == 1 end, "the open", 5000)
  T.eq(#s.notes, 1, "said once")
end)

T.test("the version cache keeps one entry per binary", function()
  local dir = T.tmpdir()
  vim.env.XDG_CACHE_HOME = dir .. "/cache"
  local bin = dir .. "/t3code-nvim"
  vim.fn.writefile({ "#!/bin/sh", "echo 1.0.0+1" }, bin)
  vim.fn.setfperm(bin, "rwxr-xr-x")
  client.version_of(bin)
  vim.uv.fs_utime(bin, os.time() + 9, os.time() + 9)
  client.version_of(bin)
  local disk = vim.json.decode(table.concat(vim.fn.readfile(dir .. "/cache/nvim/t3code-nvim-version.json"), ""))
  T.eq(vim.tbl_count(disk), 1)
end)

T.run()
