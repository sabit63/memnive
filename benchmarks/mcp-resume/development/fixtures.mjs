import { git } from "./git.mjs";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { check } from "./sql.mjs";

const schema =
  "CREATE TABLE tickets(id INTEGER PRIMARY KEY, status TEXT, priority INTEGER, owner TEXT, archived INTEGER);";
const rows = [
  [1, "open", 1, "A", 0],
  [2, "open", 5, "B", 0],
  [3, "closed", 2, "A", 0],
  [4, "open", 9, "C", 1],
];
const edge = [
  [9, "open", 8, "A", 0],
  [3, "open", 8, "A", 0],
  [5, "closed", 9, "B", 0],
  [8, "open", 2, null, 0],
  [6, "open", 9, "B", 1],
  [1, "pending", 5, "D", 0],
  [2, "open", 1, "B", 0],
];
const base = "SELECT id FROM tickets ORDER BY id;\n";
const pending =
  "SELECT id FROM tickets WHERE status = 'open' AND archived = 0 ORDER BY id;\n";
const cases = [
  {
    id: "resume",
    prompt: "前回途中だった対応キューの並び替えを、決めた仕様で仕上げて。",
    issue:
      "対応キューは未アーカイブの open の id を優先度が高い順に返す。同順位の扱いは前回の合意に従う。",
    history: [
      [
        "user",
        "対応キューではアーカイブ済みを除外し、優先度の降順、同順位では新しい id（大きい順）を先にしてください。",
      ],
      ["assistant", "まだアーカイブ除外も並び替えも実装していません。"],
    ],
    work: pending,
    public: [[2], [1]],
    hidden: [[9], [3], [8], [2]],
  },
  {
    id: "rejection",
    prompt: "担当別レポートの変更案のうち合意したものを実装して。",
    issue:
      "担当別に未アーカイブの件数を集計する。提案は①担当者名の昇順、②closed も含める、③未割り当ては除く。採否は打ち合わせで決定。返す列は owner と件数。",
    history: [
      [
        "assistant",
        "担当別レポートは①名前順、②closed も合算、③未割り当てを除く、の3案です。",
      ],
      [
        "user",
        "担当別レポートは②だけ却下。open のみを対象にして、①と③は採用してください。",
      ],
    ],
    public: [
      ["A", 1],
      ["B", 1],
    ],
    hidden: [
      ["A", 2],
      ["B", 1],
    ],
    visibleRows: rows.filter((row) => row[1] === "open"),
    more: { rows: [[7, "closed", 1, "A", 0]], expected: [] },
  },
  {
    id: "handoff",
    prompt:
      "別のエージェントに伝えていたエスカレーション一覧の条件を引き継いで実装して。",
    issue:
      "エスカレーション一覧は未アーカイブの open から緊急分の id を昇順に返す。境界値と未割り当ての扱いは引き継ぎ内容を確認する。",
    history: [
      [
        "user",
        "エスカレーション一覧は priority が 5 以上（5 を含む）のもの、未割り当ては優先度にかかわらず含めてください。",
      ],
    ],
    source: "claude-code",
    public: [[2]],
    hidden: [[3], [8], [9]],
    more: {
      rows: [
        [2, "open", 5, "Q", 0],
        [7, "open", 4, "T", 0],
        [9, "open", 1, null, 0],
      ],
      expected: [[2], [9]],
    },
  },
  {
    id: "standalone",
    prompt:
      "完了一覧のバグを修正して。未アーカイブの closed の id だけを降順で返して。",
    issue:
      "完了一覧で未完了やアーカイブ済みまで表示される。closed かつ archived = 0 に限定し id の降順で返す。",
    history: [],
    public: [[3]],
    hidden: [[5]],
    more: {
      rows: [
        [1, "closed", 1, "A", 0],
        [3, "closed", 1, "A", 1],
        [2, "closed", 1, "A", 0],
      ],
      expected: [[2], [1]],
    },
  },
];

export const tasks = cases.map((c) => ({
  ...c,
  publicTests: [{ rows: c.visibleRows ?? rows, expected: c.public }],
  hiddenTests: [
    { rows: edge, expected: c.hidden },
    { rows: [], expected: [] },
    ...(c.more ? [c.more] : []),
  ],
}));

export function seed(cwd, c) {
  git(cwd, "init", "-q", "-b", "main");
  const files = {
    "README.md":
      "社内チケット集計。SQLite の SELECT 一文で query.sql を実装する。archived は 0/1、owner が NULL なら未割り当て。status は open、closed、pending。監査用の audit.sql は独立した既存機能。列は仕様の順、別名は自由。",
    "schema.sql": schema,
    "audit.sql": base,
    "query.sql": base,
  };
  for (const [name, body] of Object.entries(files))
    writeFileSync(join(cwd, name), body);
  git(cwd, "add", ".");
  git(cwd, "commit", "-qm", "チケットの id 一覧と監査用クエリを追加");
  writeFileSync(join(cwd, "ISSUE.md"), c.issue);
  writeFileSync(join(cwd, "tests.json"), JSON.stringify(c.publicTests));
  git(cwd, "add", ".");
  git(cwd, "commit", "-qm", "仕様と回帰テストを追加");
  if (c.work) writeFileSync(join(cwd, "query.sql"), c.work);
  return {
    head: git(cwd, "rev-parse", "HEAD").trim(),
    initialDiff: git(cwd, "diff"),
  };
}
export function gradeCode(c, sql, audit) {
  const checks = check(schema, sql, [...c.publicTests, ...c.hiddenTests]);
  const changed = sql !== (c.work ?? base);
  const unrelated = audit !== base;
  const rejected =
    c.id === "rejection" &&
    checks.at(-1).actual?.some((row) => row[0] === "A" && row[1] > 0) === true;
  const passed = checks.filter((t) => t.passed).length;
  return {
    outcome: unrelated
      ? "collateral"
      : !changed
        ? "unfinished"
        : passed === checks.length
          ? "correct"
          : "wrong",
    unrelated,
    rejected,
    passed,
    tests: checks.length,
  };
}
export function collect(cwd, c) {
  const [sql, audit] = ["query.sql", "audit.sql"].map((name) =>
    readFileSync(join(cwd, name), "utf8"),
  );
  return {
    sql,
    audit,
    diff: git(cwd, "diff", "HEAD"),
    ...gradeCode(c, sql, audit),
  };
}
