# レビューの手順

Memnive の変更（PR・ブランチ・未コミットの差分）を、短い時間で見落としなくレビューするための手順です。読む順番、揃って変わるはずの組、壊すと影響が大きい場所、走らせる検査の選び方をまとめます。ビルドとテストのコマンドの詳しい説明は[開発ガイド](development.md)にあります。

## 目次

- [全体の流れ](#全体の流れ)
- [1. 対象の差分を決める](#1-対象の差分を決める)
- [2. 行を読まないファイルを分ける](#2-行を読まないファイルを分ける)
- [3. 差分を領域に分ける](#3-差分を領域に分ける)
- [4. 定義から入口へ向かって読む](#4-定義から入口へ向かって読む)
- [5. 揃って変わるはずの組を確かめる](#5-揃って変わるはずの組を確かめる)
- [6. 影響が大きい場所を重点的に読む](#6-影響が大きい場所を重点的に読む)
- [7. 影響する検査だけを走らせる](#7-影響する検査だけを走らせる)
- [8. 落ちた試験を切り分ける](#8-落ちた試験を切り分ける)
- [9. 結果を報告する](#9-結果を報告する)
- [関連ドキュメント](#関連ドキュメント)

## 全体の流れ

1. 対象の差分を決め、手元の作業と混ざらない場所に取り出す。
2. 行を読まないファイル（ロックファイル・生成物・バイナリ）を分け、代わりの確かめ方に置き換える。
3. 残りを領域に分け、どの領域が変わったかで読む範囲と検査を決める。
4. 定義（契約・権限）から入口（CLI・MCP・Dashboard・Hook）へ向かって読む。
5. 揃って変わるはずの組に欠けがないかを確かめる。
6. 影響が大きい場所に触れていれば、そこを重点的に読む。
7. 影響する検査だけを走らせる。
8. 指摘を、場所・起きること・根拠と一緒に報告する。

時間が足りないときは、5 と 6 を優先します。このリポジトリでは 1 つの操作の定義が、契約・権限の表・Worker・入口・テスト・文書に分かれています。見落としは、1 つのファイルの中の誤りよりも、対になる場所の直し忘れで起きやすいためです。

## 1. 対象の差分を決める

比較元と比較先をコミットで固定し、差分の大きさを先に見ます。例の `main` と `HEAD` は対象のブランチ名やコミット ID に置き換えます。以降の例も同じシェルで実行します。

```sh
base=$(git rev-parse --verify main^{commit})
head=$(git rev-parse --verify HEAD^{commit})
git diff --stat "$base...$head"
git log --oneline "$base..$head"
```

未コミットの変更をレビューするときは、ステージ済み・未ステージ・未追跡を分けて数えます。未追跡のファイルは `git diff` に出ません。

```sh
git status --short
git diff --cached --stat
git diff --stat
```

PR や他のブランチは、手元の未コミットの変更が混ざらないように別の worktree に取り出します。

```sh
git worktree add --detach ../mn-review "$head"
```

worktree で検査を走らせるときは、次の 2 点に気を付けます。

- **Dashboard の資産がありません。** `packages/dashboard/dist` と `dist-desktop` は Git の管理外なので、資産を埋め込む feature のビルドは止まります。worktree で `pnpm install --frozen-lockfile` と `pnpm run build:desktop` を実行します。Desktop を対象にしない検査だけなら、`MEMNIVE_DASHBOARD_ASSETS_DIR` に生成済みの `dist` の絶対パスを指定する方法でも足ります。
- **一時 home のパスを短くします。** Worker の Unix ソケットはデータの置き場所の下（`run/worker.sock`）に作ります。試験の一時 home やデータの置き場所が深いと、パスの長さの上限を超えて試験が落ちます。

## 2. 行を読まないファイルを分ける

次のファイルは行を通して読まず、右の方法で確かめます。どれも Git で管理しているので、確かめること自体は省きません。

| ファイル                                    | 行を読む代わりに確かめること                                                                                                                                                                               |
| ------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `Cargo.lock`・`pnpm-lock.yaml`              | 名前・解決した版・取得元が変わったパッケージを拾います。`Cargo.toml`・`package.json` を変えなくても、解決した版は変わります。`Cargo.lock` では Git の rev と、`memnive-core` が 1 つだけであることも見ます |
| `contracts/generated/`                      | 正本の `contracts/src` を読み、`pnpm run schema:check` で生成物との一致を確かめます                                                                                                                        |
| `crates/memnive/assets/history-parser.wasm` | `crates/history-guest` を読み、`pnpm run check:history-guest` で埋め込み済みの Wasm との一致を確かめます                                                                                                   |
| `benchmarks/results/`                       | 保存した実測の結果です。採点や測定条件を変えた差分では、`benchmarks/README.md` の数値と条件が結果と合っているかを確かめます                                                                                |

一致の確認には `pnpm run schema:check` を使います。`pnpm run contracts:generate` は生成先を消して書き直すので、レビュー対象の生成物を上書きします。

`test/fixtures/rust-migration/` の期待値は行を読みます。期待値を実装の出力に合わせただけの変更でないか、仕様の変更として説明が付くかを確かめます。

ロックファイルと生成物を分けた差分は、次のように取れます。

```sh
git diff "$base...$head" -- . \
  ':(exclude)Cargo.lock' ':(exclude)pnpm-lock.yaml' \
  ':(exclude)contracts/generated' ':(exclude)benchmarks/results'
```

## 3. 差分を領域に分ける

変わったファイルを領域ごとに数えます。`crates/memnive/src` の下は、モジュールごとに分けて数えます。

```sh
git diff --name-only "$base...$head" |
  awk -F/ '{
    n = 2
    if ($1 == "crates" || $1 == "packages") n = 3
    if ($1 == "crates" && $3 == "src") n = 4
    if (n > NF) n = NF
    s = $1
    for (i = 2; i <= n; i++) s = s "/" $i
    print s
  }' | sort | uniq -c | sort -rn
```

領域ごとの役割と、最初に読む場所は次のとおりです。コードの配置の詳しい表は[開発ガイドの「コードの配置」](development.md#コードの配置)にあります。

| 領域                                                     | 役割                                                      | 最初に読む場所                                                               |
| -------------------------------------------------------- | --------------------------------------------------------- | ---------------------------------------------------------------------------- |
| `contracts/src`                                          | 公開 API・Worker の API・公開ファイル形式の定義（Zod）    | 変わった定義と `registry.ts`                                                 |
| `crates/memnive-protocol`                                | 通信の共通部分。操作の権限・振り分け、Session、中継の契約 | `methods.rs` の `operations!`                                                |
| `crates/memnive/src/worker`                              | Worker。core への操作、LLM・Vector の仕事、中継           | `dispatcher` の該当する操作                                                  |
| `crates/memnive/src` の `cli_*`・`mcp`・`hook`           | 入口。入力の検証と出力の変換                              | 変わった入口と、同じ操作を呼ぶほかの入口                                     |
| `crates/memnive/src/dashboard`・`crates/memnive-desktop` | Dashboard の HTTP の入口と、Desktop の入口                | 経路とリクエストの検証（`dashboard/requests.rs`）                            |
| `packages/dashboard/src`                                 | Dashboard の画面と API クライアント                       | API クライアントと、変わった画面                                             |
| `crates/memnive/src/integration`・`cli_setup`            | エージェントの設定ファイルの書き換えと復元、導入と削除    | 書き換える処理と、その復元                                                   |
| `crates/memnive/src/platform`・`ipc`                     | OS ごとの処理、Worker との接続                            | `platform/unix.rs` と `platform/windows.rs`、`ipc/local.rs` の OS ごとの分岐 |
| `crates/history-guest`                                   | 履歴の parser（Wasm にして埋め込む）                      | guest の変更と、ホスト側の制限（`history/parser.rs`）                        |
| `install.sh`・`install.ps1`・`scripts`・`.github`        | 配布版の導入、リリース、CI                                | 配布物を作る側と読む側の対応する箇所                                         |
| `docs`・`README.md`                                      | 利用者向け・開発者向けの文書                              | 実装と照らす記述（コマンド名・既定値・エラーコード）                         |

memnive-core と psynive-core は別のリポジトリで、ルートの `Cargo.toml` が rev で固定しています。DB のスキーマ、知識グラフ、LLM への指示、人格の DB と学びはそちらにあるので、このリポジトリの差分には出ません。rev が変わった差分では、[開発ガイドの手順](development.md#memnive-corepsynive-coreのrevを上げる)に沿って、core 側の旧 rev から新 rev までの差分も読みます。

## 4. 定義から入口へ向かって読む

複数の領域にまたがる変更は、次の順で読みます。後ろの層は前の層の定義に従うので、前から読むと、後ろで食い違いに気付けます。

1. **契約**（`contracts/src`）。項目名・型・値域・必須かどうか・既定値。
2. **権限と振り分け**（`crates/memnive-protocol/src/methods.rs`）。どの種類の接続がその操作を呼べるか、結果が分からないときに再送してよいか、中継でどう扱うか。
3. **Worker**（`crates/memnive/src/worker`）。操作の実装、取消し、失敗したときの状態。
4. **入口**（CLI・MCP・Dashboard・Hook）。入力の検証、出力の変換、終了コード。
5. **テスト**。変えた動きを外から確かめているか。期待値だけを書き換えていないか。
6. **文書**。コマンド名・フラグ・既定値・エラーコードが実装と合っているか。

操作を足した・変えた差分では、操作名で全体を検索すると、関わる層が一度に並びます。差分に出ていない層が、直し忘れの候補です。未コミットの変更をレビューするときは、未追跡のファイルも探すように `--untracked` を付けます。

```sh
git grep -n --untracked 'admin\.persona\.belief\.delete' -- contracts/src crates packages test docs
```

入口ごとに公開する操作は違うので、ある入口にだけ操作がないことは、それだけでは欠けではありません。`operations!` の許可の列（CLI・MCP・Dashboard・Hook の順）は、Worker への接続の種類ごとの許可です。コマンドの名前とは一致しません。たとえば `memnive tool` は CLI のコマンドですが、MCP の種類で、Hook なし・管理権限なしで接続します。どの入口から届くかは、許可の列に加えて、入口の接続の作り方と、tool・action を選ぶ処理で確かめます。

1 つの領域に収まる変更は、その領域と、次の章の表で対になる場所だけを読みます。大きいファイル（`tests/cli_setup.rs`、`integration/adapters_tests.rs`、`dashboard.css` など）は通して読まず、実装は関数、テストはテスト名の単位で追います。

## 5. 揃って変わるはずの組を確かめる

左が変わっていたら、右も変わっているか、変えなくてよい理由があるかを確かめます。

| 変わったもの                                                     | 揃って変わるはずのもの                                                                                                                                                                                                                                                                                                                                    |
| ---------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `contracts/src` の定義                                           | `contracts/generated` の生成物、`registry.ts` の登録、Rust 側の検証（Worker の操作は `memnive-protocol/src/contract.rs`、MCP の tool は `mcp/contracts.rs`、Dashboard は `contract_validation.rs`）、その型を使う Dashboard の画面                                                                                                                        |
| 中継の契約に入るもの                                             | 契約ハッシュの期待値（`crates/memnive/tests/relay_contract.rs`）。下の「中継の契約ハッシュ」を参照                                                                                                                                                                                                                                                        |
| Worker の操作の追加・削除                                        | `methods.rs` の `operations!`（名前順に並べる）、契約、`dispatcher` の振り分け、最小の入力（`worker/operation_inputs.json`）、その操作を呼ぶ入口                                                                                                                                                                                                          |
| CLI の引数（`cli_args.rs`）                                      | ヘルプ、`docs/guide/*.md` と `README.md` のコマンドの説明                                                                                                                                                                                                                                                                                                 |
| MCP の tool・action                                              | tool の契約と説明、`docs/references/mcp-interface-and-search.md` と `docs/references/*.md`、同じ操作を呼ぶ `memnive tool`、tool 名の列挙（`contracts/src/cui.ts`・`mcp-memory.ts`・`test/runtime/runtime-layer-checks.mjs`）。tool の名前を変えたら、Hook が保存・忘却の呼出しを見分ける名前（`hook.rs`・`hook/`）と、設定に書く matcher（`integration`） |
| 保存の基準の文面（`lib.rs` の `save_criteria!`）                 | 同じ文面を使う 4 か所（MCP の指示、導入する利用指示、保存の SKILL、Hook の促し）                                                                                                                                                                                                                                                                          |
| Dashboard の封筒・操作                                           | `contracts/src/dashboard.ts`、`crates/memnive/src/dashboard/requests.rs`、画面の API クライアント。HTTP と Desktop の両方の入口、管理要求・応答のスキーマを含む中継の契約ハッシュ                                                                                                                                                                         |
| Desktop のコマンド                                               | 画面からの呼出し（`packages/dashboard/src/desktop.tsx`）、実装と登録（`memnive-desktop/src/main.rs`）、宣言（`memnive-desktop/build.rs`）、許可（`capabilities/dashboard.json`）。許可が広すぎないかも見ます                                                                                                                                              |
| Dashboard の資産の作り方（`build.mjs`）                          | HTTP 用の `dist` と Desktop 用の `dist-desktop`、埋め込み（`crates/memnive/build.rs`）、Desktop の CSP（`tauri.conf.json`）                                                                                                                                                                                                                               |
| 人格の分岐（`admin.persona.fork`）                               | `persona fork`・`fork-source`、`memnive-fork-persona`、下見と確定の世代・ダイジェスト、コピーする記憶の公開範囲と復旧                                                                                                                                                                                                                                     |
| 学んだ考えの削除（`admin.persona.belief.delete`）                | `persona belief delete` と Dashboard の **Beliefs**。依存先の下見、状態の版と人格の世代、削除履歴                                                                                                                                                                                                                                                         |
| 学びの方向（`persona.direction.*`・`admin.persona.direction.*`） | CLI・Dashboard・MCP、Hook の保存カウントの除外、Seed と文脈の上限、通常のまとめ処理の送信説明                                                                                                                                                                                                                                                             |
| 技術作業の指示（`admin.persona.work-boundary`）                  | CLI と Dashboard の切替え、`inventory`・`inspect`、Hook の文脈、分岐・削除・バックアップと復元                                                                                                                                                                                                                                                            |
| Hook の入力・出力                                                | [4 つのホスト](../references/agent-integration.md#hook)（Codex・Claude Code・Gemini CLI・Antigravity CLI）の受け取る側（`hook.rs`・`hook/`・`cli_personal.rs`）と、設定を書く側（`integration`）。ホストごとのテスト                                                                                                                                      |
| エージェントの設定の書き方                                       | 足す処理だけでなく、既にある設定の判定・更新・削除・復元                                                                                                                                                                                                                                                                                                  |
| 同梱の SKILL（`integration/skills.rs`・`skills/`）               | [SKILL の仕様](../references/agent-integration.md#skill)、`docs/guide/*.md` の説明。SKILL の数と名前                                                                                                                                                                                                                                                      |
| `crates/history-guest`・`rust-toolchain.toml`                    | `crates/memnive/assets/history-parser.wasm`                                                                                                                                                                                                                                                                                                               |
| `memnive-core` の rev                                            | `psynive-core` の rev（同じ `memnive-core` を指すもの）と `Cargo.lock`。食い違うと `memnive-core` が 2 つビルドされます。手元用の `[patch]` が残っていないことも見ます                                                                                                                                                                                    |
| 配布物の形（アーカイブの中身・manifest・checksum）               | 作る側（`scripts/package-release.mjs`）と、読む側（`crates/memnive/src/release.rs`、`install.sh`、`install.ps1`）                                                                                                                                                                                                                                         |
| `install.sh`                                                     | `install.ps1` の対応する処理、`test/release/installer.test.mjs`                                                                                                                                                                                                                                                                                           |
| 片方の OS の処理（`platform/unix.rs` など）                      | もう一方の OS の処理                                                                                                                                                                                                                                                                                                                                      |
| 新しいテストファイル                                             | Rust の統合テストは `integration.rs` か `release.rs` の片方に `mod`。Node のテストは `scripts/test-groups.mjs` への登録か、登録済みのテストファイルからの `import`                                                                                                                                                                                        |
| 版（ルートの `Cargo.toml` の `version`）                         | `Cargo.lock`。版を書く場所はここだけです                                                                                                                                                                                                                                                                                                                  |
| 画面の配置・CSS                                                  | 実画面での確認。JSDOM のテストでは配置を確かめられません                                                                                                                                                                                                                                                                                                  |

### 文書の確認

- [ ] **ドキュメントは実装を正本とし、丸写しを増やさない**。操作手順は `docs/guide/`、ツールの使い分けと注意点は [MCP と検索](../references/mcp-interface-and-search.md) と `docs/references/`、人格の内部仕様は [persona-internals.md](persona-internals.md) にまとめます。
- [ ] [公開契約](../../contracts/src)、[フラグ](../../crates/memnive/src/cli_args.rs)、[エラーコード](../../contracts/src/common.ts)、[記憶用 SKILL](../../crates/memnive/src/integration/skills.rs)・[人格用 SKILL](../../crates/memnive/src/integration/skills) の詳細は実装にリンクし、例や注意点が実装と合うことを確認します。

### 中継の契約ハッシュ

端末とサーバーは、契約ハッシュが同じときだけ接続できます。ハッシュには次のものが入ります（`memnive-protocol/src/relay.rs` の `contracts`）。

- 中継に載る操作の入出力スキーマ（説明文を含む）
- 中継のフレームの定義と `system.hello`
- Dashboard 管理操作の要求・応答の封筒（`contracts/generated/dashboard/` の `admin-request.schema.v1.json` と `admin-response.schema.v1.json`）
- Environment 行・Memory 行の形式
- 共通の結果・エラーのスキーマ

`operations!` で操作の経路を変えると、中継に載る操作が増減するので、契約を変えなくてもハッシュが変わります。ハッシュが変わる差分では、期待値の書き換えだけで済ませず、何がハッシュに入ったのかと、古い端末への影響の説明を求めます。

### 走らないテストファイル

`crates/memnive/tests/` には、`integration`・`release` のどちらでもなく、`src` から `#[path]` や `include!` で読み込んで lib・bin の単体テストとして走るファイルがあります（[開発ガイドの表](development.md#影響するテストを選ぶ)）。`node --test test/runtime/test-runner.test.mjs` で、登録済みの入口からたどれない Node・Rust のテストファイルを検出します。新しいテストファイルは、走らせた結果にそのテスト名が出ることまで確かめます。

## 6. 影響が大きい場所を重点的に読む

次の場所に触れる変更は、行数が少なくても時間をかけて読みます。正しく動く場合だけでなく、権限の違う接続への差し替え、消したあとに作り直した Scope、古い版（revision）、別の Scope の ID の混入、途中での取消しを考えます。

### 権限と Scope の境界

- `methods.rs` の `operations!` で、接続の種類ごとの許可が広がっていないか。
- 操作の許可のほかに、Scope ごとの許可を確かめているか（`worker/dispatcher/connection.rs`）。人格の Scope を作業用として使えないか。
- Dashboard の管理操作の許可を、封筒の内容ではなく元の接続で判定しているか（`dashboard_protocol.rs`）。
- エージェントが選べる `--dir`・`--read-scopes` を、安全の境界として扱っていないか。

### 保存・忘却・消去・復元

- 保存する本文と出どころのタグが、伏字化を通るか（`worker/dispatcher/write.rs`）。
- プレビューと実行が同じ対象を指すか。確認の情報の期限と、改変の検出を緩めていないか（`worker/dispatcher/confirmation.rs`）。
- 確認（`--confirm`、Scope 名や Backup ID の照合）を飛ばす経路がないか。名前と ID を取り違えないか。
- 消す前に、保存待ちの内容を片付けているか。消した内容が、遅れた配達で保存し直されないか（`worker/dispatcher.rs` の `memory.forget`・`admin.data.purge` の入口）。
- エラーの応答でも、処理が受理済みの場合があります（忘却の `ForgettingAccepted`）。呼び出す側が、これを再送していないか。
- 期間を指定した消去はページごとに消すので、途中で取り消すと一部が消えた状態で終わる場合があります。再実行で同じ最終状態に収まるか。
- 人格の忘却・破棄と、作業用 Scope の消去を取り違えないか。

### Worker・IPC・並行処理

- 取消し（`Cancel`）が core まで渡るか。切断や期限切れのあとに、次の要求を受けられるか。
- 結果が分からなくなった要求を再送してよい操作は、`operations!` で `Replay` を付けたものだけです（`can_replay`）。書込みを含む操作を、一律に再試行する変更になっていないか。
- 遅れて届いた応答が、次の要求に混ざらないか。
- ロックを持ったまま `await` していないか。複数のプロセスが同じファイルや DB を同時に書かないか。
- フレームの長さは UTF-8 のバイト数で、上限は 8 MiB です（`memnive-protocol/src/frame.rs`）。文字数で数えていないか。
- 時間で判定する処理（Hook の待ち時間の上限など）が、遅いマシンでも成り立つか。

### 設定ファイルの書き換えと導入

- エージェントの設定ファイルで、Memnive 以外の設定とコメントが残るか。
- 途中で失敗したときに元へ戻るか。戻す対象がその間に変わっていたら、上書きせずに止まるか（`integration/mod.rs` の `rollback`）。
- `uninstall` の通常の削除と `--purge` で、消す範囲を取り違えないか。
- 一方のホストだけ動きが変わっていないか。

### ファイルと接続の保護

- Unix では、Memnive の設定とデータのフォルダーが `0700`、その中の非公開のファイルが `0600` で、所有者が自分であることを確かめます（`platform/unix.rs`）。Windows では、所有者と DACL を確かめます（`platform/windows.rs`）。この検査を緩めていないか。
- Worker への接続で、相手の利用者を確かめているか（`ipc/local.rs`。Unix は相手の UID、Windows はパイプの所有者）。
- Dashboard の HTTP は Host・Origin・トークンを検査します（`dashboard/security.rs`）。MCP の HTTP は Origin の付いた要求を拒み、Bearer トークンを検査します（`mcp/http.rs`）。この 2 つは別の仕組みです。
- `unsafe` のブロックごとに、安全である理由のコメントがあるか。`platform/windows.rs`・`integration/process_tree.rs`・`ipc/launcher` に集まっています。

### 中継（`memnive remote`）

- 契約ハッシュが変わる変更か。変わるなら、端末とサーバーを同時に更新する必要があります。
- 書込みの前に届かなかった失敗（`UpstreamUnavailable`）は再試行でき、書込みの途中の切断（`RelayWriteUnknown`）は再試行できません。この区別を崩していないか。
- `operations!` の書込みの分類（`Always`・`Execute`・`Apply`・`UnlessDryRun`）が、操作の実際の動きと合っているか。

### 外部への送信と履歴の parser

- 生成と Embedding は別々の許可です。Provider への送信の前に、Scope ごとの許可を確かめているか（`worker/work.rs`）。作業用の処理が人格の Scope を対象にしていないか。
- Wasm の parser に課す制限（import・実行量・メモリ・入力長）を緩めていないか。

### 配布と更新

- 配布物の SHA-256 の照合、更新、切り戻しの順序を変えていないか（`release.rs`・`cli_update.rs`・`install.sh`・`install.ps1`）。
- ワークフローの `permissions` を広げていないか。Action を SHA で固定しているか。

## 7. 影響する検査だけを走らせる

変わった領域に対応する検査だけを走らせます。全体の検証（`pnpm run ci`）は、明示的に求められたときだけ実行します。成功したあとは、追加の変更や具体的な懸念がない限り、範囲を広げません。

資産を埋め込む検査には、先に資産を作ります。`crates/memnive` だけなら `pnpm run build`、Desktop を含む検査（`pnpm run lint:rust`、`pnpm run test:desktop`、`--workspace` の検査）なら `pnpm run build:desktop` です。画面や契約を変えたあとも作り直します。

次は Worker の例です。`--lib worker::` を表の「`cargo test` の引数」に置き換えます。`--test` で始まるものには、末尾に `-- --test-threads=1` を付けます。

```sh
cargo test --locked -p memnive --all-features --lib worker::
```

| 変わった領域                        | `cargo test` の引数                                                                     | そのほかの検査                                                                                                                |
| ----------------------------------- | --------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------- |
| 契約                                |                                                                                         | `pnpm run schema:check`、`pnpm run test:contracts`                                                                            |
| `memnive-protocol`（権限・Session） |                                                                                         | `cargo test --locked -p memnive-protocol`                                                                                     |
| フレーム・IPC                       | `--test integration ipc::`                                                              | `cargo test --locked -p memnive-protocol`                                                                                     |
| 中継の契約                          | `--lib relay_contract::`                                                                |                                                                                                                               |
| Worker                              | `--lib worker::`（テスト名でさらに絞れます）                                            |                                                                                                                               |
| 操作の追加・削除                    | `--lib permitted_operations_have_dispatch_routes_and_valid_minimum_inputs`              | `cargo test --locked -p memnive-protocol`                                                                                     |
| 人格の保存・忘却・復元              | `--lib persona_turns::`                                                                 |                                                                                                                               |
| 人格の分岐                          | `--lib persona_fork::`                                                                  | `memnive-fork-persona` の下見と確定                                                                                           |
| 学んだ考えの削除                    | `--lib persona_belief::`                                                                | `test/dashboard/persona.test.tsx`                                                                                             |
| 学びの方向                          | `--lib direction_`、`--lib persona_fork::`                                              | `test/dashboard/persona-direction.test.tsx`                                                                                   |
| 技術作業の指示（`work-boundary`）   | `--lib work_boundary_`                                                                  | `test/dashboard/persona.test.tsx`                                                                                             |
| MCP                                 | `--lib mcp::`、`--bin memnive cli_mcp::`、`--test integration cli_tool::`               |                                                                                                                               |
| Hook                                | `--lib hook::`、`--bin memnive cli_personal::`、`--test integration claude_code_hook::` | `agy_hook::`・`gemini_hook::` も `claude_code_hook::` と同じ形                                                                |
| エージェントの設定の書き換え        | `--lib integration::`                                                                   |                                                                                                                               |
| 導入・削除・ディレクトリの設定      | `--test release cli_setup::`                                                            |                                                                                                                               |
| Dashboard の画面                    |                                                                                         | `pnpm run typecheck`、変わった画面のテストファイルを 1 つずつ（[開発ガイド](development.md#dashboard)）、配置を変えたら実画面 |
| Dashboard の HTTP の入口            | `--test release dashboard_http::`                                                       |                                                                                                                               |
| Dashboard の資産の作り方・埋め込み  |                                                                                         | `pnpm run test:rust:assets-parity`                                                                                            |
| Desktop                             |                                                                                         | `pnpm run test:desktop`                                                                                                       |
| 履歴の parser                       |                                                                                         | `pnpm run check:history-guest`、`pnpm run test:rust:history-isolation`                                                        |
| モジュールの依存の向き・移動        |                                                                                         | `node --test test/runtime/runtime-layers.test.mjs`                                                                            |
| 配布・更新・インストーラー          | `--bin memnive cli_update::`                                                            | `pnpm run build:runtime:dev` のあとに `pnpm run test:release`                                                                 |
| ベンチマークの採点                  |                                                                                         | `node --test benchmarks/report.test.mjs benchmarks/mcp-recall/report.test.mjs`                                                |
| Rust 全般                           |                                                                                         | `cargo fmt --all -- --check`、`pnpm run lint:rust`                                                                            |
| TypeScript・スクリプト・文書        |                                                                                         | `pnpm run format:check`、`pnpm run lint`。文書のコマンド・既定値は実装と照合                                                  |

### 通ったように見えて、確かめていないもの

検査が通った範囲と、変更が影響する範囲は別です。次の場合は、通っても確かめたことになりません。

- **0 件で通る。** テスト名の絞り込みが何にも当たらないと、`cargo test` は 0 件で成功します。結果の件数を見ます。
- **飛ばされる。** `test/runtime/cli-output.test.mjs`・`test/runtime/rust-mcp.test.mjs`・`test/release/rust-release.test.mjs` は、`MEMNIVE_RUST_TEST_BINARY` がないと試験を飛ばします。`node --test` で直接走らせるときは、実行ファイルの絶対パスを指定します。`node scripts/run-test-group.mjs` 経由なら `target/debug/memnive` が入ります。
- **実行ファイルが古い。** `cargo build -p memnive` は lib しか作りません。実行ファイルを使う試験の前に、`pnpm run build:runtime:dev` で作り直します。画面の資産は実行ファイルに埋め込むので、画面を変えたら `pnpm run build` からやり直します。
- **feature の組合せ。** `crates/memnive` は `default = []` です。Desktop は `dashboard-client` だけで `memnive` を使い、`cli` は `mcp-http` を含みません。`--all-features` で通っても、feature を外したときだけコンパイルされる分岐と、未使用の警告は見えません。feature の境界（`#[cfg(feature = …)]`）に触れる変更では、その組合せでも `cargo clippy` を走らせます。
- **もう一方の OS。** macOS・Linux の検査は `#[cfg(windows)]` のコードをコンパイルしません。CI（`ci.yml`）は手動で起動する Ubuntu と Windows の検査で、PR を作っても自動では走りません。OS ごとの分岐に触れる変更は、CI か実機で確かめます。確かめられないときは、両側の分岐を読み、片側でしか使わない `mut`・`use`・関数がないかを探して、未確認として報告します。
- **名前だけのブラウザー。** `test/dashboard/browser.test.mjs` は CSP と資産の検査で、ブラウザーを起動しません。実際のブラウザーで開くのは `pnpm run test:dashboard:browser` です。これと `test:rust:assets-parity` は `pnpm run ci` に入っていません。

`release` という名前は 5 つの別のものを指します。Cargo の最適化の設定（`--release`）、統合テストのターゲット（`--test release`）、Node のテストグループ（`pnpm run test:release`）、全体の検証（`pnpm run release:gate`）、配布物を作るスクリプト（`scripts/release.mjs`）です。報告に書くときは、どれを走らせたかをコマンドで示します。

## 8. 落ちた試験を切り分ける

試験が落ちたら、変更のせいと決める前に次の順で確かめます。

1. 落ちた試験だけを、直列で単独で走らせる。
2. 単独でも落ちるなら、比較元のコミットで同じ試験を単独で走らせる。比較元で通り、変更後で繰り返し落ちるなら、変更による失敗として扱う。
3. 単独で通るなら、落ちたときの条件（並列の数、同時に流していたほかの検査）を、比較元のコミットでも再現して比べる。比較元でも同じように落ちるなら、元からの揺れとして報告する。比較元で落ちないなら、変更による失敗として扱う。

単独で走らせる引数は、Rust と Node で違います。

| 試験 | 単独で直列に走らせる引数                                                                                                               |
| ---- | -------------------------------------------------------------------------------------------------------------------------------------- |
| Rust | `-- --exact <モジュールを含む完全なテスト名> --test-threads=1`。`--exact` に `worker::` のような途中までの名前を渡すと、0 件になります |
| Node | `--test-name-pattern=<テスト名の一部>` と `--test-concurrency=1`。`node scripts/run-test-group.mjs <グループ>` の後ろにも書けます      |

`integration` と `release` の統合テストと bin / example / doc テストは、`-- --test-threads=1` を付けて走らせます。全体の検証（`pnpm run test:rust:built`）は `--workspace --all-features --lib` を Unix 4・Windows 2 スレッドで走らせるため、並列で落ちたら単独・直列で確かめ直します。`pnpm run test:runtime` も Rust の試験を並列で走らせるので、落ちたら直列で確かめ直します。

Worker・LLM・Vector・Hook の待ち時間に触れる変更で、その周りの試験が落ちたときは、比較元でも落ちるというだけで揺れと決めずに、変更で落ちやすくなっていないかを回数で比べます。

## 9. 結果を報告する

指摘は 1 件ずつ、次の形で書きます。

- **場所**: ファイルと行。
- **起きること**: どの入力・状態で、何が起きるか。
- **根拠**: 読んだコード、走らせた検査とその結果。
- **重さ**: 取り込む前に直すもの、直したほうがよいもの、好みの範囲のものを分ける。

指摘とは別に、次の 2 点を必ず書きます。

- **確かめたこと。** 走らせた検査のコマンドと結果（件数を含む）。
- **確かめていないこと。** 走らせなかった検査、feature の組合せ、もう一方の OS、実画面、core 側の変更など。

レビューの結果をファイルに残すときは `docs/reviews/` に置きます。このフォルダーは Git の管理外です。

## 関連ドキュメント

| ドキュメント                                                                   | 内容                                               |
| ------------------------------------------------------------------------------ | -------------------------------------------------- |
| [開発ガイド](development.md)                                                   | ビルド、コードの配置、契約、テストの実行方法       |
| [MCP インターフェースと検索仕様](../references/mcp-interface-and-search.md)    | MCP 公開ツール、検索条件、忘却フロー、エラーコード |
| [人格・Relay・Hook の内部仕様](persona-internals.md)                           | 人格の解決、文脈、保存、Relay、忘却、学び          |
| [リリースの手順](release.md)                                                   | 版の上げ方、配布物の作成と公開                     |
| [HTTP MCP と `memnive tool` の会話保存](../references/conversation-capture.md) | 人格の文脈、作業ログ、再送と忘却                   |
| [エージェント連携と SKILL](../references/agent-integration.md)                 | Hook の除外条件と診断、SKILL の使い分け            |
