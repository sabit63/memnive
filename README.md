# Memnive

> Local-first long-term memory and persona runtime for coding agents.

AI エージェントとの会話をローカルに保存し、MCP・CLI・Dashboard から横断して検索・活用できるローカルファーストなメモリ基盤です。

Codex・Claude Code・Gemini CLI・Antigravity CLI などの AI エージェントが、過去の決定・好み・引き継ぎ事項をプロジェクト単位の権限（Scope）に沿って思い出せるようにします。

## 主な特徴

- **ローカルファーストな保存**: 会話と知識を `~/.memnive/data/memory.sqlite3` に保存します。既定では記憶を外部 Provider に送信しません。
- **主要 AI エージェントとの連携**: `memnive install` と `memnive init` で、MCP 接続と会話の自動保存（Hook）に加え、エージェントに応じた利用指示と SKILL を設定できます。
- **Scope 単位の権限管理**: 読み書きの範囲、自動保存、外部 Provider への送信許可を分けて管理します。
- **知識の構造化と意味検索（任意）**: 生成モデルと HTTP Embedding Provider を設定すると、会話を Topic・Claim・Entity に整理し、意味の近さで検索できます。
- **[人格](docs/guide/persona.md)（任意）**: 同じ人格を選んだエージェント間で、会話と覚え書きを共有できます。
- **[複数端末からの利用](docs/guide/connections.md)（任意）**: `memnive remote` で Worker を共有するか、`memnive serve --http` で MCP を提供できます。
- **Desktop アプリ & Web Dashboard**: 記憶の検索、知識グラフの閲覧、履歴の取込み、バックアップ、設定を GUI で行えます。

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

対応 OS は macOS（Apple Silicon）、Linux（x64 / arm64）、Windows（x64）です。

| エージェント                       | 自動保存（Hook）   | 利用指示 | SKILL | 過去履歴の取込み |
| ---------------------------------- | ------------------ | -------- | ----- | ---------------- |
| **Codex**（0.154.0 以降）          | あり               | あり     | あり  | あり             |
| **Claude Code**（2.1.163 以降）    | あり               | あり     | あり  | あり             |
| **Gemini CLI**                     | あり（実機未確認） | あり     | なし  | なし             |
| **Antigravity CLI**（1.5.22 以降） | あり               | なし     | あり  | あり             |

MCP 接続はすべてのエージェントで使えます。

## クイックスタート

### 1. インストールする

配布版に Node.js・pnpm・Rust は不要です。次のコマンドは確認入力なしで導入します。

```sh
# macOS（Apple Silicon）/ Linux
curl --proto '=https' --tlsv1.2 -fsSL https://github.com/sabit63/memnive/releases/latest/download/install.sh | sh
```

```powershell
# Windows（PowerShell 7 / Windows PowerShell 5.1）
irm https://github.com/sabit63/memnive/releases/latest/download/install.ps1 | iex
```

内容を確認してから実行する方法、必要なコマンド、ソースからの導入は [セットアップ](docs/guide/setup.md) を参照してください。

### 2. エージェントとプロジェクトを設定する

```sh
memnive install        # 保存先を用意し、エージェントに MCP 接続などを登録する
cd /path/to/project    # 記憶を使うプロジェクトに置き換える
memnive init           # 保存先の Scope と権限を決める
```

`memnive init` の設定案は、Enter（`Apply`）でそのまま適用できます。その後、エージェントで新しいセッションを始めてください。Codex ではプロジェクトの信頼も必要です。

### 3. 使ってみる

エージェントには普段の言葉で頼めます。

- 「前回の引き継ぎ事項を探して」
- 「このリリース手順を覚えておいて」
- 「さっきのトークンに関する記憶を消して」

保存先の自動保存が On なら、利用者の発言と AI の応答も作業ログに残ります。1 回の実行だけ残したくないときは `MEMNIVE_NO_CAPTURE=1` を付けて起動します。**この変数は自動保存だけでなく Memnive の Hook 全体を止める**ため、人格の文脈と人格への保存、Antigravity CLI の会話とディレクトリの対応付けも止まります（[詳細](docs/guide/daily-use.md#1-回だけ-hook-を止める)）。

```sh
memnive status         # 状態を確認する
memnive dashboard      # Desktop アプリで記憶を見る
memnive --help         # コマンドの一覧を見る
```

## ベンチマーク

外部 API も Embedding も使わない既定構成で、日本語の合成コーパスを検索した結果です。

- 短い話題名での `search` は、根拠のある 15 課題すべてで根拠に届きました。
- 原文にない言い換えでは 6/15 でした。言い換えに強くするには、意味検索や知識グラフを使います。

限られた合成データでの測定であり、実運用の性能を保証するものではありません。条件、構成ごとの比較、再現手順は [benchmarks/README.md](benchmarks/README.md) にあります。

## ドキュメント

| 目的                                            | 読むもの                                                                                             |
| ----------------------------------------------- | ---------------------------------------------------------------------------------------------------- |
| 用語と、停止・忘却・削除の違いを知る            | [ユーザーガイド](docs/README.md)                                                                     |
| 導入して使い始める                              | [セットアップ](docs/guide/setup.md)                                                                  |
| 会話で使う、SKILL を呼ぶ、自動保存を調整する    | [日常の使い方](docs/guide/daily-use.md)                                                              |
| 人格と話す・人格を作る                          | [人格を使う](docs/guide/persona.md)・[人格を作る](docs/guide/persona-creation.md)                    |
| 複数のマシンや外部のクライアントから使う        | [別のマシンから使う](docs/guide/connections.md)                                                      |
| Dashboard、外部送信、履歴の取込み、バックアップ | [データと Provider](docs/guide/data-and-providers.md)                                                |
| CLI、更新、復旧、アンインストール、困ったとき   | [CLI とメンテナンス](docs/guide/cli-and-maintenance.md)                                              |
| MCP ツールと検索の仕様を調べる                  | [MCP インターフェースと検索仕様](docs/references/mcp-interface-and-search.md)                        |
| 開発する、内部仕様を調べる                      | [開発ガイド](docs/dev/development.md)・[人格・Relay・Hook の内部仕様](docs/dev/persona-internals.md) |

## ライセンス

[MIT License](LICENSE-MIT) または [Apache License, Version 2.0](LICENSE-APACHE) のいずれかを選択できます。
