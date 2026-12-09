-- kojo.nvim: kojo のタスクを Neovim の中で見る・承認する画面。
-- 本体は lua/kojo/init.lua。使い方は nvim/README.md。
if vim.g.loaded_kojo then
  return
end
vim.g.loaded_kojo = 1

vim.api.nvim_create_user_command("Kojo", function(o)
  require("kojo").open(o.args ~= "" and o.args or nil)
end, { nargs = "?", desc = "kojo のタスク一覧(引数があればそのタスクの詳細)を開く" })

vim.api.nvim_create_user_command("KojoRefresh", function()
  require("kojo").refresh()
end, { desc = "kojo の画面を更新する" })
