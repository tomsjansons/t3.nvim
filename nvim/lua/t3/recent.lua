-- The machine + project pairs new threads were last started on, newest first, kept in
-- stdpath("state")/t3-recent.json so `N` can offer them before the machine picker.
local R = {}

R.MAX = 3

function R.path() return vim.fn.stdpath("state") .. "/t3-recent.json" end

--- The pairs, newest first: { env, env_label, project, title, root }. {} when none or unreadable.
function R.load()
  local file = R.path()
  if vim.fn.filereadable(file) == 0 then return {} end
  local ok, data = pcall(function() return vim.json.decode(table.concat(vim.fn.readfile(file), "\n")) end)
  if not ok or type(data) ~= "table" then return {} end
  local out = {}
  for _, r in ipairs(data) do
    if type(r) == "table" and type(r.env) == "string" and type(r.project) == "string" then out[#out + 1] = r end
  end
  return out
end

--- Put env + project first (once), keeping R.MAX.
function R.add(env, project)
  local root = project.workspaceRoot
  local entry = {
    env = env.id,
    env_label = env.label,
    project = project.id,
    title = project.title or project.id,
    root = type(root) == "string" and root or nil,
  }
  local list = { entry }
  for _, r in ipairs(R.load()) do
    if #list >= R.MAX then break end
    if not (r.env == entry.env and r.project == entry.project) then list[#list + 1] = r end
  end
  pcall(function()
    vim.fn.mkdir(vim.fn.fnamemodify(R.path(), ":h"), "p")
    vim.fn.writefile({ vim.json.encode(list) }, R.path())
  end)
end

return R
