import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { corpus } from "./cases.mjs";
import { gradeDefinition } from "./score.mjs";
const dir = process.argv[2] ?? import.meta.dirname;
const sessions = new Set();
let config;
const variants = ["full", "compact", "help"];
function summarize(scores) {
  const sum = (k) => scores.reduce((n, r) => n + Number(r[k]), 0);
  return Object.fromEntries(
    [
      "success",
      "errors",
      "calls",
      "extra",
      "help",
      "explanation",
      "response",
      "tokens",
      "questions",
    ].map((k) => [k, sum(k)]),
  );
}
for (const access of ["normal", "read"]) {
  const results = {};
  for (const variant of variants) {
    const read = (file) =>
      readFileSync(join(dir, access + "-" + variant, file), "utf8");
    const meta = JSON.parse(read("meta.json"));
    assert.equal(meta.variant, variant);
    assert.equal(meta.access, access);
    assert.equal(
      meta.corpusSha256,
      createHash("sha256").update(JSON.stringify(corpus)).digest("hex"),
    );
    const settings = [
      meta.model,
      meta.effort,
      meta.codex,
      meta.fixtureSha256,
      meta.binarySha256,
      meta.casesSha256,
    ];
    config ??= settings;
    assert.deepEqual(settings, config);
    assert.ok(!meta.pilot && Number.isFinite(Date.parse(meta.cutoff)));
    const trials = read("trials.jsonl").trim().split("\n").map(JSON.parse);
    assert.deepEqual(
      trials.map((t) => t.id),
      corpus.map((t) => t.id),
    );
    const scores = trials.map((row, i) => {
      assert.ok(row.sessionHash && !sessions.has(row.sessionHash));
      sessions.add(row.sessionHash);
      assert.ok(
        row.calls.every(
          (c) =>
            c.server === "project" ||
            c.tool === "memory_read" ||
            (variant === "help" && c.tool === "memory_help"),
        ),
      );
      assert.equal(
        row.actions.length,
        row.calls.filter((c) => c.server === "project" && c.ok).length,
      );
      return gradeDefinition(corpus[i], row, meta.cutoff);
    });
    results[variant] = scores;
    const { perTool, o200k } = meta.definitions;
    console.log(
      access,
      variant,
      "initial",
      o200k.instructions + o200k.allDefinitions,
      JSON.stringify(perTool),
    );
    for (const [name, group] of [
      ["resume", scores.slice(0, 5)],
      ["detail", scores.slice(5)],
      ["all", scores],
    ])
      console.log(access, variant, name, JSON.stringify(summarize(group)));
    console.log(
      "outcomes",
      scores
        .map(
          (s, i) =>
            corpus[i].id +
            "=" +
            (s.success
              ? "ok"
              : s.outcome === "correct"
                ? "no-evidence"
                : s.outcome),
        )
        .join(" "),
    );
  }
  for (const variant of variants.slice(1)) {
    const match = (s, i) =>
      s.success && results.full[i].success && results[variant][i].success;
    const pair = ["full", variant].map((k) => results[k].filter(match));
    console.log(
      access,
      variant,
      "matched",
      pair[0].length,
      pair.map((rows) => summarize(rows).tokens),
    );
  }
}
