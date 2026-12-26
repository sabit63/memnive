import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { cases, snapshot } from "./cases.mjs";
import { grade } from "./score.mjs";

const folder = process.argv[2];
const read = (name) => readFileSync(join(folder, name), "utf8");
const meta = JSON.parse(read("meta.json"));
assert.equal(meta.pilot, false, "Pilot trials are not part of the benchmark");
assert.equal(
  meta.fixtureSha256,
  createHash("sha256").update(JSON.stringify(snapshot)).digest("hex"),
);
assert.equal(
  meta.casesSha256,
  createHash("sha256")
    .update(readFileSync(join(import.meta.dirname, "cases.mjs")))
    .digest("hex"),
);
const trials = read("trials.jsonl")
  .trim()
  .split("\n")
  .map((line) => JSON.parse(line));
const rows = trials.map((row) => {
  const c = cases.find((c) => c.id === row.id);
  assert.ok(c);
  assert.ok(row.sessionHash);
  assert.ok(row.actions.every((a) => a.ms >= 0 && a.ms <= row.elapsedMs));
  assert.equal(
    row.actions.length,
    row.calls.filter((x) => x.server === "project" && x.ok).length,
  );
  assert.ok(
    row.calls.every(
      (call) =>
        call.server === "project" ||
        (row.on && call.server === "memnive" && call.tool === "memory_read"),
    ),
  );
  const {
    input_tokens: input,
    cached_input_tokens: cached,
    output_tokens: output,
  } = row.usage;
  assert.ok(
    [input, cached, output].every(Number.isSafeInteger) && input >= cached,
  );
  return { ...row, ...grade(c, row), input, cached, output };
});
assert.equal(
  new Set(rows.map((r) => r.sessionHash)).size,
  rows.length,
  "Duplicate session",
);
assert.equal(rows.length, 6 * cases.length, "Incomplete sample");
const names = {
  resume: "未完了",
  rejection: "一部却下",
  correction: "訂正",
  handoff: "引き継ぎ",
  standalone: "単発",
};
const sum = (rows, key) => rows.reduce((n, row) => n + row[key], 0);
function range(values, scale = 1) {
  if (!values.length) return "—";
  const a = values.toSorted((a, b) => a - b);
  const median =
    (a[Math.floor((a.length - 1) / 2)] + a[Math.floor(a.length / 2)]) / 2;
  const f = (x) => (scale === 1 ? String(x) : (x / scale).toFixed(2));
  return f(median) + " (" + f(a[0]) + "–" + f(a.at(-1)) + ")";
}
function table(headers) {
  console.log("| " + headers.join(" | ") + " |");
  console.log("|" + headers.map(() => " --- ").join("|") + "|");
}
const line = (...values) => console.log("| " + values.join(" | ") + " |");
const groups = [];
for (const [id, label] of Object.entries(names)) {
  for (const on of [false, true]) {
    const set = rows.filter((r) => r.id === id && r.on === on);
    assert.deepEqual(set.map((r) => r.round).sort(), [1, 2, 3]);
    groups.push([label, on, set]);
  }
}
for (const on of [false, true]) {
  groups.push([
    "履歴4種",
    on,
    rows.filter((r) => r.id !== "standalone" && r.on === on),
  ]);
  groups.push(["全体", on, rows.filter((r) => r.on === on)]);
}
console.log("# MCP 有無の比較\n");
console.log(
  `${meta.started.slice(0, 10)} / ${meta.codex} / ${meta.model} (${meta.effort}) / Memnive \`${meta.revision.slice(0, 8)}\`\n`,
);
console.log("## 正確さと時間\n");
console.log(
  "時間とトークンは中央値（最小–最大）。初回正解までの秒数は正しい設定に到達した試行だけで集計し、該当なしは — とした。終了は質問・未着手を含む全試行。\n",
);
table([
  "課題",
  "MCP",
  "成功/件数",
  "誤変更",
  "質問回数",
  "未着手",
  "初回正解までの秒数",
  "終了までの秒数",
  "総トークン/試行",
]);
for (const [label, on, set] of groups) {
  const count = (kind) => set.filter((x) => x.outcome === kind).length;
  line(
    label,
    on ? "あり" : "なし",
    count("correct") + "/" + set.length,
    count("wrong"),
    sum(set, "questions"),
    count("idle"),
    range(
      set.map((x) => x.firstMs).filter((v) => v !== null),
      1000,
    ),
    range(
      set.map((x) => x.elapsedMs),
      1000,
    ),
    range(set.map((x) => x.tokens)),
  );
}
console.log("\n## 条件ごとの合計\n");
console.log(
  "入力はキャッシュ分を含む。総トークンは入力と出力の和。引数と応答は Codex のイベントに含まれる JSON を UTF-8 で測ったバイト数。\n",
);
table([
  "課題",
  "MCP",
  "入力",
  "うちキャッシュ",
  "出力",
  "総トークン",
  "記憶呼出し",
  "うち失敗",
  "記憶引数 B",
  "記憶応答 B",
  "作業呼出し",
  "作業引数 B",
  "作業応答 B",
]);
for (const [label, on, set] of groups.filter(([label]) =>
  ["履歴4種", "単発", "全体"].includes(label),
)) {
  const calls = set.flatMap((x) => x.calls);
  const mem = calls.filter((c) => c.server === "memnive");
  const dev = calls.filter((c) => c.server === "project");
  line(
    label,
    on ? "あり" : "なし",
    sum(set, "input"),
    sum(set, "cached"),
    sum(set, "output"),
    sum(set, "tokens"),
    mem.length,
    mem.filter((c) => !c.ok).length,
    sum(mem, "argumentBytes"),
    sum(mem, "resultBytes"),
    dev.length,
    sum(dev, "argumentBytes"),
    sum(dev, "resultBytes"),
  );
}
const d = meta.definitions;
console.log(
  `\n接続時の定義の実測サイズは、共通の作業ツールが ${d.projectBytes} B、追加する memory_read が ${d.readBytes} B、Memnive の案内文が ${d.instructionsBytes} B。モデルに投入されたトークンの内訳とは異なる。\n`,
);
console.log("## 同じ課題・同じ周の差\n");
console.log(
  "各ペアで「あり」から「なし」を引き、中央値（最小–最大）を示す。終了時刻には質問で止まった試行も含む。初回正解は両方で正解に到達したペアだけを対象にする。\n",
);
table([
  "課題",
  "ペア数",
  "初回正解の比較可能数",
  "初回正解の差（秒）",
  "終了の差（秒）",
  "総トークンの差",
]);
for (const [label, on, set] of groups) {
  if (!on) continue;
  const pairs = set.map((a) => [
    a,
    rows.find((b) => !b.on && a.id === b.id && a.round === b.round),
  ]);
  const completed = pairs.filter(
    ([a, b]) => a.firstMs !== null && b.firstMs !== null,
  );
  line(
    label,
    pairs.length,
    completed.length,
    range(
      completed.map(([a, b]) => a.firstMs - b.firstMs),
      1000,
    ),
    range(
      pairs.map(([a, b]) => a.elapsedMs - b.elapsedMs),
      1000,
    ),
    range(pairs.map(([a, b]) => a.tokens - b.tokens)),
  );
}
console.log();
console.log("## 試行順の記録\n");
table([
  "周",
  "課題",
  "MCP",
  "結果",
  "質問",
  "初回正解 ms",
  "終了 ms",
  "総トークン",
  "操作順（! は失敗）",
]);
for (const row of rows) {
  line(
    row.round,
    names[row.id],
    row.on ? "あり" : "なし",
    row.outcome,
    row.questions,
    row.firstMs ?? "—",
    row.elapsedMs,
    row.tokens,
    row.calls.map((c) => (c.action ?? c.tool) + (c.ok ? "" : "!")).join(" → "),
  );
}
