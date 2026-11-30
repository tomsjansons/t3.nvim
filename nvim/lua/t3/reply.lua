-- The reply buffer: a normal buffer (acwrite) under the transcript; :w sends it.
--
-- Attachments live in the reply as markdown image lines: ![name](path). Visible, deletable,
-- movable like any text; on :w they're taken out of the message and sent as files
-- (`send{files = {{path, name}}}`). A message that is just one of t3code-nvim's own commands
-- (`/answer`, `/stop`, … t3.complete.LOCAL) runs it; any other `/name` (a skill or the
-- provider's slash command) is sent to the agent like any message. Completion (`/`, `@path`,
-- `$skill`) is t3.complete.
local proto = require("t3.proto")
local unsent = require("t3.unsent")
local IMG_LINE = require("t3.chat").IMG_LINE

local R = {}

--- Put an attachment line at the cursor (or the end), leaving an empty line to type on.
function R.add_attachment(chat, path, name)
  name = name or vim.fn.fnamemodify(path, ":t")
  local win = vim.fn.bufwinid(chat.ibuf)
  local row = win ~= -1 and vim.api.nvim_win_get_cursor(win)[1] or vim.api.nvim_buf_line_count(chat.ibuf)
  local cur = vim.api.nvim_buf_get_lines(chat.ibuf, row - 1, row, false)[1] or ""
  local line = "![" .. name .. "](" .. path .. ")"
  if cur == "" then -- fill an empty line, then leave an empty one below for typing
    vim.api.nvim_buf_set_lines(chat.ibuf, row - 1, row, false, { line, "" })
  else
    vim.api.nvim_buf_set_lines(chat.ibuf, row, row, false, { line, "" })
    row = row + 1
  end
  if win ~= -1 then vim.api.nvim_win_set_cursor(win, { row + 1, 0 }) end
end

local IMAGE_EXT = { png = true, jpg = true, jpeg = true, webp = true, gif = true, bmp = true, tif = true,
  tiff = true, avif = true, heic = true, heif = true, jxl = true, svg = true, ico = true }

-- The clipboard tool: wl-paste on Wayland, xclip on X11 (nil if neither is there).
local function clip()
  if vim.env.WAYLAND_DISPLAY and vim.fn.executable("wl-paste") == 1 then
    return {
      types = { "wl-paste", "--list-types" },
      get = function(mime) return { "wl-paste", "--no-newline", "--type", mime } end,
    }
  end
  if vim.fn.executable("xclip") == 1 then
    return {
      types = { "xclip", "-selection", "clipboard", "-t", "TARGETS", "-o" },
      get = function(mime) return { "xclip", "-selection", "clipboard", "-t", mime, "-o" } end,
    }
  end
end

-- Run argv with a timeout (an owner that never answers must not freeze the editor).
local function run(argv, out)
  local cmd = "timeout 5 " .. table.concat(vim.tbl_map(vim.fn.shellescape, argv), " ")
  if out then cmd = cmd .. " > " .. vim.fn.shellescape(out) end
  return vim.fn.systemlist({ "sh", "-c", cmd })
end

-- Image files named by a copied-files offer (text/uri-list, x-special/gnome-copied-files):
-- what file managers, and image viewers that copy the file along with the pixels, put there.
local function copied_files(c, types)
  for _, mime in ipairs({ "text/uri-list", "x-special/gnome-copied-files" }) do
    if vim.tbl_contains(types, mime) then
      local files = {}
      for _, l in ipairs(run(c.get(mime))) do
        local uri = vim.trim(l)
        if uri:match("^file://") then
          local ok, path = pcall(vim.uri_to_fname, uri)
          local ext = ok and path:match("%.([%w]+)$")
          if ext and IMAGE_EXT[ext:lower()] and vim.fn.filereadable(path) == 1 then table.insert(files, path) end
        end
      end
      if #files > 0 then return files end
    end
  end
  return {}
end

