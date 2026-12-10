-- kojo.nvim 本体。
--
-- 方針:
-- * 画面の操作は、すべて `kojo` コマンド(と、差分の表示だけ git)を起動するだけ。
--   状態を直接書き換えない。承認・却下も `kojo approve` / `kojo reject` が行う。
-- * 承認・却下には、画面で見た中身の要約(outputs_digest)を `--expect` で渡す。
--   見たあとで中身が変わっていれば kojo が拒否する。
-- * AI が書いた中身は、ファイルとして開かず(:edit しない)、文字列としてバッファに入れる。
--   モードライン・ファイルを開くときの autocmd を経由しない。
-- * `kojo run`(AI の起動)は画面からは行わない。
-- * 外部コマンドは引数の配列で起動する(シェルを通さない)。

local M = {}

M.config = {
  cmd = nil, -- kojo の実行ファイル。nil なら vim.g.kojo_cmd、それも無ければ "kojo"
  by = nil, -- 承認者の名前。nil なら vim.g.kojo_by、それも無ければ kojo の既定($USER)
  refresh_ms = 3000, -- 一覧と詳細の自動更新の間隔。0 なら自動更新しない
  tail_lines = 300, -- 記録(ログ)のファイルごとに表示する末尾の行数
  max_bytes = 1024 * 1024, -- 成果物のファイルごとに読む上限
}

-- テストで差し替えるための入口(確認ダイアログと入力)。
M._confirm = function(msg)
  return vim.fn.confirm(msg, "&Yes\n&No", 2)
end
M._input = function(prompt)
  return vim.fn.input(prompt)
end

M.ns = vim.api.nvim_create_namespace("kojo")
-- 選んでいる項目(カーソルのあるタスク・段階)の強調
M.sel_ns = vim.api.nvim_create_namespace("kojo_selection")

-- 画面の状態。stack は表示の履歴(q で1つ戻る)。
local S = { win = nil, root = nil, stack = {}, timer = nil, view = nil, rows = {} }

-- 選んでいる項目の色。既定は Visual(選択範囲と同じ色)。色を変えたい場合は
-- :highlight KojoSelected ... で上書きできる(default なので、利用者の設定が優先)。
vim.api.nvim_set_hl(0, "KojoSelected", { link = "Visual", default = true })

local INFO, WARN, ERROR = vim.log.levels.INFO, vim.log.levels.WARN, vim.log.levels.ERROR

local function notify(msg, level)
  vim.notify("kojo: " .. msg, level or INFO)
end

local function kojo_cmd()
  return M.config.cmd or vim.g.kojo_cmd or "kojo"
end

local function approver()
  return M.config.by or vim.g.kojo_by
end

-- 外部コマンドを起動して終わるのを待つ。戻り値は vim.system の結果、または nil とエラー。
local function run(argv, cwd)
  local ok, r = pcall(function()
    return vim.system(argv, { text = true, cwd = cwd }):wait()
  end)
  if not ok then
    return nil, tostring(r)
  end
  return r
end

-- worktree に対する git の argv。worktree の .git は AI が書き換えられる(偽のリポジトリを指させて、
-- その設定のコマンドを動かせる)ので読ませず、kojo が本体側から求めた git_dir を直接渡す。
-- git_dir が無い(.git が差し替えられている、など)ときは nil。
local function wt_git(task)
  if not (task and task.worktree_exists and task.git_dir) then
    return nil
  end
  return {
    "git", "--git-dir=" .. task.git_dir, "--work-tree=" .. task.worktree,
    "-c", "core.fsmonitor=false", "--no-pager",
  }
end

-- kojo を起動し、成功なら標準出力を返す。
local function kojo(args)
  local argv = { kojo_cmd() }
  vim.list_extend(argv, args)
  local r, err = run(argv, S.root)
  if not r then
    return nil, err
  end
  if r.code ~= 0 then
    local msg = vim.trim(r.stderr or "")
    if msg == "" then
      msg = vim.trim(r.stdout or "")
    end
    return nil, ("%s(終了コード %d)"):format(msg, r.code)
  end
  return r.stdout or ""
end

local function kojo_json(args)
  local out, err = kojo(args)
  if not out then
    return nil, err
  end
  local ok, v = pcall(vim.json.decode, out, { luanil = { object = true, array = true } })
  if not ok or type(v) ~= "table" then
    return nil, "kojo の JSON を読めません: " .. tostring(v)
  end
  return v
