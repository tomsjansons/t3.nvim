-- A tiny test harness for headless Neovim: `nvim --headless -u NONE -l tests/nvim/<file>.lua`.
-- T.test(name, fn) registers a test; T.run() runs them all, prints one line each and exits
-- with the number of failures. Tests may wait on the event loop (T.wait).
local T = {}

local here = debug.getinfo(1, "S").source:sub(2)
T.root = vim.fn.fnamemodify(here, ":p:h:h:h")
vim.opt.rtp:prepend(T.root .. "/nvim")
vim.g.t3_images = false
package.path = T.root .. "/tests/nvim/?.lua;" .. package.path

local tests = {}

function T.test(name, fn) table.insert(tests, { name = name, fn = fn }) end

--- Wait until cond() is true (running the event loop), or fail after ms.
function T.wait(cond, what, ms)
  if not vim.wait(ms or 5000, cond, 10) then error("timed out waiting for " .. (what or "a condition"), 2) end
end

--- Let the event loop run for ms.
function T.sleep(ms)
  vim.wait(ms, function() return false end, 10)
end

function T.eq(got, want, what)
  if not vim.deep_equal(got, want) then
    error(string.format("%s\n  want: %s\n  got:  %s", what or "not equal", vim.inspect(want), vim.inspect(got)), 2)
  end
end

function T.ok(v, what)
  if not v then error(what or "expected a true value", 2) end
  return v
end

function T.match(s, pat, what)
  if type(s) ~= "string" or not s:find(pat) then
    error(string.format("%s: %s doesn't match %q", what or "no match", vim.inspect(s), pat), 2)
  end
end

--- A fresh temp dir (short: Unix socket paths are limited to ~108 bytes).
function T.tmpdir()
  local d = vim.fn.trim(vim.fn.system({ "mktemp", "-d", "/tmp/t3nn.XXXXXX" }))
  return d
end

--- Capture vim.notify: returns the list it fills ({msg, level}).
function T.capture_notify()
  local got = {}
  vim.notify = function(msg, level) table.insert(got, { msg = msg, level = level }) end
  return got
end

function T.notified(got, pat)
  for _, n in ipairs(got) do
    if n.msg:find(pat) then return n end
  end
  return nil
end

--- The lines of a buffer.
function T.lines(buf) return vim.api.nvim_buf_get_lines(buf, 0, -1, false) end

--- The windows showing an answer form (t3.ask).
function T.answer_forms()
  return vim.tbl_filter(
    function(w) return vim.api.nvim_buf_get_name(vim.api.nvim_win_get_buf(w)):match("^t3://answer%-form/") ~= nil end,
    vim.api.nvim_list_wins()
  )
end

--- Wait for the answer form, fill it in and :w it. `ticks` are option labels to tick,
--- `others` the text typed after each bare `Other:` line, in order. Returns the form's lines.
function T.answer_form(ticks, others)
  T.wait(function() return #T.answer_forms() == 1 end, "the answer form")
  local w = T.answer_forms()[1]
  local buf = vim.api.nvim_win_get_buf(w)
  local ls = T.lines(buf)
  local n = 0
  for i, l in ipairs(ls) do
    for _, t in ipairs(ticks or {}) do
      if l == "- [ ] " .. t then ls[i] = "- [x] " .. t end
    end
    if l:match("^Other:") then
      n = n + 1
      if (others or {})[n] then ls[i] = "Other: " .. others[n] end
    end
  end
  vim.api.nvim_buf_set_lines(buf, 0, -1, false, ls)
  vim.api.nvim_set_current_win(w)
  vim.cmd("write")
  return ls
end

function T.run()
  local failed = 0
  for _, t in ipairs(tests) do
    -- every test starts in a clean editor: one empty window
    pcall(vim.cmd, "silent! only! | enew!")
    local ok, err = xpcall(t.fn, debug.traceback)
    if ok then
      io.stdout:write("ok   " .. t.name .. "\n")
    else
      failed = failed + 1
      io.stdout:write("FAIL " .. t.name .. "\n" .. tostring(err) .. "\n")
    end
    if T.after_each then pcall(T.after_each) end
  end
  io.stdout:write(string.format("%d passed, %d failed\n", #tests - failed, failed))
  os.exit(failed == 0 and 0 or 1)
end

return T
