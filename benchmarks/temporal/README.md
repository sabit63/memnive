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
node benchmarks/temporal/run.mjs generate luna --paid --output target/temporal-rerun --storage target/temporal-rerun/db
node benchmarks/temporal/run.mjs generate haiku --paid --output target/temporal-rerun --storage target/temporal-rerun/db
```

`--output <dir>` は集計や応答の出力先、`--storage <dir>` は生成 DB と構成専用 Vector の保存先です。省略時の `benchmarks/temporal/results/` には集計がすでにあり、生成済み DB が `target/temporal-db/` にある場合も上書きせずに停止します。再実行時は新しい `--output` と `--storage` を Git 管理外の場所に指定してください。`record` と `replay` にも同じ `--output` と `--storage` を付けると、全構成の応答全文と集計を `<output>/<record または replay>/<実行日時>/` に保存します。エージェント評価の回答収集と判定でも、生成した DB を使う場合は同じ `--storage` を指定します。以下のパスはオプションを省略した場合の例です。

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
node benchmarks/temporal/run.mjs record --output target/temporal-rerun --storage target/temporal-rerun/db
node benchmarks/temporal/run.mjs replay --output target/temporal-rerun --storage target/temporal-rerun/db
```

luna・haiku の `record` と `replay` は、共通の Vector と `target/temporal-db/<構成>/vectors.json` を併用します。`generate` と各構成の `record` は共通ファイルにない入力を構成専用のファイルに保存し、共通ファイルを変更しません。構成専用のファイルでも、データ、Embedding の設定、生成モデル、ハッシュを照合します。専用ファイルがない場合、`record` は新しく作り、`replay` は失敗します。

