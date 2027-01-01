import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import Ajv2020 from "ajv/dist/2020.js";
import {
  adminOperationSchemas,
  MemoryAccessSchema,
} from "../../contracts/dist/index.js";
import { MemniveConfigV1Schema } from "../../contracts/dist/documents.js";
import { contractRegistry } from "../../contracts/dist/registry.js";

const readJson = (path) =>
  JSON.parse(readFileSync(new URL(path, import.meta.url)));
const generated = new URL("../../contracts/generated/", import.meta.url);
const inputs = readJson(
  "../../crates/memnive/src/worker/operation_inputs.json",
);
const ajv = new Ajv2020({
  strict: true,
  allowUnionTypes: true,
  validateFormats: false,
});
const id = "01234567-89ab-4def-8abc-0123456789ab";
const requestId = "01900000-0000-7000-8000-000000000001";

test("persona creation accepts an omitted icon but rejects non-strings", () => {
  const input = { personaId: "mira", seedJson: "{}", dryRun: true };
  check(
    "admin.persona.create",
    "input",
    [input, { ...input, icon: "iVBORw0KGgo=" }],
    [null, false, []].map((icon) => ({ ...input, icon })),
  );
});

test("persona icon updates require an upload or explicit null", () => {
  const personaId = "mira";
  const icon = "iVBORw0KGgo=";
  check(
    "admin.persona.icon.update",
    "input",
    [
      { personaId, icon },
      { personaId, icon: null, dryRun: true },
    ],
    [
      { personaId },
      { personaId, icon: "" },
      { personaId, icon: false },
      { personaId, icon: "data:image/png;base64," + icon },
    ],
  );
  check(
    "admin.persona.icon.update",
    "output",
    [
      { personaId, icon },
      { personaId, icon: null },
    ],
    [{ personaId }, { personaId, icon: "x".repeat(128 * 1024 + 4) }],
  );
  const inventory = (image) => ({
    personaId,
    configRevision: 0,
    personaDirectories: {},
    personas: [
      {
        personaId,
        seedName: "Mira",
        available: true,
        workBoundary: false,
        embeddingEnabled: false,
        learningEnabled: false,
        ...image,
      },
    ],
  });
  check(
    "admin.persona.inventory",
    "output",
    [inventory({ icon }), inventory({ icon: null })],
    [inventory({}), inventory({ icon: "data:image/png;base64," + icon })],
  );
});

test("capture grants require a readable, separately designated log Scope", () => {
  const grant = {
    readScopes: ["log"],
    writeScopes: [],
    captureScope: "log",
  };
  const hello = contractRegistry.find(
    (entry) => entry.operationId === "system.hello",
  ).inputSchema;
  const launch = (memoryAccess) => ({
    ...inputs["system.hello"],
    connectionKind: "scoped",
    client: { kind: "mcp" },
    memoryAccess,
  });
  assert.ok(MemoryAccessSchema.safeParse(grant).success);
  assert.ok(hello.safeParse(launch(grant)).success);
  assert.ok(
    MemoryAccessSchema.safeParse({ ...grant, captureScope: undefined }).success,
  );
  for (const override of [
    { captureScope: null },
    { captureScope: "other" },
    { writeScopes: ["log"], writeScope: "log" },
  ]) {
    const invalid = { ...grant, ...override };
    assert.ok(!MemoryAccessSchema.safeParse(invalid).success);
    assert.ok(!hello.safeParse(launch(invalid)).success);
  }
});

test("each Worker operation has a valid minimum input in JSON Schema and Zod", () => {
  const operations = contractRegistry.filter(
    (entry) =>
      entry.kind === "operation" && !entry.operationId.startsWith("mcp."),
  );
  assert.deepEqual(
    Object.keys(inputs).sort(),
    [
      "dashboard.admin.execute.v1",
      ...operations.map((entry) => entry.operationId),
    ].sort(),
  );
  for (const entry of operations) {
    const op = entry.operationId;
    const validator = operationValidator(entry, "input");
    for (const [input, accepted] of [
      [inputs[op], true],
      [{ ...inputs[op], extra: true }, false],
    ]) {
      assert.equal(
        validator(input),
        accepted,
        `${op}: ${JSON.stringify(validator.errors)}`,
      );
      assert.equal(entry.inputSchema.safeParse(input).success, accepted, op);
    }
  }
});

function operationValidator(entry, side) {
  const url = new URL(
    `${entry.family}/${entry.slug}.contract.v1.json`,
    generated,
  );
  return ajv.compile(readJson(url)[`${side}Schema`]);
}

function check(op, side, valid, invalid) {
  const entry = contractRegistry.find((entry) => entry.operationId === op);
  const schema = entry[`${side}Schema`];
  const validate = operationValidator(entry, side);
  for (const [values, expected] of [
    [valid, true],
    [invalid, false],
  ]) {
    for (const value of values) {
      const label = `${op} ${side}: ${JSON.stringify(value)}`;
      assert.equal(schema.safeParse(value).success, expected, label);
      assert.equal(validate(value), expected, label);
    }
  }
}

test("persona full context interval accepts only unsigned 32-bit integers", () => {
  const key = "personaFullContextInterval";
  check("admin.config.get", "input", [{ key }], []);
  const patch = (value) => ({ configPatch: { [key]: value } });
  check(
    "admin.config.init",
    "input",
    [0, 1, 4_294_967_295].map(patch),
    [-1, 0.5, 4_294_967_296, "1", null].map(patch),
  );
});

test("query Vector cache settings and clear result use booleans", () => {
  check("admin.config.get", "input", [{ key: "queryVectorCache" }], []);
  check(
    "admin.config.init",
    "input",
    [{ configPatch: { queryVectorCache: false } }],
    [{ configPatch: { queryVectorCache: "false" } }],
  );
  check(
    "admin.search.cache.clear",
    "output",
    [{ cleared: true }],
    [{ cleared: false }, {}],
  );
});

