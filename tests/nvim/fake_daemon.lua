-- A fake t3code-nvim daemon in the test's own event loop: a Unix socket server speaking JSON-RPC 2.0
-- JSON lines, answering from canned handlers and recording every frame it got.
--
--   local d = Fake.start(sock, { version = "0.2.0+100" })
--   d:on("thread.open", function(params, conn, id) conn:event("item", {...}) return {} end)
--   d.frames          -- every request received, in order: {conn = n, method, params, id}
--   d:conn(1):raw("…") / :event(method, params) / :close()
--   d:stop()
--
-- Defaults: `hello` is welcomed when its version is the fake's, else refused with a `version`
-- error; `status` answers {version}; `shutdown` answers and stops the server (the socket goes);
-- anything else answers {}. A handler returns a result table, or nil, {code, message, data} for
-- an error, or Fake.NO_REPLY to answer later (conn:reply(id, result)).
local uv = vim.uv or vim.loop

local Fake = {}
Fake.__index = Fake
Fake.NO_REPLY = {}

local Conn = {}
Conn.__index = Conn

function Conn:raw(s)
  if not self.pipe:is_closing() then self.pipe:write(s) end
end

function Conn:send(obj) self:raw(vim.json.encode(obj) .. "\n") end

function Conn:event(method, params) self:send({ jsonrpc = "2.0", method = method, params = params }) end

function Conn:reply(id, result) self:send({ jsonrpc = "2.0", id = id, result = result or vim.empty_dict() }) end

function Conn:error(id, kind, message, code)
  local codes = require("t3.proto").CODES
  self:send({
    jsonrpc = "2.0",
    id = id,
    error = { code = code or codes[kind], message = message, data = { kind = kind } },
  })
end

function Conn:close()
  if not self.pipe:is_closing() then
    self.pipe:read_stop()
    self.pipe:close()
  end
  self.closed = true
end

function Fake.start(path, opts)
  opts = opts or {}
  os.remove(path)
  local self = setmetatable(
    { path = path, version = opts.version or "0.2.0+100", handlers = {}, frames = {}, conns = {}, hellos = {} },
    Fake
  )
  local server = uv.new_pipe(false)
  assert(server:bind(path))
  self.server = server
  server:listen(16, function()
    local pipe = uv.new_pipe(false)
    server:accept(pipe)
    local c = setmetatable({ pipe = pipe, n = #self.conns + 1, buf = "" }, Conn)
    table.insert(self.conns, c)
    pipe:read_start(function(err, data)
      vim.schedule(function()
        if err or not data then return c:close() end
        c.buf = c.buf .. data
        while true do
          local nl = c.buf:find("\n", 1, true)
          if not nl then break end
          local line = c.buf:sub(1, nl - 1)
          c.buf = c.buf:sub(nl + 1)
          self:handle(c, line)
        end
      end)
    end)
  end)
  return self
end

function Fake:on(method, fn) self.handlers[method] = fn end

function Fake:conn(n) return self.conns[n] end

--- The last connection.
function Fake:last() return self.conns[#self.conns] end

--- Requests received with this method.
function Fake:got(method)
  local out = {}
  for _, f in ipairs(self.frames) do
    if f.method == method then table.insert(out, f) end
  end
  return out
end

function Fake:handle(c, line)
  local ok, msg = pcall(vim.json.decode, line, { luanil = { object = true, array = true } })
  if not ok or type(msg) ~= "table" or not msg.method then return end
  table.insert(self.frames, { conn = c.n, method = msg.method, params = msg.params or {}, id = msg.id })
  local h = self.handlers[msg.method]
  local result, err
  if h then
    result, err = h(msg.params or {}, c, msg.id)
    if result == nil and err == nil then result = vim.empty_dict() end
  elseif msg.method == "hello" then
    table.insert(self.hellos, msg.params)
    if msg.params.version ~= self.version then
      err = { code = -32002, message = "daemon is t3code-nvim " .. self.version, data = { kind = "version" } }
    else
      result = { version = self.version, protocol = require("t3.proto").PROTOCOL, pid = self.pid or 1 }
    end
  elseif msg.method == "status" then
    result = {
      version = self.version,
      protocol = require("t3.proto").PROTOCOL,
      pid = self.pid or 1,
      clients = #self.conns,
      followed = 0,
      uptime_secs = 1,
      envs = self.envs or {},
    }
  elseif msg.method == "shutdown" then
    c:reply(msg.id)
    vim.defer_fn(function() self:stop() end, 20)
    return
  else
    result = vim.empty_dict()
  end
  if result == Fake.NO_REPLY or msg.id == nil then return end
  if err then
    c:send({ jsonrpc = "2.0", id = msg.id, error = err })
  else
    c:reply(msg.id, result)
  end
end

--- Stop listening, hang up on everyone and remove the socket.
function Fake:stop()
  for _, c in ipairs(self.conns) do
    c:close()
  end
  if self.server and not self.server:is_closing() then self.server:close() end
  self.stopped = true
  os.remove(self.path)
end

return Fake
