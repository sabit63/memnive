# 記憶の案内と読み取り応答の短縮

[#113 の変更後](../recall/README.md)を基準とした比較。保存基準、初期案内、ツール説明、連携先の案内を短くし、同一の会話、端末、保存時刻、発言日を各ページでまとめた。入力スキーマ、Worker、memnive-core の変更はない。検索時の LLM 呼び出しも追加していない。

## 同じ入力を使った比較

`js-tiktoken@1.0.21` の `o200k_base` でテキスト単体を推定した。

| 案内               | 変更前 | 変更後 |
| ------------------ | -----: | -----: |
| MCP 初期案内       |    610 |    352 |
| memory_read 説明文 |    345 |    287 |
| 連携先の案内       |    471 |    243 |
| 計                 |  1,426 |    882 |

案内は **38.1% 減**。説明文はツール定義の一部であり、合計には入力スキーマを含めていない。変更後の SDK で取得した全ツール定義の JSON 配列は [9,955 トークン相当](fixed/meta.json)。

[固定の 41 問い合わせ](compare.mjs)は使い捨ての同一 Worker に接続した新旧の MCP で比較した。旅行、執筆、研究、飲み物の好み、設定変更 4 件の各会話で 5 操作ずつ行い、該当なしの識別子検索も加えた。原文、参照、並び順、発言者、記録時点、周辺発言のリンクを照合した。ヘッダーから各発言の会話・端末・保存日時・発言日時を復元した結果も一致した。参照 ID と取込日時は再実行ごとに変わるため推定値には小幅な差が出る。

| [応答の推定トークン](fixed/reads.json) | 変更前 | 変更後 |
| -------------------------------------- | -----: | -----: |
| search                                 |  3,142 |  2,340 |
| search と timeline                     |  3,438 |  2,514 |
| recent と query                        |  3,158 |  2,356 |
| context                                |  2,606 |  1,994 |
| get                                    |  1,028 |  1,028 |
| find で該当なし                        |     81 |     62 |
| 計                                     | 13,453 | 10,294 |

応答は **23.5% 減**。目安の 30% には届かなかった。個別の原文を取得する get は従来の完全な日時を保持した。長文や異なる端末・日付をまたぐ場合、共通化できる割合は変わる。

## モデルによる作業の比較

Codex CLI 0.177.3、gpt-6-luna と gpt-6-sol（low）。[同じ課題と採点方法](../recall/README.md)で各モデルにつき連携案内あり 8 件、MCP 単独 3 件を再測定した。各版 22 試行。変更前は #113 の保存済み記録、変更後はこのディレクトリの `after-*`。モデルの課題は設定変更で、開発以外の用途は上の固定照会で検証した。

| 指標                                  |       変更前 |       変更後 |
| ------------------------------------- | -----------: | -----------: |
| 成功                                  |        21/22 |        21/22 |
| 履歴依存の参照／成功                  | 12/12・11/12 | 12/12・11/12 |
| 誤変更／引数エラー／再質問            |      0・2・6 |      0・0・7 |
| Memnive 呼び出し                      |           50 |           43 |
| Memnive 応答の推定トークン            |       10,261 |        5,468 |
| キャッシュ済み入力                    |    1,478,707 |    1,334,580 |
| 非キャッシュ入力                      |      118,731 |      112,262 |
| 出力                                  |        7,534 |        7,026 |
| CLI 総トークン                        |    1,604,972 |    1,453,868 |
| 両版で成功した 20 組の CLI 総トークン |    1,450,276 |    1,295,978 |

CLI 総量は **9.4% 減**（Luna 5.6% 減、Sol 13.4% 減）、非キャッシュ入力は **5.4% 減**。総量にはキャッシュ済み入力が含まれる。推定トークンは足し直さず、金額換算もしない。実際にモデルが取得した応答量は 46.7% 減ったが、検索の方法と回数も変わった。各条件 1 周のため、短縮だけによる変化や他のモデルでの効果は確定できない。

変更前は [Luna の識別子課題](../recall/after-luna-installed/trials.jsonl)で完了報告後も設定が変わっていなかった。変更後は [Luna の訂正課題](after-luna-installed/trials.jsonl)で訂正後の原文を取得したが、モデルが旧設定との矛盾を理由に再質問して変更を保留した。

## 再現

リポジトリのルートで [#107 のトークナイザー](../tokens/README.md)を準備する。保存済みの記録の再集計ではモデルを呼ばない。

```sh
export NODE_PATH=target/guidance-tokens/node_modules
node benchmarks/mcp-resume/compact/report.mjs
```

新規計測には [#105 の準備手順](../README.md)に従い、変更前（`3ead4d4f` 相当）を target/memnive-113、変更後を target/debug/memnive に用意する。バイナリは SHA-256 で識別する。固定照会はモデルを呼ばない。モデル試行を両版とも新規実行する場合は計 44 回の利用枠を消費する。

```sh
out=reports/compact/new
export MEMNIVE_RUST_TEST_BINARY="$PWD/target/debug/memnive"
node benchmarks/mcp-resume/run.mjs "$out/new/fixed" --compare-reads target/memnive-113
for stage in old new; do
  if [ "$stage" = old ]; then binary=target/memnive-113; else binary=target/debug/memnive; fi
  for model in luna sol; do
    for mode in installed mcp; do
      BENCH_MODEL="gpt-6-$model" MEMNIVE_RUST_TEST_BINARY="$binary" \
        node benchmarks/mcp-resume/run.mjs "$out/$stage/after-$model-$mode" --recall "$mode"
    done
  done
done
node benchmarks/mcp-resume/compact/report.mjs "$out/new" "$out/old"
```
