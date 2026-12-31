import assert from "node:assert/strict";
import test from "node:test";
import {
  MemoryRememberInputSchema,
  MemoryRememberOutputSchema,
} from "../../contracts/dist/memory-write.js";
import { CoreErrorSchema } from "../../contracts/dist/common.js";
import {
  CaptureMemoryWriteInputSchema,
  CaptureMemoryWriteOutputSchema,
  MemoryPersonaContextInputSchema,
  PersonaContextOutputSchema,
  HttpMemoryReadInputSchema,
  HttpMemoryReadOutputSchema,
  HttpMemoryWriteInputSchema,
  MemoryReadInputSchema,
  MemoryWriteInputSchema,
  PersonaMemoryReadInputSchema,
  PersonaMemoryWriteInputSchema,
} from "../../contracts/dist/mcp-memory.js";
import { IpcErrorResponseSchema } from "../../contracts/dist/core-operations.js";

const id = "01234567-89ab-4def-8abc-0123456789ab";
const requestId = "01900000-0000-7000-8000-000000000001";

test("remember checks the UTC timestamp after applying the offset", () => {
  const valid = (occurredAt) =>
    MemoryRememberInputSchema.safeParse({ body: "hello", occurredAt }).success;
  assert.equal(valid("9999-12-31T23:59:59.999Z"), true);
  assert.equal(valid("9999-12-31T23:59:59-01:00"), false);
  assert.equal(valid("1970-01-01T00:00:00+01:00"), false);
  assert.equal(valid("1969-12-31T23:00:00-01:00"), true);
});

test("persona direction is versioned, scalar-bounded and bound to the active persona", () => {
  const version = { expectedPersonaGeneration: id, expectedStateVersion: 0 };
  const read = { action: "persona_direction" };
  const set = {
    ...version,
    action: "persona_direction_set",
    statement: "🌌".repeat(2000),
  };
  for (const [reads, writes] of [
    [PersonaMemoryReadInputSchema, PersonaMemoryWriteInputSchema],
    [HttpMemoryReadInputSchema, HttpMemoryWriteInputSchema],
  ]) {
    reads.parse(read);
    writes.parse(set);
    for (const extra of [
      { personaId: "sky" },
      { directory: "/tmp" },
      { scope: "work" },
      { scopes: ["work"] },
    ]) {
      assert.equal(reads.safeParse({ ...read, ...extra }).success, false);
      assert.equal(writes.safeParse({ ...set, ...extra }).success, false);
    }
    for (const statement of [
      "",
      "   ",
      "\0",
      "\ud800",
      set.statement + "x",
      undefined,
    ]) {
      assert.equal(writes.safeParse({ ...set, statement }).success, false);
    }
    for (const action of [
      "persona_direction_clear",
      "persona_direction_reset",
    ]) {
      writes.parse({ ...version, action });
      assert.equal(writes.safeParse({ ...set, action }).success, false);
      assert.equal(writes.safeParse({ action }).success, false);
    }
  }
  assert.equal(MemoryReadInputSchema.safeParse(read).success, false);
  assert.equal(CaptureMemoryWriteInputSchema.safeParse(set).success, false);
});

test("HTTP capture requires a conversation ID and accepts a host message ID", () => {
  const message = { action: "capture", speaker: "user", content: "hello" };
  assert.equal(HttpMemoryWriteInputSchema.safeParse(message).success, false);
  const input = { ...message, conversationId: "a".repeat(512) };
  assert.deepEqual(HttpMemoryWriteInputSchema.parse(input), input);
  const identified = { ...input, messageId: "b".repeat(512) };
  assert.deepEqual(HttpMemoryWriteInputSchema.parse(identified), identified);
  const unicodeInput = { ...message, conversationId: "😀".repeat(512) };
  assert.equal(
    HttpMemoryWriteInputSchema.safeParse(unicodeInput).success,
    true,
  );
  assert.equal(
    HttpMemoryWriteInputSchema.safeParse({
      ...message,
      conversationId: "😀".repeat(513),
    }).success,
    false,
  );
  const unicodeIdentified = { ...unicodeInput, messageId: "😀".repeat(512) };
  assert.equal(
    HttpMemoryWriteInputSchema.safeParse(unicodeIdentified).success,
    true,
  );
  assert.equal(
    HttpMemoryWriteInputSchema.safeParse({
      ...unicodeInput,
      messageId: "😀".repeat(513),
    }).success,
    false,
  );
  for (const key of ["conversationId", "messageId"]) {
    for (const value of ["", "x".repeat(513), "bad\0id"]) {
      assert.equal(
        HttpMemoryWriteInputSchema.safeParse({ ...input, [key]: value })
          .success,
        false,
        key,
      );
    }
  }
});

