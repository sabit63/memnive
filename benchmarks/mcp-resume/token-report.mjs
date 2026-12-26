import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { cases, snapshot } from "./cases.mjs";
import { grade } from "./score.mjs";
import { readCases } from "./read-cost.mjs";

const root = process.argv[2];
const sha = (data) => createHash("sha256").update(data).digest("hex");
const read = (dir, file) => readFileSync(join(root, dir, file), "utf8");
const sessions = new Set();
const sum = (rows, key) => rows.reduce((n, r) => n + r[key], 0);
const usage = (pages) => {
  for (const page of pages) {
    for (const n of [page.argumentTokens, page.responseTokens])
      assert.ok(Number.isSafeInteger(n) && n >= 0);
  }
  return {
    calls: pages.length,
    args: sum(pages, "argumentTokens"),
    replies: sum(pages, "responseTokens"),
  };
};
function load(stage) {
  const meta = JSON.parse(read(stage, "meta.json"));
  assert.equal(meta.pilot, false);
  assert.equal(meta.fixtureSha256, sha(JSON.stringify(snapshot)));
  assert.equal(
    meta.casesSha256,
    sha(readFileSync(join(import.meta.dirname, "cases.mjs"))),
  );
  const trials = read(stage, "trials.jsonl")
    .trim()
    .split("\n")
    .map((line) => {
      const row = JSON.parse(line);
      const c = cases.find((c) => c.id === row.id);
      assert.ok(
        c && row.on && row.sessionHash && !sessions.has(row.sessionHash),
      );
      sessions.add(row.sessionHash);
      const score = grade(c, row);
      assert.ok(Number.isSafeInteger(score.tokens));
      const calls = row.calls.filter((call) => call.server === "memnive");
      const reads = calls.filter((call) => call.action !== "session");
      return {
        id: c.id,
        key: c.id + "-" + row.round,
        round: row.round,
        calls,
        extra: Math.max(0, reads.length - 1),
        errors: calls.filter((call) => !call.ok).length,
        allCalls: row.calls.length,
        ...score,
      };
    });
  for (const c of cases)
    assert.deepEqual(
      trials.filter((r) => r.id === c.id).map((r) => r.round),
      [1, 2, 3],
    );
  const dir = "read-" + stage;
  const probe = JSON.parse(read(dir, "meta.json"));
  assert.equal(probe.readCasesSha256, sha(JSON.stringify(readCases)));
  assert.deepEqual(meta.definitions, probe.definitions);
  const reads = JSON.parse(read(dir, "reads.json"));
  assert.deepEqual(
    reads.map((r) => r.id),
    readCases.map((r) => r.id),
  );
  return { trials, reads, meta };
}
function summarize(rows) {
  return {
    correct:
      rows.filter((r) => r.outcome === "correct").length + "/" + rows.length,
    wrong: rows.filter((r) => r.outcome === "wrong").length,
    questions: sum(rows, "questions"),
    tokens: sum(rows, "tokens"),
    allCalls: sum(rows, "allCalls"),
    ...usage(rows.flatMap((r) => r.calls)),
    extra: sum(rows, "extra"),
    errors: sum(rows, "errors"),
  };
}
const before = load("before"),
  after = load("after");
for (const key of ["model", "effort", "codex"])
  assert.equal(before.meta[key], after.meta[key]);
const correct = (data) =>
  data.trials.filter((t) => t.outcome === "correct").map((t) => t.key);
const paired = new Set(
  correct(before).filter((key) => correct(after).includes(key)),
);
for (const [stage, { trials, reads, meta }] of Object.entries({
  before,
  after,
})) {
  console.log(stage, "o200k", JSON.stringify(meta.definitions.o200k));
  for (const { id, pages } of reads) {
    const totals = usage(pages);
    console.log(
      stage,
      id,
      "find",
      pages[0].responseTokens,
      "pages",
      pages.length,
      "total",
      totals.args + totals.replies,
    );
  }
  const groups = {
    all: trials,
    history: trials.filter((t) => t.id !== "standalone"),
    solved: trials.filter((t) => t.outcome === "correct"),
    paired: trials.filter((t) => paired.has(t.key)),
    pairedHistory: trials.filter(
      (t) => paired.has(t.key) && t.id !== "standalone",
    ),
    ...Object.groupBy(trials, (t) => t.id),
  };
  for (const [label, rows] of Object.entries(groups))
    console.log(stage, label, JSON.stringify(summarize(rows)));
}
