# 調整用の 50 件で Claim の密度を測る

[remembers.txt](remembers.txt) の各行はプロジェクト、発言日時（observedAt）、本文を `|` で区切ったものです。児童書の校正、街の音の地図、梨の直売所、巡回人形劇、共同窯の各 10 件を使います。この 50 件は問いや正解と結び付けず、標準規模の評価シナリオにも再利用しません。

## 実行する

[小規模の準備手順](../README.md)で依存を入れてビルドし、リポジトリのルートで次を実行します。引数なしでは、小規模の 16,548 字でかかった費用（luna 約 $0.42、haiku 約 $0.53）から本文の字数に比例させた見積もりだけを表示します。

```sh
node --test benchmarks/temporal/temporal.test.mjs
node benchmarks/temporal/tuning/run.mjs
```

次の 2 コマンドは生成 API の料金が発生します。**コマンドごとに承認を得てから**、手元の bge-m3 を起動し、luna には `OPENAI_API_KEY`、haiku には `ANTHROPIC_API_KEY` を設定して、各 1 回実行します。

```sh
node benchmarks/temporal/tuning/run.mjs luna --use-quota
node benchmarks/temporal/tuning/run.mjs haiku --use-quota
```

モデルごとに `target/temporal-db/tuning/<構成>/` に DB と Vector を保存し、`benchmarks/temporal/results/tuning/<構成>-generation.json` に集計と生成条件を残します。どちらかがあれば再生成を拒みます。進みが 10 分止まった場合や失敗時は `target/temporal-db/tuning/failed-<構成>-*/` のログと使用量を確認してください。再実行には改めて承認が必要です。

## 集計を読む

各 JSON の `density.total` が全体、`density.projects` がプロジェクト別です。

- `charactersPerClaim` は remember の総文字数を Claim 総数で割った値です。失敗の印で処理から外れた remember の字数も分子に含めます。両モデルで 70〜110 字、中心 85 字が目安です。
- `claimsPerMemory` は remember ごとの Claim 件数です。同じ Claim が複数の remember を根拠にすればそれぞれで 1 回ずつ数え、0 件の remember も含めます。全体の Claim 総数では 1 件です。
- `claimCharacters` は Claim 本文の字数です。分布は平均、中央値、p90（昇順で件数の 90% を切り上げた順位）を示します。字数は Unicode コードポイントで数えます。
- `positionShares` は全 Claim に占める各 Position の割合です。未設定は `unset` とし、割合は合否に使いません。
- `entitiesPerClaim` は Entity の総数、`entityClaimsPerClaim` は `entity_claim` の関連行数をそれぞれ Claim 総数で割った値です。分母が 0 の指標は `null` です。

生成時に `INVALID_RESPONSE`、`INPUT_TOO_LARGE`、`INPUT_REJECTED` の失敗印が付いた対象は、残りの処理から外れます。ベンチマークはほかの対象の生成を続け、終了時に残った印を `failures` に段階・理由別の件数で記録します。認証や権限の問題、10 分間の進捗停止では引き続き打ち切ります。

## 書き直し前後の比較

2 回目は両モデルとも Claim 1 件あたりの入力が目標の 70〜110 字に入りました。題材別に見ると、街の音の地図（`soundwalk`）は Claim 1 件あたり luna が 121.2 字、haiku が 112.5 字で、どちらも上限の 110 字を超えました。標準規模でも、ひとつの決定や作業に絞って理由と条件を添え、提案・承認・予定・実施を区別する書き方を採用します。調整用の本文は評価に使いません。

| 回  | モデル                                                              | Claim 総数 | 入力字数 / Claim | remember あたりの Claim 数（平均・中央値・p90） | Claim の字数（平均・中央値） | approved |
| --- | ------------------------------------------------------------------- | ---------: | ---------------: | ----------------------------------------------: | ---------------------------: | -------: |
| 1   | [luna](../results/tuning/round-1/luna-generation.json)              |        259 |             62.3 |                                     5.18・4・10 |                     86.6・67 |     4.2% |
| 2   | [luna](../results/tuning/luna-generation.json)（entity 途中で停止） |        149 |            105.9 |                                      2.98・2・5 |                   132.2・100 |     8.7% |
| 1   | [haiku](../results/tuning/round-1/haiku-generation.json)            |        272 |             59.3 |                                      5.44・5・9 |                     77.7・63 |     4.4% |
| 2   | [haiku](../results/tuning/haiku-generation.json)                    |        166 |             95.1 |                                      3.32・3・5 |                  111.0・85.5 |     7.8% |

初回（50 件、16,131 字、[round-1/remembers.txt](round-1/remembers.txt)）は、梨の試し売りで客が袋を裏返したことまで独立した Claim になりました。手順や観察を並べた記録を中心に 35 件を書き直しました。2 回目（50 件、15,783 字、[remembers.txt](remembers.txt)）の remember 1 件あたりの Claim 数は、平均で luna が 2.98 件、haiku が 3.32 件です。合意 23 の目安（3〜5 件）を luna はわずかに下回り、haiku は範囲内でした。

2 回目の luna は、entity の照合で同じ対象に `UNKNOWN_REFERENCE` が 3 回続き、`INVALID_RESPONSE` の失敗印が 1 件付きました。修正前のベンチマークはここで停止しました。plan と contents は全件完了し、149 件の Claim が公開済みだったため、再生成せず停止時の DB と使用量を集計しました。この JSON はリポジトリに含まれていない集計処理で作成したため、`binary` と `config` がありません。JSON の `status` は `incomplete`、`stoppedAtStage` は `entity` です。entity の使用量は停止時点までの値です。
