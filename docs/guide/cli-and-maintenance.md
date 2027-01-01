# CLI とメンテナンス

シェルからの操作、Worker の設定、更新と復旧、利用の停止、困ったときの確認方法です。

すべてのコマンドは `memnive --help`、個別の引数は `memnive help <コマンド>` で確認できます。シェル補完は `memnive completion bash`（`zsh`・`fish` も可）で出力します。

## シェルから記憶を使う（`memnive tool`）

`memnive tool` は、MCP と同じ記憶ツールを JSON で呼び出す CLI です。MCP を使えないスクリプトやエージェントから、記憶を検索・保存できます。`memnive init` したディレクトリで実行します。

```sh
memnive tool list                # 使えるツールと引数のスキーマ
printf '%s\n' '{"action":"remember","content":"引き継ぎの確認を金曜に行う"}' | memnive tool call memory_write
memnive tool call memory_read --json '{"action":"search","query":"引き継ぎ"}'
```

- **本文は標準入力で渡してください。** `--json` に書くと、プロセスの一覧から見えたり、引数の長さの制限に当たったりします。
- **結果は標準出力の JSON です。** 成功は `ok: true` と終了コード `0`、失敗は `ok: false` と `1` です。コマンドの書き方自体を誤ると、標準エラー出力と終了コード `64` になります。形は共有契約の [`cui.ts`](../../contracts/src/cui.ts) にあります。
- **ツールごとの action と検索条件**は `memnive tool list` と [MCP インターフェースと検索仕様](../references/mcp-interface-and-search.md) を参照してください。

### 権限と人格

何も指定しなければ、今のディレクトリの設定に従います。`--dir` で別のディレクトリの設定を使えます。

`--read-scopes` や `--write-scopes` などで Scope を**1 つでも**指定すると、ディレクトリの権限は使わず、指定したものだけが有効になります。このとき、既定の人格も使いません。人格も使うなら `--persona` で明示してください。

> [!IMPORTANT]
> これらのフラグは、**エージェント自身に引数を選ばせる場合の安全境界にはなりません。** 権限を限るには、引数と環境変数を固定したラッパーを用意し、エージェントにはそれだけを実行させてください。

### 会話を送るクライアントを作る

