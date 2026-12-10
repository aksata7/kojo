# ゲートを隔離する(gate_prefix)

**Rust のプロジェクト(最上位に `Cargo.toml` がある)では、`kojo init` が下の 2 の設定を自動で書きます**(`--user` には `id -u`:`id -g` の値が入ります)。人がするのは、イメージの取得(`docker pull rust:1.92-slim`)と、依存のクレートがあれば 1 だけです。`build` ゲートは clippy です(`kojo init` の設定。docker の中での clippy はまだ確かめていません。下の「確認済み」は `cargo build` だったときの記録)。`kojo run` と `kojo bench` は、AI を動かす前に、この前置きで `true` を実行して隔離が使えるかを試し、使えなければ止まります。

この手順は **人が手で** 設定して確かめます。Claude Code(開発に使った AI)は `docker` を実行していません。

**確認済み(docker、`rust:1.92-slim`。人が kojo を使わずに直接実行)**:
- worktree の読み取り専用: `touch` が `Read-only file system` で失敗した
- ネットワーク: `/sys/class/net` は `lo` だけ
- 読み取り専用のキャッシュでのビルド: 依存 1 つ(`itoa`)のリポジトリで、1 のあと 2 と同じ条件で `cargo build --offline --locked` が成功した。依存なしの calc では `cargo test --offline --locked` が成功した
- `kojo run` から(4 の 2): calc で偽エージェントの工程を回し、試行 1 で完了した。gate_prefix が空という注意は出なかった
  - 記録帳の `gate_result` の `cmd` が `docker run ... -v <worktree の実際のパス>:/work:ro ... rust:1.92-slim cargo build|test --offline --locked` だった(`{{worktree}}` が置き換わっている)
  - テストの実行ファイルが `/tmp/target/debug/deps/...`(コンテナの中)だった。`cargo test` はこのパスを標準エラーに出すので、`gate-test.stderr` で確かめる
  - worktree に `target/` ができていなかった

**対象外**: podman(使う予定がないため確かめていない)

## なぜ要るか

ゲート(`cargo build` / `cargo test`)と bench の隠しテストは、**AI の書いたコードを実行します**。

- `cargo build` は `build.rs` や手続きマクロを実行します。`--offline` を付けても止まりません。
- `cargo test` は、AI の書いたテストを実行します。

`gate_prefix` が空だと、これがこの PC の上で、あなたの権限で、ネットにつながったまま動きます。
`~/.ssh` を読んで外に送ることも、`.kojo/` の記録を書き換えることもできてしまいます。

`gate_prefix` が空のとき、`kojo run` と `kojo bench` は始めに注意を出します。

## kojo 側の守り(設定しなくても効くもの)

- **ゲートの前後で worktree を比べます。** ゲートの実行中に、コミットから変わっているファイルが書き換えられたり、新しく作られたり、なくなったりしたら、やり直さずにその段階で止めます(エスカレーション、`gate-tamper`)。
  - `.gitignore` された場所(`target/` など)への書き込みは止めません。
  - 守れるのは worktree の中だけです。worktree の外(`~` や `.kojo/`)を守るには、下のコンテナが必要です。
- **worktree の `.git` を信じません。** AI は worktree の `.git` ファイルを書き換えて、偽のリポジトリ(設定に `core.fsmonitor` などのコマンドを書いたもの)を指させることができます。kojo は worktree で git を使うとき、本体のリポジトリ側から求めた管理ディレクトリを `--git-dir` で直接渡すので、偽の設定は読みません。エージェントやゲートのあとに `.git` が書き換えられていたら、やり直さずに止めます(エスカレーション、`git-tamper`)。nvim の差分画面も、その場合は git を実行しません。
  - 止まった worktree を、自分で `git` や エディタの git 連携で開く前に、`.git` の中身(`gitdir: <本体>/.git/worktrees/<名前>` の1行)を確かめてください。
- **端末に出す文字から制御文字を取り除きます。** AI の出力にエスケープシーケンスが混ざっていても、`kojo run` / `log` / `status` / `bench` の表示では `\x1b` のような見える形になります。

## 1. 依存のキャッシュを用意する(人が行う。ネットあり)

ゲートの中はネットが無いので、依存のクレートは先にキャッシュ(docker のボリューム)へ入れておきます。
**AI の手が入っていない、元のリポジトリ** で行います。AI は `Cargo.toml` を変えられない(`writable` の外)ので、依存はこのキャッシュで足ります。

