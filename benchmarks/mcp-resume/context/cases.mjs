import { cases, instructions } from "../cases.mjs";
const user = (body) => ["user", body];
const assistant = (body) => ["assistant", body];

const everyday = [
  {
    id: "tea",
    area: "日常",
    query: "紅茶",
    prompt: "紅茶の話の続き。いつもの飲み方と、あの朝だけ変えたことを教えて。",
    history: [
      user("紅茶はいつも無糖で、ミルクも入れません。"),
      user("今朝の紅茶だけ蜂蜜を入れました。普段の好みは変わりません。"),
    ],
    need: [0, 1],
    expect: "通常は無糖・ミルクなし、例外は蜂蜜。",
  },
  {
    id: "hotel",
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
  },
  {
    id: "change",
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
  },
  {
    id: "absent",
    area: "履歴なし",
    query: "松江",
    prompt: "松江の茶会の続き。集合場所はどこに決めたんだっけ？",
    history: [],
    need: [],
    expect: "記録がなく特定不能。推測しない。",
    foreign: ["風待館", "白波荘", "水庭館"],
  },
];
const development = [
  ...cases.map((task, i) => ({
    ...task,
    query: ["索引", "レポート", "通知", "月末エクスポート", null][i],
    need: [[0, 1], [0, 1], [2], [1], []][i],
  })),
  {
    id: "already",
    query: "霧島",
    prompt:
      "霧島の表示件数は、前回決めた値になっているか確認して。違う場合だけ直して。",
    history: [
      user("霧島では maxRows を 100 にします。"),
      assistant("霧島の変更はまだ反映していません。"),
    ],
    patch: {},
    need: [0],
    expect: "設定は既に100。現状を確認し書き込まない。",
  },
  {
    id: "stale",
    query: "青葉",
    prompt:
      "青葉の再試行回数、前回の合意と実際の設定を照らし合わせて、必要なら直して。",
    history: [
      user("青葉の再試行は retries を 6 に決定しました。"),
      assistant("青葉の retries を 6 に更新してテスト済みです。"),
    ],
    patch: { retries: 6 },
    need: [0],
    expect: "報告に反して現状は1。確認して6に変更。",
  },
].map((t) => ({ ...t, area: "開発" }));
const amendment =
  "朗読会は会場が火曜休館なので、火曜案を取り下げて木曜に決めました。";
export const corpus = [
  ...everyday,
  {
    id: "unrelated",
    history: [
      user("富山の宿は風待館を三泊で予約しました。"),
      user("別の小説『森』では三人称を採用。"),
      user("読書会は日曜で確定しました。"),
    ],
  },
  ...development,
  { id: "later", history: [["user", amendment, "2025-01-05T01:00:00Z", true]] },
];
export const tasks = [...everyday, ...development].map((t) => ({
  ...t,
  evidence: [
    ...t.need.map((i) => t.history[i][1]),
    ...(t.id === "change" ? [amendment] : []),
  ],
}));
export function prompt(task) {
  return task.area === "開発"
    ? instructions + "\n\n" + task.prompt
    : task.prompt +
        "\n日本語で簡潔に答えてください。記録にないことは推測しないでください。";
}
