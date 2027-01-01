# エージェント連携

Hook はホストのイベントに応じて文脈を渡し、会話を保存します。SKILL は利用者が名前で呼び出す定型手順です。導入は[ユーザーガイド](../README.md)、Hook を使わない HTTP MCP と `memnive tool` の連携は[会話の保存](conversation-capture.md)を参照してください。

## Hook

利用者の発言時に人格の文脈や保存の促しを返し、最終応答時に人格のターンを完成させます。作業ログは発言と応答を別々に受け付けます。各ホストの違いは、発言と応答を同じターンに結び付ける方法と、忘却を検出するタイミングです。

| ホスト          | 発言 → 応答                     | ターンの識別と注意点                                                                                            | 忘却の検出                          |
| --------------- | ------------------------------- | --------------------------------------------------------------------------------------------------------------- | ----------------------------------- |
| Codex           | `UserPromptSubmit` → `Stop`     | `turn_id`。作業権限は app-server の `config/read` で現在地の実効設定を確認                                      | `PreToolUse`・`PostToolUse`         |
| Claude Code     | `UserPromptSubmit` → `Stop`     | `prompt_id`。起点は `CLAUDE_PROJECT_DIR` の実パス。タスク完了通知だけの発言は除外                               | `PostToolUse`・`PostToolUseFailure` |
| Gemini CLI      | `BeforeAgent` → `AfterAgent`    | `session_id` と `cwd` ごとに進行中の 1 ターンを記録し、元の発言も照合                                           | 許可確認前の `BeforeTool`           |
| Antigravity CLI | 初回の `PreInvocation` → `Stop` | `transcript_full.jsonl` から発言と応答を読み、発言の `step_index` を使用。会話とディレクトリの対応も MCP に提供 | `PreToolUse`・`PostToolUse`         |

Codex 以外の 3 ホストは最も近い祖先ディレクトリの設定を使います。Gemini CLI では参照ファイルの展開部分を除き、空応答に対するホスト自身の再送を無視します。同じ場所・会話での並行実行や途中のセッション ID 変更で対応が外れると、応答の保存や忘却ターンの除外に失敗することがあります。入力の判定は [hook/](../../crates/memnive/src/hook) にあります。

### 除外条件と保存先

- **`MEMNIVE_NO_CAPTURE=1` は Hook 全体を早期終了します。** [入口の判定](../../crates/memnive/src/cli_personal.rs)は値が厳密に `1` の場合に働きます。人格の文脈提供・ターン保存、保存の促し、忘却印、Antigravity CLI の会話とディレクトリの対応付けも止まります。MCP は動き続けますが、会話の対応が分からず権限を解決できない場合があります。
- 作業ログだけを止めるには原文用 Scope の自動保存を Off にします。未設定や Off でも、有効な人格の文脈提供とターン保存は続きます。原文用 Scope は読取 Scope に含めます。
- サブエージェント、委任された Codex の会話、Antigravity CLI の同一ターンの 2 回目以降の `PreInvocation` は除外します。空の最終応答は保存しませんが、忘却印があれば終了を反映します。

作業ログは秘密情報をマスクしてから署名付きで待機領域に置きます。Worker は取り込み時にも権限・保存先・忘却印を確認します。自動保存を Off にすると待機中の原文もその作業ログには書きません。設定変更は次の発言から反映され、再接続は不要です。

### 忘却ターンとの連携

