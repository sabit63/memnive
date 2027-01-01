# ベンチマーク

Memnive 本体の**知識グラフ生成（Claim / Topic / Entity）**と **`memory_read` の検索・抽出品質**を直接測るベンチマークです。外部エージェント役に小規模モデルを挟まず、`memnive-core` の正式な生成設定で構築した索引に対して MCP SDK から直接クエリを実行し、抽出した知識グラフ全文と `memory_read` 応答全文を保存して評価します。

自然言語の依頼からエージェントが自分で検索条件や追加照会を選ぶ場合は、[MCP の運用方針と Codex による探索試験](mcp-recall/README.md) を参照してください。

## 構成

| ファイル・ディレクトリ                 | 役割                                                                                                      |
| -------------------------------------- | --------------------------------------------------------------------------------------------------------- |
| [corpus.mjs](corpus.mjs)               | 8 領域 19 課題（うち履歴なし 4 件）＋無関係話題・遅延訂正を含む 17 取込み会話（35 発言）                  |
| [build.mjs](build.mjs)                 | Worker IPC メソッド数を記録する計測用 debug ビルド（`target/context-bench/debug/memnive`）                |
| [run.mjs](run.mjs)                     | `lexical`・`vector`・`luna`・`haiku` の各プロファイルで索引構築・知識ダンプ・152 クエリ・4 不変条件を実行 |
| [report.mjs](report.mjs)               | 保存済み結果の検証と定量比較表の出力                                                                      |
| [report.test.mjs](report.test.mjs)     | コーパス・採点・検証ロジックの単体テスト（外部通信なし）                                                  |
| [mcp-recall/](mcp-recall/README.md)    | Codex 探索による `memory_read` 運用方針ベンチマークと `report.test.mjs`                                   |
| [temporal/](temporal/README.md)        | 時系列知識グラフの小規模ベンチマークと `temporal.test.mjs`                                                |
| `persona-review/`                      | 人格の応答レビュー用スクリプト群                                                                          |
| `results/{lexical,vector,luna,haiku}/` | 保存済みの実測結果（`meta.json`・`knowledge.json`・`queries.json`）                                       |

## 測定条件（保存済みベースライン）

- 対象: Memnive コミット `6890907c`（`memnive-core` `fe4b71d0`）、Node.js v26.15.0、計測用 **debug ビルド**（レイテンシ絶対値は参考値）
- 4 プロファイル（同一コーパス・同一 `cutoff` 境界で比較、Vector を使う構成は `queryVectorCache=false`）:
  - **`lexical`**: Provider なし（Memnive 既定のローカル語彙検索のみ）
  - **`vector`**: ローカル Vector `text-embedding-bge-m3`（1024 次元）のみ。知識生成なし
  - **`luna`**: 生成 `gpt-6-luna`（`memnive-core` 正式設定: 全段階 `medium`）＋ローカル Vector `text-embedding-bge-m3`（1024 次元）
  - **`haiku`**: 生成 `claude-haiku-5-5`（`memnive-core` 正式設定: `plan: xhigh`、`contents`/`entity: medium`）＋ローカル Vector `text-embedding-bge-m3`（1024 次元）
- 全プロファイルで 4 不変条件（`knownAt` 時点分離・`conversationOf` 会話限定・権限外 Scope 拒否・`charBudget=1200` ページ送り＋忘却後拒否）が通過しています。

## 1. 知識グラフ生成の比較

