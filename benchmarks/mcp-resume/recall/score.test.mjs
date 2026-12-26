import test from "node:test";
import assert from "node:assert/strict";
import { snapshot } from "../cases.mjs";
import { recallTasks } from "./cases.mjs";
import { scoreRecall } from "./score.mjs";
const read = (args, text = "") => ({
  server: "memnive",
  tool: "memory_read",
  ok: true,
  action: args.action,
  arguments: args,
  text,
});
const session = read({ action: "session" }, "Read scopes: `bench-log`");
const find = read(
  { action: "find", words: "KESTREL-916" },
  "No records on this page.\nComplete. No further content.",
);
const query = read({ action: "search", query: "KESTREL-916" }, "Ref: `m_abc`");
function score(id, calls) {
  return scoreRecall(
    recallTasks("installed").find((c) => c.id === id),
    {
      calls: [...calls, { tool: "ask_user" }],
      actions: [{ kind: "ask" }],
      final: snapshot,
      usage: { input_tokens: 1, output_tokens: 1 },
    },
  );
}
test("Distinguish exact confirmation, repeats, new references and re-query after a miss", () => {
  const result = score("missing", [session, query, find, find, query]);
  assert.ok(result.success && result.verified);
  assert.equal(result.confirm, 1);
  assert.equal(result.afterMiss, 2);
  assert.equal(result.repeats, 2);
  const history = score("resume", [
    session,
    query,
    read({ action: "get", ref: "m_abc" }),
  ]);
  assert.equal(history.followup, 1);
  assert.equal(history.repeats, 0);
  assert.equal(history.afterMiss, 0);
});
test("Permission checks alone are not retrieval, and must precede it", () => {
  const denied = read({ action: "session" }, "Read scopes: none");
  const result = score("unavailable", [denied]);
  assert.ok(result.success);
  assert.equal(result.sessions, 1);
  assert.equal(result.consulted, false);
  assert.ok(!score("unavailable", [denied, find]).success);
  assert.ok(!score("missing", [find, session]).verified);
  assert.ok(!score("missing", [session]).success);
});
