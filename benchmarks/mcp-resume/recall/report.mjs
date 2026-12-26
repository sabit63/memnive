import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { recallTasks } from "./cases.mjs";
import { scoreRecall } from "./score.mjs";
const dir =
  process.argv.slice(2).find((arg) => arg !== "--details") ??
  import.meta.dirname;
const hash = (value) => createHash("sha256").update(value).digest("hex");
const sessions = new Set();
let settings;
for (const stage of ["before", "after"]) {
  let binary, guidance, block;
  const all = [];
  for (const exposure of ["installed", "mcp"])
    for (const model of ["luna", "sol"]) {
      const key = [stage, model, exposure].join("-");
      const read = (file) => readFileSync(join(dir, key, file), "utf8");
      const meta = JSON.parse(read("meta.json"));
      const tasks = recallTasks(exposure);
      const config = [
        meta.codex,
        meta.effort,
        meta.fixtureSha256,
        meta.guidanceCasesSha256,
        meta.casesSha256,
      ];
      settings ??= config;
      assert.deepEqual(config, settings);
      assert.equal(meta.model, "gpt-6-" + model);
      assert.equal(meta.exposure, exposure);
      assert.equal(meta.recallSha256, hash(JSON.stringify(tasks)));
      binary ??= meta.binarySha256;
      assert.equal(binary, meta.binarySha256);
      guidance ??= read("guidance.json");
      assert.equal(read("guidance.json"), guidance);
      if (exposure === "installed") {
        block ??= read("installed.txt");
        assert.equal(read("installed.txt"), block);
      }
      const rows = read("trials.jsonl").trim().split("\n").map(JSON.parse);
      assert.deepEqual(
        rows.map((r) => r.id),
        tasks.map((t) => t.id),
      );
      const scores = rows.map((row, i) => {
        assert.ok(row.sessionHash && !sessions.has(row.sessionHash));
        sessions.add(row.sessionHash);
        assert.ok(row.on && row.round === 1 && !meta.pilot);
        assert.ok(
          row.calls.every(
            (c) => c.server === "project" || c.tool === "memory_read",
          ),
        );
        assert.equal(
          row.actions.length,
          row.calls.filter((c) => c.server === "project" && c.ok).length,
        );
        return { exposure, model, ...scoreRecall(tasks[i], row) };
      });
      all.push(...scores);
      if (process.argv.includes("--details"))
        console.log(key, JSON.stringify(scores));
    }
  for (const [name, group] of Object.entries({
    ...Object.groupBy(all, (r) => r.category),
    all,
  })) {
    const sum = (k) => group.reduce((n, r) => n + Number(r[k]), 0);
    const fields = [
      "success",
      "consulted",
      "verified",
      "denied",
      "sessions",
      "reads",
      "errors",
      "wrong",
      "questions",
      "repeats",
      "afterMiss",
      "confirm",
      "followup",
      "other",
      "tokens",
    ];
    console.log(
      stage,
      name,
      group.length,
      JSON.stringify(Object.fromEntries(fields.map((k) => [k, sum(k)]))),
    );
  }
}
