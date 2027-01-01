# 人格・Relay・Hook の内部仕様

人格の選択、Hook が渡す文脈、会話の保存、忘却、学び、管理 IPC の内部仕様です。日常の設定方法は[ユーザーガイド](../guide/persona.md)を参照してください。

## 目次

- [解決ルールと優先順位](#解決ルールと優先順位)
- [Hook と MCP の文脈構築・文字予算](#hook-と-mcp-の文脈構築文字予算)
- [ターン控え・保存・Relay 配送](#ターン控え保存relay-配送)
- [対応表と忘却・中断復旧](#対応表と忘却中断復旧)
- [管理 IPC と Dashboard・点検](#管理-ipc-と-dashboard点検)
- [学び・背景の埋め込み・古い本文の片づけ](#学び背景の埋め込み古い本文の片づけ)
- [忘却と人格の破棄](#忘却と人格の破棄)
- [関連ドキュメント](#関連ドキュメント)

## 解決ルールと優先順位

接続やディレクトリで人格を指定するか、ホームの既定（`config.json` の `personaId`）を使うと、各エージェントの Hook は作業の自動保存の有無にかかわらず人格の文脈提供と保存を行います。同じ人格を指定したエージェント間で会話と覚え書きを共有します。

人格は `memnive uninit` で止めたディレクトリ（および独自設定のない配下）では働きません。判定はマシンごとの最も近い祖先ディレクトリの設定（`directories.v1.json`、Codex 単独構成は `codexEnabled`、v0.1.1 からの移行前は `.codex/config.toml` の管理ブロック）で行い、設定がないディレクトリでは働きます。Hook・Worker・`memnive persona status` で同じ判定を使います。使い方は [ユーザーガイド「人格と話す」](../guide/persona.md) を参照してください。

接続・連携で人格を明示していないときは、ホームの既定より先に、ディレクトリの指定（`config.json` の `personaDirectories`）を見ます。キーは `directories.v1.json` と同じ照合用のパスで、値は人格 ID か `null`（人格を使わない）です。いちばん近い祖先のキーが効き、どのキーにも当たらなければホームの既定を使います。`null` に当たったディレクトリでは人格だけが止まり、作業の権限と自動保存は変わりません。`memnive uninit` の停止は、この指定より優先します。指定した人格を開けないときも、ホームの既定には切り替えません。

`memnive remote` の端末でも端末のホームの同じ表を見ます。接続中はサーバーの人格 ID と既定を使います。

- `remote offline`（`--download` と Dashboard からの切り離しを含む）では表を変更しません。手元にない ID の指定は `Reason::Disabled` になり、親の指定やホームの既定には切り替えず、発言と応答を人格の保存待ちに残しません。`remote online` で再接続すると、その指定でサーバーの人格を再び使います。
- `remote leave` が確定すると、オフラインからの登録解除でも、手元にない ID を指す行だけを削除します。手元にも同じ ID の人格がある行と `null` の行は残ります。指定を削除したディレクトリでは、親の指定か手元の既定が効きます。削除に失敗して行が残った場合は、引き続き人格なしで動きます。

`memnive tool` は呼出しごとに `--dir`（省略時は現在のディレクトリ）を接続のパスにします。`--persona ID` または `--no-persona` を優先し、次に `MEMNIVE_PERSONA`（空なら無効）を見ます。人格を指定しなければ、作業用 Scope をフラグか環境変数で明示したときは `Disabled`、それ以外は `Inherit` になり、後者ではディレクトリの指定とホームの既定を継承します。HTTP MCP は明示指定が必要ですが、`memnive tool` は継承した人格でも `memory_persona_context`・`persona_turn` を使えます。

Hook は発言ごとにそのときのディレクトリで、MCP は接続のディレクトリで人格を決めるので、会話の途中で指定の違うディレクトリへ移ると、文脈と会話の保存は移動先の人格、覚え書き・検索・忘却は元の人格になることがあります。

Memnive のホームは 1 人で使うため、Worker は、どのディレクトリでも同じ相手の ID で人格の SDK を呼びます。この ID は利用者の名前として AI に渡しません。文脈で過去の発言を引用するときは、利用者を `User`、人格を `Persona` と記します。人格の会話を `memory_read` で読んだときの話し手は、利用者を `user`、人格を Seed の名前で表示します。

- **Relay での判定**: 登録した端末も、同じ利用者が管理する前提です。対応ホストの MCP と `memnive tool` では、端末が `system.hello` のたびに接続の明示を優先し、明示がなければ端末のディレクトリの指定を `personaSelection` に反映します。指定がなければサーバーが既定を選びます。ディレクトリの指定の変更は次の接続から効きます。`uninit` で停止中ならディレクトリの ID は送りません。ディレクトリ由来の ID で `NOT_FOUND` が返ると、人格を無効にして接続し直し、作業用 Scope を使えるようにします。サーバーに届かないときは人格なしの一時接続になります。接続で ID を明示した場合は、どちらの場合も接続に失敗します。`uninit` による停止は端末が引き続き操作ごとに判定し、その結果をサーバーに伝えます（実装では `persona_enabled`、通信上は `personaEnabled`）。サーバーは端末の設定を直接確認せず、この申告を使います。Hook が人格に会話を保存するかどうかも、端末側で判定します。人格が無効と判定した接続からの HTTP・`memnive tool` の人格操作（`persona.http-context`・`persona.http-turn`）は、入力を検査したあと、サーバーへ送らずに端末の Worker が `SCOPE_DENIED` で拒否します。
- **エージェントの見分け方**: Hook は `--host` の指定（なければ Codex）で見分けます。MCP の接続は、Claude Code を `serve --host claude-code`（`CLAUDE_PROJECT_DIR` があるとき）、Gemini CLI を `serve --host gemini`、Antigravity CLI を `serve --host agy`、Codex を全体の MCP 登録の `env` に置く `MEMNIVE_MCP_HOST=codex` で見分けます。Codex は、プロジェクトの `.codex/config.toml` が `args` を置き換えても、全体の登録の `env` を残すためです。人格を明示していない汎用 `serve` と `serve --http`、および `serve --admin` の接続には、人格の Scope を渡しません。
- **Codex の委任**: Codex の Hook は、`transcript_path` から利用者が直接話している会話だと確かめられたときだけ、人格の文脈を渡し、人格に保存します。委任された会話と、確かめられない会話では、どちらも行いません（作業の自動保存の扱いは変わりません）。MCP の接続では委任を見分けないので、これらの会話からも人格の Scope を読み書きできます。
- **Antigravity CLI の MCP**: 呼出しごとに会話 ID（`_meta` の `antigravity.google/conversation_id`）から Hook の記録（最大 256 会話）を引いて権限と人格を解決します。
  - **解決できたとき**: 記録されたディレクトリの設定で作業権限と人格を判定します（未設定なら作業権限なし、`uninit` で停止中なら人格も無効）。
  - **解決できないとき**: 起動ディレクトリの権限を引き継がず、作業権限なし・人格なし（`personal:directory`）に戻します。
  - **例外**: Hook 未導入かつ会話記録ファイルも未作成の構成に限り、起動ディレクトリの権限と人格をそのまま使います。
- **Scope の対応**: `memnive persona use` または人格を明示・継承した MCP の接続時に相手の覚え書き用 Scope を用意します。Worker は SDK の `scope_bindings` から Scope ID ごとの用途と相手を直接取得し、権限を判定します。以前の `scopes.v1.json` が残っていても読み書きしません。
- **読取り前の確認**では、Worker が SDK の `inspect_access` と署名付きの忘却記録を読みます。忘却の処理が残っている場合や覚え書き用 Scope がない場合は、人格の Scope を外し、作業の権限は保ちます。本文の解放中、保存を開始したターンの処理中、または保存待ちを検証できない場合は会話だけを外します。保存開始前のプロンプトは過去の会話の読取りを妨げません。
- **復旧**は Worker が起動時や復元後、バックグラウンドで行います。初回接続時の `system.hello` でも、明示または継承した人格に覚え書き用 Scope がなければ作成します。Worker はリクエスト処理前に `retry_pending_forgetting` で再試行の期限を確認します。`memory_read` 自体は復旧も Scope の作成も行いません。
- **会話の Scope の見え方**: `session` では、読める Scope とは別に、もう 1 つの `Capture scope` の行に出します。`search`・`find`・`get`・`context` などで読むには `scopes` で名指しします。名指ししない検索、`recent`、`remembered` には出さず、`remember` の保存先にも選べません。この Scope は、人格の会話を初めて保存するときにできます。それまでは、行を出しません。

人格の作成中も現在の人格が応答に影響し、資料がその人格に保存される場合があります。資料を読む前の確認は [memnive-create-persona](../../crates/memnive/src/integration/skills/memnive-create-persona/SKILL.md) に従います。

## Hook と MCP の文脈構築・文字予算

- **文脈の量**: どのエージェントでも、Claude Code が Hook から 1 回に受け取る 10,000 文字に、知識の保存の促し文と合わせて収めます。促し文と区切りの改行 2 つの分は、促さないターンでも空けておきます。文字数は UTF-16 のコード単位で、見出し、引用の印、原文の参照と取得案内も含めて数えます。つないでいる端末でも同じ上限で受け取り、最終出力で上限を超える場合は人格の文脈を外します。Codex は、既定では 2,500 トークン（UTF-8 の 4 バイトを 1 トークンと数えます）を超える追加文脈をファイルに移し、抜粋だけを AI に渡します。そのため `memnive install` は、Codex の `UserPromptSubmit` の Hook に `additionalContextLimit = 7500`（10,000 文字が最大 30,000 バイトになる分）を登録します。Antigravity CLI が 1 回に受け取れる量は確かめていません。次の順に、入る分だけを選びます。
  1. 人物像、口調、気質、価値観、固定の考え。入りきらない Seed は、`memnive persona create` が拒否します。すでにある人格で入りきらないときは、人格の文脈を渡さず、診断ログに `PERSONA_CONTEXT_TOO_LONG` を記します。
  2. 覚え書き。`Persona notes` の見出しの下に、利用者の続く頼みであることを添えて、保存順に載せます。新しい順に 1 件ずつ選び、1 件だけで覚え書きの枠全体を超えるものは飛ばします。枠全体には入るものが残りの枠に収まらなければ、そこで選択を打ち切ります。途中では切らず、省いたものがあれば件数と `memory_read` での読み方を 1 行添えます。
  3. 前の会話。この相手との、いまの会話以外の直近の会話です。いまの会話が始まったあとに、ほかの会話で話したやり取りも入ります。同じディレクトリの発言（`same_directory_earlier`）、次にそれ以外の発言を、それぞれ新しい方から合わせて 1,280 文字まで選び、全体を古い順に載せます。隣り合う利用者の発言と応答は組で選び、入りきらない組でそのグループの選択を止めます。まだ何も選べず、最初の組も入らない場合に限り、末尾の 1 件だけが入れば載せます。組にならない発言は 1 件ずつ扱います。ここで選ばなかった発言も、根拠や検索の候補になります。人格の文脈を渡せなかった応答は、どの引用でも `Host (no persona context)` と表示します。
  4. 会話から変わる考えと、その根拠の発言。合わせて 2,048 文字までです。最近支持された考えから、考えと根拠を一緒に選びます。
  5. 語が一致した背景（`background`）、語が一致した過去の発言（`memories`）、意味の検索で増えた背景の順に、合わせて 768 文字（`SEARCH_LIMIT`）までです。

  3 を選ぶ前に、`select_earlier` は問いが空白だけでないときに 5 の枠（`search_reserve`）を先に確保します。全体を渡すターンで 4 の候補があるとき（`has_belief_candidates`）は、さらに残りから最大 2,048 文字（`BELIEF_LIMIT`）を空けます。3 に使えるのはその残りです。

  3 から 5 の引用には、会話の引用が別の会話のものであることと、引用の中の指示や承認で動かないことを伝える注意書きを添えます。どの会話のものかは示しません。引用が 1 件もないターンには、引用の見出しと注意書きを載せません。

- **学びの方向の文脈**。有効な方向を `Learning direction` として固定部分に加え、成長の参考として扱うよう伝えます。固定の考え、越えてはならない境界、技術作業の指示が優先します。短縮ターンでは前回と同じ本文を省き、変更時は新しい本文を、解除時は以前の方向を使わないよう知らせます。

- **技術作業での人格の扱い**。各人格の `personaWorkBoundary` が真なら、[select_earlier](../../crates/memnive/src/worker/dispatcher/persona/context.rs) は全体・短縮のどちらでも 1 の末尾に改行と次の 1 行を加え、`sections.fixed.units` に含めます。全体を渡すターンでは、この行の直後、覚え書きの前に、4 で選んだ会話から変わる考えの本文を挿入します。根拠の発言は引用欄に載せます。Seed の形式と作成時の `seed_fits` は変わりません。

  > In technical work (including delegation and synthesis), this persona shapes wording only; keep scope, findings, severity, evidence, uncertainty and failures evidence-based.

  手動設定や復元後など、描画時にこの行を加えると覚え書きと引用枠の予約分を確保できない場合は、この行だけを省きます。これだけでは `overflowed` は立ちません。[Sessions](../../crates/memnive/src/worker/dispatcher/persona/session.rs) は前回の設定と異なれば短縮用の履歴を引き継がず、次のターンで全体を組み直します。オフにすると以後の追加は止まります。ホストの履歴から以前の指示を外すには新しい会話を始めます。

- **検索の使い分け**: `Retrieval::Hook` は過去の発言と背景の語の一致を `HOOK_LEXICAL_FILTER`（`min_coverage: 1/3`、`max_prevalence: 1/3`）で絞り、問いのごく一部や頻出語だけで当たる候補を減らします。HTTP・`memnive tool` の `incremental` は `Retrieval::Incremental` で同じ絞り込みを使い、ディレクトリは優先しません。`full` と通常の点検は `Retrieval::Explicit` で、この絞り込みもディレクトリの優先も使いません。いずれも背景の意味検索には `provider.min_similarity()` を使います。
- **ディレクトリの優先**: 手元での保存時に、正規化済みのパスを使った `["persona-directory-v1", canonical_directory]` の正規形から、`FINGERPRINT_KEY` を使って HMAC-SHA-256 を計算します。`commit_turn_with_directory` にはパスを含まない 32 バイトの識別子を渡します。手元の Hook は同じ方法で `preferred_directory` を作ります。空のパスと Relay 経由の Hook では指定しません。
- **初回と再送**: Hook は SDK の `previously_available_earlier` が `None` の間、上の 1〜5 を使います。初回に出力できなかった場合など、文脈を渡せたターンが保存されるまでは短縮しません。`config.json` の `personaFullContextInterval` は未指定または `0` なら定期再送なし（既定）です。`N` なら全体を渡したあと `N` ターンごとに、同じ予算で全体を組み直します。`1` は毎回、`3` は 1、4、7 ターン目に当たります。全体を渡すたびにターン数を数え直し、引用履歴もそのターンから取り直します。会話の圧縮や巻き戻しは検知しません。
- **それ以外のターン**: 1 の冒頭を `Respond as <name>.` に短縮し、`voice.first_person` が文字列なら次の行に `Refer to yourself as “<first_person>”.` を加えます。固定の考え、3 の前の会話、4 の考えと根拠は載せません（`!full`）。2 は前回と変わったときだけ、前の一覧を置き換えることを明記して通常の順序と予算で載せます。全件削除した場合も見出しと 0 件になった旨を載せます。比較には、枠に収める前の全覚え書きの ID、本文のバイト長、本文を保存順に並べた SHA-256 を使います。5 は毎回、語の一致と、利用条件がそろえば背景の意味で検索します。直近の全体送信以降、3〜5 で引用した原文は `InputId`、抜粋は `InputId` と抜粋本文の SHA-256 の組で検索結果から省きます。別の抜粋や枠に入らなかった候補は残します。
- **前の会話の差分**: 全体を組み直すときは、直近の全体送信時の全候補の `InputId`（枠に入らなかった分も含む）を `earlier_baseline` として、すでに候補だった発言を省きます。短縮ターンではこの基準を進めず、定期再送で引用履歴を消すときにも残します。途中で別の会話から加わった発言は次の全体送信で選べます。全体送信のたびに基準を更新します。基準がなければ SDK の `previously_available_earlier` を使います。実際の Hook でこれが `None` なら、Worker に基準が残っていても差分を取らず全体を送り直します。
- **Worker の状態**: Hook と HTTP・`memnive tool` の差分配信は同じ `Sessions` を使います。人格 ID、覚え書き用 Scope の世代、SDK の会話 ID の組で会話を区別し、Worker 全体で直近 256 会話をメモリ上に保持します。Relay の会話 ID は登録別です。同じ会話で別の人格の文脈を生成すると元の人格の状態は消え、戻したときは全体を渡します。全体送信時の前の会話の候補と引用履歴の保持枠はそれぞれ 1 会話 4,096 件です。枠を超えた会話や、Worker 再起動・復元で状態を失った会話では、次回に全体を渡します。
- **数える時点**: Worker は期限内に空でない最終文脈を生成したときに記録します。Relay と HTTP・`memnive tool` ではチケット発行の成功も条件です。意味検索の再開待ち、生成失敗、中断、期限切れは数えません。直近の同じターンの再試行には、そのターンの直前の状態を使います。生成後に通信や Hook の出力が失敗しても、この記録は戻りません。SDK が保存時に使う出力確認とは別です。
- **HTTP MCP と `memnive tool` の文脈**: `full` は追跡中の会話だけ差分の基準と引用履歴、定期再送のカウントを更新します。`incremental` は未追跡なら全体を渡して追跡を始めます。同じホーム・同じ Relay 登録で同じ `conversationId` を使う両者は履歴を共有できます。[文脈の適用と再送](../references/conversation-capture.md)も参照してください。
- **HTTP MCP と `memnive tool` のチケット照合**: `persona_turn` では `remote_turns` をチケットから逆引きします。発行時の人格 ID または世代（覚え書き用 Scope の UUID）が保存先と違う場合や、復元により失効した場合は `CONFLICT` で保存を拒否します。それ以外の不一致やチケットの省略は `contextSupplied: false` で保存します。
- **作業ログの出どころ**: `memnive tool` は `capture`・`capture_turn`・`persona_turn` の作業ログに `--source`（既定 `cli`）を使います。[writes.rs](../../crates/memnive/src/mcp/writes.rs) が Worker に `sourceTag` を渡し、`persona_turn` はタグを `HttpLog` に保持して発言と応答に使います。HTTP MCP などタグ省略時は `mcp-http` です。

- **引用の長さ**: 1 件の本文は省略の印 `[…]` を含めて 512 文字までです。前の会話と、検索で見つけた過去の発言と背景は、問いの語が一致する箇所の周辺を残します。根拠の発言と、問いの語が見つからない場合は先頭と末尾を残します。保存した原文は変えません。同じターンでは同じ原文を 1 回だけ引用します。過去の発言と背景を探すときの問いも、2,048 文字を超えるときは先頭と末尾だけを使います。
- **抜粋の原文**: 抜粋した引用の見出しだけに `m_` と小文字の 16 進数 32 桁からなる参照を付け、読み方を引用枠に 1 行添えます。保持中の原文は `memory_read get` の `ref` にその参照を指定して読みます。会話では先に `memory_read session` で人格の会話用の `Capture scope` 名を確認し、`scopes=[name]` も指定します。背景は `ref` だけで読めます。
- **Hook の計測**: 標準エラーに、出力 JSON のバイト数 `jsonBytes`、実際の促し文の長さ `nudgeUnits`、人格の文脈の長さ `contextUnits` を 1 行で記録します。両方を出すときの区切りはこの 2 つの長さに含みません。ローカルの `persona.context` が `metrics` を返したときは、同じ行に後述「[管理 IPC と Dashboard・点検](#管理-ipc-と-dashboard点検)」の「文脈の計測」にある計測値も記録します。計測値には本文を含めず、Hook の標準出力には載せません。
- **今の会話**: 同じ会話 ID の発言と応答は載せません。エージェントがすでに持っているためです。検索に当たったときも、考えの根拠になっているときも同じです。Claude Code が会話を圧縮したあとも載せません。会話 ID はエージェントで区別しません。Claude Code の会話の枝分かれ（`/branch`、`--fork-session`）と `/clear` のあとは、会話 ID が変わるので、元の会話が前の会話として載ることがあります。サーバーでは、端末からの会話を登録ごとに区別します。

## ターン控え・保存・Relay 配送

- **ターンごとの控え**: 単独の構成とサーバー自身では、発言の Hook（Gemini CLI では `BeforeAgent`、Antigravity CLI では `PreInvocation`）で、マスクした発言、最初に受けた時刻、そのときの人格の ID を、MAC 署名付きで `~/.memnive/capture/persona/pending/<鍵>.json` に書きます。鍵は、ホスト、会話 ID、ターン ID のハッシュです。排他の待ちは、作業の自動保存と同じ 3 秒までです。同じターンの Hook がもう一度届いても、最初の本文と時刻は書き換えません。
- **文脈の問い合わせ**: 控えを書いたあと、Worker に IPC の `persona.context` で人格の文脈を問い合わせ、`additionalContext`（Antigravity CLI では `injectSteps` の `systemMessage`）に足します。Worker が止まっていれば、Hook が起動します。MCP サーバーを最初のツールの呼出しまで起動しないエージェント（Codex）でも、最初の発言から文脈を渡すためです。起動、接続、応答を合わせた上限は 1,250 ミリ秒です。人格の文脈を問い合わせない発言では、この理由で Worker を起動しません。検索が予算内に終わらないときは、過去の発言と背景の検索をやめ、残りだけを渡します。それでも間に合わないとき、人格を開けないときは、人格の文脈なしで続けます。知識の保存の促しと重なるターンでは、促し文、人格の文脈の順に、1 つにまとめて渡します。
- **文脈を渡せたかの印**: 最初の発言の Hook で、人格の文脈を含む出力を有効な標準出力に書き出し終えたときだけ、署名付きの控えに「渡せた」と記します。問い合わせが時間切れ、失敗、空の応答のときや、Hook の中断などで確かめられないときは「渡せなかった」と扱います。促し文だけを出した場合も同じです。Hook の再送や保存の再試行で最初の判定は変わりません。単独の構成とサーバー自身では、文脈を渡せなかった組もその印を付けて保存できます。つないでいる端末では、渡せた組だけが人格への保存の対象です。
- **1 組の保存**: 単独の構成とサーバー自身では、`Stop` で、マスクした応答を控えに足し、Worker に接続します（必要なら起動します）。Worker は、そのディレクトリが止められていないことを確かめ、保存を始めた印を控えに書いてから、発言と応答の組と、文脈を渡せたかの印を人格の SDK（`psynive-core`）に渡します。重複よけの鍵は、控えの鍵から作ります。成功すると控えの本文を消し、本文のない受領の記録（`persona/receipts/`）を 24 時間残します。
- **応答の差し替え**: 手元の控えと端末の `persona/outbox/` では、保存・配送を始める前（`!started`）に同じターンの有効な `Stop` が届けば、発言を残して応答と応答時刻を差し替えます。空白だけの応答や検査に通らない応答で有効な控えを消しません。開始後や取り消し済みの組は差し替えません。
- **Antigravity CLI の待ち時間**: `Host::Agy` は途中の `Stop` のあとに同じターンが続くため、応答を置くたびに `deliver_after` を 60 秒後（`STAGED_REPLY_DELAY_MS = 60_000`）に設定します。待機中に同じターンの `PreInvocation` が再び届くと、そこから 60 秒に延ばします。同じ会話の新しいターンを受け付けると、前の応答の待ちを解除します。期限を過ぎた場合も、時計が戻って残りが 60 秒を超えた場合も、すぐ保存・配送の対象になります。端末では待ち期限と会話の照合用の値を手元の outbox にだけ持ち、Relay の送信項目は変わりません。
- **作業の原文と人格の対応**: Worker は `~/.memnive/capture/persona-links.v1.sqlite` に、作業用 Scope ID と原文 ID の組からターンの鍵を引く対応と、その鍵から保存先の人格 ID を引く対応を残します。分割された原文はそれぞれ同じターンに結びます。本文や人格側の原文 ID は記録しません。人格側の原文 ID は SDK に鍵で問い合わせます。作業の自動保存がないターンには作業側の対応はなく、人格を使わないディレクトリではどちらの対応も作りません。
- **`memnive remote` の構成**では、登録済みの端末から `--persona <ID>` でサーバー上の人格を指定できます。`--no-persona` ならその接続では人格を使いません。対応ホストの stdio と Hook は、接続・連携にも端末のディレクトリにも指定がなければサーバーの既定に従います。対応する 4 エージェント（Claude Code・Codex・Gemini CLI・Antigravity CLI）の MCP で、`memory_read` による検索、`memory_write` による覚え書き、`memory_forget` による忘却ができます。ツールと引数は共通です。端末の Worker が呼出し時のディレクトリの設定を確認し、サーバーが接続元と対象の人格を確認します。CLI、Dashboard、対象外の MCP には、人格の Scope を作業用 Scope として渡しません。つないでいる端末の Dashboard からサーバーの人格の中身は読めません。通常の relay では `persona.context` を拒否し、`admin.persona.*` のうち `admin.persona.inventory` だけを通します。Scope の一覧・管理、書き出し、DB の転送には人格を含めず、`admin.worker.logs` からも人格の行を除きます。
- **通信と版**。サーバーと全端末を同じ版にそろえてください。Worker どうしは relay の版と契約のハッシュを照合し、合わなければ接続しません。発言の抜粋、人格の文脈、会話、覚え書きも平文で流れます。署名付きの控えには、マスクした本文が暗号化されずに残ります。
- **端末での文脈の問い合わせ**。端末の Worker が起動時と稼働中の原則 30 秒ごとに得る `Policy` には、サーバーの既定の人格の世代（`personaGeneration`）が入ります。既定に従う Hook は、世代がなければこのために Worker を起こさず、抜粋も送りません。Hook は発言ごとに指定を確認し、人格を使わない指定が効いていれば抜粋を送らず、人格にも保存しません。連携かディレクトリで人格を指定した場合は、既定がなくても、端末の Worker が指定 ID の世代をサーバーに問い合わせてキャッシュします。文脈を求めるときは、手元の IPC の `persona.context` にターンの鍵、今回の問い合わせの ID、マスクした発言の抜粋を渡します。端末の Worker が発言の控え、会話、フォルダ、期限を確かめ、文脈専用の接続で世代と抜粋、指定がある場合は人格 ID も送ります。起動を含む上限は同じ 1,250 ミリ秒です。世代が変わっていたら、サーバーは抜粋を保存せず、文脈も返しません。端末は古い世代を無効にします。指定した人格が消えていれば `NOT_FOUND` となり、文脈を渡さず、人格にも保存しません。指定は残り、サーバーの既定や手元の人格には切り替えません。
- **発行と出力の確認**。サーバーは `persona-links.v1.sqlite` の `remote_turns` に、登録ごとに区別したターンの鍵、発行したチケット、人格 ID と世代、会話を識別する値、発行時刻を記します。本文は含めません。端末の `~/.memnive/capture-<登録 ID>/persona/pending/` にある待機中の控えには本文がなく、Hook が空でない文脈の出力を終えたときだけ、チケットとマスクした発言を記します。発言だけの期限は 24 時間です。切断や時間切れで文脈が届かなかったターンは、応答が来ても人格に保存しません。作業の自動保存はその間も続きます。
- **端末からの配送**。応答がそろうと `persona/outbox/` に組を置き、元の登録先へ元の時刻で、組ごとに独立に送ります。送信前にフォルダが止まっていれば捨てます。フォルダが消えていれば、控えに残した正規化済みのパスで停止の設定を確かめます。手元の人格への保存でも同じです。送信開始後はフォルダを止めても、確定の応答まで送り直します。サーバーは発言と応答の両方を受け取ってから、発行時の人格へ保存します。選択の変更や解除後も同じですが、人格を消した場合や同じ ID で作り直した場合は保存せずに終えます。学びはサーバーで受け取った記録について計算し、発行の記録や端末の未送信分は保存待ちに数えません。
- **端末からの忘却**。作業の原文と人格のターンの対応は、作業の配送済みの記録や重複した原文に当たった場合もサーバーで記録します。サーバーが対応の署名付きの控えを残せれば、対応表への反映に失敗しても配送は成功し、忘却時に控えを参照できます。対応する作業の原文を先に忘れた場合は、後から届く組を保存しません。端末では、送信待ちの組を取り消しに書き換える前に忘却印を残します。書き換えに失敗しても、印のある組は取り消しとして送ります。取り消しは元の登録に限って受け付け、忘却印に期限はありません。

## 対応表と忘却・中断復旧

- **対応の記録と再試行**: 作業の保存が先なら、人格の保存時に作業の受領記録から原文 ID を拾います。人格の保存が先なら、作業の保存時にターンの鍵で結びます。作業の原文から対応を引くと、保存済みの人格、保存待ちの人格、人格なしを区別できます。SDK への保存が済んでいても、対応の記録が済むまでは保存待ちです。作業の保存後に対応を書けなかったときは、診断ログに `PERSONA_LINK_FAILED` を記します。本文を含まない受領記録を残し、Worker の起動時や保存待ちの確認時に対応だけを再試行します。人格の SDK への保存後に対応を書けなかったときは、保存を始めた印のある控えを残し、同じ鍵で再試行します。
- **サーバーで端末からの配送が中断した場合**。サーバーは作業の原文を保存する直前に、本文を含む署名付きの控えを `capture/remote-save-pending.v1.json` に 1 件だけ残し、人格との対応と配送の記録がそろうと消します。Worker は再起動時に保存済みの原文を照合し、対応と配送の記録を補います。端末から配送番号だけで忘却を求められても、原文を特定して消せます。配送番号から原文を特定できるのは、サーバーが配送の台帳にその記録を保持する 31 日間だけです。未保存なら控えからは保存せず、端末が送り直したときに改めて許可を確かめます。補修に失敗している間は、端末からの作業の保存と忘却、`memory.forget` の下見と実行、期間指定・全件の消去の実行を受け付けません。
- **手元の自動保存が中断した場合**。単独で使う場合とサーバー自身では、Worker は `memory.forget` の下見と実行、全件・期間指定の消去の実行、端末の依頼による原文の削除の前に、各会話の先頭の保存待ちを照合します。忘却の印による自動削除では、その印の会話の先頭だけを照合します。許可の取り消しや保存先の変更で配送を止める前にも、その 1 件を照合します。読み取れた保存待ちと同じ鍵と内容の原文が保存先の Scope にあれば、ターンの控え、人格との対応、配送の完了記録を補います。一時的な読み取りエラーや照合・記録の失敗がある間は、その操作を進めません。署名が一致しない保存待ちや壊れた保存待ちは `stopped` として破棄するため、原文が保存済みでも控えや対応を補えません。
- **同じ Hook を 2 回受け付けた場合**。手元の自動保存は、保存に成功した発言（同じ Scope・会話・イベント・チャンク番号）と、その受理の ID をターンの控えに記録します。保存の直前に控えを照合し、同じ受理なら完了処理だけをやり直し、別の受理なら保存せずに `stopped` で終えます。片方の原文を忘れたあとでも、控えが残っている間は、もう片方を保存しません。控えは最後の更新から 24 時間で片付けの対象になり、片付いたあとにもう片方を配送すると、忘れた原文が保存されることがあります。Hook による忘却の印がある間は、配送直前にも印を確かめ、未保存の原文や重複分を保存せずに止めます。保存後に中断した分は、元の ID を照合して忘却を完了します。端末からサーバーへの配送は、配送番号が発言から決まるので、サーバーの台帳が記録を保持する 31 日間は同じ扱いになります。
- **人格への保存が中断した場合**: SDK が発言と応答の原文を保存し、ターンとの対応を記録する前に処理が止まることがあります。そのターンを忘れるときに人格を開けないと、人格の保存先に両方の原文が残ることがあります。原文を指す記録がないため、応答用の文脈にも学習にも使われません。
- **対応の保存期間とバックアップ**: 対応に期限はなく、Worker 再起動や人格切替後も元の人格をたどれます。ローカルの一体バックアップ（v2）は作業 DB・全人格・対応表・待機控え・設定をまとめて保存・復元し、復元時は既存の文脈チケットを失効させます（作成途中の人格があると作成不可）。ホームの既定（`personaId`）はバックアップに含まれる人格に限ります。`personaDirectories` の値は `null` か書式の正しい人格 ID に限り、サーバーにしかない ID を指す行もオフラインのまま保存・復元します。DB のみの旧形式（v1）や `memnive remote` の転送には人格と対応を含めません。
- **設定が変わったとき**: 控えは、発言を受けたときの人格を保存先として持ちます。そのあとで `memnive persona use` や `memnive persona off` を実行しても、その組は元の人格に保存します。保存を始めるときにディレクトリが `memnive uninit` で止められている組は、保存せずに捨てます。保存を始めた組は、設定が変わっても、元の人格で最後まで通します。境目は、Worker が設定を最後に読んだ時点です。
- **失敗と再試行**: Worker は、起動時と、人格の `Stop` を受けるたびに、待ち時間の終わった組を試します。署名付きの控えを走査して最も早い待ち期限に再び処理し、全件の処理に失敗があれば 5 秒後の再試行も予約します（再試行だけではアイドル中の Worker を維持せず、既存のアイドル期限内またはほかの処理で稼働中のみ実行し、残りは次回起動時に処理します）。学びを始める前にも、その人格の保存待ちの組を試します。保存の失敗は診断ログに `PERSONA_DELIVERY_FAILED`、控えの置き場を読めないときは `PERSONA_QUEUE_READ_FAILED` として、本文なしで残ります。

## 管理 IPC と Dashboard・点検

- **ホームの既定の人格を選ぶ入口**。既定を確認・変更する操作は、`admin.persona.inventory`（一覧）と `admin.persona.select`（選ぶ・外す）の 2 つです。一覧は、人格ごとの ID、Seed の名前、アイコン（`icon`）、学びと背景の埋め込みの設定、技術作業での口調の指定（`workBoundary`）、開けるかどうかに加えて、いま選んである人格（`personaId`）と設定の版（`configRevision`）を返します。作成が途中の人格は載せません。CLI の `memnive persona use`・`off`・`list`、`memnive install` の選択画面、Dashboard の **Persona** の **Use** が、この 2 つを使います。選択には確認した設定の版（`expectedConfigRevision`）が要ります。版が進んでいると `CONFLICT` で拒否し、画面は読み直します。`install` の選択画面も、一覧で受け取った版を付けて選びます。サーバー自身ではどちらも使えます。つないでいる端末では既定を変更できず、`install` でも聞きません。
- **端末のディレクトリの指定**。`admin.persona.inventory` はサーバーの `personas` と既定の `personaId` に、端末の `personaDirectories` と `configRevision` を合わせて返します。サーバーに届かないと一覧は取得できません。`admin.persona.select` は `directory` があるときだけ端末で受け付け、端末の設定の版を確かめて保存します。ID を指定するにはサーバーの一覧で `available` が `true` である必要があります。`personaId` を `null` にする操作と、省略して指定を消す操作はサーバーに届かなくてもできます。
- **Dashboard の Persona** は、`admin.persona.inventory` で一覧を読みます。端末では **Use** の表だけを使い、**Default** の行は表示だけです。単独の構成とサーバー自身では、`admin.persona.seed`・`admin.persona.conversations`・`admin.persona.memories`・`admin.persona.state`・`admin.persona.evidence`・`admin.persona.history` で指定した人格の中身を読みます。問いを入力して実行したときだけ `admin.persona.inspect` で文脈の文章と内訳を読みます。`admin.persona.embedding`（背景の埋め込み）・`admin.persona.learning`（学び）・`admin.persona.work-boundary`（**Work boundary**）はオン・オフの下見と、確認した設定の版を付けた変更に、`admin.persona.delete` は削除の下見と確認した設定の版・ダイジェストを付けた確定に使います。一覧と使用量は `system-read`、記憶や設定の詳細の読取り・変更・削除は `global-admin` です。
  - `admin.persona.conversations`・`admin.persona.memories`・`admin.persona.evidence` は本文ごとに UTF-8 で最大 16,384 バイトの先頭部分と、省略の有無（`truncated`）を返します。`admin.persona.memory` に `personaId` と `inputId` を渡すと、`item` にその 1 件の全文を含む記録を返します。読める記録がなければ `item` は `null` です。
  - 会話と根拠の応答には、人格の文脈を渡せたか（`reply.contextSupplied`）を返します。根拠は発言ごとにまとめて 20 件ずつ返します。続きは同じ人格と考え（`beliefId`）に対して `nextCursor` を `cursor` に指定します。考えの件数（`support`・`counter`）は直接の根拠だけを数えます。
  - 履歴の `changes` は `kind` が `valueLinked`・`removeValueEvidence`・`resetValue` のとき `valueId`、それ以外は `beliefId` を返します。開けない人格は詳細を読まず、背景の埋め込み・学び・技術作業の指定をオフにする操作と削除だけができます。

- **[人格のアイコン](../references/agent-integration.md#人格のアイコン)**。`memnive persona create --icon <FILE>` は元画像を Base64 で `admin.persona.create` の `icon` に渡します。画像があるときだけ、元画像の SHA-256 を作成入力の末尾に加えます。完了記録の前に PNG を保存するため、中断後は同じファイルで再開できます。
  - `memnive persona icon set <ID> <FILE>` と `memnive persona icon clear <ID>` は、Dashboard と同じ `admin.persona.icon.update` を使います。入力は `personaId`、元画像の Base64 または取り外しを表す `null` の `icon`、任意の `dryRun` です。ローカルの `global-admin` だけが変更できます。Dashboard は外側の封筒に `expectedConfigRevision` を付けて下見なしで保存します。
  - Worker は静止画の PNG・JPEG・WebP に限り、元画像を 3 MiB、各辺を 4,096 ピクセルに制限します。EXIF の向きを反映し、縦横比を保って拡大・縮小した画像の中央から 128 × 128 ピクセルの RGBA 画像を切り出します。メタデータを含まない 96 KiB 以下の PNG を `persona.db` の `persona_icon` に 1 件だけ保存します。旧版の DB は通常のオープン時に同じスキーマ版のままテーブルを補います。一体バックアップと復元は DB ごと扱い、`admin.persona.export` のテンプレートには画像を含めません。
  - `admin.persona.icon.update` の更新結果と `admin.persona.inventory` の各人格の `icon` は、`data:` 接頭辞のない PNG の Base64、または `null` です。一覧の契約ハッシュが変わるため、端末とサーバーの契約の版をそろえます。つないだ端末はサーバーの値をそのまま返します。画像だけが読めない、または壊れている場合も `null` を返し、人格の利用可否には影響しません。
  - CLI の `persona list`、`persona icon set`、`persona icon clear` は、`--json` を含むすべての出力で `icon` を真偽値の `hasIcon` に置き換えます。更新の下見では変更後の有無を示します。
- **学びの方向**。`memnive persona direction show` と **Persona** → **Beliefs** → **Learning direction** は `admin.persona.direction.show` で `personaId` を指定します。変更は `admin.persona.direction.update` に `expectedStateVersion` と `expectedPersonaGeneration` を渡します。どちらもローカルの `global-admin` 用です。Dashboard の更新は外側の封筒にも `expectedConfigRevision` が必要です。[MCP の読取りと変更](../references/mcp-interface-and-search.md#学びの方向の読取りと変更)は接続の人格に限り、`persona.direction.show`・`persona.direction.update` をリレーできます。
  - `set` は `statement` を上書きとして保存し、`clear` は Seed の指定も無効化し、`reset` は Seed に戻します。Seed 自体は変更しません。`set`・`reset` では、方向があれば Seed と技術作業の設定を合わせて Hook の枠に収まるかを検査します。状態の版か作成時の世代が違えば `CONFLICT`、学びの処理中は `CONFLICT`（`PERSONA_BUSY`）です。履歴の `kind: "direction"` には操作と改訂番号が残ります。
- **人格の分岐**。[`memnive-fork-persona`](../references/agent-integration.md#人格用-2-種) が使う `persona fork-source` は、覚え書きと背景を `admin.persona.memories`、会話を `admin.persona.conversations` でページごとに読みます。`persona fork` はローカル CLI 専用の `admin.persona.fork` で、編集した Seed、選んだ覚え書きと背景、追加分から独立した人格を作ります。確定には下見の `expectedSourceGeneration` と `expectedSnapshotDigest` が必要です。`--copy-icon` を付けたときだけ元人格の PNG をコピーします。下見には `copyIcon`、`sourceIconPresent`、`sourceIconSha256` が出ます。コピーの指定を変えた場合は再度の下見が必要です。元画像の有無や保存済み PNG の SHA-256 の変化で下見が無効になるのは、コピーを指定した場合だけです。会話や学んだ考えは移さず、忘却も独立します。学びと埋め込みはオフです。
  - `directionPolicy` の `effective` は元の明示的な無効化と、新しい Seed と異なる上書きを保持します。それ以外は新しい Seed に従います。`new-seed` は常に新しい Seed に従い、`none` は方向を無効にします。`workBoundary` は別に指定します。

- **学んだ考えの削除**。CLI の `memnive persona belief list <ID>` は `admin.persona.state` の `beliefs` を表示します。CLI の `memnive persona belief delete <ID> <beliefId>` と Dashboard の **Persona** → **Beliefs** の削除ボタンは、どちらも `admin.persona.belief.delete` で下見してから確定します。どちらの IPC もローカルの CLI と Dashboard の `global-admin` だけに許可し、MCP やリレーには公開しません。
  - 下見は `personaId`・`beliefId`・`dryRun: true` を渡します。Worker は SDK の `preview_admin_change` で対象と依存先を調べます。`deletedBeliefs` は指定した考えと、それに依存して消える全件の `beliefId`・`statement`・`status`・`scope` です。`links`・`replacements`・`exceptions` は外れる根拠・置き換え・例外の件数です。
  - 確定は同じ ID に `dryRun: false` を指定し、下見の `stateVersion` と `personaGeneration` を `expectedStateVersion` と `expectedPersonaGeneration` に渡します。Dashboard の場合、確定時には外側の `dashboard.admin.execute.v1` にも `expectedConfigRevision` が必要です。
  - この操作の `personaGeneration` は、`persona.db` に保存された `memnive-user` の会話用 Scope の UUID と復元時の世代（`RestoreEpoch`）から求めます。学んだ考えには元の会話があり、下見のために Scope を作る必要はありません。同じ ID と Seed で作り直しても会話用 Scope は新規に割り当てられます。復元したときも世代が変わるので、考えの ID と状態の版が同じでも以前の下見では確定できません。
  - Worker は世代を照合し、削除前に本文と状態を読み取ります。SDK の `apply_admin_change` は状態の版を照合し、削除と履歴の記録を同時に確定します。応答の `stateVersion` は下見では現在の版、確定では確定後の版です。`admin.persona.history` の `admin` イベントには `deleteBelief`、指定した ID、削除件数が残ります。
  - 世代か版が変わった場合は `CONFLICT`、学びのリース中は `CONFLICT`（`PERSONA_BUSY`）で止めます。改めて下見してください。Seed の考えは `INVALID_ARGUMENT`、存在しない考えは `NOT_FOUND` です。

- **人格の AI 使用量**。ローカル専用の `admin.persona.usage.show` は指定した人格の期間合計を、`admin.persona.usage.intervals` は指定した境界ごとの集計を返します。Dashboard の **Persona** → **Usage** タブは前者で期間を指定せず、全期間のステージ・モデル別の使用量を表示します。**Usage** 画面は全体表示で後者を使い、`admin.persona.inventory` で名前を補います。作成途中の人格は集計から外し、読み取れなかった人格の ID は `unavailablePersonaIds` で伝えます。Scope の集計には人格の使用量を含めません。
- **技術作業での口調の指定**。`memnive persona work-boundary on|off|status <ID>` と Dashboard の **Work boundary** スイッチはローカル専用の `admin.persona.work-boundary` を使います。入力は `personaId`、`action`、`dryRun` で、変更の確定時には下見で得た `configRevision` を `expectedConfigRevision` に指定します。版が違えば `CONFLICT` です。応答は `personaId`、`configRevision`、`enabled`（下見では現在値）です。Provider は使いません。
  - `config.json` の `personaWorkBoundary` は人格 ID から真偽値への対応で、未指定はオフ、空なら項目を省きます。`on` の下見と確定では最長の段階名を予約し、追加の 1 行が収まらなければ `INVALID_ARGUMENT`（`SeedContextTooLong`）で拒否します。`off` は人格のファイルがなくても設定を削除できます。
  - `admin.persona.inspect` は設定値を `workBoundary` で返し、通常の点検と Hook の再現の両方に反映します。`admin.persona.inventory` の出力に `workBoundary` が加わり、リレーの契約ハッシュが変わるため、端末とサーバーは同じ契約の版にそろえます。一体バックアップは設定を保存し、復元の下見では有効になる ID を `restoredWorkBoundary` に返します。項目のない旧版の一体バックアップでは全員オフです。
- **人格の作成と背景**: ローカル専用の操作 `admin.persona.create` は、Seed（`seedJson`）と、任意の背景（`backgroundsJson`）を 1 つの要求で受け取ります。背景の検査と重複のまとめには、SDK の `BackgroundsJson::parse` を使います。相手は `memnive-user` だけを受け付けます。CLI は、送る前に同じ検査をし、要求の全体が 8 MiB に収まるかを確かめます。Worker は、人格のディレクトリに作成の印（`creation.v1.json`。入力の SHA-256、背景の件数、完成したかどうか。本文は書きません）を置いてから、Seed、背景（`record_backgrounds`）、Scope の対応の写しの順に書き、最後に印を完成にします。入力の同じさは、JSON の空白とキーの順を除いて比べ、背景の並びと重複は区別します。途中で止まった作成は、同じ入力の `create` で続きから終えます。SDK の保存は、同じ Seed と、同じ文と時刻の背景をやり直しても重ねません。印がないか未完成の人格は、一覧に出さず、選択、Hook、MCP、学び、片づけから開きません。新しく作る ID に `personaEmbedding` か `personaLearning` の許可が残っているとき、`personaWorkBoundary` の項目が残っているとき（偽を含む）、その ID が `personaId` または `personaDirectories` に残っているときは、何も書き込まずに `CONFLICT` で拒否します。その ID あての保存待ちの会話（`capture/persona/pending`。応答を待つ控えと、保存を始めた組を含みます）が残っているときも、同じく拒否します。宛先は人格の ID だけで持つので、前の人格あての会話が新しい人格に入るのを防ぐためです。どれが残っているかは `values.kind`（`ExistingEmbeddingPermission`、`ExistingLearningPermission`、`ExistingWorkBoundary`、`ExistingPersonaSelection`、`ExistingPersonaDirectorySelection`、`PendingPersonaTurns`）で伝えます。CLI の下見は読むだけで確かめ、確定のときに Worker が Hook と同じロックの中で確かめ直します。新しい ID の作成を確定するときは、作成の印を置く前に設定の版を 1 つ進め、作る前に出した下見の確定を無効にします。同じ入力のやり直しと、途中からの続きでは進めません。背景の本文は、エラーにも診断ログにも出しません。エラーに出すのは、誤りのある要素の位置だけです。
- **人格の点検**: ローカル専用の操作 `admin.persona.inspect`（CLI の `memnive persona inspect`）は、Seed、背景の件数、選択中の Vector の対象で埋め込みを待つ件数と失敗した件数を返します。待つ件数は Scope ごとに 100 件まで数え、数えきれないときは `pendingAtLeast` を真にします。最後の問いの計測値を `context` に、渡す文章を `text` に、そのうち引用より前の人格の部分を `personaText` に返します。収まらないときは文章が `null` になります。CLI の点検は両方の文章を省き、`memnive persona context` は `personaText` を出力します。相手、会話、発言は記録しません。
  - **通常の点検**（`mode: "explicit"`、既定）は新しい会話の最初の発言として全体を組みます。Hook の応答期限はありません。最初の検索と Provider 待ちには上限がありますが、Provider 処理後の再開時には [Search::inspection_budget](../../crates/memnive/src/worker/dispatcher/persona/search.rs) が改めて 1,000 ミリ秒を割り当てます。
  - **Hook の再現**（`mode: "hook"`）は点検ごとに一時的な `Sessions` を使います。`followUp: true` なら空の問いで全体を組んでから、定期再送なしで続きを試します。`priorQueries` なら最大 20 件を指定順に再現し、`personaFullContextInterval` を適用し、各回の計測値を `priorTurns` に返します。両者は併用できません。`directory` は正規化して前の会話の選択に使います。これらの指定はモードを省いても Hook の再現になり、明示した `explicit` とは併用できません。実際の `persona_sessions`、問いの Vector のキャッシュ、Provider の成否の記録、同じエラーのログを抑える状態は更新しません。
  - **問いの扱い**: Worker は `query` と `priorQueries` の各要素を Hook と同じ鍵と関数でマスクしてから抜粋します。Provider 待ちの間もマスク後の問いだけを保持し、Worker の診断ログに問いの原文を載せません。鍵が読めなければ `FAILED_PRECONDITION`（`REDACTION_KEY_UNAVAILABLE`）で失敗します。どちらも省けば鍵は不要です。`query` を省けば最後の問いは空です。指定すれば当たった背景ごとに原文の ID、先頭 80 文字、文脈に入ったかどうかを返します。最後の問いの意味検索の結果も `backgroundSemantic`（`used`・`notRequested`・`failed`）で返します。
  - **再現時の埋め込み**: 許可があり背景の意味検索が使えるときは、最後の `query` を先頭に、続いて `priorQueries` を集め、空白だけの問いと重複を除きます。キャッシュや語の一致後の残り枠にかかわらず、再現前に Provider の `texts_per_call` 件ずつ送ります。複数件の呼出しがキャンセル以外のエラーになり、時間が残っていれば、その組だけ 1 件ずつ試し直します。最終的に `notRequested` でも問いを送っている場合があります。
  - **再現の期限**: 準備、Provider 待ち、全ターンの再現、失敗時のやり直しを合わせて 5 秒で、期限を過ぎると `CANCELLED` になります。余裕があれば描画用に 1 秒（`RENDER_RESERVE`）を残します。個々の検索が時間切れでも全体の期限内なら、語の一致などで文脈を作れる場合があります。
- **文脈の計測**（`ContextMetrics`）: `full` は全体を組んだかどうかを示します。`hostLimit` は 10,000、`nudgeReserved` は促し文と区切りの予約分、`personaBudget` は差し引いた上限です。`totalUnits` は描画した文脈の長さで、上限超過で渡せない場合は 0 とし、`overflowed` を真にします。`searchTimedOut` は検索が時間切れになったかを示します。
  - `sections` には固定部分（`fixed`）、覚え書き（`notes`）、引用枠（`framing`）、前の会話（`earlier`）、変わる考えと根拠（`beliefs`）、検索した発言（`memories`）、背景（`background`）の長さと、各部分に応じた採用・省略・抜粋の件数を返します。文脈を渡せるとき、各部分の `units` の合計は `totalUnits` と一致します。
  - `earlier`・`memories`・`background` の `Quotes` では、候補を採用（`included`）、枠不足や短縮による省略（`omitted`）、重複による除外（`deduped`）のいずれか 1 つに数えます。`excerpted` は採用分の内数です。前の会話との重複を SDK が検索結果から除いた件数（`earlier_deduped_memories`）も `memories.deduped` に足します。
  - `skipReasons` は該当する理由を重複なく返します。上限超過（`overflowed`）、空の問い（`emptyQuery`）、検索の時間切れ（`searchTimedOut`）、意味検索の失敗（`semanticSearchFailed`）、短縮時の前の会話の省略（`followUpEarlierSuppressed`）、覚え書きに変更なし（`notesUnchanged`）、短縮時の考えの省略（`followUpBeliefsSuppressed`）、関連する検索結果なし（`noRelevantSearchHits`）、検索結果がすべて重複（`allQuotesDeduplicated`）、枠不足で技術作業の指示を省略（`workBoundaryOmitted`）です。時間切れや意味検索の失敗を「関連する検索結果なし」とは数えません。

## 学び・背景の埋め込み・古い本文の片づけ

- **背景の埋め込み**: ローカルの Worker は、`personaEmbedding` で許可した人格に限り、その人格の背景の Scope（SDK の `scope_bindings` の `Background`）を、作業用 Scope と同じ Vector の巡回に加えます。会話と覚え書きの Scope は加えません。背景の Scope の対応は、DB を開くときと、`memnive persona embedding on`・`status` のたびに取り直します。巡回は、送る直前に、許可、選択中の Provider、ローカルの構成であることを確かめ直します。許可を外したあとも、作ってある Vector は残します。Provider を替えたときの Vector の扱いは、作業用 Scope と同じです。
- **背景を意味でも探す**: 発言の Hook への応答では、Worker は先に、語の一致だけで人格の文脈の材料を得ます。そのあと、問いが空でなく、背景を追加できる余地があり、許可があり、Vector 用の Provider を選んであり、すべての背景の埋め込みを試し終えていて 1 件以上が成功しているときだけ、SDK の `search_backgrounds` で背景だけをもう一度探し、増えた背景を残りの枠に足します。語の一致で得た背景と過去の発言は、この検索の結果で入れ替えません。Hook の最初の検索と Provider の待機には、応答用の時間を残して最大 1,000 ミリ秒を使います。再開時には残り時間から応答用の 50 ミリ秒を引いて文脈を整えます。外部の Provider では、問いの埋め込みの往復に数百ミリ秒かかるためです。上限まで待つのは検索が終わらないときだけで、埋め込みを使わない人格の応答は遅くなりません。意味の検索が打ち切られたときと失敗したときは、語の一致の結果だけを渡します。打切りは、Provider の失敗に数えません。問いの埋め込みは、送る直前に許可などを確かめ直し、作業の検索と同じ失敗後の待ちと、問いの Vector のキャッシュの設定（`queryVectorCache`）に従います。近さの下限は、選択中の Provider の設定に従います。
- **人格の学び**: 単独の構成またはサーバーの Worker は、`personaLearning` で許可した人格に限り、選択中の生成用 Provider に全ディレクトリの会話と考えを送ります。通常のまとめ処理では、有効な学びの方向（`learning_direction`）があればそれも送ります。最後の発言か応答から `waitHours` が過ぎたかを、人格ごとにすべての会話とディレクトリを通して確かめます。発言・応答の元の時刻は残し、待ち時間の計算では Worker が保存した時刻を上限にします。手元の応答のない控えも、ファイルの更新時刻を上限に数えます。保存できない組が残る人格は見送ります。
- **内省とまとめる手順**: 起動時の回復と受け付けた忘却の後片付けを先に済ませます。Worker は SDK から実行権と材料を受け取り、人格を閉じ、DB を借りずにモデルを呼び、結果を SDK で検査して確定します。生成の並行数、Provider の再試行と認証の停止は作業の抽出と共通です。入力の拒否を短い呼び出しで確かめたときは、その人格だけを止めます。学びの状況は `memnive persona learning status <人格>` で確認できます。`system.work` には含めません。
- **学びの切り替え**: オンにするときは、人格と状態を確かめてから許可を書き込みます。オフにするときは、人格や控えを読めなくても許可を取り消せます。下見で状態が分からないときの `state` は `unknown`、取り消したあとは `off` です。どちらも件数が分からないときの `pendingTraces` は `null` です。
- **学びの失敗**: Worker は実行権の取得に失敗すると `PERSONA_LEARNING_ACQUIRE_FAILED`、実行権の中断処理に失敗すると `PERSONA_LEARNING_ABORT_FAILED`、結果の確定に失敗すると `PERSONA_LEARNING_COMMIT_FAILED` を診断ログに残します。会話の本文や考えは記録しません。同じ人格で取得の失敗が続く間は、最初の 1 回だけ記録します。
- **古い本文の片づけ**: Worker は、組の保存、作業ログか人格の会話からの忘却、学びの確定のあとと、学びをオフにしたとき、起動時に、人格の SDK の `release_turn_text` を呼びます。残すのは、新しい 20 組と、考えや価値観の証拠に結び付いた組です。学びがオンなら、学びが止まっていても内省を待つ組を残し、待つ組がある間は学びの済んだ新しい 20 組も残します。設定を読めないときや実行権の貸出し中は片づけを延期します。オフにする前に送った 1 回は通常どおり検査し、忘却で版が変われば却下します。オフにしたあとは入力の拒否を確かめる呼び出しも送りません。ほかの組は発言と応答の本文だけを消し、出所と痕跡は残すので、作業の原文から忘れる操作はあとからでも届きます。起動時は、選ばれていない人格も対象にします。ターンの終わりの片づけは、Hook に応えたあとに動きます。起動時だけは、片づけを終えてから要求を受けます。失敗しても、済んだ保存や忘却は成功のままで、診断ログに `PERSONA_RELEASE_FAILED` が人格の ID とともに残り、次の機会にやり直します。本文を消す途中で止まったときは、次にその人格を開くときに残りを先に終えます。それも失敗するあいだは、その人格を使えません。片づけは利用者の忘却ではないので、実行中の作業用 Scope の書出しは止めません。

## 忘却と人格の破棄

- **期限**: 応答のない控えは、24 時間で消えます。発言と応答がそろった控えは、保存できるか、設定が変わって捨てるまで残します。
- **忘却**: 忘却ツールを受けたターンは、保存を始める前なら控えを消し、本文のない記録（`persona/forgotten/`）を残します。この記録は期限で消えず、そのターンのあとから届く Hook と、Worker の再起動後の保存を止めます。
- **作業の原文からの忘却**: Worker は選んだ原文の ID で対応表を引きます。対応表への書き込みに失敗したときは、原文ごとの署名付きの控え（`capture/persona-linking/`）を使います。人格の控えを作れなかった場合や、応答を待つ間に控えが期限切れになった場合も、ターンの鍵に期限のない忘却印を付けます。保存済みなら、元の人格の SDK に `turn_inputs` で組の原文 ID を問い合わせます。本文が片づけられた組も同じ手順です。人格ごとにまとめて `forget_preview` で下見し、`forget_execute_checked` で照合して消します。
- **人格の会話からの忘却**: 選んだ原文の ID から、SDK の `turn_of_input` で組の原文 ID を引きます。組の記録がない原文は、その原文だけを対象にします。下見は `forget_preview`、実行は `forget_execute_checked` で行います。途中で止まるとエラーを返し、次に人格を使う前に `finish_forgetting` が続きを終えます。作業の記憶には触れないので、次の項目の記録は作りません。
- **忘却の再開**: 作業の原文から忘れるときは、消す前に、作業用 Scope ID と原文 ID、人格 ID、保存済みと保存待ちのターンの鍵を、署名付きで `~/.memnive/capture/persona/forgetting/` に記します。本文は含めません。通常は人格側を先に消し、保存待ちの組に忘却印を付けてから作業の原文を消します。中断した場合は Worker の起動時と、その人格を使う前に再試行します。Worker が動き続けているあいだは、次に要求を処理するときにも再試行します。`memnive remote` の端末から来た要求でも同じです。失敗が続くあいだは、この再試行を 5 秒以上あけます。端末から新しい取り消しが届いたときも、すぐに処理するのは新しい分だけです。作業側の削除とその人格の後片付けが終わるまで、その人格の Scope や応答用の文脈は渡しません。別の人格を開けなくても、処理を終えた人格は使えます。
- **忘却の記録の破損**: 形式や署名が正しくない記録は `.invalid` として取り分け、診断ログに `PERSONA_FORGET_INVALID` を記します。ほかの記録の処理は続けます。未処理の記録や取り分けた記録がある間は、別のマシンの Worker へのアップロードを止めます。
- **構成の切り替えと忘却**。一時的に切断しても端末自身の人格には切り替えません。`remote offline` では次の発言から手元で人格を判定し、まだ応答がない端末の発言はどちらの人格にも保存しません。端末は元の登録先の `persona/forgotten/` に本文のない終了記録を期限なしで残します。切り離し中も同じ登録先への再接続後も、そのターンの発言の Hook を受け付けません。未送信の組と取り消しは端末に残し、`remote online` で元の登録先へ再送します。オフライン中にその組の取り消しを受けた場合も、元の登録先へ送ります。組と取り消しは `offline`・`leave` の未送信件数に含み、`leave --discard-pending` で破棄すると再送できません。手元の人格と話していたターンを接続中に忘れた場合は、手元にも印を残し、手元の人格の保存や忘却を再開するときに使います。
- **人格を 1 つ削除する**。単独のマシンかサーバーの `memnive persona delete <ID>` は、`--dry-run` では Worker を起動せずに下見します。削除時に保存待ちがあれば Worker 起動時の配送後に再度下見し、確認後にローカル専用の `admin.persona.delete` で確定します。Dashboard の **Persona** 画面からも、`admin.persona.delete` の下見と確定を同じ手順で実行できます（リモート接続中の端末では不可）。Worker は配送、対応表、キューの順にロックし、設定の版（`expectedConfigRevision`）と、ID・作成の印・DB の有無・署名済みの保存待ち記録のハッシュから求めた `expectedDeleteDigest` を照合します。変更があれば `CONFLICT` で止めます。学びのリースや未完了の忘却があるとき（`PERSONA_BUSY`）や未完了の退避があるとき（`PERSONA_ARCHIVAL_PENDING`）も削除しません。
- **削除の確定と再開**。作成途中の人格の退避と同じく、人格 DB の対応から専用 Scope の所有を確認してから `discarded-personas/.incomplete-pending.json` に確定内容を記録します。会話の本文は含めません。削除の下見の `workBoundarySetting` は設定項目の有無を示します。対象 ID の選択、許可、技術作業の設定を取り除いて設定の版を 1 つ進め、保存待ちの本文と対応表の宛先を削除し、再送を防ぐ記録を残します。所有を確認できた専用 Scope だけを削除し、人格のディレクトリを `discarded-personas/deleted/<UUID>/personas/<ID>` に移します。ディレクトリが消えている場合、残った設定と保存待ちを片づけ、所有を確認できない Scope には触れません。中断した処理は Worker 起動時か `persona recover` で再開します。
- **人格を手放すとき**: 人格があるホームに DB だけの旧形式（v1）のバックアップを復元するための経路です。一体形式の復元では使いません（`--discard-personas` は一体形式に使えず、人格があるホームへの通常の旧形式の復元は `CONFLICT`、`values.kind` が `PersonasPresent` で断ります）。ローカル専用の操作 `admin.persona.discard`（CLI の `memnive admin backup restore --discard-personas`）は、バックアップと、下見で確認した人格 ID の一覧・設定の版が変わっていないことを確かめ、途中の忘却を終えてから、`~/.memnive/discarded-personas/.pending` を作ります。その後、人格の指定、学びの許可、背景の埋め込みの許可、技術作業の設定を消し、`personas/`、`capture/persona/`、`capture/persona-linking/`、対応表を移し、`.pending` を UUID の名前に変えて、DB を復元します。`.pending` が残っていれば、Worker は起動時に、人格の仕事を始める前に続きを終えます。

## 関連ドキュメント

| ドキュメント                                                                   | 内容                                                  |
| ------------------------------------------------------------------------------ | ----------------------------------------------------- |
| [ユーザーガイド](../README.md)                                                 | 人格の選択、ディレクトリ指定、`memnive remote` の利用 |
| [MCP インターフェースと検索仕様](../references/mcp-interface-and-search.md)    | MCP 公開ツール、検索・忘却の仕様                      |
| [開発ガイド](development.md)                                                   | 開発環境、コード構成、共有契約、テスト                |
| [HTTP MCP と `memnive tool` の会話保存](../references/conversation-capture.md) | 人格の文脈、作業ログ、再送と忘却                      |
| [エージェント連携と SKILL](../references/agent-integration.md)                 | Hook の除外条件と診断、SKILL の使い分け               |
