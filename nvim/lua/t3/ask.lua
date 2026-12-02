-- Answer an agent's questions, then send each request's answers
-- (`answer{key, request_id, answers}`).
--
-- A request is one markdown buffer in a float: a `## N. Header` section per question, the
-- whole question wrapped, its options as `- [ ]` lines with their descriptions, and an
-- `Other:` line to type your own answer after (it may run on over several lines). It is an
-- ordinary buffer, so every motion, text object and insert-mode key works.
--   <Space> / x  tick the option under the cursor (single choice clears the others)
--   <Tab> <S-Tab>  next / previous option      ]] [[  next / previous question
--   :w / <C-s>  send (refuses while a question is unanswered; :w! sends anyway)
--   :q  cancel (the question stays open; A asks it again)
-- `:T3AskDemo [long]` opens it on fake questions.
local proto = require("t3.proto")

local A = {}

local api = vim.api

-- ── helpers ───────────────────────────────────────────────────────────────────

--- Word-wrap `text` (may hold newlines) to `width` columns, `indent` before every line.
local function wrap(text, width, indent)
  indent = indent or ""
  local out = {}
  width = math.max(10, width - #indent)
  for para in ((text or "") .. "\n"):gmatch("(.-)\n") do
    if para:match("^%s*$") then
      table.insert(out, "")
    else
      local lead = para:match("^(%s*)")
      local line = ""
      for word in para:gmatch("%S+") do
        if line == "" then
          line = lead .. word
        elseif vim.fn.strdisplaywidth(line .. " " .. word) <= width then
          line = line .. " " .. word
        else
          table.insert(out, indent .. line)
          line = lead .. word
        end
      end
      table.insert(out, indent .. line)
    end
  end
  while #out > 0 and out[#out] == "" do
    table.remove(out)
  end
  return out
end

local function key_of(q) return q.id or q.question end
local function multi(q) return q.multiSelect or q.multi_select or q.multiple end

local function scratch(name, ft)
  local b = api.nvim_create_buf(false, true)
  vim.bo[b].bufhidden = "wipe"
  if name then
    vim.bo[b].buftype = "acwrite"
    pcall(api.nvim_buf_set_name, b, name)
    -- :q cancels without "No write since last change"
    api.nvim_create_autocmd("QuitPre", { buffer = b, callback = function() vim.bo[b].modified = false end })
  end
  if ft then vim.bo[b].filetype = ft end
  return b
end

local function win_opts(w)
  vim.wo[w].wrap = true
  vim.wo[w].linebreak = true
  vim.wo[w].breakindent = true
  vim.wo[w].number = false
  vim.wo[w].relativenumber = false
  vim.wo[w].signcolumn = "no"
  vim.wo[w].foldcolumn = "0"
  vim.wo[w].spell = false
  vim.wo[w].conceallevel = 2
end

local function close(w)
  if w and api.nvim_win_is_valid(w) then api.nvim_win_close(w, true) end
end

local function map(buf, modes, lhs, fn) vim.keymap.set(modes, lhs, fn, { buffer = buf, nowait = true, silent = true }) end

local function width_for() return math.max(40, math.min(96, vim.o.columns - 8)) end

local function trim(s) return (s:gsub("^%s+", ""):gsub("%s+$", "")) end

-- ── the form ──────────────────────────────────────────────────────────────────

--- The whole request as one editable markdown buffer. `on_done(answers)`, nil if cancelled.
local function form(req, on_done)
  local qs = req.questions or {}
  local W = width_for()
  local lines = {
    "# " .. (#qs == 1 and "1 question" or (#qs .. " questions")),
    "",
  }
  for i, q in ipairs(qs) do
    table.insert(lines, "## " .. i .. ". " .. (q.header or "Question") .. (multi(q) and "  (pick any)" or ""))
    table.insert(lines, "")
    for _, l in ipairs(wrap(q.question or "", W - 4)) do
      table.insert(lines, l)
    end
    table.insert(lines, "")
    for _, o in ipairs(q.options or {}) do
      table.insert(lines, "- [ ] " .. (o.label or ""))
      if o.description and o.description ~= "" then
        for _, l in ipairs(wrap(o.description, W - 4, "      ")) do
          table.insert(lines, l)
        end
      end
    end
    table.insert(lines, (#(q.options or {}) > 0 and "- [ ] " or "") .. "Other: ")
    table.insert(lines, "")
  end

  local buf = scratch("t3://answer-form/" .. tostring(math.random(1e6)), "markdown")
  api.nvim_buf_set_lines(buf, 0, -1, false, lines)
  vim.bo[buf].modified = false
  local H = math.max(10, vim.o.lines - 6)
  local win = api.nvim_open_win(buf, true, {
    relative = "editor",
    width = W,
    height = math.min(H, #lines + 4),
    row = math.max(0, math.floor((vim.o.lines - math.min(H, #lines + 4)) / 2) - 1),
    col = math.floor((vim.o.columns - W) / 2),
    border = "rounded",
    style = "minimal",
    zindex = 50,
    title = " answer ",
    title_pos = "left",
    footer = " <Space>/x tick · <Tab> next option · ]] [[ question · type after Other: · :w send (:w! even if blank) · :q cancel ",
    footer_pos = "right",
  })
  win_opts(win)

  -- section ranges: {first, last} 1-based, recomputed from "## N." headers
  local function sections(ls)
    local out = {}
    for n, l in ipairs(ls) do
      local idx = l:match("^## (%d+)%.")
      if idx then
        if #out > 0 then out[#out].last = n - 1 end
        table.insert(out, { first = n, idx = tonumber(idx) })
      end
    end
    if #out > 0 then out[#out].last = #ls end
    return out
  end

  local function parse()
    local ls = api.nvim_buf_get_lines(buf, 0, -1, false)
    local answers, missing = {}, {}
    for _, s in ipairs(sections(ls)) do
      local q = qs[s.idx]
      if q then
        local nopt, labels, other_text, in_other = 0, {}, {}, false
        for n = s.first + 1, s.last do
          local l = ls[n]
          local box, rest = l:match("^%s*[-*] %[([ xX])%] ?(.*)$")
          local bare_other = #(q.options or {}) == 0 and l:match("^Other:%s?(.*)$")
          if box and rest:match("^Other:") then
            in_other = true
            local t = rest:match("^Other:%s?(.*)$")
            if t ~= "" then table.insert(other_text, t) end
          elseif bare_other then
            in_other = true
            if bare_other ~= "" then table.insert(other_text, bare_other) end
          elseif box then
            nopt = nopt + 1
            local o = (q.options or {})[nopt]
            if box ~= " " and o then table.insert(labels, o.label) end
          elseif in_other then
            table.insert(other_text, l)
          end
        end
        local text = trim(table.concat(other_text, "\n"))
        if text ~= "" then table.insert(labels, text) end
        if multi(q) then
          if #labels > 0 then answers[key_of(q)] = table.concat(labels, ", ") end
        elseif #labels > 0 then
          answers[key_of(q)] = labels[#labels] -- typed text wins over a tick
        end
        if not answers[key_of(q)] then table.insert(missing, s.idx) end
      end
    end
    return answers, missing
  end

  local finished = false
  api.nvim_create_autocmd("BufWriteCmd", {
    buffer = buf,
    callback = function()
      local answers, missing = parse()
      if #missing > 0 and vim.v.cmdbang == 0 then
        vim.notify(
          "t3: no answer yet for question " .. table.concat(missing, ", ") .. " (:w! sends anyway)",
          vim.log.levels.WARN
        )
        -- go to the first one that's missing
        for _, s in ipairs(sections(api.nvim_buf_get_lines(buf, 0, -1, false))) do
          if s.idx == missing[1] then
            api.nvim_win_set_cursor(win, { s.first, 0 })
            vim.cmd("normal! zt")
            break
          end
        end
        return
      end
      finished = true
      vim.bo[buf].modified = false
      vim.cmd("stopinsert")
      close(win)
      on_done(answers)
    end,
  })
  api.nvim_create_autocmd("BufWipeout", {
    buffer = buf,
    once = true,
    callback = function()
      if not finished then
        finished = true
        vim.schedule(function() on_done(nil) end)
      end
    end,
  })

  local progress -- below
  local function toggle()
    vim.schedule(function()
      if progress then progress() end
    end)
    local n = api.nvim_win_get_cursor(win)[1]
    local ls = api.nvim_buf_get_lines(buf, 0, -1, false)
    -- on a description line: the option above it
    local m = n
    while m > 1 and not ls[m]:match("^%s*[-*] %[[ xX]%]") and ls[m]:match("^%s%s%s%s") do
      m = m - 1
    end
    local box = ls[m]:match("^%s*[-*] %[([ xX])%]")
    if not box then return end
    local sec
    for _, s in ipairs(sections(ls)) do
      if m >= s.first and m <= s.last then sec = s end
    end
    local q = sec and qs[sec.idx]
    local on = box == " "
    if on and q and not multi(q) then -- single choice: clear the others
      for k = sec.first, sec.last do
        if ls[k]:match("^%s*[-*] %[[xX]%]") then
          ls[k] = ls[k]:gsub("%[[xX]%]", "[ ]", 1)
          api.nvim_buf_set_lines(buf, k - 1, k, false, { ls[k] })
        end
      end
    end
    local new = ls[m]:gsub("%[[ xX]%]", on and "[x]" or "[ ]", 1)
    api.nvim_buf_set_lines(buf, m - 1, m, false, { new })
    if on and new:match("%] Other:") then
      api.nvim_win_set_cursor(win, { m, #new })
      vim.cmd("startinsert!")
    end
  end

  local function jump(dir)
    local n = api.nvim_win_get_cursor(win)[1]
    local ls = api.nvim_buf_get_lines(buf, 0, -1, false)
    local k = n + dir
    while k >= 1 and k <= #ls do
      if ls[k]:match("^%s*[-*] %[[ xX]%]") or ls[k]:match("^Other:") then
        api.nvim_win_set_cursor(win, { k, 0 })
        return
      end
      k = k + dir
    end
  end

  -- ]] / [[: next / previous question, its header at the top of the window
  local function section_jump(dir)
    local n = api.nvim_win_get_cursor(win)[1]
    local ls = api.nvim_buf_get_lines(buf, 0, -1, false)
    local k = n + dir
    while k >= 1 and k <= #ls do
      if ls[k]:match("^## %d+%.") then
        api.nvim_win_set_cursor(win, { k, 0 })
        vim.cmd("normal! zt")
        return
      end
      k = k + dir
    end
  end

  -- title: answered n/N, kept up to date as you edit
  progress = function()
    if not api.nvim_win_is_valid(win) then return end
    local answers = parse()
    local n = vim.tbl_count(answers)
    api.nvim_win_set_config(win, {
      title = " answer · " .. n .. "/" .. #qs .. " answered ",
      title_pos = "left",
    })
  end
  api.nvim_create_autocmd({ "TextChanged", "TextChangedI" }, { buffer = buf, callback = progress })
  progress()

  map(buf, "n", "<Space>", toggle)
  map(buf, "n", "x", toggle)
  map(buf, "n", "]]", function() section_jump(1) end)
  map(buf, "n", "[[", function() section_jump(-1) end)
  map(buf, "n", "<Tab>", function() jump(1) end)
  map(buf, "n", "<S-Tab>", function() jump(-1) end)
  map(buf, { "n", "i" }, "<C-s>", function() vim.cmd("write") end)
  jump(1)
  return win
end

-- ── entry ─────────────────────────────────────────────────────────────────────

--- The run per thread key whose form is open: { queue, ids (request ids asked or queued),
--- secrets, win }.
A.active = {}

--- requests: the `questions` event's list ({request_id, questions = {{id, header, question,
--- options = {{label, description}}, multiSelect}}}).
--- opts.send(req, answers) replaces the real send (the demo); opts.secrets: the event's open
--- secret cards, asked (t3.secret) once the questions are answered.
function A.run(chat, requests, opts)
  opts = opts or {}
  local secrets = opts.secrets or {}
  local k = chat and chat.key or "demo"
  local run = A.active[k]
  if run then
    -- a form for this thread is open already (asked twice: a replay of its states, A again,
    -- …): queue only what it doesn't have, and go back to it
    for _, r in ipairs(requests) do
      if not run.ids[r.request_id] then
        run.ids[r.request_id] = true
        table.insert(run.queue, r)
      end
    end
    if #run.secrets == 0 then run.secrets = secrets end
    if run.win and api.nvim_win_is_valid(run.win) then api.nvim_set_current_win(run.win) end
    return
  end
  if #requests == 0 then
    if #secrets > 0 then return require("t3.secret").run(chat, secrets) end
    vim.notify("t3: nothing to answer (permission approvals need :T3Open)", vim.log.levels.INFO)
    return
  end
  run = { queue = vim.list_slice(requests, 1), ids = {}, secrets = secrets }
  for _, r in ipairs(run.queue) do
    run.ids[r.request_id] = true
  end
  A.active[k] = run

  local function step()
    local req = table.remove(run.queue, 1)
    if not req then
      A.active[k] = nil
      if #run.secrets > 0 then require("t3.secret").run(chat, run.secrets) end
      return
    end
    run.win = form(req, function(answers)
      if not answers then -- cancelled: the question stays open, A answers it later
        A.active[k] = nil
        return
      end
      local payload = next(answers) and answers or vim.empty_dict()
      if opts.send then
        opts.send(req, payload)
      else
        chat.client:request("answer", { key = chat.key, request_id = req.request_id, answers = payload }, function(err)
          if err then vim.notify("t3: " .. proto.message_for(err), vim.log.levels.ERROR) end
        end)
      end
      vim.schedule(step)
    end)
  end
  step()
end

-- ── demo ──────────────────────────────────────────────────────────────────────

A.demo_requests = {
  {
    request_id = "demo-1",
    questions = {
      {
        id = "storage",
        header = "Storage",
        question = "The daemon currently keeps snooze state only in memory, which means a restart loses every snooze you set from Neovim, while snoozes set from the phone survive because T3 itself stores them. Should t3z stop keeping its own copy and always read and write T3's snoozedUntil field, accepting one extra round trip per snooze, or keep a local cache that is reconciled on every poll? The second is faster but can briefly disagree with the phone.",
        options = {
          {
            label = "Always use T3's field (Recommended)",
            description = "One source of truth; the phone and Neovim never disagree. Costs a request per snooze, which is fine at human speed.",
          },
          {
            label = "Local cache, reconciled on poll",
            description = "Instant in the UI; may show a stale snooze for up to one poll interval after a change elsewhere.",
          },
          { label = "Leave it as it is", description = "Snoozes from Neovim are lost on restart." },
        },
      },
      {
        id = "panes",
        header = "Notifier panes",
        question = "Which events should add a notifier pane to the inbox stack?",
        multiSelect = true,
        options = {
          { label = "Questions", description = "The agent asks something." },
          { label = "Failures", description = "A turn ends in an error." },
          { label = "Done", description = "A turn finishes normally." },
          { label = "Rate limits" },
        },
      },
      {
        id = "name",
        header = "Session name",
        question = "What should the terminal session prefix be? (Free text: there are no options, just Other.)",
        options = {},
      },
    },
  },
}

--- Ten questions of mixed kinds, to see how a long request behaves (`:T3AskDemo long`).
A.demo_long = {
  {
    request_id = "demo-long",
    questions = {
      {
        id = "q1",
        header = "Scope",
        question = "Should this change cover only the Neovim client, or also the inbox pane's own question prompt?",
        options = {
          { label = "Neovim only (Recommended)", description = "The inbox pane jumps to Neovim anyway." },
          { label = "Both" },
        },
      },
      {
        id = "q2",
        header = "Ticks",
        question = "Should ticking an option also move the cursor to the next question?",
        options = { { label = "Yes" }, { label = "No" }, { label = "Only for single-choice questions" } },
      },
      {
        id = "q3",
        header = "Migration",
        question = "There are existing drafts saved in the reply buffer while a question was pending. When a question UI opens on top of a reply you were halfway through writing, should the draft be kept exactly as it is, should t3z offer to append the draft text into the 'Other' answer, or should it ask you each time? Keeping it is the least surprising, but people sometimes start typing their answer in the reply out of habit and then have to copy it over by hand, which is exactly the awkwardness this work is meant to remove.",
        options = {
          { label = "Keep the draft untouched", description = "Nothing moves; you copy by hand if you need to." },
          {
            label = "Offer to move it into Other",
            description = "A one-key prompt when a draft exists and Other is chosen.",
          },
          { label = "Ask every time" },
        },
      },
      {
        id = "q4",
        header = "Events",
        question = "Which thread events should ring the terminal bell?",
        multiSelect = true,
        options = {
          { label = "Questions" },
          { label = "Failures" },
          { label = "Done" },
          { label = "Rate limited" },
          { label = "Permission requests" },
        },
      },
      {
        id = "q5",
        header = "Confirm",
        question = "Send answers immediately on :w, or show a summary to confirm first?",
        options = { { label = "Immediately" }, { label = "Summary first" } },
      },
      {
        id = "q6",
        header = "Prefix",
        question = "What prefix should terminal sessions use instead of t3@? (free text)",
        options = {},
      },
      {
        id = "q7",
        header = "Wrap width",
        question = "How wide should the question float be at most?",
        options = {
          { label = "80 columns" },
          { label = "96 columns (current)" },
          { label = "120 columns" },
          { label = "Full width minus margins" },
        },
      },
      {
        id = "q8",
        header = "Timeouts",
        question = "If a question goes unanswered for a long time the agent may time out on T3's side. Should the inbox escalate (bell again, move to the top) after some delay? If yes, say how long in Other.",
        options = { { label = "No escalation" }, { label = "After 10 minutes" }, { label = "After 1 hour" } },
      },
      {
        id = "q9",
        header = "Languages",
        question = "Which languages should the test fixtures for the question parser include?",
        multiSelect = true,
        options = {
          { label = "English" },
          { label = "Latvian", description = "Diacritics: ā, č, ē, ģ, ī, ķ, ļ, ņ, š, ū, ž." },
          { label = "Japanese", description = "Double-width characters, to check wrapping." },
          { label = "Emoji" },
        },
      },
      {
        id = "q10",
        header = "Notes",
        question = "Anything else the agent should know before it starts? (free text, multi-line is fine)",
        options = {},
      },
    },
  },
}

--- :T3AskDemo [long]: the fake questions above, answers shown instead of sent.
function A.demo(long)
  A.run(nil, long and A.demo_long or A.demo_requests, {
    send = function(req, answers)
      vim.notify("t3 demo answers for " .. req.request_id .. ":\n" .. vim.inspect(answers), vim.log.levels.INFO)
    end,
  })
end

return A
