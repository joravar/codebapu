-- CodeBapu for Neovim: a thin front end to the same Rust engine the VS Code
-- extension uses. Chat, inline edits, Agent mode with approvals, a
-- completion at the cursor, and commit messages.
local Engine = require('codebapu.engine')

local M = {}

local defaults = {
  -- The engine binary; found on PATH when nil.
  engine = nil,
  provider = { kind = 'ollama', endpoint = 'http://localhost:11434', allowRemote = false },
  -- Chat model; nil follows the hardware recommendation.
  model = nil,
  -- Completion model; nil follows the hardware recommendation.
  completion_model = nil,
  -- Index the working directory for search_code and better agent answers.
  index = true,
  max_steps = 100,
  command_approval = "risky",
  allowed_commands = {},
}

local config = vim.deepcopy(defaults)
local engine
local report
local chat = { buf = nil, win = nil, messages = {}, running = nil }

local SYSTEM_PROMPT = "You are CodeBapu, a coding assistant running on the user's own machine. "
  .. 'Answer precisely and concisely. Put code in fenced blocks with a language tag.'

local function notify(msg, level)
  vim.notify('CodeBapu: ' .. msg, level or vim.log.levels.INFO)
end

local function engine_path()
  if config.engine then
    return config.engine
  end
  local exe = vim.fn.has('win32') == 1 and 'codebapu.exe' or 'codebapu'
  if vim.fn.executable(exe) == 1 then
    return vim.fn.exepath(exe)
  end
  -- A checkout of the repository: editors/neovim/lua/codebapu -> target/
  local here = debug.getinfo(1, 'S').source:sub(2)
  local root = vim.fn.fnamemodify(here, ':h:h:h:h:h')
  for _, p in ipairs({ root .. '/target/release/' .. exe, root .. '/target/debug/' .. exe }) do
    if vim.fn.executable(p) == 1 then
      return p
    end
  end
  error('CodeBapu engine not found: put `codebapu` on PATH or set `engine` in setup()')
end

--- The running engine, started and configured on first use.
local function get_engine()
  if engine and not engine.exited then
    return engine
  end
  engine = Engine.start(engine_path())
  local _, err = engine:request_sync('initialize', { provider = config.provider })
  if err then
    engine:stop()
    engine = nil
    error('CodeBapu: ' .. err)
  end
  local root = vim.fn.getcwd()
  local index_dir = vim.fn.stdpath('cache') .. '/codebapu/index/' .. vim.fn.sha256(root):sub(1, 16)
  local eng = engine
  eng:request('workspace/open', { root = root, indexDir = index_dir }, {
    on_result = function(e)
      if e or not config.index then
        return
      end
      -- Semantic search when an embedding model is installed, else keywords.
      eng:request('system', {}, {
        on_result = function(_, r)
          report = report or r
          eng:request('index/update', { embeddingModel = r and r.embeddingRecommended or vim.NIL })
        end,
      })
    end,
  })
  M.register_handlers(engine)
  return engine
end

local function system_report()
  if not report then
    local r, err = get_engine():request_sync('system', {}, 60000)
    if err then
      error('CodeBapu: ' .. err)
    end
    report = r
  end
  return report
end

local function chat_model()
  return config.model or system_report().recommended or error('CodeBapu: no chat model; run `ollama pull qwen2.5-coder:7b`')
end

-- ------------------------------------------------------------------ chat

local function chat_window()
  if chat.buf and vim.api.nvim_buf_is_valid(chat.buf) then
    if not (chat.win and vim.api.nvim_win_is_valid(chat.win)) then
      vim.cmd('botright vsplit')
      chat.win = vim.api.nvim_get_current_win()
      vim.api.nvim_win_set_buf(chat.win, chat.buf)
      vim.cmd('wincmd p')
    end
    return chat.buf
  end
  chat.buf = vim.api.nvim_create_buf(false, true)
  vim.api.nvim_buf_set_name(chat.buf, 'CodeBapu')
  vim.bo[chat.buf].filetype = 'markdown'
  vim.bo[chat.buf].bufhidden = 'hide'
  vim.cmd('botright vsplit')
  chat.win = vim.api.nvim_get_current_win()
  vim.api.nvim_win_set_buf(chat.win, chat.buf)
  vim.api.nvim_win_set_width(chat.win, math.max(50, math.floor(vim.o.columns * 0.4)))
  vim.wo[chat.win].wrap = true
  vim.wo[chat.win].linebreak = true
  vim.cmd('wincmd p')
  return chat.buf
end

