import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { models, sha } from "../../report.mjs";
import { cache, results, runHome, withGeneration } from "../runtime.mjs";

const records = readFileSync(join(import.meta.dirname, "remembers.txt"), "utf8")
  .split(/\r?\n/u)
  .filter((line) => line && !line.startsWith("#"))
  .map((line) => {
    const [project, observedAt, body, extra] = line.split("|");
    const at = Date.parse(observedAt);
    assert(project && Number.isFinite(at) && body && extra === undefined);
    const id = sha(project + "/" + observedAt).slice(0, 32);
    return {
      project,
      at,
      body,
      id,
      conversation: id,
      speaker: "記録係",
      log: false,
      claims: [],
    };
  });
const grouped = Object.groupBy(records, (r) => r.project);
export const tuning = {
  records,
  projects: Object.keys(grouped),
  digest: sha(JSON.stringify(records)),
  input: () => grouped,
  density,
};

export function distribution(values) {
  if (!values.length) return null;
  const sorted = values.toSorted((a, b) => a - b);
  const n = sorted.length;
  return {
    mean: sorted.reduce((a, b) => a + b, 0) / n,
    median: (sorted[Math.floor((n - 1) / 2)] + sorted[Math.floor(n / 2)]) / 2,
    p90: sorted[Math.ceil(n * 0.9) - 1],
  };
}

export function density(path) {
  using db = new DatabaseSync(path, { readOnly: true });
  const memories = db
    .prepare(
      `
    SELECT s.name, length(m.body) chars, count(DISTINCT e.claim_row_id) claims
    FROM memory_input m JOIN scope s USING(scope_id)
    LEFT JOIN claim_evidence e ON e.input_row_id=m.row_id
    WHERE s.name NOT LIKE '%-log' GROUP BY m.row_id`,
    )
    .all();
  const claims = db
    .prepare(
      `
    SELECT s.name, length(c.text) chars, c.position,
      (SELECT count(*) FROM entity_claim WHERE claim_row_id=c.row_id) links
    FROM claim c JOIN scope s USING(scope_id)`,
    )
    .all();
  const entities = db
    .prepare(
      `
    SELECT s.name, count(*) n FROM entity e JOIN scope s USING(scope_id)
    GROUP BY s.name`,
    )
    .all();

  function summarize(project) {
    const selected = (row) => !project || row.name === project;
    const notes = memories.filter(selected);
    const rows = claims.filter(selected);
    const n = rows.length;
    const characters = notes.reduce((sum, m) => sum + m.chars, 0);
    const entityCount = entities
      .filter(selected)
      .reduce((sum, e) => sum + e.n, 0);
    const links = rows.reduce((sum, c) => sum + c.links, 0);
    const positions = Object.groupBy(rows, (c) => c.position ?? "unset");
    return {
      memories: notes.length,
      characters,
      claims: n,
      charactersPerClaim: n ? characters / n : null,
      claimsPerMemory: distribution(notes.map((m) => m.claims)),
      claimCharacters: distribution(rows.map((c) => c.chars)),
      positionShares: Object.fromEntries(
        Object.entries(positions).map(([key, group]) => [
          key,
          group.length / n,
        ]),
      ),
      entities: entityCount,
      entityClaims: links,
      entitiesPerClaim: n ? entityCount / n : null,
      entityClaimsPerClaim: n ? links / n : null,
    };
  }
  const names = [...new Set(memories.map((m) => m.name))];
  return {
    total: summarize(),
    projects: Object.fromEntries(names.map((name) => [name, summarize(name)])),
  };
}

if (import.meta.main) {
  const args = process.argv.slice(2);
  const [arm, consent] = args;
  const prices = { luna: 0.42, haiku: 0.53 };
  const characters = records.reduce((n, r) => n + [...r.body].length, 0);
  const usd = (cost) => "$" + ((cost * characters) / 16548).toFixed(2);
  console.log(`見積もり（${records.length} 件、${characters} 字）`);
  for (const [name, cost] of Object.entries(prices))
    console.log(name, models[name], usd(cost));
  console.log("合計", usd(prices.luna + prices.haiku));
  if (args.length) {
    assert(
      args.length === 2 &&
        Object.hasOwn(prices, arm) &&
        consent === "--use-quota",
      "Expected luna or haiku followed by --use-quota",
    );
    await withGeneration(
      arm,
      (vectors, generation) =>
        runHome(arm, vectors, async () => {}, { generation }),
      {
        storage: join(cache, "tuning"),
        output: join(results, "tuning"),
        dataset: tuning,
      },
    );
  }
}