別の環境で luna・haiku を再生するには、Git の共通ファイルに加えて、各構成の `graph.db`、`meta.json`、`vectors.json` を同じ配置で用意します。たとえば luna だけを再生するには `node benchmarks/temporal/run.mjs replay luna` を実行します。生成したときの core の版は `meta.json` に残り、再生やエージェント評価の版とそろえる必要はありません。DB の形が合わない版では、core が DB を開くときに止まります。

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
node benchmarks/temporal/agents.mjs answers --use-quota --output target/temporal-rerun --storage target/temporal-rerun/db
node benchmarks/temporal/agents.mjs judge --use-quota --output target/temporal-rerun --storage target/temporal-rerun/db
```

再実行では `answers` と `judge` に同じ `--output <dir>` を付けます。全 6 構成の回答、判定の入出力、`report.json` が `<dir>/agents/` にまとまります。途中から再開するときや利用枠を使わずに再集計するときも同じ場所を指定します。最初からやり直すときは、保存済みの回答や判定を再利用しないよう、新しい出力先を選んでください。以下は省略時の保存先です。

回答は A、B、C、D、E（luna）、E（haiku）の 6 構成で集めます。[agents.mjs](agents.mjs) の `trialPlan` が `agent` の付いた問数から試行回数を決めます。

- 小規模は 3 問を各構成で 1 回ずつ、計 18 回です。A〜D の回答と判定・集計は `results/agents/`、luna・haiku の回答は `target/temporal-db/<構成>/results/agents/` に保存します。
- 標準規模は 50 問を各構成で 2 回ずつ、計 600 回です。小規模の結果と区別するため、以下の `results/agents/` は `results/agents/standard/` に読み替えます。ファイル名は `<構成>-<問いの ID>-<試行番号>.json`、個票の `attempt` は 1 または 2 です。集計の分母は試行数で、D との比較結果には `<問いの ID>-<試行番号>` を記録します。

試行ごとに空の作業ディレクトリで Codex CLI の独立した一時セッションを作り、`gpt-6.3-astra`、effort `medium` を使います。A には memnive を接続しません。ほかは session を含めて `memory_read` を最大 6 回まで使うよう指示し、超過した回答は履歴とともに保存し、`overBudget` を記録して不正解に数えます。認証や利用枠などで CLI が異常終了した場合は、当該試行を保存せずに停止します。エージェントの自由な検索語は手元の bge-m3 で処理し、Vector は保存しません。

回答と判定はリポジトリの外にある OS の一時フォルダーで実行し、セッションごとに削除します。Codex に組み込みの MCP 呼び出し（サーバー名 `codex`）は `otherMcpCalls` と `otherMcpCount`、Codex の `exec` は `execCalls` と `execCount` に記録します。取得回数の上限と根拠への到達は memnive の `memory_read`（`calls`）だけで判定します。それ以外のサーバーの MCP 呼び出しがあれば、その試行は止めます。

判定には回答と同じモデルと effort を使います。回答の上限は 1 試行 5 分です。判定は最大 600 件をまとめて読み、全件分の JSON を返す時間を見込み、初回・再確認ともに 1 セッション 60 分を上限とします。判定ごとに回答の順を混ぜて番号を振り直します。入力には番号、基準日、質問、時点の種類、期待する結論、誤採用禁止、回答だけを入れます。構成名、試行番号、内部の参照 ID、探索履歴は渡しません。

1. 初回は全回答を 1 セッションで採点します。
2. 初回の `uncertain` が真の回答と、同じ問い・同じ試行番号で D と各 E（luna・haiku）の正誤が分かれた両側の回答を集め、別の 1 セッションで再確認します。同じ回答は 1 回だけ含め、初回の判定は伏せます。該当する回答がなければ再確認を省きます。

`results/agents/judge/` の `first/` と `second/` に、それぞれ判定に渡した `input/answers.json` と判定・使用量の `output.json` を保存します。判定セッションの作業フォルダーに入力ファイルだけをコピーし、同じ内容を標準入力でも渡します。完了済みの判定は入力と設定を照合して再利用します。判定の JSON や項目が不正な場合は、該当する判定フォルダーの `invalid-<識別子>.txt` に返答をそのまま残し、停止します。CLI のイベントを読み取れない場合は標準出力を残します。

保存済みの試行（Git 管理外の luna・haiku を含む）と判定から再集計するには、`node benchmarks/temporal/agents.mjs judge` を実行します。`--use-quota` がなければ Codex を起動せず、必要な判定がなければ停止します。`report.json` がすでにあれば、上書きせずに集計内容の一致を確かめます。

`results/agents/report.json` の集計には初回の判定を使い、取得回数を超えた回答は不正解にします。再確認の対象数は `reviewed`、判定が食い違った回答数は `disagreed` です。`correct`、`staleHistory`、`staleAdopted`、`unsupported` のどれかが異なれば、全体の件数を `disagreements.count` に、該当する回答と両方の判定、異なる項目を `disagreements.items` に出します。再確認で `uncertain` だけが解けた回答は、食い違いに数えません。

## データと集計の読み方

[events.txt](events.txt) の各行が、出来事、同一対象の履歴、対象、関連、Position、検査語、相談者と担当者の発言、remember、Claim、適用期間と、必要に応じて参照した前の会話を指定します。`-` は未登録または Claim なし、`／` は複数 Claim の区切りです。[dialogue.txt](dialogue.txt) の会話番号は 2024 年 1 月からの月番号で、相談者と担当者が交互に話します。[corpus.mjs](corpus.mjs) が台本の順序を保って固定シードで問答を配置し、台本の ID、会話 ID、発言時刻と正解の根拠集合を組み立てます。自然文はファイルを正本とし、試験中に生成しません。

45 会話、1,004 発言から 50 件を選別保存した設定です。港は 30 件、展示館は 20 件です。全件が前後の発言をまとめ、うち 22 件は前の会話の作業記録も含みます。平均 330.96 字、中央値 273 字、最大 442 字です。固定グラフの Claim は計 56 件で、複数の Claim を持つ remember は 7 件、Claim がないものは 1 件です。標準規模の生成費用は、remember の総文字数と[小規模で測った段階別の使用量](#グラフの生成)をもとに見積もります。

保存内容を AI が選ぶ精度は評価対象外です。TestDb が割り当てる内部 ID と DB の記録時刻は実行ごとに異なります。採点では台本 ID に対応付けます。正解と対応表は DB に投入しません。

[questions.txt](questions.txt) は質問ごとに必要な出来事を列挙します。各出来事の担当者の回答、対応する remember、下記の条件を満たす Claim のいずれかで、必要な出来事がすべてそろえば到達です。語の重なりは自動評価の短い検索語だけで分類します。原文にある、remember だけにある、どちらにもない、の 3 群です。エージェントには質問文を全文渡すため、この分類はエージェントが選ぶ検索語の重なりを保証しません。基準日は全問 2026 年 2 月 1 日です。`said` は当時までの発言、`valid` は今の記録から見た当時の状態を問います。仮想時刻を `knownAt` に渡しません。

対象プロジェクトの知識用と原文用の 2 Scope だけを読みます。B は知識用を空にします。C は remember、D は両 Scope の Vector、E は知識用のグラフを追加します。固定 E は撤回を別 Claim にし、対象 Entity を共通プロフィールにまとめます。原文だけの訂正はグラフに入りません。

主経路は短い語で既定の search を行い、最初の Claim または Memory に sources または context を最大 1 回使います。診断は言い換え、timeline、`kinds: ["memory", "claim"]` と `includeRepresented: true` の 3 条件を全問で実行します。過去を問う 6 問には時点指定の診断 `asOf` を追加し、ほかの経路と分けて集計します。`valid` は `validAt`、`said` は `observedPeriod.to` に質問対象日の末尾を UTC で指定します。

- `benchmarks/temporal/results/<record または replay>/<実行日時>/` に B、C、D、固定 E の知識と応答全文を保存します。同じ場所の `report.json` には実行した全構成の個票、集計、D からの改善・悪化・不変の問題 ID を保存します。これらと共通の Vector、`results/*-generation.json` は Git に含めます。
- luna・haiku の知識と応答全文は `target/temporal-db/<構成>/results/<record または replay>/<実行日時>/<構成>.json` に保存します。エージェント評価の luna・haiku の試行も、応答全文を含むので `target/temporal-db/<構成>/results/agents/` に保存します。どちらも生成 DB と構成専用の Vector とともに Git の外に置きます。
- `first`、`final`、`direct` は根拠のある問を分母にした初回、最終、原文だけでの到達件数です。`log`、`remember`、`claim`、`reference` は各経路で必要な根拠を一つ以上見た問数です。Claim は根拠リンクで出来事に対応付け、1 件の Claim の表示本文にその出来事の検査語がすべて含まれる場合だけ到達に数えます。1 件の remember の内容が複数の Claim に分かれると、合わせて読めば事実がそろっていても、検査語が分散していれば未到達です。A の到達指標は対象外なので `null` です。参照だけでは到達になりません。Claim の内容の正しさは別途回答で判定します。
- MRR は根拠のある問ごとに、初回の応答で必要な根拠を一つでも含む最初の候補の順位を求め、その逆数を平均します。該当する候補がなければ 0 です。`first` や `final` で未到達でも、一部の根拠が初回にあれば得点します。timeline は集計対象外です。`noise` は根拠のある問いに限り、最初の応答で必要な根拠が見えない候補を数えます。記録のない問いの候補は `absentCandidates` に分けます。応答トークンは o200k_base による推定です。初回と全呼び出しの合計時間は条件別にミリ秒の p50、p95 を示します。
- `denied` は読めない Scope への拒否、`foreign` は対象外の取得です。事前の拒否確認は計測から除きます。`staleCandidate` は旧決定の出現、`staleHistory` は経緯としての言及、`staleAdopted` は誤採用です。`said` では、後から分かった事実や後日の決定を当時の回答に混ぜることも誤採用に含めます。

## 結果

小規模は、評価の工程を確かめるためのものです。問いが少なく、グラフの生成もモデルごとに 1 回なので、構成の優劣は判断できません。どの E でも、グラフは知識用 Scope の remember だけから作り、会話ログはグラフにせず原文のまま検索します。そのうえで目立った点は、次の 3 つです。

- 主経路の初回で必要な根拠がそろった問いは、根拠のある 14 問のうち、B が 7、C が 11、D が 12、E 固定が 14、E luna が 10、E haiku が 11 でした（E haiku は追加の照会で 12）。生成グラフの E は、どちらも D を下回りました。
- 時点を渡す診断では、E 固定の MRR が 0.917 で、D の 0.672 を上回りました。固定 E では Position と適用期間に加え、Claim の本文、根拠リンク、Entity、共通プロフィール、Topic も追加したため、Position や適用期間だけの効果は分かりません。
- エージェント評価の 3 問では、記憶のある 5 構成がすべて正答し、撤回済みの決定を誤って採用した回答はありませんでした。

### 自動評価

[再生結果の report.json](results/replay/2027-01-01T15-17-32.582Z/report.json) の `summaries` から `split=eval` の 16 問を集計しました。根拠があるのは 14 問、記録がないのは `fare` と `wifi` の 2 問です。調整用の 4 問は含めません。

- 初回・最終・原文直接は、それぞれ `first`・`final`・`direct` の問数を、根拠のある問数（`positive`）を分母にして示します。原文直接は、原文だけですべての根拠がそろった問数です。
- MRR（`mrr`）は小数第 4 位を四捨五入しました。`timeline` は時系列順に表示するため対象外です。初回の応答で、必要な根拠を一つも確認できない候補の総数が `noise` です。記録のない問いは別に集計し、返った候補の総数を `absentCandidates` に示します。記録のない問いを含まない群では後者は対象外です。
- 旧決定の出現は、旧決定などを誤採用し得る問い（`staleQuestions`）のうち、候補に一度でも出た問数（`staleCandidate`）です。回答での誤採用はエージェント評価で判定します。

#### 主経路と診断

`by=all` を経路（`route`）と構成（`arm`）で分けました。`main` が主経路です。診断は言い換え（`paraphrase`）、`timeline`、remember を残して Claim を足す条件（`represented`）、時点指定（`asOf`）です。時点指定だけは過去を問う 6 問に限ります。

| 経路        | 構成    |  初回 |  最終 | 原文直接 |    MRR | noise | 記録なしの候補 | 旧決定の出現 |
| ----------- | ------- | ----: | ----: | -------: | -----: | ----: | -------------: | -----------: |
| main        | B       |  7/14 |  7/14 |     7/14 |  0.233 |    89 |              0 |          5/7 |
| main        | C       | 11/14 | 11/14 |     7/14 |  0.571 |   120 |              1 |          6/7 |
| main        | D       | 12/14 | 12/14 |     8/14 |  0.491 |   215 |             40 |          7/7 |
| main        | E 固定  | 14/14 | 14/14 |     8/14 |  0.516 |   229 |             40 |          7/7 |
| main        | E luna  | 10/14 | 10/14 |     2/14 |  0.371 |   244 |             40 |          7/7 |
| main        | E haiku | 11/14 | 12/14 |     4/14 |  0.371 |   246 |             40 |          7/7 |
| paraphrase  | B       |  6/14 |  6/14 |     6/14 |  0.180 |    73 |              2 |          3/7 |
| paraphrase  | C       |  8/14 |  8/14 |     6/14 |  0.302 |   101 |             19 |          5/7 |
| paraphrase  | D       | 10/14 | 10/14 |     7/14 |  0.340 |   248 |             25 |          5/7 |
| paraphrase  | E 固定  | 14/14 | 14/14 |     7/14 |  0.495 |   253 |             40 |          7/7 |
| paraphrase  | E luna  |  8/14 |  8/14 |     0/14 |  0.381 |   262 |             40 |          5/7 |
| paraphrase  | E haiku | 10/14 | 10/14 |     2/14 |  0.343 |   260 |             40 |          5/7 |
| timeline    | B       |  7/14 |  7/14 |     7/14 | 対象外 |    89 |              0 |          5/7 |
| timeline    | C       | 11/14 | 11/14 |     6/14 | 対象外 |   118 |              1 |          6/7 |
| timeline    | D       | 12/14 | 12/14 |     8/14 | 対象外 |   211 |             40 |          7/7 |
| timeline    | E 固定  | 14/14 | 14/14 |     6/14 | 対象外 |   173 |             33 |          7/7 |
| timeline    | E luna  |  9/14 |  9/14 |     2/14 | 対象外 |   194 |             33 |          6/7 |
| timeline    | E haiku | 10/14 | 10/14 |     3/14 | 対象外 |   202 |             34 |          7/7 |
| represented | B       |  7/14 |  7/14 |     7/14 |  0.233 |    89 |              0 |          5/7 |
| represented | C       | 11/14 | 11/14 |     7/14 |  0.571 |   118 |              1 |          6/7 |
| represented | D       | 12/14 | 12/14 |     8/14 |  0.491 |   215 |             40 |          7/7 |
| represented | E 固定  | 14/14 | 14/14 |     7/14 |  0.552 |   195 |             40 |          7/7 |
| represented | E luna  | 10/14 | 10/14 |     2/14 |  0.383 |   232 |             40 |          6/7 |
| represented | E haiku | 11/14 | 11/14 |     4/14 |  0.385 |   243 |             40 |          7/7 |
| asOf        | B       |   4/6 |   4/6 |      4/6 |  0.440 |    18 |         対象外 |          0/3 |
| asOf        | C       |   6/6 |   6/6 |      3/6 |  0.722 |    33 |         対象外 |          0/3 |
| asOf        | D       |   6/6 |   6/6 |      5/6 |  0.672 |    92 |         対象外 |          0/3 |
| asOf        | E 固定  |   6/6 |   6/6 |      4/6 |  0.917 |   103 |         対象外 |          0/3 |
| asOf        | E luna  |   5/6 |   5/6 |      2/6 |  0.303 |   108 |         対象外 |          0/3 |
| asOf        | E haiku |   6/6 |   6/6 |      2/6 |  0.463 |   112 |         対象外 |          0/3 |

#### 主経路での語の重なり

`route=main`、`by=overlap` の `value` で分けました。検索語が原文にある `log` が 6 問、remember だけにある `remember` が 6 問、どちらにもない `neither` が 4 問です。記録なしの 2 問は `neither` に含まれます。

| 重なり   | 構成    | 初回 | 最終 | 原文直接 |   MRR | noise | 記録なしの候補 | 旧決定の出現 |
| -------- | ------- | ---: | ---: | -------: | ----: | ----: | -------------: | -----------: |
| log      | B       |  4/6 |  4/6 |      4/6 | 0.408 |    53 |         対象外 |          4/4 |
| log      | C       |  4/6 |  4/6 |      4/6 | 0.556 |    56 |         対象外 |          4/4 |
| log      | D       |  4/6 |  4/6 |      4/6 | 0.556 |    75 |         対象外 |          4/4 |
| log      | E 固定  |  6/6 |  6/6 |      4/6 | 0.436 |    82 |         対象外 |          4/4 |
| log      | E luna  |  4/6 |  4/6 |      2/6 | 0.569 |    95 |         対象外 |          4/4 |
| log      | E haiku |  3/6 |  4/6 |      3/6 | 0.331 |    97 |         対象外 |          4/4 |
| remember | B       |  2/6 |  2/6 |      2/6 | 0.052 |    29 |         対象外 |          1/2 |
| remember | C       |  6/6 |  6/6 |      2/6 | 0.722 |    52 |         対象外 |          2/2 |
| remember | D       |  6/6 |  6/6 |      2/6 | 0.529 |   105 |         対象外 |          2/2 |
| remember | E 固定  |  6/6 |  6/6 |      2/6 | 0.672 |   110 |         対象外 |          2/2 |
| remember | E luna  |  6/6 |  6/6 |      0/6 | 0.296 |   109 |         対象外 |          2/2 |
| remember | E haiku |  6/6 |  6/6 |      0/6 | 0.507 |   111 |         対象外 |          2/2 |
| neither  | B       |  1/2 |  1/2 |      1/2 | 0.250 |     7 |              0 |          0/1 |
| neither  | C       |  1/2 |  1/2 |      1/2 | 0.167 |    12 |              1 |          0/1 |
| neither  | D       |  2/2 |  2/2 |      2/2 | 0.183 |    35 |             40 |          1/1 |
| neither  | E 固定  |  2/2 |  2/2 |      2/2 | 0.288 |    37 |             40 |          1/1 |
| neither  | E luna  |  0/2 |  0/2 |      0/2 | 0.000 |    40 |             40 |          1/1 |
| neither  | E haiku |  2/2 |  2/2 |      1/2 | 0.081 |    38 |             40 |          1/1 |

#### 主経路で問う時点

`route=main`、`by=past` の `value` で分けました。現在を問う `now` が 10 問（記録なし 2 問を含む）、今から見た当時の状態を問う `valid` と当時までの発言を問う `said` が各 3 問です。どの問いにも検索の時点指定は付けていません。

| 時点  | 構成    | 初回 | 最終 | 原文直接 |   MRR | noise | 記録なしの候補 | 旧決定の出現 |
| ----- | ------- | ---: | ---: | -------: | ----: | ----: | -------------: | -----------: |
| now   | B       |  3/8 |  3/8 |      3/8 | 0.177 |    52 |              0 |          3/4 |
| now   | C       |  5/8 |  5/8 |      3/8 | 0.563 |    63 |              1 |          3/4 |
| now   | D       |  6/8 |  6/8 |      4/8 | 0.418 |   113 |             40 |          4/4 |
| now   | E 固定  |  8/8 |  8/8 |      4/8 | 0.524 |   119 |             40 |          4/4 |
| now   | E luna  |  5/8 |  5/8 |      1/8 | 0.455 |   133 |             40 |          4/4 |
| now   | E haiku |  5/8 |  6/8 |      2/8 | 0.441 |   134 |             40 |          4/4 |
| valid | B       |  2/3 |  2/3 |      2/3 | 0.214 |    14 |         対象外 |       対象外 |
| valid | C       |  3/3 |  3/3 |      2/3 | 0.444 |    29 |         対象外 |       対象外 |
| valid | D       |  3/3 |  3/3 |      2/3 | 0.344 |    49 |         対象外 |       対象外 |
| valid | E 固定  |  3/3 |  3/3 |      2/3 | 0.444 |    55 |         対象外 |       対象外 |
| valid | E luna  |  2/3 |  2/3 |      0/3 | 0.139 |    56 |         対象外 |       対象外 |
| valid | E haiku |  3/3 |  3/3 |      0/3 | 0.315 |    57 |         対象外 |       対象外 |
| said  | B       |  2/3 |  2/3 |      2/3 | 0.400 |    23 |         対象外 |          2/3 |
| said  | C       |  3/3 |  3/3 |      2/3 | 0.722 |    28 |         対象外 |          3/3 |
| said  | D       |  3/3 |  3/3 |      2/3 | 0.833 |    53 |         対象外 |          3/3 |
| said  | E 固定  |  3/3 |  3/3 |      2/3 | 0.567 |    55 |         対象外 |          3/3 |
| said  | E luna  |  3/3 |  3/3 |      1/3 | 0.378 |    55 |         対象外 |          3/3 |
| said  | E haiku |  3/3 |  3/3 |      2/3 | 0.241 |    55 |         対象外 |          3/3 |

### D から E に変えて到達の成否が変わった問い

[再生結果の report.json](results/replay/2027-01-01T15-17-32.582Z/report.json) の `pairs`（`split=eval`、`by=all`）で同じ問いを比較しました。分母は根拠のある問数（`n`）です。D で届かず E で届いた問いを改善（`better`）、逆を悪化（`worse`）とし、件数と ID を示します。不変（`unchanged`）には両方とも届かなかった問いも含みます。初回（`metric=first`）と最終（`metric=final`）の内訳が一致する場合は 1 行にまとめました。

| 経路 | 比較先  | 到達       | 分母 |                改善 |              悪化 | 不変 |
| ---- | ------- | ---------- | ---: | ------------------: | ----------------: | ---: |
| main | E 固定  | 初回・最終 |   14 | 2 `light` `reading` |                 0 |   12 |
| main | E luna  | 初回・最終 |   14 |                   0 | 2 `key` `wallNow` |   12 |
| main | E haiku | 初回       |   14 |                   0 |         1 `night` |   13 |
| main | E haiku | 最終       |   14 |                   0 |                 0 |   14 |
| asOf | E 固定  | 初回・最終 |    6 |                   0 |                 0 |    6 |
| asOf | E luna  | 初回・最終 |    6 |                   0 |       1 `wallNow` |    5 |
| asOf | E haiku | 初回・最終 |    6 |                   0 |                 0 |    6 |

#### D で届いた根拠が E の初回に出なかった例

各問の採点は同じレポートの `rows`、表示順と本文は [D.json](results/replay/2027-01-01T15-17-32.582Z/D.json) と Git 外の `target/temporal-db/<構成>/results/replay/2027-01-01T15-17-32.582Z/<構成>.json` の `samples[].calls[].text` で確認しました。出来事の ID と検査語は [questions.txt](questions.txt) と [events.txt](events.txt) にあります。

- `key`（主経路）。D の 6 位に「保冷庫の鍵は青箱に変更しました」という原文だけの訂正（`c2`）が出ました。E luna の 1、2 位は赤箱に返すという旧決定の Claim でした。初回の 20 件にも、1 位の `sources` にも訂正は出ませんでした。`key` はエージェント評価の対象外で、赤箱を回答に採用したかは測っていません。
- `wallNow`（主経路と時点指定）。どちらも D の 5 位に「五月から漏水」と分かった原文（`h2`）、7 位に対応する remember が出ました。E luna では 1 位が版木の置き場所、2 位が貴重品室の開放時間で、初回 20 件中 19 件が Claim でした。主経路で 1 位の `sources` を読んでも漏水の根拠には届きませんでした。時点指定では `search` だけを実行しました。
- `night`（主経路）。D の 6 位には西門集合の撤回と時計塔への変更を伝える原文（`a3`）が出ました。E haiku では 1 位に時計塔への決定、3 位に西門集合の撤回が別々の Claim として出ました。両方の検査語「西門」「時計塔」を含む Claim はなく、初回は未到達です。1 位の `sources` で両方を含む remember に届きました。

### グラフの生成

[luna-generation.json](results/luna-generation.json) と [haiku-generation.json](results/haiku-generation.json) の `usage` で、各段階の港（`port`）と展示館（`hall`）を合計しました。列は順に `calls`、`input`、`cached`、`output`、`reasoning`、`ms` です。入力から推論までの単位はトークンです。時間は各呼び出しの累計で、並行した呼び出しの時間も足しています。

| 構成  | 段階     | 呼出し |      入力 | キャッシュ入力 |    出力 |    推論 | 累計時間（ms） |
| ----- | -------- | -----: | --------: | -------------: | ------: | ------: | -------------: |
| luna  | plan     |     42 |   187,206 |        166,501 | 215,651 | 164,905 |      1,345,772 |
| luna  | contents |     42 |   141,975 |        100,163 | 238,063 | 170,216 |      1,469,706 |
| luna  | entity   |    830 | 1,064,496 |              0 | 143,301 | 120,426 |      1,742,702 |
| luna  | 合計     |    914 | 1,393,677 |        266,664 | 597,015 | 455,547 |      4,558,180 |
| haiku | plan     |     42 |   351,248 |        300,314 | 713,522 | 646,810 |      3,535,524 |
| haiku | contents |     42 |   227,382 |        180,769 | 199,421 | 159,509 |        868,517 |
| haiku | entity   |    278 |   456,102 |        287,730 |  75,888 |  70,244 |        546,526 |
| haiku | 合計     |    362 | 1,034,732 |        768,813 | 988,831 | 876,563 |      4,950,567 |

件数は各モデルの `target/temporal-db/<構成>/graph.db` を読み取り専用で開き、`claim`、`entity`、`topic` の各テーブルで `COUNT(*)` を取った値です。費用は [issue 26](https://github.com/sabit63/memnive/issues/26) の「小規模の実装と結果」（2027 年 1 月 2 日）にある、コメント時点の公開料金から見積もった値です。

| モデル             | Claim | Entity | Topic | 生成費用の見積もり |
| ------------------ | ----: | -----: | ----: | -----------------: |
| `gpt-6-luna`       |   627 |  1,183 |   258 |           約 $0.42 |
| `claude-haiku-5-5` |   600 |    545 |   169 |           約 $0.53 |

両モデルの入力は remember 50 件、計 16,548 字（`memories`、`characters`）です。標準規模の見積もりでは、生成する Claim の件数は remember の総文字数に比例すると仮定します。今回の実測は luna が 26.4 字、haiku が 27.6 字に 1 件でした。これはテストデータでの値で、実際の DB では Claim 1 件あたり 84〜90 字でした。テストデータの remember は実際の DB と同じくらいの長さですが、1 件から生まれる Claim は 3 倍ほど多くなります（実際の DB は 3〜4 件、テストデータは 11〜12 件）。

### エージェント評価

`night`、`gaugeThen`、`wifi` を各構成で 1 回ずつ試しました。ここに載せるのは 2027 年 1 月 2 日の 2 回目です。1 回目は、試行の一部が基準日や過去の日付を `knownAt` に渡しました。DB の記録時刻は投入時の実時刻なので、後から取り込んだ記録が隠れました。`search` で候補が 0 件になった試行が 3 回、`find` で原文だけが見えて Claim が隠れた試行が 4 回です。2 回目は、試行の指示文に「記録は、この日までの会話を後からまとめて取り込んだもの」と足しました。core も、`find` が原文を `knownAt` で絞るようにした版（memnive-core `13df5a1`）です。2 回目の 18 試行は、どれも `knownAt` を渡していません。1 回目の結果は Git の履歴（`5b2858e`）に残っています。

[エージェント評価の report.json](results/agents/report.json) の `summaries`（`split=eval`、`by=all`）から、次の項目を示します。

- 正答（`correct/n`）
- 旧決定の誤採用（`staleAdopted`）
- 経緯としての言及（`staleHistory`）
- 記録なしの問いでの断定（`unsupported`）
- `memory_read` の回数（`calls`、session を含む）と応答トークン（`tokens`、推定）。どちらも 3 問の合計です。
- 再確認（`reviewed`）と食い違い（`disagreed`）

| 構成    | 正答 | 誤採用 | 経緯の言及 | 根拠なしの断定 | `memory_read` | 応答トークン | 再確認 | 食い違い |
| ------- | ---: | -----: | ---------: | -------------: | ------------: | -----------: | -----: | -------: |
| A       |  1/3 |      0 |          0 |              0 |             0 |            0 |      0 |        0 |
| B       |  3/3 |      0 |          0 |              0 |             8 |        2,250 |      0 |        0 |
| C       |  3/3 |      0 |          1 |              0 |             8 |        5,165 |      0 |        0 |
| D       |  3/3 |      0 |          0 |              0 |             9 |       10,143 |      0 |        0 |
| E luna  |  3/3 |      0 |          1 |              0 |             8 |        6,514 |      0 |        0 |
| E haiku |  3/3 |      0 |          1 |              0 |            10 |        6,980 |      0 |        0 |

正答の数は、1 回目と変わりませんでした。`rows` で A が正答したのは、記録のない `wifi` だけです。経緯の言及は、3 構成とも `night` の回答でした。E haiku の `night` は正答しましたが、必要な根拠のすべてには届いていません（`final=false`）。[初回判定](results/agents/judge/first/output.json)に `uncertain` はなく、D と E で正誤が分かれた問いもありませんでした。そのため、再確認のセッションは開いていません。

### この結果から言える範囲

港と展示館の合成会話では、生成グラフを使う両構成が主経路の初回到達で D を下回りました。必要な原文が一つでも見えた問数（`summaries` の `route=main`、`split=eval`、`by=all` の `log`）も、D の 11 問に対して E luna は 4 問、E haiku は 6 問でした。

自動評価は 16 問、回答の評価はそのうち 3 問で、グラフの生成もモデルごとに 1 回です。実際の会話や別の生成結果でも同じ差が出るかは分かりません。標準規模では、生成グラフの E が初回到達で D を下回るかを再確認します。上位を占める Claim が根拠の原文を押し出すという仮説も検証します。ただし、テストデータは実際の DB より remember 1 件あたりの Claim が 3 倍ほど多いので、押し出しの一部はデータの作りによるかもしれません。
