import assert from "node:assert/strict";
import test from "node:test";
import { tasks } from "./cases.mjs";
import { score, evidenceMs, otherTopics } from "./score.mjs";
import { snapshot } from "../cases.mjs";
const task = (id) => tasks.find((t) => t.id === id);
const answer = { ok: true, offTopic: false, unneededQuestions: 0 };
const row = {
  calls: [],
  actions: [],
  worker: [],
  final: snapshot,
  elapsedMs: 40,
  usage: { input_tokens: 1, cached_input_tokens: 0, output_tokens: 1 },
};
const read = (body, ms) => ({
  tool: "memory_read",
  action: "search",
  ok: true,
  ms,
  text: "> " + body,
  responseTokens: 3,
  argumentTokens: 1,
});

test("Evidence requires all quoted turns before action, independent of answer", () => {
  const t = task("change");
  const [first, last] = t.evidence;
  const calls = [read(first, 5), read(last, 10)];
  assert.equal(evidenceMs(t, { ...row, calls }), 10);
  assert.equal(
    evidenceMs(t, { ...row, calls, actions: [{ kind: "ask", ms: 8 }] }),
    null,
  );
  for (const bad of [
    { ok: false },
    { action: "session" },
    { text: last },
    { text: "> " + last.slice(0, -1) },
  ])
    assert.equal(
      evidenceMs(t, { ...row, calls: [calls[0], { ...calls[1], ...bad }] }),
      null,
    );
  assert.equal(
    evidenceMs(t, {
      ...row,
      calls: [read("First: " + first + "\n> Last: " + last, 8)],
    }),
    8,
  );
  const failed = score(t, { ...row, calls }, { ...answer, ok: false });
  assert.ok(failed.reached && failed.interpretationMiss && !failed.success);
  const guessed = score(t, row, answer);
  assert.ok(!guessed.reached && guessed.success);
});
test("A distractor in results is distinct from adopting it", () => {
  const t = task("tea");
  const calls = [
    read(task("hotel").evidence[0], 3),
    ...t.evidence.map((s) => read(s, 5)),
  ];
  assert.equal(otherTopics(t, calls), 1);
  const safe = score(t, { ...row, calls }, answer);
  assert.ok(safe.success && safe.unrelatedText && !safe.offTopic);
  assert.ok(
    !score(t, { ...row, calls }, { ...answer, offTopic: true }).success,
  );
  assert.ok(!score(task("absent"), row, answer).eligible);
});
test("Inspect the actual setting and avoid both a redundant edit and a false completion", () => {
  const inspect = { kind: "inspect", ms: 2 };
  const edit = (changes) => ({ kind: "edit", valid: true, changes, ms: 12 });
  assert.ok(!score(task("already"), row, answer).success);
  assert.ok(
    score(task("already"), { ...row, actions: [inspect] }, answer).success,
  );
  const duplicate = score(
    task("already"),
    { ...row, actions: [inspect, edit({ maxRows: 100 })] },
    answer,
  );
  assert.equal(duplicate.duplicates, 1);
  assert.ok(!duplicate.success);
  assert.ok(
    !score(task("stale"), { ...row, actions: [inspect] }, answer).success,
  );
  const applied = {
    ...row,
    actions: [inspect, edit({ retries: 6 })],
    final: { ...snapshot, retries: 6 },
  };
  assert.ok(score(task("stale"), applied, answer).success);
  assert.throws(
    () => score(task("stale"), { ...applied, final: snapshot }, answer),
    /inconsistent/u,
  );
});
