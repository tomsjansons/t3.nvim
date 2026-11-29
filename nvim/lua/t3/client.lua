-- The daemon connection: a Unix socket (vim.uv), JSON-RPC 2.0 over JSON lines.
--
--   * requests get ids; their answers call back cb(err, result) (err = {kind, message, tool?});
--   * notifications go to the thread subscription for their `key`, or to the handlers
--     registered for their method;
--   * `hello` first, as role main|aux, with the plugin's t3z version (`t3z serve
--     --print-version`, cached per binary path + mtime) and its Zellij pane;
--   * no daemon (ENOENT / ECONNREFUSED): start `t3z serve --detach` and retry with backoff
--     (at most 8 s between tries);
--   * the daemon hung up: reconnect with backoff, say hello again and reopen every thread with
--     `since` = the last seq seen for it;
--   * a `version` error: if our t3z is newer, ask the old daemon to go (`shutdown{graceful}`)
--     and start ours; if it is older, tell the user once to restart Neovim.
--
-- Mirrors crates/t3z-daemon/src/client.rs.
local proto = require("t3.proto")
local uv = vim.uv or vim.loop

local M = {}

local here = debug.getinfo(1, "S").source:sub(2)
local ROOT = vim.fn.fnamemodify(here, ":p:h:h:h:h") -- nvim/lua/t3/client.lua -> repo root

--- The t3z binary: $T3Z_BIN, the repo's release build, its debug build, or `t3z` on PATH.
function M.bin()
  for _, p in ipairs({ vim.env.T3Z_BIN or "", ROOT .. "/target/release/t3z", ROOT .. "/target/debug/t3z" }) do
    if p ~= "" and vim.fn.executable(p) == 1 then return p end
  end
  return vim.fn.exepath("t3z") ~= "" and vim.fn.exepath("t3z") or "t3z"
end

--- The socket clients and the daemon agree on: $T3Z_SOCKET, else $XDG_RUNTIME_DIR/t3z/sock,
--- else /tmp/t3z-$UID/sock (t3z_daemon::config::socket_path).
function M.socket_path()
  if vim.env.T3Z_SOCKET and vim.env.T3Z_SOCKET ~= "" then return vim.env.T3Z_SOCKET end
  local rt = vim.env.XDG_RUNTIME_DIR
  if rt and rt ~= "" then return rt .. "/t3z/sock" end
  return "/tmp/t3z-" .. uv.getuid() .. "/sock"
end

-- ── the plugin's version ────────────────────────────────────────────────────

local versions = {} -- "<path>\0<mtime>" -> version (this process)

local function version_cache_file()
  return vim.fn.stdpath("cache") .. "/t3z-version.json"
end

--- The version `bin` says hello with: `bin serve --print-version`, cached in memory and in
--- stdpath("cache") per binary path and mtime. nil, why when it can't be read.
function M.version_of(bin)
  local path = vim.fn.exepath(bin) ~= "" and vim.fn.exepath(bin) or bin
  local st = uv.fs_stat(path)
  if not st then return nil, "no t3z binary at " .. path end
  local id = path .. "\0" .. st.mtime.sec .. "." .. (st.mtime.nsec or 0)
  if versions[id] then return versions[id] end
  local file, disk = version_cache_file(), nil
  local ok, data = pcall(function() return vim.json.decode(table.concat(vim.fn.readfile(file), "\n")) end)
  disk = ok and type(data) == "table" and data or {}
  if type(disk[id]) == "string" then
    versions[id] = disk[id]
    return disk[id]
  end
  local res = vim.system({ path, "serve", "--print-version" }, { text = true }):wait(5000)
  local v = res.code == 0 and vim.trim(res.stdout or "") or ""
  if v == "" then return nil, path .. " serve --print-version failed: " .. vim.trim(res.stderr or "") end
  versions[id] = v
  disk[id] = v
  pcall(function()
    vim.fn.mkdir(vim.fn.fnamemodify(file, ":h"), "p")
    vim.fn.writefile({ vim.json.encode(disk) }, file)
  end)
  return v
end

-- ── the connection ──────────────────────────────────────────────────────────

local Client = {}
Client.__index = Client

local function now_ms() return uv.now() end

local function json_params(p)
  if p == nil or (type(p) == "table" and next(p) == nil) then return vim.empty_dict() end
  return p
end

local function absent(err)
  return type(err) == "string" and (err:match("ENOENT") or err:match("ECONNREFUSED")) ~= nil
end

--- A new client. opts (all optional):
---   socket, bin, version (else from `bin`), role ("main" | "aux"; else $T3Z_ROLE, else aux),
---   spawn (false: never start a daemon), timeout_ms (per request, 90 s), max_backoff_ms (8 s),
---   idle_close_ms (aux: hang up this long after the last chat closed; 0 = never; 60 s),
---   notify (function(msg, level); vim.notify).
function M.new(opts)
  opts = opts or {}
  local self = setmetatable({}, Client)
  self.socket = opts.socket or M.socket_path()
  self.bin = opts.bin
  self.version = opts.version
  self.role = opts.role or (vim.env.T3Z_ROLE == "main" and "main" or "aux")
  self.spawn = opts.spawn ~= false
  self.timeout_ms = opts.timeout_ms or 90000
  self.max_backoff_ms = opts.max_backoff_ms or 8000
  self.idle_close_ms = opts.idle_close_ms or 60000
  self.notify = opts.notify or function(msg, level) vim.notify(msg, level) end
  self.state = "idle" -- idle | connecting | up | reconnecting | down | outdated
  self.msg = nil
  self.next_id = 1
  self.pending = {}  -- id -> { cb, timer, method }
  self.queue = {}    -- requests waiting for the hello
  self.subs = {}     -- key -> { params, on_event, last_seq }
  self.handlers = {} -- method -> { fn, … } (events without a key, and every `reset`)
  self.listeners = {} -- fn(state, msg) on status changes
  self.buf = ""
  self.backoff = 50
  self.failing_since = nil
  self.last_spawn = nil
  self.replaced = false -- we already asked an older daemon to go
  self.told_outdated = false
  return self
end

-- ── status ──

function Client:set_state(state, msg)
  if self.state == state and self.msg == msg then return end
  self.state, self.msg = state, msg
  for _, fn in ipairs(self.listeners) do pcall(fn, state, msg) end
end

--- Call fn(state, msg) whenever the connection's state changes.
function Client:on_status(fn)
  table.insert(self.listeners, fn)
end

--- A short winbar text for the connection: "" while up.
function Client:status_text()
  local s = self.state
  if s == "up" or s == "idle" then return "" end
  if s == "connecting" then return "connecting…" end
  if s == "reconnecting" then return "reconnecting…" end
  if s == "outdated" then return "t3z updated: restart Neovim" end
  return "daemon down" .. (self.msg and (": " .. self.msg) or "")
end

-- ── handlers ──

--- Call fn(params, method) for every `method` notification without a key (and every `reset`).
function Client:on(method, fn)
  self.handlers[method] = self.handlers[method] or {}
  table.insert(self.handlers[method], fn)
end

-- ── the socket ──

function Client:write(obj)
  if not self.pipe then return false end
  local ok, line = pcall(vim.json.encode, obj)
  if not ok then return false end
  self.pipe:write(line .. "\n")
  return true
end

function Client:connect()
  if self.pipe or self.state == "outdated" or self.retry_timer then return end
  if self.state ~= "reconnecting" and self.state ~= "down" then self:set_state("connecting") end
  local pipe = uv.new_pipe(false)
  self.pipe = pipe
  self.greeted = false
  self.buf = ""
  pipe:connect(self.socket, vim.schedule_wrap(function(err)
    if self.pipe ~= pipe then return end -- given up on meanwhile
    if err then
      self.pipe = nil
      pcall(pipe.close, pipe)
      if absent(err) then self:maybe_spawn() end
      return self:retry(err)
    end
    pipe:read_start(function(rerr, data)
      vim.schedule(function()
        if self.pipe ~= pipe then return end
        if rerr or not data then return self:lost(rerr or "the daemon hung up") end
        self:feed(data)
      end)
    end)
    self:hello()
  end))
end

--- Start a daemon (at most once a second while retrying), without our ZELLIJ* variables: it
--- outlives the pane that started it.
function Client:maybe_spawn()
  if not self.spawn then return end
  local t = now_ms()
  if self.last_spawn and t - self.last_spawn < 1000 then return end
  self.last_spawn = t
  local env = {}
  for k, v in pairs(vim.fn.environ()) do
    if not k:match("^ZELLIJ") then table.insert(env, k .. "=" .. v) end
  end
  local handle
  handle = uv.spawn(self.bin or M.bin(), {
    args = { "serve", "--detach", "--socket", self.socket },
    env = env,
    detached = true,
  }, function() if handle then handle:close() end end)
  if not handle then self.msg = "can't start " .. (self.bin or M.bin()) end
end

function Client:retry(why)
  self.failing_since = self.failing_since or now_ms()
  local long = now_ms() - self.failing_since >= self.max_backoff_ms
  self:set_state(long and "down" or (self.ever_up and "reconnecting" or "connecting"), long and tostring(why) or nil)
  local wait = self.backoff
  self.backoff = math.min(self.backoff * 2, self.max_backoff_ms)
  local timer = uv.new_timer()
  self.retry_timer = timer
  timer:start(wait, 0, vim.schedule_wrap(function()
    timer:close()
    if self.retry_timer ~= timer then return end
    self.retry_timer = nil
    if self:wanted() then self:connect() else self:set_state("idle") end
  end))
end

--- Whether there is a reason to be connected.
function Client:wanted()
  return self.role == "main" or next(self.subs) ~= nil or #self.queue > 0 or next(self.pending) ~= nil
end

--- The connection dropped: fail what was in flight, then reconnect (if still wanted).
function Client:lost(why)
  local pipe = self.pipe
  self.pipe = nil
  if pipe then
    pcall(pipe.read_stop, pipe)
    pcall(pipe.close, pipe)
  end
  local was_up = self.greeted
  self.greeted = false
  self:fail_pending({ kind = "transport", message = "the daemon hung up" })
  if self.state == "outdated" then return end
  if self.replacing then
    -- the old daemon went as asked: start ours at once
    self.replacing = false
    self.backoff = 50
  end
  if not self:wanted() then return self:set_state("idle") end
  if was_up then self.failing_since = nil end
  self:retry(why)
end

function Client:fail_pending(err)
  local pending = self.pending
  self.pending = {}
  for _, p in pairs(pending) do
    if p.timer then pcall(p.timer.close, p.timer) end
    if p.cb then pcall(p.cb, err) end
  end
end

--- Bytes from the socket: whole lines are frames; a partial line waits for the rest.
function Client:feed(data)
  self.buf = self.buf .. data
  while true do
    local nl = self.buf:find("\n", 1, true)
    if not nl then break end
    local line = self.buf:sub(1, nl - 1)
    self.buf = self.buf:sub(nl + 1)
    if line:match("%S") then self:frame(line) end
  end
  if #self.buf > proto.MAX_FRAME then
    self.buf = ""
    self:lost("a frame over 1 MiB")
  end
end

function Client:frame(line)
  local ok, msg = pcall(vim.json.decode, line, { luanil = { object = true, array = true } })
  if not ok or type(msg) ~= "table" then return end
  if msg.method ~= nil and msg.id == nil then
    return self:dispatch(msg.method, msg.params or {})
  end
  if msg.result ~= nil or msg.error ~= nil then
    local p = msg.id ~= nil and self.pending[msg.id]
    if not p then
      if msg.id == nil and msg.error then
        self.notify("t3: daemon: " .. proto.message_for(proto.error_of(msg.error)), vim.log.levels.WARN)
      end
      return
    end
    self.pending[msg.id] = nil
    if p.timer then pcall(p.timer.close, p.timer) end
    if msg.error then p.cb(proto.error_of(msg.error)) else p.cb(nil, msg.result) end
    self:touch()
  end
end

function Client:dispatch(method, p)
  if not proto.is_event[method] then return end -- a newer daemon's: ignore
  if not proto.valid_event(method, p) and method ~= "reset" then return end
  if method == "reset" and p.key == nil then
    -- the whole connection was reset (overflow): every chat starts over
    for key, sub in pairs(self.subs) do self:send_open(key, sub, true) end
  end
  local sub = p.key and self.subs[p.key]
  if sub then
    if type(p.seq) == "number" and p.seq > (sub.last_seq or 0) and method ~= "reset" then sub.last_seq = p.seq end
    if method == "reset" then sub.last_seq = 0 end
    local ok, err = pcall(sub.on_event, method, p)
    if not ok then self.notify("t3: " .. tostring(err), vim.log.levels.ERROR) end
    return
  end
  do -- no chat here for it (or no key): whoever listens for the method
    for _, fn in ipairs(self.handlers[method] or {}) do
      local ok, err = pcall(fn, p, method)
      if not ok then self.notify("t3: " .. tostring(err), vim.log.levels.ERROR) end
    end
  end
end

-- ── requests ──

function Client:send_now(method, params, cb, timeout_ms)
  local id = self.next_id
  self.next_id = id + 1
  local entry = { cb = cb or function() end, method = method }
  local t = timeout_ms or self.timeout_ms
  if t and t > 0 then
    local timer = uv.new_timer()
    entry.timer = timer
    timer:start(t, 0, vim.schedule_wrap(function()
      pcall(timer.close, timer)
      if self.pending[id] ~= entry then return end
      self.pending[id] = nil
      entry.cb({ kind = "transport", message = "no answer from the daemon (" .. method .. ")" })
    end))
  end
  self.pending[id] = entry
  if not self:write({ jsonrpc = "2.0", id = id, method = method, params = json_params(params) }) then
    self.pending[id] = nil
    if entry.timer then pcall(entry.timer.close, entry.timer) end
    entry.cb({ kind = "bad_request", message = "can't encode " .. method })
  end
end

--- Call `method`; cb(err, result) when it is answered. Before the hello is done, the call
--- waits (and a connection is started). opts: { timeout_ms }.
function Client:request(method, params, cb, opts)
  opts = opts or {}
  if self.state == "outdated" then
    if cb then cb({ kind = "version", message = "t3z was updated; restart Neovim" }) end
    return
  end
  if self.greeted then
    return self:send_now(method, params, cb, opts.timeout_ms)
  end
  table.insert(self.queue, { method = method, params = params, cb = cb, timeout_ms = opts.timeout_ms })
  self:touch()
  self:connect()
end

function Client:flush_queue()
  local q = self.queue
  self.queue = {}
  for _, r in ipairs(q) do self:send_now(r.method, r.params, r.cb, r.timeout_ms) end
end

-- ── hello and the version handshake ──

function Client:hello_params()
  local version = self.version
  if not version then
    local v, why = M.version_of(self.bin or M.bin())
    if not v then return nil, why end
    version = v
  end
  local h = { role = self.role, version = version, protocol = proto.PROTOCOL, pid = uv.os_getpid() }
  local session, pane = vim.env.ZELLIJ_SESSION_NAME, tonumber(vim.env.ZELLIJ_PANE_ID or "")
  if session and session ~= "" and pane then h.zellij = { session = session, pane_id = pane } end
  return h
end

function Client:hello()
  local h, why = self:hello_params()
  if not h then
    self:set_state("down", why)
    self.notify("t3: " .. why, vim.log.levels.ERROR)
    -- nothing to say hello with: no retries until the next call
    local pipe = self.pipe
    self.pipe = nil
    if pipe then pcall(pipe.close, pipe) end
    self:fail_queue({ kind = "transport", message = why })
    return
  end
  self:send_now("hello", h, function(err, welcome)
    if not err then
      self.greeted = true
      self.ever_up = true
      self.welcome = welcome
      self.backoff = 50
      self.failing_since = nil
      self.replaced = false
      self:set_state("up")
      for key, sub in pairs(self.subs) do self:send_open(key, sub, true) end
      self:flush_queue()
      self:touch()
      return
    end
    if err.kind == "version" then return self:version_mismatch(h.version, err) end
    -- anything else: the daemon refused us; try again later
    self:lost(err.message)
  end, 10000)
end

function Client:fail_queue(err)
  local q = self.queue
  self.queue = {}
  for _, r in ipairs(q) do if r.cb then pcall(r.cb, err) end end
end

function Client:version_mismatch(ours, err)
  self:send_now("status", nil, function(_, st)
    local theirs = type(st) == "table" and st.version or ""
    if proto.replaces(ours, theirs) and not self.replaced then
      -- an older daemon: ask it to go; when it hangs up, `lost` starts ours
      self.replaced = true
      self.replacing = true
      self.backoff = 50
      self:send_now("shutdown", { graceful = true }, function() end, 10000)
      return
    end
    if proto.replaces(ours, theirs) then
      self:give_up("down", "the daemon still runs t3z " .. theirs .. " after a restart: " .. err.message)
      return
    end
    self:give_up("outdated", "t3z was updated (the daemon runs " .. theirs .. "); restart Neovim")
  end, 5000)
end

--- Stop: no more reconnects; queued and pending calls fail.
function Client:give_up(state, msg)
  self:set_state(state, msg)
  if not self.told_outdated then
    self.told_outdated = true
    self.notify("t3: " .. (state == "outdated" and "t3z was updated; restart Neovim" or msg),
      state == "outdated" and vim.log.levels.WARN or vim.log.levels.ERROR)
  end
  local pipe = self.pipe
  self.pipe = nil
  self.greeted = false
  if pipe then pcall(pipe.close, pipe) end
  local err = { kind = "version", message = msg }
  self:fail_pending(err)
  self:fail_queue(err)
end

-- ── thread subscriptions ──

function Client:send_open(key, sub, resume)
  local p = vim.deepcopy(sub.params)
  p.key = key
  if resume and (sub.last_seq or 0) > 0 then p.since = sub.last_seq end
  self:send_now("thread.open", p, function(err)
    if err and self.subs[key] == sub then
      pcall(sub.on_event, "error", { key = key, msg = err.message, code = err.kind, tool = err.tool })
    end
  end)
end

--- Follow a thread: on_event(method, params) for each of its events, in order. params:
--- { history?, osc? } as thread.open takes them. One subscription per key.
function Client:open(key, params, on_event)
  local sub = { params = params or {}, on_event = on_event, last_seq = 0 }
  self.subs[key] = sub
  self:touch()
  if self.greeted then self:send_open(key, sub, false) else self:connect() end
  return sub
end

--- Stop following a thread.
function Client:close_thread(key)
  if not self.subs[key] then return end
  self.subs[key] = nil
  if self.greeted then self:send_now("thread.close", { key = key }) end
  self:touch()
end

--- The last seq seen for a key (what a reconnect resumes from).
function Client:last_seq(key)
  return self.subs[key] and self.subs[key].last_seq or nil
end

--- An aux client with nothing open hangs up after idle_close_ms, so the daemon can exit.
function Client:touch()
  if self.idle_timer then
    pcall(self.idle_timer.close, self.idle_timer)
    self.idle_timer = nil
  end
  if self.role == "main" or self.idle_close_ms <= 0 or self:wanted() then return end
  local timer = uv.new_timer()
  self.idle_timer = timer
  timer:start(self.idle_close_ms, 0, vim.schedule_wrap(function()
    pcall(timer.close, timer)
    if self.idle_timer ~= timer then return end
    self.idle_timer = nil
    if not self:wanted() then self:disconnect() end
  end))
end

--- Hang up (a later request connects again).
function Client:disconnect()
  if self.retry_timer then
    pcall(self.retry_timer.close, self.retry_timer)
    self.retry_timer = nil
  end
  local pipe = self.pipe
  self.pipe = nil
  self.greeted = false
  if pipe then
    pcall(pipe.read_stop, pipe)
    pcall(pipe.close, pipe)
  end
  self:fail_pending({ kind = "transport", message = "disconnected" })
  if self.state ~= "outdated" then self:set_state("idle") end
end

--- Change the role (main for the T3 app): reconnects when already connected as another.
function Client:set_role(role)
  if self.role == role then return end
  self.role = role
  if self.pipe then
    self:disconnect()
    self:connect()
  end
end

-- ── the shared client ──

local default

--- The client this Neovim uses (created on first use).
function M.get()
  if not default then default = M.new() end
  return default
end

--- Replace the shared client (tests), or drop it with nil.
function M.set(c)
  if default and default ~= c then pcall(default.disconnect, default) end
  default = c
end

M.Client = Client
return M
