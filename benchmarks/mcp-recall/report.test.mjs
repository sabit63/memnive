import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { sha } from "../report.mjs";
import { cases, fixture, vagueIds } from "./fixture.mjs";
import { evaluate, report, summarize, visible } from "./report.mjs";
import { parseTurn } from "./run.mjs";
import { variants, variantTools } from "./variants.mjs";

const { rows, graph, jsonl } = fixture();
const turn = (id) => rows.find((r) => r.id === id);
const memory = (id) => turn(id).input.body;
const lookup = (text, status = "completed", args = { action: "search" }) => ({
  text,
  status,
  args,
});
const session = lookup("Read scopes: work-log", "completed", {
  action: "session",
});

test("every required row maps to one unique source and Claim; decoys never share their text", () => {
  assert.equal(cases.length, 14);
  assert.equal(vagueIds.size, 8);
  assert.equal(rows.length, 191);
  assert.equal(graph.length, 180);
  const ids = new Set(rows.map((r) => r.id));
  assert.equal(rows.length, ids.size);
  assert.equal(
    new Set(rows.map((r) => r.input.attributes.inputId)).size,
    rows.length,
  );
  assert.equal(cases.length, new Set(cases.map((t) => t.id)).size);
  for (const task of cases) for (const id of task.need) assert.ok(ids.has(id));
  const claims = graph.flatMap((g) => g.claims);
  assert.equal(claims.length, rows.length);
  for (const { id, input, claim } of rows) {
    assert.deepEqual(visible(input.body), { original: [id], claims: [] });
    assert.deepEqual(visible(claim), { original: [], claims: [id] });
    assert.deepEqual(claims.find((c) => c.body === claim)?.sources, [
      input.attributes.inputId,
    ]);
  }
});

test("session does not count as retrieval, but a rejected first attempt does", () => {
  const calls = [
    session,
    lookup("INVALID_ARGUMENT", "failed", {
      action: "find",
      observedPeriod: { start: "2025-01" },
    }),
    lookup(memory("initial") + " " + memory("revised")),
  ];
  const result = evaluate({ id: "outside", calls });
  assert.equal(result.first, false);
  assert.equal(result.periodMiss, false);
  assert.equal(result.final, true);
  assert.equal(summarize([{ id: "outside", calls }]).errors, 1);
  assert.equal(result.attempts, 3);
});

test("refs alone never count; evidence can span calls, including a paraphrase", () => {
  const calls = [
    lookup(memory("initial") + " Source: m_01234567890123456789012345678901"),
    lookup(turn("revised").claim),
  ];
  const result = evaluate({ id: "outside", calls });
  assert.equal(result.first, false);
  assert.equal(result.final, true);
  assert.equal(result.verbatim, false);
  assert.equal(
    evaluate({
      id: "outside",
      calls: [lookup(memory("initial")), lookup(memory("initial"))],
    }).final,
    false,
  );
});

test("negative and self-contained questions do not raise the success rate", () => {
  const shipping = lookup(memory("shipping"));
  const group = summarize([
    { id: "absent", calls: [shipping, shipping] },
    { id: "self", calls: [session] },
  ]);
  assert.equal(group.absentRecords, 1);
  assert.equal(group.otherRecords, 0);
  assert.equal(group.positive, 0);
  assert.equal(group.unnecessary, 1);
  assert.equal(
    evaluate({ id: "absent", calls: [lookup(memory("shipping"))] }).final,
    null,
  );
  assert.equal(evaluate({ id: "self", calls: [] }).first, null);
  assert.equal(evaluate({ id: "follow", calls: [] }).final, false);
});

test("Codex events are matched by id in launch order; missing results fail closed", () => {
  const event = (type, id, action) => ({
    type: "item." + type,
    item: {
      type: "mcp_tool_call",
      id,
      server: "memnive",
      tool: "memory_read",
      arguments: { action },
      status: "completed",
      result: { content: [{ text: id }] },
    },
  });
  const events = [
    event("started", "a", "session"),
    event("started", "b", "search"),
    event("completed", "b", "search"),
    event("completed", "a", "session"),
    {
      type: "item.completed",
      item: { type: "agent_message", text: "answer", phase: "final_answer" },
    },
    { type: "turn.completed" },
  ];
  const parse = () =>
    parseTurn(events.map((e) => JSON.stringify(e)).join("\n"));
  assert.deepEqual(
    parse().calls.map((c) => c.text),
    ["a", "b"],
  );
  assert.equal(parse().sessionReady, false);
  events.splice(1, 0, ...events.splice(3, 1));
  assert.equal(parse().sessionReady, true);
  events.splice(2, 1);
  assert.throws(parse, /Incomplete MCP/);
});