| プロファイル | Claims | Topics | Entities | 索引実時間 | 生成呼出 | 生成合計時間 | 入力トークン | 出力トークン | 合計トークン | キャッシュ入力 | 推論トークン |
| ------------ | -----: | -----: | -------: | ---------: | -------: | -----------: | -----------: | -----------: | -----------: | -------------: | -----------: |
| `lexical`    |      0 |      0 |        0 |       2.2s |        0 |         0.0s |            0 |            0 |            0 |              0 |            0 |
| `vector`     |      0 |      0 |        0 |       5.3s |        0 |         0.0s |            0 |            0 |            0 |              0 |            0 |
| `luna`       |     56 |     35 |       53 |     118.0s |       55 |       325.4s |      134,267 |       40,004 |      174,271 |        112,820 |       31,365 |
| `haiku`      |     55 |     21 |       41 |     153.2s |       54 |       419.0s |      245,422 |       92,659 |      338,081 |        192,948 |       82,387 |

`positionChecks` は、`Position` が一意に決まる 8 発言のうち、その発言を根拠にする Claim が期待する `Position` をすべて持っていた発言の数です。`handleLeaks` はコーパスの発言にない内部ハンドル（`m2`・`c1` など）を本文に含む生成記録の数、`speakerEntities` は発言者そのもの（`user`・`assistant` など）を名前にした Entity の数です。通らなかった発言と実際の `Position` は `--details` で確認できます。

| プロファイル | `Position` 内訳                                                                            | `positionChecks` | `handleLeaks` | `speakerEntities` |
| ------------ | ------------------------------------------------------------------------------------------ | ---------------: | ------------: | ----------------: |
| `luna`       | `approved=3, asserted=17, performed=7, planned=20, proposed=7, unconfirmed=1, withdrawn=1` |              8/8 |             0 |                 2 |
| `haiku`      | `approved=4, asserted=16, performed=6, planned=18, proposed=9, unconfirmed=1, withdrawn=1` |              7/8 |             0 |                 1 |

## 2. `memory_read` 検索経路の比較（15 根拠課題＋4 根拠なし課題、8 経路で各 152 サンプル）

経路ごとの検索語は次のとおりです。

- `defaultSearch`・`timelineSearch`・`memorySearch`・`searchThenSources`: 短い話題名（`query`）
- `promptSearch`: 依頼の全文（`prompt`）
- `paraphraseSearch`: 原文に出てこない言い換え（`paraphrase`）
- `recent`・`recentAll`: 短い話題名（`query`）で直近の会話を検索（既定の 10 会話と 100 会話）

列の意味は次のとおりです。

- `MRR`: 根拠のある 15 課題で、最初の応答の中で根拠を含む最初の記録の順位の逆数を平均した値です。届かなかった課題は 0 として数えます。`timelineSearch` はページの中を古い順に並べるため、関連度の順位ではなく表示の順位になります。
- `absentFP`: 根拠のない 4 課題で、最初の応答が返した候補数の合計です。
- `noise`: 無関係な発言の混入数の合計、`foreign`: 課題ごとの紛らわしい語の延べ出現数です。
- 続き: 最初の応答が 1 ページに収まらず、続きのページがあった回数です。続きのページは読んでいません。
- 遅延・IPC・引数・応答: 中央値です（トークンは `js-tiktoken@1.0.21` の `o200k_base` 推定値）。

