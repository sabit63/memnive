# ペルソナ別コードレビューベンチマーク

LLM に付与する人格（ペルソナ）によってコードレビューの性能（Recall・Precision・F1・F2・重大度別検出力・トークンコスト）が変化するかを検証した実験記録と再現スクリプトです。

## 1. 実験設計と統制条件

- **評価データセット**: [withmartian/code-review-benchmark](https://github.com/withmartian/code-review-benchmark)（Offline 50 PR / 人手検証済みゴールデンコメント 173 件: Sentry・Grafana・Cal.com・Discourse・Keycloak 各 10 PR）
- **入力の統一**: 全人格に対して同一の PR タイトル・本文・unified diff（ローカルキャッシュ）と同一のレビュータスク指示（日本語出力、識別子・パスは原文維持）を供給。
- **人格注入経路**: `codex exec` に `--ephemeral --ignore-user-config --ignore-rules --no-read-memories --no-subagents --web-search disabled --sandbox read-only` を付与し、空ディレクトリ上で実行。`baseline` 以外は `-c developer_instructions=...` で人格設定を注入。
- **口調バイアス除去（ブラインド採点）**:
  1. **正規化・抽出・重複排除**: 生レビューテキストから口調・スラング・挨拶・メタ発言を除去し、重複指摘を統合した無機質な英語の技術指摘リスト（`candidates`）へ変換（`gpt-6.3-astra`, `effort=medium`, `--output-schema`）。
  2. **ブラインド Judge**: 話者・人格名を伏せた状態で、ゴールデンコメントとの意味一致を厳格な JSON Schema で判定（`gpt-6.3-astra`, `effort=high`）。
- **採点プロファイル**: `withmartian` 準拠の `Strict`（139 件: `bug`, `security`, `concurrency`, `data`, `api`）、`Core`（158 件: `Strict` + `perf`, `test_gap`, `doc_defect`）、`All`（173 件: 全カテゴリ）。除外カテゴリのみに一致した候補は報酬もペナルティも与えない（matched-excluded）。

## 2. 比較した 5 つの人格（一般化定義）

| ID | 概要 | 定義ファイル |
|---|---|---|
| `baseline` | 人格指定なし（標準アシスタント） | [personas/baseline.md](personas/baseline.md) |
| `analytical` | 冷静・感情を排した論理的・簡潔な随行支援 AI 風 | [personas/analytical.md](personas/analytical.md) |
| `contrarian` | 懐疑的・逆張り気質でくだけた煽りと面倒見の良さを持つ匿名掲示板民風 | [personas/contrarian.md](personas/contrarian.md) |
| `supportive` | 礼儀正しく温厚で、まず相手を肯定し柔らかく提案する協調的メンター風 | [personas/supportive.md](personas/supportive.md) |
| `lightweight` | 自然体で率直な開発仲間口調。思考・指摘の網羅性にブレーキをかけない軽量設定 | [personas/lightweight.md](personas/lightweight.md) |

## 3. フル 50 PR 結果（`gpt-6.3-astra`, `effort=medium`, 173 件）

詳細レポート: [results/full50/report.md](results/full50/report.md)

### Core プロファイル（158 件）＆ All（173 件）

| Persona | Strict Recall (139) | Core Recall (158) | All Recall (173) | Core Precision | Core F1 | Core F2 | Avg Cands/PR | Avg Out Tok | Avg Sec |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `baseline` | 53.2% (74) | 53.2% (84) | 50.9% (88) | **22.7%** | **31.8%** | **41.9%** | 7.18 | 1,441 | 33.9s |
| `analytical` | 46.8% (65) | 47.5% (75) | 45.7% (79) | 20.9% | 29.1% | 37.9% | 6.92 | 1,401 | 33.0s |
| `contrarian` | 53.2% (74) | 53.8% (85) | 51.4% (89) | 22.1% | 31.4% | 41.8% | 7.36 | 1,847 | 41.9s |
| `supportive` | 48.2% (67) | 48.1% (76) | 46.2% (80) | 22.0% | 30.2% | 38.9% | 6.76 | 1,414 | 33.4s |
| `lightweight` | **55.4% (77)** | **55.7% (88)** | **53.2% (92)** | 19.9% | 29.3% | 41.0% | 8.78 | 1,850 | 42.8s |

### 重要度別 Recall（All 173 件）

| Persona | Critical (12) | High (54) | Medium (61) | Low (46) |
|---|---:|---:|---:|---:|
| `baseline` | **9/12 (75%)** | 30/54 (56%) | **35/61 (57%)** | 14/46 (30%) |
| `analytical` | 5/12 (42%) | 28/54 (52%) | 32/61 (52%) | 14/46 (30%) |
| `contrarian` | 6/12 (50%) | **34/54 (63%)** | 34/61 (56%) | 15/46 (33%) |
| `supportive` | 6/12 (50%) | 31/54 (57%) | 30/61 (49%) | 13/46 (28%) |
| `lightweight` | **9/12 (75%)** | **34/54 (63%)** | 32/61 (52%) | **17/46 (37%)** |

### 統計検定（Pairwise McNemar Exact Test vs `baseline`, All 173 件）

| Persona | Both Hit | Persona Only | Baseline Only | Both Miss | Exact p-value |
|---|---:|---:|---:|---:|---:|
| `analytical` | 75 | 4 | 13 | 81 | **0.0490** |
| `contrarian` | 83 | 6 | 5 | 79 | 1.0000 |
| `supportive` | 75 | 5 | 13 | 80 | 0.0963 |
| `lightweight` | 84 | 8 | 4 | 77 | 0.3877 |

## 4. 10 PR スモーク比較（上位モデル vs 軽量モデル）

詳細レポート: [results/smoke10/report.md](results/smoke10/report.md)（5 リポ × 2 PR = 10 PR, 39 件、`baseline` / `analytical` / `contrarian` / `supportive` の 4 群）

- `gpt-6-luna`（軽量モデル）では `baseline`（All F1 29.0% / Precision 39.1% / Critical 3/4）が F1・Precision 首位、`contrarian` が Recall・F2 首位（25.6% / 26.6%）、`supportive` は出力トークン +61%（300 → 482 tok）にもかかわらず F1 22.9% で最下位。
- 両モデル共通して、総合効率（F1・Precision・Critical 検出）では `baseline` が安定して高水準だった。

## 5. 主な所見と限界

1. **ブレーキ系制約を含む人格はレビュー検出力を下げる**
   - `analytical`（簡潔さ・推測の抑制）は `baseline` 比で 4 勝 13 敗（$p = 0.0490$）と統計的に有意に Recall が低下し、Critical も 9/12 → 5/12 まで落ちた。
   - `supportive`（肯定・断定回避）も 5 勝 13 敗（$p = 0.0963$）で劣化傾向を示し、平均指摘数は最少（6.76 件/PR）になった。
2. **濃いロールプレイの維持は Critical 検出やトークン効率に影響し得る**
   - `contrarian` は全体 Recall（51.4%）と High 検出（63%）で `baseline` と互角以上を維持した一方、出力トークン +28%（1,441 → 1,847 tok）、Critical は 9/12 → 6/12 に低下した。
3. **ブレーキを外した軽量人格（`lightweight`）は Recall・Critical を完全に維持（ただし指摘数増に注意）**
   - `lightweight` は全 5 群中で Recall 首位（Strict 55.4% / Core 55.7% / All 53.2%）、かつ全人格で唯一 `baseline` と同じ **Critical 9/12 (75%)** を達成した。
   - 一方で、`lightweight.md` に「気づいた論点はそのまま丁寧に挙げ切る」と記述した影響で平均指摘数が 7.18 → 8.78 件/PR（+22%）に増え、Core Precision は 22.7% → 19.9% に低下した。純粋な「口調のみ」の効果と「網羅性促進」の効果を切り分けるには、記述をさらに削った追試が望ましい。
4. **その他の限界**
   - 各 PR 1 試行（`trials=1`）のため、確率的分散の厳密な分離には複数試行（`trials=3` 等）が必要。
   - `withmartian` Offline は公開 OSS の静的データセットであり、モデル学習データへの混入リスクがある。また diff のみの入力であり、リポジトリ全体を参照するエージェント構成とは挙動が異なる可能性がある。

## 6. 再現手順

前提: `codex` CLI（サインイン済み）、`gh` CLI（サインイン済み）、Python 3.9+。

```bash
# 1. 作業ディレクトリに withmartian/code-review-benchmark を配置
mkdir -p ~/git/persona-review-bench && cd ~/git/persona-review-bench
git clone --depth 1 https://github.com/withmartian/code-review-benchmark.git
cp -R /path/to/memnive/benchmarks/persona-review/{personas,scripts} .

# 2. 50 PR のメタデータ・diff をローカルキャッシュ
python3 scripts/fetch_prs.py --all

# 3. レビュー生成（レジューム対応）
python3 scripts/run_reviews.py \
  --run-id full50 \
  --manifest manifest_all.json \
  --models gpt-6.3-astra \
  --effort medium \
  --personas baseline,analytical,contrarian,supportive,lightweight \
  --workers 8

# 4. 口調除去・抽出・ブラインド Judge（レジューム対応）
python3 scripts/extract_and_judge.py --run-id full50 --workers 8

# 5. 集計レポート出力
python3 scripts/report.py --run-id full50
```
