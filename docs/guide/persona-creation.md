# 人格を作る

人格を作る方法は 4 つあります。作った人格の選び方は [人格を使う](persona.md) を参照してください。

| 状況                                         | 方法                                              |
| -------------------------------------------- | ------------------------------------------------- |
| イメージや資料はあるが、Seed は書いていない  | [AI と話しながら作る](#ai-と話しながら作る)       |
| Seed と背景のファイルがある                  | [ファイルから作る](#ファイルから作る)             |
| 別のホームや別の ID で、初期状態から作り直す | [ひな形を書き出して作る](#ひな形を書き出して作る) |
| 今の人格の記憶の一部を引き継いで、別に育てる | [既存の人格から分岐する](#既存の人格から分岐する) |

どの方法も、単独のマシンかサーバーで行います。`memnive remote` で接続中の端末では作れません。

**作る前に決めること**: Seed と背景は、作成後に差し替えられません。直すときは、別の ID で作るか、[削除して作り直します](persona.md#人格を削除する)。作り直すと、それまでの会話・覚え書き・学びは引き継がれません。育て始める前に、話し方と背景を確かめてください。

## AI と話しながら作る

Claude Code と Antigravity CLI では `/memnive-create-persona`、Codex では `$memnive-create-persona` と呼びます。続けて、作りたい人物や資料の場所を書けます。

```text
/memnive-create-persona 開発重視で、港町の灯台守の娘「ミラ」を作りたい
```

AI が確認を求めるのは、ふだんは次の 3 回です。直しや食い違いがあるときだけ、追加で聞きます。承認していない文は人格に入りません。

1. **始める前**: 作り方、使う場面と言語、資料の範囲、ID、埋め込み・学び・切り替えの希望をまとめて聞きます。
2. **作る前**: 人物像・口調・考え・背景に分けた文の表、返事の見本、Seed と背景の JSON、下見の結果をまとめて見せます。1 回の承認で新しい ID で作ります。
3. **作った後**: 問いに背景が当たるかの点検の結果と、1 で希望した操作の下見をまとめて見せます。点検を受け入れるか、アイコン、埋め込み、学び、切り替えに、項目ごとに答えてください。まとめての「OK」や答えのない項目では、埋め込みも学びもオンにしません。

アイコンは、画像のパスを渡すか、既存のキャラクターなら AI に探してもらうか、なしかを選びます。探すときは、AI が Web から候補を 3 つまで集め、元のページと手元のパスを並べて見せるので、1 つ選ぶか、どれも使わないかを答えてください。この 1 回だけ往復が増えます。

今の会話で人格が働いているときは、その前に 1 回だけ確かめます。会話がその人格に保存され、応答にも影響することを伝えるので、続けるか、新しい会話でやり直すかを選んでください。

### 開発重視と再現重視

|            | 開発重視                                                       | 再現重視                                             |
| ---------- | -------------------------------------------------------------- | ---------------------------------------------------- |
| 向いている | 一緒に作業しやすい相手がほしい                                 | 原作や設定にできるだけ近づけたい                     |
| 口調       | 一人称と語尾は残し、作業の話では大げさな言い回しや冗談を控える | 大げさな言い回しや感情の動きも、作業の話を含めて残す |
| 欠点       | 作業に障らない言い方に直す                                     | 出る場面と例外を添えて、そのまま残す                 |
| 背景       | 望むときだけ作る                                               | 出来事や人間関係を背景として提案する                 |

### 気を付けること

- 実在の人物は、人格化や調査の対象にしません。
- **作成中の会話も、普段どおり自動保存されます。** 残したくないときは、`memnive uninit` で止めたディレクトリで呼んでください。人格を外すだけでは、作業ログは止まりません。
- Seed、背景、調査の控え、アイコンの候補は、作業ごとに OS の一時フォルダの中に新しく作るフォルダに、平文で置きます。点検を受け入れてアイコンが決まったときと、作成を取りやめたときに、AI がフォルダごと消します。途中で止まったときは、続きに使うので残します。
- エージェントの sandbox の中では、`memnive persona` のコマンドが `WORKER_ACCESS_DENIED` で失敗することがあります。アイコンの候補のダウンロードも、通信を止める sandbox では失敗します。AI が sandbox の外での実行許可を求めたら、コマンドを確かめて許可してください。

手順の正本は [`memnive-create-persona`](../../crates/memnive/src/integration/skills/memnive-create-persona/SKILL.md) です。

## ファイルから作る

次の**どちらか 1 つ**を選びます。先に `--dry-run` を付けると、何も書き込まずに件数と量を確かめられます。

```sh
# A. 背景なし
memnive persona create mira --seed ./mira.seed.json --dry-run
memnive persona create mira --seed ./mira.seed.json
```

```sh
# B. 背景あり
memnive persona create mira --seed ./mira.seed.json --backgrounds ./mira.backgrounds.json --dry-run
memnive persona create mira --seed ./mira.seed.json --backgrounds ./mira.backgrounds.json
```

どちらにも `--icon ./mira.png` を足すと、アイコンも一緒に登録します。

- **背景は後から追加できません。** 同じ ID で入力を変えて `create` を実行すると拒否されます。
- 途中で止まったときは、**同じ入力で**もう一度実行すると続きから完成します。アイコンの画像も入力に含みます。
- ID は英小文字・数字・`_`・`-` で、先頭は英小文字か数字です。
- 人物像などが長すぎて最初の文脈に入りきらない Seed は拒否します。細かな設定は背景に移してください。

Seed と背景の書き方は、SKILL が使う [`persona-inputs.md`](../../crates/memnive/src/integration/skills/memnive-create-persona/references/persona-inputs.md) にまとまっています。

### アイコンを付ける

アイコンは、Dashboard で人格を見分けるための画像です。受け付けるのは、PNG・JPEG・WebP の静止画で、3 MiB 以下、縦横とも 4096 px 以下のものです。中央を正方形に切り抜き、128×128 の PNG にして保存します。画像に含まれるメタデータは保存しません。

Seed や背景と違って、アイコンは作った後でも差し替えられます。Dashboard の **Persona** でも変えられます。

```sh
memnive persona icon set mira ./mira.png --dry-run
memnive persona icon set mira ./mira.png
memnive persona icon clear mira
```

### 背景を持たせる

背景は、人格が必要なときだけ読む資料です。原作の設定や台詞集などに向いています。常に効いてほしい性格や口調は Seed に、話題に出たときだけ要ることは背景に書きます。

```json
[
  { "text": "ミラは港町ノルデの灯台守の娘で、十二歳まで灯台で暮らした。" },
  {
    "text": "利用者とは、灯台の修理を手伝った夏に知り合った。",
    "partner_id": "memnive-user"
  },
  {
    "text": "ノルデの灯台は一九八〇年の嵐で一度消えた。",
    "occurred_at": "1980-09-14T00:00:00Z"
  }
]
```

- `partner_id` に `memnive-user` を書くと、利用者との間のことになります。省くと、誰に対しても共通の背景です。
- `occurred_at` は RFC 3339 の日時です。Unix epoch（1970 年）より前は書けません。
- **話題ごとに短く分けてください。** 1 回に引用できる量は限られ、長い背景は一部だけが引用されます。

### 点検する

選んでいない人格も点検できます。点検の問いは発言として記録しません。

```sh
memnive persona inspect mira                                          # Seed、背景の件数、埋め込みの状況
memnive persona inspect mira --query "灯台の修理"                     # 問いに当たる背景
memnive persona inspect mira --hook --directory . --query "灯台の修理"  # 実際の Hook と同じ条件で試す
```

`--hook` なしの点検は、Hook より広く語の一致を拾います。ここで当たっても、実際の会話では引用されないことがあります。会話の続きを試す `--follow-up` と `--prior-query` は、`memnive help persona inspect` で確認してください。

背景の埋め込みをオンにした人格では、点検の問いも Vector 用 Provider に送ることがあります。

## ひな形を書き出して作る

作成時の Seed と共通の背景だけを、1 つの JSON ファイルに保存します。別のホームに移すときや、初期状態から別に育てたいときに使います。

```sh
memnive persona export mira --output ./mira.template.json --dry-run
memnive persona export mira --output ./mira.template.json

# 新しい ID で作る。別のホームで実行してもよい
memnive persona create mira-copy --from-template ./mira.template.json --dry-run
memnive persona create mira-copy --from-template ./mira.template.json
```

**会話、覚え書き、学んだ考え、利用者との間の背景は含みません。** 記憶ごと残すには[バックアップ](data-and-providers.md#バックアップと復元)を使ってください。ファイルは平文なので、共有する前に中身を確認してください。既存のファイルは上書きしません。

## 既存の人格から分岐する

編集した Seed と、選んだ覚え書き・背景から、別の ID の人格を作ります。元の人格と今の選択は変わりません。

AI と進めるなら、Claude Code と Antigravity CLI では `/memnive-fork-persona`、Codex では `$memnive-fork-persona` と呼びます。手順の正本は [`memnive-fork-persona`](../../crates/memnive/src/integration/skills/memnive-fork-persona/SKILL.md) です。

CLI では、資料を確かめてから下見します。`./sora.seed.json` は、元の Seed を編集して用意したファイルです。

```sh
memnive persona inspect mira --json
memnive persona fork-source mira notes --json         # 覚え書き
memnive persona fork-source mira backgrounds --json   # 背景
memnive persona fork mira sora --seed ./sora.seed.json --notes all --backgrounds none --dry-run --json
```

下見の結果を確定します。2 つの変数は、下見の `data` にある値に置き換えてください。元の人格が変わっていたら失敗するので、下見からやり直します。

```sh
GENERATION='下見の expectedSourceGeneration の値'
DIGEST='下見の expectedSnapshotDigest の値'
memnive persona fork mira sora --seed ./sora.seed.json --notes all --backgrounds none --yes \
  --expected-source-generation "$GENERATION" --expected-snapshot-digest "$DIGEST" --json
memnive persona inspect sora --json
```

- `--notes` と `--backgrounds` の既定は `none` です。引き継ぐものだけを `all` か ID で指定します。
- 会話と学んだ考えはコピーしません。学びと背景の埋め込みはオフで始まります。
- アイコンは、`--copy-icon` を付けたときだけコピーします。付けなければ、アイコンなしで始まります。AI と進めるときは必ず写し、分岐した後に、このまま使うか、画像を渡すか、探してもらうか、外すかを聞きます。
- **片方で忘れても、もう片方にコピーした内容は残ります。**

追加の覚え書きや背景、学びの方向の引き継ぎ方は `memnive help persona fork` で確認してください。
