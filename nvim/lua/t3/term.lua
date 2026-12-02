-- Terminals: a thread's Zellij session `t3@<machine>-<tag>`, where every pane and tab is a
-- shell on the thread's machine in its worktree (`t` in the list, :T3Term).
--
-- The daemon creates the session in the background (`term.open`); this Neovim then moves its
-- own Zellij client there (`zellij action switch-session`), since only a client's own pane
-- can switch it. Outside Zellij it says what to run instead. The way back to the T3 session:
-- the session manager (Ctrl o w, or your binding), or `zellij attach t3` from a shell.
local proto = require("t3.proto")

local M = {}

--- Runs a command (tests replace it): `cb(result)` with `{ code, stdout, stderr }`.
M.system = function(cmd, cb) return vim.system(cmd, { text = true }, cb) end

--- This Neovim runs in a Zellij pane.
function M.in_zellij() return (vim.env.ZELLIJ or "") ~= "" end

--- Go to (or tell about) the session `term.open` answered with.
function M.show(res)
  local s = res and res.session
  if type(s) ~= "string" or s == "" then
    return vim.notify("t3: terminal: the daemon named no session", vim.log.levels.ERROR)
  end
  if not M.in_zellij() then
    return vim.notify(
      "t3: terminal session " .. s .. " is ready; run: " .. (res.attach or ("zellij attach " .. s)),
      vim.log.levels.INFO
    )
  end
  M.system({ "zellij", "action", "switch-session", s }, function(o)
    if o.code ~= 0 then
      vim.schedule(
        function()
          vim.notify(
            "t3: switching to " .. s .. " failed: " .. vim.trim(o.stderr or "") .. " (run: zellij attach " .. s .. ")",
            vim.log.levels.ERROR
          )
        end
      )
    end
  end)
end

--- Open the thread's terminal session through client `c`.
function M.open(c, key)
  if not key then return vim.notify("t3: no thread here", vim.log.levels.WARN) end
  local sock = vim.env.SSH_AUTH_SOCK
  local params = { key = key, ssh_auth_sock = (sock and sock ~= "") and sock or nil }
  c:request("term.open", params, function(err, res)
    if err then return vim.notify("t3: terminal: " .. proto.message_for(err), vim.log.levels.ERROR) end
    M.show(res)
  end, { timeout_ms = 45000 })
end

--- The key `:T3Term <arg>` means: `<env>:<thread>` when `<env>` is a known machine, else a
--- thread id on `env` (the current chat's machine, else this one).
function M.key_of(arg, envs, env)
  local e = arg:match("^([^:]+):")
  for _, x in ipairs(envs or {}) do
    if e and x.id == e then return arg end
  end
  if not env then
    for _, x in ipairs(envs or {}) do
      if x["local"] then env = x.id end
    end
  end
  if not env then return arg end
  return env .. ":" .. arg
end

return M