-- The image type to fetch: a common one first, else any image/* the owner offers.
local function image_type(types)
  for _, want in ipairs({ "image/png", "image/jpeg", "image/webp", "image/gif" }) do
    if vim.tbl_contains(types, want) then return want end
  end
  for _, t in ipairs(types) do
    if t:match("^image/[%w.+-]+$") then return t end
  end
end

--- Attach the clipboard's image, if it holds one. Image pixels are saved to /tmp/t3code-nvim; copied
--- image files are attached by their path. Returns true if it attached something, false if the
--- clipboard holds no image, or nil and a message if it holds one that couldn't be read.
function R.paste_image(chat)
  local c = clip()
  if not c then return false end
  local types = vim.tbl_map(vim.trim, run(c.types))
  if vim.v.shell_error ~= 0 then return false end
  local mime = image_type(types)
  if mime then
    vim.fn.mkdir("/tmp/t3code-nvim", "p")
    local ext = (mime:match("^image/x%-(%w+)") or mime:match("^image/(%w+)") or "img"):gsub("jpeg", "jpg")
    local path = string.format("/tmp/t3code-nvim/paste-%s-%04d.%s", os.date("%H%M%S"), math.random(9999), ext)
    run(c.get(mime), path)
    if vim.fn.getfsize(path) > 0 then
      R.add_attachment(chat, path, "pasted image")
      return true
    end
    vim.fn.delete(path)
  end
  local files = copied_files(c, types)
  for _, f in ipairs(files) do R.add_attachment(chat, f) end
  if #files > 0 then return true end
  if mime then return nil, "couldn't read the clipboard image (" .. mime .. ")" end
  return false
end

--- Split the reply into its text and its attachments (image lines naming readable files).
--- Returns text, files ({path, name?}).
function R.split(lines)
  local files, keep = {}, {}
  for _, l in ipairs(lines) do
    local name, path = l:match(IMG_LINE)
    if path and vim.fn.filereadable(vim.fn.expand(path)) == 1 then
      table.insert(files, { path = vim.fn.expand(path), name = name ~= "" and name or nil })
    else
      table.insert(keep, l)
    end
  end
  return vim.trim(table.concat(keep, "\n")), files
end

--- :w in the reply: a slash command, or `send`. The buffer is emptied at once; if the send
--- fails and nothing was typed since, the draft comes back. The copy on disk (t3.unsent) stays
--- until the send's answer.
function R.on_write(chat, command)
  local lines = vim.api.nvim_buf_get_lines(chat.ibuf, 0, -1, false)
  local text, files = R.split(lines)
  vim.bo[chat.ibuf].modified = false
  if text == "" and #files == 0 then return end
  if chat.closed then return vim.notify("t3: this chat was closed; :T3 to open it again", vim.log.levels.WARN) end
  local slash = #files == 0 and text:match("^/(%w+)%s*$")
  if slash and not require("t3.complete").is_local[slash] then slash = nil end
  if slash then
    command(slash, chat)
  elseif not chat.key then
    return vim.notify("t3: not connected to the thread yet", vim.log.levels.WARN)
  else
    chat.sending = true
    chat.client:request("send", { key = chat.key, text = text, files = #files > 0 and files or nil }, function(err)
      chat.sending = false
      if not err then
        unsent.save(chat)
        vim.notify("t3: sent" .. (#files > 0 and (" with " .. #files .. " attachment(s)") or ""), vim.log.levels.INFO)
        return
      end
      vim.notify("t3: not sent: " .. proto.message_for(err), vim.log.levels.ERROR)
      if vim.api.nvim_buf_is_valid(chat.ibuf) then
        local now = vim.api.nvim_buf_get_lines(chat.ibuf, 0, -1, false)
        if #now == 1 and now[1] == "" then
          vim.api.nvim_buf_set_lines(chat.ibuf, 0, -1, false, lines)
          vim.bo[chat.ibuf].modified = false
        end
      end
      unsent.save(chat)
    end)
  end
  vim.api.nvim_buf_set_lines(chat.ibuf, 0, -1, false, { "" })
  vim.bo[chat.ibuf].modified = false
  unsent.save(chat)
end

--- The reply window's options.
function R.setup_win(win)
  vim.wo[win].number = false
  vim.wo[win].relativenumber = false
  vim.wo[win].winfixheight = true
end

--- An acwrite markdown buffer whose :w calls on_write, with Ctrl+V pasting a clipboard
--- image as an attachment line (`holder.ibuf` is the buffer). Shared by replies and the new
--- thread's draft.
function R.make_buffer(holder, name, on_write)
  local buf = vim.api.nvim_create_buf(false, false)
  holder.ibuf = buf
  vim.bo[buf].buftype = "acwrite"
  vim.bo[buf].filetype = "markdown"
  vim.bo[buf].bufhidden = "hide"
  pcall(vim.api.nvim_buf_set_name, buf, name)
  vim.bo[buf].modified = false
  vim.api.nvim_create_autocmd("BufWriteCmd", { buffer = buf, callback = on_write })
  -- Ctrl+V: paste a clipboard image as an attachment, else the usual Ctrl+V
  vim.keymap.set("i", "<C-v>", function()
    local ok, err = R.paste_image(holder)
    if err then return vim.notify("t3: " .. err, vim.log.levels.ERROR) end
    if not ok then vim.api.nvim_feedkeys(vim.keycode("<C-v>"), "n", false) end
  end, { buffer = buf, desc = "T3: paste clipboard image (else literal insert)" })
  return buf
end

--- Make the reply buffer, in an 8-row split below unless `in_window` is false.
function R.create(chat, command, in_window)
  if in_window ~= false then vim.cmd("botright 8split") end
  R.make_buffer(chat, "t3-reply://" .. (chat.key or chat.thread), function() R.on_write(chat, command) end)
  require("t3.complete").attach(chat.ibuf, chat)
  unsent.attach(chat)
  unsent.restore(chat) -- no key yet: done once it has one (t3.subscribe)
  if in_window ~= false then
    vim.api.nvim_win_set_buf(0, chat.ibuf)
    R.setup_win(vim.api.nvim_get_current_win())
  end
  return chat.ibuf
end

return R
