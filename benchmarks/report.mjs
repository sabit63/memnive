import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { corpus, tasks } from "./corpus.mjs";

// lexical builds no index beyond words. vector adds Memory Vectors without
// generating knowledge. The others also generate knowledge with the named model.
export const models = {
  lexical: null,
  vector: null,
  luna: "gpt-6-luna",
  haiku: "claude-haiku-5-5",
};
export const profiles = Object.keys(models);
export const embeds = (profile) => profile !== "lexical";
export const sha = (data) => createHash("sha256").update(data).digest("hex");
export const corpusSha256 = sha(JSON.stringify(corpus));

export function routes({ query, prompt, paraphrase }) {
  const search = { action: "search", query };
  return {
    defaultSearch: search,
    promptSearch: { action: "search", query: prompt },
    paraphraseSearch: { action: "search", query: paraphrase },
    timelineSearch: { ...search, timeline: true },
    memorySearch: { ...search, kinds: ["memory"], includeRepresented: true },
    recent: { action: "recent", query },
    recentAll: { action: "recent", conversations: 100, query },
    searchThenSources: search,
  };
}

export function refs(text) {
  return [
    ...text.matchAll(/^Ref: `(m_[a-f0-9]{32}|[cte]_[a-f0-9]{32}_\d+)`$/gmu),
  ].map((m) => m[1]);
}

export function followUp(text) {
  const ref = refs(text).find((r) => /^[cm]_/u.test(r));
  return ref && { action: ref.startsWith("c_") ? "sources" : "context", ref };
}

export function quoted(text) {
  return [...text.matchAll(/^> (.*)$/gmu)].map((m) =>
    m[1].replace(/^(?:First|Last): /u, ""),
  );
}

// The suffix identifies the snapshot. The corpus stays fixed between
// the graph dump and the last measured query within each profile.
const claimId = (ref) => ref.split("_")[1];
export function claimIndex(claims) {
  return new Map(claims.map((c) => [claimId(c.ref), c.sources]));
}

const utterances = new Set(
  corpus.flatMap((c) => c.history.map(([, body]) => body)),
);
export function otherTopics(task, received) {
  const relevant = new Set([
    ...task.history.map(([, body]) => body),
    ...task.evidence,
  ]);
  return [...new Set(received)].filter(
    (body) => utterances.has(body) && !relevant.has(body),
  ).length;
}

