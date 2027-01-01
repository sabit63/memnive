# 開発ガイド

Memnive をソースからビルド・改変・テストする開発者向けに、開発環境、ビルド、コードの配置、共有契約、テストの実行方法をまとめたガイドです。Backend は Rust で、TypeScript は共有契約と Dashboard に使います。利用者向けの使い方は [ユーザーガイド](../README.md) を参照してください。

Worker は `memnive-core` を通じて DB を開き、共有契約に従って CLI・MCP・Dashboard・Hook の要求を処理します。人格（`memnive persona`）の保存・文脈・学び・忘却は、人格の SDK である `psynive-core` を通じて行います。

## 目次

- [必要な環境](#必要な環境)
- [ビルド](#ビルド)
- [コードの配置](#コードの配置)
- [契約](#契約)
- [テスト](#テスト)
- [関連ドキュメント](#関連ドキュメント)

## 必要な環境

| ツール            | 用途                                                                                                                       |
| ----------------- | -------------------------------------------------------------------------------------------------------------------------- |
| Node.js           | 共有契約・Dashboard・テストに使います（対応版は`package.json`の`engines`）                                                 |
| pnpm              | Node.jsの依存の導入とスクリプトの実行に使います（版は`packageManager`）                                                    |
| Rust              | 本体・Desktopのビルドに使います。`rust-toolchain.toml`の版を`rustup`が入れます                                             |
| C/C++コンパイラー | ネイティブ依存のビルドに使います                                                                                           |
| Chromium          | 任意です。ブラウザー検証の`rust-product-browser`を実行するときだけ必要です。`pnpm run dashboard:browser:install`で入れます |

Linuxでは、Desktop（Tauri 2）のビルドに、WebKitGTK 4.1やGTK 3の開発パッケージなど、[Tauriの前提パッケージ](https://tauri.app/start/prerequisites/)が要ります。`install.sh --local` と `memnive update --local` も Desktop をビルドします。`pnpm test`と`pnpm run ci`はCargo workspace全体をビルドするので、これらが無い環境では失敗します。Desktop を含めずに試験する場合は、初回に `pnpm run build` で契約と Web Dashboard の資産を用意してから `pnpm run test:runtime` を実行します。

Git依存はルートの`Cargo.toml`の`[workspace.dependencies]`でURLとrevを指定し、`.cargo/config.toml`の`git-fetch-with-cli = true`で取得します。実行ファイルにはDashboardの資産が入り、利用端末ではNodeやpnpmは不要です。

pnpm workspaceは`pnpm-workspace.yaml`で`contracts`と`packages/dashboard`の2パッケージに限っています。各パッケージがコンパイラーと型定義を持ち、ルートの依存は契約の生成・検証とテストに使います。

## ビルド

Desktop を含めて手元に導入する場合は、[ローカル導入と更新](#ローカル導入と更新)を参照してください。

開発用バイナリだけを作る場合は、依存関係を入れ、共有契約と Dashboard の資産を生成します。

```sh
pnpm install --frozen-lockfile
pnpm run build
pnpm run build:runtime:dev
```

`pnpm run build`は`contracts`のTypeScriptをビルドし、Dashboardを型検査して`packages/dashboard/dist`へ資産を生成します。`pnpm run build:runtime:dev`は`cli,dashboard-http,mcp-http` featureで`target/debug/memnive`（Windowsは`memnive.exe`）をビルドします。`mcp-http` featureは`memnive serve --http`（Streamable HTTPのMCP）を有効にします。このfeatureのないビルドでは`serve --http`がエラーになります。UIの生成とrelease最適化はしないので、Rustだけを変えたときはこのコマンドだけで再ビルドできます。Dashboardや共有契約を変えたときは、先に`pnpm run build`で資産を更新します。中身が同じ資産は書き直さないので、UIを変えずに実行してもRustの再ビルドは起きません。

`dashboard-assets` feature（`dashboard-http`が含みます）は、`packages/dashboard/dist`の5つの資産を実行ファイルに埋め込みます。`index.html`、`assets/manifest.json`、CSS、JavaScript、`icon.png`です（`crates/memnive/build.rs`）。別の場所の資産は`MEMNIVE_DASHBOARD_ASSETS_DIR`で指定します。UI featureを使わないライブラリのビルドには資産は要りません。

編集途中の確認には、コード生成を省く`cargo check`を使います。実行時の動作はビルドと影響するテストで確かめます。

```sh
cargo check --locked -p memnive --features cli,dashboard-http,mcp-http --bin memnive
```

### プロファイル

`dev`プロファイルは`debug = "line-tables-only"`で、バックトレースにソースの行を出すための情報だけを生成します。`cargo test`が使う`test`プロファイルは`debug = 0`で、デバッグ情報を生成しません。依存crateのうち、`sha2`と、履歴parserのWasmを実行する`wasmi`・`wasmi_collections`・`wasmi_core`・`wasmi_ir`は`opt-level = 3`で最適化します（最適化しないと、1 MiBの発言の読取りに数分かかるためです）。

デバッガでの変数確認など、完全なデバッグ情報が要るときは、`dev-debug`プロファイルを使います。完全なデバッグ情報を生成し、`split-debuginfo = "packed"`で1つにまとめます（macOSでは`.dSYM`）。この2つの設定は`dev-debug`だけにあります。出力先は`target/dev-debug/memnive`です。

```sh
cargo build --locked -p memnive --features cli,dashboard-http,mcp-http --bin memnive --profile dev-debug
```

配布向けには`pnpm run build:runtime`を使います。共有契約とUIを生成してから、`release`プロファイル（`lto = "thin"`、`strip = "debuginfo"`）で`target/release/memnive`をビルドします。

### Desktopと履歴parser

`crates/memnive`、通信の共通部分（`crates/memnive-protocol`）、Desktop（`crates/memnive-desktop`、Tauri）、履歴parser（`crates/history-guest`）の4つが、ルートのCargo workspace、プロファイル、`Cargo.lock`を共有します。`default-members`は`crates/memnive`と`crates/memnive-protocol`なので、ルートでパッケージを指定せずに`cargo build`や`cargo test`を実行すると、この2つが対象になります。Desktopと履歴parserは`-p`か`--workspace`で指定します。

`pnpm run dashboard:desktop --home <homeの絶対パス>`はUIと`packages/dashboard/dist-desktop`のDesktop用資産を生成してDesktopを起動します。起動時は`--home`でWorkerのhomeの絶対パスを指定する必要があります。`pnpm run test:desktop`は同じ準備の後にDesktopのテストを実行します。DesktopをCargoで直接扱うときは、`pnpm run build:desktop`で資産を生成してから`-p memnive-desktop`を指定し、必要なら`--profile dev-debug`を加えます。

履歴取込みのparserは、`crates/history-guest`から作るWasm（`crates/memnive/assets/history-parser.wasm`）を埋め込みます。guestやその依存、`rust-toolchain.toml`の版を変えたら、`node scripts/rust-history-guest.mjs`で生成し直してコミットします。`pnpm run check:history-guest`で埋め込み済みWasmとの一致を検査でき、`pnpm run ci`の最初に実行されます。

### memnive-core・psynive-coreのrevを上げる

1. 更新先のcoreでDBのスキーマが変わったか確認します。変わった場合は、更新前のDBを開けるかを確認します。DBがこのビルドより古いか定義が違えばWorkerのDB状態に`SCHEMA_MISMATCH`が、新しければ`NEWER_DATABASE`が出ます。
2. ルートの[`Cargo.toml`](../../Cargo.toml)の`[workspace.dependencies]`で`memnive-core`のrevを更新します。両リポジトリのRust・`tokio`の指定も確認します。
3. `psynive-core`も自分の`Cargo.toml`で`memnive-core`をrevで固定しています。現在は、このリポジトリと`psynive-core`が同じrevを指していて、`Cargo.lock`の`memnive-core`は1つです。`memnive-core`のrevを上げるときは、同じrevを指す`psynive-core`のrevに合わせて`[workspace.dependencies]`の`psynive-core`も更新します。revが食い違うと、`memnive-core`が2つビルドされます。
4. ローカルの`[patch]`を外し、`cargo update -p memnive-core -p psynive-core`でルートの`Cargo.lock`を更新します。
5. 両 SDK の `#[non_exhaustive]` な列挙型に追加されたケースと、未知の値に対するエラー変換を確認します。人格の学びは [学びの処理](../../crates/memnive/src/worker/work/learning.rs) の `Lease`・`Outcome` から [確定処理](../../crates/memnive/src/worker/dispatcher/persona/learning.rs) の `try_commit_learning` まで追い、`ConsolidationAttempt` の確定と中断時の実行権の解放を確認します。
6. [カーソルの制限](../references/mcp-interface-and-search.md#公開参照と-cursor)と実際の契約・SDK の受理範囲を比較し、境界値、未知のフィールド、時点の不一致を試します。読取り・検索・学びでは `Cancel` の受渡しと、切断や期限切れで処理を中断した後に次の要求を受けられることを確認します。
7. `pnpm run ci` を実行します。

通常は Git URL と rev で依存を固定し、[.cargo/config.toml](../../.cargo/config.toml) の `git-fetch-with-cli = true` で手元の Git 認証を使います。両リポジトリを同時に変えるときは、コミットしない `cargo --config` かリポジトリの外の設定で、`[patch."https://github.com/sabit63/memnive-core"]` の `memnive-core` を手元の `../memnive-core/crates/memnive-core` へ向けます。`psynive-core` を同時に変えるときは、同じ方法で `[patch."https://github.com/sabit63/psynive-core"]` の `psynive-core` を手元の `crates/psynive-core` へ向けます。

### リリースを作る

手順は[リリースの手順](release.md)にあります。

### ローカル導入と更新

公開せずに、今のコードを配布版と同じ形で導入するときは、`install.sh --local`（Windowsは`install.ps1 -Local`）を使います。リリース設定でビルドし、このマシン用の資産を`target/local-assets`に作ってから、配布版のインストーラーに渡します。macOS・Linux のインストーラーには `awk`、`tar`、`sha256sum` または `shasum`、Windows では `%SystemRoot%\System32\tar.exe` が必要です。

```sh
sh ./install.sh --local --yes
```

WindowsではPowerShell 7（推奨）またはWindows PowerShell 5.1で `./install.ps1 -Local -Yes` を実行します。ローカルビルド後のインストール、更新、アンインストールの引き継ぎ、リリーステストでは `%ProgramFiles%\PowerShell\7\pwsh.exe` を優先し、使えない場合は `%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe` を使います。5.1が自身のモジュールを読み込めるように、子プロセスには `PSModulePath` を引き継ぎません。

`memnive update --local [DIR]` は `git pull` を行わず、指定したチェックアウトの現在の内容をビルドします。`DIR` を省くと現在の導入版に記録されたチェックアウトを使います。未記録なら信頼できるチェックアウトのパスを指定してください。

ローカル導入の記録があり、最新の GitHub Release が導入済みと同じ版でも、`memnive update --check` は切替可能と表示し、`memnive update` でその配布版に切り替えられます。

## コードの配置

CLI・MCP・Dashboard・Hookは、どれも共有のWorker APIを通します。DBと知識グラフの処理はmemnive-coreが、人格のDB・考え・学びの処理はpsynive-coreが受け持つので、このリポジトリには置きません。

| 配置                                                                                                                                                                       | 責務                                                                                                                                                                       |
| -------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `crates/memnive-protocol`                                                                                                                                                  | Worker との通信のうち場所に依らない部分（フレーム、Session と操作の権限・振り分け、中継の契約、`MemoryAccess`、Worker API の契約検証）                                     |
| `crates/memnive/src/worker/relay`・`crates/memnive/src/cli_remote.rs`                                                                                                      | Worker 間の TCP 接続・登録・認証と、`remote` コマンドによる動作の切り替え                                                                                                  |
| `crates/memnive/src/api`・各アダプター                                                                                                                                     | 公開契約の検証と入出力の変換                                                                                                                                               |
| `crates/memnive/src/cli_setup`                                                                                                                                             | 導入は `install.rs`、ディレクトリの設定と解除は `directory.rs`、削除は `uninstall.rs`、Worker との通信は `worker.rs`、`memnive persona` のコマンドは `persona.rs`          |
| `crates/memnive/src/cli_admin`                                                                                                                                             | 管理コマンドの引数変換、Worker 応答の検証と終了コードの決定、表示                                                                                                          |
| `crates/memnive/src/integration`                                                                                                                                           | Agent ごとの設定変更と復元。外部 CLI の起動とバージョン確認は `host_cli.rs`                                                                                                |
| `crates/memnive/src/dashboard`・`crates/memnive-desktop`                                                                                                                   | HTTP と Desktop の入口。両方が使う経路とリクエストの検証は `dashboard/requests.rs`                                                                                         |
| `packages/dashboard/src`                                                                                                                                                   | Dashboard の画面と API クライアント。検索結果の管理は `search-results.ts`、知識の再生成と再比較の通信は `knowledge-change.ts`                                              |
| `crates/memnive/src/worker`                                                                                                                                                | 起動・停止、接続・取消し、coreへの操作、LLM・Vectorの仕事                                                                                                                  |
| `crates/memnive/src/mcp`・`crates/memnive/src/cli_mcp.rs`                                                                                                                  | MCP の入口。stdio は `stdio.rs`、Streamable HTTP（`mcp-http` feature）は `http.rs`、接続時と会話ごとの権限の解決は `mod.rs`、`serve` の引数と環境変数の解釈は `cli_mcp.rs` |
| `crates/memnive/src/host.rs`・`host/metrics.rs`                                                                                                                            | ホストの識別、人格の文脈の上限と計測、学びの方向の action の対応                                                                                                           |
| `crates/memnive/src/platform/commands.rs`                                                                                                                                  | OS ごとの環境変数名の照合、実行ファイルの解決と子プロセスの PATH の制限                                                                                                    |
| `crates/memnive/src/cli_tool.rs`                                                                                                                                           | `memnive tool list`・`memnive tool call` の入力、Worker 接続、`memnive tool` の出力検証と終了コード。Scope 引数の解決は `cli_mcp.rs` と共有                                |
| `crates/memnive/src/hook`・`hook.rs`・`cli_personal.rs`                                                                                                                    | Hook の入力の正規化（ホスト別は `hook/agy.rs`・`hook/gemini.rs`）、出力の組み立て、`memnive __hook` の実行（`cli_personal.rs` は Hook 専用）                               |
| `crates/memnive/src/worker/dispatcher/persona`・`crates/memnive/src/capture/persona.rs`・`persona_links.rs`・`remote_persona.rs`・`crates/memnive/src/platform/persona.rs` | 人格。psynive-core の呼出し（文脈・保存・忘却・学び・埋め込み・HTTP・復旧）、ターンの控えと作業の原文との対応表、人格の選択とディレクトリごとの停止の判定                  |
| `crates/memnive/src/worker/dispatcher/backups`・`transfer.rs`・`crates/memnive/src/transfer_ledger.rs`                                                                     | バックアップと復元（一体形式は `backups/bundle`）、端末とサーバーの間の記憶の転送とその台帳                                                                                |
| `crates/memnive/src/presentation`                                                                                                                                          | 読取りのMarkdownと表示範囲                                                                                                                                                 |
| `crates/memnive/src/providers`                                                                                                                                             | 生成・HTTP Embedding Providerの登録情報と選択対象                                                                                                                          |
| `crates/memnive/src/history`・`capture.rs`・`redaction.rs`・`keys.rs`                                                                                                      | 履歴の解析、Hookの待機領域と保存の促しの状態、伏字化と鍵                                                                                                                   |

Workerは操作ごとのJSONを返します。他の端末で保存した記録やその端末の Scope パスには、最新の端末名と OS を表す `environment` が付きます。CLI と MCP は `memnive-protocol` で共通の応答形式を検証します。MCPはJSONからMarkdownとtoolの出力を作り、CLIはJSONや表形式で出力します。Dashboardは封筒を検証し、共有契約の型を使って操作結果を表示します。

`memnive config ls` は `admin.config.list` を呼びます。Provider 操作の入口は `memnive provider` です。`provider add` は登録後、キーを使う場合に `admin.provider.credential.check` で Worker の環境を確認します。対話で選択に同意した場合は、通常の `provider select` と同じプレビューのハッシュで適用し、`provider test` と同じ経路で接続を試します。`provider update` は一覧から対象の設定を取得し、変更項目を反映して `admin.provider.update` に渡します。CLI は入力の `expectedConfigRevision`、Dashboard は封筒のリビジョンで競合を検出します。`provider ls` は `admin.provider.credentials` から認証状態だけを一覧に加えます。

[層の依存のテスト](../../test/runtime/runtime-layers.test.mjs) は、次の向きの依存を検出します。`ipc/client.rs` には `ipc` 全体より厳しい規則を適用します。

| 調べる側                | 依存を増やさない相手                                     |
| ----------------------- | -------------------------------------------------------- |
| `worker`                | `hook`・`integration`                                    |
| `platform`              | `integration`                                            |
| `scope_host`・`history` | `hook`                                                   |
| `host`                  | `hook`・`worker`・`integration`・`capture`               |
| `capture`               | `worker`                                                 |
| `ipc`                   | `worker`                                                 |
| `ipc/client.rs`         | `worker`・`platform`・`keys`・`providers`・`worker_logs` |
| `api`・`providers`      | `worker`・`ipc`                                          |
| `presentation`          | `worker`・`ipc`・`providers`・`platform`・`keys`         |
| `release`               | `host_setup`                                             |

全規則で `includeMember: true` を使い、`crate::モジュール::メンバー` の先頭 3 要素までを区別します。`existingDependencies` は残っている依存をファイルごとに列挙した許可リストです。検出結果と完全一致させるので、依存を解消したら項目も削除します。たとえば `capture.rs` の `WorkerSettings` はほかの Worker 関数の許可にはなりません。

`crates/memnive-protocol` の依存は serde・serde_json・jsonschema だけです。`worker` はテストも含めて `presentation`・MCP のモジュールや契約に依存できません。MCP の tool 名はコメントや文字列でも検出します。検査は別名・re-export・まとめた import・`#[path]`・`include_str!` も調べます。Codex の設定の読取りは `directory_settings.rs`、MCP の tool 契約検証は `mcp/contracts.rs` が所有します。

## 契約

`contracts/`は、公開API、公開ファイル形式、RustとTypeScriptが共有するデータ形式の定義を持ちます。項目名・型・値域・必須性・既定値を一か所で定義し、利用側へ同じ形式を渡します。

| 管理対象                     | 含めるもの                                                                      |
| ---------------------------- | ------------------------------------------------------------------------------- |
| 公開API                      | MCP・公開管理APIの入力・出力・共通エラー、CLIのJSON出力                         |
| WorkerのAPI                  | 入口（MCP・Dashboard・CLI）が呼ぶWorkerの操作の入力・出力。入口の契約の元になる |
| 公開ファイル形式             | 利用者向けの設定形式、JSONL 版 2 の Environment 行・Memory 行の形式             |
| RustとTypeScriptの共有データ | Dashboardが送受信する操作の入力・出力・検証に必要な型                           |

操作の入出力は Worker の契約で定義します。MCP と `memnive tool` は tool と action から Worker の操作を呼び、Worker の応答と tool の構造化出力をそれぞれの契約で検証します。`memnive tool` は 1 コマンドごとに Hook なし・管理権限なしで Worker に接続します。`list` も `session.get` で覚え書き用 Scope への書込み権限を調べて人格用 action の公開を決めます。

`memory_forget` の契約は人格に依存しないため、`prepare_tool` では `session.get` を呼びません。作業用 Scope の解決は `forgetting.rs` の `workOnly: true` に任せ、保留中の人格ターンを忘却前に配達するのを防ぎます。

エージェントが選べる `--dir`・`--read-scopes` などは安全境界になりません。権限を固定するラッパーでは起動引数と環境変数を管理し、本文はプロセス一覧への露出と引数長制限を避けるため標準入力で渡します。再送時は `--source` を固定します。`capture` は出どころをイベントの識別に含め、`persona_turn` は出どころをターンの識別に含めず、初回の作業ログのタグを保持します。

旧 `memnive call` は廃止しました。`export` と `topic.rebuild` は [管理接続](../references/mcp-interface-and-search.md#管理接続)（`memnive serve --admin` の `memory_admin`）に移行しました。

`memnive tool` の標準出力の契約は [`cui.ts`](../../contracts/src/cui.ts) に定義し、[`registry.ts`](../../contracts/src/registry.ts) に登録します。[`contract.rs`](../../crates/memnive-protocol/src/contract.rs) で生成済みの JSON Schema を埋め込み、出力直前に検証します。

- [`cui.tools-list`](../../contracts/generated/cui/tools-list.schema.v1.json) の成功は `ok: true` と `tools` 配列です。各要素に `name`・`description`・`inputSchema`・任意の `outputSchema` と、4 つの真偽値（`readOnlyHint`・`destructiveHint`・`idempotentHint`・`openWorldHint`）を持つ `annotations` が入ります。
- [`cui.tool-call`](../../contracts/generated/cui/tool-call.schema.v1.json) の成功は `ok: true`・`text` と任意の `structuredContent` です。後者には `MemoryReadOutputSchema`・`HttpMemoryReadOutputSchema`（`session`）・`PersonaContextOutputSchema`・`CaptureTurnOutputSchema`・書込み・忘却の出力契約を使います。
- 共通の失敗は `ok: false` と `error`（`CoreErrorSchema` に任意の `requestId` を追加）です。出力が契約に合わなければ `INTERNAL` に置き換えます。成功は終了コード `0`、失敗は `1` です。

Relay の失敗では `error.details.kind` に区分だけを返します。`UpstreamUnavailable` は再試行可能です。`RelayIncompatible`・`RelayRejected`・`RelayWriteUnknown` は自動再試行せず、特に `RelayWriteUnknown` は書込み済みか確認します。標準入力または JSON-RPC 包装後の送信データが 8 MiB を超える場合は `PAYLOAD_TOO_LARGE`（再試行不可）です。

Dashboard の HTTP と Desktop は `{schemaVersion: 1, operation, input}` を共通部分とする次の 3 種の封筒を使います。入口は封筒を検証し、管理操作の許可は Worker で元の接続に対して調べます。封筒と転送の契約は [`dashboard.ts`](../../contracts/src/dashboard.ts)、クライアントごとの操作権限の正本は [`PERMISSIONS`](../../crates/memnive-protocol/src/methods.rs) にあります。

| 封筒                             | 追加できるフィールドと用途                                                                                                                                   |
| -------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `DashboardReadRequestV1Schema`   | `scopeId` を任意指定。記憶・会話・プロフィール・Topic の読取りに使います。                                                                                   |
| `DashboardSystemRequestV1Schema` | 追加フィールドなし。`system.status`・`system.diagnose`・`system.work` に使います。                                                                           |
| `DashboardAdminRequestV1Schema`  | `scopeId`・`expectedConfigRevision`・`transfer`（`{kind: "export"}`）を契約上は任意指定。操作による版の必須判定は `dashboard_revision_required` が行います。 |

Desktop では [クライアント](../../packages/dashboard/src/desktop.tsx) の `desktopRequest` が `AbortSignal` に対応する `cancelId` を渡し、中断時に `dashboard_cancel` を呼びます。[Desktop ホスト](../../crates/memnive-desktop/src/main.rs) の `DesktopState::cancellable_read` は該当 ID のキャンセルまたはページの再読込みで待機を打ち切り、キャンセル時にはステータス 499 を返します。通常の読取りのタイムアウトは接続切替えの待機後から 30 秒です。[Worker クライアント](../../crates/memnive/src/dashboard/worker.rs) の `SystemConnection::exchange` は処理中の接続をキャンセル時に閉じ、遅れて届く応答が次の要求に混ざるのを防ぎます。通常の書込みは送信後も結果を待ちます。

定義を加えるときは、実際の読み手・書き手と、使われる入口を示します。入口が呼ぶWorkerのAPIは、CLIとWorkerの両方がRustであっても公開契約に置きます。それ以外の内部通信や、テスト・生成器から参照されるだけのものは対象にしません。LLMへSchemaを送ることやDBへ保存することも、それだけでは理由になりません。同じ形式が複数の対象に当たっても、定義と生成物は1つにします。

| 所有側で管理するもの                     | 定義を置く場所                                                                                        |
| ---------------------------------------- | ----------------------------------------------------------------------------------------------------- |
| Rust内部のIPC、途中結果、保存用の内部型  | 使用するRustモジュール。入口が呼ぶWorkerのAPIの操作は、公開契約に置く。それ以外の内部操作は登録しない |
| LLMへの指示・入力文脈・モデル応答Schema  | 作業の知識は `memnive-core`、人格の学びは `psynive-core`                                              |
| DBのDDL・索引・Trigger                   | 作業の DB は `memnive-core`、人格の DB は `psynive-core`。Runtime 固有の対応表は Runtime              |
| 業務処理・権限判定・状態遷移・参照整合性 | RustのCoreまたはRuntime                                                                               |
| 画面状態・表示用モデル                   | Dashboard                                                                                             |

### 正本と再生成

形式ごとに正本を1つにします。Zod定義は`contracts/src`、生成したJSONは`contracts/generated`にあります。Dashboardへは、共有する型と実行時の検証に使うSchemaを`contracts/src/index.ts`から公開します。`registry.ts`は生成先の登録だけを持ち、利用者の台帳や実装手順は持たせません。単独のJSON Schemaは、それ自体を読む利用側があるときだけ生成します。

契約を変えたら、JSON Schemaを生成し直して検査します。

```sh
pnpm run contracts:generate
pnpm run schema:check
```

リレーでは [contracts](../../crates/memnive-protocol/src/relay.rs) が集めた入出力スキーマの説明文も、[version と compatible](../../crates/memnive/src/worker/relay.rs) が照合する契約ハッシュに影響します。変更時は [relay_v3_carries_persona_session_options](../../crates/memnive/tests/relay_contract.rs) の期待値と差分を確認してください。ハッシュが異なる端末とサーバーは接続できないので、両方を同じ契約の版に更新します。

### 操作とCLIを足すとき

1. 契約を`contracts/src`に足し、`pnpm run contracts:generate`で生成し直します。
2. Workerに操作を実装し、入力・出力を検証する経路と[操作権限](../../crates/memnive-protocol/src/methods.rs) の `PERMISSIONS`を揃えます。Dashboard管理の封筒は、元の接続とクライアントの組合せで許可を判定します。
3. CLIの引数を足す場合は、[CLI 引数](../../crates/memnive/src/cli_args.rs) の `Cli` 以下の clap 定義とヘルプを更新します。補完は同じ定義から生成します。MCPに公開する場合はtoolの契約・説明、Dashboardに公開する場合は封筒と画面のアダプターを更新します。
4. IPCの権限、最小入力の契約検証、影響した入口の回帰ケースを確認します。

CLI の位置引数と `--scope` で受けた Scope は、`admin.scope.list` の全ページから ID、名前の順に照合します。`--input` の JSON には Worker の項目と ID をそのまま渡します。打ち直す確認には `--confirm` を使い、Scope の削除とデータ消去では現在の Scope 名、バックアップの復元では Backup ID を照合します。データ消去で Worker に送る `confirmedScopeId` は ID です。

### fixture

`test/fixtures/rust-migration/`には、CLIやIPC、連携などの回帰入力と期待値があります。新しい仕様では、該当する入口と契約を通した結果を確かめます。知識を含むDBの準備にはcoreの`testing::TestDb`を使います。

## テスト

### 影響するテストを選ぶ

通常の変更では、影響範囲のテストだけを実行します。Rustはcrateと`--lib`または`--test <target>`を指定し、必要ならテスト名で絞ります。テスト名だけで絞ると、無関係なテストターゲットも起動します。Node・Dashboardはテストファイルを指定します。成功した後は、追加の変更・失敗・具体的な懸念がない限り、再実行や範囲の拡大をしません。

```sh
cargo test --locked -p memnive --all-features --lib worker::
cargo test --locked -p memnive --all-features --test integration claude_code_hook:: -- --test-threads=1
cargo test --locked -p memnive --all-features --test release cli_setup:: -- --test-threads=1
```

`crates/memnive`の統合テストは、`integration`と`release`の2つのテストターゲットにまとめています（`Cargo.toml`の`autotests = false`）。`crates/memnive/tests/`のファイルの多くは`integration.rs`か`release.rs`の`mod`として読み込まれるので、`claude_code_hook::`のようにファイル名で絞れます。`release`は配布するバイナリの検証に使う`cli_setup`・`cli_worker`・`cli_worker_windows`・`worker_ipc`・`dashboard_http`の5モジュールです。`integration`は`agy_hook`・`claude_code_hook`・`gemini_hook`・`cli_maintenance`・`cli_memory_export`・`cli_setup_persona_template`・`cli_tool`・`ipc`・`ipc_client`・`keys`・`worker`・`worker_admin`・`worker_idle`・`access_redaction_canonical`を読み込みます。

次のファイルは、内部の型を使うため、`src`から`#[path]`か`include!`で読み込み、ライブラリ（`--lib`）またはバイナリ（`--bin memnive`）の単体テストとして実行します。`--test integration`や`--test release`では実行されません。

| ファイル                                                                                                                    | 読み込む場所                      | 実行の例                                                                     |
| --------------------------------------------------------------------------------------------------------------------------- | --------------------------------- | ---------------------------------------------------------------------------- |
| `persona_turns.rs`（`persona_notes.rs`・`persona_restore.rs`を読み込み、`persona_notes.rs`が`persona_forget.rs`を読み込む） | `src/worker/dispatcher/tests.rs`  | `cargo test --locked -p memnive --all-features --lib persona_turns::`        |
| `relay_contract.rs`                                                                                                         | `src/worker/relay/tests.rs`       | `cargo test --locked -p memnive --all-features --lib relay_contract::`       |
| `save_guidance.rs`                                                                                                          | `src/integration/mod.rs`          | `cargo test --locked -p memnive --all-features --lib save_guidance::`        |
| `mcp_peer.rs`                                                                                                               | `src/mcp/mod.rs`                  | `cargo test --locked -p memnive --all-features --lib mcp_peer::`             |
| `persona_delivery.rs`                                                                                                       | `src/cli_personal.rs`（バイナリ） | `cargo test --locked -p memnive --all-features --bin memnive cli_personal::` |

`crates/memnive/tests/common/integration_mcp.rs` は、`src/integration/test_support.rs` の `fake_mcp_server` が `rustc` で個別にビルドする stdio の接続相手です。PATH を隔離した連携テストで使います。

統合テストのファイルを追加したら、`integration.rs`か`release.rs`の片方だけに`mod`を加えます（加えないと実行されません）。

Nodeのテストグループは`scripts/test-groups.mjs`に定義しています。`all`・`non-dashboard`・`runtime`・`release`・`windows-ci` のグループは`target/debug/memnive`を使います。別のバイナリは`MEMNIVE_RUST_TEST_BINARY`に絶対パスで指定します（PowerShellでは`$env:MEMNIVE_RUST_TEST_BINARY`）。

`node --test test/runtime/test-runner.test.mjs` は登録先の存在に加え、`test/`・`contracts/test/`・`benchmarks/` 配下の `*.test.*` が登録済みかそこから import されること、`crates/memnive/` の `tests/` および `src/**/{*_tests,tests}.rs` の Rust ファイルが Cargo のテスト対象から参照されることを検査します。

### Rustの試験と実行ファイルの試験

| 試験                       | 確かめること                                                                                                                    |
| -------------------------- | ------------------------------------------------------------------------------------------------------------------------------- |
| Rustの試験                 | 一時homeのcoreのDBで、Workerの保存、読取り、権限、復元などを確かめます。知識を準備する試験にはcoreの`testing::TestDb`を使います |
| 生成・EmbeddingのRust試験  | `Generator`・`Embedder`に試験用の部品を渡し、送る許可、保存、失敗時の処理、使用量を外部に送らずに確かめます                     |
| 実行ファイルを起動する試験 | CLI、MCPのstdio、Nodeからの呼出し、Dashboardのブラウザで、それぞれの入口とWorkerの応答を確かめます                              |

実行ファイルからの生成の送信先は、coreの`HttpGenerator`がモデルごとに固定します。試験用のHTTPサーバーへ向けられるのは、URLを指定するEmbeddingです。生成の流れはRustの試験で確かめます。

### 全体の検証

全体テスト、CI相当の検証、coverageは、明示的に求められたときだけ実行します。合否基準は変えません。`pnpm run ci`（`pnpm run release:gate`の別名）は次を順に実行します。

| 手順                                            | 内容                                                                                                                                                  |
| ----------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------- |
| `pnpm run check:history-guest`                  | 履歴parserのguestをビルドし直し、埋め込み済みの`history-parser.wasm`と一致するかを検査                                                                |
| `pnpm run build:desktop`                        | 共有契約のビルド、Dashboardの型検査、HTTP用とDesktop用の資産生成                                                                                      |
| `pnpm run format:check`                         | Prettierの整形検査                                                                                                                                    |
| `pnpm run lint`                                 | ESLint、Oxlint                                                                                                                                        |
| `pnpm run lint:rust`                            | `cargo fmt --all -- --check` と workspace 全体の Clippy（`--all-targets --all-features`）。個別の構成も下記のとおり検査                               |
| `node scripts/contracts.mjs check`              | 生成済み契約の一致（`build:desktop` 後のため再ビルドなし）                                                                                            |
| `pnpm run test:rust:built`                      | `build:desktop` 後に `--workspace --all-features` でテスト（`scripts/run-rust-tests.mjs`）。`--lib` は Unix 4・Windows 2スレッド、他はすべて1スレッド |
| `node scripts/run-test-group.mjs non-dashboard` | `dashboard` を除く Node のテストグループ（`contracts`・`runtime`・`release`）                                                                         |
| `pnpm run coverage:gate`                        | Dashboard のテスト（18ファイル・`release:gate` 内で唯一の実行箇所）と coverage。行85%・分岐80%を下回ると失敗                                          |

`lint:rust` の Clippy はすべて `--locked`・`-D warnings` で実行します。全機能を合わせた検査に続き、履歴 parser（`-p memnive-history-guest --target wasm32-unknown-unknown`）、Desktop（`-p memnive-desktop --all-targets`、依存する `memnive` は `dashboard-client` のみ）、CLI（`-p memnive --features cli --bin memnive`）、ライブラリ（`-p memnive --lib --features mcp-http` と `-p memnive --lib`）を個別に検査します。

### 製品の検証スクリプト

製品の検証は、一時homeで実行し、利用者のデータには触れません。

| コマンド                               | 確認する内容                                                                                                      |
| -------------------------------------- | ----------------------------------------------------------------------------------------------------------------- |
| `pnpm run test:dashboard:browser`      | ビルドして`rust-product-browser`を実行。一時homeのWorkerでDashboardを開き、ページの読込みとアクセシビリティを確認 |
| `pnpm run test:rust:assets-parity`     | 埋め込んだ資産と生成物の一致、壊れた資産でのビルド失敗、UIなしのライブラリのビルド                                |
| `pnpm run test:rust:history-isolation` | 製品に埋め込んだ履歴parserのWasmと、ホストが課すimport・実行量・メモリ・入力長の制限                              |

MCPと、配布物のSHA-256照合・更新・切り戻しは、ビルド済みのバイナリを指定して確かめます。

```sh
MEMNIVE_RUST_TEST_BINARY="$PWD/target/debug/memnive" node --test test/runtime/rust-mcp.test.mjs test/release/rust-release.test.mjs
```

### Dashboard

[HTTP 版の初期化](../../packages/dashboard/src/bootstrap.tsx)では起動時の `#k=…` を URL から除き、CSRF 秘密値をタブごとの `sessionStorage`（`memnive-csrf`）に保存します。ストレージが使えない場合、再読込みで秘密値が失われます。

[Scope の全件削除](../../packages/dashboard/src/scope-view.tsx)の変更時は、下見した対象と確定時の `confirmedScopeId`・`confirmedName` が一致することを確認します。

画面のテストは、ファイルを1つずつ指定し、メモリの上限と時間制限を付けて実行します。テストファイルは`test/dashboard/`にあります。

```sh
NODE_OPTIONS=--max-old-space-size=1024 timeout 300 node --import=tsx --test --test-timeout=20000 test/dashboard/ui.test.tsx
```

- **DOM要素を`assert.equal`で直接比べません。** 失敗するとNodeがDOM全体を文字列化し、メモリを使い切ります。要素がないことは`screen.queryByRole(...) === null`の真偽で確かめます。
- **配置はJSDOMでは確かめられません。** 幅900px以下でナビを画面下部のタブにする切り替えはCSSだけで行い、ナビのDOMは幅によらず1つです。下部タブを変えたら、実画面を幅375px・768px・1024pxで開き、タブが下部に固定されること、最後の内容がタブに隠れないこと、ドロワーがタブの上に重なることを確かめます。

実画面は一時homeのWorkerで確かめます。`pnpm run dashboard:debug`は画面と実行ファイルをビルドし、一時homeをセットアップしてDashboardを起動します。記憶を追加するまでは空の状態を確認できます。停止するとWorkerと一時homeを片付けます。

```sh
pnpm run dashboard:debug -- --port 4173
```

起動時に表示される `Dashboard listening at …` のトークン付き URL を開きます。Dashboard は Host が `127.0.0.1` でない要求を 403 で拒否するので、`localhost:4173` では開けません。画面の資産は実行ファイルに埋め込まれるので、画面を変えたら起動し直します。

## 関連ドキュメント

| ドキュメント                                                                   | 内容                                                          |
| ------------------------------------------------------------------------------ | ------------------------------------------------------------- |
| [README](../../README.md)                                                      | 概要、クイックスタート、基本コマンド                          |
| [レビューの手順](review-guide.md)                                              | 変更に伴う確認箇所、影響の大きい処理とテストの選び方          |
| [ユーザーガイド](../README.md)                                                 | 導入、日常の使い方、Dashboard、モデル設定、運用・メンテナンス |
| [MCP インターフェースと検索仕様](../references/mcp-interface-and-search.md)    | MCP 公開ツール、検索条件、忘却フロー、エラーコード            |
| [人格・Relay・Hook の内部仕様](persona-internals.md)                           | 人格の解決、文脈、保存、Relay、忘却、学び、管理 IPC           |
| [HTTP MCP と `memnive tool` の会話保存](../references/conversation-capture.md) | 人格の文脈、作業ログ、再送と忘却                              |
| [エージェント連携と SKILL](../references/agent-integration.md)                 | Hook の除外条件と診断、SKILL の使い分け                       |
