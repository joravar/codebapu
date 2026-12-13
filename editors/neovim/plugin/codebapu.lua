-- Commands; the plugin loads on first use.
if vim.g.loaded_codebapu then
  return
end
vim.g.loaded_codebapu = true

local function cb()
  return require('codebapu')
end

vim.api.nvim_create_user_command('CodeBapuChat', function(o)
  cb().chat(o.args, o)
end, { nargs = '*', range = true, desc = 'Ask CodeBapu (with the selected lines, if any)' })
vim.api.nvim_create_user_command('CodeBapuEdit', function(o)
  cb().edit(o.args, o)
end, { nargs = '*', range = true, desc = 'Rewrite the selected lines, or write code below the cursor' })
vim.api.nvim_create_user_command('CodeBapuAgent', function(o)
  cb().agent(o.args)
end, { nargs = '*', desc = 'Agent mode: read, edit and run commands, each with your approval' })
vim.api.nvim_create_user_command('CodeBapuStop', function()
  cb().stop()
end, { desc = 'Stop the running chat or agent' })
vim.api.nvim_create_user_command('CodeBapuNew', function()
  cb().new_chat()
end, { desc = 'Start a new chat' })
vim.api.nvim_create_user_command('CodeBapuCommitMessage', function()
  cb().commit_message()
end, { desc = 'Write a commit message for the staged changes' })

vim.keymap.set('i', '<M-\>', function()
  cb().complete()
end, { desc = 'CodeBapu: complete at the cursor' })
