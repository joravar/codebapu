-- The CodeBapu engine: a child process speaking newline-delimited JSON-RPC
-- on stdio. Requests get callbacks; the engine's own requests (agent
-- approvals, editor problems) and notifications go to registered handlers.
local M = {}
M.__index = M

local function log_error(msg)
  vim.schedule(function()
    vim.notify('CodeBapu: ' .. msg, vim.log.levels.ERROR)
  end)
end

--- Starts the engine binary at `path`.
function M.start(path)
  local self = setmetatable({
    next_id = 1,
    pending = {}, -- id -> { on_result, on_delta, on_thinking }
    request_handlers = {}, -- method -> function(params, respond)
    notification_handlers = {}, -- method -> function(params)
    partial = '',
  }, M)
  self.job = vim.fn.jobstart({ path }, {
    stdin = 'pipe',
    on_stdout = function(_, data)
      self:on_data(data)
    end,
    on_stderr = function(_, data)
      local text = table.concat(data, '\n')
      if text:match('%S') then
        vim.schedule(function()
          vim.notify('CodeBapu engine: ' .. text, vim.log.levels.DEBUG)
        end)
      end
    end,
    on_exit = function(_, code)
      self.exited = true
      for _, p in pairs(self.pending) do
        if p.on_result then
          vim.schedule(function()
            p.on_result('the engine stopped (exit code ' .. code .. ')', nil)
          end)
        end
      end
      self.pending = {}
    end,
  })
  if self.job <= 0 then
    error('could not start the CodeBapu engine at ' .. path)
  end
  return self
end

function M:send(msg)
  msg.jsonrpc = '2.0'
  vim.fn.chansend(self.job, vim.json.encode(msg) .. '\n')
end

-- jobstart splits output on newlines; the last item is an unfinished line.
function M:on_data(data)
  data[1] = self.partial .. data[1]
  self.partial = data[#data]
  for i = 1, #data - 1 do
    local line = data[i]
    if line ~= '' then
      local ok, msg = pcall(vim.json.decode, line, { luanil = { object = true, array = true } })
      if ok then
        vim.schedule(function()
          self:dispatch(msg)
        end)
      else
        log_error('unreadable engine output: ' .. line)
      end
    end
  end
end

function M:dispatch(msg)
  local method = msg.method
  if method == 'chat/delta' or method == 'chat/thinking' then
    local p = self.pending[msg.params.id]
    local cb = p and (method == 'chat/delta' and p.on_delta or p.on_thinking)
    if cb then
      cb(msg.params.text)
    end
    return
  end
  if method and msg.id ~= nil then
    -- A request from the engine: answer with the same id.
    local handler = self.request_handlers[method]
    local function respond(result, err)
      if err then
        self:send({ id = msg.id, error = { code = -32000, message = err } })
      else
        self:send({ id = msg.id, result = result == nil and vim.NIL or result })
      end
    end
    if handler then
      handler(msg.params, respond)
    else
      respond(nil, 'no handler for ' .. method)
    end
    return
  end
  if method then
    local handler = self.notification_handlers[method]
    if handler then
      handler(msg.params)
    end
    return
  end
  local p = self.pending[msg.id]
  if not p then
    return
  end
  self.pending[msg.id] = nil
  if p.on_result then
    if msg.error then
      p.on_result(msg.error.message or 'engine error', nil)
    else
      p.on_result(nil, msg.result)
    end
  end
end

--- Sends a request. `opts.on_result(err, result)`, `opts.on_delta(text)`,
--- `opts.on_thinking(text)`. Returns the id, for `cancel`.
function M:request(method, params, opts)
  opts = opts or {}
  local id = self.next_id
  self.next_id = id + 1
  self.pending[id] = opts
  self:send({ id = id, method = method, params = params or vim.empty_dict() })
  return id
end

--- Runs a request to completion, blocking with a timeout (for quick ones).
function M:request_sync(method, params, timeout_ms)
  local done, err, result = false, nil, nil
  self:request(method, params, {
    on_result = function(e, r)
      done, err, result = true, e, r
    end,
  })
  vim.wait(timeout_ms or 30000, function()
    return done
  end, 20)
  if not done then
    return nil, method .. ' timed out'
  end
  return result, err
end

function M:cancel(id)
  self:send({ method = 'cancel', params = { id = id } })
end

function M:on_request(method, handler)
  self.request_handlers[method] = handler
end

function M:on_notification(method, handler)
  self.notification_handlers[method] = handler
end

function M:stop()
  if not self.exited then
    pcall(self.send, self, { id = 0, method = 'shutdown' })
    vim.fn.jobstop(self.job)
  end
end

return M