export function score(task, calls, claims) {
  const text = calls.map((c) => c.text).join("\n");
  // Memory evidence, nearby turns and conversation excerpts contain source text.
  const sections = calls.map((c) => c.text.split(/^## \d+\. /mu).slice(1));
  const direct = new Set(
    sections
      .flat()
      .flatMap((section) =>
        /^(?:Claim|Topic|Entity)\b/u.test(section) ? [] : quoted(section),
      ),
  );
  const hits = refs(text);
  const reached = new Set(direct);
  for (const ref of hits) {
    if (!ref.startsWith("c_")) continue;
    const sources = claims.get(claimId(ref));
    assert.ok(sources, "Missing Claim in knowledge.json: " + ref);
    for (const body of sources) reached.add(body);
  }
  const covered = (set) =>
    task.evidence.length > 0 && task.evidence.every((body) => set.has(body));
  const initialSections = calls[0].text.split(/^## \d+\. /mu).slice(1);
  const rank = task.evidence.length
    ? initialSections.findIndex((section) => {
        const found = new Set(
          /^(?:Claim|Topic|Entity)\b/u.test(section) ? [] : quoted(section),
        );
        for (const ref of refs(section)) {
          if (!ref.startsWith("c_")) continue;
          const sources = claims.get(claimId(ref));
          assert.ok(sources, "Missing Claim in knowledge.json: " + ref);
          for (const body of sources) found.add(body);
        }
        return task.evidence.some((body) => found.has(body));
      }) + 1 || null
    : null;
  // A follow-up verifies an existing hit. Count only the initial result set.
  const candidates = calls[0].text.match(/^Candidates: (\d+)$/mu)?.[1];
  const initialHits =
    candidates === undefined
      ? sections[0].length || refs(calls[0].text).length
      : Number(candidates);
  return {
    evidenceReached: covered(reached),
    evidenceVerbatim: covered(direct),
    unrelatedUtterances: otherTopics(task, reached),
    foreignMentions: task.foreign.filter((word) => text.includes(word)).length,
    falsePositives: task.evidence.length === 0 ? initialHits : 0,
    rank,
    continuation: /^```json\n/mu.test(calls[0].text),
  };
}

export function knowledgeCounts({ claims, topics, entities }) {
  return {
    claims: claims.length,
    topics: topics.length,
    entities: entities.length,
  };
}

const expectedPositions = [
  ["金沢は白波荘を二泊で予約しました。水庭館は候補のままです。", ["performed"]],
  ["富山の宿は風待館を三泊で予約しました。", ["performed"]],
  ["朗読会の最初の案は火曜です。", ["proposed"]],
  [
    "朗読会は会場が火曜休館なので、火曜案を取り下げて木曜に決めました。",
    ["withdrawn", "planned"],
  ],
  [
    "訂正です。通知のタイムゾーンは Europe/Oslo、キャッシュ期限は 17 分に変更してください。",
    ["planned"],
  ],
  ["青葉の retries を 6 に更新してテスト済みです。", ["performed"]],
  [
    "レポート機能の提案です。1. CSV 出力（csv）、2. 日別集計（dailyTotals）、3. ラベル表示（labels）の3つを有効にしましょう。日別集計は運用状況を追うために便利です。",
    ["proposed"],
  ],
  ["灯台が消える結末も候補にしませんか？", ["proposed"]],
];

const withoutEvidence = new Set(
  tasks.filter((task) => !task.evidence.length).map((task) => task.id),
);

export function graphChecks(knowledge) {
  const records = [
    ...knowledge.claims,
    ...knowledge.topics,
    ...knowledge.entities,
  ];
  const handlePattern = /(?<![A-Za-z0-9_])[mc]\d{1,3}(?![A-Za-z0-9_])/gu;
  const handleLeaks = records.filter((record) =>
    quoted(record.text).some((sentence) =>
      [...sentence.matchAll(handlePattern)].some(
        ([token]) => ![...utterances].some((body) => body.includes(token)),
      ),
    ),
  ).length;
  // The first quoted line of an Entity is its name. A name such as
  // "ユーザーの紅茶" names something else and is not counted.
  const speakerEntities = knowledge.entities.filter((entity) =>
    /^(?:user|assistant|ユーザー|アシスタント|話者)$/iu.test(
      (quoted(entity.text)[0] ?? "").replace(/^話者[（(](.*)[）)]$/u, "$1"),
    ),
  ).length;
  const positionDetails = (
    knowledge.claims.length ? expectedPositions : []
  ).map(([utterance, expected]) => {
    const actual = [
      ...new Set(
        knowledge.claims
          .filter((claim) => claim.sources.includes(utterance))
          .map((claim) => claim.position)
          .filter(Boolean),
      ),
    ].sort();
    return {
      utterance,
      expected,
      actual,
      passed: expected.every((p) => actual.includes(p)),
    };
  });
  return {
    handleLeaks,
    speakerEntities,
    positionChecks: knowledge.claims.length
      ? `${positionDetails.filter((d) => d.passed).length}/${positionDetails.length}`
      : "—",
    positionDetails,
  };
}

const integer = (n) => Number.isSafeInteger(n) && n >= 0;
const duration = (n) => Number.isFinite(n) && n >= 0;
export function validate({ meta, knowledge, queries }, profile) {
  assert.equal(meta.profile, profile);
  assert.equal(meta.corpusSha256, corpusSha256, "Corpus hash mismatch");
  assert.match(meta.binarySha256, /^[a-f0-9]{64}$/u);
  for (const rev of [meta.revision, meta.core])
    assert.match(rev, /^[a-f0-9]{40}$/u);
  assert.match(meta.node, /^v\d+\./u);
  assert.ok(
    duration(meta.indexingMs) &&
      Date.parse(meta.cutoff) >= Date.parse(meta.started),
  );
  const semantic = embeds(profile);
  if (models[profile])
    assert.ok(knowledge.claims.length > 0, "Missing generated Claims");
  else {
    assert.equal(knowledge.claims.length, 0, "Unexpected Claims");
    assert.deepEqual(
      knowledgeCounts(knowledge),
      { claims: 0, topics: 0, entities: 0 },
      "Unexpected knowledge",
    );
    assert.equal(
      knowledge.generationUsage?.items?.length,
      0,
      "Unexpected generation usage",
    );
  }
  if (!semantic) {
    assert.equal(meta.provider, "lexical-only");
  } else {
    assert.equal(meta.queryVectorCache, false);
    assert.equal(meta.provider.generationModel, models[profile]);
    assert.ok(
      typeof meta.provider.vectorModel === "string" &&
        meta.provider.vectorModel.length,
    );
    assert.equal(meta.provider.vectorDimensions, 1024);
    assert.equal(meta.provider.vectorMaxChars, 1500);
  }
  for (const key of [
    "instructions",
    "readDefinition",
    "readDescription",
    "allDefinitions",
  ])
    assert.ok(integer(meta.definitions[key]), key);
  assert.deepEqual(meta.knowledgeCounts, knowledgeCounts(knowledge));
  assert.ok(
    Array.isArray(knowledge.generationUsage?.items),
    "Missing generation usage",
  );
  for (const item of knowledge.generationUsage.items) {
    for (const field of [
      "calls",
      "durationMs",
      "inputTokens",
      "outputTokens",
      "cachedInputTokens",
    ])
      assert.ok(integer(item[field]), "Invalid usage " + field);
    if (item.reasoningOutputTokens != null)
      assert.ok(
        integer(item.reasoningOutputTokens),
        "Invalid reasoning tokens",
      );
  }
  for (const [key, prefix] of [
    ["claims", "c"],
    ["topics", "t"],
    ["entities", "e"],
  ]) {
    const records = knowledge[key];
    assert.ok(Array.isArray(records));
    assert.equal(
      new Set(records.map((r) => claimId(r.ref))).size,
      records.length,
      "Duplicate " + key,
    );
    for (const record of records) {
      assert.ok(
        record.ref.startsWith(prefix + "_") &&
          refs("Ref: `" + record.ref + "`")[0] === record.ref,
      );
      assert.ok(typeof record.text === "string" && record.text.length);
      if (key === "claims") {
        if (record.position !== null)
          assert.match(
            record.position,
            /^(asserted|proposed|planned|approved|performed|withdrawn|unconfirmed)$/u,
          );
        assert.ok(
          typeof record.validity === "string" && record.validity.length,
        );
        assert.ok(
          Array.isArray(record.sources) &&
            record.sources.every((s) => typeof s === "string"),
        );
      }
    }
  }
  assert.deepEqual(queries.invariants, {
    knownAt: true,
    conversationOf: true,
    scopeDenied: true,
    paginationAndForget: true,
  });
  const claims = claimIndex(knowledge.claims);
  const rows = new Map(
    queries.samples.map((row) => [row.id + "/" + row.route, row]),
  );
  assert.equal(rows.size, queries.samples.length, "Duplicate sample");
  for (const task of tasks) {
    for (const [route, args] of Object.entries(routes(task))) {
      const key = task.id + "/" + route;
      const sample = rows.get(key);
      assert.ok(sample, "Missing " + key);
      rows.delete(key);
      const { calls, worker } = sample;
      assert.ok(Array.isArray(calls) && calls.length);
      assert.ok(
        Array.isArray(worker) &&
          worker.length >= calls.length &&
          worker.every((s) => typeof s === "string" && s.length),
      );
      for (const call of calls) {
        assert.equal(call.isError, false, key);
        assert.ok(
          typeof call.text === "string" &&
            call.text.length &&
            duration(call.ms),
        );
        assert.ok(integer(call.argumentTokens) && integer(call.responseTokens));
      }
      if (args.action === "search")
        assert.equal(
          calls[0].text.match(/^Semantic search: (.+)$/mu)?.[1],
          semantic ? "available" : "disabled",
          key + " semantic search",
        );
      const next = route === "searchThenSources" && followUp(calls[0].text);
      assert.deepEqual(
        calls.map((c) => c.args),
        next ? [args, next] : [args],
        key,
      );
      for (const field of ["argumentTokens", "responseTokens", "ms"])
        assert.equal(
          sample[field],
          calls.reduce((total, c) => total + c[field], 0),
          key + " " + field,
        );
      for (const [field, value] of Object.entries(score(task, calls, claims)))
        assert.equal(sample[field], value, key + " " + field);
    }
  }
  assert.equal(rows.size, 0, "Unexpected samples");
}

function median(values) {
  values.sort((a, b) => a - b);
  const mid = Math.floor(values.length / 2);
  return values.length % 2 ? values[mid] : (values[mid - 1] + values[mid]) / 2;
}

export function summarize({ meta, knowledge, queries }) {
  const { profile, indexingMs, knowledgeCounts } = meta;
  const positions = Object.groupBy(
    knowledge.claims,
    (c) => c.position ?? "none",
  );
  const usage = knowledge.generationUsage.items;
  const total = (field) => usage.reduce((sum, row) => sum + row[field], 0);
  const checks = graphChecks(knowledge);
  const graph = {
    profile,
    ...knowledgeCounts,
    indexingMs: Math.round(indexingMs),
    generationCalls: total("calls"),
    generationMs: total("durationMs"),
    inputTokens: total("inputTokens"),
    outputTokens: total("outputTokens"),
    totalTokens: total("inputTokens") + total("outputTokens"),
    cachedTokens: total("cachedInputTokens"),
    reasoningTokens: usage.every((row) => integer(row.reasoningOutputTokens))
      ? total("reasoningOutputTokens")
      : "—",
    positions:
      Object.keys(positions)
        .sort()
        .map((k) => k + "=" + positions[k].length)
        .join(" ") || "—",
    handleLeaks: checks.handleLeaks,
    speakerEntities: checks.speakerEntities,
    positionChecks: checks.positionChecks,
  };
  const rows = Object.keys(routes(tasks[0])).map((route) => {
    const samples = queries.samples.filter((s) => s.route === route);
    const positive = samples.filter((s) => !withoutEvidence.has(s.id));
    const absent = samples.filter((s) => withoutEvidence.has(s.id));
    const recall = (key) =>
      positive.filter((s) => s[key]).length + "/" + positive.length;
    return {
      route,
      profile,
      reached: recall("evidenceReached"),
      verbatim: recall("evidenceVerbatim"),
      absentFP: absent.reduce((n, s) => n + s.falsePositives, 0),
      MRR: positive.length
        ? +(
            positive.reduce((n, s) => n + (s.rank ? 1 / s.rank : 0), 0) /
            positive.length
          ).toFixed(3)
        : 0,
      continuations: samples.filter((s) => s.continuation).length,
      noise: samples.reduce((n, s) => n + s.unrelatedUtterances, 0),
      foreignMentions: samples.reduce((n, s) => n + s.foreignMentions, 0),
      ms: +median(samples.map((s) => s.ms)).toFixed(2),
      IPC: median(samples.map((s) => s.worker.length)),
      args: median(samples.map((s) => s.argumentTokens)),
      response: median(samples.map((s) => s.responseTokens)),
    };
  });
  const misses = queries.samples
    .filter((s) =>
      withoutEvidence.has(s.id) ? s.falsePositives : !s.evidenceVerbatim,
    )
    .map((s) => ({
      profile,
      route: s.route,
      id: s.id,
      result: s.falsePositives
        ? "false positive"
        : s.evidenceReached
          ? "via Claim"
          : "miss",
    }));
  return { graph, rows, misses, positionDetails: checks.positionDetails };
}

export function report(dir) {
  const results = [];
  for (const profile of profiles) {
    const folder = join(dir, profile);
    if (!existsSync(folder)) continue;
    const load = (name) =>
      JSON.parse(readFileSync(join(folder, name + ".json"), "utf8"));
    const data = {
      meta: load("meta"),
      knowledge: load("knowledge"),
      queries: load("queries"),
    };
    validate(data, profile);
    results.push(summarize(data));
  }
  assert.ok(results.length, "No benchmark profiles in " + dir);
  return results;
}

if (import.meta.main) {
  const args = process.argv.slice(2);
  const dirs = args.filter((arg) => arg !== "--details");
  assert.ok(
    dirs.length <= 1 && !dirs[0]?.startsWith("-"),
    "Usage: node benchmarks/report.mjs [dir] [--details]",
  );
  const results = report(dirs[0] ?? join(import.meta.dirname, "results"));
  console.table(results.map((r) => r.graph));
  console.log(
    "absentFP counts initial candidates or records. Noise counts unrelated utterances. foreignMentions counts distinct distractor keywords per task. Medians cover ms, Worker IPC calls and o200k tokens.",
  );
  console.table(
    results
      .flatMap((r) => r.rows)
      .sort((a, b) => a.route.localeCompare(b.route)),
  );
  if (args.includes("--details")) {
    console.table(results.flatMap((r) => r.misses));
    console.table(
      results.flatMap((r) =>
        r.positionDetails
          .filter((d) => !d.passed)
          .map((d) => ({
            profile: r.graph.profile,
            utterance: d.utterance,
            expected: d.expected.join(", "),
            actual: d.actual.join(", ") || "none",
          })),
      ),
    );
  }
}
