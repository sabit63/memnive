import assert from "node:assert/strict";
import test from "node:test";
import { contractRegistry } from "../../contracts/dist/registry.js";

const id = "01234567-89ab-4def-8abc-0123456789ab";
const at = "2020-01-01T00:00:00Z";
const scopeId = "b1234567-89ab-4def-8abc-0123456789ab";
const attributes = { inputId: id, savedAt: at, savedTimeZone: "Asia/Tokyo" };
const memory = { kind: "memory", id };
const claim = { kind: "claim", id };
const topic = { kind: "topic", id };
const entity = { kind: "entity", id };
const evidence = { inputId: id, startChar: 1, endChar: 3 };
const excerpt = {
  text: "🧩a",
  start: 1,
  end: 3,
  total: 5,
  omittedBefore: true,
  omittedAfter: true,
};
const claimView = {
  id,
  text: "Claim",
  validFrom: {
    kind: "absolute",
    value: "2020-01-01",
    basis: 0,
    resolvedAt: at,
  },
  validTo: { kind: "unbounded" },
  occurred: {
    from: { kind: "relative", basis: 0, offsetDays: -2 },
    to: { kind: "unknown" },
  },
  evidence: [evidence],
  knownFrom: at,
};

function check(operation, key, accepted, rejected) {
  const schema = contractRegistry.find(
    (entry) => entry.operationId === operation,
  )[key];
  for (const [values, expected] of [
    [accepted, true],
    [rejected, false],
  ]) {
    for (const value of values) {
      assert.equal(
        schema.safeParse(value).success,
        expected,
        `${operation}: ${JSON.stringify(value)}`,
      );
    }
  }
}

test("Search needs words and exposes Core filters without Worker paging or vectors", () => {
  const query = { query: "needle" };
  check(
    "memory.search",
    "inputSchema",
    [
      query,
      { ...query, conversationOf: id },
      {
        ...query,
        scopes: [scopeId],
        knownAt: at,
        knownSince: "2019-12-31T00:00:00Z",
        ranking: { recency: "recorded", nearTime: at },
        limit: 100,
        period: { from: at },
        scope: {
          kinds: ["claim"],
          includeRepresented: true,
        },
        conditions: {
          validity: {
            kind: "period",
            range: { from: at, to: "2020-01-02T00:00:00Z" },
            mode: "covers",
          },
          position: "planned",
          relatedTo: { ref: { ...entity, knownAt: at } },
          appliesTo: id,
          includeUnknown: false,
        },
      },
      { ...query, ranking: { recency: "at" } },
      { ...query, ranking: { recency: "validFrom" } },
      { ...query, ranking: { recency: "expiry" } },
      { ...query, ranking: { nearTime: at } },
    ],
    [
      {},
      { query: "" },
      { ...query, conversationOf: "bad" },
      { ...query, cursor: "next" },
      { ...query, limit: 101 },
      { ...query, knownSince: "yesterday" },
      { ...query, ranking: { nearTime: "tomorrow" } },
      { ...query, ranking: { recency: "observed" } },
      { ...query, ranking: { recency: "unknown" } },
      {
        ...query,
        conditions: { relatedTo: { mode: "conversation", target: memory } },
      },
      { ...query, conditions: { relatedTo: { ref: entity } } },
      { ...query, queryVector: [0, 1] },
    ],
  );
});

test("Search hits retain scores, relations, evidence and versioned knowledge references", () => {
  const heading = {
    id,
    title: "Topic",
    category: "procedural",
    knownFrom: at,
    claims: [id],
  };
  const records = [
    { kind: "memory", attributes, excerpt },
    {
      kind: "claim",
      claim: claimView,
      topics: [heading],
      entities: [{ id, name: "Entity" }],
    },
    { kind: "topic", ...heading },
    {
      kind: "entity",
      entity: { id, name: "Entity" },
      profile: { members: [id] },
      knownFrom: at,
    },
  ];
  const hits = records.map((record) => ({
    at,
    scopeId,
    ref:
      record.kind === "memory"
        ? memory
        : { kind: record.kind, id, knownAt: at },
    record,
    lexical: 0.5,
    similarity: 0.9,
    unverified: false,
  }));
  const output = {
    hits,
    candidates: 20,
    knownAt: at,
    searchRoute: { lexical: true, semantic: "available" },
    diagnostics: [],
  };
  check(
    "memory.search",
    "outputSchema",
    [output],
    [
      { ...output, hits: [{ ...hits[1], ref: claim }] },
      { ...output, hits: [{ ...hits[0], lexical: -1 }] },
    ],
  );
});

