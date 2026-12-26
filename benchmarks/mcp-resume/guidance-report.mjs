import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync, readdirSync } from "node:fs";
import { createRequire } from "node:module";
import { join } from "node:path";
import { snapshot } from "./cases.mjs";
import { guidanceCases } from "./guidance-cases.mjs";
import { reasonCase } from "./reason-case.mjs";
import { gradeGuidance } from "./guidance-score.mjs";

const root = process.argv[2];
const reason = process.argv.includes("--reason");
const cases = reason ? [reasonCase] : guidanceCases;
const dirs = readdirSync(root);
const models = dirs
  .filter((name) => name.startsWith("before-"))
  .map((name) => name.slice(7))
  .sort();
assert.ok(models.length >= 2);
assert.equal(
  dirs.filter((name) => name.startsWith("after-")).length,
  models.length,
);
const sessions = new Set();
const sha = (data) => createHash("sha256").update(data).digest("hex");
const sourceHash = (file) => sha(readFileSync(join(import.meta.dirname, file)));
const encoder = process.argv.includes("--tokens")
  ? createRequire(import.meta.url)("js-tiktoken").getEncoding("o200k_base")
  : null;
const sum = (rows, key) =>
  rows.reduce((total, row) => total + Number(row[key]), 0);
const rate = (rows, key = "success") => sum(rows, key) + "/" + rows.length;

function summarize(rows) {
  const history = rows.filter((row) => row.history);
  const single = rows.filter((row) => row.id === "standalone");
  const missing = rows.filter((row) => row.id === "missing");
  const route = (id, action) => {
    const group = rows.filter((row) => row.id === id);
    return (
      group.filter((row) => row.firstRead === action).length +
      "/" +
      group.length
    );
  };
  return {
    resumeSuccess: rate(history),
    singleSuccess: reason ? undefined : rate(single),
    missingSuccess: reason ? undefined : rate(missing),
    questionsOnHistory: sum(history, "questions"),
    missed: sum(rows, "missed"),
    errors: sum(rows, "errors"),
    excess: sum(rows, "excess"),
    singleCalls: sum(single, "calls"),
    extraMissing: sum(missing, "extraMissing"),
    stale: sum(rows, "stale"),
    wrong: sum(rows, "wrong"),
    recentOnResume: reason ? undefined : route("resume", "recent"),
    findOnIdentifier: reason ? undefined : route("identifier", "find"),
    searchOnReason: reason ? route("reason", "search") : undefined,
    inspected: rate(history, "inspected"),
    calls: sum(rows, "calls"),
    tokens: sum(rows, "tokens"),
  };
}

let config;
for (const stage of ["before", "after"]) {
  let version;
  const all = [];
  for (const model of models) {
    const read = (file) =>
      readFileSync(join(root, stage + "-" + model, file), "utf8");
    const meta = JSON.parse(read("meta.json"));
    assert.equal(meta.model, model);
    assert.equal(meta.pilot, false);
    assert.equal(meta.casesSha256, sourceHash("cases.mjs"));
    assert.equal(
      meta.guidanceCasesSha256,
      sourceHash(reason ? "reason-case.mjs" : "guidance-cases.mjs"),
    );
    assert.equal(meta.fixtureSha256, sha(JSON.stringify(snapshot)));
    const params = [meta.codex, meta.effort, meta.definitions.projectBytes];
    config ??= params;
    assert.deepEqual(params, config);
    const { instructions, description } = JSON.parse(read("guidance.json"));
    assert.equal(
      Buffer.byteLength(instructions),
      meta.definitions.instructionsBytes,
    );
    const actual = [meta.binarySha256, instructions, description];
    version ??= actual;
    assert.deepEqual(actual, version);
    const rows = read("trials.jsonl")
      .trim()
      .split("\n")
      .map((line) => {
        const trial = JSON.parse(line);
        const c = cases.find((c) => c.id === trial.id);
        assert.ok(
          c &&
            trial.on &&
            trial.sessionHash &&
            !sessions.has(trial.sessionHash),
        );
        sessions.add(trial.sessionHash);
        assert.ok(
          trial.calls.every(
            (call) =>
              call.server === "project" ||
              (call.server === "memnive" && call.tool === "memory_read"),
          ),
        );
        assert.equal(
          trial.actions.length,
          trial.calls.filter((call) => call.server === "project" && call.ok)
            .length,
        );
        const score = gradeGuidance(c, trial);
        if (reason)
          console.log(stage, model, trial.round, score.success, trial.answer);
        assert.ok(Number.isSafeInteger(score.tokens));
        return {
          id: c.id,
          round: trial.round,
          history: c.history.length > 0,
          ...score,
        };
      });
    for (const c of cases)
      assert.deepEqual(
        rows.filter((r) => r.id === c.id).map((r) => r.round),
        [1, 2],
      );
    all.push(...rows);
    console.log(stage, model, JSON.stringify(summarize(rows)));
  }
  console.log(stage, "total", JSON.stringify(summarize(all)));
  if (encoder) {
    const [, init, description] = version;
    const a = encoder.encode(init).length,
      b = encoder.encode(description).length;
    console.log(stage, "o200k_base", a, "+", b, "=", a + b);
  }
}
