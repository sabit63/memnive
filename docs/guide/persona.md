# 人格を使う

人格を 1 つ選ぶと、AI がその人物として話し、会話と覚え書きを覚えます。同じ人格を選べば、Claude Code・Codex・Gemini CLI・Antigravity CLI のどれで話しても記憶がつながります。人格の機能は [psynive-core](https://github.com/sabit63/psynive-core) を使っています。Psynive の MCP サーバーを別に登録する必要はありません。

## 作業の記憶との違い

|                  | 作業の記憶                              | 人格の記憶                                       |
| ---------------- | --------------------------------------- | ------------------------------------------------ |
| 範囲             | `memnive init` したプロジェクトの Scope | 同じ人格を使うすべてのディレクトリとエージェント |
| 有効にする操作   | `memnive init`                          | 人格を選ぶ（`init` は不要）                      |
| 会話の保存       | 原文用 Scope が On なら作業ログへ       | 人格が働いていれば、作業ログとは別に保存         |
| 両方を止める操作 | `memnive uninit`                        | `memnive uninit`                                 |

自動保存を Off にしても人格への保存は続きます。人格を外しても作業の記憶は続きます。

## はじめかた

人格は、人物像・口調・価値観などを書いた **Seed**（JSON）から作ります。Seed を書かずに作るには、[AI と話しながら作る](persona-creation.md#ai-と話しながら作る) SKILL が使えます。

Seed がある場合は、次の**どちらか 1 つ**を実行します。

```sh
# A. 背景なしで作る
memnive persona create mira --seed ./mira.seed.json
```

```sh
# B. 背景も一緒に取り込んで作る
memnive persona create mira --seed ./mira.seed.json --backgrounds ./mira.backgrounds.json
```

> [!IMPORTANT]
> **背景を取り込めるのは作成時だけです。** A で作った `mira` に、後から背景を追加することはできません。A の後に B を実行すると、入力が違うため拒否されます。背景が必要になったら、別の ID で作るか、[削除して作り直して](#人格を削除する)ください。背景の書き方は [背景を持たせる](persona-creation.md#背景を持たせる) にあります。

作ったら、既定の人格に選びます。

```sh
memnive persona list          # 作った人格の一覧
memnive persona use mira      # ホームの既定にする
memnive persona status        # 今のディレクトリで働く人格と、その理由
memnive persona off           # 既定から外す
```

新しい会話で話しかけてください。

## 人格を選ぶ

選び方は 3 つあります。普段は「既定」だけで足ります。

| 目的                                       | 方法                                                                                          |
| ------------------------------------------ | --------------------------------------------------------------------------------------------- |
| どこでも同じ人格と話す                     | `memnive persona use mira`                                                                    |
| 特定のディレクトリと配下だけ変える・止める | `memnive persona use mira --directory` / `memnive persona off --directory`                    |
| 特定のエージェントだけ変える・止める       | `memnive install --agent codex --persona mira` / `memnive install --agent codex --no-persona` |

複数を指定したときは、上にあるものが優先されます。

| 優先順位 | 設定                                                                   |
| :------: | ---------------------------------------------------------------------- |
|    1     | `memnive uninit` による停止。ほかの指定があっても人格は働かない        |
|    2     | 連携や接続での明示（`--persona` / `--no-persona` / `MEMNIVE_PERSONA`） |
|    3     | ディレクトリの指定。最も近い親の指定が効く                             |
|    4     | ホームの既定。`memnive remote` で接続中はサーバーの既定                |

自動で 3 と 4 に従うのは、対応エージェントの連携と、作業用 Scope を指定しない `memnive tool` です。汎用の MCP 接続と HTTP 接続では、2 で明示したときだけ人格を使います。

```sh
memnive persona use mira --directory          # 今のディレクトリと配下を mira にする
memnive persona off --directory ./private     # ./private と配下では使わない
memnive persona unset --directory ./private   # 指定を消し、親の指定か既定に戻す
memnive install --agent codex --inherit-persona   # Codex での明示を解除する
```

**つまずきやすいところ**

- **ディレクトリの指定が効かない**: 連携での明示が優先されています。`persona off --directory` は、該当する連携と解除コマンドを表示します。解除した後はエージェントを再接続してください。
- **指定した人格が開けない**: 別の人格には切り替わりません。人格なしで続くか、明示した接続ではエラーになります。
- **会話の途中で指定の違うディレクトリへ移った**: Hook は発言したときのディレクトリ、MCP は接続したディレクトリで人格を選びます。会話の保存先と、検索や覚え書きの対象が別の人格になることがあるので、新しい会話を始めてください。
- **既定を変えた**: 既定に従う連携では、次の発言から効きます。

ディレクトリの指定はこのマシンの設定に記録し、ディレクトリ内にファイルは置きません。Dashboard の **Persona** → **Use** でも変えられます。

## AI に届く文脈

人格が働くディレクトリでは、発言のたびに Hook が文脈を添えます。

- **最初の発言**: 人物像、口調、価値観、考え、覚え書きに、前の会話や、発言に関係する過去の発言と背景を、収まる範囲で加えます。
- **会話の続き**: 名前と一人称、変更のあった覚え書き、新しく見つかった関連する発言や背景だけを渡します。同じ内容を毎回送らず、文脈を節約するためです。

既定では、エージェントが会話を圧縮しても、人物像などを自動で送り直すことはありません。長い会話で口調が薄れるときは、定期的に送り直せます。

```sh
memnive config set personaFullContextInterval 3   # 3 ターンおきに全体を送る。0 で止める
```

文脈は 1.25 秒以内に用意できなければ省き、会話を止めずに続けます。Hook が渡す文章は次のコマンドで確かめられます。

```sh
memnive persona context mira                        # 人格の部分の文章
memnive persona inspect mira --query "灯台の修理"   # 問いに当たる背景と、文脈に入るか
```

文字数の配分や再送の条件は [人格・Relay・Hook の内部仕様](../dev/persona-internals.md) を参照してください。

## 覚え書き

「ミラ、これからは私をリオと呼んで」のように、**人格にはっきり頼んだ、これからも続くこと**を、AI が覚え書きにします。同じ人格を使うすべてのディレクトリで効きます。

- プロジェクトの決まりごとや、どちらとも取れる「覚えておいて」は、作業の知識用 Scope に保存します。人格に残したいときは、人格への頼みだと分かるように伝えてください。
- 「やっぱりレイと呼んで」のような言い直しは、新しい覚え書きとして加わります。
- 覚え書きが増えると、前の会話や関連する発言に使える量が減ります。要らなくなったものは「〜と頼んだ覚え書きを忘れて」と頼んで消してください。
- 人格に接続できるクライアントは、覚え書きを書き込めます。書いた内容は、その人格を使うすべての会話に届くので、信頼できるクライアントにだけ接続を許可してください。

## 人格の会話が残る範囲

発言と応答が組になったら、人格専用の Scope に保存します。応答が来なかったターンは保存しません。

人格側の会話の本文は、ずっとは残りません。新しい 20 組、考えや価値観の根拠になっている組、学びを待つ組を残し、ほかは自動で消えます。作業ログに保存した会話は消えません。長く読み返したい会話があるなら、作業の Scope がある場所で話してください。

忘れさせるときは、「先週の旅行の話を忘れて」のように頼むか、`memnive-forget` を使います。発言と応答のどちらを選んでも、人格はそのターンの両方を忘れます。作業ログにある同じ会話は残ります（[記憶を忘れさせる](daily-use.md#記憶を忘れさせる)）。

## 人格が会話から学ぶ

人格ごとに、会話を振り返って考えを育てるかを選べます。**既定はオフ**です。

```sh
memnive persona learning on mira --dry-run   # 送信先などを確認する
memnive persona learning on mira
memnive persona learning status mira         # 状態、止まった理由、待っている発言の件数
memnive persona learning retry mira          # 止まったものをやり直す
memnive persona learning off mira
```

- **その人格とのすべてのディレクトリでの会話と考えを、選択中の生成モデルに送ります。** 作業の Scope の送信許可とは別の設定です。モデルの利用料がかかることがあります。
- 生成用の Provider を選び直すと、新しい送り先で学びを続けます。
- 最後の発言や応答からしばらく待って始めます。待ち時間は [`waitHours`](cli-and-maintenance.md#worker-の動作設定) です。
- オフにしても、学んだ考えは残ります。送信済みの会話は取り消せません。

### 学びの方向を変える

どんな経験から何を学んでほしいかを文章で指定できます。学びがオンなら、この文も生成モデルに送ります。

```sh
memnive persona direction show --persona mira
memnive persona direction set "失敗から次の確認方法を学ぶ" --persona mira
memnive persona direction clear --persona mira   # Seed の指定も含めて無効にする
memnive persona direction reset --persona mira   # Seed の初期値に戻す
```

会話中に[エージェントへ頼む](../references/mcp-interface-and-search.md#学びの方向の読取りと変更)ことも、Dashboard の **Persona** → **Beliefs** で変えることもできます。

### 学んだ考えを削除する

```sh
memnive persona belief list mira               # 考えの ID と本文
memnive persona belief delete mira 7 --dry-run # 7 は一覧で確かめた ID に置き換える
memnive persona belief delete mira 7
```

**指定した考えをもとに作られた考えも一緒に消えます。** 下見で確認してください。Seed に含まれる考えは消せません。元の会話は残ります。

## 背景を意味でも探す

既定では、背景は発言と同じ語を含むときだけ引用されます。人格ごとに背景の埋め込みをオンにすると、言い回しが違っても意味の近い背景が見つかります。**既定はオフ**です。

```sh
memnive persona embedding on mira --dry-run   # 送り先、モデル、背景の件数を確認する
memnive persona embedding on mira
memnive persona embedding status mira
memnive persona embedding off mira
```

- **背景の本文と、検索に使う発言（マスクし、長ければ抜粋）を、選択中の Vector 用 Provider に送ります。** 会話の履歴と覚え書きは送りません。
- Provider の応答を最大 1 秒待つので、応答の開始が遅れることがあります。間に合わなければ語の一致だけで探します。
- 背景の埋め込みをひととおり試し終え、1 件以上成功してから効き始めます。

## 技術作業では言い回しだけに影響させる

コードレビューなどで、人格の口調は保ちつつ、指摘の内容や重大度は証拠に基づいて判断するよう AI に伝えます。既定はオフです。

```sh
memnive persona work-boundary on mira --dry-run   # 文脈に収まるかを確認する
memnive persona work-boundary on mira
memnive persona work-boundary off mira
```

オフにしても、それまでに渡した指示は会話の履歴に残ります。指示なしで作業するには、新しい会話を始めてください。

## 人格を削除する

```sh
memnive persona delete mira --dry-run   # 退避先と削除対象を確認する
memnive persona delete mira
```

人格のファイルは `~/.memnive/discarded-personas/` に移りますが、**専用 Scope の会話・覚え書き・背景は DB から消えるため、退避したファイルだけでは元に戻せません。** 残したい場合は、先に[バックアップ](data-and-providers.md#バックアップと復元)を取ってください。

既定とディレクトリの指定、学びや埋め込みの許可も消えるので、同じ ID で作り直せます。連携や環境変数で明示した ID は残るため、作り直す前に `memnive persona status` で確認してください。

## 保存待ちや作成途中の人格を片づける

`memnive persona recover --dry-run` で、届けられない会話や作成途中の人格を確認できます。本文は表示しません。作成が途中で止まっただけなら、まず同じ入力で `persona create` をやり直してください。

| 状況                                       | 操作                                              |
| ------------------------------------------ | ------------------------------------------------- |
| 人格がなくなり、届けられないターンが残った | `memnive persona recover --discard-undeliverable` |
| 作成途中の人格を、もう完成させない         | `memnive persona recover --discard-incomplete`    |
| 端末からの保存待ちの記録で処理が止まった   | `memnive persona recover --discard-remote-save`   |

どれも捨てる操作です。最後の操作では、後の忘却との対応が失われることがあります。

## 制限

- `memnive remote` で接続中の端末からできないことがあります。人格の作成・分岐・点検・削除と、既定の選択、学び・埋め込み・`work-boundary`・学びの方向（CLI と Dashboard）は、サーバーで操作してください（[remote で人格と話す](connections.md#remote-で人格と話す)）。
- HTTP 接続では、クライアントが文脈の取得とターンの保存を呼ぶ必要があります（[HTTP で人格と話す](connections.md#http-で人格と話す)）。
- Codex では、利用者が直接話している会話でだけ働きます。サブエージェントと委任された会話には文脈を渡さず、保存もしません。
- Gemini CLI は[実機で確かめていません](daily-use.md#gemini-cli-での制限)。
- 背景は、選んで消せません。
- 人格側の本文が消えた会話は、作業ログに残っていなければ選んで忘れられません。その会話から生まれた考えが残ることがあります。