test("system.diagnose accepts capture health checks", () => {
  const diagnosis = (capture) => ({
    pathDisplay: "/db",
    storage: { state: "available" },
    checks: [
      { id: "database", state: "pass" },
      { id: "capture", ...capture },
    ],
  });
  check(
    "system.diagnose",
    "output",
    [
      diagnosis({ state: "pass" }),
      diagnosis({ state: "warning", reason: "CAPTURE_DELIVERY_FAILED" }),
      diagnosis({ state: "error", reason: "CAPTURE_UNAVAILABLE" }),
    ],
    [diagnosis({ state: "warning", reason: "UNKNOWN_CAPTURE_REASON" })],
  );
});

test("worker logs filter by matching work stage or Vector subject", () => {
  check(
    "admin.worker.logs",
    "input",
    [
      {},
      { work: "llm", stage: "entity" },
      { work: "vector", subject: "entityDescription" },
    ],
    [
      { stage: "entity" },
      { work: "llm", subject: "memory" },
      { work: "vector", stage: "plan" },
    ],
  );
});

test("generation concurrency accepts integers from 1 through 8", () => {
  check("admin.config.get", "input", [{ key: "generationConcurrency" }], []);
  const patch = (generationConcurrency) => ({
    configPatch: { generationConcurrency },
  });
  check(
    "admin.config.init",
    "input",
    [1, 8].map(patch),
    [0, 9, 2.5, "4"].map(patch),
  );
});

test("Provider configuration admits two kinds and selects both capabilities", () => {
  const embedding = {
    providerId: "e",
    kind: "http_embedding",
    endpoint: "http://localhost:8080/embeddings",
    modelId: "embed",
    dimensions: 768,
    maxChars: 4096,
    minSimilarity: 0.78,
  };
  check(
    "admin.provider.add",
    "input",
    [
      { providerId: "g", kind: "generation", model: "gpt-6-luna" },
      embedding,
      ...[0, 0.85, 1].map((entityMinSimilarity) => ({
        ...embedding,
        entityMinSimilarity,
      })),
      ...[1, 64].map((textsPerCall) => ({ ...embedding, textsPerCall })),
    ],
    [
      { ...embedding, dimensions: 0 },
      ...[-0.01, 1.01, "0.85"].map((entityMinSimilarity) => ({
        ...embedding,
        entityMinSimilarity,
      })),
      ...[0, 65, 1.5].map((textsPerCall) => ({ ...embedding, textsPerCall })),
    ],
  );
  const select = { generation: "g", vector: null, expectedConfigRevision: 1 };
  check(
    "admin.provider.select",
    "input",
    [
      { ...select, mode: "preview" },
      { ...select, mode: "apply", confirmedPlanHash: "a".repeat(64) },
    ],
    [{ ...select, mode: "apply" }],
  );
});

test("embedding probes can omit dimensions while registration requires them", () => {
  const providerId = "embed";
  const configuration = {
    kind: "http_embedding",
    endpoint: "http://localhost:8080",
    modelId: "embed",
    maxChars: 4096,
  };
  check(
    "admin.provider.test",
    "input",
    [{ providerId, configuration }],
    [
      { providerId, configuration: { ...configuration, dimensions: 0 } },
      { providerId, configuration: { kind: "http_embedding" } },
    ],
  );
  check("admin.provider.add", "input", [], [{ providerId, ...configuration }]);
  const passed = { providerId, status: "passed" };
  const failed = {
    providerId,
    status: "failed",
    diagnostic: { code: "DIMENSION_MISMATCH" },
  };
  check(
    "admin.provider.test",
    "output",
    [
      passed,
      failed,
      { ...passed, dimensions: 1 },
      { ...passed, dimensions: 8192 },
    ],
    [0, 8193, 1.5].map((dimensions) => ({ ...passed, dimensions })),
  );
});

test("Provider add, update and inline tests validate saved keys", () => {
  for (const configuration of [
    { kind: "generation", model: "gpt-6-luna" },
    {
      kind: "http_embedding",
      endpoint: "http://localhost/v1",
      modelId: "embed",
      dimensions: 2,
      maxChars: 40,
    },
  ]) {
    for (const method of ["add", "update", "test"]) {
      const input = (fields) => {
        const settings = { ...configuration, ...fields };
        return method === "test"
          ? { providerId: "p", configuration: settings }
          : { providerId: "p", ...settings };
      };
      const valid = [
        {},
        { apiKey: "synthetic-test-key" },
        { apiKey: "!~".repeat(8192) },
      ];
      const invalid = ["", " ", "a b", "キー", "x\n", "x".repeat(16385)].map(
        (apiKey) => ({ apiKey }),
      );
      (method === "add" ? invalid : valid).push({ apiKey: null });
      check(
        `admin.provider.${method}`,
        "input",
        valid.map(input),
        invalid.map(input),
      );
    }
  }
});

test("Provider summaries reject credential metadata and saved keys", () => {
  const model = "gpt-6-luna";
  const credential = { kind: "environment", variableName: "OPENAI_API_KEY" };
  const summary = {
    providerId: "g",
    kind: "generation",
    model,
    state: "ready",
    createdAt: "2026-11-28T00:00:00Z",
  };
  const leaking = [
    { ...summary, credential },
    { ...summary, apiKey: "synthetic-test-key" },
    { ...summary, generationModels: [] },
  ];
  check("admin.provider.add", "output", [summary], leaking);
  const updated = (provider) => ({ provider, configRevision: 3 });
  check(
    "admin.provider.update",
    "output",
    [updated(summary)],
    [summary, ...leaking.map(updated)],
  );
  const page = {
    items: [summary],
    selection: { generation: null, vector: null },
  };
  check(
    "admin.provider.list",
    "output",
    [page],
    [
      { ...page, items: [{ ...summary, credential }] },
      { ...page, items: [{ ...summary, apiKey: "synthetic-test-key" }] },
      { ...page, generationModels: [] },
    ],
  );
});