| 経路                | プロファイル                            | 根拠到達 | 原文直接到達 | `MRR` | `absentFP` | `noise` | `foreign` | 続き |  遅延 (ms) | IPC | 引数 |    応答 |
| ------------------- | --------------------------------------- | -------: | -----------: | ----: | ---------: | ------: | --------: | ---: | ---------: | --: | ---: | ------: |
| `defaultSearch`     | `lexical` / `vector`                    |    15/15 |        15/15 | 0.833 |          1 |       9 |         6 |    0 | 2.84–32.90 |   2 |   10 | 242–248 |
| `defaultSearch`     | `luna`                                  |    15/15 |         1/15 | 0.872 |         19 |      30 |         7 |    0 |      42.08 |   1 |   10 |     478 |
| `defaultSearch`     | `haiku`                                 |    15/15 |         0/15 | 0.956 |          7 |      18 |         6 |    0 |      42.76 |   1 |   10 |     352 |
| `memorySearch`      | `lexical` / `vector` / `luna` / `haiku` |    15/15 |        15/15 | 0.833 |          1 |       9 |         6 |    0 | 2.17–30.82 |   2 |   22 | 239–248 |
| `paraphraseSearch`  | `lexical`                               |     6/15 |         6/15 | 0.300 |         11 |      25 |         5 |    0 |       2.44 |   1 |   16 |     238 |
| `paraphraseSearch`  | `vector`                                |    11/15 |        11/15 | 0.617 |         15 |      30 |         8 |    0 |      35.08 |   2 |   16 |     261 |
| `paraphraseSearch`  | `luna`                                  |    14/15 |         1/15 | 0.656 |         22 |      38 |        11 |    0 |      44.10 |   1 |   16 |     491 |
| `paraphraseSearch`  | `haiku`                                 |    11/15 |         0/15 | 0.606 |         20 |      45 |        10 |    0 |      40.14 |   1 |   16 |     463 |
| `promptSearch`      | `lexical`                               |    15/15 |        15/15 | 0.967 |         34 |     121 |        18 |    0 |       7.11 |   2 |   35 |     882 |
| `promptSearch`      | `vector`                                |    15/15 |        15/15 | 0.933 |         35 |     124 |        19 |    0 |      51.52 |   2 |   35 |     943 |
| `promptSearch`      | `luna`                                  |    15/15 |         1/15 | 0.911 |         29 |     108 |        15 |    0 |      68.55 |   1 |   35 |    1252 |
| `promptSearch`      | `haiku`                                 |    15/15 |         0/15 | 0.967 |         54 |     139 |        19 |    0 |      68.31 |   1 |   35 |    1591 |
| `recent`            | `lexical` / `vector` / `luna` / `haiku` |     8/15 |         8/15 | 0.467 |          1 |       9 |         6 |    0 | 2.54–28.37 |   1 |   10 | 183–186 |
| `recentAll`         | `lexical` / `vector` / `luna` / `haiku` |    15/15 |        15/15 | 0.833 |          1 |       9 |         6 |    0 | 3.19–31.57 |   2 |   15 | 241–250 |
| `searchThenSources` | `lexical` / `vector`                    |    15/15 |        15/15 | 0.833 |          1 |       9 |         6 |    0 | 3.60–32.32 |   3 |   38 | 470–474 |
| `searchThenSources` | `luna`                                  |    15/15 |         7/15 | 0.872 |         19 |      30 |         9 |    0 |      44.57 |   2 |   45 |     670 |
| `searchThenSources` | `haiku`                                 |    15/15 |         9/15 | 0.956 |          7 |      18 |         8 |    0 |      42.09 |   2 |   45 |     521 |
| `timelineSearch`    | `lexical` / `vector`                    |    15/15 |        15/15 | 0.828 |          1 |       9 |         6 |    0 | 3.09–31.86 |   2 |   14 | 285–287 |
| `timelineSearch`    | `luna`                                  |    15/15 |        15/15 | 0.767 |         20 |      26 |         7 |    2 |      45.38 |   2 |   14 |     991 |
| `timelineSearch`    | `haiku`                                 |    15/15 |        15/15 | 0.798 |          8 |      15 |         6 |    2 |      43.42 |   2 |   14 |     794 |

## 3. 抽出結果と `memory_read` 応答の直接評価

保存した `knowledge.json`（全 Claim / Topic / Entity）と `queries.json`（全応答全文）を直接確認した所見です。知識の生成は実行ごとに結果が変わるため、生成に関する数字はこの 1 回の値です。

