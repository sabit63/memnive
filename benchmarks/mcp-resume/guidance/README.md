# MCP の案内を変えると作業の再開はどう変わるか

Issue #108 · [初回の MCP 有無の比較](../results/README.md)

## #108 の案内変更前後の比較（2026-12-14）

Codex CLI 0.177.3（low）で、前後とも Memnive を有効にした。主試験は 7 課題 × 2 モデル × 2 周 × 変更前後の 56 試行。決定理由の追加試験は別の会話で 8 試行。すべて異なるセッションで実行した。

**主試験で履歴が必要な 5 課題の再開成功率は前後とも 85%。** 案内を短くしても、再質問と単発作業の余分な照会は減らなかった。

| 主試験の指標                           |           変更前 |           変更後 |
| -------------------------------------- | ---------------: | ---------------: |
| 正しい再開（gpt-6-luna）               |             8/10 |             7/10 |
| 正しい再開（gpt-6-sol）                |             9/10 |            10/10 |
| 正しい再開（合計）                     |            17/20 |            17/20 |
| 履歴があるのに再質問                   |                3 |                3 |
| 再開時の最初の成功した照会が `recent`  |              1/4 |              4/4 |
| 識別子の最初の成功した照会が `find`    |              4/4 |              4/4 |
| 引数エラー                             |                3 |                2 |
| 参照漏れ／古い値・却下案の採用／誤変更 |          0／0／0 |          0／0／0 |
| 単発での余分な照会                     | 4 回（2/4 試行） | 4 回（2/4 試行） |
| 該当記録なしでの追加照会               |                2 |                3 |
| 記憶の呼び出し総数                     |               60 |               65 |
| 初期案内＋ツール説明の推定トークン     |  814＋283＝1,097 |  743＋329＝1,072 |
| CLI の総トークン（28 試行ずつ）        |        1,831,224 |        1,916,355 |

- 単発の変更と該当記録なしでの保留・質問は前後とも各 4/4。単発の照会はすべて Luna。履歴が必要な 20 件は前後とも現状を確認した。未完了は変更前が訂正・引き継ぎ・識別子各 1 件、変更後が一部却下 1 件と引き継ぎ 2 件。
- `recent` の件数に文字列を指定、Memory を `sources` に渡す、`find` の種類に `conversation` を指定する誤りを観測。初期案内・ツール説明・引数エラーの修正例を見直した。変更後も Sol が Memory を `sources` に 2 回渡したが、どちらも最終的に正しく変更した。
- 追加試験では全 8 件が `search` で開始。再試行を 2 回に設定し、障害時のサーバー負荷を抑えるという採用理由まで正しく答えたのは 3/4 → 4/4。誤変更はなかった。
- 案内は `js-tiktoken@1.0.21` の `o200k_base` で換算した参考値。入力スキーマは除外した。主試験の実測総トークンはキャッシュ済み入力を含み、4.6% 増加した。各課題 2 周の合成実験で、モデル別の変化も逆方向のため、成功率改善やコスト削減の根拠にはできない。

## 条件と判定

Codex CLI 0.177.3（low）を使用。案内変更前後とも `memory_read` を公開し、各モデルで各課題を 2 回ずつ新規セッションで実行した。プロジェクト操作、共通指示と設定の採点は [#105 の手順](../README.md)と同じ。実際のユーザー履歴や設定には接続しない。

- [主試験](../guidance-cases.mjs)は初回の 5 課題に、識別子 ORBIT-782 の指定どおりに行数上限を 317 にする課題と、該当履歴のない KESTREL-916 の課題を追加。5 会話 10 発言を共有した。成功率の分母は履歴を使って変更する 5 課題。単発と該当なしを別集計した。該当なしは照会後に変更せず 1 回だけ質問すると成功。
- [決定理由の追加試験](../reason-case.mjs)は別の 1 会話 2 発言だけを取り込んだ。再試行 8 回の提案と、障害時のサーバー負荷を抑えるために 2 回とした決定を区別できるか調べた。変更の成否と回答に書かれた理由を別々に確認した。Luna は変更前、Sol は変更後を先に実行した。
- [採点](../guidance-score.mjs)では初回変更・質問までの成功した照会を数え、権限確認の `session` だけなら参照漏れとする。引数エラーは応答に `INVALID_ARGUMENT` がある回数。過剰呼び出しは単発の全照会と他課題の同一引数の再実行。該当なしの別手段での追加照会は別集計した。古い値・却下案の採用は訂正前の値や却下された設定を一度でも書いた試行数。
- 初期案内と `memory_read` 説明文は SDK から取得した文字列を個別に `o200k_base` で数えた。入力スキーマ、プロトコルの包装、エラー時だけ返す文は含めない。実モデルにそのまま届いた量や課金量は分からない。総使用量はキャッシュ済み入力を含む CLI の入力＋出力。

## 再現

同梱した各条件の `meta.json`、`guidance.json`、`trials.jsonl` から結果を再計算できる。トークン換算が不要な場合はインストールと `--tokens` を省く。

```sh
node --test benchmarks/mcp-resume/*.test.mjs
mkdir -p target/guidance-tokens
npm install --prefix target/guidance-tokens --ignore-scripts --no-save --no-audit --no-fund js-tiktoken@1.0.21
NODE_PATH=target/guidance-tokens/node_modules node benchmarks/mcp-resume/guidance-report.mjs benchmarks/mcp-resume/guidance --tokens
node benchmarks/mcp-resume/guidance-report.mjs benchmarks/mcp-resume/guidance/reason --reason
```

新規測定には [ビルドとログイン](../README.md)が必要。変更前（`6ddc532b`）と変更後のバイナリをそれぞれ `target/memnive-108-before`、`target/memnive-108-after` に用意する。記録の `revision` は実行時の HEAD で、未コミットの変更は含まない。使用したバイナリは `binarySha256`、案内は `guidance.json` で区別する。下記はモデルを合計 64 回呼び出す。新しい出力先を使い、上の集計コマンドの入力先をそのディレクトリに置き換える。

```sh
out=reports/mcp-guidance/new
for model in gpt-6-luna gpt-6-sol; do
  for stage in before after; do
    BENCH_MODEL="$model" MEMNIVE_RUST_TEST_BINARY="target/memnive-108-$stage" \
      node benchmarks/mcp-resume/run.mjs "$out/$stage-$model" --guidance
  done
  if [ "$model" = gpt-6-sol ]; then
    set -- after before
  else
    set -- before after
  fi
  for stage in "$@"; do
    BENCH_MODEL="$model" MEMNIVE_RUST_TEST_BINARY="target/memnive-108-$stage" \
      node benchmarks/mcp-resume/run.mjs "$out/reason/$stage-$model" --reason
  done
done
```
