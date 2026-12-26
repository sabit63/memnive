import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import Ajv2020 from "ajv/dist/2020.js";
import { MemoryAccessSchema, adminOperationSchemas } from "../dist/index.js";
import { MemoryWriteInputSchema } from "../dist/mcp-memory.js";

await test("knownAt and observedAt compare the instant with the UTC epoch", () => {
  const id = "01900000-0000-4000-8000-000000000001";
  const ajv = new Ajv2020({ strict: true, validateFormats: false });
  const validators = Object.fromEntries(
    ["read", "write", "admin"].map((tool) => {
      const path = new URL(
        `../generated/mcp/memory-${tool}.contract.v1.json`,
        import.meta.url,
      );
      return [
        tool,
        ajv.compile(JSON.parse(readFileSync(path, "utf8")).inputSchema),
      ];
    }),
  );
  const checks = [
    [validators.read, (at) => ({ action: "remembered", knownAt: at })],
    [
      validators.write,
      (at) => ({ action: "remember", content: "x", observedAt: at }),
    ],
    [validators.admin, (at) => ({ action: "export", ids: [id], knownAt: at })],
    ...["claim", "topic"].map((kind) => [
      validators.admin,
      (at) => ({
        action: "memory.forget",
        mode: "preview",
        targets: [{ ref: { kind, id, knownAt: at } }],
      }),
    ]),
  ];

  function check(at) {
    const expected = Date.parse(at) >= 0;
    for (const [validate, input] of checks) {
      const args = input(at);
      assert.equal(validate(args), expected, JSON.stringify(args));
    }
  }

  for (const at of [
    "0000-01-01T23:59:59-23:59",
    "1969-12-30T23:59:59-23:59",
    "1969-12-31T23:59:59.999999999Z",
    "1970-01-01T00:00:00Z",
    "1970-01-02T00:00:00+23:59",
    "1971-01-01T00:00:00Z",
    "1999-01-01T00:00:00Z",
    "9999-12-31T00:00:00Z",
  ])
    check(at);
  const hm = (minutes) =>
    [Math.floor(minutes / 60), minutes % 60]
      .map((value) => String(value).padStart(2, "0"))
      .join(":");
  for (const offset of [
    0,
    1,
    9,
    10,
    59,
    60,
    61,
    9 * 60 + 59,
    10 * 60,
    12 * 60 + 34,
    19 * 60,
    20 * 60,
    23 * 60 + 59,
  ]) {
    for (const delta of [-1, 0, 1]) {
      for (const [day, sign, local] of [
        ["1970-01-01", "+", offset + delta],
        ["1969-12-31", "-", 1440 - offset + delta],
      ]) {
        if (local >= 0 && local < 1440)
          check(`${day}T${hm(local)}:59.999999999${sign}${hm(offset)}`);
      }
    }
  }
});

await test("hello permissions and MCP tool arguments count Unicode code points", () => {
  for (const [length, valid] of [
    [64, true],
    [65, false],
  ]) {
    const name = "🙂".repeat(length);
    assert.equal(
      MemoryAccessSchema.safeParse({
        readScopes: [name],
        writeScopes: [name],
        writeScope: name,
      }).success,
      valid,
    );
    assert.equal(
      MemoryWriteInputSchema.safeParse({
        action: "remember",
        content: "x",
        scope: name,
      }).success,
      valid,
    );
  }
});

await test("backup creation and credential availability accept only public fields", () => {
  const create = adminOperationSchemas["admin.backup.create"].input;
  assert.equal(create.safeParse({ kind: "manual" }).success, true);
  assert.equal(create.safeParse({ kind: "pre-restore" }).success, false);
  const check = adminOperationSchemas["admin.provider.credential.check"].output;
  assert.equal(check.safeParse({ state: "available" }).success, true);
  assert.equal(
    check.safeParse({ state: "available", maskedValue: "***" }).success,
    false,
  );
});
