import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import Ajv2020 from "ajv/dist/2020.js";
import { contractRegistry } from "../dist/registry.js";

const ajv = new Ajv2020({ strict: true, validateFormats: false });
const read = (path) => JSON.parse(readFileSync(new URL(path, import.meta.url)));

function check(slug, valid, invalid) {
  const { schema } = contractRegistry.find(
    (entry) => entry.contractId === `cui.${slug}`,
  );
  const validate = ajv.compile(read(`../generated/cui/${slug}.schema.v1.json`));
  for (const [cases, expected] of [
    [valid, true],
    [invalid, false],
  ]) {
    for (const value of cases) {
      assert.equal(
        schema.safeParse(value).success,
        expected,
        JSON.stringify(value),
      );
      assert.equal(validate(value), expected, JSON.stringify(validate.errors));
    }
  }
}

const error = {
  code: "SCOPE_DENIED",
  message: "Access denied",
  retryable: false,
};
const failure = { ok: false, error };

await test("tool listings carry MCP definitions and reject malformed tools", () => {
  const { inputSchema, outputSchema } = read(
    "../generated/mcp/memory-read-http.contract.v1.json",
  );
  const tool = {
    name: "memory_read",
    description: "Read memory",
    inputSchema,
    annotations: {
      readOnlyHint: true,
      destructiveHint: false,
      idempotentHint: true,
      openWorldHint: false,
    },
  };
  const list = (item) => ({ ok: true, tools: [item] });
  check(
    "tools-list",
    [
      list(tool),
      list({ ...tool, outputSchema }),
      list({ ...tool, name: "memory_persona_context" }),
      failure,
    ],
    [
      list({ ...tool, name: "memory_admin" }),
      list({ ...tool, inputSchema: [] }),
      list({ ...tool, annotations: { readOnlyHint: "yes" } }),
      { ...failure, tools: [] },
    ],
  );
});

await test("tool calls distinguish text, structured results and Core errors", () => {
  const success = { ok: true, text: "Respond as Mira." };
  const session = {
    text: "Memory session",
    readOnly: true,
    allowedTools: ["memory_read"],
    allowedActions: {
      read: true,
      write: false,
      capture: false,
      forget: false,
      persona: false,
    },
    readScopes: ["work"],
    writeScopes: [],
    defaultScope: null,
    captureScope: null,
    captureEnabled: false,
    personaEnabled: false,
  };
  const result = (structuredContent) => ({
    ok: true,
    text: session.text,
    structuredContent,
  });
  const requestId = "01900000-0000-7000-8000-000000000001";
  check(
    "tool-call",
    [
      success,
      result(session),
      result({ text: session.text }),
      {
        ...success,
        structuredContent: {
          user: { status: "stored", stored: true, ref: "m_" + "a".repeat(32) },
          assistant: { status: "failed", error },
        },
      },
      {
        ...success,
        structuredContent: {
          context: success.text,
          contextTicket: requestId,
          contextKind: "full",
        },
      },
      {
        ...success,
        structuredContent: {
          status: "stored",
          stored: true,
          captured: true,
          contextSupplied: false,
        },
      },
      failure,
      {
        ok: false,
        error: { ...error, requestId, details: { scopes: ["log"] } },
      },
    ],
    [
      { ok: true },
      result({ ...session, allowedTools: ["memory_admin"] }),
      result({ ...session, allowedActions: {} }),
      {
        ...success,
        structuredContent: { context: success.text, contextTicket: requestId },
      },
      { ...success, structuredContent: { context: "missing ticket" } },
      { ...failure, text: "mixed" },
      { ok: false, error: { ...error, requestId: "invalid" } },
      { ok: false, error: { ...error, code: "UNKNOWN" } },
      { ok: false, error: { code: error.code, message: error.message } },
    ],
  );
});

await test("context mode is optional and limited to full or incremental", () => {
  for (const [id, input] of [
    [
      "mcp.memory-persona-context",
      {
        conversationId: "chat",
        turnId: "1",
        query: "hello",
      },
    ],
    [
      "persona.http-context",
      { session: "a".repeat(64), turn: "b".repeat(64), query: "hello" },
    ],
  ]) {
    const { inputSchema } = contractRegistry.find(
      (entry) => entry.operationId === id,
    );
    assert.ok(inputSchema.safeParse(input).success);
    for (const contextMode of ["full", "incremental", "slim", null]) {
      assert.equal(
        inputSchema.safeParse({ ...input, contextMode }).success,
        contextMode === "full" || contextMode === "incremental",
      );
    }
  }
});

await test("only custom capture sources exclude official hosts", () => {
  const session = "a".repeat(64);
  for (const [id, input] of [
    [
      "memory.capture",
      { session, event: session, speaker: "user", body: "hi" },
    ],
    [
      "persona.http-turn",
      {
        session,
        turn: session,
        fingerprint: session,
        prompt: "hi",
        reply: "ok",
      },
    ],
    ["memory.remember", { body: "hi" }],
  ]) {
    const { inputSchema } = contractRegistry.find(
      (entry) => entry.operationId === id,
    );
    const validate = ajv.compile(
      read(`../generated/${id.replace(".", "/")}.contract.v1.json`).inputSchema,
    );
    for (const sourceTag of [
      "codex",
      "claude-code",
      "agy",
      "gemini",
      "mcp-http",
      "codex-custom",
    ]) {
      const expected = id === "memory.remember" || sourceTag === "codex-custom";
      const value = { ...input, sourceTag };
      assert.equal(inputSchema.safeParse(value).success, expected, id);
      assert.equal(validate(value), expected, id);
    }
  }
});