test("HTTP persona actions require stable IDs and cannot choose a persona or Scope", () => {
  const ids = { conversationId: "muse/thread-42", turnId: "turn-7" };
  const context = { ...ids, query: "hello" };
  const legacy = { action: "persona_context", ...context };
  assert.equal(HttpMemoryReadInputSchema.safeParse(legacy).success, false);
  assert.equal(
    MemoryPersonaContextInputSchema.safeParse(legacy).success,
    false,
  );
  const pair = { action: "persona_turn", ...ids, prompt: "hello", reply: "hi" };
  for (const [schema, input] of [
    [MemoryPersonaContextInputSchema, context],
    [HttpMemoryWriteInputSchema, pair],
  ]) {
    assert.deepEqual(schema.parse(input), input);
    for (const key of Object.keys(input)) {
      const missing = { ...input };
      delete missing[key];
      assert.equal(schema.safeParse(missing).success, false, key);
    }
    for (const extra of [
      { personaId: "mira" },
      { scope: "work" },
      { turnId: "" },
    ]) {
      assert.equal(schema.safeParse({ ...input, ...extra }).success, false);
    }
  }
  assert.equal(MemoryReadInputSchema.safeParse(context).success, false);
  assert.equal(MemoryWriteInputSchema.safeParse(pair).success, false);
  assert.equal(CaptureMemoryWriteInputSchema.safeParse(pair).success, false);
  const supplied = {
    ...pair,
    contextTicket: id,
    observedAt: "2026-01-02T03:04:05Z",
  };
  assert.deepEqual(HttpMemoryWriteInputSchema.parse(supplied), supplied);
  assert.equal(
    PersonaContextOutputSchema.safeParse({ context: "text" }).success,
    false,
  );
  const result = { context: "text", contextTicket: id };
  assert.equal(
    HttpMemoryReadOutputSchema.safeParse({ ...result, contextKind: "full" })
      .success,
    false,
  );
  assert.equal(PersonaContextOutputSchema.safeParse(result).success, false);
  for (const contextKind of ["full", "incremental", "slim", null]) {
    assert.equal(
      PersonaContextOutputSchema.safeParse({ ...result, contextKind }).success,
      contextKind === "full" || contextKind === "incremental",
    );
  }
});

test("Remember records a body with optional Core metadata and returns one input ID", () => {
  const input = {
    body: "text",
    scope: id,
    conversationId: requestId,
    retryKey: "a".repeat(64),
    speaker: "user",
    occurredAt: "2020-01-01T00:00:00Z",
    sourceTag: "import",
  };
  assert.deepEqual(MemoryRememberInputSchema.parse(input), input);
  assert.deepEqual(MemoryRememberInputSchema.parse({ body: "one" }), {
    body: "one",
  });
  for (const value of [
    { body: "" },
    { body: "bad\0input" },
    { body: "text", sourceTag: "" },
    { body: "text", retryKey: "a".repeat(63) },
    { body: "text", retryKey: "g".repeat(64) },
    { body: "text", occurredAt: "2020-01-01" },
  ]) {
    assert.equal(
      MemoryRememberInputSchema.safeParse(value).success,
      false,
      JSON.stringify(value),
    );
  }
  assert.deepEqual(MemoryRememberOutputSchema.parse({ id }), { id });
});

test("IPC exposes storage and search changes in the existing error envelope", () => {
  for (const [code, reason] of [
    ["STORAGE_UNAVAILABLE", undefined],
    ["SEARCH_CHANGED", undefined],
    ["INVALID_ARGUMENT", "CURSOR_EXPIRED"],
    ["INVALID_ARGUMENT", "KNOWN_AT_MISMATCH"],
  ]) {
    const error = { code, reason, retryable: false };
    assert.equal(
      CoreErrorSchema.safeParse({ ...error, message: code }).success,
      true,
    );
    assert.equal(
      IpcErrorResponseSchema.safeParse({
        jsonrpc: "2.0",
        id: 1,
        error: { code: -32602, message: code, data: { requestId, ...error } },
      }).success,
      true,
    );
  }
});

test("only hookless remember accepts an idempotency key", () => {
  const input = { action: "remember", content: "hello" };
  for (const schema of [
    CaptureMemoryWriteInputSchema,
    HttpMemoryWriteInputSchema,
  ]) {
    schema.parse(input);
    assert.equal(
      schema.safeParse({ ...input, conversationId: "chat" }).success,
      false,
    );
    schema.parse({ ...input, idempotencyKey: "😀".repeat(512) });
    for (const idempotencyKey of ["", "a".repeat(513), "bad\0id", null]) {
      assert.equal(
        schema.safeParse({ ...input, idempotencyKey }).success,
        false,
      );
    }
  }
  for (const schema of [
    MemoryWriteInputSchema,
    PersonaMemoryWriteInputSchema,
  ]) {
    assert.equal(
      schema.safeParse({ ...input, idempotencyKey: "chat" }).success,
      false,
    );
  }
});

test("capture_turn requires a complete pair and is exclusive to non-persona hookless tools", () => {
  const pair = {
    action: "capture_turn",
    conversationId: "chat",
    turnId: "one",
    prompt: "hello",
    reply: "hi",
  };
  CaptureMemoryWriteInputSchema.parse(pair);
  for (const schema of [
    MemoryWriteInputSchema,
    PersonaMemoryWriteInputSchema,
    HttpMemoryWriteInputSchema,
  ]) {
    assert.equal(schema.safeParse(pair).success, false);
  }
  for (const field of ["conversationId", "turnId", "prompt", "reply"]) {
    assert.equal(
      CaptureMemoryWriteInputSchema.safeParse({ ...pair, [field]: "" }).success,
      false,
    );
  }
  const user = { status: "stored", stored: true, ref: "m_" + "a".repeat(32) };
  const assistant = {
    status: "failed",
    error: { code: "WORKER_UNAVAILABLE", message: "offline", retryable: true },
  };
  CaptureMemoryWriteOutputSchema.parse({ user, assistant });
  assert.equal(
    CaptureMemoryWriteOutputSchema.safeParse({
      user: assistant,
      assistant: { status: "notAttempted" },
    }).success,
    false,
  );
  assert.equal(
    CaptureMemoryWriteOutputSchema.safeParse({ user }).success,
    false,
  );
});