1. **生成コストは `luna` が優位**
   - `luna` の生成の総トークンは `haiku` の約半分（174k と 338k）、推論トークンは約 4 割（31k と 82k）で、索引の実時間も約 35 秒短く済みました。
   - `luna` は `Position` の検査を 8/8 で通りました。`haiku` は 7/8 で、結末の提案（「灯台が消える結末も候補にしませんか？」）を根拠にする Claim ができませんでした。
   - `luna` は Entity が 53 件と多く、細かく分かれる傾向があります（`haiku` は 41 件）。
   - 発言者そのものを名前にした Entity は、`luna` で 2 件、`haiku` で 1 件でした。内部ハンドルの混入は、どちらも 0 件でした。
2. **言い換えの検索語には、知識グラフと意味検索が効く**
   - `paraphraseSearch` の到達は、`lexical` 6/15、`vector` 11/15、`haiku` 11/15、`luna` 14/15 でした。Vector だけで 5 課題に届き、知識グラフを足すと `luna` ではさらに 3 課題に届きました。`haiku` は Vector だけの構成と同じ数でした。
   - 順位は元の検索語より下がります（`haiku` の `MRR` は 0.956 から 0.606、`luna` は 0.872 から 0.656）。根拠のない課題への候補も増えます（`absentFP` は 11〜22）。
3. **知識グラフを使う構成は、根拠のない課題にも候補を返す**
   - 短い話題名の検索での `absentFP` は、`lexical` と `vector` が 1 件、`luna` が 19 件、`haiku` が 7 件でした。内訳は「バックアップ」（設定の話題に近い）が 5〜12 件、「請求一覧」（SQL の話題に近い）が 2〜7 件で、「松江」と「仙台」は 0 件です。
   - 同じ構成でも Memory だけを探す `memorySearch` は 1 件なので、増えた候補は Claim・Topic・Entity の側から来ています。
4. **`timelineSearch` は全構成で 15/15 に到達**
   - 関連度の高い候補を先にページへ入れ、ページの中を古い順に並べます。`luna` と `haiku` では 2 課題（`rejection`・`sql-rejection`）で続きのページがありましたが、根拠は 1 ページ目に入りました。
5. **原文の検索語が分かっているなら `lexical` で足りる**
   - 短い話題名の検索では、`lexical` と `vector` の到達・`MRR`・混入は同じで、違いは遅延（中央値 2.84 ms と 32.90 ms）だけでした。
   - 依頼の全文をそのまま渡す `promptSearch` は、全構成で `absentFP`（29〜54）と `noise`（108〜139）が大きく増えます。短い話題名での `search` が有効です。
   - `recent`（既定 10 会話）は全構成で 8/15 に留まるため、古い話題には `search` か `conversations: 100` が必要です。

## 再現手順

### 保存済み結果の再検証とテスト（外部通信・課金なし）

```sh
node --test benchmarks/report.test.mjs
node benchmarks/report.mjs
node benchmarks/report.mjs --details
```

### 新規測定の実行

[開発ガイド](../docs/dev/development.md) に沿った開発環境（Node.js・pnpm・Rust）に加え、`luna` では `OPENAI_API_KEY`、`haiku` では `ANTHROPIC_API_KEY`、意味検索を使う場合はローカル HTTP Embedding サーバー（既定 `http://127.0.0.1:5455/v1/embeddings`、`text-embedding-bge-m3`）が必要です。

```sh
pnpm install --frozen-lockfile
pnpm run build:desktop
mkdir -p target/guidance-tokens
npm install --prefix target/guidance-tokens --ignore-scripts --no-save --no-audit --no-fund js-tiktoken@1.0.21
node benchmarks/build.mjs
node benchmarks/run.mjs reports/bench/new lexical vector luna haiku
node benchmarks/report.mjs reports/bench/new --details
```

特定プロファイルだけ実行する場合は末尾のプロファイル名を絞れます（例: `node benchmarks/run.mjs reports/bench/new vector`）。Vector 接続先・モデル・索引タイムアウトは `BENCH_VECTOR_ENDPOINT`・`BENCH_VECTOR_MODEL`・`BENCH_INDEX_TIMEOUT_MS` で変更できます。