test("Find passes Core's cursor with terms or a half-open period", () => {
  const cursor = `find:{"fingerprint":[${"12,".repeat(31)}12],"last":{"at":10,"kind":0,"row_id":1}}`;
  check(
    "memory.find",
    "inputSchema",
    [
      {
        words: "needle",
        cursor,
        knownAt: at,
        targets: { memory: true, claim: true, topic: true, entity: true },
      },
      { period: {} },
      { period: { to: at } },
    ],
    [{ cursor }, { query: "needle" }, { period: {}, cursor: "x".repeat(1025) }],
  );
  check(
    "memory.find",
    "outputSchema",
    [
      {
        hits: [
          {
            scopeId,
            at,
            ref: memory,
            record: { kind: "memory", attributes },
            excerpt,
          },
        ],
        knownAt: at,
        nextCursor: cursor,
        diagnostics: [],
      },
      {
        hits: [],
        knownAt: at,
        diagnostics: [
          { code: "KNOWLEDGE_EMPTY", values: { kinds: ["claim"] } },
        ],
      },
    ],
    [
      { hits: [], knownAt: at, nextCursor: 1, diagnostics: [] },
      { hits: [], knownAt: at },
    ],
  );
  check(
    "topic.list",
    "inputSchema",
    [{}, { words: "heading", period: { from: at }, cursor }],
    [],
  );
});

test("Get returns Core records, sources return evidence ranges, export returns original bodies", () => {
  check(
    "memory.get",
    "inputSchema",
    [
      { target: { ref: { ...claim, knownAt: at } }, scopes: [scopeId] },
      { target: memory, cursor: "position" },
    ],
    [{ cursor: "position" }],
  );
  const result = { scopeId, knownAt: at };
  for (const [ref, record] of [
    [
      memory,
      {
        kind: "memory",
        attributes,
        body: "chunk",
        bodyRange: { start: 0, end: 5, total: 300000 },
        nextCursor: "position",
      },
    ],
    [claim, { ...claim, ...claimView }],
    [
      topic,
      {
        ...topic,
        title: "Topic",
        category: "semantic",
        knownFrom: at,
        claims: [{ claimId: id, text: "Claim" }],
      },
    ],
    [
      entity,
      {
        ...entity,
        name: "Entity",
        knownFrom: at,
        profile: { members: [id] },
        claims: [{ claimId: id, isTarget: true }],
      },
    ],
  ]) {
    check(
      "memory.get",
      "outputSchema",
      [
        {
          ...result,
          ref: ref.kind === "memory" ? ref : { ...ref, knownAt: at },
          record,
        },
        { record: null },
      ],
      [{ ...result, target: ref, items: [] }],
    );
  }
  check(
    "memory.sources",
    "inputSchema",
    [{ target: claim }, { target: { ref: { ...topic, knownAt: at } } }],
    [{ target: memory }, { target: entity }],
  );
  check(
    "memory.sources",
    "outputSchema",
    [
      {
        knownAt: at,
        items: [
          {
            ...evidence,
            scopeId,
            claimId: id,
            text: "🧩a",
            total: 2,
            attributes,
          },
        ],
      },
    ],
    [
      {
        knownAt: at,
        items: [{ ...evidence, scopeId, claimId: id, text: "🧩a", attributes }],
      },
      {
        knownAt: at,
        items: [{ scopeId, claimId: id, text: "🧩a", attributes }],
      },
    ],
  );
  check(
    "memory.export",
    "outputSchema",
    [{ items: [{ scopeId, attributes, body: "whole" }] }],
    [{ items: [{ scopeId, attributes }] }],
  );
});

