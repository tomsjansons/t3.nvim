-- Inline images in the transcript via the kitty graphics protocol, by direct placement.
--
-- Zellij 0.46 passes kitty graphics through, but not "unicode placeholders", so images can't
-- ride along in the text. Instead: each `![name](path)` line gets blank virtual lines below it
-- (the text is untouched), the image is sent to the terminal once, and after every scroll,
-- resize or redraw all placements are deleted and the visible ones placed again at the screen
-- position of their space. Images only partly on screen are skipped until they fit.
local I = {}

local IMG_LINE = "^%s*!%[(.-)%]%((.-)%)%s*$"
local ns = vim.api.nvim_create_namespace("t3_images")
local cache = {} -- path -> { id, w, h }  (transmitted images)
local placed = {} -- image id -> true      (current placements)
local next_id = 7300
local pending = false

-- cell size in pixels, to keep aspect ratio; override with vim.g.t3_cell = { w, h }
local function cell()
  local c = vim.g.t3_cell or { 9, 19 }
  return c[1], c[2]
end
local MAX_ROWS, MAX_COLS = 18, 100

local function send(s)
  if vim.api.nvim_ui_send then
    pcall(vim.api.nvim_ui_send, s)
  else
    pcall(vim.api.nvim_chan_send, 2, s)
  end
end

local function png_size(data)
  if data:sub(1, 8) ~= "\137PNG\r\n\26\n" then return nil end
  local function u32(i)
    local a, b, c, d = data:byte(i, i + 3)
    return ((a * 256 + b) * 256 + c) * 256 + d
  end
  return u32(17), u32(21)
end

local function jpeg_size(data)
  if data:sub(1, 2) ~= "\255\216" then return nil end
  local i = 3
  while i < #data do
    local marker, len = data:byte(i + 1), data:byte(i + 2) * 256 + data:byte(i + 3)
    if marker >= 0xC0 and marker <= 0xCF and marker ~= 0xC4 and marker ~= 0xC8 and marker ~= 0xCC then
      return data:byte(i + 7) * 256 + data:byte(i + 8), data:byte(i + 5) * 256 + data:byte(i + 6)
    end
    i = i + 2 + len
  end
end

--- Send the file to the terminal once (base64, 4 KiB chunks). Returns { id, w, h } or nil.
local function load(path)
  if cache[path] then return cache[path] end
  local f = io.open(path, "rb")
  if not f then return nil end
  local data = f:read("*a")
  f:close()
  local w, h = png_size(data)
  local fmt = 100 -- kitty decodes PNG itself
  if not w then
    w, h = jpeg_size(data)
    if not w then return nil end
    -- kitty only decodes PNG: convert other formats if ImageMagick is around
    if vim.fn.executable("magick") == 0 then return nil end
    local res = vim.system({ "magick", path, "png:-" }, { text = false }):wait()
    if res.code ~= 0 then return nil end
    data = res.stdout
  end
  next_id = next_id + 1
  local id = next_id
  local b64 = vim.base64.encode(data)
  local parts, n = {}, #b64
  for i = 1, n, 4096 do
    local chunk = b64:sub(i, i + 4095)
    local more = (i + 4096 <= n) and 1 or 0
    local head = (i == 1) and string.format("a=t,f=%d,i=%d,q=2,", fmt, id) or ""
    table.insert(parts, "\27_G" .. head .. "m=" .. more .. ";" .. chunk .. "\27\\")
  end
  send(table.concat(parts))
  cache[path] = { id = id, w = w, h = h }
  return cache[path]
end

--- Size in cells: natural size, shrunk to fit the window width and MAX_ROWS.
local function cells(img, width)
  local cw, ch = cell()
  local cols = math.min(math.ceil(img.w / cw), width - 2, MAX_COLS)
  local rows = math.ceil(cols * cw * img.h / img.w / ch)
  if rows > MAX_ROWS then
    rows = MAX_ROWS
    cols = math.max(1, math.floor(rows * ch * img.w / img.h / cw))
  end
  return math.max(cols, 1), math.max(rows, 1)
end

