-- Unsent replies: what you've typed in a thread's reply but not sent is kept on disk
-- (`vim.g.t3_replies_dir`, default stdpath("state")/t3code-nvim/replies, one JSON file per
-- thread key), so it survives closing Neovim and comes back when the thread's chat is made
-- again. Saved shortly after each change and on exit; an empty reply's file goes. While a
-- send is on its way the file stays as it was, so a send that fails (or a Neovim that quits
-- before the answer) doesn't lose the text.
local U = {}

U.SAVE_MS = 400

function U.dir() return vim.g.t3_replies_dir or (vim.fn.stdpath("state") .. "/t3code-nvim/replies") end

local function file_for(key)
  local base = key:gsub("[^%w%-.]", function(ch) return string.format("%%%02X", ch:byte()) end)
  return U.dir() .. "/" .. base .. ".json"
end
U.file_for = file_for

local live = {} -- chat -> true (to save them all on exit)

-- The keys with a reply on disk (for the list's marker): read from the directory once, then
-- kept as files are written and removed here.
local saved = nil -- { dir, keys (key -> true) }

local function key_of_file(name)
  local base = name:match("^(.*)%.json$")
  return base and (base:gsub("%%(%x%x)", function(h) return string.char(tonumber(h, 16)) end))
end

local function saved_keys()
  local dir = U.dir()
  if saved and saved.dir == dir then return saved.keys end
  saved = { dir = dir, keys = {} }
  for name, kind in vim.fs.dir(dir) do
    local key = kind == "file" and key_of_file(name)
    if key then saved.keys[key] = true end
  end
  return saved.keys
end

local function mark(key, has)
  local keys = saved_keys()
  if (keys[key] or false) == has then return end
  keys[key] = has or nil
  vim.schedule(function()
    pcall(function() require("t3.list").redraw() end)
  end)
end

--- The thread keys with an unsent reply (key -> true).
function U.keys() return saved_keys() end

local function lines_of(chat)
  if not (chat.ibuf and vim.api.nvim_buf_is_valid(chat.ibuf)) then return nil end
  return vim.api.nvim_buf_get_lines(chat.ibuf, 0, -1, false)
end

--- Write the chat's reply to disk now (an empty one's file goes). Skipped for a chat with no
--- key yet, a closed one, or one whose send is on its way.
function U.save(chat)
  if chat.unsent_timer then chat.unsent_timer:stop() end
  if not chat.key or chat.closed or chat.sending then return end
  local lines = lines_of(chat)
  if not lines then return end
  local file = file_for(chat.key)
  if vim.trim(table.concat(lines, "\n")) == "" then
    os.remove(file)
    return mark(chat.key, false)
  end
  vim.fn.mkdir(U.dir(), "p")
  local ok, json = pcall(vim.json.encode, { key = chat.key, updated = os.date("!%Y-%m-%dT%H:%M:%SZ"), lines = lines })
  if ok and pcall(vim.fn.writefile, { json }, file) then mark(chat.key, true) end
end

local function save_soon(chat)
  chat.unsent_timer = chat.unsent_timer or vim.uv.new_timer()
  chat.unsent_timer:stop()
  chat.unsent_timer:start(U.SAVE_MS, 0, vim.schedule_wrap(function() U.save(chat) end))
end

--- The saved reply for `key`, if any (a list of lines).
function U.load(key)
  local file = file_for(key)
  if vim.fn.filereadable(file) ~= 1 then return nil end
  local ok, x = pcall(function() return vim.json.decode(table.concat(vim.fn.readfile(file), "\n")) end)
  if ok and type(x) == "table" and type(x.lines) == "table" then return x.lines end
end

--- Put the saved reply back in an empty reply buffer, once the chat knows its key (once per chat).
function U.restore(chat)
  if chat.unsent_restored or not chat.key then return end
  local lines = lines_of(chat)
  if not lines then return end
  chat.unsent_restored = true
  local saved = U.load(chat.key)
  if not saved then return end
  if vim.trim(table.concat(lines, "\n")) ~= "" then return save_soon(chat) end -- typed already: that wins
  vim.api.nvim_buf_set_lines(chat.ibuf, 0, -1, false, saved)
  vim.bo[chat.ibuf].modified = false
  chat.unsent_tick = vim.b[chat.ibuf].changedtick
end

--- Keep the chat's reply on disk as it changes.
function U.attach(chat)
  live[chat] = true
  chat.unsent_tick = vim.b[chat.ibuf].changedtick
  vim.api.nvim_create_autocmd({ "TextChanged", "TextChangedI" }, {
    buffer = chat.ibuf,
    callback = function()
      local tick = vim.b[chat.ibuf].changedtick
      if tick == chat.unsent_tick then return end
      chat.unsent_tick = tick
      save_soon(chat)
    end,
  })
  vim.api.nvim_create_autocmd("BufWipeout", { buffer = chat.ibuf, callback = function() U.detach(chat) end })
end

--- Stop saving the chat's reply (its file stays as last saved).
function U.detach(chat)
  live[chat] = nil
  if chat.unsent_timer then
    pcall(chat.unsent_timer.stop, chat.unsent_timer)
    pcall(chat.unsent_timer.close, chat.unsent_timer)
    chat.unsent_timer = nil
  end
end

--- Save every reply now (on exit).
function U.save_all()
  for chat in pairs(live) do
    pcall(U.save, chat)
  end
end

vim.api.nvim_create_autocmd("VimLeavePre", {
  group = vim.api.nvim_create_augroup("t3.unsent", { clear = true }),
  callback = U.save_all,
})

return U
