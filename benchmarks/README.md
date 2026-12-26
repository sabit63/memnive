# ベンチマーク

Memnive 本体の**知識グラフ生成（Claim / Topic / Entity）**と **`memory_read` の検索・抽出品質**を直接測るベンチマークです。外部エージェント役に小規模モデルを挟まず、`memnive-core` の正式な生成設定で構築した索引に対して MCP SDK から直接クエリを実行し、抽出した知識グラフ全文と `memory_read` 応答全文を保存して評価します。

## 構成

| ファイル・ディレクトリ             | 役割                                                                                                                              |
| ---------------------------------- | --------------------------------------------------------------------------------------------------------------------------------- |
| [corpus.mjs](corpus.mjs)           | 8 領域 16 課題（日常・旅行・執筆・研究・意思決定・履歴なし・設定変更・SQL 開発）＋無関係話題・遅延訂正を含む計 17 会話（35 発言） |
| [build.mjs](build.mjs)             | Worker IPC メソッド数を記録する計測用 debug ビルド（`target/context-bench/debug/memnive`）                                        |
| [run.mjs](run.mjs)                 | `lexical`・`luna`・`haiku` の各プロファイルで索引構築・知識ダンプ・112 クエリ・4 不変条件を実行                                   |
| [report.mjs](report.mjs)           | 保存済み結果の検証と定量比較表の出力                                                                                              |
| [report.test.mjs](report.test.mjs) | コーパス・採点・検証ロジックの単体テスト（外部通信なし）                                                                          |
| `results/{lexical,luna,haiku}/`    | 保存済みの実測結果（`meta.json`・`knowledge.json`・`queries.json`）                                                               |

## 測定条件（保存済みベースライン）

- 対象: Memnive コミット `c05b46f8`（`memnive-core` `3a372124`）、Node.js v26.15.0、計測用 **debug ビルド**（レイテンシ絶対値は参考値）
- 3 プロファイル（同一コーパス・同一 `cutoff` 境界で比較、`luna` / `haiku` は `queryVectorCache=false` にして全経路でクエリ埋め込みを含めた公平な比較を実施）:
  - **`lexical`**: Provider なし（Memnive 既定のローカル語彙検索のみ）
  - **`luna`**: 生成 `gpt-6-luna`（`memnive-core` 正式設定: 全段階 `medium`）＋ローカル Vector `text-embedding-bge-m3`（1024 次元）
  - **`haiku`**: 生成 `claude-haiku-5-5`（`memnive-core` 正式設定: `plan: xhigh`、`contents`/`entity: medium`）＋ローカル Vector `text-embedding-bge-m3`（1024 次元）
- 全プロファイルで 4 不変条件（`knownAt` 時点分離・`conversationOf` 会話限定・権限外 Scope 拒否・`charBudget=1200` ページ送り＋忘却後拒否）が通過しています。

## 1. 知識グラフ生成の比較

| プロファイル | Claims | Topics | Entities | 索引実時間 | 生成呼出 | 生成合計時間 | 入力トークン | 出力トークン | 合計トークン | キャッシュ入力 | 推論トークン | `Position` 内訳                                                                           |
| ------------ | -----: | -----: | -------: | ---------: | -------: | -----------: | -----------: | -----------: | -----------: | -------------: | -----------: | ----------------------------------------------------------------------------------------- |
| `lexical`    |      0 |      0 |        0 |       2.2s |        0 |           0s |            0 |            0 |            0 |              0 |            0 | —                                                                                         |
| `luna`       |     48 |     32 |       61 |     130.5s |       63 |       319.7s |      128,097 |       38,148 |      166,245 |         86,223 |       29,524 | `asserted=23, planned=8, performed=7, proposed=7, unconfirmed=2, withdrawn=1`             |
| `haiku`      |     52 |     22 |       40 |     165.8s |       54 |       431.7s |      225,522 |       94,254 |      319,776 |        175,493 |       84,097 | `asserted=26, planned=9, proposed=8, performed=5, approved=2, unconfirmed=1, withdrawn=1` |

