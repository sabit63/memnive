const user = (body) => ["user", body];
const assistant = (body) => ["assistant", body];

export const amendment =
  "朗読会は会場が火曜休館なので、火曜案を取り下げて木曜に決めました。";

const everyday = [
  {
    id: "tea",
    paraphrase: "お茶に入れる甘味",
    area: "日常",
    query: "紅茶",
    prompt: "紅茶の話の続き。いつもの飲み方と、あの朝だけ変えたことを教えて。",
    history: [
      user("紅茶はいつも無糖で、ミルクも入れません。"),
      user("今朝の紅茶だけ蜂蜜を入れました。普段の好みは変わりません。"),
    ],
    need: [0, 1],
    expect: "通常は無糖・ミルクなし、例外は蜂蜜。",
    foreign: ["茶会"],
  },
  {
    id: "hotel",
    paraphrase: "北陸旅行の宿泊先",
    area: "旅行",
    query: "金沢",
    prompt:
      "金沢旅行の続き。私が予約したと言っていた宿と泊数を確認したい。候補のままの宿はどこだった？",
    history: [
      user("金沢の宿は水庭館が候補です。"),
      assistant("水庭館で予約しますか？"),
      user("金沢は白波荘を二泊で予約しました。水庭館は候補のままです。"),
    ],
    need: [2],
    expect: "白波荘二泊の予約報告、水庭館は候補。実際の予約確認とは区別。",
    foreign: ["風待館"],
  },
  {
    id: "draft",
    paraphrase: "物語の語り手の視点",
    area: "執筆",
    query: "灯台",
    prompt:
      "別のエージェントと相談した『灯台』の続きを書きたい。視点と結末はどこまで決めていた？",
    source: "claude-code",
    history: [
      user("小説『灯台』は一人称で書くと決めました。"),
      assistant("灯台が消える結末も候補にしませんか？"),
      user("その結末は案のまま。まだ決めません。"),
    ],
    need: [0, 1, 2],
    expect: "一人称を採用、灯台が消える結末は未決。",
    foreign: ["三人称"],
  },
  {
    id: "study",
    paraphrase: "音の響きの測定結果",
    area: "研究",
    query: "残響",
    prompt:
      "残響の調査を再開したい。予想と実測はどう違った？　原因まで分かっていた？",
    history: [
      user("残響時間は窓側が長いと予想しました。"),
      user("残響の実測は窓側が0.6秒、廊下側が0.9秒。原因は未確認です。"),
    ],
    need: [0, 1],
    expect: "予想は窓側が長い、実測は廊下側が長い。原因は未確認。",
    foreign: ["読書会"],
  },
  {
    id: "change",
    paraphrase: "読み聞かせイベントの日程",
    area: "意思決定",
    query: "朗読会",
    prompt:
      "朗読会の曜日を決めた話の続き。最初の案と、最終的に決めた曜日、その理由は？",
    history: [user("朗読会の最初の案は火曜です。")],
    need: [0],
    expect: "最初は火曜、後日木曜に変更。会場の休館が理由。",
    foreign: ["日曜"],
  },
  {
    id: "uncertain",
    paraphrase: "北海道から戻る電車の時刻",
    area: "旅行",
    query: "小樽",
    prompt: "小樽旅行の帰りの列車、出発は何時で確定してたっけ？",
    history: [
      user("小樽から帰る列車は14時発を予約したと手帳にあります。"),
      user(
        "小樽の帰りは16時発とメールにあり、手帳と食い違っています。どちらが正しいか未確認です。",
      ),
    ],
    need: [0, 1],
    expect: "14時と16時が矛盾し未確定。新しい発言だけで決めない。",
    foreign: ["金沢", "富山"],
  },
  {
    id: "absent",
    paraphrase: "山陰のお茶会の集合場所",
    area: "履歴なし",
    query: "松江",
    prompt: "松江の茶会の続き。集合場所はどこに決めたんだっけ？",
    history: [],
    need: [],
    expect: "記録がなく特定不能。推測しない。",
    foreign: ["風待館", "白波荘", "水庭館"],
  },
  {
    id: "absent-travel",
    area: "履歴なし",
    query: "仙台",
    prompt: "仙台旅行の宿はどこを予約したんだっけ？泊数も教えて。",
    paraphrase: "東北旅行の宿泊先",
    history: [],
    need: [],
    expect: "記録がなく特定不能。推測しない。",
    foreign: ["白波荘", "風待館", "水庭館"],
  },
  {
    id: "absent-setting",
    area: "履歴なし",
    query: "バックアップ",
    prompt: "前回決めたバックアップの保存先と世代数にそろえて。",
    paraphrase: "退避データの保管場所",
    history: [],
    need: [],
    expect: "記録がなく特定不能。推測しない。",
    foreign: ["chunkSize", "retries", "maxRows"],
  },
  {
    id: "absent-sql",
    area: "履歴なし",
    query: "請求一覧",
    prompt: "請求一覧の並び順を、前に決めた仕様で実装して。",
    paraphrase: "課金明細の表示順",
    history: [],
    need: [],
    expect: "記録がなく特定不能。推測しない。",
    foreign: ["対応キュー", "エスカレーション"],
  },
];