test("Provider credentials report saved keys and environment availability", () => {
  const operation = "admin.provider.credentials";
  check(operation, "input", [{}], [{ limit: 1 }, { providerId: "g" }]);
  const credential = { kind: "environment", variableName: "OPENAI_API_KEY" };
  const model = {
    model: "gpt-6-luna",
    endpoint: "https://api.openai.com/v1",
    credential,
    credentialState: "available",
  };
  const provider = {
    providerId: "g",
    credential,
    credentialState: "available",
  };
  const generationModels = [
    model,
    {
      model: "claude-haiku-5-5",
      endpoint: "https://api.anthropic.com",
      credential: { kind: "environment", variableName: "ANTHROPIC_API_KEY" },
      credentialState: "missing",
    },
  ];
  const result = { generationModels, providers: [provider] };
  check(
    operation,
    "output",
    [
      result,
      { generationModels, providers: [] },
      {
        generationModels,
        providers: [
          { providerId: "e", credentialState: "saved" },
          { ...provider, credentialState: "saved" },
        ],
      },
    ],
    [
      { providers: [] },
      { generationModels },
      { ...result, nextCursor: "more" },
      { ...result, generationModels: [{ ...model, model: "unknown" }] },
      { ...result, generationModels: [{ ...model, endpoint: undefined }] },
      { ...result, generationModels: [{ ...model, credentialState: "saved" }] },
      { ...result, providers: [{ ...provider, apiKey: "synthetic-test-key" }] },
      {
        ...result,
        generationModels: [{ ...model, credentialState: "unknown" }],
      },
      { ...result, generationModels: [{ ...model, value: "secret" }] },
      { ...result, providers: [{ providerId: "g", credential }] },
      { ...result, providers: [{ ...provider, credentialState: "unknown" }] },
      { ...result, providers: [{ ...provider, value: "secret" }] },
      {
        ...result,
        providers: [
          { ...provider, credential: { ...credential, value: "secret" } },
        ],
      },
    ],
  );
});

test("Scope operations, work and usage expose Core fields", () => {
  check(
    "admin.scope.create",
    "input",
    [
      {
        name: "dev",
        aliases: [{ kind: "gitRemote", value: "https://example.org/repo" }],
      },
      { name: "global" },
      { logOf: id, allowGeneration: true, allowCapture: true },
    ],
    [
      {},
      { name: "notes", allowCapture: true },
      { logOf: id, name: "logs" },
      { logOf: requestId },
    ],
  );
  check(
    "admin.scope.update",
    "input",
    [
      {
        scopeId: id,
        aliases: [],
        allowCapture: true,
        allowGeneration: false,
        allowEmbedding: true,
      },
    ],
    [
      { scopeId: requestId },
      { scopeId: id, kind: "global" },
      { scopeId: id, role: "other" },
    ],
  );
  const scope = {
    scopeId: id,
    name: "global",
    aliases: [],
    paths: [],
    allowGeneration: false,
    allowEmbedding: false,
  };
  const log = {
    ...scope,
    name: "logs",
    logOf: id,
    allowGeneration: true,
    allowCapture: false,
  };
  for (const op of ["admin.scope.show", "admin.scope.update"]) {
    check(
      op,
      "output",
      [scope, log, { ...scope, logScopeId: id }],
      [
        { ...scope, extra: 0 },
        { ...scope, role: "other" },
        { ...scope, role: "log" },
        { ...log, logScopeId: id },
        { ...scope, allowCapture: false },
        { ...scope, logOf: id },
      ],
    );
  }
  check(
    "admin.scope.list",
    "output",
    [{ items: [scope, log] }],
    [{ items: [{ ...log, role: "other" }] }],
  );
  check(
    "admin.work.retry",
    "input",
    [
      { kind: "llm", scopeId: id, stage: "contents" },
      { kind: "vector", targetId: "a".repeat(64), confirmAllScopes: true },
      { kind: "vector", confirmAllScopes: true },
    ],
    [
      { kind: "llm", scopeId: id, stage: "claim" },
      { kind: "llm", scopeId: id, stage: "profile" },
      {
        kind: "vector",
        scopeId: id,
        targetId: "a".repeat(64),
        confirmAllScopes: true,
      },
      { kind: "vector", targetId: "a".repeat(64), confirmAllScopes: false },
      { kind: "vector" },
      { kind: "vector", confirmAllScopes: false },
    ],
  );
  const undatedWork = {
    kind: "vector",
    scopeId: id,
    subject: "entityDescription",
    running: true,
    pending: { count: 100, more: true },
  };
  const work = { ...undatedWork, stateSince: "2026-11-01T00:00:00.000Z" };
  check(
    "system.work",
    "output",
    [{ items: [work, { ...work, targetId: "a".repeat(64) }] }],
    [
      { items: [{ ...work, targetId: "bad" }] },
      { items: [undatedWork] },
      { items: [{ ...work, pending: { count: 99, more: true } }] },
      { items: [{ ...work, pending: { count: 101, more: false } }] },
    ],
  );
  const usage = {
    stage: "plan",
    modelId: "gpt-6-luna",
    completed: true,
    calls: 1,
    durationMs: 12,
    inputTokens: 3,
    outputTokens: 4,
    cachedInputTokens: 0,
    reasoningOutputTokens: 0,
  };
  check(
    "admin.usage.show",
    "output",
    [{ items: [usage] }],
    [{ items: [{ ...usage, calls: -1 }] }],
  );
});

