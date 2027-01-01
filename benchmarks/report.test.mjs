import assert from "node:assert/strict";
import {
  appendFileSync,
  mkdirSync,
  mkdtempSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { amendment, corpus, tasks } from "./corpus.mjs";
import {
  claimIndex,
  graphChecks,
  corpusSha256,
  followUp,
  knowledgeCounts,
  models,
  otherTopics,
  profiles,
  report,
  routes,
  score,
  summarize,
  validate,
} from "./report.mjs";
import {
  batches,
  check,
  configure,
  dumpKnowledge,
  idle,
  measure,
  nextPage,
  pages,
  parseClaim,
} from "./run.mjs";

function temp(t) {
  const dir = mkdtempSync(join(tmpdir(), "mn105-test-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}
const task = (id) => tasks.find((t) => t.id === id);
const tea = task("tea");
const [usual, exception] = tea.evidence;
const outside = task("hotel").evidence[0];
const memory = "m_" + "a".repeat(32);
const claim = "c_" + "b".repeat(32) + "_1000";
const topic = "t_" + "c".repeat(32) + "_1000";
const entity = "e_" + "d".repeat(32) + "_1000";
const reference = (r) => "Ref: `" + r + "`";
const quote = (s) => "> " + s;
const section = (heading, ref, ...bodies) =>
  ["## 1. " + heading, reference(ref), ...bodies.map(quote)].join("\n");
const end = "\n\nComplete. No further content.\n";
const cursor = (action, token = "next") =>
  "\n```json\n" +
  JSON.stringify({
    name: "memory_read",
    arguments: { action, cursor: token },
  }) +
  "\n```\n";
const response = (text, isError = false) => ({
  content: [{ type: "text", text }],
  isError,
});
const fake = (handler) => ({
  callTool({ name, arguments: args }) {
    assert.equal(name, "memory_read");
    return response(handler(args));
  },
});

test("named tasks preserve eight areas, evidence, sources and both import batches", () => {
  assert.equal(new Set(corpus.map((t) => t.id)).size, corpus.length);
  assert.deepEqual(
    tasks.map((t) => t.id),
    [
      "tea",
      "hotel",
      "draft",
      "study",
      "change",
      "uncertain",
      "absent",
      "absent-travel",
      "absent-setting",
      "absent-sql",
      "resume",
      "rejection",
      "correction",
      "handoff",
      "already",
      "stale",
      "sql-resume",
      "sql-rejection",
      "sql-handoff",
    ],
  );
  assert.equal(new Set(tasks.map((t) => t.area)).size, 8);
  assert.equal(routes(task("tea")).paraphraseSearch.query, "お茶に入れる甘味");
  assert.equal(Object.keys(routes(task("tea"))).length, 8);
  assert.deepEqual(
    tasks.filter((t) => t.source === "claude-code").map((t) => t.id),
    ["draft", "handoff", "sql-handoff"],
  );
  for (const t of tasks) {
    assert.ok(t.query && t.prompt && t.expect && t.foreign.length);
    assert.equal(t.evidence.length === 0, t.area === "履歴なし");
    assert.equal(t.history.length === 0, t.area === "履歴なし");
    const allowed = t.history.map(([, s]) => s);
    if (t.id === "change") allowed.push(amendment);
    for (const s of t.evidence) assert.ok(s && allowed.includes(s));
  }
  assert.deepEqual(
    corpus.filter((c) => c.importedLater).map((c) => c.id),
    ["later"],
  );
  assert.equal(task("change").evidence.at(-1), amendment);
  const [first, last] = batches();
  assert.equal(first.length, 34);
  assert.equal(new Set(first.map((r) => r.conversationId)).size, 16);
  assert.equal(
    new Set([...first, ...last].map((r) => r.attributes.inputId)).size,
    35,
  );
  assert.ok(!first.some((r) => r.body === amendment));
  assert.deepEqual(
    last.map((r) => r.body),
    [amendment],
  );
  assert.ok(!first.some((r) => r.conversationId === last[0].conversationId));
});

test("score requires all exact utterances and distinguishes Claim links from quoted text", () => {
  const claims = claimIndex([{ ref: claim, sources: [exception, outside] }]);
  const text = [
    section("Claim", claim.replace("_1000", "_2000"), exception),
    section("Memory", memory, usual),
  ].join("\n");
  assert.deepEqual(score(tea, [{ text }], claims), {
    evidenceReached: true,
    evidenceVerbatim: false,
    unrelatedUtterances: 1,
    foreignMentions: 0,
    falsePositives: 0,
    rank: 1,
    continuation: false,
  });
  assert.ok(
    score(
      tea,
      [{ text }, { text: section("Memory evidence", memory, exception) }],
      claims,
    ).evidenceVerbatim,
  );
  assert.ok(
    !score(
      tea,
      [
        {
          args: { query: exception },
          text: section("Memory", memory, usual) + "\n" + exception,
        },
      ],
      claims,
    ).evidenceReached,
  );
  assert.ok(
    !score(
      tea,
      [{ text: section("Memory", memory, usual, exception.slice(0, -1)) }],
      claims,
    ).evidenceReached,
  );
  assert.ok(
    score(
      tea,
      [
        {
          text:
            "## 1. Conversation\n> First: " + usual + "\n> Last: " + exception,
        },
      ],
      claims,
    ).evidenceVerbatim,
  );
  assert.throws(() => score(tea, [{ text }], new Map()), /Missing Claim/u);
});

test("generated and unsectioned quotes cannot supply verbatim evidence", () => {
  const claims = claimIndex([{ ref: claim, sources: tea.evidence }]);
  for (const text of [
    section("Claim (continued)", claim, usual, exception),
    section("Topic", topic, usual, exception),
    section("Entity", entity, usual, exception),
    tea.evidence.map(quote).join("\n"),
  ]) {
    const result = score(tea, [{ text }], claims);
    assert.equal(result.evidenceReached, text.includes(claim));
    assert.equal(result.evidenceVerbatim, false);
  }
});

test("otherTopics counts distinct foreign utterances and excludes nonessential turns and the amendment", () => {
  assert.equal(
    otherTopics(task("change"), [amendment, usual, usual, outside, "fragment"]),
    2,
  );
  assert.equal(
    otherTopics(
      task("hotel"),
      task("hotel").history.map(([, s]) => s),
    ),
    0,
  );
  const absent = (text) => score(task("absent"), [{ text }], new Map());
  assert.equal(absent("No records on this page." + end).falsePositives, 0);
  assert.equal(absent(end).evidenceReached, false);
  assert.equal(absent(reference(entity)).falsePositives, 1);
  assert.equal(
    absent(section("Memory", memory, outside)).unrelatedUtterances,
    1,
  );
});

test("absent counts the initial candidates and foreign keywords are distinct from noise", () => {
  const first = section("Topic", topic, "風待館と白波荘");
  const next = section("Memory", memory, outside);
  const result = score(
    task("absent"),
    [{ text: "Candidates: 5\n" + first }, { text: next + "\n> 白波荘" }],
    new Map(),
  );
  assert.equal(result.falsePositives, 5);
  assert.equal(result.foreignMentions, 3);
  assert.equal(result.unrelatedUtterances, 1);
  assert.equal(
    score(task("absent"), [{ text: first + "\n" + next }], new Map())
      .falsePositives,
    2,
  );
});

test("rank counts the first evidence carrying record and records a continuation without reading it", () => {
  const text = [
    section("Memory", memory, outside),
    section("Memory", memory, usual, exception),
    '```json\n{"name":"memory_read","arguments":{"cursor":"next"}}\n```',
  ].join("\n");
  const value = score(tea, [{ text }], new Map());
  assert.equal(value.rank, 2);
  assert.equal(value.continuation, true);
  assert.equal(value.evidenceReached, true);
});

test("graph checks count absent internal handles, speaker entities and required Positions", () => {
  const utterance = "富山の宿は風待館を三泊で予約しました。";
  const sample = {
    claims: [
      {
        ref: claim,
        text: "## 1. Claim\n> Claim with c1",
        sources: [utterance],
        position: "performed",
      },
    ],
    topics: [{ ref: topic, text: "## 1. Topic\n> Topic mentions m2" }],
    entities: [
      { ref: entity, text: "## 1. Entity\n> assistant\n> The speaker" },
      { ref: entity, text: "## 2. Entity\n> 話者（user）" },
      { ref: entity, text: "## 3. Entity\n> ユーザーの紅茶" },
    ],
  };
  const checked = graphChecks(sample);
  assert.equal(checked.handleLeaks, 2);
  assert.equal(checked.speakerEntities, 2);
  assert.equal(
    checked.positionDetails.find((d) => d.utterance === utterance).passed,
    true,
  );
  const empty = graphChecks({ claims: [], topics: [], entities: [] });
  assert.equal(empty.positionChecks, "—");
  assert.deepEqual(empty.positionDetails, []);
});

test("verification follows the first actionable hit without treating metadata or Topic links as hits", () => {
  assert.deepEqual(
    followUp(
      [reference(topic), reference(claim), reference(memory)].join("\n"),
    ),
    { action: "sources", ref: claim },
  );
  assert.deepEqual(followUp(reference(memory) + "\n" + reference(claim)), {
    action: "context",
    ref: memory,
  });
  assert.equal(
    followUp(reference(entity) + "\n> - " + claim + "\n> " + reference(memory)),
    undefined,
  );
});

test("pagination checks tool, action, completion and repeated cursors", async () => {
  assert.equal(nextPage(end), null);
  assert.equal(
    nextPage(
      "Top 20 of 42 candidates shown. Narrow the query or raise limit.\n",
    ),
    null,
  );
  assert.deepEqual(nextPage(cursor("find")), {
    action: "find",
    cursor: "next",
  });
  assert.throws(() => nextPage("truncated"), /Incomplete/u);
  assert.throws(() => nextPage(cursor("get", "")), /Missing cursor/u);
  assert.throws(() =>
    nextPage(cursor("get").replace("memory_read", "memory_write")),
  );
  await assert.rejects(
    pages(
      fake(() => cursor("find")),
      { action: "get" },
    ),
  );
  await assert.rejects(
    pages(
      fake(() => cursor("get")),
      { action: "get" },
    ),
    /Repeated cursor/u,
  );
});

test("dump follows paginated find/get/sources, joins split spans and parses Position and Validity", async () => {
  const meta = "Position: `withdrawn`\nValidity: [unknown, unbounded)";
  assert.deepEqual(parseClaim(meta), {
    position: "withdrawn",
    validity: "[unknown, unbounded)",
  });
  assert.equal(
    parseClaim("Position: proposed\nValidity: [a, b)").position,
    "proposed",
  );
  assert.equal(parseClaim("> " + meta).position, null);
  assert.throws(
    () => parseClaim("Position: approved"),
    /Missing Claim validity/u,
  );
  const client = fake(({ action, kinds, ref, cursor: token }) => {
    if (action === "find") {
      if (token) return reference(claim) + end;
      if (kinds[0] === "claim") return cursor("find");
      return reference(kinds[0] === "topic" ? topic : entity) + end;
    }
    if (action === "get")
      return (
        reference(token ? claim : ref) +
        "\n" +
        (ref === claim && !token ? meta + cursor("get") : quote("detail") + end)
      );
    assert.equal(action, "sources");
    return token
      ? "## 1. Memory evidence (continued)\n> " +
          usual.slice(2) +
          "\n## 2. Memory evidence\n> " +
          exception +
          end
      : "## 1. Memory evidence\n> " + usual.slice(0, 2) + cursor("sources");
  });
  const graph = await dumpKnowledge(client);
  assert.deepEqual(knowledgeCounts(graph), {
    claims: 1,
    topics: 1,
    entities: 1,
  });
  assert.deepEqual(graph.claims[0].sources, tea.evidence);
  assert.equal(graph.claims[0].position, "withdrawn");
  assert.ok(graph.claims[0].text.includes("detail"));
  assert.equal(graph.calls.length, 10);
});

test("idle polling waits for vectors and running work, tolerates only disabled lexical queues", () => {
  const item = { pending: { count: 0 }, running: false };
  const blocked = (code) => ({ ...item, blocked: { code } });
  assert.equal(idle([{ ...item, kind: "llm" }], ["llm"]), true);
  assert.equal(idle([{ ...item, kind: "llm", running: true }], ["llm"]), false);
  assert.equal(idle([{ kind: "llm", pending: { count: 1 } }], ["llm"]), false);
  assert.equal(
    idle([{ ...blocked("VECTORS_PENDING"), kind: "vector" }], ["vector"]),
    false,
  );
  assert.throws(
    () =>
      idle(
        [
          { ...blocked("VECTORS_PENDING"), kind: "vector" },
          { ...blocked("PAUSED"), kind: "llm" },
        ],
        ["vector", "llm"],
      ),
    /PAUSED/u,
  );
  const denied = { ...blocked("SCOPE_PERMISSION_REQUIRED"), kind: "llm" };
  assert.equal(idle([denied], []), true);
  const waiting = { ...denied, pending: { count: 1 } };
  assert.equal(idle([waiting], ["vector"]), true);
  assert.throws(() => idle([waiting], ["llm"]), /SCOPE_PERMISSION_REQUIRED/u);
  assert.throws(
    () => idle([{ ...waiting, running: true }], []),
    /SCOPE_PERMISSION_REQUIRED/u,
  );
});

test("provider setup uses production model defaults and tests both providers before import", () => {
  for (const profile of profiles) {
    const commands = [];
    const cli = (...args) => {
      commands.push(args);
      if (args[2] === "ls")
        return { items: [{ scopeId: "log", logOf: "bench" }] };
      if (args[1] === "test") return { status: "passed" };
    };
    configure(cli, profile, {
      generationModel: models[profile],
      vectorModel: "test-vector",
      vectorDimensions: 1024,
      vectorMaxChars: 1500,
    });
    const providers = commands.filter((c) => c[0] === "provider");
    assert.equal(
      commands.some(
        (c) => c.join(" ") === "config set queryVectorCache false --yes",
      ),
      profile !== "lexical",
    );
    assert.ok(
      commands.some(
        (c) => c.slice(0, 4).join(" ") === "config set waitHours 0",
      ),
    );
    if (profile === "lexical") assert.equal(providers.length, 0);
    else if (profile === "vector") {
      assert.deepEqual(
        providers.map((c) => c[1]),
        ["add", "select", "test"],
      );
      assert.equal(
        commands.some((c) => c.includes("--generation")),
        false,
      );
    } else {
      assert.deepEqual(providers[0], [
        "provider",
        "add",
        "--generation",
        "--provider-id",
        profile,
        "--model",
        models[profile],
        "--yes",
      ]);
      assert.deepEqual(
        providers.filter((c) => c[1] === "test").map((c) => c[2]),
        [profile, "embedding"],
      );
    }
  }
});

test("invariant transcript includes both snapshots, scoped denial, Unicode round-trip and stale cursor rejection", async () => {
  const cutoff = "2026-01-01T00:00:00Z";
  const reader = {
    callTool({ arguments: args }) {
      if (args.scopes) return response("denied", true);
      if (args.action === "get") return response("No readable record." + end);
      if (args.knownAt) assert.equal(args.knownAt, cutoff);
      if (args.conversationOf) assert.equal(args.conversationOf, memory);
      return response(
        "## 1. Memory\n" +
          reference(memory) +
          "\n" +
          quote(task("change").evidence[0]) +
          (args.knownAt || args.conversationOf ? "" : "\n" + quote(amendment)) +
          end,
      );
    },
  };
  let content,
    forgotten = false;
  const writer = {
    callTool({ name, arguments: args }) {
      if (name === "memory_write") {
        content = Array.from(args.content);
        return { ...response("ok"), structuredContent: { ref: memory } };
      }
      if (name === "memory_forget") {
        if (args.action === "preview")
          return {
            ...response("ok"),
            structuredContent: {
              nextCalls: [{ arguments: { action: "confirm" } }],
            },
          };
        assert.equal(args.action, "confirm");
        forgotten = true;
        return response("ok");
      }
      if (forgotten)
        return args.cursor
          ? response("SEARCH_CHANGED", true)
          : response("No readable record." + end);
      return response(
        args.cursor
          ? quote(content.slice(950).join("")) + end
          : quote(content.slice(0, 950).join("")) + cursor("get"),
      );
    },
  };
  const { invariants, invariantCalls } = await check(reader, cutoff, (_, fn) =>
    fn(writer),
  );
  assert.deepEqual(Object.values(invariants), [true, true, true, true]);
  assert.equal(invariantCalls.at(-1).text, "SEARCH_CHANGED");
  assert.equal(invariantCalls.length, 9);
});

async function fixture(dir, profile) {
  const semantic = profile !== "lexical";
  const generated = !!models[profile];
  const knowledge = {
    generationUsage: {
      items: generated
        ? [
            {
              calls: 2,
              durationMs: 60,
              inputTokens: 100,
              outputTokens: 50,
              cachedInputTokens: 20,
              reasoningOutputTokens: 8,
              completed: true,
            },
            {
              calls: 1,
              durationMs: 30,
              inputTokens: 20,
              outputTokens: 10,
              cachedInputTokens: 5,
              reasoningOutputTokens: 2,
              completed: false,
            },
          ]
        : [],
    },
    claims: generated
      ? [
          {
            ref: claim,
            text: reference(claim),
            position: "approved",
            validity: "[unknown, unknown)",
            sources: tea.evidence,
          },
        ]
      : [],
    topics: [],
    entities: [],
  };
  const methods = join(dir, "methods");
  const client = fake(({ action, query }) => {
    appendFileSync(methods, "memory." + action + "\n");
    if (action === "sources" || action === "context")
      return section("Memory evidence", memory, ...tea.evidence) + end;
    const header =
      action === "search"
        ? "Semantic search: " + (semantic ? "available" : "disabled") + "\n"
        : "";
    if (query === tea.query)
      return (
        header +
        (generated
          ? section("Claim", claim, ...tea.evidence)
          : section("Memory", memory, usual)) +
        end
      );
    if (query === task("absent").query && profile === "haiku")
      return header + section("Memory", memory, outside) + end;
    return header + "No records on this page." + end;
  });
  const samples = await measure(
    client,
    methods,
    () => 10,
    claimIndex(knowledge.claims),
  );
  for (const [i, s] of samples.entries()) {
    s.calls[0].ms = Math.floor(i / 7);
    if (s.calls[1]) s.calls[1].ms = 1;
    s.ms = s.calls.reduce((n, c) => n + c.ms, 0);
  }
  const meta = {
    profile,
    started: "2026-01-01T00:00:00Z",
    cutoff: "2026-01-01T00:00:01Z",
    indexingMs: 100,
    ...(semantic && { queryVectorCache: false }),
    revision: "a".repeat(40),
    core: "b".repeat(40),
    node: process.version,
    binarySha256: "c".repeat(64),
    corpusSha256,
    provider: semantic
      ? {
          generationModel: models[profile],
          vectorModel: "test",
          vectorDimensions: 1024,
          vectorMaxChars: 1500,
        }
      : "lexical-only",
    knowledgeCounts: knowledgeCounts(knowledge),
    definitions: {
      instructions: 1,
      readDefinition: 2,
      readDescription: 1,
      allDefinitions: 3,
    },
  };
  const queries = {
    samples,
    invariants: {
      knownAt: true,
      conversationOf: true,
      scopeDenied: true,
      paginationAndForget: true,
    },
  };
  return { meta, knowledge, queries };
}

test("offline report compares available profiles, full route costs, misses, false positives and medians", async (t) => {
  const dir = temp(t);
  assert.throws(() => report(dir), /No benchmark profiles/u);
  for (const profile of profiles) {
    const data = await fixture(dir, profile);
    const folder = join(dir, profile);
    mkdirSync(folder);
    for (const [name, value] of Object.entries(data))
      writeFileSync(join(folder, name + ".json"), JSON.stringify(value));
    if (profile === "lexical") assert.equal(report(dir).length, 1);
  }
  const [lexical, vector, luna, haiku] = report(dir);
  assert.equal(lexical.rows.length, 8);
  assert.equal(lexical.rows[0].reached, "0/15");
  assert.equal(lexical.rows.at(-1).verbatim, "1/15");
  assert.equal(luna.rows[0].reached, "1/15");
  assert.equal(luna.rows[0].verbatim, "0/15");
  assert.equal(luna.rows[0].ms, 10);
  assert.equal(luna.rows[0].response, 10);
  assert.equal(luna.rows[0].IPC, 1);
  assert.equal(luna.graph.positions, "approved=1");
  assert.equal(luna.misses[0].result, "via Claim");
  assert.equal(lexical.graph.generationCalls, 0);
  assert.equal(vector.graph.generationCalls, 0);
  assert.equal(luna.graph.generationCalls, 3);
  assert.equal(luna.graph.generationMs, 90);
  assert.equal(luna.graph.inputTokens, 120);
  assert.equal(luna.graph.outputTokens, 60);
  assert.equal(luna.graph.totalTokens, 180);
  assert.equal(luna.graph.cachedTokens, 25);
  assert.equal(luna.graph.reasoningTokens, 10);
  assert.equal(haiku.rows[0].absentFP, 1);
  assert.equal(haiku.rows[0].noise, 1);
  assert.equal(haiku.rows[0].foreignMentions, 2);
  assert.equal(haiku.rows[1].absentFP, 0);
});

test("absentFP sums initial candidates across every evidence-free task", async (t) => {
  const data = await fixture(temp(t), "lexical");
  for (const sample of data.queries.samples) {
    if (!tasks.find((task) => task.id === sample.id).evidence.length) {
      sample.calls[0].text = "Candidates: 3\nNo records on this page." + end;
      sample.falsePositives = 3;
    }
  }
  assert.equal(summarize(data).rows[0].absentFP, 12);
});

test("MRR averages reciprocal ranks over tasks with evidence and counts continuations", async (t) => {
  const data = await fixture(temp(t), "lexical");
  const samples = data.queries.samples.filter(
    (s) => s.route === "defaultSearch",
  );
  const withEvidence = samples.filter(
    (s) => tasks.find((task) => task.id === s.id).evidence.length,
  );
  for (const sample of samples) sample.continuation = false;
  for (const sample of withEvidence) sample.rank = 2;
  withEvidence[0].rank = null;
  samples[0].continuation = samples[1].continuation = true;
  const row = summarize(data).rows.find((r) => r.route === "defaultSearch");
  assert.equal(withEvidence.length, 15);
  assert.equal(row.MRR, 0.467);
  assert.equal(row.continuations, 2);
});

test("missing reasoning counts are not reported as zero", async (t) => {
  const data = await fixture(temp(t), "haiku");
  delete data.knowledge.generationUsage.items[0].reasoningOutputTokens;
  validate(data, "haiku");
  assert.equal(summarize(data).graph.reasoningTokens, "—");
});

test("a Claim with no Position validates and aggregates under none", async (t) => {
  const data = await fixture(temp(t), "luna");
  Object.assign(
    data.knowledge.claims[0],
    parseClaim("Validity: [unknown, unknown)"),
  );
  assert.equal(data.knowledge.claims[0].position, null);
  validate(data, "luna");
  assert.equal(summarize(data).graph.positions, "none=1");
});

test("each search route must report the profile's semantic status on its first call", async (t) => {
  for (const profile of profiles) {
    const data = await fixture(temp(t), profile);
    validate(data, profile);
    const searches = data.queries.samples.filter(
      (s) => s.id === "tea" && s.calls[0].args.action === "search",
    );
    assert.equal(searches.length, 6);
    for (const { calls } of searches) {
      const original = calls[0].text;
      for (const status of [
        "",
        "Semantic search: unavailable",
        profile === "lexical"
          ? "Semantic search: available"
          : "Semantic search: disabled",
      ]) {
        calls[0].text = original.replace(/^Semantic search: .+$/mu, status);
        assert.throws(() => validate(data, profile), /semantic search/u);
      }
      calls[0].text = original;
    }
  }
});

test("Claim counts must agree with the profile even when metadata matches", async (t) => {
  const dir = temp(t);
  const { knowledge } = await fixture(dir, "luna");
  for (const profile of profiles) {
    const data = await fixture(dir, profile);
    data.knowledge.claims = models[profile] ? [] : knowledge.claims;
    data.meta.knowledgeCounts = knowledgeCounts(data.knowledge);
    assert.throws(() => validate(data, profile), /Claims/u);
  }
});

test("a profile without a generation model keeps no knowledge and no generation usage", async (t) => {
  const dir = temp(t);
  const { knowledge } = await fixture(dir, "luna");
  for (const profile of profiles.filter((p) => !models[p])) {
    const withTopic = await fixture(dir, profile);
    withTopic.knowledge.topics = [{ ref: topic, text: "## 1. Topic\n> Tea" }];
    withTopic.meta.knowledgeCounts = knowledgeCounts(withTopic.knowledge);
    assert.throws(() => validate(withTopic, profile), /Unexpected knowledge/u);
    const withUsage = await fixture(dir, profile);
    withUsage.knowledge.generationUsage = knowledge.generationUsage;
    assert.throws(
      () => validate(withUsage, profile),
      /Unexpected generation usage/u,
    );
  }
});

test("offline verification rejects hash, invariant, graph, sample, call and score corruption", async (t) => {
  const data = await fixture(temp(t), "luna");
  assert.equal(data.queries.samples.length, 152);
  const two = data.queries.samples.find(
    (s) => s.id === "tea" && s.route === "searchThenSources",
  );
  assert.deepEqual(two.worker, ["memory.search", "memory.sources"]);
  assert.equal(two.responseTokens, 20);
  assert.equal(two.argumentTokens, 20);
  for (const [index, mutate] of [
    (d) => (d.meta.corpusSha256 = "stale"),
    (d) => (d.meta.queryVectorCache = true),
    (d) => (d.knowledge.generationUsage.items[0].calls = -1),
    (d) => (d.queries.invariants.knownAt = false),
    (d) => d.knowledge.claims.pop(),
    (d) => (d.knowledge.claims[0].position = "invalid"),
    (d) => (d.knowledge.claims[0].sources = []),
    (d) => d.queries.samples.pop(),
    (d) => d.queries.samples.push(d.queries.samples[0]),
    (d) => (d.queries.samples[0].calls[0].args.query = "wrong"),
    (d) => (d.queries.samples[0].calls[0].isError = true),
    (d) => (d.queries.samples[0].calls[0].text = ""),
    (d) => (d.queries.samples[0].evidenceReached = false),
    (d) => (d.queries.samples[0].rank = 2),
    (d) =>
      (d.queries.samples[0].continuation = !d.queries.samples[0].continuation),
    (d) => (d.queries.samples[0].foreignMentions = 5),
    (d) => (d.queries.samples[0].falsePositives = 1),
    (d) =>
      (d.queries.samples.find(
        (s) => s.id === "tea" && s.route === "searchThenSources",
      ).responseTokens = 10),
  ].entries()) {
    const copy = structuredClone(data);
    mutate(copy);
    assert.throws(
      () => validate(copy, "luna"),
      assert.AssertionError,
      "mutation " + index,
    );
  }
});