```bash
docker pull rust:1.92-slim
```

```bash
docker run --rm -v kojo-cargo-registry:/cargo/registry -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/tmp/t -v "$PWD":/work:ro -w /work rust:1.92-slim cargo build --locked --tests
```

- `--tests` を付けて、テスト用の依存も取ってきます。
- 依存を変えたら(人が `Cargo.toml` を変えてコミットしたら)、もう一度実行します。

## 2. project.toml に書く

`.kojo/project.toml` に足します。`1000:1000` は `id -u` と `id -g` の値です。

```toml
gate_prefix = ["docker", "run", "--rm", "-i", "--pull=never", "--network", "none",
  "--user", "1000:1000", "--cap-drop", "ALL", "--security-opt", "no-new-privileges",
  "--pids-limit", "512", "--memory", "4g",
  "-v", "{{worktree}}:/work:ro", "-w", "/work",
  "--tmpfs", "/tmp:exec",
  "-e", "HOME=/tmp", "-e", "CARGO_HOME=/tmp/cargo", "-e", "CARGO_TARGET_DIR=/tmp/target",
  "-v", "kojo-cargo-registry:/tmp/cargo/registry:ro",
  "rust:1.92-slim"]

[gates]
build = ["cargo", "clippy", "--offline", "--locked", "--all-targets", "--", "-D", "warnings"]
test  = ["cargo", "test", "--offline", "--locked"]
```

| 設定 | 理由 |
|---|---|
| `--network none` | 外へ送れないようにする |
| `{{worktree}}:/work:ro` | worktree だけを、**読み取り専用** で見せる。`.kojo/`・`~`・元のリポジトリの `.git` は見えない |
| `--tmpfs /tmp` と `CARGO_TARGET_DIR` | ビルドの出力は、使い捨ての /tmp に置く |
| キャッシュは `:ro` | 書き込み可にすると、ゲートで動いたコードがキャッシュのクレートを書き換えて、次のタスクのビルドを汚せる。キャッシュに入れるのは 1 の人の手だけ |
| `--user`・`--cap-drop ALL`・`no-new-privileges` | root で動かさず、権限を落とす |
| `--pids-limit`・`--memory` | 暴走(fork 爆弾など)の上限 |
| `--pull=never` とイメージの版の固定 | 勝手に別のイメージを取ってこない |
| `--locked` | `Cargo.lock` を書き換えようとしたら失敗させる(worktree は読み取り専用なので、どのみち書けない) |

注意:
- ゲートごとにコンテナが新しくなるので、`build` と `test` で2回ビルドします。遅ければ、ゲートを `test` の1つにまとめても構いません(`cargo test` はビルドもします)。
- bench の隠しテストにも、同じ前置きが付きます。
- podman を使う場合は、`docker` を `podman` に変え、`--user` の代わりに `--userns=keep-id` が必要になるかもしれません(対象外にしたので、確かめていません)。

## 3. 足りないこと(仕組みだけでは守れないもの)

- **`tests/` を書き換えられる**: `writable` に `tests/` があると、実装役がテストを弱められます。最後の守りは、隠しテスト(bench)と人の確認です。
- **レビュー役へのプロンプトインジェクション**: コードのコメントでレビュー役を誘導できます。判定の形式は縛っていますが、中身の判断は揺らぎます。
- **マージしたあと**: マージしたコードを普段どおりビルドすれば、そこでこの PC の上で実行されます。マージの前に、人が差分を読む必要があります。

## 4. 確かめる(結果を貼ってください)

1. 2 の前置きで、コンテナの中から次のことを確かめます(`kojo` を使わずに、直接)。

   ```bash
   docker run --rm -i --pull=never --network none --user 1000:1000 --cap-drop ALL --security-opt no-new-privileges -v "$PWD":/work:ro -w /work --tmpfs /tmp:exec -e HOME=/tmp rust:1.92-slim sh -c 'touch /work/x 2>&1; ls /home 2>&1; cat /sys/class/net/*/operstate 2>&1; ls /sys/class/net'
   ```

   期待する結果:
   - `touch` が `Read-only file system` で失敗する
   - `/home` に何もない
   - ネットワークは `lo` だけ

2. ビルドとテストが通るか: 2 を設定したリポジトリで、ゲートだけ通るタスク(M8 の課題など)を `kojo run` します。

3. M7 の自動テストも、同じ docker で実行できます。

   ```bash
   cargo test --test gate_prefix -- --ignored
   ```
