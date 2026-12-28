import assert from "node:assert/strict";
import test from "node:test";
import { MemoryAccessSchema, adminOperationSchemas } from "../dist/index.js";
import { MemoryWriteInputSchema } from "../dist/mcp-memory.js";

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