end

-- 文字列を行に分ける。NUL は "^@" として見せる(バッファに入れられないため)。
local function split(text)
  text = text:gsub("%z", "^@")
  local lines = vim.split(text, "\n", { plain = true })
  if lines[#lines] == "" then
    table.remove(lines)
  end
  for i, l in ipairs(lines) do
    lines[i] = (l:gsub("\r$", ""))
  end
  return lines
end

local function read_file(path, max_bytes)
  local f = io.open(path, "rb")
  if not f then
    return nil
  end
  local data = f:read(max_bytes + 1) or ""
  f:close()
  local cut = #data > max_bytes
  if cut then
    data = data:sub(1, max_bytes)
  end
  return data, cut
end

local function window_ok()
  return S.win ~= nil and vim.api.nvim_win_is_valid(S.win)
end

-- カーソルのある項目(同じタスク・同じ段階に属する行すべて)を強調する。
-- 項目でない行(見出しなど)にカーソルがあるときは、何も強調しない。
function M._update_selection(buf)
  if not vim.api.nvim_buf_is_valid(buf) then
    return
  end
  vim.api.nvim_buf_clear_namespace(buf, M.sel_ns, 0, -1)
  local rows = S.rows[buf]
  if not rows or not window_ok() or vim.api.nvim_win_get_buf(S.win) ~= buf then
    return
  end
  local key = rows[vim.api.nvim_win_get_cursor(S.win)[1]]
  if key == nil then
    return
  end
  for row, k in pairs(rows) do
    if k == key then
      vim.api.nvim_buf_set_extmark(buf, M.sel_ns, row - 1, 0, {
        line_hl_group = "KojoSelected",
        priority = 200, -- 状態の色(承認待ちなど)より上に重ねる
      })
    end
  end
end

-- 使い捨てのバッファに行を入れて、kojo の窓に表示する。
local function show(view)
  local name = "kojo://" .. view.name
  local buf
  for _, b in ipairs(vim.api.nvim_list_bufs()) do
    if vim.api.nvim_buf_is_valid(b) and vim.api.nvim_buf_get_name(b) == name then
      buf = b
    end
  end
  if not buf then
    buf = vim.api.nvim_create_buf(false, true)
    vim.api.nvim_buf_set_name(buf, name)
  end
  local bo = vim.bo[buf]
  bo.buftype = "nofile"
  bo.bufhidden = "wipe"
  bo.swapfile = false
  bo.modeline = false
  bo.modifiable = true
  vim.api.nvim_buf_set_lines(buf, 0, -1, false, view.lines)
  bo.modifiable = false
  bo.modified = false
  if view.filetype and bo.filetype ~= view.filetype then
    bo.filetype = view.filetype
  end
  vim.api.nvim_buf_clear_namespace(buf, M.ns, 0, -1)
  for row, hl in pairs(view.hl or {}) do
    vim.api.nvim_buf_set_extmark(buf, M.ns, row - 1, 0, { line_hl_group = hl })
  end
  -- 選んでいる項目の強調(項目の行の表 rows がある画面だけ)
  S.rows[buf] = view.rows
  if view.rows then
    local group = vim.api.nvim_create_augroup("kojo_selection_" .. buf, { clear = true })
    vim.api.nvim_create_autocmd("CursorMoved", {
      group = group,
      buffer = buf,
      callback = function()
        M._update_selection(buf)
      end,
    })
  end
  for lhs, fn in pairs(view.keys or {}) do
    vim.keymap.set("n", lhs, fn, { buffer = buf, nowait = true, silent = true })
  end
  local same = vim.api.nvim_win_get_buf(S.win) == buf
  local cursor = same and vim.api.nvim_win_get_cursor(S.win) or view.cursor
  if not same then
    vim.api.nvim_win_set_buf(S.win, buf)
  end
  if cursor then
    local row = math.max(1, math.min(cursor[1], #view.lines))
    pcall(vim.api.nvim_win_set_cursor, S.win, { row, cursor[2] or 0 })
  end
  -- 今の行も分かるように(項目でない行でも)
  vim.wo[S.win].cursorline = true
  M._update_selection(buf)
  S.view = view
  return buf
end

local function error_view(name, title, err)
  local lines = { title, "" }
  vim.list_extend(lines, split(err or ""))
  vim.list_extend(lines, { "", "R 更新  q 戻る" })
  return { name = name, lines = lines, hl = { [1] = "ErrorMsg" } }
end

-- ---- 画面(view)を作る関数。spec(表示の指定)から行・強調・キーを作る ----

local views = {}

local function stage_hl(state)
  local s = state and state.state
  if s == "awaiting_approval" then
    return "WarningMsg"
  elseif s == "escalated" or s == "rejected" or s == "gate_failed" then
    return "ErrorMsg"
  elseif s == "done" or s == "approved" then
    return "Comment"
  end
end

function views.list(spec)
  local v, err = kojo_json({ "status", "--json" })
  if not v then
    return error_view("list", "kojo status を実行できません", err)
  end
  local lines, hl, rows = {}, {}, {}
  table.insert(lines, "kojo  " .. vim.fn.fnamemodify(tostring(v.repo or ""), ":~"))
  hl[1] = "Title"
  table.insert(lines, "")
  local tasks = v.tasks or {}
  if #tasks == 0 then
    table.insert(lines, "  タスクはありません")
  end
  for _, t in ipairs(tasks) do
    if t.error then
      table.insert(lines, ("  %-16s (壊れています: %s)"):format(t.id, t.error))
      hl[#lines] = "ErrorMsg"
    else
      local mark = ""
      if t.awaiting_approval and #t.awaiting_approval > 0 then
        mark = "   ★ 承認待ち: " .. table.concat(t.awaiting_approval, ", ")
      end
      table.insert(lines, ("  %-16s %s%s"):format(t.id, t.summary or "", mark))
      if mark ~= "" then
        hl[#lines] = "WarningMsg"
      elseif t.summary == "完了" then
        hl[#lines] = "Comment"
      end
      rows[#lines] = t.id
      if t.goal and t.goal ~= "" then
        table.insert(lines, "      目的: " .. (split(t.goal)[1] or ""))
        rows[#lines] = t.id
      end
    end
  end
  local stale = v.stale_worktrees or {}
  if #stale > 0 then
    vim.list_extend(lines, { "", "不要になった worktree(自動では消しません。消すのは人です):" })
    for _, s in ipairs(stale) do
      table.insert(lines, ("  %s  (%s)"):format(vim.fn.fnamemodify(s.path, ":~"), s.reason))
      -- 片付けのコマンド(kojo が作った、そのまま貼れる1行)。古い kojo なら worktree の削除だけ
      local cleanup = s.cleanup or { ("git worktree remove '%s'"):format(s.path) }
      for _, c in ipairs(cleanup) do
        table.insert(lines, "    " .. c)
      end
    end
  end
  vim.list_extend(lines, { "", "<CR> 詳細  R 更新  q 閉じる" })
  return {
    name = "list",
    lines = lines,
    hl = hl,
    rows = rows,
    cursor = { 3, 0 },
    keys = {
      ["<CR>"] = function()
        local row = vim.api.nvim_win_get_cursor(0)[1]
        local id = S.view and S.view.rows and S.view.rows[row]
        if id then
          M.push({ kind = "detail", task = id })
        end
      end,
    },
  }
end

-- 試行の回数を言葉にする(「1/2」だと「半分終わった」とも読めるため)。
-- Rust の task::attempts_text と同じ規則。max は、不合格ならやり直す上限(max_attempts)。
function M._attempts_text(stage)
  local st = stage.state or {}
  local used, max = stage.attempts_used or 0, stage.max_attempts or 1
  local what
  if st.state == "pending" then
    return ("最大 %d 回"):format(max)
  elseif st.state == "running" then
    what = ("%d 回目を実行中"):format(st.attempt or used)
  elseif st.state == "gate_failed" then
    what = ("%d 回目は不合格"):format(st.attempt or used)
  elseif st.state == "escalated" then
    what = ("%d 回試して止まった"):format(used)
  else -- 承認待ち・承認済み・却下・完了: 合格はしている
    what = ("%d 回目で合格"):format(used)
  end
  return ("%s(最大 %d 回)"):format(what, max)
end

-- 詳細の JSON の、段階 id の項目。
-- トークン数を短く: 999 / 12.3k / 1.2M
function M._fmt_tokens(n)
  if type(n) ~= "number" then
    return "?"
  end
  if n < 1000 then
    return tostring(n)
  elseif n < 1000000 then
    return ("%.1fk"):format(n / 1000)
  end
  return ("%.1fM"):format(n / 1000000)
end

-- トークンの目安の文。claude は API 換算の額も(サブスクなら請求ではなく目安)。ローカル AI は課金なし。
function M._usage_text(u)
  if type(u) ~= "table" then
    return nil
  end
  local parts = {}
  if u.claude_in_tokens or u.claude_out_tokens then
    local t = ("claude 入力 %s / 出力 %s"):format(M._fmt_tokens(u.claude_in_tokens), M._fmt_tokens(u.claude_out_tokens))
    if type(u.claude_cost_usd) == "number" then
      t = t .. ("(API 換算 $%.2f)"):format(u.claude_cost_usd)
    end
    table.insert(parts, t)
  end
  if u.local_in_tokens or u.local_out_tokens then
    table.insert(
      parts,
      ("ローカル 入力 %s / 出力 %s(課金なし)"):format(M._fmt_tokens(u.local_in_tokens), M._fmt_tokens(u.local_out_tokens))
    )
  end
  if #parts == 0 then
    return nil
  end
  return table.concat(parts, "   ")
end

-- 担当した AI: エージェント名(どこで動くか) モデル名
function M._agent_text(s)
  if not s.agent then
    return nil
  end
  local where = "手元"
  if s.agent_kind == "local-llm" then
    where = "ローカル AI"
  elseif s.sandboxed then
    where = "sbx の中"
  end
  local t = ("%s(%s)"):format(s.agent, where)
  if type(s.models) == "table" and #s.models > 0 then
    t = t .. " " .. table.concat(s.models, ", ")
  end
  return t
end

local function find_stage(data, id)
  for i, s in ipairs(data.stages or {}) do
    if s.id == id then
      return s, i
    end
  end
end

function views.detail(spec)
  local d, err = kojo_json({ "status", "--json", spec.task })
  if not d then
    return error_view("task/" .. spec.task, "タスク " .. spec.task .. " を読めません", err)
  end
  local lines, hl, rows = {}, {}, {}
  local function add(line, row_stage, h)
    table.insert(lines, line)
    if row_stage then
      rows[#lines] = row_stage
    end
    if h then
      hl[#lines] = h
    end
  end
  add("タスク " .. d.task, nil, "Title")
  for i, g in ipairs(split(d.goal or "")) do
    add((i == 1 and "目的: " or "      ") .. g)
  end
  add(("工程: %s %s   ブランチ: %s"):format(d.protocol.name, d.protocol.version, d.branch))
  add("worktree: " .. vim.fn.fnamemodify(d.worktree, ":~") .. (d.worktree_exists and "" or "(見つかりません)"))
  if d.base_commit then
    add("元のコミット: " .. d.base_commit:sub(1, 12))
  end
  local total = M._usage_text(d.usage)
  if total then
    add("トークン(目安): " .. total)
  end
  add("")
  local first_stage_row
  for _, s in ipairs(d.stages or {}) do
    local st0 = s.state and s.state.state
    -- AI のいない段階(人の承認だけ)には試行が無い
    local attempts = ""
    if s.agent then
      attempts = M._attempts_text(s)
    end
    -- 承認: 済んだ段階は承認者、まだの段階は「承認が必要」(却下された段階は下の行に理由)
    local extra = ""
    if s.approved_by then
      extra = "   承認: " .. s.approved_by
    elseif s.approval and st0 ~= "rejected" and st0 ~= "done" then
      extra = "   承認が必要"
    end
    add(("  %-12s %-10s %s%s"):format(s.id, s.label, attempts, extra), s.id, stage_hl(s.state))
    first_stage_row = first_stage_row or #lines
    local ai = M._agent_text(s)
    if ai then
      add("      AI: " .. ai, s.id)
    end
    local used = M._usage_text(s.usage)
    if used then
      add("      トークン: " .. used, s.id)
    end
    local st = s.state or {}
    if st.state == "escalated" then
      add("      理由: " .. (split(st.reason or "")[1] or ""), s.id, "ErrorMsg")
    elseif st.state == "rejected" then
      add(("      却下: %s: %s"):format(st.by, split(st.reason or "")[1] or ""), s.id, "ErrorMsg")
    elseif st.state == "gate_failed" then
      add("      不合格: " .. tostring(st.gate), s.id, "ErrorMsg")
    end
    if s.outputs and #s.outputs > 0 then
      add("      成果物: " .. table.concat(s.outputs, ", "), s.id)
    end
    if s.missing_evidence and #s.missing_evidence > 0 then
      add("      足りない証拠: " .. table.concat(s.missing_evidence, ", "), s.id, "ErrorMsg")
    end
    if st.state == "awaiting_approval" then
      if s.outputs_digest then
        add("      → <CR> で成果物を見てから  a 承認 / r 却下", s.id, "WarningMsg")
      else
        add("      → 成果物が足りないため、ここからは判断できません", s.id, "ErrorMsg")
      end
    end
  end
  add("")
  add("「最大 N 回」は、不合格のときに AI にやり直させる上限です。使い切ると止まって人に戻します。", nil, "Comment")
  add("トークンの「API 換算」は、サブスクなら請求額ではなく目安です。ローカル AI は課金されません。", nil, "Comment")
  add("<CR> 成果物  e 試行の記録  l 記録帳  d 差分  a 承認  r 却下  R 更新  q 戻る")

  local function current_stage(need_awaiting)
    local row = vim.api.nvim_win_get_cursor(0)[1]
    local id = rows[row]
    if not id and need_awaiting then
      -- 段階の行でなくても、承認待ちが1つだけならそれを対象にする
      local found
      for _, s in ipairs(d.stages or {}) do
        if s.state and s.state.state == "awaiting_approval" then
          if found then
            return nil
          end
          found = s.id
        end
      end
      id = found
    end
    return id and find_stage(d, id)
  end

  return {
    name = "task/" .. d.task,
    lines = lines,
    hl = hl,
    rows = rows,
    data = d,
    cursor = { first_stage_row or 1, 0 },
    keys = {
      ["<CR>"] = function()
        local s = current_stage(false)
        if s then
          M.push({ kind = "outputs", task = d.task, stage = s.id })
        end
      end,
      e = function()
        local s = current_stage(false)
        if s then
          M.push({ kind = "logs", task = d.task, stage = s.id })
        else
          notify("段階の行で押してください", WARN)
        end
      end,
      l = function()
        M.push({ kind = "ledger", task = d.task })
      end,
      d = function()
        M.push({ kind = "diff", task = d.task })
      end,
      a = function()
        local s = current_stage(true)
        M.decide(d.task, s, s and s.outputs_digest, false)
      end,
      r = function()
        local s = current_stage(true)
        M.decide(d.task, s, s and s.outputs_digest, true)
      end,
    },
  }
end

-- 段階の成果物(handoff)。読む前と後で digest が同じときだけ、その digest で判断できる。
function views.outputs(spec)
  local name = ("task/%s/%s/outputs"):format(spec.task, spec.stage)
  local lines, stage, digest, task
  for _ = 1, 3 do
    local before, err = kojo_json({ "status", "--json", spec.task })
    task = before
    if not before then
      return error_view(name, "タスク " .. spec.task .. " を読めません", err)
    end
    stage = find_stage(before, spec.stage)
    if not stage then
      return error_view(name, "段階 " .. spec.stage .. " がありません", "")
    end
    lines = {}
    local outs = stage.outputs or {}
    if #outs == 0 then
      table.insert(lines, "(この段階に決まった成果物はありません。変わったファイルは下を見てください)")
    end
    for _, o in ipairs(outs) do
      table.insert(lines, "==> " .. o .. " <==")
      local data, cut = read_file(stage.handoff_dir .. "/" .. o, M.config.max_bytes)
      if data == nil then
        table.insert(lines, "(ありません)")
      else
        vim.list_extend(lines, split(data))
        if cut then
          table.insert(lines, ("(%d バイトより後は省略)"):format(M.config.max_bytes))
        end
      end
      table.insert(lines, "")
    end
    local after = kojo_json({ "status", "--json", spec.task })
    local s2 = after and find_stage(after, spec.stage)
    if s2 and s2.outputs_digest == stage.outputs_digest then
      digest = stage.outputs_digest
      break
    end
    digest = nil
  end
  -- AI の最後のメッセージ(claude の出力の result)。ローカル AI はファイルを返すだけなので無い
  local extra = {}
  if stage.latest_log_dir then
    local out = read_file(stage.latest_log_dir .. "/agent.stdout", M.config.max_bytes)
    local ok, v = pcall(vim.json.decode, out or "", { luanil = { object = true, array = true } })
    if ok and type(v) == "table" and type(v.result) == "string" and v.result ~= "" then
      table.insert(extra, "==> AI の最後のメッセージ <==")
      vim.list_extend(extra, split(v.result))
      table.insert(extra, "")
    end
  end
  -- この段階のコミットで変わったファイル(成果物は上にあるので除く)。
  -- 外部の diff ツールと textconv は使わない(worktree の .gitattributes は AI が書けるため)
  local has_diff = false
  local argv = wt_git(task)
  if stage.commit and argv then
    vim.list_extend(argv, {
      "show", "--no-color", "--no-ext-diff", "--no-textconv", "--format=", stage.commit, "--", ".",
    })
    for _, o in ipairs(stage.outputs or {}) do
      table.insert(argv, ":(exclude)" .. o)
    end
    local r = run(argv, S.root)
    if r and r.code == 0 then
      local body = split(r.stdout or "")
      while #body > 0 and body[1] == "" do
        table.remove(body, 1)
      end
      if #body > 0 then
        has_diff = true
        table.insert(extra, ("==> この段階で変わったファイル(成果物以外、コミット %s) <=="):format(stage.commit:sub(1, 12)))
        vim.list_extend(extra, body)
      end
    else
      table.insert(extra, "(この段階のコミットを読めません)")
    end
  end
  vim.list_extend(lines, extra)

  local awaiting = stage.state and stage.state.state == "awaiting_approval"
  local head = {
    ("タスク %s  段階 %s  %s%s"):format(
      spec.task,
      spec.stage,
      stage.label,
      stage.agent and ("  " .. M._attempts_text(stage)) or ""
    ),
  }
  local ai = M._agent_text(stage)
  if ai then
    table.insert(head, "AI: " .. ai)
  end
  local used = M._usage_text(stage.usage)
  if used then
    table.insert(head, "トークン: " .. used)
  end
  local key_row = #head + 1
  if awaiting and digest then
    table.insert(head, "この画面の中身について  a 承認 / r 却下   q 戻る")
  elseif awaiting then
    table.insert(head, "中身が読んでいる間に変わったか、成果物が足りません。R で読み直してください   q 戻る")
  else
    table.insert(head, "q 戻る")
  end
  table.insert(head, "")
  vim.list_extend(head, lines)
  local ft
  if #(stage.outputs or {}) == 1 then
    ft = vim.filetype.match({ filename = stage.outputs[1] })
  elseif #(stage.outputs or {}) == 0 and has_diff then
    -- 成果物が無く、変わったコードだけの段階(implement など)は、差分の色にする
    ft = "diff"
  end
  return {
    name = name,
    lines = head,
    hl = { [1] = "Title", [key_row] = awaiting and "WarningMsg" or nil },
    filetype = ft,
    cursor = { 1, 0 },
    keys = {
      a = function()
        M.decide(spec.task, stage, awaiting and digest or nil, false)
      end,
      r = function()
        M.decide(spec.task, stage, awaiting and digest or nil, true)
      end,
    },
  }
end

-- 最新の試行の記録(failures.txt、エージェント・停止コマンド・ゲートの出力)の末尾。
function views.logs(spec)
  local name = ("task/%s/%s/logs"):format(spec.task, spec.stage)
  local d, err = kojo_json({ "status", "--json", spec.task })
  if not d then
    return error_view(name, "タスク " .. spec.task .. " を読めません", err)
  end
  local s = find_stage(d, spec.stage)
  local lines = { ("タスク %s  段階 %s  最新の試行の記録"):format(spec.task, spec.stage), "q 戻る", "" }
  local dir = s and s.latest_log_dir
  if not dir then
    table.insert(lines, "(まだ試行がありません)")
  else
    table.insert(lines, dir)
    table.insert(lines, "")
    local names = vim.fn.readdir(dir)
    local order = { ["failures.txt"] = 1, ["agent.stderr"] = 2, ["agent.stdout"] = 3, ["stop.stderr"] = 4, ["stop.stdout"] = 5 }
    local files = {}
    for _, n in ipairs(names) do
      if order[n] or n:match("^gate%-.*%.std[eo][ru][rt]$") then
        table.insert(files, n)
      end
    end
    table.sort(files, function(x, y)
      local ox, oy = order[x] or 10, order[y] or 10
      if ox ~= oy then
        return ox < oy
      end
      return x < y
    end)
    for _, n in ipairs(files) do
      local data = read_file(dir .. "/" .. n, M.config.max_bytes) or ""
      local l = split(data)
      table.insert(lines, ("==> %s <== (%d 行)"):format(n, #l))
      local from = math.max(1, #l - M.config.tail_lines + 1)
      if from > 1 then
        table.insert(lines, ("(先頭の %d 行は省略)"):format(from - 1))
      end
      for i = from, #l do
        table.insert(lines, l[i])
      end
      table.insert(lines, "")
    end
  end
  return { name = name, lines = lines, hl = { [1] = "Title" }, cursor = { 1, 0 } }
end

function views.ledger(spec)
  local name = ("task/%s/ledger"):format(spec.task)
  local out, err = kojo({ "log", spec.task })
  if not out then
    return error_view(name, "kojo log を実行できません", err)
  end
  local lines = { "タスク " .. spec.task .. " の記録帳   q 戻る", "" }
  vim.list_extend(lines, split(out))
  return { name = name, lines = lines, hl = { [1] = "Title" }, cursor = { #lines, 0 } }
end

-- worktree の、元のコミットからの差分。外部の diff ツールと textconv は使わない
-- (worktree の .gitattributes は AI が書けるため、それ経由でコマンドを動かさせない)。
function views.diff(spec)
  local name = ("task/%s/diff"):format(spec.task)
  local d, err = kojo_json({ "status", "--json", spec.task })
  if not d then
    return error_view(name, "タスク " .. spec.task .. " を読めません", err)
  end
  if not d.worktree_exists then
    return error_view(name, "worktree が見つかりません", vim.fn.fnamemodify(d.worktree, ":~"))
  end
  local argv = wt_git(d)
  if not argv then
    return error_view(
      name,
      "worktree の .git が本体のリポジトリを指していません(書き換えられた疑い)。安全のため git を実行しません",
      vim.fn.fnamemodify(d.worktree, ":~")
    )
  end
  local title
  if d.base_commit then
    vim.list_extend(argv, { "diff", "--no-color", "--no-ext-diff", "--no-textconv", d.base_commit })
    title = "元のコミット " .. d.base_commit:sub(1, 12) .. " からの差分"
  else
    vim.list_extend(argv, { "log", "-p", "-n", "20", "--no-color", "--no-ext-diff", "--no-textconv" })
    title = "(元のコミットの記録が無い古いタスクなので、最近のコミットを表示)"
  end
  local r, e = run(argv, S.root)
  if not r or r.code ~= 0 then
    return error_view(name, "git を実行できません", e or (r and r.stderr))
  end
  local lines = { ("タスク %s  %s   q 戻る"):format(spec.task, title), "" }
  local body = split(r.stdout or "")
  if #body == 0 then
    table.insert(lines, "(差分はありません)")
  end
  vim.list_extend(lines, body)
  return { name = name, lines = lines, filetype = "diff", cursor = { 1, 0 } }
end

-- ---- 操作 ----

local function render(spec)
  local fn = views[spec.kind]
  local view = fn(spec)
  view.cursor = spec.cursor or view.cursor
  local common = {
    q = function()
      M.pop()
    end,
    R = function()
      M.refresh()
    end,
  }
  view.keys = vim.tbl_extend("keep", view.keys or {}, common)
  show(view)
end

--- 承認・却下。digest は画面で見た中身の要約。
function M.decide(task, stage, digest, reject)
  if not stage then
    notify("段階の行で押してください", WARN)
    return
  end
  if not (stage.state and stage.state.state == "awaiting_approval") then
    notify(("段階 %s は承認待ちではありません(%s)"):format(stage.id, stage.label or "?"), WARN)
    return
  end
  if not digest then
    notify("成果物が足りないか、読み直しが必要なため判断できません(R で更新)", WARN)
    return
  end
  local outs = (stage.outputs and #stage.outputs > 0) and table.concat(stage.outputs, ", ") or "(なし)"
  local args
  if reject then
    local reason = M._input(("段階 %s を却下する理由: "):format(stage.id))
    if not reason or vim.trim(reason) == "" then
      notify("理由が空なので却下しませんでした")
      return
    end
    local msg = ("タスク %s の段階 %s を却下しますか？\n却下は終点です(このタスクは先に進めなくなります)。\n理由: %s"):format(
      task,
      stage.id,
      reason
    )
    if M._confirm(msg) ~= 1 then
      notify("却下しませんでした")
      return
    end
    args = { "reject", task, stage.id, "--reason", reason, "--expect", digest }
  else
    local msg = ("タスク %s の段階 %s を承認しますか？\n%s\n成果物: %s\n(画面で見た中身から変わっていれば、kojo が拒否します)"):format(
      task,
      stage.id,
      stage.agent and M._attempts_text(stage) or "(AI のいない段階)",
      outs
    )
    if M._confirm(msg) ~= 1 then
      notify("承認しませんでした")
      return
    end
    args = { "approve", task, stage.id, "--expect", digest }
  end
  local by = approver()
  if by and by ~= "" then
    vim.list_extend(args, { "--by", by })
  end
  local out, err = kojo(args)
  if out then
    notify(vim.trim(out))
  else
    notify(err, ERROR)
  end
  M.refresh()
end

local function stop_timer()
  if S.timer then
    S.timer:stop()
    S.timer:close()
    S.timer = nil
  end
end

local function start_timer()
  stop_timer()
  if not M.config.refresh_ms or M.config.refresh_ms <= 0 then
    return
  end
  S.timer = vim.uv.new_timer()
  S.timer:start(
    M.config.refresh_ms,
    M.config.refresh_ms,
    vim.schedule_wrap(function()
      if not window_ok() then
        stop_timer()
        return
      end
      local top = S.stack[#S.stack]
      -- 一覧と詳細だけ。入力中(コマンドラインなど)は邪魔しない
      if top and (top.kind == "list" or top.kind == "detail") and vim.api.nvim_get_mode().mode == "n" then
        render(top)
      end
    end)
  )
end

-- setup で受け付ける設定と、その型。
local OPTION_TYPES = {
  cmd = "string",
  by = "string",
  refresh_ms = "number",
  tail_lines = "number",
  max_bytes = "number",
}

--- 設定(lazy.nvim の config などから呼ぶ)。呼ばなくても既定値で動く。
--- 型が違えばエラー(何も変えない)。知らない名前は警告して無視する。
function M.setup(opts)
  opts = opts or {}
  vim.validate("opts", opts, "table")
  -- 先にすべて確かめてから反映する(途中までだけ変わらないように)
  for k, v in pairs(opts) do
    local t = OPTION_TYPES[k]
    if t then
      vim.validate("kojo.setup の " .. k, v, t)
    end
  end
  local unknown = {}
  for k, v in pairs(opts) do
    if OPTION_TYPES[k] then
      M.config[k] = v
    else
      table.insert(unknown, tostring(k))
    end
  end
  if #unknown > 0 then
    table.sort(unknown)
    notify(
      ("setup: 知らない設定 %s は無視しました(使えるのは cmd, by, refresh_ms, tail_lines, max_bytes)"):format(
        table.concat(unknown, ", ")
      ),
      WARN
    )
  end
  -- 開いている画面があれば、自動更新の間隔を反映し直す
  if window_ok() then
    start_timer()
  end
end

--- 画面を開く。task を渡せばそのタスクの詳細から。
function M.open(task)
  S.root = vim.fn.getcwd()
  if window_ok() then
    vim.api.nvim_set_current_win(S.win)
  else
    vim.cmd("tabnew")
    S.win = vim.api.nvim_get_current_win()
  end
  S.stack = { { kind = "list" } }
  if task then
    table.insert(S.stack, { kind = "detail", task = task })
  end
  render(S.stack[#S.stack])
  start_timer()
end

function M.push(spec)
  local top = S.stack[#S.stack]
  if top and window_ok() then
    top.cursor = vim.api.nvim_win_get_cursor(S.win)
  end
  table.insert(S.stack, spec)
  render(spec)
end

function M.pop()
  table.remove(S.stack)
  if #S.stack == 0 then
    M.close()
    return
  end
  render(S.stack[#S.stack])
end

function M.refresh()
  if not window_ok() or #S.stack == 0 then
    return
  end
  local top = S.stack[#S.stack]
  top.cursor = nil
  render(top)
end

function M.close()
  stop_timer()
  S.stack = {}
  if window_ok() then
    if #vim.api.nvim_list_wins() > 1 then
      vim.api.nvim_win_close(S.win, true)
    else
      vim.api.nvim_win_set_buf(S.win, vim.api.nvim_create_buf(true, false))
    end
  end
  S.win = nil
end

-- テスト用: 今の表示。
function M._state()
  return S
end

return M
