import assert from "node:assert/strict";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { join } from "node:path";
import { parseArgs } from "node:util";
import { sha } from "../report.mjs";
import { cases, fixture, vagueIds } from "./fixture.mjs";
import { variants, variantTools } from "./variants.mjs";

const { rows, graph, jsonl } = fixture();
const read = (dir, file) => JSON.parse(readFileSync(join(dir, file), "utf8"));

export function tokenCounter() {
  const require = createRequire(
    new URL("../../target/guidance-tokens/package.json", import.meta.url),
  );
  const encoder = require("js-tiktoken").getEncoding("o200k_base");
  return (x) =>
    encoder.encode(typeof x === "string" ? x : JSON.stringify(x), [], [])
      .length;
}

// A reference or a Topic's Claim IDs alone do not expose the evidence.
export function visible(text) {
  const original = [],
    claims = [];
  for (const { id, claim, input } of rows) {
    if (text.includes(input.body)) original.push(id);
    if (text.includes(claim)) claims.push(id);
  }
  return { original, claims };
}

export function evaluate(sample, count = () => 0) {
  const { id, calls, profile, n, sessionReady } = sample;
  const task = cases.find((t) => t.id === id);
  assert.ok(task, "Unknown task");
  const lookups = calls.filter((c) => c.args.action !== "session");
  const first = lookups[0];
  const bounds = first?.status === "completed" && first.args.observedPeriod;
  const seen = new Set();
  const originals = new Set();
  const complete = (set) =>
    task.need.length ? task.need.every((k) => set.has(k)) : null;
  let hit = -1;
  for (const [index, c] of lookups.entries()) {
    if (c.status !== "completed") continue;
    const { original, claims } = visible(c.text);
    for (const k of original) originals.add(k);
    for (const k of [...original, ...claims]) seen.add(k);
    if (hit < 0 && complete(seen)) hit = index;
  }
  const periodMiss = !!bounds && task.need.length > 0 && hit !== 0;
  // Stop tracking retries once all required evidence was visible.
  const unbounded = (c) =>
    ["search", "find"].includes(c.args.action) && !c.args.observedPeriod;
  return {
    profile,
    id,
    n,
    sessionReady,
    first: task.need.length ? hit === 0 : null,
    final: complete(seen),
    verbatim: complete(originals),
    missing: task.need.filter((k) => !seen.has(k)),
    other: [...seen].filter((k) => !task.need.includes(k)).length,
    lookups: lookups.length,
    firstNear: !!first?.args.nearTime,
    firstPeriod: !!first?.args.observedPeriod,
    periodMiss,
    retriedWithoutPeriod:
      periodMiss &&
      lookups.some((c, i) => i > 0 && (hit < 0 || i <= hit) && unbounded(c)),
    recoveredWithoutPeriod: periodMiss && hit > 0 && unbounded(lookups[hit]),
    outsideFirstPeriod:
      !!bounds &&
      rows.some(({ id, input }) => {
        if (!task.need.includes(id)) return false;
        const time = Date.parse(input.attributes.savedAt);
        return time < Date.parse(bounds.from) || time >= Date.parse(bounds.to);
      }),
    attempts: calls.length,
    errors: calls.filter((c) => c.status !== "completed").length,
    tokens: calls.reduce((n, c) => n + count(c.text), 0),
  };
}

export function summarize(samples, count) {
  return aggregate(samples.map((s) => evaluate(s, count)));
}

function aggregate(results) {
  const positive = results.filter((r) => r.final !== null);
  const absent = results.filter((r) => r.id === "absent");
  const history = results.filter((r) => r.id !== "self");
  const sum = (group, key) => group.reduce((n, r) => n + r[key], 0);
  return {
    positive: positive.length,
    first: sum(positive, "first"),
    oneLookup: positive.filter((r) => r.first && r.lookups === 1).length,
    final: sum(positive, "final"),
    original: sum(positive, "verbatim"),
    otherRecords: sum(positive, "other"),
    absentRecords: sum(absent, "other"),
    nearOnly: positive.filter((r) => r.firstNear && !r.firstPeriod).length,
    periodOnly: positive.filter((r) => !r.firstNear && r.firstPeriod).length,
    both: positive.filter((r) => r.firstNear && r.firstPeriod).length,
    neither: positive.filter((r) => r.lookups && !r.firstNear && !r.firstPeriod)
      .length,
    outsideFirstPeriod: sum(positive, "outsideFirstPeriod"),
    periodMiss: sum(positive, "periodMiss"),
    retriedWithoutPeriod: sum(positive, "retriedWithoutPeriod"),
    recoveredWithoutPeriod: sum(positive, "recoveredWithoutPeriod"),
    history: history.length,
    sessionReady: history.filter((r) => r.sessionReady).length,
    unnecessary: results.filter((r) => r.id === "self" && r.attempts).length,
    calls: sum(history, "attempts"),
    errors: sum(history, "errors"),
    responseTokens: sum(history, "tokens"),
  };
}