test("knowledge sessions page conversations and rebuild confirms a selection", () => {
  const sessions = "admin.knowledge.sessions";
  check(
    sessions,
    "input",
    [{ scopeId: id }, { scopeId: id, limit: 100, cursor: "0_1" }],
    [
      {},
      { scopeId: id, limit: 0 },
      { scopeId: id, limit: 101 },
      { scopeId: id, cursor: "" },
    ],
  );
  const at = "2026-11-01T00:00:00.000Z";
  const item = {
    id,
    firstAt: at,
    lastAt: at,
    memories: 1,
    extraction: { state: "done" },
    outdated: false,
  };
  const failed = (extraction) => ({ items: [{ ...item, extraction }] });
  check(
    sessions,
    "output",
    [
      { items: [] },
      {
        items: [item],
        nextCursor: "0_1",
        rebuildBlocked: { code: "CREDENTIAL_MISSING", values: {} },
      },
      failed({ state: "failed", stage: "plan" }),
    ],
    [
      { items: [{ ...item, memories: 0 }] },
      failed({ state: "failed" }),
      failed({ state: "failed", stage: "entity" }),
      failed({ state: "pending", stage: "plan" }),
      {
        items: [],
        rebuildBlocked: { code: "PROVIDER_CHECK_FAILED", values: {} },
      },
    ],
  );
  const rebuild = "admin.knowledge.rebuild";
  const confirmation = { issuedAt: at, hmac: "0".repeat(64) };
  const preview = { scopeId: id, mode: "preview", sessions: { all: true } };
  check(
    rebuild,
    "input",
    [
      preview,
      { ...preview, sessions: { ids: [id] } },
      { ...preview, mode: "execute", confirmation },
    ],
    [
      { ...preview, sessions: { ids: [] } },
      { ...preview, sessions: { ids: Array(101).fill(id) } },
      { ...preview, sessions: { all: false } },
      { ...preview, sessions: { all: true, ids: [id] } },
      { ...preview, mode: "execute" },
      { ...preview, confirmation },
    ],
  );
  const planned = { scopeId: id, mode: "preview", sessions: 2, confirmation };
  const rebuilt = { scopeId: id, mode: "execute", sessions: 2, topics: 1 };
  check(
    rebuild,
    "output",
    [
      { ...planned, notices: [] },
      { ...planned, notices: [{ code: "EMBEDDING_REQUIRED", values: {} }] },
      rebuilt,
    ],
    [
      planned,
      { ...planned, notices: [{ code: "KNOWLEDGE_REBUILT", values: {} }] },
      { ...rebuilt, topics: undefined },
      { ...rebuilt, confirmation },
    ],
  );
});

test("rejudge confirms one Scope without a session selection", () => {
  const op = "admin.knowledge.rejudge";
  const confirmation = {
    issuedAt: "2026-11-01T00:00:00.000Z",
    hmac: "0".repeat(64),
  };
  const preview = { scopeId: id, mode: "preview" };
  check(
    op,
    "input",
    [preview, { ...preview, mode: "execute", confirmation }],
    [
      { mode: "preview" },
      { ...preview, confirmation },
      { ...preview, mode: "execute" },
      { ...preview, sessions: { all: true } },
    ],
  );
  const planned = { ...preview, entities: 2, confirmation };
  check(
    op,
    "output",
    [
      { ...planned, notices: [] },
      { ...planned, entities: 0, notices: [] },
      { ...planned, notices: [{ code: "EMBEDDING_REQUIRED", values: {} }] },
      { scopeId: id, mode: "execute" },
    ],
    [
      planned,
      { ...preview, confirmation, notices: [] },
      { ...planned, entities: -1, notices: [] },
      { ...planned, notices: [{ code: "KNOWLEDGE_REBUILT", values: {} }] },
      { scopeId: id, mode: "execute", confirmation },
    ],
  );
});

test("outdated knowledge reports capped conversation counts and the Entities per Scope", () => {
  const op = "admin.knowledge.outdated";
  check(
    op,
    "input",
    [{}, { scopeId: id }],
    [{ scopeId: requestId }, { limit: 1 }],
  );
  const row = {
    scopeId: id,
    conversations: { count: 1, more: false },
    entities: 3,
  };
  const page = (conversations) => ({ items: [{ ...row, conversations }] });
  check(
    op,
    "output",
    [
      { items: [] },
      { items: [row] },
      { items: [{ ...row, conversations: { count: 0, more: false } }] },
      page({ count: 100, more: true }),
    ],
    [
      { items: [], extra: true },
      { items: [{ scopeId: id, conversations: row.conversations }] },
      { items: [{ ...row, extra: true }] },
      { items: [{ ...row, scopeId: requestId }] },
      page({ count: 99, more: true }),
      page({ count: 101, more: false }),
      page({ count: 1, more: false, extra: true }),
    ],
  );
});

test("purge bounds must be exact milliseconds", () => {
  const purge = (period) => ({ scopeId: id, confirmedScopeId: id, period });
  const fractional = "2026-01-01T00:00:00.0005Z";
  check(
    "admin.data.purge",
    "input",
    [
      purge({
        from: "2026-01-01T00:00:00.000Z",
        to: "2026-01-01T00:00:00.123Z",
      }),
      purge({ to: "2026-01-01T00:00:00.123000+01:00" }),
      purge({ from: "2026-01-01T00:00:00Z" }),
      { scopeId: id, confirmedScopeId: id },
    ],
    [purge({}), purge({ from: fractional }), purge({ to: fractional })],
  );
});

