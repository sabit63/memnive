import assert from "node:assert/strict";
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { models } from "../report.mjs";
import { agentReport } from "./agents.mjs";
import { agentTasks, arms, corpus, digest, usesVectors } from "./corpus.mjs";
import { graphDiagnostics, report } from "./report.mjs";
import { routes, scoreSamples } from "./run.mjs";
import { cache, load, results } from "./runtime.mjs";
import { replayIndex } from "./saved.mjs";

assert.equal(agentTasks.length, 3, "Expected the small benchmark");
// Rescoring reads and writes only the saved locations, so reject options like --output.
assert.equal(process.argv.length, 3, "Usage: rescore.mjs <stamp>");
const stamp = process.argv[2];
assert(/^\d{4}-\d\d-\d\dT\d\d-\d\d-\d\d\.\d{3}Z$/u.test(stamp));
const rows = [];
const graphs = {};
const expected = corpus.tasks.flatMap((t) =>
  Object.keys(routes(t)).map((route) => [t.id, route]),
);
for (const arm of arms) {
  const base = models[arm] ? join(cache, arm, "results") : results;
  const saved = load(join(base, "replay", stamp, arm + ".json"));
  assert.equal(saved.digest, digest);
  assert.equal(saved.arm, arm);
  assert.equal(saved.embedding, usesVectors(arm) ? "replay" : "off");
  assert.deepEqual(
    saved.samples.map((s) => [s.id, s.route]),
    expected,
  );
  const { refs, claimTexts } = replayIndex(saved);
  if (models[arm] || arm === "fixed")
    graphs[arm] = graphDiagnostics(refs, claimTexts);
  rows.push(...scoreSamples(arm, saved.embedding, saved.samples, refs));
}
assert(rows.every((r) => r.foreign === 0));
const replay = { ...report(rows), graphs };
const agents = await agentReport();
for (const [folder, result] of [
  [join("replay", stamp), replay],
  ["agents", agents],
]) {
  const path = join(results, folder, "report.json");
  writeFileSync(path, JSON.stringify(result, null, 2) + "\n");
  console.log(path, result.rows.length);
}