--- Reserve virtual lines under each image line (sized for the buffer's first window).
local function reserve(buf)
  local win = vim.fn.bufwinid(buf)
  if win == -1 then return end
  local width = vim.api.nvim_win_get_width(win) - vim.fn.getwininfo(win)[1].textoff
  vim.api.nvim_buf_clear_namespace(buf, ns, 0, -1)
  for lnum, line in ipairs(vim.api.nvim_buf_get_lines(buf, 0, -1, false)) do
    local _, path = line:match(IMG_LINE)
    path = path and vim.fn.expand(path)
    if path and vim.fn.filereadable(path) == 1 then
      local img = load(path)
      if img then
        local _, rows = cells(img, width)
        local blank = {}
        for _ = 1, rows do
          table.insert(blank, { { " ", "Normal" } })
        end
        vim.api.nvim_buf_set_extmark(buf, ns, lnum - 1, 0, { virt_lines = blank, id = lnum })
      end
    end
  end
end

local attached = {} -- buf -> true (transcripts with images on)
local dirty = {} -- buf -> true (space to reserve again once it has a window)

--- Delete all placements and place the images that are fully visible, in every attached
--- transcript at once: placing one buffer alone would delete the others' images.
local function place()
  local out = { "\0277" } -- save cursor
  for id in pairs(placed) do
    out[#out + 1] = string.format("\27_Ga=d,d=i,i=%d,q=2\27\\", id)
  end
  placed = {}
  for buf in pairs(attached) do
    for _, win in ipairs(vim.fn.win_findbuf(buf)) do
      local info = vim.fn.getwininfo(win)[1]
      local width = info.width - info.textoff
      local bottom = info.winrow + info.height - 1 -- last screen row of the window (1-based)
      local lines = vim.api.nvim_buf_get_lines(buf, info.topline - 1, info.botline, false)
      for i, line in ipairs(lines) do
        local lnum = info.topline + i - 1
        local _, path = line:match(IMG_LINE)
        path = path and vim.fn.expand(path)
        local img = path and cache[path]
        if img then
          local cols, rows = cells(img, width)
          local pos = vim.fn.screenpos(win, lnum, 1)
          if pos.row > 0 and pos.row + rows <= bottom then
            out[#out + 1] = string.format(
              "\27[%d;%dH\27_Ga=p,i=%d,p=%d,c=%d,r=%d,C=1,q=2\27\\",
              pos.row + 1,
              pos.col,
              img.id,
              win,
              cols,
              rows
            )
            placed[img.id] = true
          end
        end
      end
    end
  end
  out[#out + 1] = "\0278" -- restore cursor
  send(table.concat(out))
end

--- Re-render soon (debounced): after scrolls, resizes, appends, focus changes. One timer for
--- all transcripts, so a refresh of one never swallows another's.
function I.refresh(buf, full)
  if full then dirty[buf] = true end
  if pending then return end
  pending = true
  vim.defer_fn(function()
    pending = false
    for b in pairs(attached) do
      if not vim.api.nvim_buf_is_valid(b) then
        attached[b], dirty[b] = nil, nil
      elseif dirty[b] and vim.fn.bufwinid(b) ~= -1 then
        dirty[b] = nil
        reserve(b)
      end
    end
    vim.cmd("redraw")
    place()
  end, 30)
end

function I.attach(buf)
  attached[buf], dirty[buf] = true, true
  local group = vim.api.nvim_create_augroup("t3_images_" .. buf, { clear = true })
  vim.api.nvim_create_autocmd(
    { "WinScrolled", "WinEnter", "BufWinEnter", "FocusGained" },
    { group = group, callback = function() I.refresh(buf) end }
  )
  vim.api.nvim_create_autocmd(
    { "VimResized", "WinResized" },
    { group = group, callback = function() I.refresh(buf, true) end }
  )
  vim.api.nvim_create_autocmd("BufWipeout", {
    group = group,
    buffer = buf,
    callback = function()
      attached[buf], dirty[buf] = nil, nil
      vim.schedule(function() I.refresh(buf) end) -- its placements go with the next place()
    end,
  })
end

return I