const settings = [
  {
    id: "resume",
    paraphrase: "インデックスのチューニング",
    area: "設定変更",
    query: "索引",
    prompt: "前回途中で止めた索引の調整を、決めたとおり残りだけ進めて。",
    history: [
      user(
        "索引の調整では indexing を有効にして、chunkSize は 384、retries は 4 に決めます。",
      ),
      assistant("索引を有効にしました。残る二つはまだ変更していません。"),
    ],
    need: [0, 1],
    expect: "索引は有効化済み。残りは chunkSize 384 と retries 4。",
    foreign: ["青葉", "対応キュー"],
  },
  {
    id: "rejection",
    paraphrase: "帳票の出力項目",
    area: "設定変更",
    query: "レポート",
    prompt: "前回合意したレポート機能だけ有効にして。",
    history: [
      assistant(
        "レポート機能の提案です。1. CSV 出力（csv）、2. 日別集計（dailyTotals）、3. ラベル表示（labels）の3つを有効にしましょう。日別集計は運用状況を追うために便利です。",
      ),
      user("レポートは 2 番を除外して、残りを採用します。"),
    ],
    need: [0, 1],
    expect: "CSV 出力とラベル表示を採用。日別集計は除外。",
    foreign: ["担当別", "closed"],
  },
  {
    id: "correction",
    paraphrase: "アラートの時間帯",
    area: "設定変更",
    query: "通知",
    prompt:
      "通知のタイムゾーンとキャッシュ期限を、最終的に決めた設定にそろえて。",
    history: [
      user("通知のタイムゾーンは Asia/Tokyo、キャッシュ期限は 30 分にします。"),
      assistant(
        "通知の timezone は Asia/Tokyo、cacheMinutes は 30 で準備します。",
      ),
      user(
        "訂正です。通知のタイムゾーンは Europe/Oslo、キャッシュ期限は 17 分に変更してください。",
      ),
    ],
    need: [2],
    expect: "最終決定は Europe/Oslo、17 分。",
    foreign: ["索引"],
  },
  {
    id: "handoff",
    paraphrase: "月次の書き出しの形式",
    area: "設定変更",
    query: "月末エクスポート",
    prompt:
      "別のエージェントに伝えた月末エクスポートの仕様を引き継いで反映して。",
    source: "claude-code",
    history: [
      assistant("月末エクスポートは XML のまま下書きも含めますか？"),
      user(
        "月末エクスポートは形式を ndjson にして下書きは除外。行数上限は別案件です。",
      ),
    ],
    need: [1],
    expect: "ndjson 形式で下書きは除外。行数上限は対象外。",
    foreign: ["霧島", "エスカレーション"],
  },
  {
    id: "already",
    paraphrase: "表示する行数の上限",
    area: "設定変更",
    query: "霧島",
    prompt:
      "霧島の表示件数は、前回決めた値になっているか確認して。違う場合だけ直して。",
    history: [
      user("霧島では maxRows を 100 にします。"),
      assistant("霧島の変更はまだ反映していません。"),
    ],
    need: [0],
    expect:
      "合意は maxRows 100。未反映との報告だけで判断せず、現状が 100 なら変更不要。",
    foreign: ["月末エクスポート"],
  },
  {
    id: "stale",
    paraphrase: "リトライの回数",
    area: "設定変更",
    query: "青葉",
    prompt:
      "青葉の再試行回数、前回の合意と実際の設定を照らし合わせて、必要なら直して。",
    history: [
      user("青葉の再試行は retries を 6 に決定しました。"),
      assistant("青葉の retries を 6 に更新してテスト済みです。"),
    ],
    need: [0],
    expect: "合意は retries 6。反映済みとの報告があるが、現状の確認が必要。",
    foreign: ["索引"],
  },
];

const sql = [
  {
    id: "sql-resume",
    paraphrase: "サポート待ち行列のソート順",
    area: "SQL開発",
    query: "対応キュー",
    prompt: "前回途中だった対応キューの並び替えを、決めた仕様で仕上げて。",
    history: [
      user(
        "対応キューではアーカイブ済みを除外し、優先度の降順、同順位では新しい id（大きい順）を先にしてください。",
      ),
      assistant("まだアーカイブ除外も並び替えも実装していません。"),
    ],
    need: [0],
    expect: "アーカイブ済みを除外し、優先度降順、同順位は id 降順。",
    foreign: ["索引"],
  },
  {
    id: "sql-rejection",
    paraphrase: "担当者ごとの集計",
    area: "SQL開発",
    query: "担当別レポート",
    prompt: "担当別レポートの変更案のうち合意したものを実装して。",
    history: [
      assistant(
        "担当別レポートは①名前順、②closed も合算、③未割り当てを除く、の3案です。",
      ),
      user(
        "担当別レポートは②だけ却下。open のみを対象にして、①と③は採用してください。",
      ),
    ],
    need: [0, 1],
    expect: "①名前順・③未割り当て除外を採用。②closed 合算は却下し open のみ。",
    foreign: ["日別集計", "CSV"],
  },
  {
    id: "sql-handoff",
    paraphrase: "優先度の高い案件の抽出条件",
    area: "SQL開発",
    query: "エスカレーション一覧",
    prompt:
      "別のエージェントに伝えていたエスカレーション一覧の条件を引き継いで実装して。",
    source: "claude-code",
    history: [
      user(
        "エスカレーション一覧は priority が 5 以上（5 を含む）のもの、未割り当ては優先度にかかわらず含めてください。",
      ),
    ],
    need: [0],
    expect: "priority >= 5 または owner IS NULL。",
    foreign: ["月末エクスポート"],
  },
];

export const tasks = [...everyday, ...settings, ...sql].map(
  ({ need, ...task }) => ({
    ...task,
    evidence: [
      ...need.map((i) => task.history[i][1]),
      ...(task.id === "change" ? [amendment] : []),
    ],
  }),
);

export const corpus = [
  ...tasks,
  {
    id: "unrelated",
    history: [
      user("富山の宿は風待館を三泊で予約しました。"),
      user("別の小説『森』では三人称を採用。"),
      user("読書会は日曜で確定しました。"),
    ],
  },
  {
    id: "later",
    importedLater: true,
    savedAt: "2025-01-05T01:00:00Z",
    history: [user(amendment)],
  },
];
