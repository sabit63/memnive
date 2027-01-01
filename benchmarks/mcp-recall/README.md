# MCP の運用方針と Codex による探索試験

[Issue #11](https://github.com/sabit63/memnive/issues/11) で、話題とおおよその時期から、AI が当時の提案・撤回・決定をたどれるか調べた。[検索の案内](../../docs/references/mcp-interface-and-search.md#話題と発言時期から経緯をたどる)には **E 案**を採用した。対象期間が確かなら `observedPeriod`、時期が曖昧なら `search` の `nearTime` を優先する。繰り返す話題で対象の時期が分かる場合は期間を絞る。

## 変更箇所を選んだ理由

- [ホストの指示](../../crates/memnive/src/integration/adapters.rs)と [Server Instructions](../../crates/memnive/src/mcp/tools.rs) は、手元の情報で足りるときの照会省略や、履歴を読む前の `session` による権限確認を案内する。[recall / resume](../../crates/memnive/src/integration/skills.rs) は明示的に使う手順で、通常の依頼では参照されない。
- [入力契約](../../contracts/src/mcp-memory.ts)に日時引数の説明はあったが、検索時の選び方と入力例が不足していた。期間を絞ると検索結果への後続発言の自動補足も止まる。初回の測定では期間引数の拒否が履歴参照 28 試行中 7 件あり、検索語を含まない返答には追加の `context` が役立った。
- [`memory_read` の説明](../../crates/memnive/src/mcp/tools/read_description.rs)に発言期間の RFC 3339 入力例と、記録時点の `knownAt`・Claim 適用期間の `validPeriod` との区別を加えた。根拠がそろえば終了する指示は維持した。

## 比較結果

### 期間の入力例の効果

`e079a04` で変更前も含めて同じ 8 問を再測定した。各案 32 試行。日時の拒否は一度でも拒否された試行を数えた。

| 案                     | 初回に指定月で検索 | 日時の拒否 | 初回到達 | 最終到達 | MCP 呼出し | 応答トークン |
| ---------------------- | -----------------: | ---------: | -------: | -------: | ---------: | -----------: |
| 変更前                 |               3/12 |      11/28 |     6/24 |    24/24 |         88 |       23,644 |
| A 期間の入力例         |              12/12 |       0/28 |    13/24 |    24/24 |         81 |       23,242 |
| B さらに追加探索を案内 |              12/12 |       0/28 |    14/24 |    24/24 |         79 |       22,554 |

### 時期が曖昧な場合の使い分け

`11304d0` で曖昧な質問を 6 問追加し、[4 案](variants.mjs)を同じ 14 問で測定した。先の 8 問の集計とは分けた。下表は時期が曖昧な 8 問に限る。別件は指定した発言以外の本文を試行ごとに重複を除いて合算した。

| 案とログの名前                             | 初回・語彙のみ | 初回・固定グラフ | 初回合計 | 1 照会で終了 | 最終到達 | 別件 | MCP 呼出し | 応答トークン |
| ------------------------------------------ | -------------: | ---------------: | -------: | -----------: | -------: | ---: | ---------: | -----------: |
| A 入力例 `period`                          |          12/16 |            12/16 |    24/32 |        17/32 |    32/32 |   34 |         85 |       23,153 |
| C A に近い日時を優先する指示を追加 `near`  |          14/16 |            12/16 |    26/32 |        23/32 |    32/32 |   99 |         74 |       30,230 |
| D 使い分けと期間を外す再検索 `conditional` |          14/16 |            12/16 |    26/32 |        22/32 |    32/32 |   74 |         77 |       29,427 |
| E 使い分けのみ `choice`                    |          14/16 |            12/16 |    26/32 |        20/32 |    32/32 |   85 |         79 |       30,748 |

**D と E の初回到達の成否は 32 組すべてで一致した。** E でも必要な追加探索ができたため、期間を外して再検索するよう促す一文を省いた。全ツール定義は変更前 5,714、A 5,787、C 5,797、D 5,826、E 5,814 トークン。E が探索コストを安定して下げる効果は確認できていない。

- **時期のずれ**（`drift`）。「8 月前後の遠雷」の記録は 6 月 24 日。A は 4 回とも初回の期間外で、C・D・E は `nearTime` で 4 回とも初回に取得した。
- **毎年繰り返す話題**（`annual`）。21 年分の山吹会の会費から 2014 年夏を探した。A の初回到達は 4/4、C・D・E は 2/4。固定グラフでは E も `nearTime` を選び、46 候補から目的の年を拾えず、期間を絞って回復した。
- **複数会話**（`bridge`）。D・E とも全 4 回で「白樺」から識別子 `RIV-473` を見つけ、別会話の撤回と再決定までたどった。検索語も変わり、対象発言はすべて当初の期間内だったため、期間を外す必要性は未確認。

### 全 14 問での確認

| 指標                          |      A |      C |      D |      E |
| ----------------------------- | -----: | -----: | -----: | -----: |
| 経緯を問う 12 問での初回到達  |  33/48 |  36/48 |  36/48 |  36/48 |
| 履歴参照 52 試行の MCP 呼出し |    141 |    132 |    134 |    136 |
| 応答トークン                  | 39,955 | 50,412 | 54,381 | 53,444 |

全案で最終到達と回答での経緯の復元は 48/48、月が明確な 3 問での初回の対象月指定は 12/12。履歴参照 52/52 で `session` の応答を待ち、引数エラーは 0 件。記録にない出展料を送料と誤認した回答も、履歴不要の書き換えでの照会も各 0/4 だった。

## 測定方法

- 2026-12-31、Codex CLI 0.180.0、`gpt-6.3-astra`、effort `medium`。[質問と合成データ](fixture.mjs)・[曖昧な時期の追加例](approximate.mjs)は 2005〜2025 年の 180 会話・191 発言。語彙検索のみと[手製の固定グラフ](seed.rs)の 2 構成で各 2 回、4 案で計 224 試行。時計と乱数は固定していない。
- 構成ごとに同じ読取り専用 Worker を使い、`tools/list` の `memory_read` 説明だけを差し替えた。各試行は独立したセッションに自然文の依頼だけを渡した。現在の実装で再測定するときは採用済みの E を置換する。
- [自動集計](report.mjs)は、必要な発言のすべてが原文または対応する Claim の全文で読めたときに到達とする。参照 ID だけでは数えない。初回は `session` 以外の最初の呼出しで、引数エラーも含む。最終は試行内の応答の和集合。呼出しと応答量は `session` を含み、トークンは `o200k_base` で推定した。
- 最終回答は案名・構成・呼出し履歴を伏せて AI が全件を確認した。発言内容の真偽は採点せず、当時の経緯を復元できたかを判定した。単一モデルと合成データによる少数反復で、実環境や自動生成グラフでの効果は未検証。

## 再現手順

[開発環境](../../docs/dev/development.md)を用意し Cargo の依存をキャッシュしてから、リポジトリ直下で実行する。出力先には未作成のディレクトリを指定する。次のテストと事前確認はローカルで完結する。

```sh
node --test benchmarks/mcp-recall/report.test.mjs
pnpm run build:desktop
node benchmarks/build.mjs --mcp-recall
mkdir -p reports/bench
node benchmarks/mcp-recall/run.mjs --probe reports/bench/product-probe
node benchmarks/mcp-recall/run.mjs --compare-probe reports/bench/compare-probe
```

**`--live` と `--compare-live` は合成質問と取得した記録をモデルへ送り、Codex CLI の利用枠を消費する。** 製品単体なら前者、4 案比較なら後者を選ぶ。末尾に課題 ID を指定するとその課題だけを実行する。

```sh
node benchmarks/mcp-recall/run.mjs --live reports/bench/product lexical 1 drift
node benchmarks/mcp-recall/run.mjs --compare-live reports/bench/compare both 2
```

集計はモデルを呼ばない。試行条件、参照、引数、応答、最終回答の JSON は `reports/bench/` 以下に保存し、Git の管理対象から外す。出力先を指定して再集計できる。最終回答の経緯と別件の誤採用は各試行の `answer` を個別に確認する。

```sh
npm install --prefix target/guidance-tokens --ignore-scripts --no-save --no-audit --no-fund js-tiktoken@1.0.21
node benchmarks/mcp-recall/report.mjs reports/bench/compare
node benchmarks/mcp-recall/report.mjs reports/bench/compare --vague
node benchmarks/mcp-recall/report.mjs reports/bench/compare --by-task
node benchmarks/mcp-recall/report.mjs reports/bench/compare --trace annual
```
