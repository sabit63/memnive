# データと Provider

Dashboard での閲覧と管理、外部 Provider の設定、データの取込み・バックアップ・削除の方法です。

## Dashboard を使う

```sh
memnive dashboard          # Desktop アプリを開く
memnive dashboard --http   # ローカル HTTP サーバーを起動し、表示された URL をブラウザで開く
```

Desktop アプリは、`memnive install` が作ったアプリ一覧のショートカットからも開けます。HTTP の URL は使い切りです。別のタブやブラウザで開くときは、コマンドを起動し直してください。

| 画面         | 主な用途                                                               |
| ------------ | ---------------------------------------------------------------------- |
| **Overview** | 状態の診断、処理待ち（**Work**）の確認、端末の接続管理                 |
| **Sessions** | 会話ごとにやり取りを読み返す                                           |
| **Records**  | 語句・種類・期間で記録を探し、本文や根拠を見る                         |
| **Graph**    | 知識グラフを見る。スライダーで過去時点の関係もたどれる                 |
| **Usage**    | Scope と人格が使ったトークン数と呼び出し回数を見る                     |
| **Scope**    | 送信の許可、知識の作り直し、書き出し、履歴の取込み、削除               |
| **Persona**  | 人格の記憶・考え・渡される文脈を見る。使う人格と学びなどの設定を変える |
| **Settings** | 生成モデルと Embedding の Provider を設定する                          |
| **Backups**  | バックアップの作成・下見・復元・削除                                   |

- サイドバーの **Scope** の選択は、**Persona**・**Settings**・**Backups** には効きません。
- **Graph** のスライダーは関係の表示だけを過去に戻します。検索は常に最新のデータで行います。
- **Usage** の人格の分は、学びに使った生成モデルの使用量です。背景の埋め込みは含みません。

復元や削除の途中で閉じても、処理が終わるまで待ってから終了します。履歴の取込みは途中で止まり、一部だけ取り込まれることがあります。

### Persona 画面

見出しの横で、**Personas**（中身を見る）と **Use**（使う人格を選ぶ）を切り替えます。