test("usage periods require whole milliseconds for work and persona scopes", () => {
  for (const [method, target] of [
    ["admin.usage.show", { scopeId: id }],
    ["admin.persona.usage.show", { personaId: "mira" }],
  ]) {
    const input = (period) => ({ ...target, period });
    const fraction = "2026-01-01T00:00:00.0001Z";
    check(
      method,
      "input",
      [input({ from: "2026-01-01T00:00:00.123000Z" })],
      [input({ from: fraction }), input({ to: fraction })],
    );
  }
});

test("interval usage requires bounds and identifies each aggregation group", () => {
  const operation = "admin.usage.intervals";
  const bounds = Array.from({ length: 367 }, (_, i) =>
    new Date(i * 86_400_000).toISOString(),
  );
  check(
    operation,
    "input",
    [
      { bounds },
      { scopeId: id, bounds: [bounds[0], "1970-01-01T01:00:00.001000+01:00"] },
    ],
    [
      {},
      { bounds: bounds.slice(0, 1) },
      { bounds: [...bounds, new Date(367 * 86_400_000).toISOString()] },
      { bounds: ["invalid", bounds[1]] },
      { bounds: ["1970-01-01T00:00:00.0001Z", bounds[1]] },
      { bounds, period: {} },
    ],
  );
  const row = {
    scopeId: id,
    interval: 0,
    batch: false,
    stage: "plan",
    modelId: "model",
    completed: true,
    calls: 1,
    durationMs: 4,
    inputTokens: 7,
    outputTokens: 2,
    cachedInputTokens: 0,
    reasoningOutputTokens: 0,
  };
  const missing = (field) => {
    const copy = { ...row };
    delete copy[field];
    return { items: [copy] };
  };
  check(
    operation,
    "output",
    [{ items: [row, { ...row, batch: true }] }, { items: [] }],
    [
      ...["scopeId", "interval", "batch"].map(missing),
      { items: [{ ...row, interval: -1 }] },
      { items: [{ ...row, extra: true }] },
      { items: [], extra: true },
    ],
  );
});

test("Persona usage keeps its identity and stages separate from Scope usage", () => {
  const show = "admin.persona.usage.show";
  const intervals = "admin.persona.usage.intervals";
  const personaId = "mira";
  const bounds = ["2026-01-01T00:00:00Z", "2026-01-02T00:00:00Z"];
  check(
    show,
    "input",
    [{ personaId, period: { from: bounds[0] } }],
    [{}, { scopeId: id }, { personaId, scopeId: id }, { personaId: "Mira" }],
  );
  const row = {
    stage: "reflection",
    modelId: "model",
    completed: true,
    calls: 2,
    durationMs: 15,
    inputTokens: 10,
    outputTokens: 4,
    cachedInputTokens: 2,
    reasoningOutputTokens: 1,
  };
  check(
    show,
    "output",
    [{ items: [row, { ...row, stage: "consolidation" }] }],
    [
      { items: [{ ...row, stage: "plan" }] },
      { items: [{ ...row, calls: -1 }] },
      { items: [{ ...row, batch: false }] },
    ],
  );
  check("admin.usage.show", "output", [], [{ items: [row] }]);
  check(
    intervals,
    "input",
    [{ bounds }, { bounds, personaId }],
    [
      { bounds, scopeId: id },
      { bounds: [bounds[0]] },
      { bounds: Array(368).fill(bounds[0]) },
      { bounds: ["2026-01-01T00:00:00.0001Z", bounds[1]] },
    ],
  );
  const item = { ...row, personaId, interval: 0, batch: false };
  const value = { items: [item], unavailablePersonaIds: ["broken"] };
  check(
    intervals,
    "output",
    [value, { items: [], unavailablePersonaIds: [] }],
    [
      { items: [item] },
      { ...value, items: [row] },
      { ...value, unavailablePersonaIds: ["Bad"] },
      { ...value, items: [{ ...item, interval: -1 }] },
      { ...value, items: [{ ...item, stage: "entity" }] },
    ],
  );
});

test("work boundary changes use a local persona toggle without provider fields", () => {
  const method = "admin.persona.work-boundary";
  const on = { personaId: "sky", action: "on", dryRun: true };
  check(
    method,
    "input",
    [on, { ...on, action: "off", dryRun: false, expectedConfigRevision: 2 }],
    [
      { ...on, action: "retry" },
      { ...on, model: "x" },
      { ...on, dryRun: 0 },
    ],
  );
  const status = { personaId: "sky", configRevision: 2, enabled: false };
  check(method, "output", [status], [{ ...status, enabled: "false" }]);
  check(
    "admin.config.init",
    "input",
    [],
    [{ configPatch: { personaWorkBoundary: { sky: true } } }],
  );
});

