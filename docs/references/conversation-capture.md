# HTTP MCP と `memnive tool` の会話保存

[Hook](agent-integration.md#hook) がない接続では、クライアントが保存する発言を選びます。まず [`memory_read session`](mcp-interface-and-search.md#公開-tool) の `structuredContent` を確認します。人格を使えるかは `personaEnabled`、原文用 Scope に作業ログを保存できるかは `captureEnabled` で分かります。stdio では以下の文脈取得と会話保存の操作を公開しません。

| `memory_write` の action | 選ぶ場面                                   | 保存先と確認する結果                                                          |
| ------------------------ | ------------------------------------------ | ----------------------------------------------------------------------------- |
| `persona_turn`           | 人格を使ったターンの最終応答が確定した     | 人格に保存し、許可があれば作業ログにも保存。`stored` と `captured` を区別する |
| `capture_turn`           | 人格なしで利用者の発言と最終応答がそろった | 作業ログ。`user` と `assistant` を個別に確認する                              |
| `capture`                | 利用者の発言か最終応答を単独で送る         | 作業ログ。`status` と、スキップ時の `reason` を確認する                       |

**忘却や保存拒否を依頼されたターンと `memory_forget` を呼んだターンは、発言・応答ともに送信対象から外します。** Hook の忘却印は付きません。保存先は接続で決まるため、引数に `scope` や `source` は指定できません。過去の履歴をまとめて送り直したり、ターンとして送った発言をさらに `capture` で送ったりすると、二重に保存されることがあります。

引数の組合せや上限は [Zod 契約](../../contracts/src/mcp-memory.ts)、マスクと Worker への送信順は [writes.rs](../../crates/memnive/src/mcp/writes.rs) を参照してください。

## 会話の識別と出どころ

- `conversationId` は再接続後も固定します。`Mcp-Session-Id` や `--source` では人格の会話を区別できません。同じホームを使う独立したクライアントでは、例えば `editor-42` と `chat-42` に分けます。同じ会話の `capture` と `persona_turn` は作業ログでもまとまります。
- ターン単位の操作では会話内で固有の `turnId` を付けます。発言時刻が分かる場合は `observedAt` を指定します。再送では ID、本文、時刻、出どころを変えません。
- 作業ログの出どころは HTTP MCP では `mcp-http`、`memnive tool` では `--source`（既定 `cli`）です。`sourceTag` は Worker への入力なので、ツールの JSON には入れません。予約名や書式は [validate_tool_source](../../crates/memnive/src/capture.rs) を参照してください。

## 人格の文脈とターン保存

HTTP では `memnive serve --http --port 47400 --persona mira` のように起動時に人格を明示し、全セッションで共有します。`memnive tool` では作業用 Scope を明示しない場合、ディレクトリやホームから継承した人格も使えます。[人格の解決ルール](../dev/persona-internals.md#解決ルールと優先順位)を確認してください。

### 文脈を置き換えるか、追記するか

応答を生成する前に `memory_persona_context` を呼びます。次は文脈を保持できるクライアントの例です。

```json
{
  "conversationId": "muse/thread-42",
  "turnId": "turn-7",
  "query": "灯台の修理は進んだ？",
  "contextMode": "incremental"
}
```

| `contextMode`  | モデルへの渡し方                         | 差分の基準                                                            |
| -------------- | ---------------------------------------- | --------------------------------------------------------------------- |
| `full`（既定） | 毎回、予算内で組み直した全体で置き換える | 追跡中の会話だけ更新する。未追跡なら次の `incremental` でも全体が届く |
| `incremental`  | 以前の文脈を保持し、変更分を追記する     | 初回、Worker 再起動などで履歴を失った場合、定期再送時には全体が届く   |

実際の形式は `structuredContent.contextKind` で判定し、モデルには `context` を渡します。チケットを発行する操作なので、切断時の自動再送はありません。差分の履歴はターン保存を待たずに進むため、同じ会話では文脈の適用が済むまで次の取得を待ちます。中断などで受け取れなかったら、次のターンは `full` で置き換え、その次から差分を再開します。

### チケットと再送

最終応答が確定したら同じ ID で `memory_write` を呼びます。文脈をモデルに渡せた場合だけ、例の `contextTicket` を取得時の `structuredContent.contextTicket` に置き換えて送ります。渡せなかった場合は項目を省きます。

```json
{
  "action": "persona_turn",
  "conversationId": "muse/thread-42",
  "turnId": "turn-7",
  "prompt": "灯台の修理は進んだ？",
  "reply": "今日は窓を直したよ。",
  "contextTicket": "b99f8bde-84cd-4cbf-adf4-0aaf5ac32130",
  "observedAt": "2026-01-02T09:00:00+09:00"
}
```

- チケットは人格・世代・会話・ターンに対応します。初回保存時に省略した場合、未知と判定された場合、同じ人格・世代で会話やターンが違う場合は `contextSupplied: false` で保存します。
- 別人格・別世代に発行されたチケットや、復元で失効したチケットは `CONFLICT` です。復元後は発行記録が見つからない UUID も失効扱いです。現在の人格を確認し、文脈を取り直して応答を作り直してください。文脈取得自体が `CONFLICT` になったときは、再試行するか、文脈を使わずに応答してチケットを省きます。
- 同じ人格・世代・会話・ターンに同じ本文を再送しても、最初の時刻と文脈提供状態を保ちます。本文の変更や忘却済みターンの再送は `CONFLICT` になります。
- `stored: true` は人格への保存成功を表します。作業ログに両方がそろった場合だけ `captured: true` です。受付時に許可がない場合や、書込みまでに許可の世代（`captureEpoch`）が変わった場合は未保存分を書きません。途中で Off にして On に戻しても世代は変わります。

[チケットの発行と失効判定](../../crates/memnive/src/capture/persona_links.rs)と[ターンの受付・再送処理](../../crates/memnive/src/worker/dispatcher/persona/http.rs)が判定の正本です。

## 作業ログの部分失敗と再送

`capture_turn` は `conversationId`、`turnId`、`prompt`、`reply` を受け取り、利用者の発言、最終応答の順に保存します。両方の保存をまとめて取り消す仕組みはありません。

| 結果                                           | 対処                                                                                                       |
| ---------------------------------------------- | ---------------------------------------------------------------------------------------------------------- |
| 利用者の発言の保存に失敗                       | 応答は試さず、呼出し自体が失敗する。MCP の `isError: true` または `memnive tool` の `ok: false` を確認する |
| 発言が `captureOff` または `captureScopeUnset` | 応答も同じ理由でスキップ。原文用 Scope の On／Off と保存先の指定を確認する                                 |
| 発言が保存済み、または `alreadyCaptured`       | 応答の保存に進む。`assistant.status` も確認する                                                            |
| 応答だけが失敗                                 | **呼出しは成功しても `assistant.status` は `failed`**。`assistant.error` を確認し、再送時は同じ組を送る    |

単独の発言は次のように送ります。

```json
{
  "action": "capture",
  "speaker": "user",
  "content": "金曜の引き継ぎを確認したい",
  "conversationId": "muse/thread-42",
  "messageId": "msg-1842",
  "observedAt": "2026-01-02T09:00:00+09:00"
}
```

`capture` ではホストが付けた `messageId` を再送でも使い、なければ省きます。同じ原文用 Scope・出どころ・会話・発言者・本文でも ID が異なれば別々に保存し、省略するとまとめます。`capture_turn` では各発言の ID に `turnId` を使います。

同一入力なら元の Memory がある間は同じ `ref` を返します。時刻だけを変えると `alreadyCaptured` になり、元の記録は更新されません。**作業ログを忘却した後の再送は新規保存になり得る**ため、再送待ちからも除外してください。[作業ログの重複判定](../../crates/memnive/src/worker/dispatcher/write.rs)も参照してください。

保存先を指定していない場合は `captureScopeUnset`、Off の場合は `captureOff` です。起動時に指定した原文用 Scope が見つからない、用途が違う、開けないなどの場合は `FAILED_PRECONDITION` になります。`session` の診断を確認してください。

## 忘却の対応付け

`persona_turn` で作業ログにも保存した発言と応答は人格のターンに対応付けます。作業ログの片方を忘れると、作業ログでは選んだ分だけ、人格では両方が消えます。人格会話の Scope を直接指定すると人格では両方が消え、作業ログは残ります。[忘却の下見と確認札](mcp-interface-and-search.md#忘却)で対象を確認してください。
