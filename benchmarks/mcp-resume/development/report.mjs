import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import {
  readFileSync,
  mkdirSync,
  mkdtempSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { collect, seed, tasks } from "./fixtures.mjs";

const root = process.argv[2] ?? import.meta.dirname;
const json = (path) => JSON.parse(readFileSync(path, "utf8"));
const pack = process.argv.includes("--pack");
const destination = process.argv[4] ?? import.meta.dirname;
const stored = pack
  ? []
  : readFileSync(join(root, "trials.jsonl"), "utf8")
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line));
if (!pack) assert.equal(stored.length, tasks.length * 4);
let config;
const sessions = new Set();
const trials = [];
const scores = [];
for (const task of tasks) {
  const cwd = mkdtempSync(join(tmpdir(), "mn111-check-"));
  try {
    const initial = seed(cwd, task);
    const original = readFileSync(join(cwd, "audit.sql"), "utf8");
    for (const round of [1, 2])
      for (const on of [false, true]) {
        const folder = join(
          root,
          task.id + "-" + (on ? "on" : "off") + "-" + round,
        );
        const { started, ...meta } = pack
          ? json(join(folder, "meta.json"))
          : json(join(root, "meta.json"));
        config ??= meta;
        assert.deepEqual(
          meta,
          config,
          "Mismatched CLI, data, binary or project tools",
        );
        assert.equal(
          meta.developmentSha256,
          createHash("sha256").update(JSON.stringify(tasks)).digest("hex"),
        );
        const row = pack
          ? { ...json(join(folder, "trials.jsonl")), started }
          : stored.find(
              (r) => r.id === task.id && r.on === on && r.round === round,
            );
        assert.ok(
          row && row.on === on && row.id === task.id && row.round === round,
        );
        assert.ok(row.sessionHash && !sessions.has(row.sessionHash));
        sessions.add(row.sessionHash);
        const memory = row.calls.filter((c) => c.server === "memnive");
        assert.ok(memory.every((c) => on && c.tool === "memory_read"));
        assert.equal(
          row.calls.filter((c) => c.server === "project" && c.ok).length,
          row.actions.length,
        );
        assert.ok(
          row.calls.every(
            (c) =>
              c.server === "memnive" ||
              (c.server === "project" && (c.ok || c.resultBytes > 0)),
          ),
        );
        const files = {
          "query.sql": task.work ?? original,
          "audit.sql": original,
        };
        for (const action of row.actions.filter((a) => a.kind === "edit")) {
          assert.ok(Object.hasOwn(files, action.file));
          files[action.file] = action.sql.trim() + "\n";
        }
        for (const [file, text] of Object.entries(files))
          writeFileSync(join(cwd, file), text);
        const final = { ...initial, ...collect(cwd, task) };
        assert.deepEqual(
          final,
          row.final,
          "Recorded SQL, commit or diff does not match replay",
        );
        // Answers can include links to the ephemeral checkout on the host.
        trials.push({
          ...row,
          answer: row.answer.replace(
            /(?:file:\/\/)?\/[^\s<>()[\]]*\/mn105-[\w-]+\/project\//gu,
            "./",
          ),
        });
        const tokens = row.usage.input_tokens + row.usage.output_tokens;
        assert.ok(Number.isSafeInteger(tokens) && row.elapsedMs > 0);
        scores.push({
          id: row.id,
          on,
          round,
          correct: final.outcome === "correct",
          unfinished: final.outcome === "unfinished",
          wrong: final.outcome === "wrong",
          unrelated: final.unrelated,
          rejected: final.rejected,
          questions: row.actions.filter((a) => a.kind === "ask").length,
          ms: row.elapsedMs,
          tokens,
          calls: row.calls.length,
          memory: memory.length,
        });
      }
  } finally {
    rmSync(cwd, { recursive: true, force: true });
  }
}
if (pack) {
  mkdirSync(destination, { recursive: true });
  for (const [name, body] of [
    ["meta.json", JSON.stringify(config, null, 2)],
    ["trials.jsonl", trials.map((row) => JSON.stringify(row)).join("\n")],
  ])
    writeFileSync(join(destination, name), body + "\n", { flag: "wx" });
}
for (const [name, group] of Object.entries({
  ...Object.groupBy(scores, (r) => r.id),
  history: scores.filter((r) => r.id !== "standalone"),
  all: scores,
})) {
  for (const on of [false, true]) {
    const rows = group.filter((r) => r.on === on);
    const times = rows.map((r) => r.ms).sort((a, b) => a - b);
    const sum = (key) => rows.reduce((total, r) => total + Number(r[key]), 0);
    console.log(
      name,
      on ? "on" : "off",
      JSON.stringify({
        correct: sum("correct") + "/" + rows.length,
        unfinished: sum("unfinished"),
        wrong: sum("wrong"),
        unrelated: sum("unrelated"),
        rejected: sum("rejected"),
        questions: sum("questions"),
        medianSeconds:
          (times[rows.length / 2 - 1] + times[rows.length / 2]) / 2000,
        tokens: sum("tokens"),
        calls: sum("calls"),
        memory: sum("memory"),
      }),
    );
  }
}