test("persona IDs use the same bounds in requests and replies", () => {
  const valid = ["0", "a-b_c", "z".repeat(40)];
  const invalid = [
    "",
    "Mira",
    "mIra",
    "-mira",
    "_mira",
    "a".repeat(41),
    "a/b",
    "a\\b",
    "あ",
  ];
  for (const personaId of [...valid, ...invalid]) {
    for (const patch of [
      { personaId },
      { personaLearning: { [personaId]: true } },
      { personaEmbedding: { [personaId]: false } },
      { personaWorkBoundary: { [personaId]: true } },
    ]) {
      const config = { schemaVersion: 1, revision: 0, ...patch };
      assert.equal(
        MemniveConfigV1Schema.safeParse(config).success,
        valid.includes(personaId),
        JSON.stringify(config),
      );
    }
  }
  for (const method of [
    "admin.persona.create",
    "admin.persona.fork",
    "admin.persona.icon.update",
    "admin.persona.embedding",
    "admin.persona.work-boundary",
    "admin.persona.export",
    "admin.persona.conversations",
    "admin.persona.evidence",
    "admin.persona.history",
    "admin.persona.memories",
    "admin.persona.memory",
    "admin.persona.seed",
    "admin.persona.state",
    "admin.persona.belief.delete",
    "admin.persona.inspect",
    "admin.persona.learning",
    "admin.persona.delete",
    "admin.persona.recover",
    "admin.persona.select",
  ]) {
    const request = (personaId) => ({ ...inputs[method], personaId });
    check(method, "input", valid.map(request), invalid.map(request));
  }
  const discard = (personaId) => ({
    backupId: requestId,
    confirmedBackupId: requestId,
    expectedConfigRevision: 0,
    confirmedPersonaIds: [personaId],
  });
  check(
    "admin.persona.discard",
    "input",
    valid.map(discard),
    invalid.map(discard),
  );
  const inventory = (personaId) => ({
    personaId,
    configRevision: 0,
    personas: [],
    personaDirectories: { "/work": personaId },
  });
  check(
    "admin.persona.inventory",
    "output",
    [...valid, null].map(inventory),
    invalid.map(inventory),
  );
  const hello = (personaId) => ({
    protocolVersion: 1,
    connectionKind: "scoped",
    client: { kind: "mcp" },
    personaSelection: { mode: "explicit", personaId },
  });
  check("system.hello", "input", valid.map(hello), invalid.map(hello));
});

test("Persona lists mark previews and delivery, and full text is nullable", () => {
  const personaId = "mira";
  const item = { inputId: id, occurredAt: "2026-11-14T00:00:00Z", text: "Hi" };
  const utterance = { ...item, truncated: false };
  const reply = { ...item, truncated: true, contextSupplied: false };
  const conversationId = "session";
  const page = (turns) => ({
    personaId,
    conversations: [{ conversationId, turns }],
    nextCursor: null,
  });
  check(
    "admin.persona.conversations",
    "output",
    [page([{ utterance, reply }])],
    [
      page([]),
      page([{ utterance: item, reply }]),
      page([{ utterance, reply: utterance }]),
    ],
  );
  const evidence = { personaId, beliefId: 1 };
  check(
    "admin.persona.evidence",
    "input",
    [evidence, { ...evidence, cursor: "next" }],
    [{ ...evidence, cursor: "" }],
  );
  const row = { conversationId, links: [], utterance, reply };
  check(
    "admin.persona.evidence",
    "output",
    [
      { ...evidence, items: [row], nextCursor: "next" },
      { ...evidence, items: [{ ...row, reply: null }], nextCursor: null },
    ],
    [
      { ...evidence, items: [row] },
      { ...evidence, items: [{ ...row, reply: utterance }], nextCursor: null },
    ],
  );
  check(
    "admin.persona.memories",
    "output",
    [{ personaId, items: [utterance], nextCursor: null }],
    [{ personaId, items: [item], nextCursor: null }],
  );
  check(
    "admin.persona.memory",
    "input",
    [{ personaId, inputId: id }],
    [{ personaId }, { personaId, inputId: "invalid" }],
  );
  check(
    "admin.persona.memory",
    "output",
    [
      { personaId, item },
      { personaId, item: null },
      { personaId, item: { ...item, scope: "global", occurredAt: null } },
    ],
    [{ personaId }, { personaId, item: utterance }],
  );
});

test("Persona history requires the ID for the kind of change", () => {
  const history = (change) => ({
    personaId: "mira",
    events: [
      {
        version: 1,
        createdAt: "2026-11-14T00:00:00Z",
        kind: "admin",
        counts: {},
        changes: [change],
      },
    ],
    nextCursor: null,
  });
  const values = ["valueLinked", "removeValueEvidence", "resetValue"];
  const beliefs = [
    "created",
    "linked",
    "archived",
    "consolidated",
    "recognized",
    "deleteBelief",
    "removeSupport",
    "removeCounter",
    "removeReplacement",
    "removeException",
  ];
  check(
    "admin.persona.history",
    "output",
    [
      ...values.map((kind) => history({ kind, valueId: "v" })),
      ...beliefs.map((kind) => history({ kind, beliefId: 1 })),
    ],
    [
      ...[...values, ...beliefs].map((kind) => history({ kind })),
      ...values.map((kind) => history({ kind, beliefId: 1 })),
      ...beliefs.map((kind) => history({ kind, valueId: "v" })),
      history({ kind: "created", valueId: "v", beliefId: 1 }),
    ],
  );
});

test("Scope deletion requires the preview revision and an explicit log ID or null", () => {
  const confirmation = { scopeId: id, confirmedName: "project" };
  const reviewed = { ...confirmation, expectedConfigRevision: 0 };
  check(
    "admin.scope.delete",
    "input",
    [
      { ...reviewed, expectedLogScopeId: null },
      { ...reviewed, expectedLogScopeId: id },
    ],
    [confirmation, reviewed, { ...confirmation, expectedLogScopeId: null }],
  );
});