- **Use**: **Default** の行で既定の人格を、その下の行で[ディレクトリごとの人格](persona.md#人格を選ぶ)を選びます。選ぶとその場で保存します。
- **Personas**: 一覧から開いても、使う人格は変わりません。次のことができます。

| 場所                               | できること                                                                          |
| ---------------------------------- | ----------------------------------------------------------------------------------- |
| **Memories**                       | 会話・覚え書き・背景を読む                                                          |
| **Beliefs**                        | 学んだ考えと根拠を見る、考えを消す、**Learning direction** で学びの方向を変える     |
| **Inspector**                      | 問いを入力し、新しい会話の最初の発言として AI に渡す文章を確かめる                  |
| **Usage**                          | その人格の全期間の使用量を見る                                                      |
| **Learning (use AI)** / **Vector** | 学びと、背景の埋め込みを切り替える。確認画面に送り先のモデルなどが出る              |
| **Work boundary**                  | [技術作業での影響を言い回しに限る](persona.md#技術作業では言い回しだけに影響させる) |

人格の作成は CLI か SKILL で行います（[人格を作る](persona-creation.md)）。**Unavailable** は、開けない人格です。学び、埋め込み、**Work boundary** のうち、オンになっているものをオフにできます。また、その人格を削除できます。

`memnive remote` で接続中の端末では **Use** だけを表示します。既定はサーバーのものを表示するだけで、変えられるのは端末のディレクトリの指定です。

## Provider を設定する

Provider がなくても、記憶の保存と語の一致での検索は使えます。次のことをしたくなったら設定してください。

| したいこと                             | 必要なもの                                                    | 費用と送信                         |
| -------------------------------------- | ------------------------------------------------------------- | ---------------------------------- |
| 言い回しが違っても意味の近い記憶を探す | Embedding（Vector）                                           | 手元のサーバーなら外部に送らない   |
| 会話を Topic・Claim・Entity に整理する | 生成モデル（AI）。Entity の統合には Embedding も必要          | 会話を送り、利用料がかかる         |
| 人格に会話から学ばせる                 | 生成モデルと、[人格ごとの許可](persona.md#人格が会話から学ぶ) | 人格との会話を送り、利用料がかかる |

生成モデルは `gpt-6-luna` と `claude-haiku-5-5`、Embedding は HTTP エンドポイントに対応します。構成ごとの検索結果の違いは [ベンチマーク](../../benchmarks/README.md) を参考にしてください。

設定は **「Provider を登録する → 使うものを選ぶ → Scope に送信を許可する」** の 3 段階です。登録して選んでも、許可していない Scope の記憶は送りません。

### Dashboard から設定する

1. **Settings** の **Vector** で **Add Vector Provider** を開き、URL・モデル ID と、必要なら API キーを入力します。
2. **AI** で、使うモデルの行の右端のボタンから API キーを入力します。環境変数を使うなら不要です。
3. 使う行を選び、**Apply** で確定します。**Test** を使うと、反映前に接続を確かめられます。
4. **Scope** 画面で、**Knowledge** と **Log** それぞれに **Vector** と **AI** を許可します。

**Apply** を押すまで変更は反映されず、画面を離れると消えます。例外は Provider の削除で、確認後すぐに反映されます。

### CLI から設定する

`memnive provider add` を引数なしで実行すると、対話で登録・選択・接続テストまで進めます。次は引数で行う例です。手元の `bge-m3` には、この例の値をお勧めします。

```sh
# 1. 登録する
memnive provider add --generation --provider-id generation --model gpt-6-luna --yes
memnive provider add --vector --provider-id embedding \
  --endpoint http://127.0.0.1:8000/v1/embeddings \
  --model-id bge-m3 --dimensions 1024 --max-chars 1500 \
  --min-similarity 0.73 --entity-min-similarity 0.85 --yes

# 2. 接続を確かめ、使うものを選ぶ
memnive provider test embedding
memnive provider select --generation generation --vector embedding

# 3. 送信を許可する（my-project は自分の Scope 名に置き換える）
memnive admin scope update my-project --allow-generation true --allow-embedding true
```

自動保存した会話も整理や意味検索の対象にするには、原文用 Scope にも許可します。

**設定を変えるとき**: 使用中の Embedding の URL・モデル・次元数・入力文字数の上限を変えると、全 Scope の Vector を消して作り直します。先に下見してください。

```sh
memnive provider update embedding --max-chars 1500 --dry-run
```

**失敗した処理をやり直すとき**: 原因を直してから、選択中の Vector Provider の失敗を全 Scope で再試行できます。

```sh
memnive admin work status
memnive admin work retry --kind vector --selected
```

### API キー

キーは、保存するか環境変数で渡します。保存したキーを先に使います。

```sh
memnive provider update generation --api-key-prompt    # 入力して保存する
memnive provider update generation --remove-api-key    # 消して環境変数に戻す
memnive provider ls                                    # KEY 欄で状態を確認する
```

- 保存したキーは `~/.memnive/providers.v1.json` に**平文**で入ります。本人だけが読める権限にし、画面・ログ・バックアップには出しません。平文で置きたくない場合は環境変数を使ってください。
- 既定の環境変数は、`gpt-6-luna` が `OPENAI_API_KEY`、`claude-haiku-5-5` が `ANTHROPIC_API_KEY` です。Embedding でキーが必要なら `--credential-env` で変数名を指定します。
- **環境変数を変えたら `memnive worker restart` を実行してください。** 動いている Worker は、起動時の環境を使い続けます。
- macOS・Linux では、Worker の環境にキーがなければ、ログインシェルの設定からも探します。Windows では、ユーザーとシステムの環境変数を探し、PowerShell のプロファイルは読みません。
- 接続先や提供元を変えるときは、古いキーを引き継ぎません。新しいキーを同時に指定してください。

## 外部に送る内容

既定では、記憶を外部に送りません。許可した範囲だけを、選択中の Provider に送ります。

| 許可                     | 送る内容                                                           | 送らないもの                |
| ------------------------ | ------------------------------------------------------------------ | --------------------------- |
| **Scope の AI（生成）**  | その Scope の Memory と、知識を組み立てるための Claim・Entity など | 許可していない Scope の記憶 |
| **Scope の Vector**      | その Scope の Memory・Claim、Entity の名前や説明、意味検索の検索語 | 許可していない Scope の記憶 |
| **人格の学び**           | その人格とのすべてのディレクトリでの会話と考え、学びの方向         | ほかの人格の会話            |
| **人格の背景の埋め込み** | その人格の背景と、検索に使う発言や点検の問い                       | 会話の履歴と覚え書き        |

- `memnive init` で新しい Scope を作ると、手元（`localhost` など）の Embedding が選択中なら、その送信は既定で On になります。`memnive admin scope create` で作ると、すべて Off です。
- 接続テストでは、記憶ではなく固定の診断用の文だけを送ります。
- 送信とは別に、配布版は新しい版の有無を GitHub に問い合わせます。記憶は送りません（[止め方](cli-and-maintenance.md#自動の更新確認を止める)）。

### 送信を止める

```sh
memnive admin scope update my-project --allow-generation false --allow-embedding false
memnive provider select --generation none --vector none   # 全体で止める
```

新しい送信は止まりますが、始まっている呼び出しは最後まで進みます。**送信済みのデータは取り消せません。**

知識の整理を始めるまでの待ち時間や同時に進める数は [Worker の動作設定](cli-and-maintenance.md#worker-の動作設定) で変えられます。

## 過去の会話履歴を取り込む

Codex・Claude Code・Antigravity CLI の過去の会話を、原文用 Scope に取り込めます。再実行しても、取り込み済みの会話は重複しません。

**Dashboard**: **Scope** で対象を選び、**Log** 列の **Import history** を押します。取り込むディレクトリを選び、保存先と件数を確認して確定します。

**CLI**: 対象のプロジェクトで実行します。

```sh
memnive history import --directory .
```

候補のある行をまとめて割り当てるなら `Yes`、行ごとに保存先を選ぶなら `Review`（Enter）を選びます。最後の確認で明示的に承諾するまで、取り込みは始まりません。Embedding を許可した原文用 Scope に入れると、Provider への送信も始まるので、確認画面で確かめてください。

> [!WARNING]
> **忘却した発言が戻ることがあります。** 忘却しても、エージェント側の会話ファイルは消えません。戻したくないときは、そのディレクトリを取込みから外すか、元の会話ファイルを消してください。忘却のツールを呼んだターンは取り込みませんが、忘却の対象になった元の発言は取込みの対象です。

- **自動保存を始めた後の会話は取り込みません。** 一度 On にした後は、Off にしていた期間の会話も対象外です。導入前の履歴は、いつでも取り込めます。
- サブエージェントの会話などは除外します。Antigravity CLI の最後のターンは、会話を続けた後で対象になります。
- `SOURCE_BUSY` が出たら、エージェントの書き込みが終わってから再実行してください。

対象のエージェントや履歴の場所を変えるオプションは `memnive help history import` で確認できます。

### スクリプトから取り込む

走査結果にある行のキーと、保存先の Scope ID の対応を渡します。まず両方を調べます。

```sh
memnive history scan --directory . --json   # rows[].groups[].key を控える
memnive admin scope ls                      # 原文用 Scope の ID 列を控える
```

次の 2 つの変数を、控えた値に置き換えて実行します。

```sh
GROUP_KEY='控えた groups[].key の値'
SCOPE_ID='控えた Scope の ID'
memnive history import --directory . --mappings "{\"$GROUP_KEY\":\"$SCOPE_ID\"}" --yes
```

対応を書かなかったグループは取り込みません。

## バックアップと復元

ローカルのバックアップは、作業の DB と**すべての人格**、その設定と許可を一緒に保存します。

```sh
memnive admin backup create
memnive admin backup ls
```

復元するときは、`BACKUP_ID` を一覧で確かめた値に置き換えます。

```sh
BACKUP_ID='一覧で確かめた ID'
memnive admin backup restore "$BACKUP_ID" --dry-run   # 変わる内容を確認する
memnive admin backup restore "$BACKUP_ID"
```

> [!CAUTION]
> **復元は、全体をその時点に戻す操作です。**
>
> - 作成後に**忘却した記憶も元に戻ります**。
> - 作成後に追加した人格や会話は、今のホームからなくなります。
> - 学びや埋め込み、Scope の送信許可も戻ります。再び有効になると、**現在の Provider に会話や背景が送られます**。
>
> 下見で、人格の一覧、有効になる許可、送信先を確認してください。

- 復元の直前の状態は `pre-restore` として自動で保存します。やり直したいときは、その ID を復元します。DB が壊れていて開けないときは、表示される退避先を確認してください。
- 復元には、**作成元のホームの鍵が必要です**。バックアップだけを別のマシンに写しても復元できません。記憶を移すには [JSONL](#scope-ごとに書き出す取り込む) か [`memnive remote`](connections.md)、人格の初期状態を移すには [ひな形](persona-creation.md#ひな形を書き出して作る) を使います。
- API キーは含みません。Provider の選択は現在のものを使います。
- 会話の原文を含みます。不要なものは `memnive admin backup delete` に ID を渡して消してください。
- `BUNDLE_CLEANUP_PENDING` が出ても、復元は終わっています。繰り返さず、`memnive worker restart` を実行してください。
- `memnive remote` の端末から作れるのは、人格を含まない DB 形式だけです。人格も残すには、サーバーで作成してください。

DB だけの古い形式は、人格があるホームでは復元を断ります。扱い方は [旧版からの移行](cli-and-maintenance.md#旧版からの移行) を参照してください。復元を自動化するときの固定方法は `memnive help admin backup restore` にあります。

## Scope ごとに書き出す・取り込む

原文の Memory を Scope 単位で別のホームへ移すには、JSONL を使います。

```sh
memnive admin data export --scope archive --output memories.jsonl
memnive admin data import --file memories.jsonl --mapping mapping.json --dry-run
memnive admin data import --file memories.jsonl --mapping mapping.json
```

`mapping.json` には、元の Scope ID をキー、取込み先の Scope ID を値にした JSON オブジェクトを書きます。ID は、それぞれのホームで `memnive admin scope ls` を実行して確かめます。Topic・Claim・Entity は含まないので、取込み先で生成を許可して作り直してください。

## 知識を作り直す

モデルを変えたときなどに、元の Memory から Topic・Claim・Entity を作り直せます。**生成モデルをもう一度呼ぶので、利用料がかかることがあります。**

```sh
memnive admin knowledge outdated                                   # 古い設定で作った知識の件数
memnive admin knowledge rebuild --scope my-project --all --dry-run # Scope 全体を作り直す
memnive admin knowledge rejudge --scope my-project --dry-run       # Entity の同一性だけを判断し直す
memnive admin work status --scope my-project                       # 進み具合
```

確認できたら `--dry-run` を外します。会話を選んで作り直すには、`memnive admin knowledge sessions --scope my-project` で確かめた ID を `--session` に渡します。

## 記憶を削除する

残したいものに合わせて選びます。特定の話題だけを消すなら、先に [忘却](daily-use.md#記憶を忘れさせる) を検討してください。

| 消したいもの                     | 残るもの                   | 下見のコマンド                                                                                    |
| -------------------------------- | -------------------------- | ------------------------------------------------------------------------------------------------- |
| 知識（Topic・Claim・Entity）だけ | Memory                     | 下見なし。`memnive admin knowledge delete --scope archive` の確認で確定                           |
| 作業ログの古い会話だけ           | 新しい会話と、知識用 Scope | `memnive admin data purge --scope my-project-log-7k2f9q --to 2026-11-01T00:00:00+09:00 --dry-run` |
| Scope の中身すべて               | Scope 自体と設定           | `memnive admin data purge --scope archive --dry-run`                                              |
| Scope と中身                     | ほかの Scope               | `memnive admin scope delete archive --dry-run`                                                    |

`archive` などの名前は、対象の Scope に置き換えてください。`--dry-run` を外し、Scope 名を入力すると確定します。

- **知識だけを消すと、その Scope の生成の許可も Off になります。** すぐに作り直されるのを防ぐためです。On に戻すと、残った Memory から作り直します。
- **知識用 Scope を消すと、組の原文用 Scope も消えます。**
- **期間の指定は原文用 Scope だけ**に使えます。`--from` は含み、`--to` は含みません。知識用 Scope を整理するには、SKILL の `memnive-compact` を使います。
- **人格に保存した会話、バックアップ、エージェント側の会話ファイルは残ります。** 復元や再取込みで記憶が戻ることがあります。
- DB のファイルは小さくなりません。空いた領域は次の保存に使います。
- 途中で止まったときは、同じコマンドをもう一度実行してください。

人格を消すには [人格を削除する](persona.md#人格を削除する)、すべてを消すには [アンインストール](cli-and-maintenance.md#memnive-をアンインストールするmemnive-uninstall) を参照してください。
