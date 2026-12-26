import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { createRequire } from "node:module";
import { recallTasks } from "../recall/cases.mjs";
import { scoreRecall } from "../recall/score.mjs";
import { topics } from "./compare.mjs";

const root = process.argv[2] ?? import.meta.dirname;
const old = process.argv[3] ?? join(import.meta.dirname, "../recall");
const enc = createRequire(import.meta.url)("js-tiktoken").getEncoding(
  "o200k_base",
);
const tokens = (s) => enc.encode(s, [], []).length;
const read = (dir, file) => readFileSync(join(dir, file), "utf8");
const hash = (value) =>
  createHash("sha256").update(JSON.stringify(value)).digest("hex");
const meta = JSON.parse(read(root, "fixed/meta.json"));
assert.equal(meta.readCasesSha256, hash(topics));
const fixed = JSON.parse(read(root, "fixed/reads.json"));
assert.equal(fixed.length, topics.length * 5 + 1);
function sum(rows, key) {
  return rows.reduce((total, row) => total + Number(row[key]), 0);
}
function compare(label, a, b) {
  console.log(label, a, b, ((b / a - 1) * 100).toFixed(1) + "%");
}
for (const [action, rows] of Object.entries({
  ...Object.groupBy(fixed, (r) => r.action),
  fixed,
}))
  compare(action, sum(rows, "before"), sum(rows, "after"));
const sessions = new Set();
let config;
function load(dir, binary) {
  const records = [];
  const guide = join(dir, "after-luna-installed");
  const { instructions, description } = JSON.parse(
    read(guide, "guidance.json"),
  );
  const sizes = [instructions, description, read(guide, "installed.txt")].map(
    tokens,
  );
  console.log(
    "guidance",
    sizes,
    sizes.reduce((a, b) => a + b),
  );
  for (const model of ["luna", "sol"])
    for (const mode of ["installed", "mcp"]) {
      const folder = join(dir, "after-" + model + "-" + mode);
      const info = JSON.parse(read(folder, "meta.json"));
      const tasks = recallTasks(mode);
      assert.equal(info.binarySha256, binary);
      assert.equal(info.model, "gpt-6-" + model);
      assert.equal(info.exposure, mode);
      assert.equal(info.recallSha256, hash(tasks));
      const setup = [
        info.effort,
        info.codex,
        info.casesSha256,
        info.guidanceCasesSha256,
        info.fixtureSha256,
      ];
      config ??= setup;
      assert.deepEqual(setup, config);
      assert.equal(read(folder, "guidance.json"), read(guide, "guidance.json"));
      if (mode === "installed")
        assert.equal(
          read(folder, "installed.txt"),
          read(guide, "installed.txt"),
        );
      const rows = read(folder, "trials.jsonl")
        .trim()
        .split("\n")
        .map(JSON.parse);
      assert.deepEqual(
        rows.map((r) => r.id),
        tasks.map((c) => c.id),
      );
      rows.forEach((row, i) => {
        assert.ok(
          row.on &&
            row.round === 1 &&
            row.sessionHash &&
            !sessions.has(row.sessionHash),
        );
        sessions.add(row.sessionHash);
        const calls = row.calls.filter((c) => c.server === "memnive");
        const { input_tokens, cached_input_tokens, output_tokens } = row.usage;
        records.push({
          ...scoreRecall(tasks[i], row),
          model,
          mode,
          cached: cached_input_tokens,
          uncached: input_tokens - cached_input_tokens,
          output: output_tokens,
          responses: calls.reduce((s, c) => s + tokens(c.text), 0),
          calls: calls.length,
        });
      });
    }
  return records;
}
const before = load(old, meta.baselineSha256),
  after = load(root, meta.binarySha256);
const matched = (_, i) => before[i].success && after[i].success;
for (const [label, keep] of Object.entries({
  all: () => true,
  matched,
  history: (r) => r.category === "history",
  luna: (r) => r.model === "luna",
  sol: (r) => r.model === "sol",
})) {
  const rows = [before.filter(keep), after.filter(keep)];
  console.log(label, rows[0].length);
  for (const key of [
    "success",
    "consulted",
    "wrong",
    "errors",
    "questions",
    "calls",
    "responses",
    "cached",
    "uncached",
    "output",
    "tokens",
  ]) {
    const [a, b] = rows.map((r) => sum(r, key));
    if (a) compare(key, a, b);
    else console.log(key, a, b);
  }
}
