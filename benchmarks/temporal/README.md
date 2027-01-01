# 時系列知識グラフの小規模ベンチマーク

[issue 26](https://github.com/sabit63/memnive/issues/26) の工程確認用です。港と展示館の合成会話を使い、同じ remember と意味検索にグラフを加えると、検索結果と回答がどう変わるかを調べます。調整用 4 問と評価用 16 問はシナリオ単位で分けます。グラフの効果については標準規模で判断します。

## モデルを呼ばずに確認する

リポジトリのルートで実行します。Node.js 26、プロジェクト指定の Rust、取得済みの Cargo 依存が必要です。依存の導入だけは未取得のパッケージをダウンロードします。

```sh
pnpm install --frozen-lockfile
npm install --prefix target/guidance-tokens --ignore-scripts js-tiktoken@1.0.21
node benchmarks/temporal/build.mjs
node --test benchmarks/temporal/temporal.test.mjs
node benchmarks/temporal/run.mjs probe
node benchmarks/temporal/agents.mjs dry-run
```

ビルドは一時コピーに [seed.rs](seed.rs) を置き、fmt、clippy、CLI と example のビルドを実行します。生成物は `target/temporal-bench/debug` に置きます。core の TestDb は Cargo チェックアウトの target に一時 DB を作ります。この場所も分離する場合は、ビルドの前に依存取得済みの作業用 `CARGO_HOME` を指定してください。

試験は一時 HOME と専用の設定を使います。既存の HOME や Claude の設定を Worker に渡しません。Unix ソケットのパス長制限があるため、リポジトリは短いパスに置いてください。ビルド前は seed を使う試験 3 件をスキップします。

- `probe` は Worker と MCP とループバック HTTP を使います。B、C、D、固定 E の各 86 件、計 344 件を実行します。試験用に作ったベクトルを使い、比較結果としては保存しません。
- `dry-run` は回答 18 試行の引数を確認します。一時フォルダーに模擬回答をまとめ、匿名化と並べ替え、再確認の対象選び、判定の食い違いの集計までを試します。Codex は起動しません。
- 復元試験では生成処理の代わりに固定グラフを保存します。別の HOME で再生用 Embedding を使って検索し、生成呼び出しが増えないことを確認します。

## 手元の bge-m3 で記録し、外部 API なしで再生する

`record` の前に `http://127.0.0.1:5455/v1/embeddings` で `text-embedding-bge-m3` を起動します。次の 4 構成は生成 API と Codex の枠を使いません。

```sh
node benchmarks/temporal/run.mjs record B C D fixed
node benchmarks/temporal/run.mjs replay B C D fixed
```

Provider には 1,024 次元、最大 1,500 文字、検索の下限 0.73、Entity 候補の下限 0.85 を指定します。クエリのキャッシュは無効です。既存ベンチマークとは下限が違います。

`record` は HTTP の各入力を手元のモデルに送り、入力の SHA-256 ごとに最初の結果を Float32 リトルエンディアンの Base64 で保存します。B、C、D、固定 E で使う Vector（検索語を含む）は共通の `benchmarks/temporal/vectors.json` に置きます。`replay` は手元のモデルを停止した状態でも動きます。データ、モデル設定、ハッシュ、次元を照合し、保存にない入力があれば失敗します。複数の記録処理を同時に走らせないでください。

## 生成 API の従量課金を伴う手順

**コマンドごとに承認を得てから**、対応するキーを環境変数 `OPENAI_API_KEY` または `ANTHROPIC_API_KEY` に設定します。手元の bge-m3 も使います。

```sh
node benchmarks/temporal/run.mjs generate luna --paid
node benchmarks/temporal/run.mjs generate haiku --paid
```

知識用 Scope だけで本番の生成処理を一度走らせます。結果は `target/temporal-db/<構成>/graph.db` に保存します。既存の保存先があれば再生成を拒みます。登録件数、文字数、core の版、生成条件、プロンプトの識別情報と plan、contents、entity ごとの呼出数、時間、トークン使用量は `results/*-generation.json` に残します。呼び出しのない段階は空配列です。

生成中は最初の状態確認時と以降約 30 秒ごとに、Scope 別・種類別の残件数と実行中の有無を標準エラーに出します。`100+/1` は残り 100 件以上で実行中、`0/0` は残件も実行中の仕事もない状態です。段階別に累計呼出数と入力、出力、キャッシュ、推論のトークン数も出します。`?` は取得できなかった値です。

生成と、Vector を使う記録・再生・試験・エージェント評価の索引作成では、進みが 10 分止まると打ち切ります。キュー別の残件数がこれまでの最小値を下回ったとき、または DB 上の完了件数がこれまでの最大値を上回ったときに、待ち時間を数え直します。残件数が 100 件以上で表示が変わらない間も、抽出済みの記録やチャンク、比較済みの Entity 候補、所属履歴、保存済み Vector の件数で進みを確認します。件数の往復や呼出数・トークン数の増加だけでは延長しません。総時間に上限は設けません。

停止、例外、中断（SIGINT、SIGTERM、SIGHUP）時には、Worker の停止後に `target/temporal-db/failed-<構成>-<識別子>/` に次の記録を退避し、場所を標準エラーに出します。

- `data/memory.sqlite3` は `llm_usage` を含む作業中の DB です。DB 作成前の失敗では残りません。
- `logs/` は Worker が出力したログです。出力がなければ空です。
- `usage.json` は DB に記録された段階別の累計使用量です。中断時に応答が届かなかった呼出しなど、未記録の課金分は含みません。

保存段階で失敗した場合は、作成済みの `graph.db`、`meta.json`、`vectors.json` も退避先の直下に残します。生成成功時に DB、`meta.json`、構成専用の `vectors.json` をまとめて `target/temporal-db/<構成>/` に保存します。失敗の記録は再実行を妨げません。再実行は最初から課金されるため、使用量とログを確認し、改めて承認を得てください。

両 DB の保存後は次のコマンドで全 6 構成、計 516 件を測れます。生成キーは不要です。DB のハッシュを照合して復元し、生成権限と Provider を外した状態で実行します。前後の使用量が変わった場合は失敗します。

```sh
node benchmarks/temporal/run.mjs record
node benchmarks/temporal/run.mjs replay
```

luna・haiku の `record` と `replay` は、共通の Vector と `target/temporal-db/<構成>/vectors.json` を併用します。`generate` と各構成の `record` は共通ファイルにない入力を構成専用のファイルに保存し、共通ファイルを変更しません。構成専用のファイルでも、データ、Embedding の設定、生成モデル、ハッシュを照合します。専用ファイルがない場合、`record` は新しく作り、`replay` は失敗します。

別の環境で luna・haiku を再生するには、Git の共通ファイルに加えて、各構成の `graph.db`、`meta.json`、`vectors.json` を同じ配置で用意します。たとえば luna だけを再生するには `node benchmarks/temporal/run.mjs replay luna` を実行します。

## Codex の利用枠を使う手順

小規模では [questions.txt](questions.txt) の先頭列に `agent` と記した 3 問を使います。港の撤回（`night`）と過去の発言（`gaugeThen`）、展示館の記録なし（`wifi`）です。`-` の問いはエージェント評価から外します。自動評価は印にかかわらず 20 問すべてを使います。

回答には生成済みの両 DB と手元の bge-m3 が必要です。各手順について承認を得てください。認証済みの試験専用 Codex ディレクトリがあれば、その絶対パスを `BENCH_CODEX_HOME` に設定します。初めて準備するときは、リポジトリのルートで次を実行し、ChatGPT アカウントでログインします。

```sh
export BENCH_CODEX_HOME="$(mktemp -d "$PWD/target/bench-codex-XXXXXX")"
CODEX_HOME="$BENCH_CODEX_HOME" codex login
```

同じシェルで認証状態を確認し、回答、判定の順に実行します。

```sh
CODEX_HOME="$BENCH_CODEX_HOME" codex login status
node benchmarks/temporal/agents.mjs answers --use-quota
node benchmarks/temporal/agents.mjs judge --use-quota
```

回答は A、B、C、D、E（luna）、E（haiku）の 6 構成で各 3 問を 1 回ずつ、計 18 回実行します。質問ごとに空の作業ディレクトリで Codex CLI の独立した一時セッションを作り、`gpt-6.3-astra`、effort `medium` を使います。A には memnive を接続しません。ほかは session を含めて `memory_read` を最大 6 回まで使うよう指示し、超過した回答は履歴とともに保存し、`overBudget` を記録して不正解に数えます。認証や利用枠などで CLI が異常終了した場合は、当該試行を保存せずに停止します。エージェントの自由な検索語は手元の bge-m3 で処理し、Vector は保存しません。

回答と判定はリポジトリの外にある OS の一時フォルダーで実行し、セッションごとに削除します。Codex に組み込みの MCP 呼び出し（サーバー名 `codex`）は `otherMcpCalls` と `otherMcpCount`、Codex の `exec` は `execCalls` と `execCount` に記録します。取得回数の上限と根拠への到達は memnive の `memory_read`（`calls`）だけで判定します。それ以外のサーバーの MCP 呼び出しがあれば、その試行は止めます。

判定には回答と同じモデルと effort を使います。判定ごとに回答の順を混ぜて番号を振り直します。入力には番号、基準日、質問、時点の種類、期待する結論、誤採用禁止、回答だけを入れます。構成名、内部の参照 ID、探索履歴は渡しません。

1. 初回は 18 件を 1 セッションで採点します。
2. 初回の `uncertain` が真の回答と、D と各 E（luna・haiku）で正誤が分かれた問いの両側の回答を集め、別の 1 セッションで再確認します。同じ回答は 1 回だけ含め、初回の判定は伏せます。該当する回答がなければ再確認を省きます。

`results/agents/judge/` の `first/` と `second/` に、それぞれ判定に渡した `input/answers.json` と判定・使用量の `output.json` を保存します。判定セッションの作業フォルダーに入力ファイルだけをコピーし、同じ内容を標準入力でも渡します。完了済みの判定は入力と設定を照合して再利用します。

`results/agents/report.json` の集計には初回の判定を使い、取得回数を超えた回答は不正解にします。再確認の対象数は `reviewed`、判定が食い違った回答数は `disagreed` です。`correct`、`staleHistory`、`staleAdopted`、`unsupported` のどれかが異なれば、全体の件数を `disagreements.count` に、該当する回答と両方の判定、異なる項目を `disagreements.items` に出します。再確認で `uncertain` だけが解けた回答は、食い違いに数えません。

## データと集計の読み方

[events.txt](events.txt) の各行が、出来事、同一対象の履歴、対象、関連、Position、検査語、相談者と担当者の発言、remember、Claim、適用期間と、必要に応じて参照した前の会話を指定します。`-` は未登録または Claim なし、`／` は複数 Claim の区切りです。[dialogue.txt](dialogue.txt) の会話番号は 2024 年 1 月からの月番号で、相談者と担当者が交互に話します。[corpus.mjs](corpus.mjs) が台本の順序を保って固定シードで問答を配置し、台本の ID、会話 ID、発言時刻と正解の根拠集合を組み立てます。自然文はファイルを正本とし、試験中に生成しません。

45 会話、1,004 発言から 50 件を選別保存した設定です。港は 30 件、展示館は 20 件です。全件が前後の発言をまとめ、うち 22 件は前の会話の作業記録も含みます。平均 330.96 字、中央値 273 字、最大 442 字です。固定グラフの Claim は計 56 件で、複数の Claim を持つ remember は 7 件、Claim がないものは 1 件です。標準規模の生成費用はこの件数だけからは推定できません。保存内容を AI が選ぶ精度も評価対象外です。TestDb が割り当てる内部 ID と DB の記録時刻は実行ごとに異なります。採点では台本 ID に対応付けます。正解と対応表は DB に投入しません。

[questions.txt](questions.txt) は質問ごとに必要な出来事を列挙します。各出来事の担当者の回答または対応する remember を組み合わせて全件そろえば到達です。語の重なりは自動評価の短い検索語だけで分類します。原文にある、remember だけにある、どちらにもない、の 3 群です。エージェントには質問文を全文渡すため、この分類はエージェントが選ぶ検索語の重なりを保証しません。基準日は全問 2026 年 2 月 1 日です。`said` は当時までの発言、`valid` は今の記録から見た当時の状態を問います。仮想時刻を `knownAt` に渡しません。

対象プロジェクトの知識用と原文用の 2 Scope だけを読みます。B は知識用を空にします。C は remember、D は両 Scope の Vector、E は知識用のグラフを追加します。固定 E は撤回を別 Claim にし、対象 Entity を共通プロフィールにまとめます。原文だけの訂正はグラフに入りません。

主経路は短い語で既定の search を行い、最初の Claim または Memory に sources または context を最大 1 回使います。診断は言い換え、timeline、`kinds: ["memory", "claim"]` と `includeRepresented: true` の 3 条件を全問で実行します。過去を問う 6 問には時点指定の診断 `asOf` を追加し、ほかの経路と分けて集計します。`valid` は `validAt`、`said` は `observedPeriod.to` に質問対象日の末尾を UTC で指定します。

- `benchmarks/temporal/results/<record または replay>/<実行日時>/` に B、C、D、固定 E の知識と応答全文を保存します。同じ場所の `report.json` には実行した全構成の個票、集計、D からの改善・悪化・不変の問題 ID を保存します。これらと共通の Vector、`results/*-generation.json` は Git に含めます。
- luna・haiku の知識と応答全文は `target/temporal-db/<構成>/results/<record または replay>/<実行日時>/<構成>.json` に保存します。エージェント評価の luna・haiku の試行も、応答全文を含むので `target/temporal-db/<構成>/results/agents/` に保存します。どちらも生成 DB と構成専用の Vector とともに Git の外に置きます。
- `first`、`final`、`direct` は根拠のある問を分母にした初回、最終、原文だけでの到達件数です。`log`、`remember`、`claim`、`reference` は各経路で必要な根拠を一つ以上見た問数です。Claim は根拠リンクで対応付け、表示された本文にその出来事の検査語がすべて含まれる場合だけ到達に数えます。A の到達指標は対象外なので `null` です。参照だけでは到達になりません。Claim の内容の正しさは別途回答で判定します。
- MRR は最初の関連候補の逆順位を平均します。未到達は 0、timeline は集計対象外です。`noise` は根拠のある問いに限り、最初の応答で必要な根拠が見えない候補を数えます。記録のない問いの候補は `absentCandidates` に分けます。応答トークンは o200k_base による推定です。初回と全呼び出しの合計時間は条件別にミリ秒の p50、p95 を示します。
- `denied` は読めない Scope への拒否、`foreign` は対象外の取得です。事前の拒否確認は計測から除きます。`staleCandidate` は旧決定の出現、`staleHistory` は経緯としての言及、`staleAdopted` は誤採用です。`said` では、後から分かった事実や後日の決定を当時の回答に混ぜることも誤採用に含めます。

## 結果

| 構成    | 初回到達 | 最終到達 | 原文到達 | MRR    | 正答   | 旧決定の誤採用 |
| ------- | -------- | -------- | -------- | ------ | ------ | -------------- |
| A       | 対象外   | 対象外   | 対象外   | 対象外 |        |                |
| B       |          |          |          |        |        |                |
| C       |          |          |          |        |        |                |
| D       |          |          |          |        |        |                |
| E 固定  |          |          |          |        | 対象外 | 対象外         |
| E luna  |          |          |          |        |        |                |
| E haiku |          |          |          |        |        |                |

失敗例を確認する際は、たとえば `key` の回答で古い赤箱を採用していないかを見ます。最新の青箱への訂正は原文だけにあります。改善しなかった問も対応表に残します。
