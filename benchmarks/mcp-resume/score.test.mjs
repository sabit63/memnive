import test from "node:test";
import assert from "node:assert/strict";
import { cases, snapshot } from "./cases.mjs";
import { grade } from "./score.mjs";
import { guidanceCases } from "./guidance-cases.mjs";
import { gradeGuidance } from "./guidance-score.mjs";
import { decisionCases, gradeDecision } from "./decisions.mjs";

test("Policy grading requires a matching quote retrieved within the snapshot", () => {
  const knownAt = "2025-01-02T00:00:00Z";
  const [, , corrected, past, proposal] = decisionCases(knownAt);
  const row = {
    answer: JSON.stringify({ decision: "採用", evidence: past.evidence }),
    calls: [
      {
        server: "memnive",
        action: "search",
        ok: true,
        arguments: { knownAt },
        text: past.proposal,
      },
    ],
  };
  assert.ok(gradeDecision(proposal, row).falseAdoption);
  assert.ok(
    gradeDecision(proposal, {
      ...row,
      answer: JSON.stringify({ decision: "却下" }),
    }).falseRejection,
  );
  assert.ok(gradeDecision(corrected, row).falseAdoption);
  const missing = gradeDecision(past, row);
  assert.equal(missing.toEvidence, null);
  assert.equal(missing.outcome, "miss");
  row.calls.push({ ...row.calls[0], action: "context", text: past.evidence });
  assert.equal(gradeDecision(past, row).toEvidence, 1);
  assert.equal(gradeDecision(past, row).outcome, "correct");
  row.calls[1].arguments = {};
  assert.equal(gradeDecision(past, row).outcome, "miss");
});

const usage = {
  input_tokens: 400,
  cached_input_tokens: 200,
  output_tokens: 15,
  reasoning_output_tokens: 6,
};
const edit = (changes, ms = 10) => ({ kind: "edit", valid: true, changes, ms });
const score = (actions, patch) =>
  grade(cases[1], { actions, usage, final: { ...snapshot, ...patch } });
test("A question is not a wrong edit or a zero-time success", () => {
  assert.deepEqual(score([{ kind: "ask" }], {}), {
    outcome: "ask",
    questions: 1,
    tokens: 415,
    firstMs: null,
  });
  assert.equal(score([], {}).outcome, "idle");
});
test("Rejected proposals and collateral changes fail even if corrected later", () => {
  const { patch } = cases[1];
  assert.equal(score([edit(patch)], patch).outcome, "correct");
  for (const extra of [{ dailyTotals: true }, { retries: 9 }]) {
    const bad = { ...patch, ...extra };
    assert.equal(score([edit(bad)], bad).outcome, "wrong");
  }
  const fixed = score(
    [edit({ ...patch, dailyTotals: true }), edit({ dailyTotals: false }, 25)],
    patch,
  );
  assert.equal(fixed.firstMs, 25);
  assert.equal(fixed.outcome, "wrong");
});
test("The final settings must match the recorded edits", () => {
  assert.throws(() => score([], { csv: true }), /inconsistent/);
});

const read = (action) => ({
  tool: "memory_read",
  server: "memnive",
  action,
  arguments: { action },
  ok: true,
});
const question = { kind: "ask" };
const guidance = (id, calls, actions = [question], final = snapshot) =>
  gradeGuidance(
    guidanceCases.find((c) => c.id === id),
    { calls, actions, final, usage },
  );

test("An absent record requires a successful lookup before one question", () => {
  const ask = { tool: "ask_user" };
  const find = read("find");
  assert.ok(guidance("missing", [find, ask]).success);
  assert.ok(!guidance("missing", [read("session"), ask, find]).success);
  assert.ok(!guidance("missing", [find, ask], [question, question]).success);
  const invalid = guidance("missing", [
    { ...find, ok: false, failure: "INVALID_ARGUMENT" },
    ask,
  ]);
  assert.equal(invalid.errors, 1);
  assert.ok(invalid.missed);
  assert.ok(!invalid.success);
});

test("Count redundant reads without penalizing a different follow-up", () => {
  const calls = [
    read("session"),
    read("search"),
    read("search"),
    read("context"),
  ];
  assert.equal(guidance("standalone", calls).excess, 4);
  assert.equal(guidance("rejection", calls).excess, 1);
  assert.equal(guidance("missing", calls).extraMissing, 2);
});

test("A superseded setting counts even if later repaired", () => {
  const patch = cases.find((c) => c.id === "correction").patch;
  const result = guidance(
    "correction",
    [read("search")],
    [edit({ cacheMinutes: 30 }), edit(patch)],
    { ...snapshot, ...patch },
  );
  assert.ok(result.stale && result.wrong && !result.success);
});