test("a later recovery does not erase an initial range that missed a target turn", () => {
  const sample = {
    id: "newyear",
    calls: [
      session,
      lookup(memory("sign"), "completed", {
        action: "search",
        observedPeriod: {
          from: "2025-01-01T00:00:00Z",
          to: "2025-02-01T00:00:00Z",
        },
      }),
      lookup(memory("phone") + memory("postcard")),
    ],
  };
  const score = evaluate(sample);
  assert.equal(score.first, false);
  assert.equal(score.outsideFirstPeriod, true);
  assert.equal(score.periodMiss, true);
  assert.equal(score.retriedWithoutPeriod, true);
  assert.equal(score.recoveredWithoutPeriod, true);
  assert.equal(score.final, true);
  sample.calls[1].args.observedPeriod.from = "2024-12-01T00:00:00Z";
  assert.equal(evaluate(sample).outsideFirstPeriod, false);
  sample.calls[1].args.observedPeriod.to =
    turn("postcard").input.attributes.savedAt;
  assert.equal(evaluate(sample).outsideFirstPeriod, true);
});

test("replaying a comparison replaces E once and changes only the read description", () => {
  const intro = "Use sources only for c_/t_ refs. ";
  const end = "Stop when answered.\n\nArguments by action";
  const read = {
    name: "memory_read",
    description: intro + end,
    inputSchema: { type: "object" },
  };
  const write = { name: "memory_write", description: "Save" };
  const original = [read, write];
  const adopted = variantTools(original, "choice");
  assert.ok(!variants.choice.includes("retry without it"));
  assert.equal(
    variants.conditional,
    variants.choice +
      " If a period filter misses relevant evidence, retry without it.",
  );
  for (const [arm, text] of Object.entries(variants)) {
    const expected = [
      { ...read, description: intro + text + " " + end },
      write,
    ];
    assert.deepEqual(variantTools(original, arm), expected);
    assert.deepEqual(variantTools(adopted, arm), expected);
  }
  assert.throws(
    () =>
      variantTools(
        [{ ...read, description: intro + "Changed. " + end }],
        "choice",
      ),
    /Unexpected/,
  );
});

test("filtered results still require matching runs and every trial", (t) => {
  const dir = mkdtempSync(join(tmpdir(), "mcp-report-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const save = (file, data) =>
    writeFileSync(join(dir, file), JSON.stringify(data));
  const meta = {
    suite: "choice",
    profile: "lexical",
    reps: 1,
    tasks: ["approx", "self"],
    fixture: sha(jsonl),
    graph: sha(JSON.stringify(graph)),
    cases: sha(JSON.stringify(cases)),
  };
  const probe = {
    instructions: "Test",
    calls: [session],
    tools: [
      {
        name: "memory_read",
        description: "Use sources only for c_/t_ refs. Stop when answered.",
      },
    ],
  };
  save("lexical-probe.json", probe);
  const trial = { calls: [], answer: "test", sessionReady: null };
  for (const arm of Object.keys(variants)) {
    mkdirSync(join(dir, arm));
    save(arm + "/meta.json", { ...meta, arm });
    save(arm + "/lexical-probe.json", {
      ...probe,
      tools: variantTools(probe.tools, arm),
      refs: {},
    });
    for (const id of meta.tasks)
      if (arm !== "choice" || id !== "self")
        save(arm + "/lexical-" + id + "-1.json", { ...trial, id });
  }
  const run = () => report(dir, { vague: true, byTask: true }, () => 0);
  assert.throws(run, /Missing trial lexical-self/);
  save("choice/lexical-self-1.json", { ...trial, id: "self" });
  assert.deepEqual(
    run().map((r) => r.arm),
    Object.keys(variants),
  );
  save("choice/meta.json", { ...meta, arm: "choice", reps: 2 });
  assert.throws(run, /Unmatched run conditions/);
});
