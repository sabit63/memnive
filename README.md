# Memnive

> Local-first long-term memory and persona runtime for coding agents.

AI エージェントとの会話をローカルに保存し、MCP・CLI・Dashboard から横断して検索・活用できるローカルファーストなメモリ基盤です。

Codex・Claude Code・Gemini CLI・Antigravity CLI などの AI エージェントが、過去の決定・好み・引き継ぎ事項をプロジェクト単位の権限（Scope）に沿って安全に思い出せるようにします。

## 主な特徴

- **ローカルファーストな保存**: 会話と知識を `~/.memnive/data/memory.sqlite3` にローカル保存。既定では記憶を外部 Provider に送信しません。
- **主要 AI エージェントと簡単連携**: `memnive install` と `memnive init` だけで MCP 接続・会話自動保存 Hook と、エージェントに応じて利用指示・SKILL を設定できます。
- **Scope 単位の権限管理**: プロジェクトごとに読み書きの範囲を、Scope ごとに自動保存や外部 Provider への送信許可を細かく制御できます。
- **知識の構造化と意味検索（任意）**: 生成モデル（`gpt-6-luna` / `claude-haiku-5-5`）と HTTP Embedding Provider を設定すると、会話を Topic・Claim・Entity に自動整理し、意味の近さで検索できます。
- **[人格](docs/user-guide.md#人格と話すmemnive-persona)（任意）**: 同じ人格を選んだエージェント間で会話と覚え書きを共有できます。作業用 Scope の自動保存が Off でも人格には会話が残ります。学びと背景の埋め込みは人格ごとに許可します。
- **複数端末からの利用（任意）**: [`memnive remote`](docs/user-guide.md#複数のマシンで-1-つの記憶を共有するmemnive-remote) で Worker を共有するか、[`memnive serve --http`](docs/user-guide.md#別のマシンのエージェントから-mcp-で使うmemnive-serve---http) で MCP を提供できます。リレー通信は平文です。信頼できるネットワーク内で使ってください。
- **Desktop アプリ & Web Dashboard**: 記憶の検索・知識グラフの閲覧・過去の会話履歴の取込み・バックアップ・設定管理を GUI で行えます。

## 仕組み（全体像）

```mermaid
flowchart LR
  Agent["AI エージェント<br/>(Codex / Claude Code /<br/>Gemini CLI / Antigravity CLI)"]
  UI["CLI / Desktop アプリ /<br/>Web Dashboard"]
  Worker["Memnive Worker"]
  DB[("ローカル DB<br/>memory.sqlite3<br/>(会話原文・知識・Scope)")]
  Persona[("人格データ<br/>psynive-core 経由<br/>(任意)")]
  Provider["外部 Provider<br/>生成モデル / Embedding<br/>(任意・既定 Off)"]
  Remote["他マシンの Worker<br/>memnive remote<br/>(任意)"]

  Agent -- "MCP (検索・保存・忘却)" --> Worker
  Agent -- "Hook (自動保存・人格文脈)" --> Worker
  UI --> Worker
  Worker --> DB
  Worker -.-> Persona
  Worker -. "許可した Scope / 人格のみ" .-> Provider
  Worker -. "平文リレー (信頼NW内)" .-> Remote
```

## 対応環境

| 項目                               | 対応内容                                                                                               |
| ---------------------------------- | ------------------------------------------------------------------------------------------------------ |
| **対応 OS**                        | macOS（Apple Silicon）、Linux（x64 / arm64）、Windows（x64）                                           |
| **Codex**（0.154.0 以降）          | MCP 接続・利用指示・会話の自動保存（Hook）・過去履歴の取込み                                           |
| **Claude Code**（2.1.163 以降）    | MCP 接続・利用指示・会話の自動保存（Hook）・過去履歴の取込み・読み取り自動許可（任意）                 |
| **Gemini CLI**                     | MCP 接続・利用指示・[会話の自動保存](docs/user-guide.md#gemini-cli-での違いと制限)（Hook、実機未確認） |
| **Antigravity CLI**（1.5.22 以降） | MCP 接続・会話の自動保存（Hook）・過去履歴の取込み                                                     |

## クイックスタート

### 1. インストール

配布版では Node.js・pnpm・Rust は不要です（SHA-256 を自動照合します）。

**macOS（Apple Silicon のみ）/ Linux**（リモート導入には `curl`、`install.sh` には `awk`、`tar` と `sha256sum` または `shasum` が必要）

```sh
curl --proto '=https' --tlsv1.2 -fsSL https://github.com/sabit63/memnive/releases/latest/download/install.sh | sh
```

**Windows（PowerShell 7 / Windows PowerShell 5.1）**（`install.ps1` には `%SystemRoot%\System32\tar.exe` が必要）

```powershell
irm https://github.com/sabit63/memnive/releases/latest/download/install.ps1 | iex
```

この 1 行コマンドは確認入力なしで導入します。内容を確認してから実行する場合や自動処理では、先に保存して明示的に実行できます（macOS / Linux: `curl --proto '=https' --tlsv1.2 -fsSL https://github.com/sabit63/memnive/releases/latest/download/install.sh -o install.sh && less install.sh && sh install.sh --yes`、Windows: `Invoke-WebRequest https://github.com/sabit63/memnive/releases/latest/download/install.ps1 -OutFile install.ps1` で保存し、`Get-Content install.ps1` で確認したあと `pwsh -NoProfile -ExecutionPolicy Bypass -File ./install.ps1 -Yes` を実行。PowerShell 5.1 の場合は `pwsh` を `powershell` に読み替え）。

インストーラーがユーザーの PATH に `%LOCALAPPDATA%\Memnive\bin` を追加します。`irm ... | iex` で実行すると、成功後に実行中のターミナルの PATH も更新します。

<details>
<summary>ローカルのリポジトリから開発版をビルドして導入する場合</summary>

Node.js・pnpm・Rust・C/C++ コンパイラーが必要です。Linux では [Tauri の開発パッケージ](docs/development.md#必要な環境)も必要です。

```sh
# macOS / Linux
sh ./install.sh --local --yes

# Windows (PowerShell 7 / Windows PowerShell 5.1)
./install.ps1 -Local -Yes
```

配布版と同じ場所に導入し、PATH の扱いも同じです。

</details>

### 2. エージェント連携とプロジェクト初期化

使用する AI エージェントを登録し、記憶を使いたいプロジェクトのディレクトリで `memnive init` を実行します。

```sh
# 1. 保存先を初期化し、エージェントへ MCP 接続などを登録
memnive install

# 2. 記憶を使うプロジェクトで記憶グループ（Scope）と権限を設定
cd /path/to/project
memnive init
```

`init` の対話では最初に設定案が表示されます。そのまま使うには `Apply`（Enter）、保存先の Scope・新規の原文用 Scope の自動保存・ほかに読む Scope・新規 Scope の Provider への送信許可を変えるには `Customize`、取りやめるには `Cancel` を選びます。その後、エージェントで新しいセッションを開始（または `/mcp` で再接続）してください。Codex の場合はプロジェクトの信頼も必要です。

## 基本的な使い方

### エージェントから記憶を使う

連携済みのプロジェクトでは、エージェントが MCP ツールを通じて記憶を利用します。

- **自動保存**: Codex・Claude Code・Gemini CLI・Antigravity CLI では、保存先の原文用 Scope が On なら発言と応答が入ります。Gemini CLI の応答には、道具の呼出しの合間の発言も含まれます。`memnive admin scope update <原文用の名前> --allow-capture false` で Off に、`true` で On にできます。再接続は不要で、次の発言から切り替わります（1 回だけ止める場合は `MEMNIVE_NO_CAPTURE=1`）。
- **検索・参照（`memory_read`）**: 過去の決定や文脈が必要なときにエージェントが記憶を検索し、自然な会話として思い出します。
- **知識の保存（`memory_write`）**: エージェントは、このセッションを超えて役立つ決定とその理由・教訓・好みなどを知識用の Scope に保存します。「これを覚えておいて」と頼むこともできます。
- **忘却（`memory_forget`）**: 削除対象をプレビューで確認してから安全に削除できます。

#### 人格と話す（任意）

人格を選ぶと、`memnive init` していない場所でも会話と覚え書きをエージェント間で共有できます（`memnive uninit` で止めた場所では明示した人格も働きません）。

```sh
memnive persona use mira                    # ホームの既定の人格を選ぶ
memnive persona use mira --directory        # いまのディレクトリと配下を mira に固定する
memnive persona off --directory ./private   # ./private と配下で人格を使わない
memnive persona unset --directory ./private # 指定を消して親の指定か既定に戻す
memnive persona status                      # 現在地での選択と解除方法を確認する
memnive persona delete mira --dry-run       # 退避先と削除対象を確認する
```

- 単独のマシンかサーバーで [`memnive persona delete <ID>`](docs/user-guide.md#人格を削除して同じ-id-で作り直す) を実行すると、確認後にその人格のファイルを退避し、専用 Scope、保存待ちの会話、選択と許可を削除します。同じ ID で作り直せます。
- `memnive install` の人格選択で **Off (do not use persona)** を選ぶと、ホームの既定だけを外せます。
- 連携で明示した人格はディレクトリの指定より優先されます。該当する連携があると、`persona off --directory` は警告と解除コマンドを表示します。たとえば Codex では `memnive install --agent codex --inherit-persona` を実行して再接続します。
- `persona unset --directory` は従来の `persona use --inherit --directory` と同じ操作です。パスを省くと、いまのディレクトリが対象です。
- `memnive remote` でつないでいる端末でもディレクトリの指定は効きます。端末のディレクトリ表で選んだ人格 ID をサーバーで使い、該当する指定がない場合はサーバーの既定に従います。
- 詳しい運用や優先順位は [ユーザーガイド「人格と話す」](docs/user-guide.md#人格と話すmemnive-persona) を参照してください。

<details>
<summary><code>memnive persona status --json</code> の出力と人格作成 Skill の事前確認</summary>

`memnive persona status --json` の `data` には、`MEMNIVE_PERSONA` を反映した選択（`selected`）、現在地で有効な手元の人格（`effective`）、理由（`reason`）、ディレクトリの有効状態（`directoryEnabled`）、選択の出所（`source`）、効いている指定のディレクトリ（`personaDirectory`）、人格 ID を明示した連携（`explicitIntegrations`）が出ます。

[人格作成 Skill](docs/user-guide.md#ai-と話しながら人格を作る) は、状態確認に失敗した場合、必要な項目が欠けた場合、`reason` が `remote` の場合に停止します。`directoryEnabled` が `true` なら、今のホストに合う `explicitIntegrations` の指定を優先し、なければ `effective` を使います。他のホストの指定だけなら確認は不要です。

人格が働く可能性があれば、候補の ID を挙げ、会話の保存先と応答への影響を説明します。資料を扱う前に、そのまま続けるか、新しい会話でやり直すかを作者が選びます。続行する場合は元の人格の口調や視点を持ち込みません。やり直す場合は、人格だけを止める `memnive persona off --directory <PATH>` や作業の記憶も止める `memnive uninit` などを案内し、設定を再確認します。

</details>

### Dashboard で閲覧・管理する

```sh
memnive dashboard             # Tauri デスクトップアプリを開く
memnive dashboard --http      # ローカル HTTP サーバーを起動し、表示された URL をブラウザで開く
```

HTTP の起動 URL は使い切りです。CSRF 秘密値はタブごとの `sessionStorage` に保存され、同じタブなら再読み込みできます。別のタブやブラウザで開くときや、タブを閉じた後はコマンドを起動し直してください。

**Overview** で状態診断・バックグラウンド処理・端末の接続管理、**Sessions** で会話ごとのやり取り、**Records** で記録の一覧と詳細、**Graph** で知識グラフと検索結果、**Usage** で Scope と人格の AI 使用量を確認できます。**Settings** では Provider の設定、**Backups** ではローカル DB と全人格の一体バックアップの作成・復元を行います。

- **Scope** では送信許可・JSONL 書き出し・過去履歴の取込み・削除を行います。**All records** は下見の件数（未集計なら **Not counted**）を確認し、指定された Scope 名または ID を入力して確定します。
- **Persona** では記憶を閲覧し、使う人格を選びます。学び・背景の埋め込み・技術作業での影響を言い回しに限る **Work boundary** を切り替えられます。**Beliefs** の **Learning direction** で学びの方向を変更でき、**Usage** タブでその人格の全期間の使用量を確認できます。学びがオンなら通常のまとめ処理で有効な方向も生成モデルに送ります。

サイドバーの Scope 選択は全画面で共通ですが、**Persona**・**Settings**・**Backups** は絞り込みの対象外です。接続表示の横の **Refresh** で現在の画面を再読み込みできます。

### CLI から直接操作する

```sh
# 状態の確認と診断
memnive status
memnive status --diagnose

# Scope の一覧と詳細を表示（詳細は名前または ID で指定）
memnive admin scope ls
memnive admin scope show global

# 記憶の保存・検索（memnive init を実行したディレクトリで使用）
memnive tool list
printf '%s\n' '{"action":"remember","content":"引き継ぎの記録です"}' | memnive tool call memory_write
memnive tool call memory_read --json '{"action":"search","query":"引き継ぎ"}'
```

`memnive tool call <tool_name> [--json <JSON>]` は、`--json` を省くと標準入力から引数を読みます。本文はプロセス一覧への露出と引数長制限を避けるため標準入力で渡してください。一覧・実行とも Worker に接続し、標準出力に JSON を返します。[権限・人格の指定と返り値](docs/user-guide.md#記憶の保存検索取得memnive-tool)も参照してください。

- エージェント自身が選べる `--dir` や `--read-scopes` は安全境界になりません。権限を限定する場合はラッパーで引数・環境変数を固定してください。
- 再送時は `--source` を固定してください。変更すると `capture` は別の発言として保存され得ます。`persona_turn` は同じターンの初回のタグを保持します。
- 旧 `memnive call` の `export`・`topic.rebuild` は `memnive serve --admin` の `memory_admin` に移行し、ほかの操作は廃止しました。

すべてのコマンドは `memnive --help`、管理コマンドは `memnive admin --help` で確認できます。

### AI モデル・Embedding を使う（任意）

既定では記憶はローカルにのみ保存され、外部へ送信されません。意味検索や Topic・Claim・Entity への自動整理を使う場合は、Dashboard の **Settings** または `memnive provider add` から Provider を登録・選択し、**Scope** 画面で対象 Scope の送信を許可してください。詳しくは [ユーザーガイド「AI モデル・Embedding の設定」](docs/user-guide.md#ai-モデルembedding-の設定) を、意味検索・知識グラフの検索性能の計測結果は [benchmarks/README.md](benchmarks/README.md) を参照してください。

### 更新・アンインストール

```sh
memnive update --check        # 配布版への更新・切替えを確認
memnive update                # 最新安定版へ更新（設定・記憶は保持）
memnive update --local        # 記録済みのチェックアウトから再ビルド
memnive uninstall --dry-run   # アンインストール対象を確認
memnive uninstall             # アンインストール（データも消す場合は --purge）
```

`memnive update --local [DIR]` は `git pull` を行わず、指定したチェックアウトの現在の内容をビルドします。`DIR` を省くと現在の導入版に記録されたチェックアウトを使います。未記録なら信頼できるチェックアウトのパスを指定してください。

ローカル導入の記録があり、最新の GitHub Release が導入済みと同じ版でも、`memnive update --check` は切替可能と表示し、`memnive update` でその配布版に切り替えられます。

v0.1.1 から更新すると、登録済みの連携も自動で更新されます（Gemini CLI に Hook を追加する場合は更新後に `memnive install --agent gemini`）。旧版へ戻す前の注意は[ロールバックと中断からの復旧](docs/user-guide.md#ロールバックと中断からの復旧)を参照してください。

## ベンチマーク（外部 API なし・日本語）

外部 API・Embedding を一切使わない既定構成（ローカル語彙検索のみ）で、日本語の合成コーパス（8 領域 19 課題・17 会話・35 発言）に対して `memory_read` の検索精度と応答サイズを計測しています（計測用 debug ビルド参考値、応答トークンは `o200k_base` 推定）。

| 検索経路                       | 根拠到達 | 履歴なし誤ヒット | 無関係発言 | 遅延中央値 | 応答トークン中央値 |
| ------------------------------ | -------: | ---------------: | ---------: | ---------: | -----------------: |
| `search`（短い話題名）         |    15/15 |                1 |          9 |    2.84 ms |                242 |
| `search`（`timeline: true`）   |    15/15 |                1 |          9 |    3.09 ms |                287 |
| `recent`（既定 10 会話）       |     8/15 |                1 |          9 |    2.54 ms |                183 |
| `recent`（100 会話指定）       |    15/15 |                1 |          9 |    3.19 ms |                244 |
| `search`（依頼全文）           |    15/15 |               34 |        121 |    7.11 ms |                882 |
| `search`（原文にない言い換え） |     6/15 |               11 |         25 |    2.44 ms |                238 |

- 時点分離（`knownAt`）・会話限定（`conversationOf`）・権限外 Scope 拒否・ページ送り後の忘却拒否の 4 不変条件もすべて通過しています。
- 短い話題名での `search` は全 15 課題に到達しつつ誤ヒット 1 件・低ノイズで、依頼全文をそのまま投げる検索より応答量を約 72% 抑えられます（既定 10 会話の `recent` は最古 7 会話が範囲外）。
- 「履歴なし誤ヒット」は、記録のない 4 課題で返った候補数の合計です。
- 語彙検索は検索語が原文と一致する前提です。原文にない言い換えでは 6/15 に留まります。
- 合成データによる限定的な計測であり、一般的な成功率や実運用性能を保証するものではありません。
- 意味検索や知識グラフを有効にした構成の検索性能・生成コストとの比較、および詳細条件・再現手順は [benchmarks/README.md](benchmarks/README.md) を参照してください。

## ドキュメント

| ドキュメント                                                       | 内容                                                                                                                                               |
| ------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------- |
| [ユーザーガイド](docs/user-guide.md)                               | 導入、日常の使い方、Dashboard、モデル設定、過去履歴の取込み、バックアップ、更新・復旧、トラブルシューティング                                      |
| [MCP インターフェースと検索仕様](docs/mcp-interface-and-search.md) | MCP 公開ツール（`memory_read` / `memory_persona_context` / `memory_write` / `memory_forget` / `memory_admin`）、検索条件、忘却フロー、エラーコード |
| [ベンチマーク](benchmarks/README.md)                               | 日本語合成コーパスでのローカル検索・知識グラフ＋意味検索の測定結果と再現手順                                                                       |
| [レビューの手順](docs/review-guide.md)                             | 対で確認する変更、層の境界、影響範囲に応じたテストの選び方                                                                                         |
| [開発ガイド](docs/development.md)                                  | 開発環境、ビルド、コード構成、共有契約（`contracts/`）、テスト・CI                                                                                 |
| [人格・Relay・Hook の内部仕様](docs/persona-internals.md)          | 人格の解決、文脈、保存、Relay、忘却、学び、管理 IPC                                                                                                |
| [リリースの手順](docs/release.md)                                  | 版を上げてから、4 つの対象の実行ファイルを作り、GitHub Release で公開するまで                                                                      |

## ライセンス

[MIT License](LICENSE-MIT) または [Apache License, Version 2.0](LICENSE-APACHE) のいずれかを選択できます。
