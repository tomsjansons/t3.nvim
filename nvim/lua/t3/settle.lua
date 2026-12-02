-- Settle a thread (`s` in the list, :T3Settle). When T3 refuses, say why in plain words; when
-- stopping the thread would clear the way (it is running, or has background agents, commands or
-- a scheduled wakeup), offer "Stop and settle": stop it, then settle again until T3 takes it.
local proto = require("t3.proto")

local S = {}

S.STOP_AND_SETTLE = "Stop and settle"
S.LEAVE = "Leave it running"

--- Between settle attempts after a stop, and how many (the stop lands asynchronously).
S.retry_ms = 1000
S.retries = 10

--- T3's settle refusals (it sends no code, only this wording): what to tell the user, and
--- whether a stop clears it.
S.BLOCKERS = {
  {
    text = "settling would end them",
    stop = true,
    why = "it still has background agents or commands running (a monitor, a scheduled wakeup, a subagent), and settling would end them",
  },
  { text = "is still running. Stop it", stop = true, why = "it is still running" },
  {
    text = "is waiting on an approval or question",
    stop = false,
    why = "it is waiting on an approval or a question: answer it first (A / :T3Answer)",
  },
  {
    text = "has a queued message",
    stop = false,
    why = "it has a queued message: send it or take it off the queue first",
  },
}

--- The blocker an error from `settle` names, or nil.
function S.blocker(err)
  local msg = type(err) == "table" and tostring(err.message or err.msg or "") or ""
  for _, b in ipairs(S.BLOCKERS) do
    if msg:find(b.text, 1, true) then return b end
  end
  return nil
end

local function fail(what, err) vim.notify("t3: " .. what .. ": " .. proto.message_for(err), vim.log.levels.ERROR) end

local function name_of(title) return (title and title ~= "") and ("“" .. title .. "”") or "this thread" end

--- Settle again after a stop, until T3 takes it (or stops naming a blocker a stop clears).
local function settle_after_stop(c, key, name, left)
  c:request("settle", { key = key }, function(err)
    if not err then return end
    local b = S.blocker(err)
    if b and b.stop and left > 0 then
      return vim.defer_fn(function() settle_after_stop(c, key, name, left - 1) end, S.retry_ms)
    end
    if b then
      return vim.notify("t3: stopped " .. name .. ", but T3 still won't settle it: " .. b.why, vim.log.levels.WARN)
    end
    fail("settle", err)
  end)
end

--- Settle `key` through client `c`. `title` names it in the messages.
function S.settle(c, key, title)
  c:request("settle", { key = key }, function(err)
    if not err then return end
    local b = S.blocker(err)
    if not b then return fail("settle", err) end
    local name = name_of(title)
    if not b.stop then return vim.notify("t3: can't settle " .. name .. ": " .. b.why, vim.log.levels.WARN) end
    vim.ui.select({ S.STOP_AND_SETTLE, S.LEAVE }, {
      prompt = "Can't settle " .. name .. ": " .. b.why .. ". Stop it and settle?",
    }, function(choice)
      if choice ~= S.STOP_AND_SETTLE then return end
      c:request("stop", { key = key }, function(serr)
        if serr then return fail("stop", serr) end
        settle_after_stop(c, key, name, S.retries)
      end)
    end)
  end)
end

return S