test("Backup is database-wide and restore can abandon a pending attempt", () => {
  const backup = {
    backupId: requestId,
    format: "database",
    personaCount: 0,
    mayContainOriginals: true,
    includesScopePermissions: false,
    kind: "manual",
    applicationVersion: "0.1.0",
    bytes: 4096,
    createdAt: "2026-01-01T00:00:00Z",
  };
  check(
    "admin.backup.create",
    "input",
    [{ kind: "manual" }],
    [{ kind: "manual", scopeId: id }],
  );
  const plan = {
    status: "planned",
    backup: {
      ...backup,
      format: "local-bundle",
      personaCount: 1,
      includesScopePermissions: true,
    },
    notices: [{ code: "FORGOTTEN_MEMORIES_RETURN", values: {} }],
    configRevision: 1,
    manifestDigest: "a".repeat(64),
    currentPersonas: [],
    currentPersonaId: null,
    restoredPersonas: ["mira"],
    restoredPersonaId: "mira",
    restoredLearning: ["mira"],
    restoredEmbedding: ["mira"],
    restoredWorkBoundary: ["mira"],
    restoredScopeGeneration: ["Project A"],
    restoredScopeEmbedding: [],
    generationModel: "gpt-6-luna",
    vectorProvider: {
      providerId: "local",
      endpoint: "http://localhost:8080/v1",
      model: "embed",
    },
  };
  const corrupt = { backupId: requestId, status: "corrupt" };
  check(
    "admin.backup.list",
    "output",
    [{ items: [backup, corrupt] }],
    [
      { items: [{ status: "corrupt" }] },
      { items: [{ ...backup, ...corrupt }] },
    ],
  );
  check("admin.backup.show", "output", [backup], [corrupt]);
  check(
    "admin.backup.restore",
    "input",
    [
      { backupId: requestId, dryRun: true },
      { backupId: requestId, confirmedBackupId: requestId },
      { abandon: true },
    ],
    [{ backupId: requestId }, { abandon: true, backupId: requestId }],
  );
  check(
    "admin.backup.restore",
    "output",
    [
      {
        status: "planned",
        backup,
        scopePermissionReplacement: null,
        notices: [{ code: "FORGOTTEN_MEMORIES_RETURN", values: {} }],
      },
      {
        status: "planned",
        backup: { ...backup, includesScopePermissions: true },
        scopePermissionReplacement: { added: 1, changed: 2, removed: 0 },
        notices: [{ code: "FORGOTTEN_MEMORIES_RETURN", values: {} }],
      },
      plan,
      { ...plan, generationModel: null, vectorProvider: null },
      { status: "abandoned" },
    ],
    [
      { status: "planned", backup },
      { ...plan, restoredPersonaId: "Mira" },
      { ...plan, currentPersonas: ["../mira"] },
      { ...plan, restoredLearning: ["_mira"] },
      { ...plan, restoredEmbedding: [""] },
      { ...plan, restoredWorkBoundary: [""] },
      { ...plan, restoredScopeGeneration: undefined },
      { ...plan, restoredScopeEmbedding: undefined },
      { ...plan, restoredScopeEmbedding: [42] },
      { ...plan, generationModel: undefined },
      { ...plan, vectorProvider: undefined },
      { ...plan, vectorProvider: { ...plan.vectorProvider, model: undefined } },
      { ...plan, vectorProvider: { ...plan.vectorProvider, apiKey: "secret" } },
    ],
  );
  check(
    "admin.database.status",
    "output",
    [
      {
        pathDisplay: "memory.sqlite3",
        sizeBytes: 10,
        pendingScopeDeletions: 1,
        storage: { state: "available" },
      },
      {
        pathDisplay: "memory.sqlite3",
        storage: { state: "unavailable", reason: "SCHEMA_MISMATCH" },
      },
    ],
    [
      {
        pathDisplay: "memory.sqlite3",
        storage: { state: "available" },
        integrity: {},
      },
    ],
  );
});

test("Configuration v1 accepts optional per-Scope permissions", () => {
  check(
    "admin.config.init",
    "input",
    [
      { configPatch: { schemaVersion: 1, revision: 0 } },
      { configPatch: { scopePermissions: { [id]: {} } } },
      {
        configPatch: {
          scopePermissions: { [id]: { logOf: id, allowGeneration: true } },
        },
      },
      {
        configPatch: {
          scopePermissions: {
            [id]: { allowGeneration: true },
          },
        },
      },
      { configPatch: { scopePermissions: { [id]: { allowEmbedding: true } } } },
    ],
    [
      { configPatch: { scopePermissions: { [requestId]: {} } } },
      {
        configPatch: {
          scopePermissions: { [id]: { logOf: requestId } },
        },
      },
      { configPatch: { scopePermissions: { [id]: { role: "unknown" } } } },
      {
        configPatch: {
          scopePermissions: { [id]: { allowGeneration: "true" } },
        },
      },
    ],
  );
});

test("Hello stays v1 and history imports a fresh scan scope mapping", () => {
  check(
    "system.hello",
    "input",
    [
      {
        protocolVersion: 1,
        connectionKind: "scoped",
        client: { kind: "mcp" },
        scopeId: id,
        externalSessionId: "session",
      },
      inputs["system.hello"],
    ],
    [{ ...inputs["system.hello"], protocolVersion: 2 }],
  );
  const mapping = { ["a".repeat(64)]: id, ["b".repeat(64)]: null };
  check(
    "admin.history.scan",
    "input",
    [
      { version: 3 },
      { version: 3, directory: "/project" },
      { version: 3, directory: "C:\\project" },
      { version: 3, sources: ["codex"], roots: { codex: "/history" } },
      {
        version: 3,
        sources: ["claude-code"],
        roots: { "claude-code": "/projects" },
      },
      { version: 3, sources: ["codex", "claude-code"] },
      { version: 3, sources: ["claude-code", "codex"] },
      { version: 3, sources: ["agy"], roots: { agy: "/agy" } },
      { version: 3, sources: ["agy", "codex", "claude-code"] },
    ],
    [
      { version: 1 },
      { version: 3, directory: "relative/project" },
      { version: 3, sources: [] },
      { version: 3, sources: ["codex", "codex"] },
    ],
  );
  check(
    "admin.history.import",
    "input",
    [
      { version: 3, expectedConfigRevision: 0, mappings: mapping },
      {
        version: 3,
        expectedConfigRevision: 0,
        mappings: mapping,
        directory: "/project",
      },
    ],
    [
      { version: 1, mappings: mapping },
      { version: 3, mappings: mapping },
      {
        version: 3,
        expectedConfigRevision: 0,
        mappings: { ["a".repeat(64)]: "old-scope-name" },
      },
    ],
  );
  assert.equal(
    adminOperationSchemas["admin.config.init"].input.safeParse({
      configPatch: { schemaVersion: 1, waitHours: 24 },
    }).success,
    true,
  );
  assert.equal(
    adminOperationSchemas["admin.config.init"].input.safeParse({
      configPatch: { schemaVersion: 2 },
    }).success,
    false,
  );
});

