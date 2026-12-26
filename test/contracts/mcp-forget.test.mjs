import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import Ajv2020 from "ajv/dist/2020.js";

const ajv = new Ajv2020({ strict: true, validateFormats: false });
function contract(name) {
  const path = `../../contracts/generated/mcp/memory-${name}.contract.v1.json`;
  const file = JSON.parse(readFileSync(new URL(path, import.meta.url), "utf8"));
  return {
    input: ajv.compile(file.inputSchema),
    output: ajv.compile(file.outputSchema),
  };
}
const forget = contract("forget");
const admin = contract("admin");
const id = "01900000-0000-4000-8000-000000000001";
const hex = id.replaceAll("-", "");
const memory = `m_${hex}`;
const claim = `c_${hex}_1700000000000`;
const confirmation = `1700000000000.${"a".repeat(64)}`;
const execute = {
  action: "execute",
  refs: [claim],
  scope: "work",
  confirmation,
};

function check(validate, input, accepted) {
  assert.equal(validate(input), accepted, JSON.stringify(input));
}

test("forget accepts preview and execute with the appropriate refs and confirmation", () => {
  for (const [input, valid] of [
    [{ action: "preview", refs: [memory, claim], charBudget: 1000 }, true],
    [execute, true],
    [{ ...execute, scope: undefined }, true],
    [{ ...execute, confirmation: "expired" }, false],
    [{ ...execute, charBudget: 32000 }, false],
    [{ ...execute, refs: [] }, false],
    [{ action: "preview", refs: Array(101).fill(memory) }, false],
    [{ action: "preview", refs: [`e_${hex}_1700000000000`] }, false],
    [{ action: "preview", refs: [claim], confirmation }, false],
  ])
    check(forget.input, input, valid);
});

test("forget refs and confirmations accept the epoch and reject negative times", () => {
  for (const millis of [0, -1]) {
    for (const prefix of ["c", "t"]) {
      const preview = {
        action: "preview",
        refs: [`${prefix}_${hex}_${millis}`],
      };
      check(forget.input, preview, millis === 0);
    }
    const input = { ...execute, confirmation: `${millis}.${"a".repeat(64)}` };
    check(forget.input, input, millis === 0);
  }
});

test("forget output describes an executable call or the forgotten refs", () => {
  const excerpt = {
    text: "stars",
    start: 0,
    end: 5,
    total: 10,
    omittedBefore: false,
    omittedAfter: true,
  };
  const nextCalls = [{ name: "memory_forget", arguments: execute }];
  const preview = {
    scope: "work",
    items: [{ ref: memory, excerpt }],
    notices: ["Knowledge will be rebuilt."],
    nextCalls,
  };
  for (const [output, valid] of [
    [preview, true],
    [{ forgotten: [memory] }, true],
    [{ forgotten: [claim] }, false],
    [
      { ...preview, nextCalls: [{ ...nextCalls[0], purpose: "execute" }] },
      false,
    ],
    [
      {
        ...preview,
        nextCalls: [
          { ...nextCalls[0], arguments: { ...execute, scope: undefined } },
        ],
      },
      false,
    ],
  ])
    check(forget.output, output, valid);
});

test("admin keeps the Worker shapes and accepts only current actions", () => {
  const target = { kind: "memory", id };
  const signed = { issuedAt: "2026-01-01T00:00:00Z", hmac: "a".repeat(64) };
  for (const [input, valid] of [
    [{ action: "topic.rebuild", id, scope: id }, true],
    [{ action: "memory.forget", mode: "preview", targets: [target] }, true],
    [
      {
        action: "memory.forget",
        mode: "execute",
        scope: id,
        ids: [id],
        confirmation: signed,
      },
      true,
    ],
    [
      {
        action: "memory.forget",
        mode: "execute",
        scope: id,
        ids: [id],
        confirmation,
      },
      false,
    ],
  ])
    check(admin.input, input, valid);
  check(admin.output, { mode: "execute", ids: [id] }, true);
  check(admin.output, { deletedTopics: 1 }, true);
});
