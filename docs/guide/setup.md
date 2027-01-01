# セットアップ

Memnive を導入し、エージェントから記憶を使えるようにするまでの手順です。

1. [本体をインストールする](#1-本体をインストールする)
2. [エージェントを連携する](#2-エージェントを連携するmemnive-install)（`memnive install`）
3. [プロジェクトで記憶を有効にする](#3-プロジェクトで記憶を有効にするmemnive-init)（`memnive init`）
4. [再接続して動作を確認する](#4-再接続して動作を確認する)

`install` はマシンごとに 1 回、`init` は記憶を使うプロジェクトごとに 1 回行います。分かれているのは、エージェントに接続を登録しても、どの記憶を読み書きしてよいかはプロジェクトごとに決めるためです。

対応するのは、macOS（Apple Silicon）、Linux（x64・arm64）、Windows x64 と、Codex 0.154.0 以降、Claude Code 2.1.163 以降、Gemini CLI、Antigravity CLI（`agy`）1.5.22 以降です。

## 1. 本体をインストールする

配布版に Node.js・pnpm・Rust は不要です。次のコマンドは確認入力なしで最新安定版を導入します。

**macOS（Apple Silicon）/ Linux**（`curl`、`awk`、`tar` と、`sha256sum` または `shasum` が必要）

```sh
curl --proto '=https' --tlsv1.2 -fsSL https://github.com/sabit63/memnive/releases/latest/download/install.sh | sh
```

**Windows（PowerShell 7 / Windows PowerShell 5.1）**（`%SystemRoot%\System32\tar.exe` が必要）

```powershell
irm https://github.com/sabit63/memnive/releases/latest/download/install.ps1 | iex
```

Windows では、ユーザーの PATH に `%LOCALAPPDATA%\Memnive\bin` を追加します。

### 内容を確認してから実行する

スクリプトを保存し、中身を読んでから実行します。

```sh
# macOS / Linux
curl --proto '=https' --tlsv1.2 -fsSL https://github.com/sabit63/memnive/releases/latest/download/install.sh -o install.sh
less install.sh
sh install.sh --yes
```

```powershell
# Windows（PowerShell 5.1 では pwsh を powershell に読み替える）
Invoke-WebRequest https://github.com/sabit63/memnive/releases/latest/download/install.ps1 -OutFile install.ps1
Get-Content install.ps1
pwsh -NoProfile -ExecutionPolicy Bypass -File ./install.ps1 -Yes
```

版の指定（`--version` / `-Version`）、下見（`--dry-run` / `-DryRun`）、ローカルのリリースフォルダからの導入などのオプションは、[`install.sh`](../../install.sh) と [`install.ps1`](../../install.ps1) を参照してください。

> [!NOTE]
> 配布物に署名はありません。インストーラーは `SHA256SUMS` と manifest の SHA-256 を照合して、破損や取り違えを検出します。GitHub アカウントの侵害などによる改ざんまでは防げません。

### ソースから導入する

Node.js・pnpm・Rust・C/C++ コンパイラーが必要です。Linux では Tauri の開発パッケージも必要です（[開発ガイド](../dev/development.md)）。

```sh
sh ./install.sh --local --yes     # macOS / Linux
```

```powershell
./install.ps1 -Local -Yes         # Windows
```

配布版と同じ場所に入ります。配布版を導入済みなら入れ替わり、`memnive update --rollback` で戻せます。

## 2. エージェントを連携する（`memnive install`）

```sh
memnive install --dry-run          # 変更予定だけを確認する
memnive install                    # 一覧から選んで登録する
memnive install --agent codex      # 1 つだけ登録する（claude-code / gemini / agy も可）
```

データフォルダ（既定は `~/.memnive/`、Windows は `%USERPROFILE%\.memnive\`）を用意し、選んだエージェントに MCP 接続・Hook・利用指示・SKILL を登録します。Gemini CLI には SKILL を、Antigravity CLI には利用指示を登録しません。Dashboard を開くショートカットも作ります。書き込み先のファイルなど、登録内容の詳細は [エージェント連携の仕様](../references/agent-integration.md) を参照してください。

[人格](persona.md)を作ってあると、続けて人格を使うかを聞かれます。

> [!IMPORTANT]
> この時点では、作業の記憶はまだ使えません。次の `memnive init` でプロジェクトを指定してください。選んだ人格は、`init` していないディレクトリでも働きます。

**気を付けること**

- 同名の MCP サーバー `memnive` と、配置先にある同名の SKILL ファイルは上書きします。ほかの MCP サーバーや自分で足した Hook は残ります。
- 利用指示の開始と終了の印の間は、自分で追記した文も含めて置き換えます。追記は印の外に書いてください。
- `modified` と表示されたら、登録した設定がその後に変わっています。`memnive install --refresh --dry-run` で対象を確認し、残したい変更を退避してから `memnive install --refresh` で戻します。
- `degraded` と表示されたら、`memnive connect test <agent>` で原因を確認します。

### Claude Code の読み取りを自動で許可する

記憶の検索や参照（`memory_read`）のたびに出る確認を省くには、`permissions` を追加します。保存と忘却では、引き続き毎回確認します。

```sh
memnive connect update claude-code --add-component permissions
memnive connect update claude-code --remove-component permissions   # やめるとき
```

Claude Code はサーバー名とツール名で許可を判断します。プロジェクト側に別の `memnive` という名前の MCP サーバーがあると、その `memory_read` も許可されます。

### 自分で MCP 設定を書く

自動登録を使わない場合や、ほかの MCP クライアントから使う場合は、設定の断片を出力して貼り付けます。Hook と利用指示は含みません。

```sh
memnive connect print-config generic   # codex / claude-code / gemini / agy も指定できる
```

### データだけを別の場所に置く

記憶と設定だけを別のディスクなどに置くには、親フォルダを絶対パスで指定します。この例のデータは `/srv/memnive/.memnive/` に入ります。

```sh
memnive install --data-home /srv/memnive --dry-run
memnive install --data-home /srv/memnive
```

指定は 1 回だけです。場所はホームの `~/.memnive/location.v1.json` に記録され、CLI・Dashboard・MCP・Hook が同じデータを使います。使用中の場所は `memnive status` の `Data directory` で確認できます。

- このガイドで `~/.memnive/` と書いているデータの場所は、指定先の `.memnive/` に読み替えてください。
- データが見つからないときは、新しく作らずにエラーで止まります。ディスクをつなぎ直してください。
- 古い版へのロールバックに[制限](cli-and-maintenance.md#ロールバックと復旧)があります。
- `--home` は、データだけでなく連携・本体・ショートカットの基準も変えます。データだけを移すときは `--data-home` を使ってください。

**すでにある `~/.memnive/` を移す**: データは自動では移りません。エージェントとサービスを止め、フォルダごと移してから場所を指定します。移動先に `.memnive` があるときは統合できないので、どちらを使うかを先に決めてください。

```sh
memnive worker stop --yes
mv ~/.memnive /srv/memnive/
memnive install --data-home /srv/memnive
```

<details>
<summary><code>--home /srv/memnive</code> で導入した環境から切り替える</summary>

`--home` で導入すると、連携・本体・ショートカットも `/srv/memnive/` の下に入り、普段のエージェントからは見えません。データを残してアンインストールし、普段のホームに入れ直します。

1. エージェントとサービスを止め、`/srv/memnive/.memnive/` のバックアップを取ります。
2. `memnive --home /srv/memnive uninstall` を実行し、データを残すほうを選びます。登録時に `CODEX_HOME` などを指定していたら、同じ値を付けます。一覧の `Codex project settings` に出たプロジェクトを控えます。
3. ラッパーやサービスの設定から `--home /srv/memnive` を外し、インストーラーを `--home` なしで実行します。本体がすでに普段のホームにあれば不要です。
4. `memnive install --data-home /srv/memnive` を実行し、`memnive install --agent <agent>` で連携を登録し直します。人格を指定していた場合は `--persona` も付けます。
5. Codex を使っていた場合は、控えたプロジェクトで `memnive init` を実行し、同じ Scope を選びます。

</details>

## 3. プロジェクトで記憶を有効にする（`memnive init`）

```sh
cd /path/to/project   # 記憶を使うプロジェクトに置き換える
memnive init
```

最初に設定案が表示されます。

```text
Directory: ~/proj/my-project
Agents: Codex
Save memories to: my-project (new)
Save conversations to: log of my-project (new)
Also read: none
Write: ~/proj/my-project/.codex/config.toml
```

- `Save memories to` は、エージェントが覚えた内容を入れる知識用 Scope です。
- `Save conversations to` は、会話を自動保存する原文用 Scope です。名前は `my-project-log-7k2f9q` のように自動で付きます。
- `Also read` は、ほかに読む Scope です。
- 新しい Scope の外部送信を決めたときは、`Send to providers` の行が加わります。

**`Apply`**（Enter）で適用、**`Customize`** で変更、**`Cancel`** で中止します。

### 判断に迷いやすいところ

- **別の clone や worktree**: 同じ Git remote（`origin`）を登録した Scope があれば、自動で同じ組を選びます（`matched by Git remote` と表示）。この場合と、一度 `init` したディレクトリでは、保存先を変えられません。
- **外部への送信**: 新しい Scope の生成は既定で Off です。Embedding は、選択中の Provider の接続先が `localhost`・`127.0.0.1`・`[::1]` なら On、それ以外は Off です。
- **`--read-only`**: 作業用 Scope への書込みと作業ログの自動保存を止めます。**有効な人格への保存は続きます。** 人格も止めるには `memnive uninit` を使います。
- **ホームディレクトリでの実行**: 配下の全プロジェクトに影響します。確認画面に警告が出ます。

ほかの Scope も読む（`--read-scopes`）、自動保存を Off で始める（`--capture off`）などの指定は、`memnive help init` で確認してください。

### 設定が効く範囲

設定は、そのディレクトリと、独自に `init` していない配下で働きます。

| エージェント        | 設定の保存先                        | 基準になるディレクトリ                |
| ------------------- | ----------------------------------- | ------------------------------------- |
| **Codex**           | プロジェクトの `.codex/config.toml` | 設定したプロジェクト                  |
| **Claude Code**     | `~/.memnive/directories.v1.json`    | セッションを始めたディレクトリ        |
| **Gemini CLI**      | `~/.memnive/directories.v1.json`    | MCP は起動時、Hook は発言時の場所     |
| **Antigravity CLI** | `~/.memnive/directories.v1.json`    | Hook が会話ごとに記録したディレクトリ |

Antigravity CLI では、Hook を登録した構成で会話を特定できないと、権限なし・人格なしで動きます。解決の規則は [エージェント連携の仕様](../references/agent-integration.md#hook) を参照してください。

## 4. 再接続して動作を確認する

`init` は設定を書くだけで、エージェントの再接続は行いません。

| エージェント        | 手順                                                                                         |
| ------------------- | -------------------------------------------------------------------------------------------- |
| **Codex**           | プロジェクトを信頼し、Codex を再起動する（信頼していないプロジェクトの設定は読み込まれない） |
| **Claude Code**     | そのディレクトリで新しいセッションを始めるか、`/mcp` で再接続する                            |
| **Gemini CLI**      | そのディレクトリで新しいセッションを始め、プロジェクトを信頼してから `/mcp` で確認する       |
| **Antigravity CLI** | そのディレクトリで新しい会話を始め、`/mcp` で確認する                                        |

エージェントに「記憶を検索して」と頼み、エラーなく応答すれば準備完了です。検索結果が 0 件でも接続は正常です。

うまくいかないときは、次のコマンドで確認します。

```sh
memnive status                # Worker と連携の状態
memnive status --diagnose     # 設定の変更・欠落、Hook の無効化など
memnive connect test codex    # 1 つの連携を実際に起動して確かめる
```

次は [日常の使い方](daily-use.md) へ進んでください。導入前の会話を使いたいときは [過去の会話履歴を取り込む](data-and-providers.md#過去の会話履歴を取り込む) を参照してください。