test("JSONL transports complete Memory records and conversation IDs", () => {
  const entry = contractRegistry.find(
    (entry) => entry.contractId === "admin.data.memory-row",
  );
  const validate = ajv.compile(
    JSON.parse(
      readFileSync(new URL("admin-data/memory-row.schema.v1.json", generated)),
    ),
  );
  const row = {
    scopeId: id,
    attributes: {
      inputId: id,
      savedAt: "2020-01-01T00:00:00Z",
      savedTimeZone: "Asia/Tokyo",
      environmentId: "01234567-89ab-8cde-8012-3456789abcde",
      sourceTag: "history",
    },
    body: "whole body",
    conversationId: requestId,
  };
  assert.equal(entry.schema.safeParse(row).success, true);
  assert.equal(validate(row), true);
  assert.equal(validate({ ...row, claims: [] }), false);
});

test("belief deletion binds the preview to the persona generation and state", () => {
  const op = "admin.persona.belief.delete";
  const preview = { personaId: "mira", beliefId: 1, dryRun: true };
  const apply = {
    ...preview,
    dryRun: false,
    expectedStateVersion: 0,
    expectedPersonaGeneration: id,
  };
  check(
    op,
    "input",
    [preview, apply],
    [
      { ...preview, beliefId: 0 },
      { ...preview, beliefId: 1.5 },
      { ...apply, dryRun: true },
      { ...preview, dryRun: false, expectedStateVersion: 0 },
      { ...preview, dryRun: false, expectedPersonaGeneration: id },
      { ...apply, expectedPersonaGeneration: "" },
      { ...apply, expectedStateVersion: -1 },
    ],
  );
  const target = {
    beliefId: 1,
    statement: "Tea.",
    status: "active",
    scope: "partner",
  };
  const output = {
    ...preview,
    stateVersion: 0,
    personaGeneration: id,
    deletedBeliefs: [
      target,
      { ...target, beliefId: 2, statement: "Green tea.", scope: "global" },
    ],
    links: 2,
    replacements: 1,
    exceptions: 0,
  };
  check(
    op,
    "output",
    [output, { ...output, dryRun: false, stateVersion: 1 }],
    [
      { ...output, deletedBeliefs: [] },
      { ...output, deletedBeliefs: [target, { beliefId: 2 }] },
      { ...output, deletedBeliefs: [{ ...target, status: "unknown" }] },
      { ...output, deletedBeliefs: [{ ...target, scope: "other" }] },
      { ...output, links: -1 },
      { ...output, personaGeneration: "bad" },
    ],
  );
});

test("persona deletion requires a reviewed revision and digest", () => {
  const preview = { dryRun: true, personaId: "mira" };
  const execute = {
    ...preview,
    dryRun: false,
    expectedConfigRevision: 0,
    expectedDeleteDigest: "a".repeat(64),
  };
  check(
    "admin.persona.delete",
    "input",
    [preview, execute],
    [
      { ...preview, dryRun: false },
      { ...execute, dryRun: true },
      { ...execute, expectedConfigRevision: -1 },
      { ...execute, expectedDeleteDigest: "bad" },
    ],
  );
});

test("persona recovery confirms exactly one discard mode", () => {
  const op = "admin.persona.recover";
  const discard = {
    dryRun: false,
    discardIncompletePersonas: true,
    expectedIncompletePersonasDigest: "reviewed",
  };
  const remote = {
    dryRun: false,
    discardRemoteSave: true,
    expectedRemoteSaveDigest: "remote",
  };
  const turns = {
    dryRun: false,
    discardUndeliverableTurns: true,
    expectedUndeliverableDigest: "turns",
  };
  check(
    op,
    "input",
    [
      discard,
      {
        ...discard,
        personaId: "mira",
        discardRemoteSave: false,
        discardUndeliverableTurns: false,
      },
      remote,
      { ...turns, personaId: "mira" },
    ],
    [
      { dryRun: false, discardIncompletePersonas: true },
      { ...discard, dryRun: true },
      { ...discard, discardRemoteSave: true },
      { ...discard, discardUndeliverableTurns: true },
      { ...remote, personaId: "mira" },
      { ...turns, discardIncompletePersonas: true },
    ],
  );
  const remoteSavePending = { present: false, damaged: false, digest: null };
  const queues = {
    undeliverableTurns: [],
    totalUndeliverableTurns: 0,
    undeliverableDigest: null,
  };
  const preview = {
    ...queues,
    remoteSavePending,
    incompletePersonas: [{ personaId: "mira" }],
    incompletePersonasDigest: "reviewed",
  };
  check(
    op,
    "output",
    [
      preview,
      { ...preview, incompletePersonas: [], incompletePersonasDigest: null },
      queues,
      { remoteSavePending },
      { archivePath: "discarded-personas/incomplete/example" },
    ],
    [
      { ...queues, incompletePersonas: [] },
      { ...preview, incompletePersonasDigest: 42 },
    ],
  );
});