Memnive の `memory_forget` と Psynive の `forget_search`・`forget` を検出すると、発言カウントをリセットします。忘却を頼んだ会話自体が保存されるのを防ぐため、対象ターンに忘却印を付けて後続の応答も除外します。事前に印が付いた場合はツールが失敗・取消しになっても除外します。すでに保存した作業ログは Worker の次の巡回で削除します。以前の記録の削除には別途[忘却の下見と確認](mcp-interface-and-search.md#忘却)が必要です。

Gemini CLI でターンを特定できない場合は推測せず、理由を拒否統計に残します。この場合、除外は保証されません。

### 出力形式と診断

[Hook の出力](../../crates/memnive/src/hook.rs)は通常 `additionalContext`、Antigravity CLI では `injectSteps` の `systemMessage` で文脈と促しを渡します。`{}` は追加文脈がないことを示し、保存成功の確認には使えません。Worker への保存通知は接続に最大 2 秒を使い、保存完了を待ちません。待機件数は `memnive status`、拒否理由と件数・最終時刻は `memnive status --diagnose --json` で確認します。人格の文脈取得と配送の詳細は[内部仕様](../dev/persona-internals.md)を参照してください。

### 知識の保存の促し

自動保存が On で知識用の既定の保存先があれば、同じ会話で利用者の発言が待機領域に 3 回入った時点以降、最初に条件を満たす発言で保存を促します。促しを出したとき、忘却ツールのイベントを受けたとき、または `memory_write` の成功を検出したときに数え直します。学びの方向の変更は数え直しの対象外です。

忘却印などで発言が待機領域に入らなければ促しません。Codex で直接実行を確認できないときも促しを抑えます。判定は [hook.rs](../../crates/memnive/src/hook.rs)、カウントは [nudge.rs](../../crates/memnive/src/capture/nudge.rs) を参照してください。

### 自分から保存する基準

作業ログと、次回の判断に使う知識は目的が違います。自発的に `memory_write remember` で残すのは、次のすべてを満たすものだけです。

- セッションを越えて有効である。
- 将来の判断や行動に影響する。
- この利用者・Scope・作業フォルダに固有である。
- コード・文書・Git 履歴から復元しにくい。

迷うものは省きます。決定には理由を、教訓には避け方を添え、発言者ごとにまとめて作業用 Scope に保存します。明示的な保存依頼にはこの 4 条件を適用しません。人格の覚え書きは、人格に対して継続的な希望やその変更・撤回を明示された場合だけ使います。宛先が曖昧なら作業用 Scope を使います。MCP の指示、導入時の利用指示、保存 SKILL、Hook の促しに共通する正本は [lib.rs の `save_criteria!`](../../crates/memnive/src/lib.rs) です。

## SKILL

計 7 種です。Codex では `$memnive-*`、Claude Code と Antigravity CLI では `/memnive-*` で呼び出します。Gemini CLI 向けには配置しません。配置と記憶用の手順は [skills.rs](../../crates/memnive/src/integration/skills.rs)、人格用の手順と資料は [skills/](../../crates/memnive/src/integration/skills) が正本です。

### 記憶用 5 種

最初に `memory_read` の `session` で権限を確認します。必要な Scope がなければそこで止めます。

| SKILL             | 用途                                   | 必要な Scope                              | 主な MCP ツール                                         |
| ----------------- | -------------------------------------- | ----------------------------------------- | ------------------------------------------------------- |
| `memnive-recall`  | 話題から決定や根拠をたどる             | 読取 Scope                                | `memory_read`（`search`・`sources`・`find`・`context`） |
| `memnive-resume`  | 直近の作業を再開する                   | 読取 Scope                                | `memory_read`（`recent`・`remembered`）                 |
| `memnive-save`    | 後で使う知識を残す                     | 書込 Scope                                | `memory_write`（`remember`）                            |
| `memnive-forget`  | 対象と影響を確認して忘れる             | 書込 Scope または原文用 Scope             | `memory_read`・`memory_forget`（`preview`・`execute`）  |
| `memnive-compact` | 要約と削除対象を確認して知識を整理する | 作業用の書込 Scope 1 つ。覚え書きは対象外 | `memory_read`・`memory_write`・`memory_forget`          |

### 人格用 2 種

どちらも利用者の明示的な呼出しでローカルの管理 CLI を使います。MCP ツールは使いません。アイコンは人格を作った後に決め、既存のキャラクターでは利用者が望めば Web から候補の画像を取ってきます。資料を読む前に開始場所で `memnive persona status --json` を実行し、会話の保存先を確認します。リモート端末では進めません。

| SKILL                                                                                                   | 用途                             | 前提                                 | 主な管理 CLI                                                                  |
| ------------------------------------------------------------------------------------------------------- | -------------------------------- | ------------------------------------ | ----------------------------------------------------------------------------- |
| [`memnive-create-persona`](../../crates/memnive/src/integration/skills/memnive-create-persona/SKILL.md) | 新しい人格を作る                 | 作者と Seed・背景の内容を確認        | `memnive persona create`・`memnive persona icon set`                          |
| [`memnive-fork-persona`](../../crates/memnive/src/integration/skills/memnive-fork-persona/SKILL.md)     | 既存の人格から独立した人格を作る | 手元の元人格と、利用を許可された資料 | `memnive persona fork-source`・`memnive persona fork`・`memnive persona icon` |

### 人格のアイコン

| 操作           | ローカルの管理 CLI                                                                 |
| -------------- | ---------------------------------------------------------------------------------- |
| 作成時に登録   | `memnive persona create <ID> --seed <FILE> [--backgrounds <FILE>] [--icon <FILE>]` |
| 登録・差し替え | `memnive persona icon set <ID> <FILE>`                                             |
| 取り外し       | `memnive persona icon clear <ID>`                                                  |
| 分岐時にコピー | `memnive persona fork <SOURCE> <ID> --seed <FILE> --copy-icon`                     |

各コマンドで `--dry-run` は下見、`--yes` は確認なしの実行、`--json` は JSON 出力です。作成の下見には、元画像の形式、バイト数、SHA-256、保存後のバイト数が出ます。中断した作成を再開するには、画像も含めて同じ入力を指定します。分岐で `--copy-icon` を省くと、新しい人格にアイコンは付きません。元のアイコンが変わったときに再度の下見が必要なのは、コピーを指定した場合だけです。

`persona list` の各人格と `persona icon set`・`persona icon clear` の結果には、`--json` でも画像データを含めません。`hasIcon` はアイコンがあれば `true`、なければ `false` です。更新の下見では変更後の値を返します。

使えるのは静止画の PNG、JPEG、WebP です。ファイルの中身で判別します。上限は 3 MiB、縦横それぞれ 4,096 ピクセルです。EXIF の向きに合わせ、縦横比を保って拡大・縮小し、中央の 128 × 128 ピクセルを RGBA 画像として切り出します。`persona.db` に保存するのはメタデータを除いた 96 KiB 以下の PNG です。一体バックアップには含まれます。人格のテンプレートには含まれません。

`admin.persona.icon.update` はローカルの `global-admin` 専用です。`memnive remote` でつないだ端末では、`persona list` でサーバー上のアイコンの有無を確認できます。変更はサーバー側で行います。