local function append(buf, text)
  local last = vim.api.nvim_buf_line_count(buf)
  local tail = vim.api.nvim_buf_get_lines(buf, last - 1, last, false)[1] or ''
  local lines = vim.split(tail .. text, '\n', { plain = true })
  vim.api.nvim_buf_set_lines(buf, last - 1, last, false, lines)
  if chat.win and vim.api.nvim_win_is_valid(chat.win) and vim.api.nvim_win_get_buf(chat.win) == buf then
    vim.api.nvim_win_set_cursor(chat.win, { vim.api.nvim_buf_line_count(buf), 0 })
  end
end

--- The selection (from a range command) or nil.
local function selection(opts)
  if not opts or opts.range == 0 then
    return nil
  end
  local lines = vim.api.nvim_buf_get_lines(0, opts.line1 - 1, opts.line2, false)
  return {
    text = table.concat(lines, '\n'),
    label = vim.fn.expand('%:.') .. ':' .. opts.line1 .. '-' .. opts.line2,
    language = vim.bo.filetype,
  }
end

--- Asks a question in the chat window; `opts` from a command may carry a range.
function M.chat(question, opts)
  if chat.running then
    return notify('still answering; :CodeBapuStop to stop it')
  end
  if not question or question == '' then
    question = vim.fn.input('Ask CodeBapu: ')
    if question == '' then
      return
    end
  end
  local sel = selection(opts)
  local content = question
  if sel then
    content = string.format('%s\n\nContext from `%s`:\n```%s\n%s\n```', question, sel.label, sel.language, sel.text)
  end
  local eng = get_engine()
  local ok, model = pcall(chat_model)
  if not ok then
    return notify(model, vim.log.levels.ERROR)
  end
  local buf = chat_window()
  append(buf, (vim.api.nvim_buf_line_count(buf) > 1 and '\n\n' or '') .. '## You\n' .. question .. (sel and ('\n_(' .. sel.label .. ')_') or '') .. '\n\n## CodeBapu\n')
  table.insert(chat.messages, { role = 'user', content = content })
  local messages = { { role = 'system', content = SYSTEM_PROMPT } }
  vim.list_extend(messages, chat.messages)
  local reply, thinking = '', false
  chat.running = eng:request('chat', { model = model, messages = messages }, {
    on_thinking = function()
      if not thinking then
        thinking = true
        append(buf, '_thinking…_\n')
      end
    end,
    on_delta = function(t)
      reply = reply .. t
      append(buf, t)
    end,
    on_result = function(err, r)
      chat.running = nil
      if err then
        append(buf, '\n**Error:** ' .. err)
        table.remove(chat.messages)
        return
      end
      if reply ~= '' then
        table.insert(chat.messages, { role = 'assistant', content = reply })
      else
        table.remove(chat.messages)
      end
      if r and r.finishReason == 'cancelled' then
        append(buf, '\n_(stopped)_')
      end
    end,
  })
end

function M.stop()
  if chat.running and engine then
    engine:cancel(chat.running)
  end
end

function M.new_chat()
  M.stop()
  chat.messages = {}
  if chat.buf and vim.api.nvim_buf_is_valid(chat.buf) then
    vim.api.nvim_buf_set_lines(chat.buf, 0, -1, false, {})
  end
end

-- ------------------------------------------------------------------ inline edit

