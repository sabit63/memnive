# Memnive ユーザーガイド

Codex・Claude Code・Gemini CLI・Antigravity CLI で Memnive を使い始めるためのセットアップから、日常的な使い方、Dashboard、AI モデル設定、過去履歴の取込み、バックアップ、更新・アンインストールまでを利用者視点でまとめたガイドです。

## 目次

- [はじめに](#はじめに)
- [セットアップ](#セットアップ)
- [日常の使い方](#日常の使い方)
- [Dashboard を使う](#dashboard-を使う)
- [AI モデル・Embedding の設定](#ai-モデルembedding-の設定)
- [過去の会話履歴を取り込む](#過去の会話履歴を取り込む)
- [CLI から直接操作する](#cli-から直接操作する)
- [バックアップ・データ移行・削除](#バックアップデータ移行削除)
- [更新・メンテナンス](#更新メンテナンス)
- [利用停止とアンインストール](#利用停止とアンインストール)
- [トラブルシューティング](#トラブルシューティング)
- [関連ドキュメント](#関連ドキュメント)

---

## はじめに

Memnive は、AI エージェントとの会話を手元の端末に保存し、別のセッションやプロジェクト作業でも過去の文脈を活かせるようにするローカルメモリツールです。

- エージェントが MCP 経由で保存した記憶と、Codex・Claude Code・Gemini CLI・Antigravity CLI の Hook が自動取得した会話をローカル DB に保存します。
- 過去の好み・設計判断・引き継ぎ事項が必要なとき、エージェントが自分で検索して思い出します。
- 任意で生成モデルと Embedding Provider を設定し、Scope ごとに送信を許可すると、会話を構造化した知識（Topic・Claim・Entity）と意味検索も利用できます。

| 項目               | 内容                                                                                                                                                                  |
| ------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **対応 Agent**     | Codex 0.154.0 以降、Claude Code 2.1.163 以降、Gemini CLI、Antigravity CLI（`agy`）1.5.22 以降                                                                         |
| **対応 OS**        | macOS（Apple Silicon）、Linux（x64・arm64）、Windows x64                                                                                                              |
| **データの保存先** | 既定は `~/.memnive/`（Windows は `%USERPROFILE%\.memnive\`）。DB は `data/memory.sqlite3`                                                                             |
| **外部への送信**   | 既定では Off。Provider を選択し、作業の Scope ごとに送信を許可した場合や、人格の学びや背景の埋め込みをオンにした場合に送信します（[送信される内容](#送信される内容)） |

### 基本用語

| 用語                           | 意味                                                                                                              |
| ------------------------------ | ----------------------------------------------------------------------------------------------------------------- |
| **Scope（記憶グループ）**      | 記憶を分離し、読取り・書込み権限や外部 Provider への送信許可を管理する単位                                        |
| **Memory**                     | 利用者の発言、AI の応答、手動で保存したメモなどの原文                                                             |
| **Claim**                      | Memory を根拠として抽出された 1 つの事実・主張                                                                    |
| **Topic**                      | 関連する Claim をテーマごとにまとめたもの                                                                         |
| **Entity**                     | Claim に登場する人・プロジェクト・技術・概念などの対象                                                            |
| **Worker**                     | 記憶 DB と人格 SDK を開き、CLI・MCP・Dashboard・Hook の要求を処理するバックグラウンドプロセス（必要時に自動起動） |
| **Hook**                       | エージェントの発言・応答に合わせ、記憶の自動保存や人格の文脈提供を行う連携機能                                    |
| **MCP**                        | AI エージェントが外部ツールと連携するための標準プロトコル（Memnive の記憶の読み書きに使用）                       |
| **Persona（人格）**            | 人物像・口調・考え・覚え書き・会話を持ち、AI の応答に文脈を渡す相手                                               |
| **Remote（`memnive remote`）** | サーバーの記憶と人格を端末から使う接続モード                                                                      |

---

## セットアップ

使い始めるまでの流れは次の 4 ステップです。

1. **本体をインストール**する（`install.sh` / `install.ps1`）
2. **AI エージェントを連携**する（`memnive install`）
3. **プロジェクトで記憶を有効化**する（`memnive init`）
4. **エージェントを再接続して動作確認**する

### 1. Memnive 本体をインストールする

利用端末に Node.js・pnpm・Rust コンパイラーは不要です。

- **macOS（Apple Silicon のみ）/ Linux**（リモート導入には `curl`、`install.sh` には `awk`、`tar` と `sha256sum` または `shasum` が必要）

  ```sh
  curl --proto '=https' --tlsv1.2 -fsSL https://github.com/sabit63/memnive/releases/latest/download/install.sh | sh
  ```

- **Windows（PowerShell 7 / Windows PowerShell 5.1）**（`install.ps1` には `%SystemRoot%\System32\tar.exe` が必要）

  ```powershell
  irm https://github.com/sabit63/memnive/releases/latest/download/install.ps1 | iex
  ```

  この 1 行コマンドは確認入力なしで導入します。内容を確認してから実行する場合や自動処理では、先に保存して明示的に実行できます（macOS / Linux: `curl --proto '=https' --tlsv1.2 -fsSL https://github.com/sabit63/memnive/releases/latest/download/install.sh -o install.sh && less install.sh && sh install.sh --yes`、Windows: `Invoke-WebRequest https://github.com/sabit63/memnive/releases/latest/download/install.ps1 -OutFile install.ps1` で保存し、`Get-Content install.ps1` で確認したあと `pwsh -NoProfile -ExecutionPolicy Bypass -File ./install.ps1 -Yes` を実行。PowerShell 5.1 の場合は `pwsh` を `powershell` に読み替え）。

  インストーラーがユーザーの PATH に `%LOCALAPPDATA%\Memnive\bin` を追加します。`irm ... | iex` で実行すると、成功後に実行中のターミナルの PATH も更新します。PowerShell 7 と Windows PowerShell 5.1 の両方に対応しています。

バージョンを省略すると最新安定版を導入します。主なオプションは次のとおりです。

| オプション（macOS・Linux / Windows）                    | 説明                                                               |
| ------------------------------------------------------- | ------------------------------------------------------------------ |
| `--version <version>` / `-Version <version>`            | 導入する版を指定します（先頭の `v` も可）                          |
| `--json` / `-Json`                                      | 自動処理向けに結果を JSON で出力します                             |
| `--release-directory <DIR>` / `-ReleaseDirectory <DIR>` | ローカルのリリースフォルダから導入します（`--version` 指定が必須） |
| `--home <DIR>` / `-HomeDirectory <DIR>`                 | 指定したホーム配下の既定の場所に導入します                         |
| `--dry-run` / `-DryRun`                                 | 実際の配置を行わず計画だけを表示します                             |

> [!NOTE]
> **配布物の検証について**
> 配布物は署名なしで公開されており、配布内容の正しさは GitHub リポジトリと HTTPS に依存します。インストーラーは `SHA256SUMS` と manifest の SHA-256 を照合して破損やファイルの取り違えを検出します（アカウント侵害等による改ざんまでは防げません）。`--release-directory` を使う場合は、フォルダの内容が信頼できることを利用者自身で確認してください。

ホームを明示すると、配布版の本体とコマンドの配置には macOS・Linux で `<DIR>/.local/share/memnive` と `<DIR>/.local/bin`、Windows で `<DIR>\AppData\Local\Memnive` とその `bin` を使います。以降の更新やアンインストールでも同じ `--home <DIR>` を指定してください。

<details>
<summary>ローカルのリポジトリから開発版をビルドして導入する場合</summary>

Node.js、pnpm、Rust、C/C++ コンパイラーを用意したうえで実行します。Linux では WebKitGTK 4.1、GTK 3 など [Tauri の開発パッケージ](development.md#必要な環境)も必要です。

```sh
# macOS / Linux
sh ./install.sh --local --yes

# Windows (PowerShell 7 / Windows PowerShell 5.1)
./install.ps1 -Local -Yes
```

チェックアウトしたリポジトリをビルドし、CLI と `memnive-desktop` を配布版と同じ場所に導入します。配布版を導入済みなら入れ替わり、`memnive update --rollback` で戻せます。

</details>

### 2. AI エージェントを連携する（`memnive install`）

端末で `memnive install` を実行すると、連携するエージェントをまとめて選べます。1 つだけ指定する場合は `--agent` を使います。

```sh
memnive install --agent codex
memnive install --agent claude-code
memnive install --agent gemini
memnive install --agent agy
```

`memnive install` はデータフォルダ（既定は `~/.memnive/`）に設定と保護鍵を用意したうえで、MCP 接続・利用指示・会話自動保存 Hook・SKILL を登録します（SKILL は [SKILL で記憶を確実に使う](#skill-で記憶を確実に使う) を参照）。端末の選択画面では、接続済みのエージェントと PATH から見つかったエージェントが初めから選択されています。`--dry-run` を付けると、Worker を起動せずファイルも変更せずに変更予定を確認できます。

[人格](#人格と話すmemnive-persona)を作ってあると、端末の選択画面は、エージェントの連携のあとに、人格を使うかを聞きます。「はい」を選ぶと、ホームの既定にする人格を選べます。**Off (do not use persona)** を選ぶと、ホームの既定だけを外し、ディレクトリや連携の指定は残します。すでに人格を選んであるときは、その名前と ID を示して、変えるかを聞きます。「いいえ」なら何も変わりません。`--yes`・`--json`・`--dry-run`・`--refresh` を付けたときと、`memnive remote` でサーバーにつないでいる端末では聞かず、人格を変えません。

あわせて、Dashboard（Desktop アプリ）を開くショートカットをアプリ一覧に作ります。エージェントの選択に関係なく作り、`memnive-desktop` が `memnive` と同じフォルダに無い場合は作りません。

| OS      | 作る場所                                                                           |
| ------- | ---------------------------------------------------------------------------------- |
| macOS   | `~/Applications/Memnive.app`                                                       |
| Windows | スタートメニュー（`%APPDATA%\Microsoft\Windows\Start Menu\Programs\Memnive.lnk`）  |
| Linux   | `~/.local/share/applications/memnive.desktop` とアイコン（`XDG_DATA_HOME` を優先） |

同じ場所に Memnive が作ったのではないファイルがある場合は、触らずに警告します。

| Agent                        | 登録先と登録内容                                                                                                                                                                                                                            |
| ---------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Codex**                    | `~/.codex/config.toml`（MCP・Hook、`hooks.json` がある場合は Hook はそちら）、`~/.codex/AGENTS.md`（利用指示）。`CODEX_HOME` を優先。SKILL は `~/.agents/skills`（固定）。登録した Hook は確認のうえで信頼                                  |
| **Claude Code**              | MCP は `claude mcp add-json --scope user`、Hook は `~/.claude/settings.json`、利用指示は `~/.claude/CLAUDE.md`、SKILL は `~/.claude/skills`。`CLAUDE_CONFIG_DIR` を優先（PATH に `claude` コマンドが必要）                                  |
| **Gemini CLI**               | `~/.gemini/settings.json`（MCP・Hook）、`~/.gemini/GEMINI.md`（利用指示）。`GEMINI_CLI_HOME` 指定時は配下の `.gemini` を使用（SKILL は非登録）                                                                                              |
| **Antigravity CLI（`agy`）** | `~/.gemini/config/mcp_config.json`（MCP）、`~/.gemini/config/hooks.json`（Hook。`memnive` という名前のまとまりで登録）、`~/.gemini/config/skills`（SKILL）。いずれも Antigravity App と共有（`GEMINI_CLI_HOME` の影響外。利用指示は非登録） |

- 初回の導入や部品の追加でも、同名の MCP サーバー `memnive` や配置先の SKILL ファイルを上書きします。ほかのサーバーや利用者の Hook は残します。利用指示の開始と終了の印の間は、追記した文章も含めて置き換えます。設定ファイルが利用者の持つ通常ファイルへのリンクなら、リンク先を書き換えます。
- Claude Code の Hook は書き込み時点で実行中のセッションにも効きます。MCP 接続は新しいセッションを始めるか `/mcp` で再接続すると有効になります。
- **`modified` と出た場合**は、`memnive install --refresh --dry-run` で対象を確認できます。`memnive install --refresh` を実行すると、登録済みの部品を現在の定義に戻します。残したい変更は先に別の場所へ保存してください。
- **`degraded` と出た場合**: 設定を読み取れない・解析できない場合や、シンボリックリンクが上記の条件を満たさない場合は、その連携だけが `degraded` と表示されます。原因は `memnive connect test <agent>` で確認できます。
- Windows では、Memnive が書き換えるファイルは親フォルダの権限を引き継ぎ、ファイル単体に設定された権限は保持しません。

> [!IMPORTANT]
> `memnive install` が終わった直後は、新規導入ではまだ作業用 Scope の読み書きは有効になっていません。選んだ人格は未初期化のディレクトリでも働きます。次の `memnive init` で使用するプロジェクトを指定してください。

#### データだけを別の場所に置く

記憶や設定だけを別のディスクなどに置くには、`install` で親フォルダを絶対パスで指定します。次の例では、データは `/srv/memnive/.memnive/` に入ります。

```sh
memnive install --data-home /srv/memnive --dry-run
memnive install --data-home /srv/memnive
```

指定は 1 回だけです。場所はホームの `~/.memnive/location.v1.json` に記録され、以後は CLI・Dashboard・エージェントの MCP と Hook が、同じユーザーで動くかぎり自動で同じデータを使います。使用中の場所は `memnive status` の `Data directory` で確かめられます。

- エージェントの連携・本体・ショートカットは、ホーム側のままです。ホームごと変える `--home` とは役割が違います。
- 本書で `~/.memnive/` と書いているデータの場所は、指定先の `.memnive/` に読み替えてください。
- ディスクが外れているなどでデータが見つからないときは、新しいデータを作らずにエラーで止まります。ディスクをつなぎ直してください。
- 0.2.1 以前へは戻せません（[更新・ロールバック](#memnive-の更新ロールバック復旧)を参照）。

**すでにある `~/.memnive/` を移す**

データの移動は自動では行いません。エージェントとサービスを止め、フォルダごと移してから場所を指定します。登録済みの連携はそのまま使えます。macOS・Linux の例です。

```sh
memnive worker stop --yes
mv ~/.memnive /srv/memnive/
memnive install --data-home /srv/memnive
```

移動先にすでに `.memnive` があるときは、上書きや統合をせず、どちらを使うかを決めてもう一方を退避してください。

**`--home /srv/memnive` で導入した環境から切り替える**

`--home` で導入すると、連携・本体・ショートカットも `/srv/memnive/` の下に入り、普段のエージェントからは見えません。データを残してアンインストールし、普段のホームに入れ直します。

1. エージェントとサービスを止め、`/srv/memnive/.memnive/` のバックアップを取ります。
2. `memnive --home /srv/memnive uninstall` を実行し、データを残すほうを選びます。登録時に `CODEX_HOME` などを指定していたら、同じ値を付けます。一覧の `Codex project settings` に出たプロジェクトは、手順 5 のために控えておきます。
3. ラッパーやサービスの設定から `--home /srv/memnive` を外し、インストーラーを `--home` なしで実行します。本体がすでに普段のホームにある場合、インストーラーは不要です。
4. `memnive install --data-home /srv/memnive` を実行し、`memnive install --agent <agent>` で連携を登録し直します。人格を指定していた場合は `--persona` も付け直します。
5. Codex を使っていた場合は、控えたプロジェクトで `memnive init` をもう一度実行し、同じ Scope を選びます。ほかのエージェントのプロジェクト設定は残っています。

#### Claude Code で読み取り（`memory_read`）を自動許可する

Claude Code で記憶の検索や参照（`memory_read`）を確認プロンプトなしで実行したい場合は、任意の `permissions` コンポーネントを追加します（Claude Code の既定は `mcp,hook,instructions,skills`、`permissions` には `mcp` が必要）。保存（`memory_write`）と忘却（`memory_forget`）は引き続き毎回確認が入ります。

```sh
# 新規登録時に含める
memnive install --agent claude-code --components mcp,hook,instructions,skills,permissions
```

すでに登録済みの連携へ後から追加・削除する場合:

```sh
memnive connect ls
memnive connect update claude-code --add-component permissions
memnive connect update claude-code --remove-component permissions
```

- **追加される設定**: `~/.claude/settings.json`（`$CLAUDE_CONFIG_DIR` を優先）の `permissions.allow` に `mcp__memnive__memory_read` を追加します。自分で追加したルールや他の許可・拒否設定は保持されます。
- **適用範囲の注意**: Claude Code はサーバー名とツール名で許可を照合するため、`project` / `local` スコープにある同名の `memnive` サーバーの `memory_read` にも適用されます（`project` スコープの MCP サーバー自体は利用前に承認が求められます）。
- **削除**: 連携削除（`memnive connect remove claude-code`）や `memnive uninstall` で Memnive が追加したルールも一緒に削除されます。

#### 手動で MCP 設定をコピーしたい場合

自動設定を使わず自分で設定ファイルへ貼り付けたい場合や、他の MCP クライアントから接続したい場合は、`print-config` で設定スニペットを出力できます（Hook と利用指示は含まれません）。`serve` で作業権限を省いても、有効な人格の会話や覚え書きは別に扱います。人格も無効にするには `--no-persona` を指定します。

```sh
memnive connect print-config generic   # codex / claude-code / gemini / agy も指定可能
```

### 3. プロジェクトで記憶を有効にする（`memnive init`）

記憶を使いたいプロジェクトのディレクトリへ移動して実行します。

```sh
cd /path/to/project
memnive init
```

- **知識用＋原文用の組**: ディレクトリごとに、知識用の Scope と会話原文用の Scope を組にして使います。`init` は、知識用の Scope がなければ作り、その Scope に原文用の Scope がなければ作って組にします。知識用の名前は、`--scope-name` で指定しなければディレクトリの名前です。原文用の名前は Memnive が決め、知識用の名前に `-log-` と 6 文字の ID が付きます（例: `my-project-log-7k2f9q`）。決定事項は知識用に、会話の自動保存と履歴の取込みは原文用に入り、両方を検索できます。
- **組の自動選択**: 同じ `remote.origin.url` を登録済みの Scope があれば、別の clone や worktree でも `init` はその組を選び、確認画面に `matched by Git remote` と表示します。一度 `init` したディレクトリも、同じ組を使い続けます。どちらの場合も、保存先の Scope は変えられません。
- **新規 Scope の送信許可**: 選択中の Provider に合わせて決めます。生成は知識用を新しく作るときだけ対象で、既定は Off です。Embedding は接続先が `localhost`・`127.0.0.1`・`[::1]` なら既定 On、外部なら既定 Off です（対応 Provider が未選択なら Off）。対話では確認画面に値が表示され、`Customize` で変えられます。新規作成時の値は `--allow-generation true|false` と `--allow-embedding true|false` で指定できます。

対話では、ディレクトリの設定案（初回は推奨設定、設定済みなら現在の設定をもとにした案）が表示されます。新しい Scope の送信許可もこの画面で確認できます。

```text
Directory: ~/proj/my-project
Agents: Codex
Save memories to: my-project (new)
Save conversations to: log of my-project (new)
Also read: none
Write: ~/proj/my-project/.codex/config.toml
```

| 行                      | 意味                                                                                       |
| ----------------------- | ------------------------------------------------------------------------------------------ |
| `Save memories to`      | エージェントが覚えた内容の保存先（知識用の Scope）。`(new)` は、これから作ることを示します |
| `Save conversations to` | 会話の自動保存先（原文用の Scope）。自動保存が Off のときは `off` と表示されます           |
| `Also read`             | ほかに読む Scope。書込みも許す Scope があるときは `Also save to` の行が加わります          |
| `Send to providers`     | 新しい Scope の送信許可。送信許可を決めたときだけ表示されます                              |
| `Write`                 | 設定を書き込むファイル                                                                     |

- **`Apply`（Enter）**: 表示中の設定を適用します。
- **`Customize`**: 保存先の Scope（別の名前で新しく作るか、既存の Scope を選ぶ）、新しく作る原文用 Scope の自動保存、ほかに読む Scope、そのうち書込みも許す Scope を順に聞き、更新した設定案を再確認できます。オプションで指定した項目は聞きません。ほかに読む Scope を選ぶと、その Scope の原文用も読めます。
- **`Cancel`**: 設定を適用せずに終了します。

適用すると、作成した Scope の名前と次の手順（エージェントの再接続、SKILL の呼び方、過去の会話の取込み方）が表示されます。設定は接続済みの全エージェントへまとめて適用され、Codex の書き込みに失敗した場合は台帳側の変更も元に戻ります。

| Agent               | 設定の保存先と適用範囲                                                                                                                                                             |
| ------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Codex**           | プロジェクト直下の `.codex/config.toml` に管理ブロックを書き込みます。書き込んだ場所は `~/.memnive/codex-directories.v1.json` に記録され、`uninstall` 時に管理ブロックを削除します |
| **Claude Code**     | `~/.memnive/directories.v1.json` に記録し、プロジェクト内のファイルは変更しません。セッション開始ディレクトリ（`CLAUDE_PROJECT_DIR`）から最も近い祖先の設定を使います              |
| **Gemini CLI**      | `~/.memnive/directories.v1.json` に記録します。MCP は起動ディレクトリ、Hook は入力の `cwd` から最も近い祖先の設定を使います                                                        |
| **Antigravity CLI** | `~/.memnive/directories.v1.json` に記録します。Hook は入力の `cwd` を会話 ID ごとに記録し、MCP はツール呼出しごとにその会話のディレクトリから最も近い祖先の設定を調べます          |

- Claude Code・Gemini CLI では、セッション開始後にサブディレクトリへ移動しても、開始時のディレクトリが基準です。
- Antigravity CLI では、Hook が記録した会話ごとのディレクトリ設定（最大 256 会話）を使って権限と人格を判定します。会話を特定できないときは起動ディレクトリの権限を引き継がず、権限なし・人格なしになります（Hook 未導入の構成を除く）。
- ホームディレクトリやその上位で `init` すると配下の全プロジェクトに影響するため、確認画面で警告が表示されます。
- Windows では、NTFS の大文字・小文字区別を有効にしていても、大文字・小文字だけが異なるパスは同じディレクトリとして扱われます。

よく使うオプション:

| 目的                                                | オプション                |
| --------------------------------------------------- | ------------------------- |
| 保存先の Scope を選ぶ・作る                         | `--scope-name <名前>`     |
| ほかの Scope も読む                                 | `--read-scopes <名前,…>`  |
| ほかの Scope への書込みも許す                       | `--write-scopes <名前,…>` |
| 作業用 Scope への書込みと作業ログの自動保存を止める | `--read-only`             |
| 新規の原文用 Scope の自動保存を Off にする          | `--capture off`           |
| 適用せず変更予定だけ確認する                        | `--dry-run`               |

`--read-scopes` と `--write-scopes` には、既存の知識用の Scope の名前を指定します。`--scope-name` と一緒に使えます。

`init` で新しく作る原文用 Scope は、Hook のある Agent が未接続でも既定で On です。既存の Scope には現在の設定を使い、異なる値を `--capture` で指定するとエラーになります。`--read-only` では原文を読めますが、自動保存先は設定しません。`--capture` との併用はできません。**有効な人格の会話保存と覚え書きへの書込みは続きます。** 人格も含めてこの場所での利用を止めるには `memnive uninit`、連携や接続で人格だけを止めるには `memnive install --agent <agent> --no-persona` または `memnive serve --no-persona` を使います。

### 4. 再接続して動作を確認する

`memnive init` は設定を書き込むだけで、エージェントの再接続は自動で行いません。設定後に各エージェントで再接続してください。

| Agent               | 手順                                                                                                                                            |
| ------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------- |
| **Codex**           | 1. プロジェクトを信頼する（Codex は信頼済みのプロジェクトの `.codex/config.toml` のみを読み込みます）<br>2. Codex を再起動して MCP を再接続する |
| **Claude Code**     | そのディレクトリで新しいセッションを開始するか、`/mcp` で再接続する（信頼操作は不要。Hook は次の発言から新しい設定を使います）                  |
| **Gemini CLI**      | そのディレクトリで新しいセッションを開始し、案内に沿ってプロジェクトを信頼して `/mcp` で接続を確認する                                          |
| **Antigravity CLI** | そのディレクトリで新しいセッションを開始し、`/mcp` で接続を確認する（Hook は次の発言から新しい設定を使います）                                  |

再接続後、エージェントに「記憶を検索して」と依頼してエラーなく応答すれば準備完了です（検索結果が 0 件でも接続は正常です）。

Codex・Claude Code・Gemini CLI・Antigravity CLI の連携は、次のコマンドで確認できます。

- `memnive status` は Worker やバックグラウンド処理の状態に加え、登録や診断結果のあるホストごとに連携の状態を表示します。
- `memnive status --diagnose` では、登録した設定の変更や欠落、Hook の無効化、入力の不備で自動保存できなかった Hook の警告を確認できます。破棄された入力は、理由ごとに最後の発生が直近 7 日以内のものを報告します。Hook の無効化は Claude Code の `disableAllHooks`、Gemini CLI の `hooksConfig.enabled` と `hooksConfig.disabled`、Antigravity CLI の `memnive.enabled` を確認します。
- `memnive connect test <agent>`（例 `memnive connect test codex`）は対象の連携設定を検査し、MCP サーバーを起動して初期化、ツール一覧の取得、`memory_read session` の応答まで確認します。Claude Code・Gemini CLI・Antigravity CLI で Hook も登録している場合は、無効化されていれば MCP 疎通の確認前にエラーを返します。

---

## 日常の使い方

### エージェントとの会話で記憶を使う

特別なコマンドを意識しなくても、普段の会話の中でエージェントに記憶を活用してもらえます。

- **思い出す（`memory_read`）**: 過去の好み・決定・文脈が必要な場面では、エージェントが記憶を検索し、以前の会話を覚えているかのように自然に回答します。「前回の引き継ぎ事項を探して」のように明示的に頼むこともできます。
- **後のセッションに残す（`memory_write`）**: このセッションが終わっても有効で、将来の判断に関わり、この作業フォルダなどに固有で、コードや文書からは得にくいこと（決定とその理由、失敗から得た教訓、利用者の好みなど）を、エージェントが自分から知識用の Scope に保存します（基準は [MCP インターフェースと検索仕様の「保存」](mcp-interface-and-search.md#保存memory_write)）。「このリリース手順を覚えておいて」と頼むこともできます。
- **忘れさせる（`memory_forget`）**: 「さっきのトークンに関する記憶を消して」のように依頼すると、削除対象のプレビューを提示したうえで確定後に削除します（詳細な仕様は [MCP インターフェースと検索仕様の「忘却」](mcp-interface-and-search.md#忘却) を参照してください）。

通常の検索結果では、Claim の最新の根拠時刻を `Latest evidence` に表示します。同じページの最上位の Claim の根拠より新しい Memory があれば、見出しで知らせます。最新の方針を確認したいときは、エージェントに「新しい発言を優先して検索して」（`search` の `recency: "observed"`）と頼めます。変更の経緯も知りたいときは「時系列で確認して」（`timeline: true`）と添えてください。

### SKILL で記憶を確実に使う

会話の中での思い出しや保存は、エージェントの判断に任されます。決まった手順で確実に動かしたいときは、`memnive install` が入れる SKILL を名前で呼びます。記憶のための SKILL は次の 5 つです。SKILL は、名前で呼んだときだけ動きます。

| SKILL                    | 呼ぶ場面                                       | 動き                                                                                                                                                                                                                           |
| ------------------------ | ---------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `memnive-recall <話題>`  | 前に決めたことを確実に引きたいとき             | 話題で記憶を検索して答えます。必要なら根拠や原文の前後も読みます                                                                                                                                                               |
| `memnive-resume [話題]`  | セッションの始めに、前回の続きから始めたいとき | 最近の会話と、明示的に残した記憶から、作業の状況をまとめます                                                                                                                                                                   |
| `memnive-save [内容]`    | 会話の区切りで、後のセッションに残したいとき   | 会話から 4 条件（持続・影響・固有・他から得にくい）を満たす項目を洗い出し、作業の記録は話者ごとにまとめて保存し、人格の覚え書きは 1 件ずつ保存します。内容を続けて書くと、その内容を保存します                                 |
| `memnive-forget <対象>`  | 特定のことを忘れさせたいとき                   | 対象と、同じ内容を引用している記憶を集め、削除対象のプレビューを見せます。確認を取ってから削除します                                                                                                                           |
| `memnive-compact <話題>` | 知識用の Scope の 1 つの話題をまとめたいとき   | persona notes を除く知識用の Scope から関連する記憶とグラフ上の根拠を集め、別の話題も含む記憶は残します。日付入りの要約と削除対象を見せ、確認を取ってから保存して削除します。元の文面や時刻など 1 件に移せない属性は残りません |

呼び方と、入れた後に使えるようになる時点は、エージェントごとに違います。

| Agent               | 呼び方の例                           | 置き場所                                         | 使えるようになる時点                                      |
| ------------------- | ------------------------------------ | ------------------------------------------------ | --------------------------------------------------------- |
| **Claude Code**     | `/memnive-recall 前回のリリース手順` | `~/.claude/skills`（`CLAUDE_CONFIG_DIR` を優先） | すぐ                                                      |
| **Codex**           | `$memnive-recall 前回のリリース手順` | `~/.agents/skills`                               | 自動で読み込みます。一覧に出なければ Codex を再起動します |
| **Antigravity CLI** | `/memnive-recall 前回のリリース手順` | `~/.gemini/config/skills`（App と共有）          | `/skills reload` の後か、新しい会話から                   |

- 同じ場所に、[AI と話しながら人格を作る](#ai-と話しながら人格を作る) `memnive-create-persona` と、[既存の人格から分岐する](#既存の人格から分岐する) `memnive-fork-persona` も入ります。
- 記憶のための 5 つの SKILL は、最初にそのディレクトリで記憶が使えるかを確かめ、使えないときは `memnive init` を案内して止まります（`memnive init` の終わりに、接続済みエージェントで使える SKILL の呼び方が表示されます）。
- Gemini CLI には SKILL を入れませんが、Codex 用の `~/.agents/skills` も読みます。Codex に SKILL を入れていると、Gemini CLI ではエージェントが自分の判断で使える SKILL として見えます（使う前に許可が求められます）。
- 初回の導入や追加でも、同じ場所にある同名のファイル（自作の `memnive-recall/SKILL.md` など）を上書きします。自作の SKILL は別のフォルダに移しておいてください。`memnive install`、`memnive install --refresh`、`memnive update` は、登録済みの SKILL の変更や欠落を現在の定義に戻し、連携記録も更新します。
- Claude Code で `CLAUDE_CONFIG_DIR` を変えると、導入時に記録した場所と一致せず SKILL の更新・削除が止まります。導入時の `CLAUDE_CONFIG_DIR` に戻してから実行してください。

SKILL だけを後から追加・削除することもできます。

```sh
memnive connect ls
memnive connect update <agent> --add-component skills
memnive connect update <agent> --remove-component skills
```

削除時は Memnive が入れたファイルと空になった `memnive-*` フォルダだけを消し、`skills` フォルダやほかの SKILL は残します。Memnive が入れた SKILL のファイルを書き換えている場合は、保護のため次のように動作します。

- **`memnive connect update <agent> --remove-component skills` / `memnive connect remove`**: 書き換えたファイルがあると止まります。元に戻すか消してから再実行してください。
- **`memnive uninstall`**: Hook・利用指示・許可ルールを外して続行し、7 つの `memnive-*` フォルダと MCP 接続は残ります（元に戻してから実行すればすべて消えます）。

各 SKILL の内部手順や整合性チェックの詳細仕様は [MCP インターフェースと検索仕様の「SKILL」](mcp-interface-and-search.md#skill) を参照してください。

### 会話の自動保存

Codex・Claude Code・Gemini CLI・Antigravity CLI では、ディレクトリの保存先である原文用 Scope が On なら、**利用者の発言**と **AI の応答**が Hook によって原文用 Scope（`captureScope`）へ自動的に保存されます。Gemini CLI は道具の呼出しの合間の発言も含めて、そのターンの応答をまとめて保存します。ほかのエージェントでは最終応答を保存します。Antigravity CLI の Hook の入力には本文が入らないため、会話記録の `transcript_full.jsonl` から、過去履歴の取込みと同じ規則で読みます。Claude Code の `claude -p`、Gemini CLI の `gemini -p`、Antigravity CLI の `agy -p` による非対話実行も対象です。

作業ログの自動保存は原文用 Scope ごとに切り替えます。同じ保存先を使うすべてのディレクトリで、Agent を再接続せずに次の発言から反映されます。Off にした時点で待機中の会話もその作業ログには保存しません。人格の会話保存は独立しています。

```sh
memnive admin scope update <原文用の名前> --allow-capture false
memnive admin scope update <原文用の名前> --allow-capture true
```

#### プライバシーとノイズ対策

- **サブエージェントと委任会話の除外**: サブエージェントの会話、および Claude Code の Codex プラグインに委任した Codex の会話は保存しません。
- **忘却ターンの除外**: `memory_forget` または Psynive の `forget_search`・`forget` を呼び、忘却印が付いたターンの発言は Worker が速やかに削除し、そのターンの応答も保存しません（Worker 停止中は次回起動時に削除）。Codex・Antigravity CLI は `PreToolUse`、Gemini CLI は `BeforeTool` で呼出し前に印を付けます。印が付けば、その後に失敗・取消しとなっても作業ログと人格の両方から除外します。Claude Code は `PostToolUse` と `PostToolUseFailure` で判定します。
- **マスクと待機領域経由の保存**: Hook は秘密情報などをマスクしたうえで待機領域を経由して Worker へ渡し、Worker が権限と `captureScope` を確認して保存します（Worker がすぐに応答しない場合は待機領域に保持されてあとから自動で取り込まれます）。保留や失敗の通知は会話に表示されません。待機中の件数は `memnive status --json` で確認できます。

#### Gemini CLI での違いと制限

Gemini CLI の Hook は、Gemini CLI の文書とソースに合わせて作っています。実機では確かめていません。

- **保存する範囲**: `@ファイル` で参照したファイルの中身は保存しません。利用者が打った文だけを発言として保存します。
- **自動の送り直し**: 道具を使ったあとの応答が空だと、Gemini CLI は結果の説明を求める文を自分で送り直します。この送り直しのターンは、発言も応答も保存しません。
- **忘却の確認**: 忘却の呼出しをターンに対応付けられないと、保存を除外する印が付かないことがあります。`memnive status --diagnose --json` で[拒否統計](mcp-interface-and-search.md#出力形式と診断)を確認してください。
- **モデルの切替え**: 利用の上限に達してターンの途中でモデルが切り替わると、そのターンの応答は保存されません。忘却の道具を呼んでも、印が付かないことがあります。
- **ほかの Hook との併用**: 対応付けを保証しないのは、次の場合です。
  - 追加文脈を返す Hook を Memnive より前に置き、`sequential: true` で順に実行する場合。その文脈が発言に混ざり、応答が保存されません。
  - ほかの Hook が `AfterAgent` でターンをやり直させる場合。
  - 同じ会話、同じディレクトリで、複数のターンが並行する場合。
- **環境変数の絞り込み**: GitHub Actions など、Gemini CLI が Hook に渡す環境変数を絞る環境では、`MEMNIVE_NO_CAPTURE=1` が Hook に届きません。`settings.json` の `security.environmentVariableRedaction.allowed` に `MEMNIVE_NO_CAPTURE` を足してください。
- **Hook の停止**: `hooksConfig.disabled` に `memnive` を書くと、Memnive の 4 つの Hook がまとめて止まります。

#### 知識の保存の促し

自動保存が On で知識用の既定の保存先があるディレクトリでは、同じ会話で利用者の発言が 3 回に達すると、Hook が AI へ追加の文脈を渡し、そのターンを終える前に未保存の重要な項目（4 条件を満たすもの）を `memory_write` 1 回で保存するよう促します（そのターンで利用者が忘れるよう頼んだ内容は保存しないよう伝えます）。

- 促し文でターンは延びません。Codex・Claude Code では促し文は画面に表示されません（画面に出るのは AI が実行した `memory_write` の呼出しのみ）。Antigravity CLI では促し文が会話の記録に残りますが、`agy -p` の出力には出ません（対話画面での表示は確かめていません）。最終応答は通常どおり自動保存されます。
- `claude -p` や SDK、`codex exec resume`、`agy -p --conversation` でも同じ条件で働きます。新しい会話を 1 回だけ実行しても 3 回には届きませんが、再開して 3 回以上話すと保存することがあります。

#### 1 回だけ自動保存を止める

1 回の実行だけ自動保存と保存の促しを止めたい場合は、環境変数 `MEMNIVE_NO_CAPTURE=1`（厳密に `1`）を付けて起動します。Hook による人格の文脈の追加とターン保存、Antigravity CLI の会話とディレクトリの対応付けも止まります。MCP 自体は動きますが、Antigravity CLI では会話を特定できないと作業権限や人格を使えないことがあります。

```sh
MEMNIVE_NO_CAPTURE=1 claude -p "この質問は保存しないで"
MEMNIVE_NO_CAPTURE=1 codex exec "この実行は保存しないで"
```

Hook の登録イベント・除外条件・2 秒の応答待ち・促さない条件とカウントのリセット・拒否統計（`rejections.json`）の詳細仕様は [MCP インターフェースと検索仕様の「Hook」](mcp-interface-and-search.md#hook) を、MCP を直接起動する場合のオプション（`--capture-scope` 等）は [起動オプション](mcp-interface-and-search.md#起動オプション) を参照してください。

### 人格と話す（`memnive persona`）

Claude Code・Codex・Gemini CLI・Antigravity CLI では、人格を 1 つ選ぶと、記憶を止めたディレクトリを除いて AI がその人格として話します。`memnive remote` でつないだ端末では、サーバーの既定の人格を使うか、連携やディレクトリごとにサーバー上の人格を指定できます。同じ人格を選んだエージェントは、会話の履歴と覚え書きを共有します。人格は、[psynive-core](https://github.com/sabit63/psynive-core) の Seed（人物像、気質、価値観、口調、初めの考えを書いた JSON）から作ります。MCP サーバーと Hook は Memnive のものだけを使い、Psynive の MCP サーバーは登録しません。

```sh
# Seed から人格を作る（背景も一緒に取り込める）
memnive persona create mira --seed ./mira.seed.json
memnive persona create mira --seed ./mira.seed.json --backgrounds ./mira.backgrounds.json

# 作った人格を一覧する
memnive persona list

# 人格の中身と、問いに当たる背景を確かめる
memnive persona inspect mira --query "灯台の修理"

# ホームの既定の人格に mira を選ぶ
memnive persona use mira

# いまのディレクトリで人格が働くかを確かめる
memnive persona status

# ホームの既定の人格を外す
memnive persona off
```

Memnive のホームは 1 人で使い、ホームの既定の人格を 1 つ選べます。エージェントや接続ごとに別の人格を指定しても、既定の人格は変わりません。特定のディレクトリだけ別の人格にしたいときは、[ディレクトリごとに人格を固定](#ディレクトリごとに人格を固定する)します。

#### 接続ごとに人格を選ぶ

```sh
memnive install --agent claude-code --persona mira
memnive install --agent codex --no-persona
memnive serve --persona mira
MEMNIVE_PERSONA=mira memnive serve
```

- `install --agent` はシェルの `MEMNIVE_PERSONA` を無視します。`--persona <ID>` で連携の MCP と Hook に人格を指定し、`--no-persona` で無効にします。`memnive install --agent codex --inherit-persona` のように指定すると、連携の指定を解除してディレクトリの指定か既定に戻せます。選択を指定せずに登録を更新すると、以前の選択を保ちます。
- 連携ごとの指定には `--agent` が必要です。Codex の MCP には `config.toml` の `env.MEMNIVE_PERSONA`、ほかの MCP と Hook には起動引数で指定を渡します。接続の指定を変えたらエージェントを再接続してください。
- `serve` と Hook は `--persona <ID>` または `--no-persona` を環境変数 `MEMNIVE_PERSONA` より優先します。両方の引数は同時に使えません。空の環境変数は `--no-persona` と同じです。明示した人格が見つからないときに別の人格へ切り替わることはありません。
- 指定を省いた場合、対応エージェントの連携と、作業用 Scope を指定しない `memnive tool` はディレクトリの指定に従い、それもなければ既定の人格を使います。汎用の stdio と [HTTP 接続](#http-で人格と話す)では明示したときだけ使えます。`serve --admin` は `MEMNIVE_PERSONA` を無視します。`--persona` との併用はエラーです。記憶を止めたディレクトリでは明示しても人格は働きません。

#### ディレクトリごとに人格を固定する

```sh
# いまのディレクトリと配下を mira に固定する
memnive persona use mira --directory

# ./private と配下では人格を使わない
memnive persona off --directory ./private

# 指定を消して、親の指定かホームの既定に戻す
memnive persona unset --directory ./private
```

人格の選択は次の優先順位で決まります（上が強い）。

| 優先順位 | 設定                                                                   | 挙動                                                                 |
| :------: | ---------------------------------------------------------------------- | -------------------------------------------------------------------- |
|    1     | `memnive uninit` による停止                                            | どの指定があっても人格は働かない                                     |
|    2     | 接続・連携での明示（`--persona` / `--no-persona` / `MEMNIVE_PERSONA`） | その接続・連携だけ指定した人格（または無効）を使う                   |
|    3     | ディレクトリの指定（最も近い親のパス）                                 | そのディレクトリと配下で指定した人格を使う（`off` なら人格のみ停止） |
|    4     | ホームの既定（`memnive remote` 接続中はサーバーの既定）                | 上記がいずれも未指定のときに使う                                     |

> **注**: 3・4 の自動適用は対応エージェント連携（Claude Code・Codex・Gemini CLI・Antigravity CLI）と、作業用 Scope を指定しない `memnive tool` で働きます。汎用 stdio や HTTP 接続では、2 の明示指定（`--persona` / `MEMNIVE_PERSONA`）があるときだけ人格を使います。

- **記録する場所**: 指定は、このマシンのホーム（`config.json` の `personaDirectories`）にパスで記録します。ディレクトリの中にファイルは置きません。`PATH` を省くと、いまのディレクトリが対象です。
- **効く範囲**: いちばん近い親の指定が効きます。指定がなければ、ホームの既定の人格を使います。
- **人格を使わない指定**: `persona off --directory` は、そのディレクトリと配下で人格を使わないようにします。作業の記憶の権限と自動保存はそのままです。
- **連携で人格を指定している場合**は、連携の指定が優先されます。`persona off --directory` は通常の出力で警告し、該当する連携ごとに解除コマンドを表示します。たとえば Codex では `memnive install --agent codex --inherit-persona` を実行して再接続すると、ディレクトリの指定が効きます。
- **指定を消す**: `persona unset --directory` で消すと、親の指定かホームの既定に戻ります。従来の `persona use --inherit --directory` も同じ操作です。なくなったディレクトリの指定も、パスを指定して消せます。
- **指定できる人格**: 作成済みの人格だけです。指定した人格を開けないときも、ホームの既定には切り替わりません。手元に未作成の人格を指す指定が残っている場合は、人格なしで続け、発言と応答を人格の保存待ちに残しません。
- **確認**: 指定の一覧は `memnive persona list`、現在地での選択とその出所は `memnive persona status` で確認できます。通常の出力には、該当する指定や連携別の上書きを解除するコマンドも表示されます。
- **Dashboard**: **Persona** 画面の **Use** の表でも、指定の追加・変更・削除ができます。追加するディレクトリは絶対パスで入力します。このマシンの Scope に登録したパスは、候補から選べます。行を変えると、その場で保存します。
- **会話の途中で指定の違うディレクトリへ移った場合**: Hook は発言ごとにそのときのディレクトリで人格を選び、MCP は接続のディレクトリで選びます。そのため、文脈と会話の保存は移動先の人格、覚え書き・検索・忘却は元の人格になることがあります。配下のディレクトリへ移るだけなら、同じ人格のままです。
- [**`memnive remote` でつないだ端末**](#memnive-remote-で人格と話す)でも、端末のホームの同じ表を使います。該当するディレクトリ指定があれば、その人格 ID をサーバーで選びます。指定がない場合はサーバーの既定に従い、人格を使わない指定（`off`）があれば人格を使いません。`remote offline` では指定をすべて残し、手元にない人格の指定は `remote online` で再開します。`remote leave` では手元にない人格の指定を削除します。接続中に指定を変えると、Hook は次の発言から、MCP は次の接続から反映します。

#### ホームの既定の人格と管理

- **`persona use` / `persona off`**: ホームの既定の人格を切り替え・解除します。`memnive init` していないディレクトリやホームの外、作業 Scope がない場所でも働き、ディレクトリの設定は変えません（`--directory` を付けるとホームの既定ではなく[ディレクトリの指定](#ディレクトリごとに人格を固定する)を変えます）。`persona off` で外しても、連携や接続で明示した人格・作業権限・保存済みの記憶はそのままです。`use` と `off` は `uninit` で止めたディレクトリからも実行できます。
- **選ぶ入口**: ホームの既定（`config.json` の `personaId`）は、`persona use` のほか、`memnive install` の選択画面と Dashboard の **Persona** 画面（**Use** 表の **Default** 行）から変えられます。どちらも **Off** で既定を外せます。ディレクトリの指定は `persona use`・`persona off`・`persona unset` の `--directory` と Dashboard から変えられます。
- **`memnive uninit`**: 記憶を止めたディレクトリと独自設定のない配下では人格も止まります。その下で独自に `init` した子ディレクトリでは働き、止めたディレクトリで再び `init` すると戻ります。
- **確認コマンド**: 作成済みの人格とディレクトリ指定の一覧は `memnive persona list`（`persona ls`）、現在地で働く人格と出所の確認は `memnive persona status` で見られます。

<details>
<summary>ID・Seed・作成やり直し・<code>persona list</code> / <code>persona status</code> の詳細仕様</summary>

- **人格の ID** は英小文字・数字・`_`・`-` の 1〜40 字で、先頭は英小文字または数字です。人格の名前（Seed の `name`）には、予約の名前 `memnive-user` を使えません。
- **`create`** は同じ Seed と背景でもう一度実行しても成功します。Seed か背景が違うと拒否します。前の人格を残すときは、別の ID で作ります。人物像、口調、気質、価値観、固定の考えの合計が 8,400 文字ほどを超える Seed も、初回の文脈に入りきらないので拒否します。
- **消えた人格と同じ ID を使うには**、[人格の削除](#人格を削除して同じ-id-で作り直す)で残った指定、許可、保存待ちの会話を片づけてください。前の人格の設定や会話を引き継がないよう、これらが残っている間は `create` が拒否されます。
- **新しい人格を作ると、確認中だった設定の変更はやり直しになります。** 作る前に出した下見（人格の切替え、学び、埋め込みなど）を、作ったあとで確定しようとすると、設定が変わったと表示されます。もう一度下見から行ってください。
- **`persona off`** はホームの既定の人格だけを外します。`--directory` を付けると、ホームの既定は変えず、そのディレクトリと配下で人格を使わない指定にします。連携や接続で明示した人格、作業の権限、保存済みの記憶はそのままです。
- **`persona list`**（`persona ls`）は、作った人格ごとに、ID、Seed の名前、学びの設定、背景の埋め込みの設定、技術作業での口調の指定（`workBoundary`）、開けるかどうかを表示します。作成が途中で止まった人格は出ません。ディレクトリの指定の一覧（`personaDirectories`。パスごとの人格 ID、人格を使わない指定は `null`）も表示します。接続中はサーバーの人格と既定の ID（`personaId`）、端末のディレクトリの指定を表示します。サーバーに届かないと一覧を取得できません。
- **`persona status`** は、`MEMNIVE_PERSONA` を反映した選択（`selected`）、いまのディレクトリで働く手元の人格（`effective`）、その理由（`reason`）、ディレクトリの利用が有効か（`directoryEnabled`）、選択の出所（`source`）、効いている指定のディレクトリ（`personaDirectory`）、人格 ID を明示した連携一覧（`explicitIntegrations`）を返します。出所は、接続の明示（`connection`）、ディレクトリの指定（`directory`）、ホームの既定（`home`）のどれかです。`personaDirectory` は、ディレクトリの指定が効いていないときは `null` です。`--json` では `data` の中にあり、各連携には `adapterId`・`integrationId`・`personaId` が入ります。連携別の指定は `effective` には反映されません。理由は、働いている（`active`）、選んでいない（`unselected`）、このディレクトリで停止中、人格を使わない指定、ディレクトリで指定した手元の人格が未作成、または環境変数が空（`disabled`）、サーバーにつないでいて手元の人格が止まっている（`remote`）のどれかです。
- **`reason` が `remote` のとき**も、ディレクトリの指定が効いていれば `source` は `directory`、`personaDirectory` は指定のパスです。`source` が `home` なら `selected` は手元の既定です。手元の `effective` は `null` です。`serverConversation` は、`uninit` による停止か人格を使わない指定なら `disabled`、それ以外でディレクトリに人格 ID を指定していれば `active` です。指定がなければ、最後に取得したサーバーの方針に従い、既定があれば `active`、なければ `unselected`、方針が未取得なら `null` です。接続ごとの指定は反映しません。サーバーへの接続や人格の有無は確認しません。

</details>

人格が働くディレクトリでは、Hook が発言に合わせて AI に文脈を渡します。いまの会話はエージェントがすでに持っているので、含めません。

- **最初の発言**では、人物像、口調、気質、価値観、考え、覚え書きに、前の会話や関連する過去の発言、背景を収まる範囲で添えます。手元の Hook は、前の会話を選ぶときに同じディレクトリでのやり取りを優先します。Hook の出力に失敗するなど、文脈を渡せたターンがまだ保存されていない間は、次の発言にも全体を渡します。
- **同じ人格との会話の続き**では、名前と、設定してあれば一人称だけで話し方を思い出させます。覚え書きに変更があれば、前の一覧を置き換えると明記して渡します。最後の 1 件を消したときも、現在は 0 件だと伝えます。変更のない覚え書き、固定の考え、会話から変わる考えは省きます。前の会話の欄も丸ごと省きます。発言のたびに語の一致で関連の深い過去の発言と背景を探し、背景の埋め込みが使える場合は意味でも探します。全体を最後に渡してから引用済みの発言や背景は検索結果から省きます。長い原文は同じ抜粋だけを省くので、問いに応じて別の箇所を引用できます。
- **定期的に全体を送り直す**には、たとえば `memnive config set personaFullContextInterval 3` を実行します。1、4、7 ターン目のように 3 ターンおきに、初回と同じ範囲で検索結果も含めて文脈を組み直します。引用済みの箇所も検索の候補に戻ります。前の会話の欄には、最後に全体を渡してから新たに候補になった発言を、途中の短縮ターンの間に増えた分も含めて載せます。`1` なら毎回です。同じ会話で別の人格を使ってから元に戻したときや、Worker の再起動などで状態が失われたときも全体を渡します。
- **既定では定期再送はオフ**（未設定または `0`）です。エージェントが会話を圧縮したり、利用者が会話を巻き戻したりしても、それをきっかけに人物像や覚え書きが自動で送り直されることはありません。定期的に補いたい場合は `personaFullContextInterval` を設定してください。

残っている会話が多くて検索に時間がかかるときは、関連する過去の発言と背景を外して渡します。Worker が止まっているときは、Hook が起動します。起動を含めて 1.25 秒以内に応えないときは、そのターンは人格の文脈なしで続きます。単独の構成とサーバー自身では、ターンごとに、利用者の発言と AI の応答（[会話の自動保存](#会話の自動保存)と同じ範囲）を 1 組で、人格の記憶に保存します。つないだ端末では、Hook が人格の文脈を出力できたターンだけを人格に保存します。作業の記憶への自動保存は、これとは別に動きます。

#### 技術作業では人格の影響を言い回しに限る

コードレビューなどで、人格の口調を保ちながら、作業範囲や指摘内容、重大度、根拠、不確実な点、失敗については証拠に基づいて判断するよう AI に伝える設定です。他の AI に作業を任せるときや、結果をまとめるときも含みます。人格ごとに設定でき、既定はオフです。Dashboard の **Persona** → **Personas** でも、対象の人格の **Work boundary** を切り替え、下見して確定できます。設定のためにモデルを呼び出すことはありません。

```sh
memnive persona work-boundary on mira --dry-run  # 文脈に収まるか確認
memnive persona work-boundary on mira            # 確認して有効にする
memnive persona work-boundary status mira        # 現在の設定を表示
memnive persona work-boundary off mira           # 今後の追加を止める
```

単独のマシンかサーバーで実行します。どのコマンドも `--json` に対応し、`on` と `off` には `--dry-run`（下見）と `--yes`（確認を省いて確定）を使えます。JSON 出力で確定するときは `--yes` が必要です。

オンにすると、最初の発言にも会話の続きにも同じ指示を 1 行加えます。切り替えた次のターンでは、人格の文脈全体を送り直します。**オフにしても、それまでに渡した指示はエージェントの会話履歴に残ります。** その指示を含めずに作業するには、新しい会話を始めてください。

`persona list` と `persona inspect` の `workBoundary` で設定を、`persona context` で実際の文章を確認できます。Seed と有効な学びの方向が長くて指示が収まらない場合、`on` は設定を変えずに終了します。手動で設定した場合など、文脈を組み立てるときに収まらなければ指示の 1 行だけを省き、`memnive persona inspect mira --json` の `context.skipReasons` に `workBoundaryOmitted` を記録します。上限に近い Seed では、全体を渡すターンで指示を省いても、会話の続きでは空きが増えて指示が入ることがあります。

#### 学びの方向を変える

どんな経験から何を学んでほしいかを、人格ごとに記せます。Seed の `learning_direction` が初期値です。方向を変えても Seed と学びのオン・オフは変わりません。**学びがオンなら、通常のまとめ処理で有効な方向も生成モデルに送ります。**

単独のマシンかサーバーで、Dashboard の **Persona** → **Beliefs** → **Learning direction** を開きます。**Save override** は上書き、**Clear** は Seed の指定も含めて無効化、**Reset to seed** は初期値に戻す操作です。Seed に指定がなければ、戻したあとの方向はありません。

CLI でも同じ操作ができます。次の例はそれぞれ独立した操作です。

```sh
memnive persona direction show --persona mira --json
memnive persona direction set "失敗から次の確認方法を学ぶ" --persona mira
memnive persona direction set --file ./direction.txt --persona mira
memnive persona direction clear --persona mira
memnive persona direction reset --persona mira
```

`--persona` を省くと現在地で有効な人格が対象です。本文は 1〜2,000 文字で、空白だけの文や NUL は使えません。Seed と技術作業の指示を合わせて Hook の文脈に収めてください。ファイルは UTF-8 で用意します。変更は即時です。確認した状態にだけ適用するには、`show` の `data.stateVersion` を `--version` に指定します。競合したら読み直してください。会話中に[エージェントに変更を明示的に頼む](mcp-interface-and-search.md#学びの方向の読取りと変更)こともできます。

#### 人格が学んだ考えを削除する

単独のマシンかサーバーで、Dashboard の **Persona** → **Beliefs**（学んだ考えの削除ボタン）または CLI（人格 ID と考えの ID を指定）から削除できます。リモート接続中の端末や MCP ツールからは削除できません。

```sh
memnive persona belief list mira               # 考えの ID、本文、状態、適用範囲を確認
memnive persona belief delete mira 7 --dry-run # 7 と一緒に消える考えを下見
memnive persona belief delete mira 7           # 今回の下見を確認して削除
```

**指定した考えをもとに作られた考えも一緒に消えます。** 下見には、削除するすべての考えの ID と本文に加えて、外れる根拠のリンク、置き換え、例外の件数が出ます。Seed に含まれる考え（一覧で `seed` が `true`）は、後から変わり得るものも含めて削除できません。考えの削除は元の会話を忘れる操作とは別です。すでにエージェントに渡した文章も残ります。

どちらのコマンドも `--json` に対応します。対話できない場合や `--json` で削除を確定する場合は `--yes` が必要です。`--yes` は実行時の下見をそのまま承認します。確認中に人格が作り直されたり状態が変わったりすると、削除は止まります。学びの処理中も確定できません。処理が終わったら、一覧と下見をもう一度確認してください。

#### 人格を削除して同じ ID で作り直す

単独のマシンかサーバーで `memnive persona delete <ID> [--dry-run] [--yes] [--json]`、または Dashboard の **Persona** 画面（選択中の人格の削除ボタン）を使います。`memnive remote` でつないだ端末では実行できません。

```bash
memnive persona delete mira --dry-run  # 退避先、ホームの既定、ディレクトリ指定の件数、許可、保存待ちの件数を確認
memnive persona delete mira            # 表示を確認してから削除
memnive persona create mira --seed ./new.seed.json
```

確認すると、`~/.memnive/personas/<ID>` を `~/.memnive/discarded-personas/deleted/<UUID>/personas/<ID>` に移します。`--json` の `data.archivePath` に今回の退避先が出ます。**専用 Scope と保存待ちの会話の本文は削除されるため、退避したファイルだけでは元に戻せません。** 必要なら先に一体バックアップを取ってください。

この ID を指定したホームの既定とディレクトリの指定、学びと背景の埋め込みの許可、`work-boundary` の設定も消します。ほかの人格、人格を使わない指定（`null`）、作業用 Scope は残ります。環境変数や連携で明示した ID は変わらないため、再利用の前に `memnive persona status` で確認してください。

作成途中でも、ディレクトリが消えて設定や保存待ちだけが残っていても実行できます。対象がなければ `NOT_FOUND` になります。学びや忘却の途中なら完了後に、確認中に設定や保存待ちが変わったら下見からやり直してください。対話できない場合や JSON 出力で確定するときは `--yes` が必要です。

#### 保存待ちの会話を確認して破棄する

単独で使うマシンかサーバー上で `memnive persona recover --dry-run` を実行すると、端末からの保存待ち、届けられないターン、作成途中の人格などの状態を確認できます（本文は表示しません）。

- `memnive persona recover --discard-undeliverable [--persona <ID>]`: 届けられないターンの本文を破棄します（再送防止の記録だけ残します）。作成を再開する予定があれば、先に `persona create` をやり直してください。
- `memnive persona recover --discard-incomplete [--persona <ID>]`: 作成途中の人格のファイルを `~/.memnive/discarded-personas/incomplete/` に退避し、専用 Scope を削除します。作成を再開しないときだけ使います。
- `memnive persona recover --discard-remote-save`: 端末からの保存待ち記録を `.invalid` ファイルへ退避します（24 時間後に自動削除）。忘却や次の保存が進まないときに使います。

破棄オプションは 1 回に 1 つだけ指定します（`--yes` で確認省略、`--json` で JSON 出力）。

#### 既存の人格から分岐する

単独のマシンかサーバーで、編集した Seed と選んだ記憶から別の ID の人格を作れます。元の人格と現在の選択は変わりません。**片方で忘れても、もう片方にコピーした内容は残ります。**

AI と進めるなら、Claude Code・Antigravity CLI では `/memnive-fork-persona`、Codex では `$memnive-fork-persona` と呼びます。資料が今の会話や記憶に残ることがあるため、[この SKILL](mcp-interface-and-search.md#memnive-fork-persona) は保存先を確認し、読む範囲の承認を待ちます。下見の承認と作成後の切替えの承認は別です。

CLI では、まず必要な資料を確認します。`fork-source` は `notes`（覚え書き）、`backgrounds`（背景）、`conversations`（会話）を 1 ページずつ返します。続きは `data.nextCursor` を `--cursor` に渡します。

```sh
memnive persona inspect mira --json
memnive persona fork-source mira notes --json
memnive persona fork-source mira backgrounds --json
memnive persona fork mira sora --seed ./sora.seed.json --notes all --backgrounds none --dry-run --json
```

- `--notes` と `--backgrounds` は別々に `none`（既定）、`all`、またはコピーする `inputId` のカンマ区切りを指定します。背景の公開範囲は引き継ぎます。会話、根拠、学んだ考えは直接コピーせず、価値観は新しい Seed の初期値から始まります。
- `--direction-policy effective`（既定）は元の上書きや明示的な無効化を引き継ぎ、それ以外は新しい Seed に従います。`new-seed` は常に新しい Seed に従い、`none` は方向を無効にします。技術作業の指示を付ける場合は `--work-boundary` を指定します。
- `--additional-notes FILE` には文字列の配列、`--additional-backgrounds FILE` には背景の配列を指定できます。**分岐時の追加背景**は `partner_id` を省くと非公開です。書き出し対象の共通の背景には `"partner_id": null` と `--allow-global-additional-backgrounds` を指定し、下見の値を使って確定します。
- 下見で件数、公開範囲、学びの方向、Hook の文脈に収まる量を確認します。学びと背景の埋め込みはオフで始まります。埋め込みをオンにすると非公開の背景も Vector の Provider に送ります。

上の例を確定するには、`GENERATION` と `DIGEST` をそれぞれ下見の `data.expectedSourceGeneration` と `data.expectedSnapshotDigest` に置き換えます。競合したら下見からやり直してください。

```sh
memnive persona fork mira sora --seed ./sora.seed.json --notes all --backgrounds none --yes --expected-source-generation GENERATION --expected-snapshot-digest DIGEST --json
memnive persona inspect sora --json
```

#### AI と話しながら人格を作る

Seed と背景のファイルを自分で書く代わりに、SKILL `memnive-create-persona` を呼ぶと、AI と話しながら人格を作れます。Claude Code と Antigravity CLI では `/memnive-create-persona`、Codex では `$memnive-create-persona` と呼びます。後ろに、作りたいキャラクターや資料の場所を続けて書けます（人格が当たっている会話で呼ぶと、呼出しの文そのものはその人格の記憶に残ります）。

1. AI は資料を読む前に会話の開始場所で `memnive persona status --json` を実行します。実行失敗、必要な項目の欠落、`data.reason` が `remote` の場合は停止します。
   - `data.directoryEnabled` が `true` なら、今のエージェントに対応する `data.explicitIntegrations` の指定を優先し、なければ `data.effective` を使います。`data.effective` が `null` でも今の連携に指定があれば確認します。別のエージェントの指定だけなら確認は不要です。
   - 人格が働いているときは、その人格の ID を示し、会話がその人格に保存され、口調や文脈が応答に影響することを伝えます。そのまま続けるか、新しい会話でやり直すかを選んでください。続行を承認すると、今の人格の口調・性格・視点を新しい Seed、背景、創作例に持ち込まないようにして進めます。
   - やり直す場合、ここで人格だけを止めるには `memnive persona off --directory <PATH>`、作業の記憶も止めるには `memnive uninit` を使います。必要に応じて `MEMNIVE_PERSONA` をシェルで解除するか、ホームの既定を `memnive persona off` で外します。`memnive persona unset --directory <PATH>` は親やホームの指定に戻すので、別の人格が働くことがあります。連携の明示指定は `memnive install --agent <agent> --inherit-persona` で外せます。状態を再確認して新しい会話で呼び直してください。
2. 「開発重視」と「再現重視」のどちらで作るかを聞きます。違いは下の表のとおりです。呼び出すときに「開発重視で」のように書いておけば、聞きません。
3. 資料や希望を読み、文ごとに置き場（人物像、口調、固定の考え、変わりうる考え、背景）の案を示します。既存の架空のキャラクターなら、原作に当たって根拠を控えます。資料にない性格は案として示し、作者が決めるまで入れません。
4. 作者が認めた文だけで、Seed と（背景を作るなら）背景のファイルを書いて見せます。作る前に、その人格らしい返事の創作例を見ることもできます。どちらの作り方でも、1 つは開発作業の場面です。
5. 下見（`--dry-run`）で件数を確かめてから、新しい ID で作ります。
6. `memnive persona inspect` で、Seed と、利用者が言いそうな問いに背景が当たるかを確かめ、結果を見せます（背景がなければ Seed だけです）。直すところがあれば、別の新しい ID で作り直します。
7. 背景の埋め込みと学びは、作者が望んだときだけ、送り先と送る内容を下見で見せ、1 つずつ承認を得てからオンにします。
8. 最後に、ホームの既定にする（`memnive persona use <id>`）、特定の場所で使う（`memnive persona use <id> --directory <PATH>`）、今の選択を保つ、のどれかを選びます。連携の明示指定などが優先される場合は案内します。切り替えたあとは新しい会話で話しかけてください。

|            | 開発重視                                                                 | 再現重視                                                           |
| ---------- | ------------------------------------------------------------------------ | ------------------------------------------------------------------ |
| 目指すもの | 一緒に作業しやすいキャラクター                                           | 原作（オリジナルなら作者の設定や資料）にできるだけ近いキャラクター |
| 調査       | ふだんの話し方と主な人柄が分かるところまで                               | 動機、弱点、人間関係、場面ごとの変化まで                           |
| 口調       | 一人称と語尾は残し、作業の話では大げさな言い回し・冗談・たとえを使わない | 大げさな言い回しや感情の動きも、作業の話を含めて残す               |
| 欠点       | 作業に障らない言い方に直す。直せないものは入れない                       | 出る場面と例外を添えて、そのまま残す                               |
| 背景       | 作者が望むときだけ作る                                                   | 出来事や人間関係を背景として提案する                               |

既存のキャラクターでも、オリジナルでも、どちらの作り方も選べます。

- 実在の人物は、人格化や調査の対象にしません。
- 作成、点検、切替えは `memnive persona` のコマンドで行います。この SKILL は、Memnive の MCP の道具を使いません。
- エージェントが sandbox の中でコマンドを実行する設定では、`memnive persona` のコマンドの多くが Worker に届かず、`WORKER_ACCESS_DENIED` で失敗します（macOS と Linux。Windows では、原因を区別しないエラーのままです）。AI は、同じコマンドを sandbox の外で実行する許可を求めます。許可を出せない実行（承認を挟めない一括の実行など）では、作成へ進めません。
- 人格を外しても、ディレクトリの作業の記憶は止まりません。自動保存がオンのディレクトリでは、作成の会話もふだんどおり保存されます。残したくないときは、`memnive uninit` で止めたディレクトリで呼びます。
- 覚え書きと過去の会話は取り込みません。覚えておいてほしいことは、使い始めてから人格に頼みます。
- Seed と背景のファイル、調査の控え（`dossier.md`）は、作者が指定したディレクトリに平文で残ります。要らなくなったら消してください。

**人格に背景を持たせる**

背景は、人格が要るときに読む資料です。原作の設定、キャラクターシート、台詞集などを、人格を作るときに一緒に取り込めます。発言に関係する背景だけが、その回の文脈に引用されます。問いに合うものがなければ渡しません。

```json
[
  { "text": "ミラは港町ノルデの灯台守の娘で、十二歳まで灯台で暮らした。" },
  {
    "text": "利用者とは、灯台の修理を手伝った夏に知り合った。",
    "partner_id": "memnive-user"
  },
  {
    "text": "ノルデの灯台は一九八〇年の嵐で一度消えた。",
    "occurred_at": "1980-09-14T00:00:00Z"
  }
]
```

```sh
memnive persona create mira --seed ./mira.seed.json --backgrounds ./mira.backgrounds.json --dry-run  # 件数と量を確かめる
memnive persona create mira --seed ./mira.seed.json --backgrounds ./mira.backgrounds.json
memnive persona inspect mira                        # Seed、背景の件数、埋め込みの状況
memnive persona inspect mira --query "灯台の修理"   # 問いに当たる背景と、文脈に入るかどうか
memnive persona inspect mira --hook --directory . --query "灯台の修理"
memnive persona inspect mira --follow-up --query "灯台の修理"
memnive persona inspect mira --prior-query "灯台の修理" --query "灯台の修理"
memnive persona context mira                        # Hook が渡す人格の文章（引用を除く）
```

- **ファイルの形**は JSON の配列です。要素には `text`（1〜1,048,576 文字）を書きます。`partner_id` と `occurred_at`（Unix epoch の `1970-01-01T00:00:00Z` 以降の RFC 3339 日時）は省けます。ほかの欄、`null`、同じ欄の重複は拒否します。`partner_id` に書けるのは `memnive-user`（利用者との間のこと）だけで、省くと誰に対しても共通の背景になります。同じ範囲・同じ本文・同じ日時の要素は 1 件にまとめます。
- **取り込めるのは作るときだけ**です。あとから個別に追加・削除はできません。内容は `memnive persona fork-source mira backgrounds --json` で確認できます。背景を直したいときは、別の ID で作るか、[前の人格を削除して同じ ID で作り直します](#人格を削除して同じ-id-で作り直す)。Seed と背景の合計は、8 MiB に収めてください。超えると、何も書き込まずに拒否します。
- **`--dry-run`** は、背景の要素の数（`backgroundInputCount`）、重複をまとめたあとの件数（`backgroundCount`）、Seed と背景の合計のバイト数（`totalBytes`）を表示し、何も書き込みません。形の誤りは、`background[3]` のように、0 から数えた位置で示します。背景の本文は、エラーにもログにも出しません。
- **途中で止まったとき**は、同じ Seed と背景でもう一度 `create` を実行すると、続きから完成します。背景は重なりません。完成するまで、その人格は一覧に出ず、選べません。
- **`persona inspect`** は、Seed、背景の件数（`backgroundCount`）、埋め込みを待つ件数（`pendingEmbeddings`）と失敗した件数（`failedEmbeddings`）を表示します。待つ件数が 100 件を超えて数えきれないときは、`pendingAtLeast` が `true` になります。`--query` を付けると、問いに当たった背景ごとに、原文の ID、先頭 80 文字、点検した文脈に入るかどうか（`included`）を表示します。選んでいない人格も点検できます。問いは Hook と同じ方法で秘密情報をマスクし、発言として記録しません。
  - **通常の点検**（`explicit`、既定）は、新しい会話の最初の発言として確かめます。Hook よりも広く語の一致を拾うので、ここで当たった背景が Hook では候補にならないことがあります。
  - **Hook を再現する**には `--hook` を付けます。実際の会話に影響を与えず、Hook と同じ条件で候補を絞ります。`--directory .` なら、前の会話を選ぶときに今のディレクトリを優先します。別のパスも指定できます。
  - **続きを試す**には、空の問いで全体を渡した直後の短縮ターンを試す `--follow-up` か、先に試す問いを順に指定する `--prior-query`（最大 20 回）のどちらかを使います。後者では定期再送の設定も効きます。たとえば同じ問いを繰り返すと、引用済みの箇所が省かれるかを確かめられます。`--follow-up`、`--prior-query`、`--directory` は、どれか 1 つを付けるだけで Hook の再現になります。
  - **結果の見方**。最後の問いの内訳は `context`、`--prior-query` で指定した各回の内訳は `priorTurns` に出ます。`full` は全体を組んだかどうか、`skipReasons` は省略や検索の失敗などの理由です。引用の欄では、採用した件数（`included`）、枠不足などで省いた件数（`omitted`）、重複で除いた件数（`deduped`）を分けて表示します。
  - **Hook の再現は全体で 5 秒まで**です。先の問いの分や Provider の待ち時間も含み、時間を超えると `CANCELLED` で終了します。背景の埋め込みが使える場合は、先の問いも含めて再現前に Provider に送ります。
- **`persona context`** は、新しい会話の最初の発言として、Hook がエージェントへ渡す文章のうち、人格の部分（名前、話し方、特性、価値観、信念、学びの方向、覚え書き）だけをそのまま出力します。引用（過去の会話、記憶、背景）は含みません。ID を省くと、このフォルダーで有効な人格（`persona status` の Effective）を使います。`--json` を付けると、`personaId` と `text` を返します。
- **文脈に入る量**は、語が一致した背景、語が一致した過去の発言、意味で当たった追加の背景の順に、合わせて 768 UTF-16 コード単位までです。長い背景は一致語の周辺を、一致語がない場合は先頭と末尾を、合計 512 UTF-16 コード単位以内で引用します。長い資料は、話題ごとに短い要素へ分けると当たりやすくなります。

**人格の種をバックアップして別の ID で作る**

`persona export` は、作成時の Seed と今も残っている共通の背景だけを、ひな形（テンプレート）として 1 つの JSON ファイルに保存します。選んでいない人格も ID で指定できます。別のホームで復元するときは、このファイルを移してから `create` を実行します。どちらもローカルで使います。

```sh
# 件数、ファイルのバイト数、出力先を下見してから保存する
memnive persona export mira --output ./mira.template.json --dry-run
memnive persona export mira --output ./mira.template.json

# 同じホームでも別のホームでも、新しい ID で作れる
memnive persona create mira-copy --from-template ./mira.template.json --dry-run
memnive persona create mira-copy --from-template ./mira.template.json
```

**作者が Seed や共通の背景に転記した文章は、そのままファイルに書き出されます。** 平文のため、共有する前に内容を確認してください。相手専用の背景、会話、覚え書き、学習結果、モデル設定、元の人格や記憶の ID は含みません。

- 書き出す際に背景の順序と時刻表記を正規化します。元の入力順は保持されず、時刻は UTC のミリ秒表記（例：`2025-01-01T00:00:00.123Z`）になります。
- 保存先には既存のディレクトリ内の新しいファイル名を指定してください。既存のファイルやシンボリックリンクは上書きしません。`--json` でも本文は表示しません。確認を省くには `--yes` を付けます。
- 出力ファイルは所有者だけが読み書きできます。非 POSIX ファイルシステムなど、この権限を設定・確認できない環境では書き出しに失敗することがあります。
- `--from-template` は `--seed` や `--backgrounds` と併用できません。テンプレートは `formatVersion` が 1、`kind` が `seed` で、`seed` と `backgrounds`（背景がなければ `[]`）が必須です。背景に `partner_id` は書けません。日時がないときは `occurred_at` を省きます。
- 作成の下見と結果の `creationState` は、新規なら `new`、中断した作成の再開なら `resume`、同じ入力ですでに完成していれば `alreadyComplete` です。完成済みの場合は確認を求めず、学んだ内容も含めてそのまま残します。`--dry-run` でも通常の実行でも `outcome` は `unchanged` です。最初から育てるには新しい ID を使ってください。
- 書き出しの応答と作成の要求には、それぞれ JSON のエスケープや通信に必要な情報も合わせて 8 MiB の上限があります。

**背景を意味でも探す**

既定では、背景は発言と同じ語を含むときだけ当たります。人格ごとに背景の埋め込みをオンにすると、言い回しが違っても意味の近い背景が当たるようになります。既定はオフです。

```sh
memnive persona embedding on mira --dry-run  # 送り先、モデル、背景の件数を確かめる
memnive persona embedding on mira            # 背景の埋め込みをオンにする
memnive persona embedding status mira        # 設定、送り先、埋め込みを待つ件数と失敗した件数
memnive persona embedding off mira           # 送信を止める
```

- **送る内容**は、その人格の背景の本文と、意味検索に使う問いです。発言、`persona inspect --query`、Dashboard の **Inspector** の問いはマスクし、2,048 UTF-16 コード単位を超えれば先頭と末尾を使います。実際の Hook と通常の点検での問いの送信は、空でない問いで背景を追加する余地があり、意味検索に新しい埋め込みが必要な場合に限ります。会話の履歴と覚え書きは送りません。送り先は、Vector 用に選んだ Provider とモデルです。作業の Scope の送信許可とは別で、モデルの利用料がかかることがあります。
- **`persona inspect` で Hook を再現するとき**は、その人格の背景の埋め込みを許可し、意味検索が使える場合に、`--query` を先に、続いて `--prior-query` の問いを同じ方法でマスク・抜粋し、空白だけの問いと重複を除いて、再現前にまとめて送ります。問いの埋め込みがキャッシュにあっても、語の一致だけで引用の枠が埋まる場合でも送信の対象です。
- **Provider を選んでいないとき**もオンにできます。あとで Vector 用の Provider を選ぶと、そこから送り始めます。Provider を選び直したり、送り先やモデルを変えたりすると、新しい送り先で続きます。切り替えるときに、その旨を表示します。
- **効き始めるのは**、すべての背景の埋め込みを試し終え、1 件以上が成功してからです。それまでと、発言の埋め込みが時間内に返らないとき、失敗したときは、語の一致だけで探します。埋め込みに失敗した背景も、語の一致だけで当たります。語の一致で当たる背景は、意味の検索の結果にかかわらず先に文脈に入り、意味で当たった背景は残りの枠に足します。
- **応答の開始が遅れることがあります。** Hook で意味検索を行うとき、Provider の応答を待つ時間は最大 1 秒です。それまでに返らないときは語の一致だけで探します。OpenAI の `text-embedding-3-small` で測ると、待ちは続けて話すときで約 0.3 秒、間が空いたあとで 0.3〜1 秒でした。間が空いたあとは、10 回に 2 回が 1 秒に達しました。手元で動かす Provider なら、待ちは短くなります。
- **オフにすると**、それ以降は人格の背景も、背景を探すための発言も送りません。作ってある Vector は残り、もう一度オンにすると使います。送信済みのデータは取り消せません。作業の Scope で Vector を許可していれば、自動保存した会話は、これとは別に、その Scope の許可で送ります。
- **同じ ID で作り直すとき**は、`memnive persona delete <ID>` で埋め込みの許可も取り消されます。人格のディレクトリを手動で消した場合、以前の許可が残っていると `create` は拒否されます。許可だけを取り消すには `memnive persona embedding off <ID>` を使えます。
- サーバーにつないでいる間、端末自身の人格の埋め込みは止まります。サーバーの人格の背景を探すときは、サーバーでの許可と設定に従って、端末での発言の抜粋もサーバーの Provider へ送ります。

**人格に覚えておいてほしいこと**

「ミラ、これからは私をリオと呼んで」のように、利用者が人格にはっきり頼んだ、これからも続くことを、AI が覚え書きにします。目安は、関係のない別のフォルダで同じ人格と話すときにも、その頼みを守ってほしいかどうかです。「やっぱりレイと呼んで」「名前で呼ぶのはやめて」のような言い直しや取り下げも、新しい覚え書きとして加えます。文脈に入る覚え書きは保存順に、会話の引用とは別に AI に届きます。

HTTP や登録端末を含む MCP 接続から書き込んだ覚え書きは、同じ人格を使う全ディレクトリ・全セッションで AI の文脈に入ります。書き込みは信頼できるクライアントにだけ許可してください。本文はマスキング後に 1 件あたり 1,024 UTF-16 コード単位までです。

覚え書きが増えるほど、前の会話、学んだ考え、過去の発言に使える量が先に減ります。覚え書きは新しい順に選びます。1 件だけでも覚え書きの枠全体に入らないものは飛ばして、次を試します。1 件だけなら入るものが残りの枠に収まらないときは、そこで選ぶのをやめます。省かれた覚え書きは AI が `memory_read` で読みに行ったときだけ効きます。目安は 1 件 60 文字で 120 件ほどで、人物像が長いほど少なくなります。要らなくなった覚え書きを忘れると、その分が空きます。

「このプロジェクトではテストを先に書くと覚えておいて」のような頼みや、AI が自分の判断で残すことは、作業の Scope に保存します。どちらとも取れる「覚えておいて」も、聞き返さずに作業の Scope に保存します。作業の Scope がない場所では、覚え書きだけを保存できます。

覚え書きそのものを消したいときは、「リオと呼んでと頼んだ覚え書きを忘れて」のように指定してください。元の会話と覚え書きは別々に残るので、一方を忘れても他方は消えません。

**人格が会話から学ぶ**

人格ごとに、会話から考えを育てるかどうかを選べます。既定はオフです。オンにすると、Worker は会話を振り返り（内省）、いくつかの考えを経験則にまとめます。どのディレクトリから切り替えても、その人格を使うすべてのディレクトリに効きます。作業の Scope は要りません。

```sh
memnive persona learning on mira --dry-run  # 送信先と費用について確認
memnive persona learning on mira            # 学びをオンにする
memnive persona learning status mira        # モデル、状態、止まった理由、内省を待つ発言の件数
memnive persona learning retry mira         # 止まった記録を消してやり直す
memnive persona learning off mira           # 学びを止め、古い本文を片づける
```

- **送り先と費用**は、生成用に選んだ Provider とモデルで決まります。作業の送信許可とは別に、その人格との全ディレクトリの会話と考えを送ります。通常のまとめ処理では、有効な学びの方向（`learning_direction`）があればそれも送ります。モデルの利用料がかかります。生成用の Provider を選び直したり、提供元を変えたりすると、学びも新しい送り先で続きます。
- **学び始める時刻**は、その人格との最後の発言か応答から `waitHours`（既定は 1 時間）が過ぎたときです。すべてのディレクトリと会話を通して数えます。人格のあるマシンでは、応答のない発言も控えが残っている間は数えます。つないでいる端末からの会話はサーバーに届いた組だけを数えます。別の人格の会話は待ちません。`0` なら待たずに始めます。
- **学びが止まったとき**は、`status` で理由を確認します。Provider や鍵がなければ設定してください。内省の失敗が続いたときや、入力を拒まれたときは `retry` でやり直せます。まとめる手順の入力が上限を超えたときも理由に出ます。`retry` ではまとめる手順も試しますが、会話の待ち時間と認証の停止はそのままです。
- **オフにすると**、学びを待っていた古い会話の本文も片づけます。すでに送った 1 回分は結果を確かめてから片づけます。学んだ考えは残ります。人格や控えを読めないときも、学びはオフにできます。片づけに失敗したときは、次の保存や Worker の起動時などにやり直します。`memnive persona off` で人格の指定を外しても、学びの設定は変わりません。

オフにする前の確認で状態が分からないときは、`state` に `unknown` と出ます。オフにしたあとは `off` です。どちらも、内省を待つ件数を読めないときは、JSON の `pendingTraces` が `null` になります。

**人格の記憶の扱い**

- **保存先**: 人格の会話、覚え書き、背景は、DB の中でそれぞれ別の、人格専用の Scope に入ります。人格の状態は `~/.memnive/personas/<人格>/persona.db` にあります。
- **予約の名前**: 人格専用の Scope の名前は、`psynive-` に 32 桁の英数字（小文字の 16 進）が続く形です。この形の名前の Scope は、作業用の Scope の管理、自動保存、知識の生成、埋め込み、エクスポート、インポート、マシン間での DB や記憶の一括転送の対象になりません。この形の名前での Scope の作成と改名は拒否します。`psynive-core` のような名前は、作業の Scope に使えます。
- **復元と遠隔**: ローカルの一体バックアップは人格ごと復元できます。旧形式の復元と `memnive remote` の一部の操作には制限があります。[DB 全体のバックアップと復元](#db-全体のバックアップと復元)と[`memnive remote` で人格と話す](#memnive-remote-で人格と話す)を参照してください。
- **古い会話の本文**: 人格の側には、ディレクトリや会話をまたいで新しい 20 組（発言と応答）と、考えや価値観の証拠になっている組を残します。学びがオンなら、内省を待つ組も残します。待つ組がある間は、学びの済んだ新しい 20 組も残します。ほかの組の本文は、人格の Scope から自動で消えます。作業の Scope に自動保存した会話は消えません。作業の Scope がないディレクトリで話した会話は、ほかに控えがないので、本文が消えると読み返せません。
- **検索と忘却**: `memory_read` の `session` に、選んだ人格の覚え書き（読取り・書込み）、背景（読取りのみ）、会話の Scope が出ます。会話は、その Scope を名指ししたときだけ検索でき、ふだんの検索には出ません。覚え書きと会話は、`memory_forget` で確認してから消せます。`memory_forget` を呼んだターンは、人格の記憶にも保存しません。
- **人格の会話を忘れる**: 「先週の旅行の話を忘れて」のように頼むと、AI が人格の会話から探して候補を出せます。人格が働くどのディレクトリでも、別のディレクトリで話したことまで選べます。確実に探し、消す前に候補を確かめたいときは、`memnive-forget` のスキルで頼んでください。ふつうの会話で頼んだときは、AI が人格の会話まで探さないことや、候補を見せずに消すことがあります。発言か応答を選ぶと、人格はそのターンの両方を忘れます。両方の抜粋と、消える考えなどの件数は、確認の前に分かります。作業のログにある同じ会話と、覚え書きは残ります。
- **作業のログから会話を忘れる**: 作業のログから発言か応答を選ぶと、作業の Scope では選んだ原文だけが消えます。保存先の人格は、そのターンの発言と応答の両方を忘れます。人格を切り替えたり外したりしても同じです。消える考え、考えや価値観と証拠の結び付き、痕跡の件数は、確認の前にプレビューで分かります。人格の保存待ちの控えがなくても、忘れたターンはあとから人格に届けません。覚え書きは残ります。
- **忘却の中断**: 受け付けた忘却が途中で止まったときは、実行結果で作業の Scope と人格のどちらの処理が残っているかを知らせます。Worker は起動時やその人格を使う前に残りを自動で処理します。人格の会話から選んだ忘却は、途中で止まるとエラーで終わりますが、残りは同じように自動で処理します。
- **中断したターン**: 応答が来ないまま終わったターンは、保存しません。待機中の発言は 24 時間で消えます。
- **保存の失敗**: 発言と応答がそろった組は、保存できるまで残します。Worker の起動時、人格とのターンが終わったとき、その人格の Scope を使う前や学びを始める前に再試行します。保存や忘却の後片付けが終わるまで、その人格の Scope は検索や保存に使えません。失敗は Worker のログ（`~/.memnive/logs/worker.v1.jsonl`）に `PERSONA_DELIVERY_FAILED` として残ります。

**いまの制限**

- HTTP で人格を使うには、起動時の指定に加え、[クライアントからの文脈取得とターン保存](#http-で人格と話す)が必要です。
- Gemini CLI は実機では確かめていません。追加文脈に含まれる `<` と `>` は、Gemini CLI が `&lt;` と `&gt;` に置き換えます。自動保存と共通の制限は、[Gemini CLI での違いと制限](#gemini-cli-での違いと制限) を参照してください。
- Codex では、利用者が直接話している会話でだけ働きます。サブエージェントの会話、ほかのエージェントから委任された会話、直接の会話だと確かめられない会話には、人格の文脈を渡さず、人格の記憶にも保存しません。これらの会話からも、MCP の `memory_read` では人格の Scope を読めます（Claude Code のサブエージェントも同じです）。
- 旧版の Hook を使っている場合は、[連携を書き直して](#agent-連携の書き直し)から忘却を行ってください。
- Antigravity CLI には、Claude Code と同じ量の追加文脈を渡します。約 8,700 文字までは AI に届くことを確かめました。上限の 10,000 文字ちょうどでは確かめていません。
- Codex の `config.toml` では、Memnive の MCP サーバー（`mcp_servers.memnive`）に自分で `env` を足せません。Memnive が同じ欄で Codex からの接続を見分けるためです。
- `memnive remote` でつないでいる端末では、接続やディレクトリで指定したサーバー上の人格か、サーバーの既定の人格と話せます。`--no-persona` で無効にできます。手元の人格は止まります。会話の途中で接続先を変えると、そのターンが保存されないことがあります。[`memnive remote` で人格と話す](#memnive-remote-で人格と話す) を参照してください。
- ホームの既定を使う連携では、`memnive persona use` と `memnive persona off` は次の発言から効きます。すでに始まっているターンは、始めたときの人格の記憶に保存します。
- 同じターンで応答が続くと、人格への保存や端末からの配送が始まるまでは、後から届いた有効な応答に差し替えます。空の応答などで前の応答が消えることはありません。保存や配送が始まると応答は変わりません。
- Antigravity CLI では途中の応答で `Stop` が届くことがあるため、人格への保存や端末からの配送を応答から 60 秒待ちます。同じターンの `PreInvocation` が再び届くと、そこから 60 秒待ちます。同じ会話で次のターンが始まれば、その時点で待ち時間を切り上げます。
- 背景は、選んで消せません。
- 人格の会話から選べるのは、本文が残っている会話だけです。本文が消えた会話は、作業のログに原文が残っていれば、そちらから忘れられます。どちらにもない会話は選べず、その会話を読んで生まれた考えが残ることがあります。考えの証拠になった発言は本文が残るので、考えを消したいときは、もとになった発言を探して選んでください。
- `memnive remote` で端末から届いた原文の保存直後にサーバーが止まっても、再起動時に配送の記録と人格のターンとの対応を補います。端末が送り直す前にその原文を忘れても、送り直しで会話が戻ることはありません。
- 手元の自動保存（サーバー自身の自動保存を含みます）で原文の保存直後に Worker が止まっても、忘れる前に、原文と人格のターンとの対応を補います。保存の再試行で、忘れた会話が戻ることもありません。保存のあとで自動保存の許可を取り消した場合も、対応は残ります。
- 保存待ちの控えが壊れていた場合は、対応を補えません。そのときは、人格の会話からも選んで忘れてください。
- エージェントが同じ発言を 2 回渡しても、片方を忘れたあとで、もう片方が保存されることはありません。手元の自動保存がこれを覚えているのは、そのターンを最後に保存してから 24 時間ほどです。それを過ぎてから残りの片方を保存する場合（Worker を 1 日以上止めていたときなど）は、忘れた発言が保存されることがあります。
- 元の人格が見つからない場合は、プレビューで知らせます。確認すると作業の原文だけを消します。権限不足や DB の破損などで人格を開けない場合は、プレビューを中止し、作業の原文を残します。
- 同じ人格と話し続けると、学び始める時刻も後ろにずれます。応答が届くまでに待ち時間を超えると、ほかの会話を先に学ぶことがあります。
- サーバーにつないでいる端末では、人格の作成・分岐・点検、ホームの既定の選択と解除、CLI・Dashboard からの学びの方向の変更、学び・背景の埋め込み・`work-boundary` の設定はできません。サーバーで操作してください。
- v0.1.1 へ戻すと人格専用の Scope を区別できません。人格の指定を外しても原文は残ります。[ロールバックと中断からの復旧](#ロールバックと中断からの復旧)を参照してください。

### Scope（記憶グループ）の使い分け

作業の Scope には **知識用** と **原文用** があります。原文用は、知識用の Scope と組になった Scope です。

- **知識用**: エージェントが明示的に覚えた内容が入ります。`memnive install` が作る `global` は、全体で共有するための知識用の Scope です。
- **原文用**: 自動保存や履歴取込みの原文が入ります。`memnive init` か履歴の取込みが、知識用の Scope との組として作ります。既存の知識用の Scope に、`memnive admin scope create --log-of <知識用>` で作ることもできます。1 つの知識用に付く原文用は 1 つまでです。自動保存先に選べるのは原文用だけで、`memory_write remember` で作業の記憶を残す先は知識用です。
- **組の扱い**: 知識用の Scope を改名すると、原文用の名前も合わせて変わります（末尾の ID はそのまま）。知識用の Scope を削除すると、原文用も一緒に消えます。原文用だけを消すこともできます（CLI の `memnive admin scope delete` で、原文用の名前か ID を指定します。Dashboard からは消せません）。
- **生成の許可**: 生成（知識抽出）は、知識用でも原文用でも許可できます。`init` が作る原文用は Off で始まります。
- **パスと別名**: `init` で取得したプロジェクトパスは端末ごとの `paths` に、Git の remote は別名に登録されます。`memnive admin scope create`・`memnive admin scope update` の `--paths` にはパスを JSON 配列で渡します。更新時は接続中の端末のパスだけを置き換え、`[]` を渡すとその端末のパスをすべて外します。
- **横断検索**: 1 つのディレクトリから複数の Scope を横断して検索できます（例: プロジェクト専用 Scope + `global` を読む）。
- **保存と忘却の対象**: 作業の記憶では、**`remember` による保存**は書込み許可済みの知識用 Scope（省略時は既定の保存先）、**忘却**は書込先と `captureScope` の両方が対象です（Scope 名を省くと指定参照を含む Scope を探索）。人格の覚え書きは `writeScopes` に含まれ、人格会話は `personaConversation` として忘却できます。`Capture scope` のうち人格会話と注記された行の Scope は、検索時に `scopes` で名指ししてください。
- **確認と指定**: 現在のセッション権限はエージェントから `memory_read`（`action: "session"`）で確認できます。CLI の Scope 引数（位置引数と `--scope`）には名前または ID を指定できます。

```sh
memnive admin scope ls
memnive admin scope show global

# 知識用の Scope を作る
memnive admin scope create --name archive

# 知識用の Scope と組になる原文用の Scope を作る（名前は自動で付く）
memnive admin scope create --log-of archive
```

`memnive admin scope ls` の `LOG OF` の列には、原文用の Scope に、組の知識用の名前が出ます。`CAPTURE` 列には原文用だけ `yes` または `no` が出ます。

---

## Dashboard を使う

GUI で記憶の閲覧・検索・知識グラフの確認・モデル設定・バックアップを行えます。

```sh
memnive dashboard             # Desktop アプリを起動
memnive dashboard --http      # ローカル HTTP サーバーを起動し、表示された URL をブラウザで開く
```

HTTP の起動 URL は使い切りです。開くとリダイレクト先の URL の末尾（`#k=…`）から CSRF 秘密値を受け取り、アドレスバーから取り除きます。秘密値はタブごとの `sessionStorage` に保存され、同じタブで再読み込みできます。保存が制限されている場合は再読み込みで失われます。別のタブやブラウザで開くときや、タブを閉じた後は、`memnive dashboard --http` を起動し直してください。

復元・Scope 削除・全記録削除・人格削除・知識削除などの保護書込みの実行中に Ctrl-C や SIGTERM を送ると、完了まで待機してから終了します（もう一度 Ctrl-C を押すと強制終了します）。Desktop アプリでも実行中にウィンドウを閉じると、タイトルに待機中であることを表示し、書込みの完了後に閉じます。HTTP 版では、タブを閉じたり再読み込みしても、受理済みの保護書込みは最後まで完了します（`admin.history.import` は中断可能で、切断時は一部だけ取り込まれた状態になり得ます）。

Desktop アプリは、`memnive install` が作ったアプリ一覧のショートカット（macOS の Spotlight や Launchpad、Windows のスタートメニューなど）からも開けます。

サイドバーの **Scope** 選択欄は全画面で共通です。**Persona**・**Settings**・**Backups** の内容には絞り込みが適用されません。**All scopes** で全体を表示し、Scope を選ぶと、その Scope の記録や処理状況を確認できます。原文用の Scope がある場合は **Knowledge** と **Log** を切り替えられます。接続表示の横にある **Refresh** で、Worker への接続を再確認し、現在の画面を再読み込みします。狭い画面では Scope の選択欄が上部、画面のタブが下部に移ります。

| 画面         | できること                                                                                                                                                                                                                                                                                    |
| ------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Overview** | DB の容量とパス、会話の自動保存、Vector、AI の診断結果を確認します。**Work** で処理を種類や状態で絞り込み、行を選ぶと警告を読めます。このマシンをサーバーにする操作とやめる操作、サーバーでの端末の追加と取り消し、端末でのサーバーへの登録と解除、オフラインとオンラインの切り替えも行います |
| **Sessions** | 会話ごとに Memory をまとめ、最後の発言が新しい順に一覧します。会話を選ぶと最後のやり取りから表示し、さかのぼって読めます。会話に属さない Memory は **Records** で確認します                                                                                                                   |
| **Records**  | 語句・種類・期間を指定して記録を新しい順に一覧し、選んだ記録の本文や根拠を確認します                                                                                                                                                                                                          |
| **Graph**    | 知識グラフに検索結果の順位を表示します。結果から詳細を開き、前後の結果へ移れます。スライダーで過去時点の関係もたどれます（検索は常に最新データで実行されます）                                                                                                                                |
| **Usage**    | 7・30・90 日の期間を選び、入力・出力トークン数と呼び出し回数、日別のグラフ、ステージ・モデル別の内訳を確認します                                                                                                                                                                              |
| **Scope**    | Scope の一覧から対象を選び、Knowledge・Log ごとの送信許可、知識の作り直し、Entity の再比較、JSONL の書き出し、履歴の取込み、データや Scope の削除を行います。**All records** は下見と名前または ID の入力が必要です                                                                           |
| **Persona**  | 人格の Seed・記憶・考え・根拠・変化の履歴と、応答に入る文脈を確認します。学び・背景の埋め込み・**Work boundary** の切替え、**Learning direction** の変更、**Usage** の確認ができます。**Use** では既定とディレクトリごとの人格を選びます                                                      |
| **Settings** | Vector（Embedding）と AI（生成）の Provider を設定します                                                                                                                                                                                                                                      |
| **Backups**  | ローカルでは DB とすべての人格を一緒に保存し、復元前に人格や許可の変更を確認できます                                                                                                                                                                                                          |

Memory の本文は Markdown として整形して表示します（**Sessions** の会話、**Records** と **Graph** の詳細、**Persona** の会話・覚え書き・背景）。本文の中のリンクと画像は文字として表示し、開きません。本文が 100,000 UTF-16 コード単位を超える場合や、表の推定セル数が 20,000 を超える場合は、整形せずにそのまま表示します。

**Scope** では手元のパスに続いてほかの端末のパスを端末名ごとに表示します。記録の詳細でも、端末情報がある場合は **Device** で確認できます。

**Usage** で **All scopes** を選ぶと、Scope の生成とローカルの人格の学びを合計します。学びをオフにした人格の過去の使用量も含みます。**Group by → Source** で Scope 別・人格別に確認できます。Scope を 1 つ選んだときはその Scope だけ、サーバーにオンラインで接続している端末では Scope の分だけを表示します。

Scope と人格の両方に使用量があると、**Show** で **All**・**Scopes**・**Personas** を切り替えられます。作成途中の人格は対象外です。使用量を読み取れない人格があると、警告を表示し、その分を集計から除きます。人格の使用量は学びの生成モデルの分で、背景の Embedding は含みません。

CLI では `memnive admin usage --persona mira` のように人格 ID を指定します。Scope の使用量は `memnive admin usage --scope project` で確認できます。`--scope` と `--persona` は併用できません。オンラインの端末から人格の使用量は取得できないので、サーバーで実行してください。どちらも `--from`・`--to` で期間を指定でき、`--json` で JSON を出力できます。

---

## AI モデル・Embedding の設定

Scope で生成を許可すると、その Scope に保存した Memory から **Topic・Claim・Entity が自動抽出**されます。Embedding を許可すると **意味の近さによる検索（セマンティック検索）** が使えます。それぞれ対応する Provider を登録して選択してください。

- 対応する生成モデル: `gpt-6-luna`、`claude-haiku-5-5`
- 対応する Embedding: HTTP エンドポイント URL を指定する HTTP Provider

> [!NOTE]
> Entity の同一性判断を進めるには、生成と Embedding の両方を選択し、対象 Scope で両方の送信を許可する必要があります。公開済み Entity の Vector 処理が終わるまでは Dashboard の **Overview → Work** に `VECTORS_PENDING` が表示されます。また、生成を許可した Scope で Embedding の設定または許可が不足していると、処理待ちの有無にかかわらず `EMBEDDING_REQUIRED` が表示されます。

### Dashboard から設定する

1. **Settings** の **Vector** で **Add Vector Provider** を開き、Embedding Provider の設定を入力します。
   - HTTP の URL・モデル ID と、必要なら API キーを指定します。次元数は **Apply** のときに接続して取得します。入力文字数上限と、検索と Entity の比較候補それぞれの類似度の下限は **Details** にあります。
2. **AI**（生成）で使うモデルの設定を行の右端のボタンで開き、API キーを入力します。環境変数のキーを使う場合、この手順は不要です。
3. **Vector** と **AI** の表で使う Provider の行を選び、**Apply** を押して確認すると、1〜3 がまとめて反映されます。
4. **Scope** 画面で対象を選び、**Knowledge** または **Log** の列で **Vector** と、必要に応じて **AI** を許可します。

登録した Provider の設定と API キーは、行の右端のボタンで開いて変更します。選択中の行は、行を押しても開きます。入力した内容と表の選択は **Apply** を押すまで反映されず、**Settings** を離れると消えます。**Test** で、反映する前の設定のまま接続を確かめられます。Vector の Provider は同じ画面で削除できます。削除だけは **Apply** を待たず、確認のあとすぐに行います。

使用中の Vector の URL・モデル ID・入力文字数上限を変えると、保存済みの Vector を削除し、新しい設定で作り直します。**Apply** の確認にその旨が出ます。

選択中の Vector Provider の失敗を全 Scope で再試行するには、`memnive admin work retry --kind vector --selected` を実行します。対象を ID で指定する場合は `--selected` の代わりに `--target-id ID` を使います（ID は `admin work status` 出力末尾の `Vector target ID:` で確認できます。未許可の Scope は `off` と表示されます）。

**Persona** 画面は、見出しの横で **Personas** と **Use** を切り替えます。**Use** の表では、**Default** の行で既定の人格を、その下の行で[ディレクトリごとの人格](#ディレクトリごとに人格を固定する)を選びます。行の人格か **Off** を選ぶとその場で保存します。新しいディレクトリは、パスと人格を入れて追加のボタンを押すと保存します。開けない人格は ID と **Unavailable** で表示します。人格の作成は CLI で行います。

**Personas** では、左の一覧から別の人格を開いても、使う人格は変わりません。既定の人格には **Default** の印が付きます。サイドバーの Scope の選択はこの画面には効きません。

`memnive remote` でつないでいる端末では **Use** の表だけを表示します。**Default** の行はサーバーの既定を表示するだけです。ディレクトリの行では、端末の指定を追加・変更・削除できます。人格の中身はサーバーで確認してください。

- **Memories** と **Beliefs** で長い本文の続きを見るには、**Load more text** を押します。応答には、人格の文脈を渡せたときは **Persona**、渡せなかったときは **Host** と表示します。
- **Beliefs** の **Direct support** と **Direct counter** は、その考えを直接支持する発言と反証する発言の件数です。考えを開くと、まとめの元になった考えの分も含めて、根拠を 20 件ずつ読めます。続きは **Load more** で読みます。
- **Beliefs** の **Learning direction** で[学びの方向](#学びの方向を変える)を確認・変更できます。**Work boundary** は[技術作業での人格の影響](#技術作業では人格の影響を言い回しに限る)を言い回しに限るスイッチです。
- **Usage** タブには、開いている人格の記録全期間の使用量をステージ・モデル別に表示します（`admin.persona.usage.show`）。
- **Inspector** で問いを入力して **Run** を押すと、問いの秘密情報をマスクし、新しい会話の最初の発言としてエージェントに渡す文章と内訳を表示します。
- **Vector** で背景の埋め込みを、**Learning (use AI)** で学びを切り替えます。確認画面には、Vector なら送り先・モデル・背景の件数が、Learning ならモデルと学び待ちの件数が出ます。確認するとすぐに反映されます。**Unavailable** の人格では、どちらもオフにすることだけができます。

### CLI から設定する

端末で `memnive provider add` を実行すると種類を選んで登録できます。登録後は選択のプレビューを確認し、その場で接続をテストできます。既定の No を選ぶと登録だけで終わります。

引数で登録と選択を分けて行う例です。

```sh
# 1. Provider を登録
memnive provider add --generation --provider-id generation --model gpt-6-luna --yes
memnive provider add --vector --provider-id embedding \
  --endpoint http://127.0.0.1:8000/v1/embeddings \
  --model-id bge-m3 --dimensions 1024 --max-chars 1500 \
  --min-similarity 0.73 --entity-min-similarity 0.85 --yes

# 2. 使用する Provider を選択
memnive provider select --generation generation --vector embedding

# 3. 対象の知識用 Scope で送信を許可
memnive admin scope update <scope-name> --allow-generation true --allow-embedding true
```

ローカルの `bge-m3` には、`dimensions = 1024`、`maxChars = 1500`、検索の下限 `minSimilarity = 0.73`、Entity の比較候補の下限 `entityMinSimilarity = 0.85` をお勧めします。

#### 既存の Vector を入力文字数上限 1500 で作り直す

1. `memnive provider ls` で使用中の Embedding Provider の ID を確認します。
2. `memnive provider update embedding --max-chars 1500 --dry-run` で変更内容を確認します。`embedding` は対象の ID に置き換えます。
3. `--dry-run` を外して実行し、変更を確定します。省略した設定は維持されます。使用中の Vector の保存対象が変わると、Worker は全 Scope で古い Vector を削除し、Embedding を許可した Scope で順次作り直します。

#### API キーの扱い

`memnive provider ls` の KEY 欄には、保存済み（`saved`）、環境変数から利用可能（`available`）、環境変数が見つからない（`missing`）、キーの設定なし（`none`）のいずれかが表示されます。

`provider add` と `provider update` でキーを保存できます。次の例では登録済みの `generation` を変更します。

```sh
memnive provider update generation --api-key-prompt
memnive provider update generation --api-key-stdin --yes < key.txt
memnive provider update generation --remove-api-key
```

保存したキーを先に使い、削除すると環境変数に戻ります。

生成モデルの提供元や Embedding の接続先（スキーム・ホスト・ポート）を変える場合、保存済みキーがあれば、変更と同時に新しいキーを指定するか、`--remove-api-key` で削除してください。Dashboard では API キー欄に新しいキーを入力するか、欄を空にします。接続テストでも古いキーは引き継ぎません。

接続先を変えると、以前の環境変数の指定も引き継ぎません。生成モデルは新しい提供元の既定値を使い、Embedding は指定なしになります。別の変数を使う場合は `--credential-env` で指定してください。環境変数は次の順に探します。

1. Worker を起動したプログラムから受け継いだ環境変数
2. OS に設定した環境変数。Claude アプリや Finder から開いた Dashboard のように、キーを持たないプログラムが Worker を起動したときに使います
   - **macOS・Linux**: ログインシェルの設定（`~/.zshrc`、`~/.bashrc` など）で `export` した値。zsh・bash・fish・ksh・sh・dash に対応します
   - **Windows**: ユーザー環境変数、システム環境変数の順に読みます。PowerShell のプロファイルに書いた `$env:` の値は読みません

- 保存したキーは `~/.memnive/providers.v1.json` に平文で書きます。このファイルは本人だけが読める権限にします。キーの値は Dashboard・CLI・ログに表示せず、バックアップにも入れません。
- Dashboard で API キーの欄を空にして反映すると、保存したキーを消し、環境変数に戻ります。
- 既定の環境変数名は `gpt-6-luna` が `OPENAI_API_KEY`、`claude-haiku-5-5` が `ANTHROPIC_API_KEY` です。
- 別の変数名を使いたい場合や Embedding に API キーが必要な場合は、`--credential-env <変数名>` を付けて登録します。
- ログインシェルの設定は、キーが見つからないときに Worker が裏でシェルを起動して読みます。読むのは Worker の起動ごとに 1 回までです。30 秒以内に読み終わらないときは、キーがないものとして扱います。
- 環境変数を設定・変更したあと、**Worker へ反映させるにはその環境で `memnive worker restart` を実行**します。
- 登録時に Worker がキーの環境変数を読めるか確認します。読めない場合も登録は成功し、`--json` では `issues` に警告が入ります。鍵を使わない HTTP Embedding ではこの確認を省きます。
- `memnive provider test <provider-id>` は、保存したキーがなければ CLI 側の環境変数を使って接続を試します。

### Worker の動作設定を調整する

バックグラウンド抽出の待ち時間や並列度、人格の文脈の再送間隔、検索キャッシュは `memnive config ls` で一覧表示できます。子コマンドでは各設定の確認・変更もできます。

```sh
memnive config ls                             # 公開設定の一覧を表示
memnive config get waitHours                    # 特定の項目を取得
memnive config set waitHours 2 --dry-run        # 変更内容を事前確認（--dry-run を外すと確認後に適用）
memnive config reset                            # 公開設定を既定値に戻す
```

| 設定キー                     | 既定値 | 説明                                                                                                                                                                                                                           |
| ---------------------------- | ------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `waitHours`                  | `1`    | 作業の抽出は会話の最後の未処理 Memory の保存から、人格の学びはその人格との最後の発言か応答から待つ時間（時間単位の非負整数）。`0` なら待ちません                                                                               |
| `generationConcurrency`      | `4`    | 作業の抽出と人格の学びを合わせて Worker が同時に進める生成呼び出し数（`1`〜`8`）。料金はモデルや実際の利用量に応じて変わります。Provider のレート制限（HTTP 429）に当たる場合は `2` などに下げてください（再起動不要で即反映） |
| `personaFullContextInterval` | `0`    | 人格の文脈全体を送り直す間隔（ターン数、`0`〜`4294967295`）。未設定または `0` は定期再送なし、`1` は毎回です。                                                                                                                 |
| `queryVectorCache`           | `true` | 同じ検索語の Vector をメモリ上で使い回すか（`true` / `false`）。キャッシュだけ消したい場合は `memnive worker clear-cache` を実行します（保存済み記録と Vector は保持）                                                         |

ホームの既定の人格は `config.json` の `personaId` に、ディレクトリの指定は `personaDirectories` に記録します。`MEMNIVE_PERSONA` を解除して `memnive persona status` で確認し、`use`・`off` で変更します。`memnive install` の選択画面と Dashboard の **Persona** 画面からも変えられます。人格ごとの学びの設定は `personaLearning` に記録します。たとえば `{"mira": true}` なら mira の学びはオンで、記載のない人格はオフです。確認と変更には `memnive persona learning` または Dashboard の **Persona** を使います。背景の埋め込みの設定は、同じ形で `personaEmbedding` に記録します。確認と変更には `memnive persona embedding` または Dashboard の **Persona** を使います。技術作業で人格の影響を言い回しに限る設定は `"personaWorkBoundary": {"mira": true}` の形で記録します。指定のない人格はオフで、全件を解除すると項目自体を省きます。`memnive config reset` でも、これらの人格の設定は残ります。

### 送信される内容

管理コマンドで Scope を作ると送信許可は既定 Off です。`init` で作成する場合は選択中の Provider に応じて許可を設定します。作業では許可した Scope のデータだけを送ります。人格の学びと背景の埋め込みは、それぞれ人格ごとに許可します。

| 許可項目       | 外部 Provider に送信される内容                                                                                                                 |
| -------------- | ---------------------------------------------------------------------------------------------------------------------------------------------- |
| **人格の学び** | オンにした人格との会話と考え。内省とまとめる手順の指示文・出力スキーマを含みます。                                                             |
| **人格の背景** | オンにした人格の背景の本文と、意味検索で埋め込みが必要になった発言や点検の問い。会話の履歴と覚え書きは送りません。                             |
| **AI**         | 許可した Scope の Memory、知識の構築・判断に必要な Claim・Entity など（指示文・出力スキーマを含む）                                            |
| **Vector**     | 許可した Scope の Memory・Claim、Entity の名前や説明。検索範囲に Embedding 許可済みの Scope が含まれる場合、意味検索のための検索語も送信します |

Provider の接続テストでは、記憶データではなく固定の診断入力だけを送信します。

### オフにしたときの挙動

- Scope の許可を Off にすると、それ以降の新しい送信を停止します。すでに開始済みの呼び出しは完了まで進み、送信済みデータの取り消しはできません。
- 全体で止めるには Dashboard の **Settings** の **Vector**・**AI** で **Off** を選ぶか、CLI で `memnive provider select --generation none`（または `--vector none`）を実行します。
- Embedding の URL・モデル ID・次元数・入力文字数上限から決まる Vector の対象が同じなら、Provider ID を切り替えても保存済みの Vector を使います。

---

## 過去の会話履歴を取り込む

Memnive 導入前に行っていた Codex・Claude Code・Antigravity CLI（`agy`）の会話ログを、あとから原文用の Scope に取り込めます。再実行しても重複する会話は自動的にスキップされます。

### Dashboard から取り込む

1. **Scope** 画面で取り込み先の Scope を選びます。
2. **Log** 列の **Import history** を押すと、会話履歴の走査が始まります。
3. 必要に応じて Agent で絞り込み、取り込みたいディレクトリにチェックを入れます。
4. 保存先とセッション数を確認して **Import … sessions** を押します。完了すると、保存件数や重複件数が Scope ごとに表示されます。

### CLI から取り込む

現在のディレクトリと、その設定を受け継ぐ配下の履歴を確認・取込みする例です。

```sh
memnive history import --directory .
```

Codex と Claude Code の走査は履歴ファイルの先頭だけを読み、セッション開始時のフォルダでまとめます。取込みでは、保存先を割り当てたフォルダの履歴だけを最後まで読みます。

作業ディレクトリごとに、Agent 別のセッション数・開始日の範囲・候補 Scope（候補がない行は `Skip`）が表示されます。

1. **`Use suggested destinations?`**: `Yes` を選ぶと候補のある行をまとめて割り当て、候補のない行は飛ばします（Enter で `Review`）。
2. **`Review`**（保存先を変えたいとき、または候補が 0 件のとき）: 行ごとに既存の Scope・新規 Scope・`Skip` を選択します。複数 Agent がある行では Agent も選べます。新規 Scope を作ると最新設定で再走査されます（その後で取込みを中断しても作成した Scope は残ります）。
3. **最終確認**: 保存先 Scope ごとの選択セッション数と、Embedding が許可された原文用の Scope では選択中の Provider へ送信される旨が表示されます。`Import the selected history?` で確定します（Enter のみでは取り込みません）。途中で設定が変わって止まった場合は走査からやり直してください。

#### 絞り込みオプションと取込み元の仕様

`memnive history scan` と `import` では次のオプションが使えます。

| オプション                        | 説明                                                                                                  |
| --------------------------------- | ----------------------------------------------------------------------------------------------------- |
| `--sources codex,claude-code,agy` | 対象の Agent を絞り込みます（省略時は 3 つすべて）                                                    |
| `--directory <DIR>`               | 作業ディレクトリとその継承配下に絞ります（省略時は全ディレクトリ）                                    |
| `--codex-root <DIR>`              | Codex の履歴場所を変更します（既定: `$CODEX_HOME/sessions` または `~/.codex/sessions`）               |
| `--claude-code-root <DIR>`        | Claude Code の履歴場所を変更します（既定: `$CLAUDE_CONFIG_DIR/projects` または `~/.claude/projects`） |
| `--agy-root <DIR>`                | Antigravity CLI の履歴場所を変更します（既定: `~/.gemini/antigravity-cli`）                           |

各 Agent の読み込み仕様の補足:

- **Codex**: Codex が圧縮した会話記録（`.jsonl.zst`）も読み込みます。サブエージェントの会話と、Claude Code の Codex プラグインに委任した会話は、`CHILD_TASK` として取り込みません。
- **Claude Code**: プロジェクト別フォルダ直下のセッションだけを読み、起動ディレクトリで保存先候補を決めます（途中で作業ディレクトリを変えても行は同じです）。最初の `cwd` が絶対パスかつフォルダ名と一致する場合に採用し、特定できないセッションは `LAUNCH_DIRECTORY_UNKNOWN` として除外します。
- **Antigravity CLI（`agy`）**: 各会話の `transcript_full.jsonl` から利用者の発言と最終応答を読み込みます。最後のターンは利用者が会話を続けると取込み対象になります。`SOURCE_BUSY` が出た場合は agy の書き込み終了後に再実行してください。書き直された発言が既存記録と競合した場合は先に保存された版が残ります。

#### スクリプトで自動取込みする場合

```sh
# 1. 走査結果（version: 3）を JSON で取得
memnive history scan --directory . --json

# 2. rows[].groups[].key -> Scope ID（またはスキップする null）の対応表を渡して実行
memnive history import --directory . --mappings '{"<group-key>":"<scope-id>"}' --yes
```

`null` または未指定のグループは取り込まれません。

### `memnive init` との関係

- `memnive init` は履歴を取り込みません。適用後に、Dashboard が案内され、Codex・Claude Code・Antigravity CLI のいずれかが連携済みなら `memnive history import --directory .` も表示されます（`--json` の場合は結果の `nextSteps` に入ります）。
- `init`、Hook の追加、原文用 Scope の On への切替えで自動保存が初めて始まった時刻を、ディレクトリと Agent の組ごとに記録します。以降に開始したセッションは一覧から、以降に終了したターンは取込みから除外します（`AFTER_CAPTURE_START`）。一度 On にした後は、Off の期間の会話も取り込めません。

> [!WARNING]
> **忘却（`memory_forget`）と過去履歴の再取込みについて**
> `memory_forget` または Psynive の `forget_search`・`forget` を呼んだターンは取り込みません。忘却中でもこれらを呼ばなかったターンは取込み対象です。`memory_forget` で削除しても元エージェント側の会話ログファイル自体は消えません。同じディレクトリを再取込みすると、過去に忘却した発言が再び保存されることがあります。戻したくない場合は、その作業ディレクトリを取込み対象から外すか、元の履歴ファイルを削除してください。

---

## CLI から直接操作する

全コマンドの引数は `memnive help <コマンド>` で確認できます。また `--home <絶対パス>` は全コマンド共通で指定可能です（省略時は `HOME`、Windows は `USERPROFILE`）。

シェル補完スクリプトは次のコマンドで生成できます。

```sh
memnive completion bash
memnive completion zsh
memnive completion fish
```

### 記憶の保存・検索・取得（`memnive tool`）

`memnive tool list` でその接続の tool と入出力のスキーマを確認し、`memnive tool call <tool_name> [--json <JSON>]` で 1 回実行します。`--json` には tool の引数を渡します。省略すると標準入力から JSON を 1 つ読みます（上限 8 MiB）。本文はプロセス一覧への露出と OS の引数長制限を避けるため、標準入力で渡してください。Worker に送る JSON-RPC も 8 MiB が上限です。使えるのは `memory_read`・`memory_write`・`memory_forget` と、人格が有効な場合の `memory_persona_context` です。文脈取得だけは `action` を省きます。

```sh
memnive tool list
printf '%s\n' '{"action":"session"}' | memnive tool call memory_read
printf '%s\n' '{"action":"remember","content":"引き継ぎの確認を金曜に行う"}' | memnive tool call memory_write
memnive tool call memory_read --json '{"action":"search","query":"引き継ぎ"}'
# ref は保存時の structuredContent.ref に置き換えます
memnive tool call memory_read --json '{"action":"get","ref":"m_0123456789abcdef0123456789abcdef"}'
```

`memory_read` では、正確な語句や時刻で探す `find`、発言の前後を読む `context`、直近の会話を振り返る `recent`、明示的に覚えた内容を確認する `remembered`、関連記録をたどる `related`、根拠を読む `sources` も使えます。[検索条件と結果の読み方](mcp-interface-and-search.md#読取りmemory_read)を参照してください。

`search`・`find` で知識の種類だけを指定して結果が 0 件のとき、選択した読取り Scope にその種類の知識が 1 件もなければ、`text` に対象の種類と知識生成についての診断が出ます。

`search` の `preset: "current"` は `recency: "observed"`、`kinds: ["memory", "claim"]`、`includeRepresented: true` を既定にします。個別に指定した条件を優先します。時系列表示を使わない `search` では、最初の Claim より下位にある同じ Scope の Memory のうち、その Claim の最新根拠より新しいものを順位順に最大 3 件、先頭ページに抜粋します。補足と先頭の検索結果全体が `charBudget` に収まらない場合は補足を省きます。

#### 接続と権限

一覧・実行ともセットアップ済みのホームが必要です。手元の Worker が停止中なら自動で起動します。ホームは共通オプション `--home PATH` に絶対パスで指定できます（既定は `HOME`、Windows は `USERPROFILE`）。`memnive remote` で接続中は端末の Worker を経由してサーバーを使います。通信できないときに書込みを Hook のオフラインキューへ預ける機能はありません。

旧 `memnive call` の `export` と `topic.rebuild` は `memnive serve --admin` の `memory_admin` から呼びます。旧コマンドのほかの操作は廃止しました。

`--dir` や `--read-scopes` などのフラグは、引数を自由に選べるエージェント自身に対する安全境界にはなりません。権限を限定するには、ラッパー側で引数と環境変数を固定し、エージェントにはそのラッパーだけを実行させてください。

次のオプションは `list` と `call` で共通です。呼出しごとに接続するので、一覧と実行で同じ設定を指定してください。

| オプション                      | 環境変数                | 用途                                                                                 |
| ------------------------------- | ----------------------- | ------------------------------------------------------------------------------------ |
| `--dir PATH`                    | —                       | 作業権限と人格を解決するディレクトリ。省略時は現在のディレクトリ                     |
| `--persona ID` / `--no-persona` | `MEMNIVE_PERSONA`       | 人格を指定または無効化。両方のフラグは併用不可。環境変数の空文字も無効化             |
| `--read-scopes NAMES`           | `MEMNIVE_READ_SCOPES`   | 読取り先をカンマ区切りで指定                                                         |
| `--write-scopes NAMES`          | `MEMNIVE_WRITE_SCOPES`  | 読取り先に含まれる書込み先をカンマ区切りで指定                                       |
| `--default-scope NAME`          | `MEMNIVE_DEFAULT_SCOPE` | 書込み先のうち既定の 1 件。書込み先が 1 件なら省略可、複数なら必須                   |
| `--capture-scope NAME`          | `MEMNIVE_CAPTURE_SCOPE` | 作業ログの原文用 Scope。読取り先に含め、書込み先からは除外                           |
| `--source NAME`                 | —                       | `capture`・`capture_turn`・`persona_turn` で作業ログに記録する出どころ。既定は `cli` |

各項目はフラグを環境変数より優先します。作業用 Scope の 4 項目は、どれか 1 つでも指定すると（空の環境変数も含む）、ディレクトリ設定から残りを補いません。読取り・書込みはそれぞれ重複なしで最大 32 件です。すべて未指定ならディレクトリの権限を使います。Codex で初期化した範囲では Codex の有効な設定（明示的な Off を含む）を優先し、設定がなければ Memnive 側の設定を使います。Codex の設定取得に失敗した場合はエラーになります。

人格と作業用 Scope の指定を両方とも省くと、ディレクトリの指定、ホームの既定の順に人格を継承します。フラグまたは環境変数で Scope を 1 項目でも指定すると、`--persona ID` または `MEMNIVE_PERSONA=ID` で明示した人格だけを使います。たとえば `--read-scopes work` だけなら、ホームに既定の人格があっても無効です。`memnive uninit` で停止中の場所では人格を明示しても使えません。人格が有効なら [HTTP と同じ手順](#http-で人格と話す)で `memory_persona_context` と `persona_turn` を呼べます。

`--source` は ASCII の小文字・数字で始まる 1〜64 文字で、2 文字目以降には `.`・`_`・`-` も使えます。`codex`・`claude-code`・`gemini`・`agy`・`mcp-http` は予約名です。CUI はこの値を Worker に `sourceTag` として渡します。HTTP MCP の作業ログでは `mcp-http` が既定です。`remember` の出どころは JSON の `source` で別に指定します。

再送時は `--source` も固定してください。`capture` はこの値を重複判定に使うため、変えると同じ発言が別の記録として残り得ます。`persona_turn` は人格・世代・会話・ターンの組で重複を判定し、同じ本文を再送しても最初の作業ログのタグを変更しません。

同じホームで複数の CUI クライアントを使う場合は、`editor-42` と `chat-42` のように `conversationId` にクライアント別の接頭辞を付けてください。`--source` を変えても人格の会話は分かれません。

#### 標準出力と終了コード

標準出力には JSON を 1 つ返します。成功は終了コード `0`、失敗は `1` です。

- 一覧（`cui.tools-list`）は `{"ok":true,"tools":[…]}` です。各要素に `name`・`description`・`inputSchema`・`annotations` があり、`outputSchema` は任意です。
- 実行（`cui.tool-call`）は `{"ok":true,"text":"…"}` に、あれば `structuredContent` が付きます。`text` は MCP の `content[0].text` と同じです。
- 共通の失敗は `{"ok":false,"error":{"code":"INVALID_ARGUMENT","message":"Invalid JSON input.","retryable":false}}` の形です。`reason`・`details`・`requestId` が `error` に付くこともあります。未初期化は `FAILED_PRECONDITION`、Worker に到達できない場合は `WORKER_UNAVAILABLE` です。`tool list`・`tool call` と判別できた引数エラーも JSON で返します。未知のサブコマンドなど一般の用法エラーは標準エラー出力と終了コード `64` です。

### 記憶を削除する（忘却）

まず対象の `ref` を指定して下見します。

```sh
memnive tool call memory_forget --json '{"action":"preview","refs":["m_0123456789abcdef0123456789abcdef"]}'
```

`structuredContent.items` で対象と抜粋を確認してから、`structuredContent.nextCalls[0].arguments` の JSON 全体（`action: "execute"`・`refs`・`scope`・`confirmation`）をそのまま `memnive tool call memory_forget` の標準入力に渡します。

削除した Memory を根拠に持つ Claim と同じ抽出の組の Topic・Entity は削除されます。残った Claim は保持され、知識生成が有効なときだけそこから Topic・Entity が作り直されます（削除された共有根拠の Claim は、残る Memory から自動では戻りません）。作業記憶だけの確認札が Worker 再起動で失効した場合や、確認札が期限切れになった場合は `preview` からやり直してください。

---

## バックアップ・データ移行・削除

### DB 全体のバックアップと復元

ローカルで作るバックアップは、人格が 0 体でも **一体形式（v2、`local-bundle`）** が既定です。`~/.memnive/backups/` に保存します。Dashboard の **Backups** でも作成・下見・復元・削除ができます。保存に失敗した場合、DB だけのバックアップには切り替わりません。作成途中の人格が原因で一体バックアップを作れないときは、元の入力で作成を再開するか、[人格の復旧手順](#保存待ちの会話を確認して破棄する)で対象を確認してください。

```sh
memnive admin backup create
memnive admin backup ls
memnive admin backup show <backup-id>
memnive admin backup restore <backup-id> --dry-run
memnive admin backup restore <backup-id>
```

`ls` と `show` で形式と人格数を確認します。一体形式では、作業の DB、選択していない人格を含むすべての人格と会話・覚え書き、作業の記憶との対応表、保存待ちの発言と応答、既定の人格、ディレクトリごとの人格の指定、学びと背景の埋め込みの許可、`work-boundary` の設定、Scope の許可を一緒に戻します。サーバーにしかない人格を指す指定も、オフラインのまま保存・復元できます。Provider の選択や API キーは現在のものを使います。復元には作成元ホームの鍵が必要です。

> [!CAUTION]
> 復元すると、バックアップ作成後に追加した人格や会話は現在のホームからなくなり、**その後に忘却した記憶も元に戻ります**。学びや背景の埋め込みが再び有効になると、会話や背景が現在の Provider に送られることがあります。下見で、現在と復元後の人格一覧、選択、学び・背景の埋め込み・`work-boundary` が有効になる人格、送信が許可される作業用 Scope、現在の生成モデルと Vector の送信先を確認してください。

- CLI では下見の後にバックアップ ID を入力して確定します。`--confirm <backup-id>` は同じコマンド内で再度行う下見を確定します。別のコマンドで実行した `--dry-run` の内容には固定されません。
- 一体形式の復元を事前の下見に固定する自動化では、`memnive admin backup restore --input '<JSON>'` で `backupId` と `confirmedBackupId` に同じ ID を指定し、下見の `configRevision` を `expectedConfigRevision` に、`manifestDigest` を `confirmedManifestDigest` に明示します。設定の版やマニフェストが変わっていたら、改めて下見してください。
- 現在の環境を開けるときは、入れ替え前の状態を一体形式の `pre-restore` として自動保存します。前の状態に戻すには、この ID を選んで復元します。現在の DB が破損していて開けない場合は、復元結果に表示される退避先を確認してください。
- 同じホームなら、単独運用で作った一体バックアップをサーバー運用中に（またはその逆でも）復元でき、自動保存設定は再起動なしで反映されます。
- `BUNDLE_CLEANUP_PENDING` が出た場合は復元自体は完了しています。復元を繰り返さず、Worker を再起動して後片付けを完了させてください。
- 復元前の人格の文脈を使っていた接続では、もう一度文脈を取得してください。同じバックアップを復元し直しても、以前のチケットは使えません。
- バックアップはどちらの形式でも、人格との会話の原文を含むことがあります。不要になったら `memnive admin backup delete <backup-id>` で削除できます。

#### 旧形式（v1、`database`）の復元

旧形式は DB だけを戻すため、人格があるホームでは通常の復元を断ります。すべての人格を退避してから復元する場合に限り、ローカルの CLI で次を実行します。`--discard-personas` は一体形式には使えません。

```sh
memnive admin backup restore <backup-id> --discard-personas --dry-run
memnive admin backup restore <backup-id> --discard-personas
```

- 現在の環境を開けるときは、人格を退避する前に一体形式の `pre-restore` を保存します。人格 DB がすでに失われ、対応する記憶だけが残る場合など、一体で保存できない旧環境では DB の退避だけになることがあります。
- 人格のファイルは `~/.memnive/discarded-personas/` に移し、既定の人格とディレクトリごとの指定（`personaDirectories`、「人格なし」も含む）を消し、学び・埋め込みの許可と `work-boundary` の設定を解除します。復元に失敗した場合も、退避したファイルは自動で戻りません。
- 旧形式の復元では、バックアップに人格用として記録された Scope だけを削除します（旧版で予約名を使っていた作業用 Scope は誤削除せず保護します）。`PERSONA_SCOPE_CLEANUP_FAILED` が出た場合は復元は完了していますが、非公開の原文が DB に残っている可能性があります。
- 旧形式の DB 復元が保留中の場合は、再試行するか `memnive admin backup restore --abandon`（確認省略は `--yes`）で取りやめます。

#### リレーでの DB 転送との違い

一体バックアップは作成元でローカルに操作します。オンラインの端末からは一体形式の一覧表示・詳細確認・復元・削除はできません。端末からサーバーで作成するバックアップは DB 形式（v1）です。`remote offline --download` や `remote online --upload-database` で転送するのは作業 Scope とその許可だけです。人格専用の会話や覚え書きは転送されません。作業のログにも保存した会話は作業の記憶として移ります。

`psynive-<32桁の小文字16進数>` は人格の Scope の予約名です。作業用の Scope 名には使わないでください。

### Scope 単位の書き出し・取込み（JSONL）

JSONL 版 2 は、原文と一緒に保存元の端末情報とタイムゾーンを移します。版 1 のファイルは取り込めません。原文を Scope 単位で移すには、Dashboard の **Scope** 画面で対象を選び、書き出したい列の **Download export** を押すか、CLI を使います（JSONL の取込みは CLI から行います）。`mapping.json` には元の Scope ID から取込み先 Scope ID への対応を JSON で記述します。

```sh
memnive admin data export --scope archive --output memories.jsonl
memnive admin data import --file memories.jsonl --mapping mapping.json --dry-run
```

### Scope の中身・Scope 自体の削除

Scope を名前または ID で指定し、まず削除対象を確認します。**Scope の中身を消去しても、Scope 自体を削除しても、人格の記憶に保存した会話は残ります。**

| 削除対象                                 | プレビュー                                           |
| ---------------------------------------- | ---------------------------------------------------- |
| **Scope の中身だけ削除**（Scope は残す） | `memnive admin data purge --scope archive --dry-run` |
| **Scope とその記憶をすべて削除**         | `memnive admin scope delete archive --dry-run`       |

実行時は `--dry-run` を外し、現在の Scope 名を入力します。非対話環境では、どちらの操作も `--confirm archive` で確定できます。

### 知識の状態を確認して作り直す

```sh
memnive admin knowledge outdated
memnive admin knowledge sessions --scope project
memnive admin knowledge rebuild --scope project --session <ID> --dry-run
memnive admin knowledge rebuild --scope project --all --dry-run
memnive admin knowledge rejudge --scope project --dry-run
```

`outdated` は古いモデルやプロンプトで処理した会話数（100 件以上は 100+）と再比較対象の Entity 数を表示します。`sessions` に表示された ID は `--session` で最大 100 件まで繰り返し指定できます。`--all` は古いものを含む全セッションが対象です。

`rebuild` は元の記憶を残し、対象の知識を削除して再生成を依頼します。`rejudge` は Scope 内の Entity を再比較の対象に戻します。どちらも `--dry-run` を外して確認すると実行されます。非対話で実行するには `--yes` を使います。処理状況は `memnive admin work status --scope project` で確認できます。

### 知識だけを消す

Memory を残したまま、Scope の知識（Topic・Claim・Entity）だけを消せます。実行すると、その Scope の生成の許可は Off になります。

```sh
memnive admin knowledge delete --scope archive
```

確定には現在の Scope 名を入力します。非対話環境では `--confirm archive` で確定できます。生成の許可を On に戻すと、残っている Memory から知識を作り直します。Dashboard では **Scope** 画面の **Delete** にある **Delete data** で **Knowledge only** を選ぶと同じ操作になります。

**All records** は選択した Scope 内の全記録を消します。選ぶと `admin.data.purge` の下見（`dryRun: true`）が走ります。原文用の Scope では **Records** の件数を確認してください。知識用では **Not counted** と表示されます。下見に成功したら、表示された Scope 名（空白だけ、制御文字や改行を含む場合は Scope ID）を正確に入力して確定します。Scope 自体、バックアップ、人格に保存した会話は残ります。

### 原文用の Scope の古い会話を消す

原文用の Scope は、自動保存と履歴の取込みで増え続けます。`admin data purge` に `--from`・`--to` を付けると、その期間の発言だけを消せます。時刻は RFC 3339 で書き、どちらか一方だけでも指定できます。期間は `--from` を含み、`--to` を含みません。

```sh
memnive admin data purge --scope my-project-log-7k2f9q --to 2026-11-01T00:00:00+09:00 --dry-run
```

`--dry-run` は、消える発言の件数と、その中の最も古い発言・最も新しい発言の時刻を表示します。確かめたら `--dry-run` を外し、Scope 名を入力して確定します。

- 期間を付けた削除は、原文用の Scope だけに使えます。知識用の Scope の記憶をまとめたいときは、SKILL の `memnive-compact` を使います。1 会話で 1 話題をまとめ、別の話題には新しい会話を使うと、無関係な要約が同じ知識生成グループに入りません。
- 100 件ずつ消します。途中で止まったときは、同じコマンドをもう一度実行すると残りが消えます。
- 消しても DB のファイルは小さくなりません。空いた領域は、次からの保存に使われます。
- 元のエージェントの会話ファイルが残っていると、同じディレクトリの履歴を取り込み直したときに、消した会話が戻ります。戻したくないときは、そのディレクトリを取込みの対象から外すか、元の会話ファイルを消します。

---

## 更新・メンテナンス

### Memnive の更新・ロールバック・復旧

インストーラーで導入した Memnive は `memnive update` で設定・記憶を引き継いで更新できます。配布版は公開 GitHub Releases から HTTPS で取得します。

```sh
memnive update --check        # 現在の版と更新先を確認
memnive update                # 最新安定版へ更新
memnive update --local        # 記録済みのチェックアウトから再ビルド
memnive update --local .      # 現在のディレクトリからビルド
memnive update v1.2.3         # 特定の版を指定（ダウングレードは版明示時のみ可）
```

- `--dry-run` で入れ替え計画を確認、`--yes` で確認プロンプトを省略できます。
- `memnive update --local [DIR]` は `git pull` を行わず、指定したチェックアウトの現在の内容をビルドします。`DIR` を省くと現在の導入版に記録されたチェックアウトを使います。未記録なら信頼できるチェックアウトのパスを指定してください。
- ローカル導入の記録があり、最新の GitHub Release が導入済みと同じ版でも、`memnive update --check` は切替可能と表示し、`memnive update` でその配布版に切り替えられます。

#### v0.1.1 から更新するとき

- 旧版で復元できる控えが必要なら、**更新前に v0.1.1 で** `memnive admin backup create` を実行し、ID を控えてください。旧版で予約名 `psynive-<32桁の小文字16進数>` を作業用に使っている場合は、更新前に改名してください。
- 配布版の `memnive update` は登録済みの部品を `install --refresh` で更新します。通常は `memnive install` や各プロジェクトの `memnive init` をやり直す必要はありません。更新に警告が出た場合や、新たに部品を追加する場合は[連携の書き直し](#agent-連携の書き直し)を確認してください。
- v0.1.1 の Gemini CLI 連携には Hook がありません。自動保存を使う場合は、更新後に `memnive install --agent gemini` で追加を承認するか、`memnive connect update gemini --add-component hook` を実行してください。既存の原文用 Scope が On なら保存対象になります。Gemini CLI の Hook は[実機未確認](#gemini-cli-での違いと制限)です。
- エージェントを再接続し、`memnive status --diagnose` と `memnive connect test <agent>` で確認してください。Antigravity CLI では新しい会話で Hook がディレクトリを記録してから、`memory_read` の `session` で権限を確認します。

#### 自動更新チェックの仕組みと無効化

配布版の `memnive serve` は起動時に GitHub へ最新リリースをバックグラウンドで問い合わせます（成功後は 24 時間、失敗後は 1 時間あけて再確認）。送信するのはリリース問い合わせのみで、記憶の中身は一切送信しません。結果は `~/.memnive/update-check.v1.json` に保存され、`memnive status`・`memnive status --diagnose`・MCP 初期化時の案内で新しい版があれば通知されます。

自動確認・キャッシュの読み書き・通知を止めたい場合は、環境変数 `MEMNIVE_NO_UPDATE_CHECK=1`、または空でなく `0` でもない `DO_NOT_TRACK` を設定してください（手動の `memnive update` は引き続き使えます）。

#### ロールバックと中断からの復旧

```sh
memnive status                # 現在の版と復旧が必要かを確認
memnive update --rollback      # 直前の版へ戻す
memnive update --recover --yes # 途中で中断された入れ替えを元の状態へ戻す
```

- **ロールバック**: 更新では現在の版と直前の版を保持します。現在の版が壊れている場合も新しい版を導入できます（その場合、壊れた版へのロールバックはできません）。ロールバックは本体を戻す操作です。記憶や設定は更新前の状態に戻りません。
- **中断からの復旧**: 更新の中断記録がある場合は `memnive update --recover --yes` で元の状態へ戻します。
- **本体の欠損・破損時**: 中断記録がなく本体が欠けている・破損している場合は、配布インストーラーを同じ版で再実行すると検証済みの本体を置き直します。

`--data-home` の利用中は、`memnive update <版>` や `memnive update --rollback` で 0.2.1 以前へは戻せません。これらの版は保存先の記録を読めず、ホーム側のデータを使おうとします。

**v0.2.0 から v0.1.1 へ戻す前の確認**

戻し先が v0.2.0 未満のときは、先にリモート構成を解除し（サーバーは `memnive remote serve --off`、端末は `remote offline` / `remote leave`）、そのうえで v0.1.1 が読めない設定・連携（人格設定・Gemini Hook・追加 SKILL 等）が残っていると入れ替え前に停止して具体的な解除コマンドを案内します。案内に従って解消してから再実行してください。

> [!CAUTION]
> v0.2.0 のバックアップは v0.1.1 では `corrupt` と表示され復元できません。破損ではないため削除せず保持し、v0.2.0 で確認してください。また、人格を外しても DB 内の人格用 Scope は残り、旧版では作業用 Scope と区別されません。

### Agent 連携の書き直し

MCP サーバー、Hook、利用指示、Claude Code の許可ルール、SKILL の変更や欠落を修復し、連携記録も更新します。Codex が印の位置を変えたり、印の間に別のサーバーを追加したりしても、そのサーバーは残ります。Antigravity CLI で `memnive` の Hook を `"enabled": false` にしている場合は、停止したままにします。

配置先が連携記録と違う場合や、別の接続 ID の設定がある場合は、その連携の更新を止めます。設定ファイルを UTF-8 として読めない場合や、TOML・JSON の構文エラーや重複キーがある場合も同様です。

- **自動更新（`memnive update`）**: 更新先が現在と同じ版の場合も、登録済みの利用指示・Hook・SKILL・Claude Code 許可ルールなどの連携設定が自動で最新の定義に更新されます（省く場合は `MEMNIVE_NO_INSTALL_REFRESH=1 memnive update`）。Codex では Hook が更新されたときに信頼設定も登録し直します。
- **Dashboard のショートカット**: 配布版で版を入れ替える（更新・ロールバック・中断からの復旧）と、`memnive install` が作ったショートカットを新しい版の Desktop に向け直します。
- **手動更新（`memnive install`）**: 警告が出た場合や手動で揃えたい場合は、端末で `memnive install` を実行します。`connected` のエージェントは選んだまま Enter を押すと更新されます（不足している既定の部品は追加前に確認が出ます）。Space で選択を外すと、そのエージェントの連携と設定を現状のまま保持します。

### Worker の起動・停止・再起動・ログ

通常 Worker は Agent・CLI・Dashboard から利用するときに自動起動し、接続がなくなってから 30 秒たつと終了します。Dashboard を開いている間や、人格の学びが残っている間は自動では終了しません。会話の待ち時間や Provider の再試行を待つ間も動き続けます。

学びがオフのとき、Provider や鍵がないとき、認証を断られたとき、再試行の間隔が上限の 60 秒に達したときは、その学びのために Worker を残しません。人格の学びが止まっているときや、再試行しても保存できない組があるときも同じです。ほかの人格の学びは続けます。残った分は次の起動時に再試行します。`memnive worker stop` は学びの完了を待ちません。

```sh
memnive worker start          # Worker を常駐起動（接続がなくなっても終了しない）
memnive worker stop           # Worker を停止（処理中の呼び出しは取消し、残作業は次回起動時に再開）
memnive worker restart        # 現在のシェル環境（API キー等）を引き継いで常駐で再起動
memnive worker status         # Worker の状態を表示（停止中でも起動しない）
memnive worker logs           # Worker のログを表示
```

`memnive worker restart` 実行時に別プロセスが先に Worker を起動した旨のエラーが出た場合は、同じ環境でもう一度実行してください。

### 複数のマシンで 1 つの記憶を共有する（`memnive remote`）

1 台をサーバーにし、ほかのマシン（端末）から同じ記憶を使えます。記憶・知識・Scope・Provider の設定はサーバーだけが持ち、端末の CLI・MCP・Dashboard・会話の自動保存はサーバーへ届きます。

Memnive のホームは 1 人で使う前提です。Relay に登録するのは、自分が管理する信頼できる端末だけにしてください。人格に会話を保存するかどうかは、端末がそのディレクトリの設定を見て判断します。MCP の操作でも、サーバーは人格が有効かどうかについて端末からの申告を使います。

> [!CAUTION]
> **通信は暗号化されません。** 記憶の本文、入力した API キー、認証に使う値が平文で流れます。人格を使うと、人格の文脈、会話、覚え書きも流れます。VPN（Tailscale など）や信頼できる LAN の中だけで使い、インターネットに直接公開しないでください。登録した端末は、サーバーの作業の記憶と設定をすべて管理でき、サーバー上の人格を ID で指定して話せます。

```sh
# サーバーにするマシン
memnive remote serve --port 47321   # 待受けを始める（Worker は常駐する）
memnive remote code                 # 登録コードを出す（10 分間・1 回限り）

# 端末
memnive remote join --host <サーバーのホスト名か IPv4 アドレス> --port 47321
memnive status                      # Upstream が connected になる
```

`join` のときに、端末に以前からある記憶をサーバーへ送るかを選びます。送らなかった記憶は、つないでいる間は使われませんが、消えずに残ります。登録の後で止まったときは、`memnive remote online` で続けられます。

サーバーにするマシンでの操作（待受けの開始と停止、登録コードの発行、端末の一覧と取り消し）も、端末での登録と解除も、Dashboard の **Overview** からできます。

| やりたいこと                 | コマンド                                                                                      |
| ---------------------------- | --------------------------------------------------------------------------------------------- |
| 登録した端末を見る・取り消す | サーバーで `memnive remote devices` / `memnive remote revoke <ID>`                            |
| 端末を単独に戻す             | 端末で `memnive remote leave`（登録はサーバーに残るので、使わない端末は `revoke` で取り消す） |
| サーバーの待受けをやめる     | サーバーで `memnive remote serve --off`                                                       |

#### オフラインとオンラインを切り替える

登録を残したまま、端末だけで使う（オフライン）か、サーバーの記憶を使う（オンライン）かを切り替えられます。

```sh
memnive remote offline   # 端末だけで使う
memnive remote online    # サーバーにつなぎ直す
```

切り替えるときに、記憶を移すかを尋ねます。引数で選ぶこともできます。Dashboard の **Overview** からも、同じ移し方を選んで切り替えられます。

| 移し方                               | 引数                                           | 動き                                                                                                                                                                                                                                           |
| ------------------------------------ | ---------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| サーバーの記憶を端末に写す           | `offline --download`                           | 端末の DB と Scope の許可を、サーバーのものに置き換えます。前の DB と許可は復元前バックアップに残ります                                                                                                                                        |
| 端末で増えた記憶をサーバーへ送る     | `online --upload`                              | 送信済みと送達未確認の原文を除いて送ります。初めてつなぐときと、サーバーの DB を復元した後は、サーバーで忘却した記憶も戻ることがあります。送り先の Scope は `--map <端末の Scope>=<サーバーの Scope>` か `--map <端末の Scope>=new` で決めます |
| 端末の DB を空のサーバーへ丸ごと渡す | `online --upload-database`                     | サーバーが空のときだけ選べます。知識と Scope の許可も一緒に渡します                                                                                                                                                                            |
| 移さない                             | `offline --no-download` / `online --no-upload` | 端末に前からある DB を、そのまま使うか残します                                                                                                                                                                                                 |

- **`online --upload` の中断・再試行**: 通信断や取消しで結果未確認となったバッチ（最大 128 件）は、忘却済み原文の復活を防ぐため自動再送しません。未送信のまま残っていないか必要に応じて確認してください。
- **Dashboard での転送確認**: 下見後に転送対象の原文が増減・入れ替わった場合は、下見からやり直します。
- DB 全体の転送が途中で切れたら、同じコマンドで再試行します。サーバーの再起動や変更で続けられないときは、最初からになります。
- ダウンロードすると、サーバーの作業用のすべての Scope が端末に入ります。許可のある Scope の記憶は、端末で設定した Provider に送られます。
- サーバーがローカルの忘却を処理している間は、端末からのダウンロードを一時的に拒否します。処理が終わってから再試行してください。
- オフライン中に手元の DB で行った忘却や削除と、サーバーの DB で行った忘却や削除は、互いに同期されません。

#### `memnive remote` で人格と話す

登録済みの端末では、連携や接続ごとに `--persona <ID>` でサーバー上の人格を指定できます。サーバーに既定の人格がなくても使えます。指定した人格が存在しないときや作成途中のときはエラーになります。`--no-persona` でその接続だけ人格を無効にできます。端末ごとの許可はありません。連携や接続で明示しなければ、端末の[ディレクトリの指定](#ディレクトリごとに人格を固定する)に従います。端末でも、Claude Code・Codex・Gemini CLI・Antigravity CLI の Hook が人格の文脈を渡し、MCP で覚え書き、検索、忘却ができます。端末で `memnive uninit` して記憶を止めたディレクトリでは、人格も止まります。作業の記憶の自動保存は、人格とは別に、今までどおり動きます。

- **端末でディレクトリに人格を指定する**ときは、サーバーで開ける ID かを確かめてから保存します。サーバーに届かないときも、`persona off --directory` と `persona unset --directory` は使えます。人格を使わない指定が効いているときは、人格のために発言を送らず、人格にも保存しません。
- **ディレクトリで指定した人格がサーバーから消えたとき**も、指定は残ります。Hook の問い合わせは `NOT_FOUND` となり、人格の文脈も保存もありません。MCP は人格なしで接続し、作業の Scope は引き続き使えます。サーバーの既定や端末の人格には切り替わりません。
- **連携・接続にもディレクトリにも指定がなければ、サーバーの既定に従います**。人格の作成、既定の選択、学び・背景の埋め込み・`work-boundary` の設定は、サーバーで行います。選んだ・外したことは、端末の Worker が動いていれば 30 秒ほどで端末に伝わります。既定がないあいだ、既定に従う Hook は人格のために発言を送りません。外した直後は、伝わるまでのあいだ、検索用の発言の抜粋がサーバーへ届くことがあります。サーバーはそれを保存せず、文脈も返しません。
- **サーバーに届かないとき**は、ディレクトリに人格を指定していても MCP は一時接続になります。`--persona` で ID を明示している場合は接続に失敗します。Hook はそのターンを人格の文脈なしで続け、人格にも保存しません。文脈が 1.25 秒以内に届かなかったときも同じです。端末自身の人格には切り替わりません。文脈を受け取ったあとで切れたターンは、端末が発言と応答を控えておき、つながったときに送ります。端末の Worker が止まっていれば、次に起動したときに送ります。
- **端末に残る控え**には、秘密情報をマスクした本文が入ります。応答のない発言は 24 時間、発言と応答がそろった組と、忘却の取り消しは、サーバーが受け取るまで残ります。送り始める前にそのディレクトリの記憶を止めると、その組は捨てます。ディレクトリを消したあとでも、止めてあったかは控えに残したパスで確かめます。送り始めたあとに止めた組は、送り直しで届くことがあります。
- **保存先は、発言のときに選んであった人格です**。そのあとで選び直したり外したりしても変わりません。消した人格と、同じ ID で作り直した人格には保存しません。人格の記憶と学びはサーバーにあり、学びはサーバーに届いた会話で進みます。端末に残っている組は待ちません。
- **端末からの忘却は、サーバーの人格にも届きます**。端末から作業のログの発言か応答を忘れると、保存先の人格も同じターンの発言と応答を忘れます。まだサーバーに届いていない組は、あとから届いても保存しません。端末のプレビューに出るのは、人格の側で消える件数だけです。
- **端末が Provider を選び直すと、人格の送り先も変わります**。登録した端末は、サーバーの Provider を変えられます。人格の学びと背景の埋め込みは、サーバーで選んである Provider へ送るので、送信をオンにしてある人格の会話と背景も、新しい送り先へ送ります。
- **サーバーに人格があるとき**は、端末からの DB 復元と `--upload-database` を断ります。一体バックアップはサーバー上でローカルに復元できます。
- **`remote offline`** では、`--download` を付けたときも Dashboard から切り離したときも、ディレクトリごとの指定をすべて残します。次の発言から、指定した ID が手元にもあればその人格を使い、なければ人格なしで続けます。親の指定や手元の既定には切り替わりません。`remote online` で再接続すると、同じ指定でサーバーの人格を使えます。
- **`remote leave`** で登録を解除すると、手元にない人格 ID を指す指定だけを削除します。そのディレクトリでは親の指定か手元の既定が効きます。手元にもある人格の指定と「人格なし」の指定は残ります。
- **発言のあと、応答の前に `remote offline` で切り離したターン**は、どちらの人格にも保存しません。あとでオンラインに戻しても同じです。まだ送っていない組と取り消しは端末に残り、`remote online` で元のサーバーへ送ります。端末の人格や、別のサーバーへは移しません。
- **DB の転送に、人格の会話と覚え書きは入りません**。`online --upload`・`online --upload-database` で送る分にも、サーバーからダウンロードする DB の写しにも入りません。作業の Scope に自動保存した会話は、人格と話したものでも、作業の記憶として移ります。
- **端末にも人格を作ってあるとき**は、端末の DB を入れ替える `offline --download` は使えません。`offline --no-download` を使ってください。

#### 使うときの注意

- サーバーに届かない間、自動保存の会話は端末に溜まり、つながると送られます。検索と明示的な保存は使えません。
- 未送信の件数には、自動保存の会話のほかに、人格へまだ送っていない組と取り消しも数えます。残っているあいだ、`offline --download` は使えません。`offline --no-download` なら、取っておいて次にオンラインにしたときに送れます（確認を省くときは `--keep-pending` も付けます）。`leave` は `--discard-pending` を付けると、捨てて進みます。取り消しを捨てると、忘れたはずの会話がサーバーの人格に残ることがあります。
- Provider の API キーを環境変数で渡す場合は、サーバーの Worker に設定します。端末の環境変数は送られません。
- 更新するときは、サーバーとすべての端末を同じ版にそろえてください。版が違うとつながらないことがあります。
- 前の版へ戻すときは、先にサーバーは `memnive remote serve --off`、端末は `memnive remote offline` か `memnive remote leave` を実行してください。

### 別のマシンのエージェントから MCP で使う（`memnive serve --http`）

Memnive を入れられないマシンのエージェントからも、MCP の Streamable HTTP で同じ記憶を使えます。Memnive は `127.0.0.1` だけで待ち受けるので、外からの接続と TLS は Tailscale Serve などに任せます。

```sh
# 記憶を置くマシン
memnive admin scope create --name muse
memnive serve --http --port 47400 --read-scopes muse --write-scopes muse

# 別の端末で、Tailscale の中に公開する
tailscale serve --bg 47400

# 公開をやめる
tailscale serve --https=443 off
```

クライアントには、次の 2 つを設定します。

| 項目         | 値                                                                                     |
| ------------ | -------------------------------------------------------------------------------------- |
| URL          | `https://<マシン名>.<tailnet 名>.ts.net/mcp`                                           |
| 認証ヘッダー | `Authorization: Bearer <トークン>`。既定のトークンは `~/.memnive/mcp.token` の中身です |

> [!CAUTION]
> **既定の `mcp.token` は同じホームの待受け間で共通です。** `--read-only` は `memory_read` だけを公開し、人格・書込み・自動保存・忘却を無効にします。`--no-forget` は `memory_forget` を無効にします。同じトークンで別のポートにも接続できるため、権限を分けるには待受けごとに異なる `--token-file PATH` を指定してください。所有者だけがアクセスできるディレクトリを使います。ファイルがなければ起動時に生成します。

- `memnive serve --http` はフォアグラウンドで動き続けます。常駐させるときは、systemd などで管理してください。
- トークンを替えるには、同じトークンファイルを使う `memnive serve --http` をすべて止め、そのファイルを消してから起動し直します。最初の起動時に新しいトークンが作られます。
- 許可する Scope は起動時に名前で指定し、Worker への接続ごとにその名前の Scope を探します。許可した Scope を改名・削除するときは、先に止めて、指定した名前を確かめてから起動し直してください。
- Memnive を更新したときも、起動し直してください。ホームに `mcp.token` がある状態で `memnive update` が新しい版を有効化すると、`MCP_HTTP_RESTART_REQUIRED` の警告を出します（連携更新を省略したときは別コード `INTEGRATION_REFRESH_SKIPPED`）。
- Tailscale Serve の公開は、Memnive を止めても残ります。使わなくなったら公開もやめてください。
- HTTP・CUI の `remember` では、作業用 Scope 内の Memory 1 件ごとに任意の `idempotencyKey`（1〜512 文字）を指定できます。再接続後も同じキー、本文、メタデータで再送すると同じ `ref` が返ります。ただし忘却後に同じキーで再送すると新規保存されるため、忘却済みの記憶を再送しないでください。別の記憶には新しいキーを使います。人格の覚え書きではキーを省いてください。キーなしで応答を受け取れなかった場合は、再送前に `memory_read` の `remembered` で保存済みか確認してください。
- 専用の場所にデータを置くときは、先に `memnive install --data-home /srv/memnive` を実行します。既定のトークンは `/srv/memnive/.memnive/mcp.token` にあります。`~/.memnive` をシンボリックリンクにすると、起動時の検査で失敗します。
- 起動時の更新の確認を止めるには、環境変数 `MEMNIVE_NO_UPDATE_CHECK=1` を設定します。

#### HTTP で人格と話す

Muse など Hook のないクライアントで、作成済みの人格 `mira` と話す例です。

```sh
memnive serve --http --port 47400 --persona mira
```

`MEMNIVE_PERSONA=mira` でも指定できます。指定を省くか `--no-persona` を付けると、ホームに既定の人格があっても人格の Scope や専用の操作は公開しません。存在しない ID や作成途中の ID を指定すると、待受けを始める前にエラーで終了します。

**既定の権限では、トークンを持つ全クライアントが同じ人格の記憶を参照・保存・忘却できます。** ほかのエージェントと共有している覚え書きや過去の会話も対象です。

1. `memory_read` の `session` で `Persona enabled` と `Persona turn saving` を確認します。作業ログの `Capture` とは別の設定です。
2. 応答を作る前に `memory_persona_context`（`action` なし）を呼び、返された `context` を AI に渡します（旧 `memory_read` の `persona_context` action は廃止し、`INVALID_ARGUMENT` を返します）。クライアントで `contextTicket` を保持します。人格の設定にかかわらず、どの接続でも `memory_read` は `readOnlyHint: true`、`idempotentHint: true` で、一覧に `outputSchema` はありません。HTTP・CUI の `session` では `structuredContent` で権限を確認できます。
3. 最終応答が決まったら `memory_write` の `persona_turn` に発言と応答をまとめて送ります。文脈を渡した場合だけチケットを添えます。忘却を頼まれたターン、保存しないよう頼まれたターン、`memory_forget` を呼んだターンは送信から外します。

HTTP MCP と `memnive tool` のどちらでも、`memory_persona_context` の `contextMode` を選べます。

- `"full"`（既定）はシステムプロンプトを毎回置き換える場合に使います。毎回予算内で人物像、覚え書き、考えを組み直し、前の会話の発言は差分で渡します。
- `"incremental"` は履歴を保持して追記する場合に使います。初回は全体、以降は変更された覚え書きや新しい検索結果などを渡します。`personaFullContextInterval` で全体を定期的に送り直せます。Worker の `Sessions` は Hook と共通で、同じ人格・世代・会話なら HTTP と CUI の間でも状態を引き継ぎます。最大 256 会話、引用履歴は 1 会話 4,096 件です。Worker の再起動や保持件数の上限超過で状態を失うと、次回は自動で全体を渡します。

`contextKind` で実際の返却内容を確認し、`"full"` なら文脈全体を置き換え、`"incremental"` なら差分を追記します。同じ会話の次の取得は適用が終わってから行ってください。`contextMode: "full"` が差分の基準を更新するのは追跡中の会話だけです。未追跡の会話では、最初の `"incremental"` 指定時にも全体が届きます。

タイムアウトや中断で文脈を受け取れなかった場合は、次のターンで `contextMode: "full"` を指定してください。届いた全体を基準に、その次のターンから `"incremental"` を再開できます。

文脈取得とターン保存には共通の `conversationId` と `turnId` を使い、文脈取得には `query`、保存には `prompt` と `reply` を渡します。作業ログが未設定または Off なら人格だけに保存します。下の例のように原文用 Scope を設定して On にすると、同じ呼出しで作業ログにも両方を保存します。同じターンを別途 `capture` で送ると二重に残ることがあります。再接続後も会話とターンの ID を変えずに送ってください。[引数、再送と忘却の仕様](mcp-interface-and-search.md#http-での人格の文脈とターン保存)に呼出し例があります。

- `serve --http` を起動したディレクトリを `memnive uninit` すると、既存の接続でも人格の文脈取得とターン保存が即座に止まります（リレー端末では本文を上流へ送らず端末側で拒否します）。作業用 Scope へのアクセスも止めるには HTTP サーバーを停止してください。

#### HTTP で会話を自動保存する

人格を使わない HTTP・CUI では、`memory_write` の `capture_turn` で利用者の発言（`prompt`）と最終応答（`reply`）をまとめて送れます。会話ごとの `conversationId` とターンごとの `turnId` が必須です。再送時は同じ ID と本文を使い、結果の `user` と `assistant` を両方確認してください。単独の発言には `capture` を使います。HTTP 接続だけではサーバーに会話の本文は届きません。

原文用 Scope は、知識用の `muse` と組で作ります。名前は自動で付くので、出力か `memnive admin scope ls` で確かめます。作った直後は自動保存が Off なので、On にしてから起動します。次の例の `muse-log-a1b2c3` は実際の名前に置き換えてください。

```sh
memnive admin scope create --log-of muse
memnive admin scope update muse-log-a1b2c3 --allow-capture true
memnive serve --http --port 47400 --read-scopes muse,muse-log-a1b2c3 --write-scopes muse --capture-scope muse-log-a1b2c3
```

- 保存先は `--capture-scope` または `MEMNIVE_CAPTURE_SCOPE` で指定し、読取対象に含めて書込対象から外します。既定の権限では、トークンを持つ全クライアントがこの原文用 Scope の読取りと忘却もできるようになります。Hook で使っている原文用 Scope を指定すると、その過去の原文も読めて忘却できるので、HTTP 用に作った原文用 Scope を使ってください。
- `memory_read` の `{"action":"session"}` で 人格会話の注記がない `Capture scope`（作業ログ）と `Capture` を確認します。保存先が未設定か自動保存が Off の場合、`capture` は保存をスキップします。指定した原文用 Scope が見つからないときは、スキップではなくエラーになります。自動保存は `memnive admin scope update muse-log-a1b2c3 --allow-capture false` で Off に戻せます。
- [`capture` の呼出し](mcp-interface-and-search.md#http-での会話の保存capture)には、会話ごとに固定の `conversationId` が必要です。ホストが発言の ID を持っていれば `messageId` にも渡すと、再接続後も同じ発言を二重に保存せずに再送でき、同じ本文の繰り返しも別の発言として残せます。Hook の待機領域や忘却ターンの自動除外は使いません。保存しない発言はクライアント側で送信対象から外してください。

#### systemd での起動例

`ExecStart` の `/usr/local/bin/memnive` は例です。サービスの実行ユーザーで `command -v memnive` を実行し、実際の絶対パスに置き換えてください。標準の導入先は `~/.local/bin/memnive` です。

先に、`User=` に指定するユーザー（例では `memnive`）で `memnive install --data-home /srv/memnive` と `memnive admin scope create --name muse` を実行しておきます。普段のエージェントと同じデータを使うときは、`User=` にも普段のユーザーを指定してください。

```ini
[Unit]
Description=Memnive MCP over HTTP
After=network.target

[Service]
User=memnive
Environment=MEMNIVE_NO_UPDATE_CHECK=1
ExecStart=/usr/local/bin/memnive serve --http --port 47400 --read-scopes muse --write-scopes muse
Restart=on-failure

[Install]
WantedBy=multi-user.target
```

---

## 利用停止とアンインストール

### プロジェクトでの利用を止める（`memnive uninit`）

```sh
cd /path/to/project
memnive uninit
```

現在のディレクトリと、その設定を受け継ぐ配下での記憶利用を停止します。[選んだ人格](#人格と話すmemnive-persona)も、この範囲では止まります。独自に `init` した子ディレクトリは使い続けます。保存済みの記憶とユーザー単位のエージェント連携は残るため、再開したいときは同じ場所で `memnive init` を実行してください。

| Agent               | 停止の反映方法                                                                                                                                   |
| ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------ |
| **Codex**           | `.codex/config.toml` の MCP 接続を無効化します。Codex を再起動して再接続すると停止します                                                         |
| **Claude Code**     | `~/.memnive/directories.v1.json` でこのディレクトリを無効化します。Hook は次の発言から、MCP は新しいセッションまたは `/mcp` 再接続から停止します |
| **Gemini CLI**      | `~/.memnive/directories.v1.json` でこのディレクトリを無効化します。新しいセッションから停止します                                                |
| **Antigravity CLI** | `~/.memnive/directories.v1.json` でこのディレクトリを無効化します。Hook は次の発言から、MCP は新しいセッションから停止します                     |

人格の停止は操作ごとに確認され、`--persona` や `MEMNIVE_PERSONA` でも上書きできません（v0.1.1 の Codex 単独構成で停止した場所も対象）。すでに送信を始めたリレーの保存待ちについては[端末に残る控え](#memnive-remote-で人格と話す)も確認してください。

### Memnive をアンインストールする（`memnive uninstall`）

まず削除予定を確認してから実行することをおすすめします。

```sh
memnive uninstall --dry-run
memnive uninstall
```

- Worker を停止し、配布版の本体と purge 対象を退避してから、CLI が Agent 連携（Memnive が入れた SKILL を含む）、各プロジェクトの `.codex/config.toml` 管理ブロック、Codex Hook の信頼設定を削除します。Cargo 版の本体は連携の解除後に削除します。ファイルが使用中で退避できない場合は、Memnive を使うエージェントのセッションを閉じて同じコマンドを実行してください。
- Claude Code の MCP 接続削除には `claude` コマンドが必要です。PATH に見つからない場合でも Hook・利用指示・許可ルール・SKILL は削除され警告が出ます。残った MCP 接続は `claude mcp remove memnive --scope user` で削除してください。
- Hook・MCP 接続・許可ルール・SKILL を手動編集していた場合は安全のため削除せず警告します（利用指示ブロックは変更されていても削除します）。
- `memnive install` が作った Dashboard のショートカットは、`--purge` の有無に関係なく削除します。
- Windows では、インストーラーがユーザーの PATH に追加した `Memnive\bin` も取り除きます。

対話では、削除予定の一覧（Agent ごとに外す連携、Codex のプロジェクト設定、本体のコマンド）のあとに、次の 3 つから選びます。Enter のみでは何も変更しません。

- **`Cancel`**（既定）: 何も変更せずに終了します。
- **`Uninstall and keep data in ~/.memnive`**: 設定と DB を残してアンインストールします。残したデータは、あとからデータのフォルダを削除すれば消せます（`--data-home` を使っていた場合は、場所の記録 `~/.memnive/location.v1.json` も削除します）。
- **`Uninstall and delete all data`**: 設定と DB も削除します。元に戻せないことをもう一度確認します。

完了すると、データを残した場所（または削除したこと）と、動作中のエージェントの再起動が必要なことが表示されます。エージェントが起動した Memnive の MCP サーバーは、そのセッションを閉じるまで動き続けます。

設定・DB・鍵・バックアップ・ログも含めて完全に消去することを先に決めている場合は `--purge` を付けます（対話では確認を 1 回だけ行います）。確認なしで実行するには `--yes` を付けます（`--yes` だけならデータを残し、`--purge --yes` ならデータも削除します）。

> [!CAUTION]
> **`memnive uninstall --purge` は表示されたデータフォルダをバックアップなしで完全に削除します。指定先を記録している場合はホーム側の記録と更新確認のキャッシュも削除します。** 元に戻せません。

```sh
memnive uninstall --purge
```

---

## トラブルシューティング

| 状況                                         | 確認・対処                                                                                                                                                                                                                                                                                                                                                               |
| -------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| **Worker や DB の状態を知りたい**            | `memnive status` と `memnive status --diagnose` を実行します。`--diagnose` を付けると DB のパスとサイズも確認できます                                                                                                                                                                                                                                                    |
| **Agent が記憶を使えない**                   | `memnive connect ls` で連携を確認し、作業ディレクトリでの `memnive init` 設定と MCP 再接続を確かめます。Codex ではプロジェクトの信頼も確認してください                                                                                                                                                                                                                   |
| **会話が自動保存されない**                   | `memnive status --diagnose` で Hook の警告を確認し、保存先の `captureScope` と `memnive admin scope ls` の `CAPTURE` 列を確認します。Claude Code では `disableAllHooks`、Gemini CLI では `hooksConfig.enabled` と `hooksConfig.disabled`、Antigravity CLI では `/hooks` に `memnive` が出ているかも確認してください。待機中件数は `memnive status --json` で確認できます |
| **サーバーにつながらない**                   | 端末の `memnive status` の `Upstream` を確認します。`unreachable` はサーバーの起動・ホスト名・ポート・ファイアウォールを、`incompatible` は両方の版を確認してください。`rejected` は `memnive remote leave` のあとに登録し直します                                                                                                                                       |
| **AI モデル・Embedding に接続できない**      | `memnive provider test <provider-id>` で接続を確認します。API キーの環境変数を設定したあとは `memnive worker restart` が必要です。処理状況は Dashboard の **Overview → Work** または `memnive admin work status` で確認できます                                                                                                                                          |
| **Desktop アプリが見つからない・開かない**   | `memnive dashboard --http` でブラウザから利用してください                                                                                                                                                                                                                                                                                                                |
| **管理下の設定が変更されていると警告される** | `memnive connect ls` で対象を確認します。連携を使い続ける場合は、残したい変更を退避して `memnive install --refresh` を実行します。解除する場合は警告に従い、変更箇所を戻すか削除してから解除をやり直します                                                                                                                                                               |

---

## 関連ドキュメント

| ドキュメント                                                  | 内容                                                                                             |
| ------------------------------------------------------------- | ------------------------------------------------------------------------------------------------ |
| [README](../README.md)                                        | 概要、クイックスタート、基本コマンド                                                             |
| [MCP インターフェースと検索仕様](mcp-interface-and-search.md) | MCP 公開ツール、検索条件、返却形式、忘却フロー、エラーコード、起動オプション、Hook・SKILL の仕様 |
| [開発ガイド](development.md)                                  | 開発環境、ビルド、コード構成、共有契約、テスト                                                   |
| [人格・Relay・Hook の内部仕様](persona-internals.md)          | 人格の解決、文脈、保存、Relay、忘却、学び、管理 IPC                                              |
