import assert from "node:assert/strict";
import { quoted } from "../report.mjs";
import { corpus, scopes } from "./corpus.mjs";

const byId = new Map(corpus.records.map((r) => [r.id, r]));
const keysById = new Map();
for (const event of corpus.events) {
  const { log, remember } = corpus.links[event.id];
  keysById.set(log[1], event.keys);
  if (remember) keysById.set(remember, event.keys);
}
const channels = ["log", "remember", "claim", "reference"];
const contains = (keys, text) => keys.every((key) => text.includes(key));

export function graphDiagnostics(refs, claimTexts, tasks = corpus.tasks) {
  const projects = {};
  for (const r of corpus.records) {
    const counts = (projects[r.project] ??= { claims: 0, logs: 0 });
    if (r.log) counts.logs++;
  }
  const bySource = new Map();
  for (const [ref, text] of Object.entries(claimTexts)) {
    const ids = refs[ref];
    projects[byId.get(ids[0]).project].claims++;
    for (const id of ids) {
      if (!keysById.has(id)) continue;
      if (!bySource.has(id)) bySource.set(id, []);
      bySource.get(id).push(text);
    }
  }
  for (const counts of Object.values(projects))
    counts.claimsPerLog = counts.claims / counts.logs;
  const result = { projects };
  for (const [split, items] of Object.entries(
    Object.groupBy(tasks, (t) => t.split),
  )) {
    const stats = { targets: 0, generated: [], split: [], missing: [] };
    for (const event of new Set(items.flatMap((t) => t.required))) {
      const id = corpus.links[event].remember;
      const keys = keysById.get(id);
      if (!keys?.length) continue;
      stats.targets++;
      const texts = bySource.get(id) ?? [];
      if (contains(keys, texts.join("\n"))) {
        stats.generated.push(event);
        if (!texts.some((text) => contains(keys, text)))
          stats.split.push(event);
      } else stats.missing.push(event);
    }
    result[split] = stats;
  }
  return result;
}

export const displayRefs = (text) =>
  [...text.matchAll(/`([mcte]_[a-f0-9]{32})(?:_\d+)?`/gu)].map((m) => m[1]);

function collectKeys(seenKeys, id, body) {
  const keys = keysById.get(id);
  if (!keys?.length) return;
  const matched = keys.filter((key) => body.includes(key));
  if (!matched.length) return;
  if (!seenKeys.has(id)) seenKeys.set(id, new Set());
  const seen = seenKeys.get(id);
  for (const key of matched) seen.add(key);
  return {
    complete: keys.every((key) => seen.has(key)),
    single: matched.length === keys.length,
  };
}

function memoryEvidence(ids, body, seenKeys) {
  const result = { log: [], remember: [], support: [] };
  for (const id of ids) {
    const match = collectKeys(seenKeys, id, body);
    if (!match) continue;
    result.support.push(id);
    if (match.complete) result[byId.get(id).log ? "log" : "remember"].push(id);
  }
  return result;
}

function sections(call, index, seenKeys) {
  if (!call || call.isError || call.status === "failed") return [];
  const [header, ...numbered] = call.text.split(/^## \d+\. /mu);
  const candidates = numbered.map((section) => {
    const body = quoted(section).join("\n");
    const refs = displayRefs(section);
    const reference = refs.flatMap((ref) => {
      assert(index[ref], "Unknown ref " + ref);
      return index[ref];
    });
    const ref = refs[0];
    const memory =
      ref?.startsWith("m_") && /^(?:Memory|Nearby turn)/u.test(section);
    const ids = {
      ...memoryEvidence(memory ? index[ref] : [], body, seenKeys.memory),
      reference,
      claim: [],
      single: [],
    };
    if (section.startsWith("Claim") && ref?.startsWith("c_")) {
      ids.sources = index[ref];
      for (const id of ids.sources) {
        const match = collectKeys(seenKeys.claim, id, body);
        if (!match) continue;
        ids.support.push(id);
        if (match.single) ids.single.push(id);
        if (match.complete) ids.claim.push(id);
      }
    }
    return ids;
  });
  // Search can also show unranked excerpts of newer memories above the list.
  for (const line of header.split("\n")) {
    if (!line.startsWith("- `m_")) continue;
    const preview = line.match(
      /^- `(m_[a-f0-9]{32})` `[^`]*` (?:Match: \*\*unverified\*\* )?(?:Speaker: (`+)(?!`).*?(?<!`)\2 )?(`+)(?!`)(.*)(?<!`)\3$/u,
    );
    assert(preview, "Malformed memory preview: " + line);
    const [, ref, , , body] = preview;
    assert(index[ref], "Unknown ref " + ref);
    candidates.push({
      ...memoryEvidence(index[ref], body, seenKeys.memory),
      reference: index[ref],
      claim: [],
      preview: true,
    });
  }
  return candidates;
}

export function score(task, calls, index, timeline = false) {
  const relevant = new Set(task.evidence.flat());
  const covered = (seen) =>
    task.evidence.length
      ? task.evidence.some((set) => set.every((id) => seen.has(id)))
      : null;
  const lookups = calls.filter((c) => c.args.action !== "session");
  const seenKeys = { memory: new Map(), claim: new Map() };
  const pages = lookups.map((c) => sections(c, index, seenKeys));
  const initial = pages[0] ?? [];
  const first = initial.filter((s) => !s.preview);
  const all = pages.flat();
  const visible = (section) => [
    ...section.log,
    ...section.remember,
    ...section.claim,
  ];
  const hit = (section) => visible(section).some((id) => relevant.has(id));
  const rank = timeline ? null : first.findIndex(hit) + 1 || null;
  const firstClaims = new Set(first.flatMap((s) => s.claim));
  const firstMemories = new Set(
    initial.flatMap((s) => [...s.log, ...s.remember]),
  );
  const singleClaims = new Set(first.flatMap((s) => s.single));
  const topSources = new Set();
  let repeatedClaims = 0;
  for (const { sources } of first.slice(0, 5)) {
    if (!sources) continue;
    if (sources.some((id) => topSources.has(id))) repeatedClaims++;
    for (const id of sources) topSources.add(id);
  }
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
    first: covered(new Set(initial.flatMap(visible))),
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
    noise: relevant.size
      ? first.filter((s) => {
          const complete = s.sources ? firstClaims : firstMemories;
          return !s.support.some((id) => relevant.has(id) && complete.has(id));
        }).length
      : 0,
    claimCandidates: first.filter((s) => s.sources).length,
    repeatedClaims,
    splitClaims: [...firstClaims].filter(
      (id) => relevant.has(id) && !singleClaims.has(id),
    ).length,
    candidates: first.length,
    denied: outside.length,
    foreign: all
      .flatMap((s) => s.reference)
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
  const candidates = retrieval("candidates");
  const claimCandidates = retrieval("claimCandidates");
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
    candidates,
    claimCandidates,
    claimShare: candidates ? claimCandidates / candidates : null,
    repeatedClaims: retrieval("repeatedClaims"),
    splitClaims: retrieval("splitClaims"),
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
