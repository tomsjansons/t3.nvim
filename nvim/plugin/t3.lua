-- :T3 <thread-id> [environment-id]   open a T3 thread here
-- :T3Answer / :T3Stop / :T3Settle / :T3Open / :T3Verbose   act on the chat you're in
local cmd = vim.api.nvim_create_user_command

cmd("T3", function(o)
  require("t3").open({ thread = o.fargs[1], env = o.fargs[2] })
end, { nargs = "+", desc = "Open a T3 Code thread" })

cmd("T3Attach", function(o) require("t3").attach(o.args) end,
  { nargs = 1, complete = "file", desc = "T3: attach a file to the reply" })
cmd("T3Paste", function() require("t3").paste() end, { desc = "T3: attach the clipboard image" })

for name, action in pairs({ T3Answer = "answer", T3Stop = "stop", T3Settle = "settle",
                            T3Open = "open", T3Verbose = "verbose" }) do
  cmd(name, function() require("t3").command(action) end, { desc = "T3: " .. action })
end