test("conversation reads enforce target, role selection and query limits", () => {
  check(
    "memory.context",
    "inputSchema",
    [
      { target: memory },
      {
        target: { ref: memory },
        before: 0,
        after: 50,
        knownAt: at,
        scopes: [scopeId],
      },
    ],
    [
      { target: claim },
      { target: memory, before: -1 },
      { target: memory, after: 51 },
    ],
  );
  check(
    "memory.recent",
    "inputSchema",
    [{}, { knownAt: at, conversations: 100 }, { query: "chart", limit: 1 }],
    [
      { limit: 1 },
      { scopes: [scopeId] },
      { conversations: 101 },
      { query: "" },
    ],
  );
  check(
    "memory.remembered",
    "inputSchema",
    [{}, { words: "chart", limit: 1, cursor: "next", knownAt: at }],
    [{ scopes: [scopeId] }],
  );
});

test("Related takes one target, kinds and the find page shape", () => {
  check(
    "memory.related",
    "inputSchema",
    [
      { target: memory },
      {
        target: { ref: { ...topic, knownAt: at } },
        kinds: ["claim", "claim"],
        knownAt: at,
        limit: 100,
        cursor: "related:{}",
      },
    ],
    [
      {},
      { target: memory, kinds: [] },
      {
        target: memory,
        kinds: ["memory", "claim", "topic", "entity", "claim"],
      },
      { target: memory, words: "x" },
    ],
  );
});

test("Profile list returns one Entity reference per profile", () => {
  const ref = { ...entity, knownAt: at };
  const hit = { scopeId, ref, entityName: "Orion", entities: 2, at };
  check(
    "profile.list",
    "inputSchema",
    [
      {},
      {
        scopes: [scopeId],
        words: "hunter",
        knownAt: at,
        limit: 1,
        cursor: "next",
      },
    ],
    [{ words: "" }, { entity }, { limit: 0 }, { cursor: "" }],
  );
  const page = { knownAt: at, items: [hit] };
  check(
    "profile.list",
    "outputSchema",
    [
      page,
      { ...page, items: [{ ...hit, name: "Hunter" }], nextCursor: "next" },
    ],
    [
      { ...page, items: [{ ...hit, entities: -1 }] },
      { ...page, items: [{ ...hit, name: null }] },
      { ...page, items: [{ ...hit, ref: entity }] },
      { ...page, hits: [] },
    ],
  );
});

test("Profile history returns period-bearing records around an optional Entity", () => {
  const ref = { ...entity, knownAt: at };
  check(
    "profile.history",
    "inputSchema",
    [
      {},
      { entity },
      {
        entity: { ref },
        scopes: [scopeId],
        knownAt: at,
        limit: 100,
        cursor: "next",
      },
    ],
    [{ entity: claim }, { words: "hunter" }, { limit: 101 }],
  );
  const period = { knownFrom: at };
  const present = [period];
  const profile = {
    scopeId,
    ref,
    names: [{ name: "Hunter", period: { ...period, knownTo: at } }],
    entities: [
      {
        entity: { id, name: "Orion", knownFrom: at },
        claims: [{ claimId: id, isTarget: true }],
        present,
      },
    ],
    claims: [
      {
        claim: claimView,
        others: [{ id, name: "Lyra", profileName: "Harp" }],
        present,
      },
    ],
    topics: [
      {
        topic: {
          id,
          title: "Stars",
          category: "semantic",
          knownFrom: at,
          claims: [id],
        },
        present,
      },
    ],
    nextCursor: "next",
  };
  const page = { knownAt: at, profile };
  check(
    "profile.history",
    "outputSchema",
    [page, { ...page, profile: null }],
    [
      { ...page, nextCursor: "next" },
      {
        ...page,
        profile: {
          ...profile,
          entities: [{ ...profile.entities[0], present: [] }],
        },
      },
      {
        ...page,
        profile: {
          ...profile,
          names: [{ name: "Hunter", period: { ...period, knownTo: null } }],
        },
      },
      {
        ...page,
        profile: { ...profile, claims: [{ ...profile.claims[0], other: [] }] },
      },
    ],
  );
});