function trials(dir, profiles, { tasks, reps }) {
  const files = new Set(
    readdirSync(dir).filter((f) => /^(lexical|graph)-.*-\d+\.json$/u.test(f)),
  );
  const samples = [];
  for (const profile of profiles)
    for (let n = 1; n <= reps; n++)
      for (const id of tasks) {
        const file = [profile, id, n].join("-") + ".json";
        assert.ok(files.delete(file), "Missing trial " + file);
        const sample = read(dir, file);
        assert.equal(sample.id, id);
        assert.ok(sample.answer.trim());
        for (const c of sample.calls) {
          assert.ok(["completed", "failed"].includes(c.status));
          assert.ok(c.args.action && typeof c.text === "string");
        }
        const lookup = sample.calls.some((c) => c.args.action !== "session");
        if (lookup) assert.equal(typeof sample.sessionReady, "boolean");
        else assert.equal(sample.sessionReady, null);
        samples.push({ ...sample, profile, n });
      }
  assert.equal(files.size, 0, "Unexpected or duplicate trials");
  return samples;
}

export function report(
  dir,
  { byTask, vague, trace } = {},
  count = tokenCounter(),
) {
  const direct = existsSync(join(dir, "meta.json"));
  const arms = direct ? ["direct"] : Object.keys(variants);
  const folder = (arm) => (direct ? dir : join(dir, arm));
  const meta = read(folder(arms[0]), "meta.json");
  assert.equal(meta.arm, direct ? undefined : arms[0]);
  assert.equal(meta.suite, direct ? undefined : "choice");
  assert.equal(meta.fixture, sha(jsonl));
  assert.equal(meta.graph, sha(JSON.stringify(graph)));
  assert.equal(meta.cases, sha(JSON.stringify(cases)));
  assert.ok(["lexical", "graph", "both"].includes(meta.profile));
  assert.ok(Number.isInteger(meta.reps) && meta.reps > 0, "Need live trials");
  assert.equal(new Set(meta.tasks).size, meta.tasks.length, "Duplicate task");
  assert.ok(meta.tasks.every((id) => cases.some((c) => c.id === id)));
  const tasks = meta.tasks.filter((id) => !vague || vagueIds.has(id));
  assert.ok(tasks.length, "No matching tasks");
  if (trace !== undefined)
    assert.ok(!byTask && tasks.includes(trace), "Select one task to trace");

  const profiles =
    meta.profile === "both" ? ["lexical", "graph"] : [meta.profile];
  let definitions;
  for (const profile of profiles) {
    const file = profile + "-probe.json";
    const probe = read(dir, file);
    const { instructions, tools, calls } = probe;
    assert.ok(calls.length > 0);
    definitions ??= { instructions, tools };
    assert.deepEqual({ instructions, tools }, definitions);
    if (direct) continue;
    let references;
    for (const arm of arms) {
      const { refs, ...actual } = read(folder(arm), file);
      if (arm === arms[0]) references = refs;
      assert.deepEqual(refs, references);
      assert.deepEqual(
        actual,
        { ...probe, tools: variantTools(tools, arm) },
        "Unexpected probe changes for " + arm,
      );
    }
  }
  const output = [];
  for (const arm of arms) {
    const path = folder(arm);
    if (arm !== arms[0]) {
      const config = read(path, "meta.json");
      assert.deepEqual(config, { ...meta, arm }, "Unmatched run conditions");
    }
    // Check every trial before filtering to the requested subset.
    const samples = trials(path, profiles, meta).filter((s) =>
      tasks.includes(s.id),
    );
    if (trace !== undefined) {
      for (const s of samples.filter((s) => s.id === trace)) {
        const queries = s.calls
          .filter((c) => c.args.action !== "session")
          .map(({ status, args }) => ({ status, args }));
        output.push({ arm, ...evaluate(s, count), queries });
      }
      continue;
    }
    const results = samples.map((s) => evaluate(s, count));
    const toolTokens = count(
      direct ? definitions.tools : variantTools(definitions.tools, arm),
    );
    const key = byTask ? "id" : "profile";
    for (const value of byTask ? tasks : ["all", ...profiles]) {
      const group =
        value === "all" ? results : results.filter((r) => r[key] === value);
      output.push({ arm, [key]: value, toolTokens, ...aggregate(group) });
    }
  }
  return output;
}

if (import.meta.main) {
  const { values, positionals } = parseArgs({
    options: {
      "by-task": { type: "boolean" },
      vague: { type: "boolean" },
      trace: { type: "string" },
    },
    allowPositionals: true,
  });
  assert.equal(
    positionals.length,
    1,
    "Usage: node report.mjs DIR [--vague] [--by-task | --trace ID]",
  );
  const result = report(positionals[0], {
    byTask: values["by-task"],
    vague: values.vague,
    trace: values.trace,
  });
  console.log(JSON.stringify(result, null, 2));
}