HTTP 接続と同じく、`capture_turn`（人格なし）や `persona_turn`（人格あり）で会話を保存できます。手順は [HTTP で会話を保存する](connections.md#http-で会話を保存する) と共通です。

- 同じホームを複数のクライアントで使うなら、`conversationId` に `editor-42`、`chat-42` のような接頭辞を付けてください。同じ ID にすると会話が混ざります。
- 再送するときは、`--source`（出どころのタグ）も ID も変えないでください。変えると、同じ発言が二重に残ることがあります。

### 記憶を忘却する

下見と実行の 2 段階です。`ref` は、検索結果にある値に置き換えてください。

```sh
REF='検索結果で確かめた ref'
memnive tool call memory_forget --json "{\"action\":\"preview\",\"refs\":[\"$REF\"]}"
```

`structuredContent.items` で対象を確認し、`structuredContent.nextCalls[0].arguments` の JSON 全体を、そのまま `memnive tool call memory_forget` の標準入力に渡すと削除します。確認札の期限が切れたときや、対象が変わったときは、下見からやり直してください。消える範囲は [記憶を忘れさせる](daily-use.md#記憶を忘れさせる) を参照してください。

## Worker を操作する

Worker は、エージェント・CLI・Dashboard が使うときに自動で起動し、接続がなくなると約 30 秒で終了します。Dashboard を開いている間や、人格の学びが残っている間は動き続けます。普段は操作しなくて構いません。

```sh
memnive worker status     # 状態を見る（停止中でも起動しない）
memnive worker restart    # 今のシェルの環境変数を引き継いで起動し直す
memnive worker stop       # 止める。残った作業は次の起動時に再開する
memnive worker logs       # ログを見る
```

API キーなどの環境変数を変えたときは `restart` が必要です。`start` と `restart` で起動した Worker は、接続がなくなっても終了しません。

### Worker の動作設定

```sh
memnive config ls                          # 一覧
memnive config set waitHours 2 --dry-run   # 変更内容を確かめる
memnive config set waitHours 2
memnive config reset                       # 既定値に戻す（人格の設定は残る）
```

**`waitHours`**（既定 `1`、0 以上の整数、単位は時間）は、会話が落ち着いてから生成モデルを呼ぶまでの待ち時間です。**知識グラフの抽出と人格の学びの両方に効きます。**

| 対象             | 待ち始める時点                                                         |
| ---------------- | ---------------------------------------------------------------------- |
| 知識グラフの抽出 | 会話の中で、まだ処理していない最後の Memory を保存したとき             |
| 人格の学び       | その人格との最後の発言か応答。すべてのディレクトリと会話を通して数える |

話の途中で何度も呼ばず、ひとまとまりの会話として処理するために待ちます。早く反映したいなら短く、話が長く途切れがちなら長くします。`0` なら待ちません。同じ人格と話し続けている間は、学びも始まりません。

ほかの設定を変える目安は次のとおりです。

| 設定                         | 変える場面                                                                            |
| ---------------------------- | ------------------------------------------------------------------------------------- |
| `generationConcurrency`      | Provider のレート制限（HTTP 429）に当たるとき。既定の `4` から `2` などに下げる       |
| `personaFullContextInterval` | 長い会話で人格の口調が薄れるとき（[AI に届く文脈](persona.md#ai-に届く文脈)）         |
| `queryVectorCache`           | 検索語の Vector をメモリに残したくないとき。消すだけなら `memnive worker clear-cache` |

値の範囲と既定値の正本は [`documents.ts`](../../contracts/src/documents.ts) です。

## 更新する

```sh
memnive update --check      # 更新先を確認する
memnive update              # 最新安定版へ更新する
```

設定と記憶は引き継ぎます。登録済みの連携も現在の定義にそろえます。更新した後は、動作中のエージェントを再接続してください。`memnive serve --http` を使っている場合は、起動し直しも必要です。

版を指定するには `memnive update v1.2.3` のように書きます。古い版へは、明示したときだけ戻ります。

ソースから導入した場合は、`memnive update --local` で記録済みのチェックアウトからビルドし直します。`git pull` は行わないので、先に自分で更新してください。引数なしの `memnive update` を実行すると、配布版に切り替わります。

### 自動の更新確認を止める

配布版は、MCP サーバーの起動時に新しい版の有無を GitHub に問い合わせます。記憶は送りません。止めるには、環境変数 `MEMNIVE_NO_UPDATE_CHECK=1` を設定します。手動の `memnive update` は引き続き使えます。

### 連携を修復する

更新で警告が出たときや、MCP・Hook・SKILL などの設定が変わったり欠けたりしたときは、定義に戻します。

```sh
memnive connect ls                    # 連携の一覧
memnive install --refresh --dry-run   # 変わる部分を確認する
memnive install --refresh
```

自分で加えた変更は、先に退避してください。Antigravity CLI で Hook を `"enabled": false` にしている場合は、止めたままにします。設定ファイルの構文が壊れているときは、その連携だけを更新せずに警告します。

### ロールバックと復旧

```sh
memnive status                  # 現在の版と、復旧が必要かを確認する
memnive update --rollback       # 直前の版に戻す
memnive update --recover --yes  # 中断した入れ替えを元に戻す
```

- **ロールバックで戻るのは本体だけです。** 記憶や設定は更新前に戻りません。データも戻す可能性があるなら、更新前に[バックアップ](data-and-providers.md#バックアップと復元)を取ってください。
- 本体が欠けたり壊れたりしていて、中断の記録もないときは、同じ版の[インストーラー](setup.md#1-本体をインストールする)をもう一度実行します。
- `--data-home` を使っている場合、0.2.1 以前へは戻せません。これらの版は保存先の記録を読めず、ホーム側のデータを使おうとするためです。
- `memnive remote` を使っている場合は、先に[接続を解除](connections.md#困りやすいところ)してください。

## 利用を止める

### プロジェクトでの利用を止める（`memnive uninit`）

```sh
cd /path/to/project   # 止めたいプロジェクトに置き換える
memnive uninit
```

このディレクトリと、独自に `init` していない配下で、作業の記憶と人格の両方が止まります。`--persona` などで明示した人格も働きません。保存済みの記憶と、エージェントの連携は残ります。`memnive init` で再開できます。

Codex は再起動してください。Claude Code と Antigravity CLI では、Hook は次の発言から止まり、MCP は新しいセッションから止まります。Gemini CLI は新しいセッションから止まります。

### Memnive をアンインストールする（`memnive uninstall`）

```sh
memnive uninstall --dry-run   # 削除予定を確認する
memnive uninstall
```

対話では、次の 3 つから選びます。Enter だけなら何も変更しません。

- **Cancel**: 中止します。
- **Uninstall and keep data**: 本体と連携を外し、記憶と設定を残します。入れ直せば、また使えます。
- **Uninstall and delete all data**: 記憶と設定も消します。

> [!CAUTION]
> **データの削除は元に戻せません。** `memnive uninstall --purge` も同じく、設定・DB・鍵・**バックアップ**・ログを、控えを取らずに消します。`--yes` を付けると確認もしません。バックアップは同じフォルダにあり、復元に必要な鍵も一緒に消えます。残したい記憶は、先に [JSONL で書き出して](data-and-providers.md#scope-ごとに書き出す取り込む)別の場所に置いてください。JSONL に人格の記憶は入りません。

- 残したデータは、後から `~/.memnive/` を消せば削除できます。`--data-home` を使っていた場合は、指定先の `.memnive/` と、場所の記録 `~/.memnive/location.v1.json` を消します。
- 手で編集した Hook・MCP 接続・SKILL などは、消さずに警告します。
- `claude` コマンドが見つからないと、Claude Code の MCP 接続が残ります。`claude mcp remove memnive --scope user` で消してください。
- 動作中のエージェントが起動した MCP サーバーは、そのセッションを閉じるまで動き続けます。

## 困ったとき

まず `memnive status --diagnose` を実行してください。DB の場所、連携の変更や欠落、Hook の警告をまとめて確認できます。

| 状況                                 | 確認と対処                                                                                                                                                                                                                           |
| ------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| **エージェントが記憶を使えない**     | そのディレクトリで `memnive init` したか、その後に再接続したかを確かめる。Codex ではプロジェクトの信頼も必要。`memnive connect test codex` などで接続を試す                                                                          |
| **会話が自動保存されない**           | `memnive admin scope ls` の `CAPTURE` が `yes` かを見る。`MEMNIVE_NO_CAPTURE` が設定されていないかも確かめる。Hook が無効なら、Claude Code は `disableAllHooks`、Gemini CLI は `hooksConfig`、Antigravity CLI は `/hooks` を確認する |
| **人格が働かない**                   | `memnive persona status` で選択と理由を見る。`uninit` した場所や、`MEMNIVE_NO_CAPTURE=1` の実行では働かない                                                                                                                          |
| **言い換えると記憶が見つからない**   | 既定では語の一致で探す。元の会話にありそうな語で頼むか、[Embedding を設定する](data-and-providers.md#provider-を設定する)                                                                                                            |
| **知識が作られない**                 | Scope に生成を許可したか、[`waitHours`](#worker-の動作設定) が過ぎたかを確かめる。`memnive admin work status` で止まった理由を見る。`EMBEDDING_REQUIRED` なら Embedding の選択と許可も必要                                           |
| **Provider に接続できない**          | `memnive provider ls` でキーの状態、`memnive provider test` に ID を渡して接続を確かめる。環境変数を変えたら `memnive worker restart` を実行する                                                                                     |
| **サーバーにつながらない**           | 端末の `memnive status` の `Upstream` を見る。`unreachable` ならサーバーの起動・ホスト名・ポート・ファイアウォール、`incompatible` なら両方の版を確かめる。`rejected` なら `remote leave` の後に登録し直す                           |
| **設定が変更されていると警告される** | [連携を修復する](#連携を修復する)                                                                                                                                                                                                    |
| **Desktop アプリが開かない**         | `memnive dashboard --http` を使い、ブラウザで開く                                                                                                                                                                                    |
| **忘れたはずの記憶が出てくる**       | [復元や再取込みで戻った](../README.md#保存送信停止忘却削除の違い)か、作業ログ・覚え書きなど別の場所に残っている。`memnive-forget` で探し直す                                                                                         |

エラーコードの意味は [MCP インターフェースと検索仕様](../references/mcp-interface-and-search.md) を参照してください。

## 旧版からの移行

新しく導入した場合、この節は不要です。

**v0.1.1 から更新するとき**

- v0.1.1 に戻して復元できる控えが必要なら、**更新前に** `memnive admin backup create` を実行します。
- `psynive-` に 32 桁の小文字 16 進数が続く名前の作業用 Scope があれば、更新前に改名してください。人格専用の予約名です。
- 更新は `memnive update` だけで済みます。`init` のやり直しは要りません。Gemini CLI の自動保存を使うなら、更新後に `memnive connect update gemini --add-component hook` を実行します。
- `memnive call` は廃止しました。記憶の操作は `memnive tool call`、`export` と `topic.rebuild` は `memnive serve --admin` の `memory_admin` を使います。

**v0.1.1 へ戻すとき**

- 先に `memnive remote` の構成を解除します。ほかに v0.1.1 で読めない設定があると、入れ替える前に止まり、解除のコマンドを表示します。
- v0.2.0 以降のバックアップは、v0.1.1 では `corrupt` と表示されます。壊れてはいないので、消さずに残してください。
- 人格専用の Scope は、人格を外しても DB に残り、v0.1.1 では作業用 Scope と区別されません。

**DB だけの古いバックアップ（v1、`database`）を復元するとき**

人格があるホームでは、すべての人格を退避することに同意した場合だけ復元できます。`BACKUP_ID` は `memnive admin backup ls` で確かめた値に置き換えてください。

```sh
BACKUP_ID='一覧で確かめた ID'
memnive admin backup restore "$BACKUP_ID" --discard-personas --dry-run
memnive admin backup restore "$BACKUP_ID" --discard-personas
```

人格の選択と許可も消えます。復元に失敗しても、退避した人格は自動では戻りません。人格を残したいなら、先に[現在の形式でバックアップ](data-and-providers.md#バックアップと復元)を取ってください。復元が保留のまま進まないときは、`memnive admin backup restore --abandon` で取りやめられます。
