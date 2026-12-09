-- kojo.nvim のテスト。tests/nvim.rs から `nvim --headless --clean -l` で起動される。
-- 失敗したら error() で終了コード 1。最後まで通れば KOJO_NVIM_OK を出す。
local repo = assert(os.getenv("KOJO_REPO"))
vim.opt.rtp:prepend(assert(os.getenv("KOJO_PLUGIN")))
vim.cmd.runtime("plugin/kojo.lua")
local kojo = require("kojo")
vim.cmd.cd(repo)

local notes = {}
vim.notify = function(m, l)
  table.insert(notes, { msg = m, level = l })
end

-- 0. setup(lazy.nvim の config から呼ばれる形)
assert(type(kojo.setup) == "function", "setup がある")
kojo.setup() -- 引数なしでも動く
kojo.setup({})
assert(#notes == 0, "正しい setup では何も言わない")
-- 型が違えばエラーで、何も変えない(前にある正しい値も反映しない)
local before = vim.deepcopy(kojo.config)
local ok, err = pcall(kojo.setup, { by = "x", refresh_ms = "fast" })
assert(not ok and tostring(err):find("refresh_ms", 1, true), "型違いはエラー: " .. tostring(err))
assert(vim.deep_equal(kojo.config, before), "エラーのときは何も変えない")
assert(not pcall(kojo.setup, "x"), "表でなければエラー")
-- 知らない名前は警告して無視、ほかは反映する
kojo.setup({ by = "someone", bogus = 1, refesh_ms = 5 })
assert(#notes == 1 and notes[1].level == vim.log.levels.WARN, "知らない名前は警告")
assert(notes[1].msg:find("bogus, refesh_ms", 1, true), notes[1].msg)
assert(kojo.config.by == "someone" and kojo.config.bogus == nil, "ほかは反映")
notes = {}
-- 本番の設定(以降のテストはこの値で動く)
kojo.setup({ cmd = assert(os.getenv("KOJO_BIN")), by = "tester", refresh_ms = 0 })
local confirms, confirm_answer, input_answer = {}, 1, ""
kojo._confirm = function(m)
  table.insert(confirms, m)
  return confirm_answer
end
kojo._input = function()
  return input_answer
end

local function lines()
  return vim.api.nvim_buf_get_lines(0, 0, -1, false)
end
local function text()
  return table.concat(lines(), "\n")
end
local function check(cond, msg)
  if not cond then
    error(msg .. "\n--- 画面 ---\n" .. text(), 2)
  end
end
local function has(s)
  return text():find(s, 1, true) ~= nil
end
local function goto_line(s)
  for i, l in ipairs(lines()) do
    if l:find(s, 1, true) then
      vim.api.nvim_win_set_cursor(0, { i, 0 })
      return
    end
  end
  check(false, "行が見つかりません: " .. s)
end
local function press(k)
  vim.api.nvim_feedkeys(vim.keycode(k), "x", false)
end
local function read(path)
  local f = io.open(path, "rb")
  if not f then
    return nil
  end
  local s = f:read("*a")
  f:close()
  return s
end
local function stage_state(task, idx)
  local st = vim.json.decode(read(repo .. "/.kojo/tasks/" .. task .. "/state.json"))
  return st.stages[idx].state
end
local function last_note()
  return notes[#notes] or { msg = "" }
end
local function exists(p)
  return vim.uv.fs_stat(p) ~= nil
end
local approval1 = repo .. "/.kojo/tasks/0001/approvals/a.json"
local approval2 = repo .. "/.kojo/tasks/0002/approvals/a.json"

-- 1. 一覧
vim.cmd("Kojo")
check(vim.api.nvim_buf_get_name(0) == "kojo://list", "一覧のバッファ名")
check(has("0001") and has("0002"), "タスクが並ぶ")
check(has("★ 承認待ち: a"), "承認待ちの印")
check(vim.bo.buftype == "nofile" and not vim.bo.modifiable, "使い捨て・書き換え不可")

-- 1b. 選んでいる項目の強調: カーソルのあるタスクの行(id の行と目的の行)だけ
local function selected()
  local rows = {}
  for _, m in ipairs(vim.api.nvim_buf_get_extmarks(0, kojo.sel_ns, 0, -1, { details = true })) do
    check(m[4].line_hl_group == "KojoSelected", "強調の色")
    table.insert(rows, vim.api.nvim_buf_get_lines(0, m[2], m[2] + 1, false)[1])
  end
  return rows
end
-- headless で feedkeys したキーでは CursorMoved が起きないので、動かしたあとで起こす
-- (実際の Neovim では、カーソルが動くたびに Neovim が起こす)。
local function move(keys)
  press(keys)
  vim.api.nvim_exec_autocmds("CursorMoved", { buffer = 0 })
end
check(vim.wo.cursorline, "今の行も見える")
local sel = selected()
check(#sel == 2 and sel[1]:find("0001", 1, true) and sel[2]:find("目的", 1, true), "最初は 0001 が選ばれている: " .. vim.inspect(sel))
move("j")
sel = selected()
check(#sel == 2 and sel[1]:find("0001", 1, true), "目的の行でも同じタスク: " .. vim.inspect(sel))
move("j")
sel = selected()
check(#sel == 2 and sel[1]:find("0002", 1, true), "下に動くと 0002: " .. vim.inspect(sel))
move("gg")
check(#selected() == 0, "見出しの行では何も強調しない")
check(vim.api.nvim_get_hl(0, { name = "KojoSelected" }).link == "Visual", "既定の色は Visual")

-- 2. 詳細
goto_line("0001")
press("<CR>")
check(has("タスク 0001") and has("承認待ち") and has("成果物: A.md"), "詳細")
local function stage_line(id)
  for _, l in ipairs(lines()) do
    if l:match("^  " .. id .. " ") then
      return l
    end
  end
  check(false, "段階の行が無い: " .. id)
end
check(stage_line("a"):find("承認が必要", 1, true), "承認前は「承認が必要」")
check(not stage_line("b"):find("承認", 1, true), "承認の無い段階には出さない")
check(stage_line("a"):find("1 回目で合格(最大 1 回)", 1, true), "試行は言葉で: " .. stage_line("a"))
check(stage_line("b"):find("最大 2 回", 1, true) and not stage_line("b"):find("回目", 1, true), "未着手: " .. stage_line("b"))
check(not has("試行 "), "数字だけの表示が残っていない")
check(has("「最大 N 回」は"), "意味の説明")
-- 詳細でも、カーソルの段階の行(下の説明の行も含む)が強調される
sel = selected()
check(#sel >= 2 and sel[1]:match("^  a ") and table.concat(sel, "\n"):find("成果物: A.md", 1, true), "段階 a が選ばれている: " .. vim.inspect(sel))
for _, l in ipairs(sel) do
  check(not l:match("^  b "), "ほかの段階は強調しない")
end
check(vim.api.nvim_win_get_cursor(0)[1] == (function()
  for i, l in ipairs(lines()) do
    if l:match("^  a ") then
      return i
    end
  end
end)(), "カーソルは最初の段階の行")

-- 3. 成果物
press("<CR>")
check(has("==> A.md <==") and has("spec"), "成果物の中身")
check(has("a 承認 / r 却下"), "承認待ちなら判断できる案内")
check(vim.bo.filetype == "markdown", "成果物が1つなら種類を付ける")
press("q")
check(has("タスク 0001"), "q で詳細に戻る")

-- 4. 記録帳、差分、試行の記録
press("l")
check(has("task_created") and has("agent_run"), "記録帳")
press("q")
press("d")
check(vim.bo.filetype == "diff" and has("A.md"), "差分")
press("q")
goto_line("  a ")
press("e")
check(has("attempt-1") and has("==> agent.stdout <=="), "試行の記録")
press("q")

-- 5. 見たあとで中身が変わったら、承認できない(モードラインも仕込む)
local handoff = repo .. "/.kojo/tasks/0001/handoffs/a/A.md"
local f = assert(io.open(handoff, "wb"))
f:write("spec\nvim: set sw=13 ft=lua :\n")
f:close()
goto_line("  a ")
press("a")
check(#confirms == 1, "確認が出る")
check(last_note().level == vim.log.levels.ERROR and last_note().msg:find("変わっています", 1, true), "kojo が拒否: " .. last_note().msg)
check(stage_state("0001", 1).state == "awaiting_approval" and not exists(approval1), "承認されていない")

-- 6. 読み直した成果物: モードラインは効かない
goto_line("  a ")
press("<CR>")
check(has("vim: set sw=13 ft=lua :"), "変わった中身が見える")
check(vim.bo.shiftwidth ~= 13 and vim.bo.filetype == "markdown", "モードラインが効いていない")

-- 7. いいえなら何もしない、はいなら承認(この画面で見た中身について)
confirm_answer = 2
press("a")
check(last_note().msg:find("承認しませんでした", 1, true), "いいえ")
check(not exists(approval1), "承認ファイルが無い")
confirm_answer = 1
press("a")
check(stage_state("0001", 1).state == "approved", "承認された")
check(stage_state("0001", 1).by == "tester", "承認者")
check(read(approval1):find('"by": "tester"', 1, true), "承認ファイル")
press("q")
check(stage_line("a"):find("承認: tester", 1, true) and not stage_line("a"):find("承認が必要", 1, true), "承認後は承認者: " .. stage_line("a"))
press("<CR>")

-- 8. 承認待ちでない段階では判断しない
press("q")
goto_line("  b ")
local n = #confirms
press("a")
check(#confirms == n and last_note().msg:find("承認待ちではありません", 1, true), "承認待ちでない")

-- 9. 却下: 理由が空なら何もしない、確認でいいえなら何もしない、両方そろえば却下
press("q")
goto_line("0002")
press("<CR>")
input_answer = ""
press("r")
check(last_note().msg:find("理由が空", 1, true) and not exists(approval2), "理由が空")
input_answer = "やり直し"
confirm_answer = 2
press("r")
check(not exists(approval2), "確認でいいえ")
confirm_answer = 1
press("r")
check(stage_state("0002", 1).state == "rejected", "却下された")
check(stage_state("0002", 1).reason == "やり直し", "却下の理由")

-- 10. トークンの目安・担当した AI・段階で変わったコード・AI の最後のメッセージ(0003 は最後まで進めた)
check(kojo._fmt_tokens(999) == "999" and kojo._fmt_tokens(12345) == "12.3k" and kojo._fmt_tokens(1234567) == "1.2M", "トークンの短い表示")
press("q")
goto_line("0003")
press("<CR>")
check(has("トークン(目安): claude 入力 246 / 出力 90(API 換算 $1.00)"), "タスク全体のトークン: " .. text())
check(has("      AI: fake(手元)"), "担当した AI")
check(has("      トークン: claude 入力 123 / 出力 45(API 換算 $0.50)"), "段階ごとのトークン")
check(has("サブスクなら請求額ではなく目安"), "目安の説明")
check(not has("ローカル 入力"), "ローカル AI を使っていなければ出さない")
goto_line("  b ")
press("<CR>")
check(has("AI: fake(手元)") and has("トークン: claude 入力 123"), "段階の画面の見出し")
check(has("この段階で変わったファイル") and has("+// b"), "段階 b のコードの差分: " .. text())
check(has("==> B.md <==") and not has("+impl"), "成果物は上に出し、差分の節には重ねない")
check(has("==> AI の最後のメッセージ <==") and has("完了しました"), "AI の最後のメッセージ")
press("q")
goto_line("  c ")
press("<CR>")
check(has("==> R.json <==") and has("完了しました"), "review の画面に判定とメッセージ")
check(not has("この段階で変わったファイル"), "成果物しか変えない段階には差分の節が無い")
press("q")
goto_line("  a ")
press("<CR>")
check(not has("AI の最後のメッセージ"), "メッセージの無い段階には出さない")
press("q")

-- 11. 閉じる
press("q")
check(vim.api.nvim_buf_get_name(0) == "kojo://list", "一覧に戻る")
check(has("却下"), "一覧が更新されている")
press("q")
check(kojo._state().win == nil, "閉じた")

io.stdout:write("KOJO_NVIM_OK\n")
