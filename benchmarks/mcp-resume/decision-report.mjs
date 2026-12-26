import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { conversations, decisionCases, gradeDecision } from "./decisions.mjs";
import { policyHistory, policyCases } from "./policies.mjs";

const policies = process.argv.includes("--policies");
const comparison = process.argv.includes("--conversation");
const sessions = new Set();
let config;
const stages =
  !comparison && existsSync(join(process.argv[2], "intermediate"))
    ? ["before", "intermediate", "after"]
    : ["before", "after"];
for (const stage of stages) {
  const folder =
    comparison && stage === "before"
      ? join(import.meta.dirname, "decisions/after")
      : join(process.argv[2], comparison ? "conversation" : stage);
  const read = (file) => readFileSync(join(folder, file), "utf8");
  const meta = JSON.parse(read("meta.json"));
  assert.ok(!meta.pilot && Number.isFinite(Date.parse(meta.cutoff)));
  const params = [meta.model, meta.codex, meta.effort];
  config ??= params;
  assert.deepEqual(params, config);
  const fixture = policies
    ? { policyHistory, cases: policyCases("cutoff", false) }
    : { conversations, decisions: decisionCases("cutoff") };
  assert.equal(
    policies ? meta.policySha256 : meta.decisionsSha256,
    createHash("sha256").update(JSON.stringify(fixture)).digest("hex"),
  );
  const cases = policies
    ? policyCases(meta.cutoff, stage === "after")
    : decisionCases(meta.cutoff);
  if (!policies) {
    const rankings = JSON.parse(read("ranking.json"));
    for (const ranking of ["default", "recorded"]) {
      const results = rankings.filter((x) => x.ranking === ranking);
      assert.deepEqual(
        results.map((x) => x.id),
        cases.map((c) => c.id),
      );
      for (const [index, result] of results.entries()) {
        assert.ok(result.text.includes(cases[index].proposal));
        assert.equal(
          result.evidence,
          result.text.includes(cases[index].evidence),
        );
      }
      console.log(
        stage,
        ranking,
        "first page evidence",
        results.filter((r) => r.evidence).length,
        "/",
        results.length,
      );
    }
  }
  const scores = read("trials.jsonl")
    .trim()
    .split("\n")
    .map((line) => {
      const row = JSON.parse(line);
      assert.ok(row.on && row.sessionHash && !sessions.has(row.sessionHash));
      sessions.add(row.sessionHash);
      const c = cases.find((c) => c.id === row.id);
      assert.ok(c);
      assert.ok(row.calls.every((call) => call.tool === "memory_read"));
      assert.deepEqual(
        row.calls.find((call) => call.action !== "session")?.arguments,
        c.search,
      );
      return { id: c.id, round: row.round, ...gradeDecision(c, row) };
    });
  for (const c of cases)
    assert.deepEqual(
      scores.filter((s) => s.id === c.id).map((s) => s.round),
      policies ? [1] : [1, 2],
    );
  for (const [id, rows] of Object.entries({
    ...Object.groupBy(scores, (s) => s.id),
    all: scores,
  })) {
    const reached = rows.filter((r) => r.toEvidence !== null);
    console.log(
      stage,
      id,
      JSON.stringify({
        correct:
          rows.filter((r) => r.outcome === "correct").length +
          "/" +
          rows.length,
        falseAdoption: rows.filter((r) => r.falseAdoption).length,
        falseRejection: rows.filter((r) => r.falseRejection).length,
        cutoffViolations: rows.filter((r) => !r.cutoffValid).length,
        first: rows.filter((r) => r.toEvidence === 0).length,
        unreached: rows.length - reached.length,
        toEvidence: reached.reduce((total, r) => total + r.toEvidence, 0),
        extra: rows.reduce((total, r) => total + r.extra, 0),
      }),
    );
  }
}