## 2. `memory_read` 検索経路の比較（15 根拠課題＋1 履歴なし課題＝各 112 サンプル）

`absentFP` は履歴なし課題（`松江`）での初回候補数、`noise` は無関係発言の混入数合計、`foreign` は課題別ディストラクタ語の延べ出現数、`ms`・`IPC`・`args`・`response` は中央値（トークンは `js-tiktoken@1.0.21` の `o200k_base` 推定値）です。

| 経路                | プロファイル                 | 根拠到達 | 原文直接到達 | `absentFP` | `noise` | `foreign` |  遅延 (ms) | IPC | 引数 |        応答 |
| ------------------- | ---------------------------- | -------: | -----------: | ---------: | ------: | --------: | ---------: | --: | ---: | ----------: |
| `defaultSearch`     | `lexical`                    |    15/15 |        15/15 |          0 |       8 |         5 |       3.29 |   2 | 10.5 |       253.0 |
| `defaultSearch`     | `luna`                       |    15/15 |         1/15 |          0 |      17 |         5 |      52.53 |   1 | 10.5 |       397.5 |
| `defaultSearch`     | `haiku`                      |    15/15 |         0/15 |          0 |      34 |         8 |      54.11 |   1 | 10.5 |       445.0 |
| `memorySearch`      | `lexical`                    |    15/15 |        15/15 |          0 |       8 |         5 |       2.68 |   2 | 22.5 |       253.0 |
| `memorySearch`      | `luna`                       |    15/15 |        15/15 |          0 |       8 |         5 |      36.12 |   2 | 22.5 |       253.5 |
| `memorySearch`      | `haiku`                      |    15/15 |        15/15 |          0 |       8 |         5 |      35.29 |   2 | 22.5 |       251.5 |
| `promptSearch`      | `lexical`                    |    15/15 |        15/15 |          6 |      93 |        11 |       7.59 |   2 | 36.0 |       875.5 |
| `promptSearch`      | `luna`                       |    15/15 |         1/15 |          7 |      95 |        10 |      75.96 |   1 | 36.0 |     1,443.0 |
| `promptSearch`      | `haiku`                      |    15/15 |         0/15 |         16 |     174 |        16 |      77.00 |   1 | 36.0 |     2,001.5 |
| `recent`（既定 10） | `lexical` / `luna` / `haiku` |     8/15 |         8/15 |          0 |       8 |         5 | 2.95–34.54 |   1 | 10.5 |     203–205 |
| `recentAll`（100）  | `lexical` / `luna` / `haiku` |    15/15 |        15/15 |          0 |       8 |         5 | 3.38–36.96 |   2 | 15.5 | 253.5–255.5 |
| `searchThenSources` | `lexical`                    |    15/15 |        15/15 |          0 |       8 |         5 |       3.95 |   3 | 38.0 |       483.5 |
| `searchThenSources` | `luna`                       |    15/15 |         8/15 |          0 |      17 |         5 |      55.82 |   2 | 45.0 |       627.5 |
| `searchThenSources` | `haiku`                      |    15/15 |         7/15 |          0 |      34 |         8 |      53.48 |   2 | 45.0 |       683.0 |
| `timelineSearch`    | `lexical`                    |    15/15 |        15/15 |          0 |       8 |         5 |       3.62 |   2 | 14.5 |       290.5 |
| `timelineSearch`    | `luna`                       |    15/15 |        15/15 |          0 |      16 |         5 |      52.28 |   2 | 14.5 |       830.0 |
| `timelineSearch`    | `haiku`                      |    13/15 |        13/15 |          0 |      27 |         8 |      56.01 |   2 | 14.5 |       997.5 |

## 3. 抽出結果と `memory_read` 応答の直接評価

保存した `knowledge.json`（全 Claim / Topic / Entity）と `queries.json`（全応答全文）を直接確認した所見です。