--- Rewrites the range (or writes at the cursor) following `instruction`.
function M.edit(instruction, opts)
  if not instruction or instruction == '' then
    instruction = vim.fn.input('Edit with CodeBapu: ')
    if instruction == '' then
      return
    end
  end
  local buf = vim.api.nvim_get_current_buf()
  local first, last
  if opts and opts.range > 0 then
    first, last = opts.line1 - 1, opts.line2
  else
    local row = vim.api.nvim_win_get_cursor(0)[1]
    first, last = row, row -- insert after the cursor line
  end
  local all = vim.api.nvim_buf_get_lines(buf, 0, -1, false)
  local before = table.concat(vim.list_slice(all, 1, first), '\n')
  local sel = first < last and (table.concat(vim.list_slice(all, first + 1, last), '\n') .. '\n') or ''
  local after = table.concat(vim.list_slice(all, last + 1), '\n')
  local tick = vim.api.nvim_buf_get_changedtick(buf)
  local ok, model = pcall(chat_model)
  if not ok then
    return notify(model, vim.log.levels.ERROR)
  end
  notify('editing…')
  get_engine():request('edit', {
    model = model,
    instruction = instruction,
    path = vim.fn.expand('%:.'),
    language = vim.bo[buf].filetype,
    prefix = before .. (first > 0 and '\n' or ''),
    selection = sel,
    suffix = after,
    diagnostics = vim.tbl_map(
      function(d)
        return string.format('line %d: %s', d.lnum + 1, d.message)
      end,
      vim.tbl_filter(function(d)
        return d.lnum >= first and d.lnum < math.max(last, first + 1)
      end, vim.diagnostic.get(buf, { severity = { min = vim.diagnostic.severity.WARN } }))
    ),
  }, {
    on_result = function(err, r)
      if err then
        return notify(err, vim.log.levels.ERROR)
      end
      if not r or not r.text then
        return
      end
      if vim.api.nvim_buf_get_changedtick(buf) ~= tick then
        return notify('the buffer changed while editing; try again', vim.log.levels.WARN)
      end
      local text = r.text:gsub('\n$', '')
      local new = vim.split(text, '\n', { plain = true })
      vim.api.nvim_buf_set_lines(buf, first, last, false, new)
      notify(string.format('edited %d line(s); press u to undo', #new))
    end,
  })
end

-- ------------------------------------------------------------------ agent

local function show_proposal(edit)
  -- The proposed file beside the current one, in diff mode.
  vim.cmd('tabnew')
  local left = vim.api.nvim_get_current_buf()
  vim.api.nvim_buf_set_lines(left, 0, -1, false, vim.split(edit.before, '\n', { plain = true }))
  vim.bo[left].buftype = 'nofile'
  vim.bo[left].bufhidden = 'wipe'
  vim.api.nvim_buf_set_name(left, 'CodeBapu: ' .. edit.path .. ' (before)')
  vim.cmd('diffthis')
  vim.cmd('vnew')
  local right = vim.api.nvim_get_current_buf()
  vim.api.nvim_buf_set_lines(right, 0, -1, false, vim.split(edit.after, '\n', { plain = true }))
  vim.bo[right].buftype = 'nofile'
  vim.bo[right].bufhidden = 'wipe'
  vim.api.nvim_buf_set_name(right, 'CodeBapu: ' .. edit.path .. ' (proposed)')
  vim.cmd('diffthis')
  vim.cmd('redraw')
  return vim.api.nvim_get_current_tabpage()
end

local function write_file(path, text)
  local full = vim.fn.getcwd() .. '/' .. path
  vim.fn.mkdir(vim.fn.fnamemodify(full, ':h'), 'p')
  local f = assert(io.open(full, 'wb'))
  f:write(text)
  f:close()
  -- Reload any open buffer of it.
  local b = vim.fn.bufnr(full)
  if b > 0 and vim.api.nvim_buf_is_loaded(b) then
    vim.api.nvim_buf_call(b, function()
      vim.cmd('checktime')
    end)
  end
end

function M.register_handlers(eng)
  eng:on_request('agent/approveEdit', function(p, respond)
    local tab = show_proposal(p.edit)
    vim.ui.select({ 'Apply', 'Reject' }, { prompt = (p.edit.created and 'Create ' or 'Apply edit to ') .. p.edit.path .. '?' }, function(choice)
      pcall(vim.cmd, 'tabclose ' .. vim.api.nvim_tabpage_get_number(tab))
      if choice == 'Apply' then
        local ok, err = pcall(write_file, p.edit.path, p.edit.after)
        if not ok then
          return respond(nil, tostring(err))
        end
        respond({ approved = true })
      else
        respond({ approved = false })
      end
    end)
  end)
  eng:on_request('agent/approveCommand', function(p, respond)
    vim.ui.select({ 'Run', 'Skip' }, { prompt = 'Run `' .. p.command .. '`?' }, function(choice)
      respond({ approved = choice == 'Run' })
    end)
  end)
  eng:on_request('editor/problems', function(p, respond)
    local out = {}
    for _, d in ipairs(vim.diagnostic.get(nil, { severity = { min = vim.diagnostic.severity.WARN } })) do
      local name = vim.fn.fnamemodify(vim.api.nvim_buf_get_name(d.bufnr), ':.')
      if not p.path or p.path == vim.NIL or name == p.path then
        local sev = d.severity == vim.diagnostic.severity.ERROR and 'error' or 'warning'
        table.insert(out, string.format('%s:%d:%d %s: %s', name, d.lnum + 1, d.col + 1, sev, d.message))
      end
    end
    respond({ text = table.concat(out, '\n') })
  end)
  eng:on_notification('agent/event', function(p)
    local ev = p.event
    if not (chat.buf and vim.api.nvim_buf_is_valid(chat.buf)) then
      return
    end
    if ev.kind == 'toolStart' then
      append(chat.buf, '\n- ' .. ev.label .. ' …')
    elseif ev.kind == 'toolEnd' then
      append(chat.buf, (ev.ok and ' ✓ ' or ' ✗ ') .. (ev.summary or ''))
    elseif ev.kind == 'text' and ev.text ~= '' then
      append(chat.buf, '\n\n_' .. ev.text:gsub('\n', ' ') .. '_\n')
    end
  end)
end

--- Agent mode: the engine reads, searches, edits and runs commands; each edit
--- and command asks first.
function M.agent(task)
  if chat.running then
    return notify('still running; :CodeBapuStop to stop it')
  end
  if not task or task == '' then
    task = vim.fn.input('Agent task: ')
    if task == '' then
      return
    end
  end
  local eng = get_engine()
  local ok, model = pcall(chat_model)
  if not ok then
    return notify(model, vim.log.levels.ERROR)
  end
  local buf = chat_window()
  append(buf, (vim.api.nvim_buf_line_count(buf) > 1 and '\n\n' or '') .. '## You · Agent\n' .. task .. '\n\n## CodeBapu\n')
  table.insert(chat.messages, { role = 'user', content = task })
  local overlays = vim.empty_dict()
  for _, b in ipairs(vim.api.nvim_list_bufs()) do
    if vim.api.nvim_buf_is_loaded(b) and vim.bo[b].modified and vim.bo[b].buftype == '' then
      local name = vim.fn.fnamemodify(vim.api.nvim_buf_get_name(b), ':.')
      overlays[name] = table.concat(vim.api.nvim_buf_get_lines(b, 0, -1, false), '\n') .. '\n'
    end
  end
  chat.running = eng:request('agent/run', {
    model = model,
    messages = chat.messages,
    overlays = overlays,
    maxSteps = config.max_steps,
    commandApproval = config.command_approval,
    allowedCommands = config.allowed_commands,
  }, {
    on_result = function(err, r)
      chat.running = nil
      if err then
        append(buf, '\n**Error:** ' .. err)
        table.remove(chat.messages)
        return
      end
      local text = r and r.text or ''
      append(buf, '\n\n' .. (text ~= '' and text or '_(stopped)_'))
      if text ~= '' then
        table.insert(chat.messages, { role = 'assistant', content = text })
      end
    end,
  })
end

-- ------------------------------------------------------------------ completion

--- Completes at the cursor once (map it to a key in insert mode).
function M.complete()
  local eng = get_engine()
  local model = config.completion_model or system_report().completionRecommended
  if not model then
    return notify('no completion model; run `ollama pull qwen2.5-coder:1.5b`', vim.log.levels.WARN)
  end
  local buf = vim.api.nvim_get_current_buf()
  local row, col = unpack(vim.api.nvim_win_get_cursor(0))
  local lines = vim.api.nvim_buf_get_lines(buf, 0, -1, false)
  local cur = lines[row] or ''
  local prefix = table.concat(vim.list_slice(lines, math.max(1, row - 120), row - 1), '\n') .. (row > 1 and '\n' or '') .. cur:sub(1, col)
  local suffix = cur:sub(col + 1) .. '\n' .. table.concat(vim.list_slice(lines, row + 1, row + 40), '\n')
  local tick = vim.api.nvim_buf_get_changedtick(buf)
  eng:request('complete', { model = model, prefix = prefix, suffix = suffix, path = vim.fn.expand('%:.') }, {
    on_result = function(err, r)
      if err or not r or not r.text or r.text == '' then
        return
      end
      if vim.api.nvim_buf_get_changedtick(buf) ~= tick then
        return
      end
      local new = vim.split(r.text, '\n', { plain = true })
      vim.api.nvim_buf_set_text(buf, row - 1, col, row - 1, col, new)
      local last_row = row + #new - 1
      local last_col = #new == 1 and col + #new[1] or #new[#new]
      pcall(vim.api.nvim_win_set_cursor, 0, { last_row, last_col })
    end,
  })
end

-- ------------------------------------------------------------------ git

--- Writes a commit message for the staged changes into the current
--- gitcommit buffer, or shows it.
function M.commit_message()
  local ok, model = pcall(chat_model)
  if not ok then
    return notify(model, vim.log.levels.ERROR)
  end
  notify('writing a commit message…')
  get_engine():request('git/commitMessage', { model = model }, {
    on_result = function(err, r)
      if err then
        return notify(err, vim.log.levels.ERROR)
      end
      local lines = vim.split(r.message, '\n', { plain = true })
      if vim.bo.filetype == 'gitcommit' then
        vim.api.nvim_buf_set_lines(0, 0, 0, false, lines)
      else
        vim.fn.setreg('+', r.message)
        notify('commit message copied to the clipboard:\n' .. r.message)
      end
    end,
  })
end

function M.setup(opts)
  config = vim.tbl_deep_extend('force', vim.deepcopy(defaults), opts or {})
  vim.api.nvim_create_autocmd('VimLeavePre', {
    callback = function()
      if engine then
        engine:stop()
      end
    end,
  })
end

return M
