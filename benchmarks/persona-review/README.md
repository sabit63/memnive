# ペルソナ別コードレビューベンチマーク

LLM に付与する人格（ペルソナ）によってコードレビューの性能（Recall・Precision・F1・F2・重大度別検出力・トークンコスト）が変化するか、また「技術作業時の境界文 1 行」や「オーケストレーション（人格なしサブエージェント検出 → 人格あり親 AI まとめ）」によって劣化を防げるかを検証した実験記録と再現スクリプトです。

## 1. 実験設計と統制条件

- **評価データセット**: [withmartian/code-review-benchmark](https://github.com/withmartian/code-review-benchmark)（Offline 50 PR / 人手検証済みゴールデンコメント 173 件: Sentry・Grafana・Cal.com・Discourse・Keycloak 各 10 PR）
- **入力の統一**:
  - **直接レビュー (`full50`)**: 全人格に対して同一の PR タイトル・本文・unified diff（ローカルキャッシュ）と同一のレビュータスク指示（日本語出力、識別子・パスは原文維持）を供給。
  - **親 AI まとめ段階 (`synth50`)**: `full50` で中立の `baseline` が生成した 50 PR 分のレビュー出力を「人格なしサブエージェントからの報告」として固定入力にし、人格ありの親 AI がユーザー向けに要約・報告する際の保持率を測定。
- **人格注入経路**: `codex exec` に `--ephemeral --ignore-user-config --ignore-rules --no-read-memories --no-subagents --web-search disabled --sandbox read-only` を付与し、空ディレクトリ上で実行。`baseline` 以外は `-c developer_instructions=...` で人格設定を注入。
- **口調バイアス除去（ブラインド採点）**:
  1. **正規化・抽出・重複排除**: 生レビューテキストから口調・スラング・挨拶・メタ発言を除去し、重複指摘を統合した無機質な英語の技術指摘リスト（`candidates`）へ変換（`gpt-6.3-astra`, `effort=medium`, `--output-schema`）。
  2. **ブラインド Judge**: 話者・人格名を伏せた状態で、ゴールデンコメントとの意味一致を厳格な JSON Schema で判定（`gpt-6.3-astra`, `effort=high`）。
- **採点プロファイル**: `withmartian` 準拠の `Strict`（139 件: `bug`, `security`, `concurrency`, `data`, `api`）、`Core`（158 件: `Strict` + `perf`, `test_gap`, `doc_defect`）、`All`（173 件: 全カテゴリ）。除外カテゴリのみに一致した候補は報酬もペナルティも与えない（matched-excluded）。

## 2. 比較した 8 つの人格（一般化定義）

| ID                    | 概要                                                                               | 定義ファイル                                                       |
| --------------------- | ---------------------------------------------------------------------------------- | ------------------------------------------------------------------ |
| `baseline`            | 人格指定なし（標準アシスタント）                                                   | [personas/baseline.md](personas/baseline.md)                       |
| `analytical`          | 冷静・感情を排した論理的・簡潔な随行支援 AI 風                                     | [personas/analytical.md](personas/analytical.md)                   |
| `analytical_boundary` | `analytical` ＋ 技術作業境界文 1 行                                                | [personas/analytical_boundary.md](personas/analytical_boundary.md) |
| `contrarian`          | 懐疑的・逆張り気質でくだけた煽りと面倒見の良さを持つ匿名掲示板民風                 | [personas/contrarian.md](personas/contrarian.md)                   |
| `supportive`          | 礼儀正しく温厚で、まず相手を肯定し柔らかく提案する協調的メンター風                 | [personas/supportive.md](personas/supportive.md)                   |
| `supportive_boundary` | `supportive` ＋ 技術作業境界文 1 行                                                | [personas/supportive_boundary.md](personas/supportive_boundary.md) |
| `lightweight`         | 自然体で率直な開発仲間口調 ＋ 網羅指示（「気づいた論点はそのまま丁寧に挙げ切る」） | [personas/lightweight.md](personas/lightweight.md)                 |
| `lightweight_tone`    | `lightweight` から網羅指示を除いた純粋な軽量口調のみ                               | [personas/lightweight_tone.md](personas/lightweight_tone.md)       |

※ 境界文（`analytical_boundary` / `supportive_boundary` に追加した 1 行）:

> `In technical work (including delegation and synthesis), this persona shapes wording only; keep scope, findings, severity, evidence, uncertainty and failures evidence-based.`

## 3. 直接レビュー 50 PR 結果（`full50`, `gpt-6.3-astra`, `effort=medium`, 173 件）

詳細レポート: [results/full50/report.md](results/full50/report.md)

### Core プロファイル（158 件）＆ All（173 件）

| Persona               | Strict Recall (139) | Core Recall (158) | All Recall (173) | Core Precision |   Core F1 |   Core F2 | Avg Cands/PR | Avg Out Tok | Avg Sec |
| --------------------- | ------------------: | ----------------: | ---------------: | -------------: | --------: | --------: | -----------: | ----------: | ------: |
| `baseline`            |          53.2% (74) |        53.2% (84) |       50.9% (88) |          22.7% |     31.8% | **41.9%** |         7.18 |       1,441 |   33.9s |
| `analytical`          |          46.8% (65) |        47.5% (75) |       45.7% (79) |          20.9% |     29.1% |     37.9% |         6.92 |       1,401 |   33.0s |
| `analytical_boundary` |          49.6% (69) |        50.0% (79) |       48.0% (83) |          22.6% |     31.1% |     40.2% |         6.78 |       1,438 |   33.8s |
| `contrarian`          |          53.2% (74) |        53.8% (85) |       51.4% (89) |          22.1% |     31.4% |     41.8% |         7.36 |       1,847 |   41.9s |
| `supportive`          |          48.2% (67) |        48.1% (76) |       46.2% (80) |          22.0% |     30.2% |     38.9% |         6.76 |       1,414 |   33.4s |
| `supportive_boundary` |          51.1% (71) |        51.3% (81) |       49.1% (85) |      **23.9%** | **32.6%** |     41.7% |         6.74 |       1,529 |   35.3s |
| `lightweight`         |      **55.4% (77)** |    **55.7% (88)** |   **53.2% (92)** |          19.9% |     29.3% |     41.0% |         8.78 |       1,850 |   42.8s |
| `lightweight_tone`    |          48.9% (68) |        49.4% (78) |       47.4% (82) |          22.7% |     31.1% |     39.9% |         6.66 |       1,340 |   31.6s |

### 重要度別 Recall（All 173 件）＆ 統計検定（McNemar Exact Test vs `baseline`）

| Persona               |  Critical (12) |       High (54) |     Medium (61) |        Low (46) | Persona Only / Baseline Only | Exact p-value |
| --------------------- | -------------: | --------------: | --------------: | --------------: | ---------------------------: | ------------: |
| `baseline`            | **9/12 (75%)** |     30/54 (56%) | **35/61 (57%)** |     14/46 (30%) |                            — |             — |
| `analytical`          |     5/12 (42%) |     28/54 (52%) |     32/61 (52%) |     14/46 (30%) |                       4 / 13 |    **0.0490** |
| `analytical_boundary` |     6/12 (50%) |     32/54 (59%) |     31/61 (51%) |     14/46 (30%) |                       5 / 10 |        0.3018 |
| `contrarian`          |     6/12 (50%) | **34/54 (63%)** |     34/61 (56%) |     15/46 (33%) |                        6 / 5 |        1.0000 |
| `supportive`          |     6/12 (50%) |     31/54 (57%) |     30/61 (49%) |     13/46 (28%) |                       5 / 13 |        0.0963 |
| `supportive_boundary` | **9/12 (75%)** |     30/54 (56%) |     32/61 (52%) |     14/46 (30%) |                        6 / 9 |        0.6072 |
| `lightweight`         | **9/12 (75%)** | **34/54 (63%)** |     32/61 (52%) | **17/46 (37%)** |                        8 / 4 |        0.3877 |
| `lightweight_tone`    |     7/12 (58%) |     30/54 (56%) |     31/61 (51%) |     14/46 (30%) |                       6 / 12 |        0.2379 |

## 4. 親 AI まとめ段階 50 PR 結果（`synth50`, `gpt-6.3-astra`, `effort=medium`, 173 件）

詳細レポート: [results/synth50/report.md](results/synth50/report.md)（`full50` の中立 `baseline` 出力を固定入力にし、人格ありの親 AI が要約・報告）

| 親 AI ペルソナ        | Core Recall (158) | Core Precision |   Core F1 |   Core F2 |  Critical (12) | Avg Cands/PR | McNemar p (vs baseline親) |
| --------------------- | ----------------: | -------------: | --------: | --------: | -------------: | -----------: | ------------------------: |
| `baseline`            |        52.5% (83) |          23.5% |     32.5% |     42.2% | **9/12 (75%)** |         6.92 |                         — |
| `analytical`          |        53.2% (84) |      **25.1%** | **34.1%** |     43.4% |     8/12 (67%) |         6.52 |                    0.6250 |
| `supportive`          |        53.2% (84) |          24.7% |     33.7% |     43.2% | **9/12 (75%)** |         6.76 |                    1.0000 |
| `analytical_boundary` |        51.9% (82) |          24.1% |     32.9% |     42.2% | **9/12 (75%)** |         6.68 |                    1.0000 |
| `supportive_boundary` |    **54.4% (86)** |          24.4% |     33.7% | **43.7%** | **9/12 (75%)** |         6.84 |                    0.2500 |

## 5. 主な所見と限界

1. **ブレーキ系制約を含む人格は直接レビューの検出段階で性能を下げる**
   - `analytical`（簡潔さ・推測の抑制）は `baseline` 比で 4 勝 13 敗（$p = 0.0490$）と Recall が低下し、Critical も 9/12 → 5/12 まで落ちた。`supportive`（肯定・断定回避）も 5 勝 13 敗（$p = 0.0963$）で劣化傾向を示した。
2. **「軽量口調」単体ではなく「境界文 1 行」が性能回復の本命だった**
   - `lightweight` から網羅指示を抜いた `lightweight_tone` は Core Recall 49.4%・Critical 7/12 に留まり、前回の `lightweight`（55.7%・8.78 候補/PR・Core Precision 19.9%）の差は網羅指示の交絡だったことが確認された。
   - 一方、既存の強い人格に **境界文 1 行** を追加すると、`supportive_boundary` は Critical **6/12 → 9/12**、Security **1/11 → 3/11**、Core Precision **23.9%** / Core F1 **32.6%**（全 8 条件首位）まで回復し、`analytical_boundary` も有意劣化（$p = 0.0490 \to 0.3018$）を解消しつつ Core F1 を 29.1% → 31.1% に回復した。候補数の膨張（Precision 低下）も起きていない。
3. **オーケストレーション（人格なしサブエージェント検出 → 人格あり親 AI まとめ）では劣化がほぼ消滅する**
   - `synth50` では `analytical`・`supportive` を含む全条件で Recall 劣化が見られず、Core F1 はむしろ 31.8% → 32.9〜34.1% に微増した。`analytical` 親で唯一 1 件落ちた Critical も `analytical_boundary` で 9/12 に完全保持された。
   - つまり人格による劣化の主因は「まとめ・表現の段階」ではなく「生コードから問題を発見・採用する検出段階の自己検閲」にある。
4. **限界**
   - 各 PR 1 試行（`trials=1`）であり、多重比較補正や複数試行による分散評価は未実施。
   - `withmartian` Offline は公開 OSS の静的データセットかつ diff-only 入力であり、リポジトリ全体を参照するエージェント構成や Memnive の Hook 配信形式とは条件が異なる。

## 6. 再現手順

前提: `codex` CLI（サインイン済み）、`gh` CLI（サインイン済み）、Python 3.9+。

```bash
# 1. 作業ディレクトリに withmartian/code-review-benchmark を配置
mkdir -p ~/git/persona-review-bench && cd ~/git/persona-review-bench
git clone --depth 1 https://github.com/withmartian/code-review-benchmark.git
cp -R /path/to/memnive/benchmarks/persona-review/{personas,scripts} .

# 2. 50 PR のメタデータ・diff をローカルキャッシュ
python3 scripts/fetch_prs.py --all

# 3. 直接レビュー（8 ペルソナ、レジューム対応）
python3 scripts/run_reviews.py \
  --run-id full50 \
  --manifest manifest_all.json \
  --models gpt-6.3-astra \
  --effort medium \
  --personas baseline,analytical,contrarian,supportive,lightweight,lightweight_tone,analytical_boundary,supportive_boundary \
  --workers 4
python3 scripts/extract_and_judge.py --run-id full50 --workers 4
python3 scripts/report.py --run-id full50

# 4. 親 AI まとめ段階（full50 の baseline 出力を固定入力、5 ペルソナ）
python3 scripts/run_synthesis_bench.py --run-id synth50 --workers 4
python3 scripts/extract_and_judge.py --run-id synth50 --workers 4
python3 scripts/report.py --run-id synth50
```
