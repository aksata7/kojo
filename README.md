# kojo

AI に開発タスクを **決まった工程** で進めさせる、コマンドラインの進行役です。

- 仕様 → 実装 → レビュー → 受け入れ のように段階を分け、AI には段階ごとに決まった入力だけを渡します。
- 各段階は **ゲート**(`cargo test` などのコマンド。終了コード 0 で合格)と **人の承認** で区切ります。不合格なら決まった回数までやり直し、だめなら人に戻します(エスカレーション)。
- AI の作業は、本体とは別の git worktree で行います。経過はすべて記録帳(`kojo log`)に残ります。

## 流れ(組み込みの工程)

| 段階 | AI がすること | 区切り |
|---|---|---|
| `spec` | 仕様書 `SPEC.md` を書く(読み取り専用) | 人の承認 |
| `implement` | `SPEC.md` を受け取って実装する | ゲート `build` と `test` |
| `review` | 別の AI が実装を見て `REVIEW.json` に判定を書く | 判定が `PASS` |
| `accept` | (AI なし) | 人が証拠を見て受け入れる |

組み込みの工程は2つあり、段階は同じです。

- **`sbx`(既定)**: claude を [Docker Sandboxes](https://docs.docker.com/ai/sandboxes/)(`sbx`)の中で動かします。サンドボックスに入るのはそのタスクの worktree だけです。`kojo new` のときに kojo がサンドボックス(名前は `kojo-<タスク id>-<プロジェクトごとの短いハッシュ>`)を作ります。作れなかったタスクは `kojo run` で止まり、AI は動きません。
- **`basic`**: claude をこの PC の上で直接動かします(`--protocol basic`)。sbx が無い環境向けです。

工程は TOML で自由に書けます([protocols/sbx.toml](protocols/sbx.toml)・[protocols/basic.toml](protocols/basic.toml) が見本)。`.kojo/protocols/<名前>.toml` か `~/.config/kojo/protocols/<名前>.toml` に置き、`--protocol <名前>` で選びます。

## 必要なもの

- Linux(macOS は未確認、Windows は WSL2 で)と git
- Rust(ビルド用)
- AI: [Claude Code](https://docs.anthropic.com/en/docs/claude-code) の `claude` コマンド、または OpenAI 互換 API のローカル LLM(llama-server など)
- sbx(既定の工程で使う)。使わない場合は `--protocol basic`
- docker(Rust のプロジェクトでは、ゲートを既定で docker の中で動かす)

## インストール

```bash
git clone <このリポジトリ> kojo
cd kojo
cargo build --release
# target/release/kojo にパスを通す
```

## 使い方

最初に1回だけ、サンドボックスの中の claude が使う認証を登録します(kojo は鍵を扱いません)。

```bash
sbx secret set anthropic
```

対象のリポジトリ(コミットが1つ以上あるもの)で:

```bash
kojo init                                   # .kojo/ を作る(Rust なら設定も書く)
docker pull rust:1.92-slim                  # Rust: ゲートを隔離する docker イメージ(最初に1回)
$EDITOR .kojo/project.toml                  # Rust 以外: ゲートと、AI が書いてよい場所を書く
kojo new t1 --goal "足し算の関数を作る"       # タスクとサンドボックスを作る(id に _ と . は使えない)
kojo run t1                                 # 止まるところまで進める
kojo status t1                              # どこまで進んだか
kojo approve t1 spec                        # 承認して先へ(却下は kojo reject ... --reason "...")
kojo run t1                                 # 続き
kojo log t1                                 # 記録帳
```

AI の作業は、タスク専用の worktree とブランチ `kojo/<task-id>` で行われ、元のフォルダは変わりません。完了すると取り込む手順が表示されるので、中身を確かめてから人がマージします(`kojo status t1` でも出ます):

```bash
git log --oneline HEAD..kojo/t1             # 入るコミット
git diff HEAD...kojo/t1                     # 中身
git merge kojo/t1
```

タスクを並べて進めた場合、マージで競合することがあります。また、ほかのタスクと合わせた結果は kojo のゲートを通っていないので、マージしたら手元でもビルドとテストをしてください。

終わったタスク(完了・却下・エスカレーション)の worktree とサンドボックスは自動では消しません。`kojo status` に片付けのコマンドが出るので、確かめてから実行してください。

`.kojo/project.toml` は、Rust のプロジェクト(`Cargo.toml` がある)なら `kojo init` が次のように書きます(`gate_prefix` は省略。全文は [docs/gates.md](docs/gates.md)):

```toml
writable = ["src/", "tests/"]   # AI が書いてよい場所。外を変えたら不合格
gate_prefix = ["docker", "run", "--rm", "--network", "none", "-v", "{{worktree}}:/work:ro", ...]

[gates]
build = ["cargo", "clippy", "--offline", "--locked", "--all-targets", "--", "-D", "warnings"]
test  = ["cargo", "test", "--offline", "--locked"]
```

`build` は clippy です(コンパイルと、よくない書き方の検査。標準の警告が 1 つでもあれば不合格)。もっと厳しくするなら、`Cargo.toml` の `[lints.clippy]` に書きます(`writable` の外なので、AI は緩められません)。

依存のクレートがあるなら、ゲートの中はネットが無いので、先にキャッシュへ入れておきます([docs/gates.md](docs/gates.md) の 1)。

### コマンド

| コマンド | 内容 |
|---|---|
| `kojo init` | `.kojo/` を作る |
| `kojo new <task-id> [--protocol <名前>] --goal "..."` | タスクと worktree を作る(工程の既定は `sbx`) |
| `kojo run <task-id>` | 止まるところまで進める |
| `kojo status [<task-id>] [--json]` | 状態を表示 |
| `kojo approve <task-id> <stage> [--by <name>] [--expect <digest>]` | 承認 |
| `kojo reject <task-id> <stage> --reason "..." [--by <name>] [--expect <digest>]` | 却下 |
| `kojo log <task-id>` | 記録帳を表示 |
| `kojo bench <bench.toml>` | 課題 × 工程を順に実行し、結果を CSV に書く |

`kojo run` の終了コード: `0` 完了 / `10` 承認待ち / `11` エスカレーション・却下 / `1` エラー

## 安全について

- 隔離は2か所あり、設定が別です。
  - **AI 本体**: 既定の工程 `sbx` では、claude はサンドボックスの中で動き、そのタスクの worktree しか見えません。
  - **ゲート**(`project.toml` の `gate_prefix`): 下の1つ目。
- **ゲートは AI の書いたコードを実行します**(`build.rs` やテスト)。Rust では `kojo init` が docker で隔離する設定を書きます(ネットなし・worktree は読み取り専用)。`kojo run` は AI を動かす前に、その隔離が使えるかを試し、使えなければ止まります。`gate_prefix = []` にすると隔離せず、あなたの権限でネットにつながったまま動きます → [docs/gates.md](docs/gates.md)
- AI は環境変数を絞って起動し、`writable` の外の変更、ゲート中の書き換え、worktree の `.git` の差し替えを見つけたら止めます。
- 組み込みの工程では、`claude` に Bash を渡さず、読み書きの道具だけで動かします。

## Neovim

タスクの一覧・詳細・差分を見て、そのまま承認できます → [nvim/README.md](nvim/README.md)

## ドキュメント

- [docs/gates.md](docs/gates.md) — ゲートを docker で隔離する
- [docs/M8.md](docs/M8.md) — sbx の中で Claude Code を動かし、小さな課題を1つ最後まで通す手順(隔離の確かめ方を含む)
- [docs/M9.md](docs/M9.md) — 「claude だけ」と「コード生成だけローカル AI」をベンチで比べる手順

## ライセンス

[Apache License 2.0](LICENSE)
