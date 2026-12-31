import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import Ajv2020 from "ajv/dist/2020.js";

function checkSchema(name) {
  const path = `../../contracts/generated/mcp/memory-${name}.contract.v1.json`;
  const contract = JSON.parse(
    readFileSync(new URL(path, import.meta.url), "utf8"),
  );
  const validate = new Ajv2020({
    strict: true,
    validateFormats: false,
  }).compile(contract.inputSchema);
  return (input, expected) => {
    assert.equal(validate(input), expected, JSON.stringify(input));
  };
}

const check = checkSchema("read");
const write = checkSchema("write");
const id = "01900000000040008000000000000001";
const memory = `m_${id}`;
const entity = `e_${id}_1700000000000`;
const claim = `c_${id}_1700000000000`;
const topic = `t_${id}_1700000000000`;
const from = "2026-01-01T00:00:00Z";
const to = "2026-02-01T00:00:00Z";

test("current preset is available only on initial searches across transports", () => {
  for (const validate of [
    check,
    checkSchema("read-persona"),
    checkSchema("read-http"),
  ]) {
    const search = { action: "search", query: "chart", preset: "current" };
    validate(search, true);
    validate(
      { ...search, validPeriod: { from, to }, includeRepresented: false },
      true,
    );
    validate({ ...search, preset: "latest" }, false);
    validate({ action: "recent", query: "chart", preset: "current" }, false);
  }
});

test("search requires text and accepts current filters", () => {
  check({ action: "search", query: "chart", conversationOf: memory }, true);
  check(
    { action: "search", query: "chart", timeline: true, knownAt: to },
    true,
  );
  check({ action: "search", query: "chart", timeline: "yes" }, false);
  check({ action: "search", query: "chart", conversationOf: claim }, false);
  check(
    {
      action: "search",
      query: "celestial chart",
      kinds: ["claim"],
      observedPeriod: { from },
      occurredPeriod: { from, to },
      validPeriod: { from, to, mode: "covers" },
      relatedTo: memory,
      appliesTo: entity,
      position: "planned",
      includeUnknown: false,
      includeRepresented: true,
      knownAt: to,
      knownSince: from,
      recency: "validTo",
      nearTime: to,
      limit: 20,
      scopes: ["global"],
      charBudget: 1000,
    },
    true,
  );
  check({ action: "search", query: "chart", validAt: to, scopes: [] }, true);
  for (const recency of ["observed", "recorded", "validFrom"])
    check({ action: "search", query: "chart", recency }, true);
  check({ action: "search", query: "chart", nearTime: from }, true);
  check({ action: "search", observedPeriod: { from } }, false);
  for (const fields of [
    { query: "" },
    { query: "x".repeat(2001) },
    { query: "\u0000" },
    { relatedTo: { ref: memory, mode: "relations" } },
    { appliesTo: claim },
    { observedPeriod: {} },
    { validPeriod: { from } },
    { validAt: from, validPeriod: { from, to } },
    { position: "obsolete" },
    { knownSince: "yesterday" },
    { nearTime: "tomorrow" },
    { recency: "expiry" },
    { recency: "unknown" },
  ])
    check({ action: "search", query: "chart", ...fields }, false);
});

test("find, related, get, sources and session have strict initial arguments", () => {
  for (const args of [
    { action: "find", words: "star chart", kinds: ["topic"] },
    { action: "find", observedPeriod: { to }, limit: 100 },
    { action: "related", ref: memory, knownAt: to, scopes: ["work"] },
    { action: "get", ref: entity, scopes: ["work"], charBudget: 32000 },
    { action: "sources", ref: topic },
    { action: "sources", ref: claim },
    { action: "session" },
  ])
    check(args, true);
  for (const args of [
    { action: "find", limit: 5 },
    { action: "find", words: 2 },
    { action: "get", ref: "r_saved" },
    { action: "get", ref: `c_${id}` },
    { action: "get", ref: `${memory}_0` },
    { action: "sources", ref: entity },
    { action: "sources", ref: memory },
    { action: "sources", ref: topic, query: "chart" },
    { action: "session", scopes: [] },
  ])
    check(args, false);
});

test("conversation and explicitly saved reads accept only their own filters", () => {
  for (const args of [
    {
      action: "context",
      ref: memory,
      before: 0,
      after: 50,
      scopes: ["work"],
      knownAt: to,
    },
    { action: "recent" },
    { action: "recent", conversations: 1, query: "handover", limit: 100 },
    { action: "remembered" },
    { action: "remembered", words: "rule", limit: 10, knownAt: to },
  ])
    check(args, true);
  for (const args of [
    { action: "context", ref: claim },
    { action: "context", ref: memory, before: 51 },
    { action: "recent", limit: 1 },
    { action: "recent", knownAt: to },
    { action: "recent", scopes: [] },
    { action: "recent", conversations: 0 },
    { action: "remembered", scopes: [] },
    { action: "remembered", query: "rule" },
  ])
    check(args, false);
});

test("knowledge refs accept the epoch and reject negative knownAt", () => {
  for (const millis of [0, -1]) {
    const accepted = millis === 0;
    for (const prefix of ["c", "t", "e"]) {
      const ref = `${prefix}_${id}_${millis}`;
      check({ action: "get", ref }, accepted);
      if (prefix === "e") {
        check({ action: "search", query: "chart", appliesTo: ref }, accepted);
      } else {
        check({ action: "sources", ref }, accepted);
      }
    }
  }
});

test("only the read action, cursor and optional budget can continue a page", () => {
  const cursor = `m1.${"a".repeat(16381)}`;
  for (const action of [
    "search",
    "find",
    "context",
    "recent",
    "remembered",
    "related",
    "get",
    "sources",
  ]) {
    check({ action, cursor }, true);
    if (action !== "search") continue;
    check({ action, cursor, charBudget: 1000 }, true);
    check({ action, cursor, charBudget: 999 }, false);
    check({ action, cursor, scopes: [] }, false);
    check({ action, cursor, ref: memory }, false);
    check({ action, cursor: `${cursor}a` }, false);
    check({ action, cursor: null }, false);
    check({ action, cursor: "m1.bad=" }, false);
  }
  check({ action: "search", cursor, preset: "current" }, false);
  check({ action: "search", cursor, knownSince: from }, false);
  check({ action: "search", cursor, recency: "observed" }, false);
  check({ action: "search", cursor, nearTime: to }, false);
  check({ action: "session", cursor }, false);
});

test("remember preserves its action and the current Memory fields", () => {
  write(
    {
      action: "remember",
      content: "original",
      observedAt: from,
      speaker: "user",
      source: "diary",
      scope: "work",
    },
    true,
  );
  for (const fields of [
    { action: "correct" },
    { action: "feedback" },
    { action: "session" },
    { action: undefined },
    { content: "" },
  ])
    write({ action: "remember", content: "original", ...fields }, false);
});
