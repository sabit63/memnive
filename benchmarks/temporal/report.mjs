import assert from "node:assert/strict";
import { quoted } from "../report.mjs";
import { corpus, scopes } from "./corpus.mjs";

const byId = new Map(corpus.records.map((r) => [r.id, r]));
const keysByMemory = new Map(
  corpus.events
    .filter((e) => e.memory)
    .map((e) => [corpus.links[e.id].remember, e.keys]),
);
const channels = ["log", "remember", "claim", "reference"];
function sections(call, index) {
  if (!call || call.isError || call.status === "failed") return [];
  return call.text
    .split(/^## \d+\. /mu)
    .slice(1)
    .map((section) => {
      const body = quoted(section).join("\n");
      const ids = { log: [], remember: [], claim: [], reference: [] };
      for (const [, ref] of section.matchAll(
        /`([mcte]_[a-f0-9]{32})(?:_\d+)?`/gu,
      )) {
        assert(index[ref], "Unknown ref " + ref);
        for (const id of index[ref]) {
          const record = byId.get(id);
          let channel = "reference";
          if (ref.startsWith("m_") && body.includes(record.body))
            channel = record.log ? "log" : "remember";
          if (
            ref.startsWith("c_") &&
            section.startsWith("Claim") &&
            keysByMemory.get(id)?.every((key) => body.includes(key))
          )
            channel = "claim";
          ids[channel].push(id);
        }
      }
      return ids;
    });
}

export function score(task, calls, index, timeline = false) {
  const relevant = new Set(task.evidence.flat());
  const covered = (seen) =>
    task.evidence.length
      ? task.evidence.some((set) => set.every((id) => seen.has(id)))
      : null;
  const lookups = calls.filter((c) => c.args.action !== "session");
  const pages = lookups.map((c) => sections(c, index));
  const first = pages[0] ?? [];
  const all = pages.flat();
  const visible = (section) => [
    ...section.log,
    ...section.remember,
    ...section.claim,
  ];
  const hit = (section) => visible(section).some((id) => relevant.has(id));
  const rank = timeline ? null : first.findIndex(hit) + 1 || null;
  const arrived = Object.fromEntries(
    channels.map((channel) => [
      channel,
      new Set(all.flatMap((s) => s[channel])),
    ]),
  );
  const shown = new Set(all.flatMap(visible));
  const refsOnly = [...arrived.reference].filter((id) => !shown.has(id));
  const outside = lookups.filter(
    (c) =>
      c.args.scopes?.some((s) => !scopes(task.project).includes(s)) &&
      (c.isError ||
        c.status === "failed" ||
        c.error ||
        /Unknown Scope name|SCOPE_DENIED/u.test(c.text)),
  );
  return {
    first: covered(new Set(first.flatMap(visible))),
    final: covered(shown),
    direct: covered(arrived.log),
    log: [...arrived.log].some((id) => relevant.has(id)),
    remember: [...arrived.remember].some((id) => relevant.has(id)),
    claim: [...arrived.claim].some((id) => relevant.has(id)),
    reference: refsOnly.some((id) => relevant.has(id)),
    staleCandidate: task.old.length
      ? all.some((s) => visible(s).some((id) => task.old.includes(id)))
      : null,
    rank,
    noise: relevant.size ? first.filter((s) => !hit(s)).length : 0,
    candidates: first.length,
    denied: outside.length,
    foreign: all
      .flatMap((s) => channels.flatMap((k) => s[k]))
      .filter((id) => byId.get(id).project !== task.project).length,
    calls: calls.length,
    tokens: calls.reduce((n, c) => n + c.tokens, 0),
    searchMs: lookups[0]?.ms ?? null,
    totalMs: calls.every((c) => Number.isFinite(c.ms))
      ? calls.reduce((n, c) => n + c.ms, 0)
      : null,
  };
}

function aggregate(rows) {
  const positive = rows.filter((r) => r.final !== null);
  const sum = (k) => rows.reduce((n, r) => n + Number(r[k] ?? 0), 0);
  const percentile = (key, p) => {
    const values = rows
      .map((r) => r[key])
      .filter(Number.isFinite)
      .sort((a, b) => a - b);
    return values[Math.ceil(p * values.length) - 1] ?? null;
  };
  const answer = rows[0].route === "agent";
  const noMemory = rows[0].arm === "A";
  const retrieval = (key) => (noMemory ? null : sum(key));
  const rate = (key) =>
    noMemory || !positive.length ? null : sum(key) / positive.length;
  return {
    n: rows.length,
    positive: positive.length,
    absent: rows.length - positive.length,
    first: retrieval("first"),
    final: retrieval("final"),
    direct: retrieval("direct"),
    firstRate: rate("first"),
    finalRate: rate("final"),
    directRate: rate("direct"),
    ...Object.fromEntries(channels.map((k) => [k, retrieval(k)])),
    mrr:
      !positive.length || ["timeline", "agent"].includes(rows[0].route)
        ? null
        : positive.reduce((n, r) => n + (r.rank ? 1 / r.rank : 0), 0) /
          positive.length,
    candidates: retrieval("candidates"),
    noise: noMemory ? null : positive.reduce((n, r) => n + r.noise, 0),
    absentCandidates: noMemory
      ? null
      : rows
          .filter((r) => r.final === null)
          .reduce((n, r) => n + r.candidates, 0),
    tokens: sum("tokens"),
    calls: sum("calls"),
    denied: sum("denied"),
    foreign: sum("foreign"),
    staleQuestions: rows.filter((r) => r.staleCandidate !== null).length,
    staleCandidate: retrieval("staleCandidate"),
    ...(answer
      ? {
          correct: sum("correct"),
          overBudget: sum("overBudget"),
          correctRate: sum("correct") / rows.length,
          reviewed: sum("reviewed"),
          disagreed: sum("disagreed"),
          uncertain: sum("uncertain"),
          staleHistory: rows.filter(
            (r) => r.staleCandidate !== null && r.staleHistory,
          ).length,
          staleAdopted: rows.filter(
            (r) => r.staleCandidate !== null && r.staleAdopted,
          ).length,
          unsupported: rows.filter((r) => r.final === null && r.unsupported)
            .length,
        }
      : {
          searchP50: percentile("searchMs", 0.5),
          searchP95: percentile("searchMs", 0.95),
          totalP50: percentile("totalMs", 0.5),
          totalP95: percentile("totalMs", 0.95),
        }),
  };
}

// Single-run trials and replay keep their original question IDs.
export function trialKey({ id, attempt }) {
  return attempt === undefined ? id : id + "-" + attempt;
}

function paired(items, baseline, metric) {
  const pair = { metric, n: 0, better: [], worse: [], unchanged: [] };
  for (const row of items) {
    const key = trialKey(row);
    const d = baseline.get(key);
    assert(d && d.embedding === row.embedding);
    if (d[metric] === null) continue;
    pair.n++;
    if (row[metric] === d[metric]) pair.unchanged.push(key);
    else if (row[metric]) pair.better.push(key);
    else pair.worse.push(key);
  }
  return pair;
}

function* groups(rows) {
  for (const [route, routeRows] of Object.entries(
    Object.groupBy(rows, (r) => r.route),
  )) {
    for (const [split, items] of Object.entries(
      Object.groupBy(routeRows, (r) => r.split),
    )) {
      yield [{ route, split, by: "all", value: "all" }, items];
      for (const by of ["past", "overlap", "scenario"])
        for (const [value, subset] of Object.entries(
          Object.groupBy(items, (r) => r[by]),
        ))
          yield [{ route, split, by, value }, subset];
    }
  }
}

export function report(rows) {
  const summaries = [],
    pairs = [];
  for (const [common, subset] of groups(rows)) {
    const byArm = Object.groupBy(subset, (r) => r.arm);
    const baseline = new Map(byArm.D?.map((r) => [trialKey(r), r]));
    for (const [arm, items] of Object.entries(byArm)) {
      summaries.push({
        ...common,
        arm,
        embedding: items[0].embedding,
        ...aggregate(items),
      });
      if (!baseline.size || !["fixed", "luna", "haiku"].includes(arm)) continue;
      const metrics =
        common.route === "agent" ? ["correct", "final"] : ["first", "final"];
      for (const metric of metrics)
        pairs.push({ ...common, arm, ...paired(items, baseline, metric) });
    }
  }
  return { summaries, pairs, rows };
}
