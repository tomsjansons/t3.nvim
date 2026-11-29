-- Answer an agent's questions one by one with vim.ui.select / vim.ui.input, then send each
-- request's answers (`answer{key, request_id, answers}`).
local proto = require("t3.proto")

local A = {}

--- requests: the `questions` event's list ({request_id, questions = {{id, header, question,
--- options = {{label}}}}}).
function A.run(chat, requests)
  if #requests == 0 then
    vim.notify("t3: nothing to answer (permission approvals need :T3Open)", vim.log.levels.INFO)
    return
  end
  requests = vim.list_slice(requests, 1)
  local req = table.remove(requests, 1)
  local answers, i = {}, 0
  local function next_q()
    i = i + 1
    local q = (req.questions or {})[i]
    if not q then
      local payload = next(answers) and answers or vim.empty_dict()
      chat.client:request("answer", { key = chat.key, request_id = req.request_id, answers = payload }, function(err)
        if err then vim.notify("t3: " .. proto.message_for(err), vim.log.levels.ERROR) end
      end)
      if #requests > 0 then A.run(chat, requests) end
      return
    end
    local key = q.id or q.question
    local prompt = (q.header and (q.header .. ": ") or "") .. (q.question or "")
    local labels = {}
    for _, o in ipairs(q.options or {}) do table.insert(labels, o.label) end
    if #labels == 0 then
      vim.ui.input({ prompt = prompt .. " " }, function(v)
        if v and v ~= "" then answers[key] = v; next_q() end
      end)
      return
    end
    table.insert(labels, "Other…")
    vim.ui.select(labels, { prompt = prompt }, function(choice)
      if not choice then return end
      if choice == "Other…" then
        vim.ui.input({ prompt = prompt .. " " }, function(v)
          if v and v ~= "" then answers[key] = v; next_q() end
        end)
      else
        answers[key] = choice
        next_q()
      end
    end)
  end
  next_q()
end

return A
