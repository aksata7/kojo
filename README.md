# kojo

AI に開発タスクを **決まった工程** で進めさせる、コマンドラインの進行役です。

- 仕様 → 実装 → レビュー → 受け入れ のように段階を分け、AI には段階ごとに決まった入力だけを渡します。
- 各段階は **ゲート**(`cargo test` などのコマンド。終了コード 0 で合格)と **人の承認** で区切ります。不合格なら決まった回数までやり直し、だめなら人に戻します(エスカレーション)。
- AI の作業は、本体とは別の git worktree で行います。経過はすべて記録帳(`kojo log`)に残ります。

## 流れ(組み込みの工程 `basic`)

| 段階 | AI がすること | 区切り |
|---|---|---|
| `spec` | 仕様書 `SPEC.md` を書く(読み取り専用) | 人の承認 |
| `implement` | `SPEC.md` を受け取って実装する | ゲート `build` と `test` |
| `review` | 別の AI が実装を見て `REVIEW.json` に判定を書く | 判定が `PASS` |
| `accept` | (AI なし) | 人が証拠を見て受け入れる |

工程は TOML で自由に書けます([protocols/basic.toml](protocols/basic.toml) が見本)。`.kojo/protocols/<名前>.toml` か `~/.config/kojo/protocols/<名前>.toml` に置き、`--protocol <名前>` で選びます。

## 必要なもの

- Linux(macOS は未確認、Windows は WSL2 で)と git
- Rust(ビルド用)
- AI: [Claude Code](https://docs.anthropic.com/en/docs/claude-code) の `claude` コマンド、または OpenAI 互換 API のローカル LLM(llama-server など)
- あると安全: docker(ゲートの隔離)、sbx(AI をサンドボックスの中で動かす)

## インストール

```bash
git clone <このリポジトリ> kojo
cd kojo
cargo build --release
# target/release/kojo にパスを通す
```

## 使い方

対象のリポジトリ(コミットが1つ以上あるもの)で:

```bash
kojo init                                   # .kojo/ を作る
$EDITOR .kojo/project.toml                  # ゲートと、AI が書いてよい場所を書く
kojo new 0001 --goal "足し算の関数を作る"     # タスクを作る(工程は basic)
kojo run 0001                               # 止まるところまで進める
kojo status 0001                            # どこまで進んだか
kojo approve 0001 spec                      # 承認して先へ(却下は kojo reject ... --reason "...")
kojo run 0001                               # 続き
kojo log 0001                               # 記録帳
```

`.kojo/project.toml` の例(Rust):

```toml
writable = ["src/", "tests/"]   # AI が書いてよい場所。外を変えたら不合格
gate_prefix = []                # ゲートを隔離する前置き(下の「安全について」)

[gates]
build = ["cargo", "build", "--offline"]
test  = ["cargo", "test", "--offline"]
```

### コマンド

| コマンド | 内容 |
|---|---|
| `kojo init` | `.kojo/` を作る |
| `kojo new <task-id> [--protocol <名前>] --goal "..."` | タスクと worktree を作る |
| `kojo run <task-id>` | 止まるところまで進める |
| `kojo status [<task-id>] [--json]` | 状態を表示 |
| `kojo approve <task-id> <stage> [--by <name>] [--expect <digest>]` | 承認 |
| `kojo reject <task-id> <stage> --reason "..." [--by <name>] [--expect <digest>]` | 却下 |
| `kojo log <task-id>` | 記録帳を表示 |
| `kojo bench <bench.toml>` | 課題 × 工程を順に実行し、結果を CSV に書く |

`kojo run` の終了コード: `0` 完了 / `10` 承認待ち / `11` エスカレーション・却下 / `1` エラー

## 安全について

- **ゲートは AI の書いたコードを実行します**(`build.rs` やテスト)。`gate_prefix` を空のままにすると、あなたの権限でネットにつながったまま動きます。docker で隔離する設定を強く勧めます → [docs/gates.md](docs/gates.md)
- AI は環境変数を絞って起動し、`writable` の外の変更、ゲート中の書き換え、worktree の `.git` の差し替えを見つけたら止めます。
- 組み込みの工程では、`claude` に Bash を渡さず、読み書きの道具だけで動かします。

## Neovim

タスクの一覧・詳細・差分を見て、そのまま承認できます → [nvim/README.md](nvim/README.md)

## ドキュメント

- [docs/gates.md](docs/gates.md) — ゲートを docker で隔離する
- [docs/M8.md](docs/M8.md) — sbx の中で Claude Code を動かし、小さな課題を1つ最後まで通す手順
- [docs/M9.md](docs/M9.md) — 「claude だけ」と「コード生成だけローカル AI」をベンチで比べる手順

## ライセンス

[Apache License 2.0](LICENSE)
