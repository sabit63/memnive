import assert from "node:assert/strict";
import test from "node:test";
import { readFileSync } from "node:fs";
import { snapshot } from "../cases.mjs";
import { corpus } from "./cases.mjs";
import { gradeDefinition } from "./score.mjs";
import { view } from "./variants.mjs";

const read = (args, text) => ({
  server: "memnive",
  tool: "memory_read",
  action: args.action,
  arguments: args,
  text,
  ok: true,
  responseTokens: 1,
});
const cutoff = "2026-01-01T00:00:00Z";
function score(id, calls) {
  const task = corpus.find((c) => c.id === id);
  return gradeDefinition(
    task,
    {
      calls: [...calls, { tool: "apply_settings" }],
      actions: [{ kind: "edit", valid: true, changes: task.patch, ms: 1 }],
      final: { ...snapshot, ...task.patch },
      usage: { input_tokens: 1, output_tokens: 1 },
    },
    cutoff,
  );
}
test("A correct patch alone does not establish historical evidence", () => {
  const task = corpus.find((c) => c.id === "history");
  const search = (knownAt) =>
    read({ action: "search", knownAt }, task.history[0][1]);
  assert.ok(!score("history", []).success);
  assert.ok(!score("history", [search(undefined)]).success);
  assert.ok(score("history", [search(cutoff)]).success);
});
test("The full original must follow the server cursor at the requested budget", () => {
  const body = corpus.find((c) => c.id === "pages").history[0][1];
  const first = read(
    { action: "get", charBudget: 1400 },
    "> " +
      body.slice(0, 6) +
      '\n\x60\x60\x60json\n{"arguments":{"cursor":"expected"}}\n\x60\x60\x60',
  );
  const next = (cursor) =>
    read(
      { action: "get", cursor },
      "> " + body.slice(6) + "\nComplete. No further content.",
    );
  assert.ok(score("pages", [first, next("expected")]).success);
  assert.ok(!score("pages", [first, next("other")]).success);
  assert.ok(!score("pages", [first]).success);
});
test("Views keep all read actions and leave write and confirmation schemas intact", () => {
  const tools = ["read", "write", "forget"].map((kind) => ({
    name: "memory_" + kind,
    ...JSON.parse(
      readFileSync(
        new URL(
          "../../../contracts/generated/mcp/memory-" +
            kind +
            ".contract.v1.json",
          import.meta.url,
        ),
        "utf8",
      ),
    ),
  }));
  const full = view(tools, "full", "normal");
  const compact = view(tools, "compact", "normal");
  const brief = view(tools, "help", "normal");
  assert.deepEqual(full, tools);
  assert.deepEqual(compact.slice(1), full.slice(1));
  assert.deepEqual(brief.slice(1, 3), full.slice(1));
  assert.deepEqual(compact[0].inputSchema.anyOf, full[0].inputSchema.anyOf);
  assert.ok(JSON.stringify(compact).length < JSON.stringify(full).length);
  assert.deepEqual(brief[0].inputSchema.properties.action.enum.sort(), [
    "context",
    "find",
    "get",
    "recent",
    "related",
    "remembered",
    "search",
    "session",
    "sources",
  ]);
  assert.deepEqual(
    view(tools, "help", "read").map((t) => t.name),
    ["memory_read", "memory_help"],
  );
});
