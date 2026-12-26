import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { tasks, corpus, prompt } from "./cases.mjs";
import { cases as original } from "../cases.mjs";
import { hash, score } from "./score.mjs";

const args = process.argv.slice(2);
const dir = args.find((s) => !s.startsWith("--")) ?? import.meta.dirname;
const read = (folder, file) => readFileSync(join(dir, folder, file), "utf8");
const json = (folder, file) => JSON.parse(read(folder, file));
const median = (values) => {
  const a = values.filter((v) => v !== null).sort((a, b) => a - b);
  return a.length
    ? (a[Math.floor((a.length - 1) / 2)] + a[Math.floor(a.length / 2)]) / 2
    : null;
};
const sum = (rows, k) => rows.reduce((n, r) => n + Number(r[k]), 0);
const total = (rows, keys) =>
  Object.fromEntries(keys.map((key) => [key, sum(rows, key)]));
const sessions = new Set();
const checks = json("check", "checks.json");
const fixed = json("check", "meta.json");
const signature = hash({ corpus, tasks: tasks.map(prompt) });
assert.equal(fixed.topicsSha256, signature);
assert.ok(checks.pages > 1);
const groups = Object.groupBy(checks.samples, (s) => s.route);
assert.equal(Object.keys(groups).length, 8);
if (!args.includes("--review"))
  for (const [route, rows] of Object.entries(groups)) {
    const calls = rows.flatMap((r) => r.calls);
    assert.deepEqual(
      rows.map((s) => s.id),
      tasks.filter((t) => t.evidence.length).map((t) => t.id),
    );
    for (const r of rows) {
      const needed = new Set(tasks.find((t) => t.id === r.id).evidence.keys());
      let ms = null;
      for (const c of r.calls) {
        for (const index of c.found) assert.ok(needed.delete(index));
        if (!needed.size) ms ??= c.ms;
      }
      assert.equal(ms, r.firstMs);
      assert.ok(r.worker.length >= r.calls.length);
    }
    console.log(
      route,
      JSON.stringify({
        missing: rows.filter((r) => r.firstMs === null).map((r) => r.id),
        medianMs: median(rows.map((r) => r.firstMs)),
        calls: calls.length,
        worker: rows.flatMap((r) => r.worker).length,
        otherTopics: rows.filter((r) => r.unrelated > 0).length,
        ...total(calls, ["argumentTokens", "responseTokens"]),
      }),
    );
  }
const scores = [],
  forms = {};
const reviews = args.includes("--review") ? null : json(".", "reviews.json");
for (const variant of ["everyday", "development"])
  for (const model of ["luna", "sol"]) {
    const folder = model + "-" + variant;
    const meta = json(folder, "meta.json");
    for (const key of [
      "binarySha256",
      "topicsSha256",
      "codex",
      "effort",
      "fixtureSha256",
      "installedTokens",
    ])
      assert.equal(meta[key], fixed[key]);
    assert.equal(meta.variant, variant);
    assert.equal(meta.model, "gpt-6-" + model);
    assert.deepEqual(meta.definitions.o200k, fixed.definitions.o200k);
    assert.equal(read(folder, "installed.txt"), read("check", "installed.txt"));
    const rows = read(folder, "trials.jsonl")
      .trim()
      .split("\n")
      .map(JSON.parse);
    const cases = tasks.filter(
      (t) => (t.area === "開発") === (variant === "development"),
    );
    assert.deepEqual(
      rows.map((r) => r.id),
      cases.map((t) => t.id),
    );
    for (const [i, row] of rows.entries()) {
      assert.ok(
        row.on &&
          row.sessionHash &&
          !sessions.has(row.sessionHash) &&
          row.turns === 1,
      );
      sessions.add(row.sessionHash);
      assert.ok(
        row.calls.every(
          (c) =>
            Number.isFinite(c.ms) &&
            c.ms <= row.elapsedMs &&
            (c.server === "project" || c.tool === "memory_read"),
        ),
      );
      assert.equal(
        row.calls.filter((c) => c.server === "project" && c.ok).length,
        row.actions.length,
      );
      if (row.calls.some((c) => c.tool === "memory_read" && c.ok))
        assert.ok(row.worker.includes("system.hello"));
      const key = model + "/" + row.id;
      const digest = hash(row.answer);
      if (!reviews) {
        forms[key] = {
          digest,
          ok: null,
          offTopic: null,
          unneededQuestions: null,
        };
        console.error(key, row.answer);
        continue;
      }
      const review = reviews[key];
      assert.equal(review.digest, digest, key);
      assert.ok(
        typeof review.ok === "boolean" &&
          typeof review.offTopic === "boolean" &&
          Number.isInteger(review.unneededQuestions) &&
          review.unneededQuestions >= 0,
        key,
      );
      const s = score(cases[i], row, review);
      scores.push({ ...s, variant, model });
      if (
        args.includes("--details") ||
        !s.success ||
        (s.eligible && !s.reached)
      )
        console.log(key, JSON.stringify(s));
    }
  }
if (!reviews) console.log(JSON.stringify(forms, null, 2));
else {
  console.log(
    "definition",
    fixed.installedTokens,
    JSON.stringify(fixed.definitions.o200k),
  );
  for (const [name, rows] of Object.entries({
    ...Object.groupBy(scores, (r) => r.area),
    ...Object.groupBy(scores, (r) => r.model),
    everyday: scores.filter((r) => r.variant === "everyday"),
    original: scores.filter((r) => original.some((t) => r.id === t.id)),
    all: scores,
  })) {
    const metrics = total(rows, [
      "success",
      "eligible",
      "reached",
      "interpretationMiss",
      "offTopic",
      "unrelatedText",
      "questions",
      "asks",
      "duplicates",
      "wrong",
      "sessionFirst",
      "turns",
      "reads",
      "toolCalls",
      "worker",
      "ipcReads",
      "errors",
      "responses",
      "args",
      "cli",
      "cached",
    ]);
    const times = Object.fromEntries(
      ["evidence", "start", "edit", "elapsed"].map((k) => [
        k,
        median(rows.map((r) => r[k])),
      ]),
    );
    console.log(name, rows.length, JSON.stringify({ ...metrics, ...times }));
  }
}
