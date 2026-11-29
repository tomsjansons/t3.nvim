-- The reply buffer: a normal buffer (acwrite) under the transcript; :w sends it.
--
-- Attachments live in the reply as markdown image lines: ![name](path). Visible, deletable,
-- movable like any text; on :w they're taken out of the message and sent as files
-- (`send{files = {{path, name}}}`). A message that is just `/word` is a slash command.
local proto = require("t3.proto")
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

--- Save the clipboard's image (if it holds one) to /tmp/t3code-nvim and attach it. Returns true if it did.
function R.paste_image(chat)
  local wayland = vim.env.WAYLAND_DISPLAY and vim.fn.executable("wl-paste") == 1
  local list = wayland and { "wl-paste", "--list-types" } or { "xclip", "-selection", "clipboard", "-t", "TARGETS", "-o" }
  if vim.fn.executable(list[1]) == 0 then return false end
  local types = vim.fn.systemlist(list)
  local mime
  for _, want in ipairs({ "image/png", "image/jpeg", "image/webp", "image/gif" }) do
    if vim.tbl_contains(types, want) then mime = want; break end
  end
  if not mime then return false end
  vim.fn.mkdir("/tmp/t3code-nvim", "p")
  local path = string.format("/tmp/t3code-nvim/paste-%s-%04d.%s", os.date("%H%M%S"), math.random(9999),
    (mime:match("/(%w+)"):gsub("jpeg", "jpg")))
  local get = wayland and { "wl-paste", "--no-newline", "--type", mime } or { "xclip", "-selection", "clipboard", "-t", mime, "-o" }
  local cmd = table.concat(vim.tbl_map(vim.fn.shellescape, get), " ") .. " > " .. vim.fn.shellescape(path)
  vim.fn.system({ "sh", "-c", cmd })
  if vim.fn.getfsize(path) <= 0 then return false end
  R.add_attachment(chat, path, "pasted image")
  return true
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
--- fails and nothing was typed since, the draft comes back.
function R.on_write(chat, command)
  local lines = vim.api.nvim_buf_get_lines(chat.ibuf, 0, -1, false)
  local text, files = R.split(lines)
  vim.bo[chat.ibuf].modified = false
  if text == "" and #files == 0 then return end
  if chat.closed then return vim.notify("t3: this chat was closed; :T3 to open it again", vim.log.levels.WARN) end
  local slash = #files == 0 and text:match("^/(%w+)%s*$")
  if slash then
    command(slash, chat)
  elseif not chat.key then
    return vim.notify("t3: not connected to the thread yet", vim.log.levels.WARN)
  else
    chat.client:request("send", { key = chat.key, text = text, files = #files > 0 and files or nil }, function(err)
      if not err then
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
    end)
  end
  vim.api.nvim_buf_set_lines(chat.ibuf, 0, -1, false, { "" })
  vim.bo[chat.ibuf].modified = false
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
    if not R.paste_image(holder) then vim.api.nvim_feedkeys(vim.keycode("<C-v>"), "n", false) end
  end, { buffer = buf, desc = "T3: paste clipboard image (else literal insert)" })
  return buf
end

--- Make the reply buffer, in an 8-row split below unless `in_window` is false.
function R.create(chat, command, in_window)
  if in_window ~= false then vim.cmd("botright 8split") end
  R.make_buffer(chat, "t3-reply://" .. (chat.key or chat.thread), function() R.on_write(chat, command) end)
  if in_window ~= false then
    vim.api.nvim_win_set_buf(0, chat.ibuf)
    R.setup_win(vim.api.nvim_get_current_win())
  end
  return chat.ibuf
end

return R
