# 会話の識別と方針の変遷

Codex CLI 0.177.3、`gpt-6-luna`（low）、意味検索なし。一時ホームに合成会話を取り込み、各試行は独立した新規セッションで実行した。検索の初回引数を指定した条件であり、モデルが自発的に新機能を選ぶ割合は評価していない。

## #109 会話の取り違え

[#106 最終版の 10 試行](../decisions/after/trials.jsonl)を基準として、[会話ラベル追加後](conversation/trials.jsonl)に同じ 5 課題を 2 周した。採点は正しい結論と原文の引用の両方を要求する。誤採用と誤却下は、それぞれ正解がその判定以外のときに採用または却下と回答した件数。

| 指標             | #106 最終版 |  #109 |
| ---------------- | ----------: | ----: |
| 正答             |        9/10 | 10/10 |
| 誤採用           |           0 |     0 |
| 誤却下           |           1 |     0 |
| 初回で根拠を取得 |       10/10 | 10/10 |
| 追加照会の合計   |          10 |    10 |

提案のみの案件に別案件の撤回を引用する誤りは今回の再測定では発生しなかった。追加照会でモデルが `conversationOf` を使った回数は 0。表示と案内を含む小規模な比較で、絞り込み自体の効果は断定できない。絞り込みは Rust の `conversation_search_is_scoped_before_ranking_and_rechecks_the_anchor` で、件数制限・Scope・時点・ページ送り・起点の忘却を検証する。

## #110 方針の変化

[7 課題](../policies.mjs)で [#109 の通常検索](before/trials.jsonl)と [#110 の timeline 指定](after/trials.jsonl)を各 1 周比較した。初回引数の違いは時系列指定と、インポート時に測った実際の記録時点。過去時点の課題では第 1 陣を取り込んだ直後の `knownAt` を使用し、後日の訂正や遅れて取り込む古い発言を第 2 陣で追加した。

| 指標                     | 通常検索 | 時系列表示 |
| ------------------------ | -------: | ---------: |
| 結論と根拠の両方が正しい |      6/7 |        7/7 |
| 誤採用／誤却下           |     1／0 |       0／0 |
| 根拠に未到達             |        1 |          0 |
| 追加照会の合計           |        6 |          5 |

通常検索では等高線の提案から 7 発言後の撤回を見落とした。時系列表示では訂正前の記録時点で採用、現在は却下と回答した。別会話での明示的な変更、古い記録の後日取り込み、移行案のみの却下、同一会話の別件、矛盾の未解消は前後とも正答。各条件とも取得できた根拠は初回応答に含まれた。追加照会には根拠取得後の再確認も含め、権限確認と内部の Worker 呼び出しは含めない。時系列表示は 1 ページで最大 3 会話の周辺発言を内部で照会する。全履歴の調査や自動判定は行わない。モデル試験は Memory を対象にし、Claim の期間や根拠参照は Rust テストで確認した。

## 再現

保存済みの試行を再集計するにはリポジトリのルートで次を実行する。

```sh
node benchmarks/mcp-resume/decision-report.mjs benchmarks/mcp-resume/policy-results --conversation
node benchmarks/mcp-resume/decision-report.mjs benchmarks/mcp-resume/policy-results --policies
```

新規測定は [#105 の前提条件](../README.md)で比較する各バイナリを用意する。未コミットのビルドのため各条件は `meta.json` の `binarySha256` で区別する。次の 3 コマンドで 24 試行の利用枠を消費する。#109 のみを再現する場合は #106 時点のバイナリ（`aa8481e8`）と比較したいバイナリをそれぞれ `before`、`after` に `--decisions` で出力して通常の比較スクリプトに渡してもよい。

```sh
out=reports/policy/new
MEMNIVE_RUST_TEST_BINARY=target/memnive-109 node benchmarks/mcp-resume/run.mjs "$out/conversation" --decisions
MEMNIVE_RUST_TEST_BINARY=target/memnive-109 node benchmarks/mcp-resume/run.mjs "$out/before" --policy-before
MEMNIVE_RUST_TEST_BINARY=target/memnive-110 node benchmarks/mcp-resume/run.mjs "$out/after" --policy-after
node benchmarks/mcp-resume/decision-report.mjs "$out" --conversation
node benchmarks/mcp-resume/decision-report.mjs "$out" --policies
```