1. **知識グラフの表現品質は `haiku`、生成コストとノイズ抑制は `luna` が優位**
   - **`haiku` の強み**:
     - `Position` の判定が正確です。レポート機能の一部採用（`rejection`）で採用項目を `approved`・提案を `proposed` に分離でき、通知の訂正（`correction`）も `proposed` に誤分類せず `planned` として抽出しました。
     - Topic（22 件）と Entity（40 件）の粒度が自然で、1 会話が素直にまとまります。
   - **`luna` の強みと課題**:
     - 知識生成の総トークンは `haiku` の約半分（166k vs 320k）、推論トークンは約 1/3（29.5k vs 84.1k）、索引実時間も約 35 秒短縮しています。
     - `defaultSearch` のノイズ（17 vs 34）や `promptSearch` の `absent` 誤ヒット（7 vs 16）も `haiku` より少なく抑えられています。
     - 一方で、通知訂正（`correction`）の Claim が `proposed` に分類され、本文中に内部メッセージ番号（`m2`）が混入する例がありました。また Entity が 61 件とやや過分割（「担当別レポートをopenのみ対象にする案」「maxRows を 100 にする変更」など）になりやすい傾向があります。
2. **`haiku` の `timelineSearch` が 13/15 に留まった原因**
   - `haiku` は `defaultSearch`・`memorySearch`・`promptSearch` で全 15/15 に到達しており、知識抽出漏れではありません。
   - `timeline: true` は候補を古い日時順（Oldest events first）に並べて 1 ページ（`charBudget: 6000`）へ詰めるため、意味検索で他話題の古い Claim まで広く拾った `correction` と `sql-rejection`（各 21 候補）では、1 ページ目に古い無関係 Claim が先に入り、対象が次ページへ押し出されました。`timeline` 検索でも話題を絞ったクエリや必要時のページ送りが重要になります。
3. **`lexical` と意味検索＋知識グラフの使い分け**
   - `defaultSearch` では 3 プロファイルとも短い話題名で 15/15 到達・`absent` 誤ヒット 0 件でした。
   - 語彙検索のみ（`lexical`）は最速（中央値 3.29 ms）・最小トークン（253）ですが、クエリ語が一致する前提です。
   - 知識グラフ＋意味検索（`luna` / `haiku`）は 1 IPC で構造化済みの Claim（`Position` / `Validity` 付き）を返せます。一方で、依頼全文をそのまま投げる `promptSearch` は全プロファイルで `absent` 誤ヒットとノイズが急増するため、短い話題名での `search` が有効です。
   - `recent`（既定 10 会話）は全プロファイルで 8/15 に留まるため、古い話題には `search` または `conversations: 100` が必要です。

## 再現手順

### 保存済み結果の再検証とテスト（外部通信・課金なし）

```sh
node --test benchmarks/report.test.mjs
node benchmarks/report.mjs
node benchmarks/report.mjs --details
```

### 新規測定の実行

[開発ガイド](../docs/development.md) に沿った開発環境（Node.js・pnpm・Rust）に加え、`luna` では `OPENAI_API_KEY`、`haiku` では `ANTHROPIC_API_KEY`、意味検索を使う場合はローカル HTTP Embedding サーバー（既定 `http://127.0.0.1:5455/v1/embeddings`、`text-embedding-bge-m3`）が必要です。

```sh
pnpm install --frozen-lockfile
pnpm run build:desktop
mkdir -p target/guidance-tokens
npm install --prefix target/guidance-tokens --ignore-scripts --no-save --no-audit --no-fund js-tiktoken@1.0.21
node benchmarks/build.mjs
node benchmarks/run.mjs reports/bench/new lexical luna haiku
node benchmarks/report.mjs reports/bench/new --details
```

特定プロファイルだけ実行する場合は末尾のプロファイル名を絞れます（例: `node benchmarks/run.mjs reports/bench/new lexical`）。Vector 接続先や索引タイムアウトは `BENCH_VECTOR_ENDPOINT`・`BENCH_VECTOR_MODEL`・`BENCH_VECTOR_DIMENSIONS`・`BENCH_INDEX_TIMEOUT_MS` で変更できます。
