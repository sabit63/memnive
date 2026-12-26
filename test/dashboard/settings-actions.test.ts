import assert from "node:assert/strict";
import test from "node:test";
import {
  applySettings,
  loadSettings,
  type SettingsChanges,
  type SettingsProgress,
} from "../../packages/dashboard/src/settings-actions.js";
import {
  modelEffect,
  newKey,
  selectionOf,
  settingsEntries,
  vectorEffect,
  type Edits,
} from "../../packages/dashboard/src/settings-entries.js";
import type { Entry } from "../../packages/dashboard/src/provider-edit.js";
import { failure, stub, type Call } from "./ui-fixture.js";

type Json = Record<string, unknown>;

const vector = (providerId: string, changes: Json = {}): Json => ({
  providerId,
  kind: "http_embedding",
  endpoint: "https://example.test/v1",
  modelId: "embedding-example",
  dimensions: 768,
  maxChars: 1500,
  state: "ready",
  ...changes,
});
const credentials = {
  generationModels: [
    {
      model: "synthetic-model",
      endpoint: "https://ai.example.test/v1",
      credential: { kind: "environment", variableName: "SYNTHETIC_KEY" },
      credentialState: "missing",
    },
  ],
  providers: [],
};
const editKey = (providerId: string) =>
  JSON.stringify([providerId, "https://example.test/v1", undefined]);

/** The page's entries for the listed Providers, by name. */
function page(items: Json[], selection: Json, edits: Edits = {}) {
  const list = { items, selection };
  const { vectors, models } = settingsEntries(list, credentials, edits);
  const entries = [...vectors, ...models];
  const entry = (name: string): Entry => {
    const found = entries.find((item) => item.name === name);
    assert.ok(found, name);
    return found;
  };
  return { current: selectionOf(list), entries, entry };
}

/** Applies changes and keeps what the page is told, in order. */
function apply(
  respond: (call: Call) => unknown,
  request: SettingsChanges,
): {
  calls: Call[];
  told: unknown[][];
  done: Promise<void>;
} {
  const { api, calls } = stub(respond);
  const told: unknown[][] = [];
  const progress: SettingsProgress = {
    onSaved: (entry, summary) =>
      told.push(["saved", entry.name, summary.providerId]),
    onSelected: (selection) => told.push(["selected", selection]),
    onPersona: (result) => told.push(["persona", result?.personaId]),
  };
  return { calls, told, done: applySettings(api, request, progress) };
}

const step = ({ operation, input, expectedConfigRevision }: Call) => [
  operation.replace("admin.", ""),
  input.mode ?? input.providerId ?? input.personaId,
  expectedConfigRevision,
];

void test("Each change is sent with the revision the one before it left", async () => {
  const { current, entries, entry } = page(
    [vector("in-use"), vector("spare")],
    { generation: null, vector: "in-use" },
    {
      [editKey("in-use")]: { timeoutSeconds: "45" },
      [editKey("spare")]: { timeoutSeconds: "45" },
    },
  );
  // The Worker's revisions leave gaps, so counting them up here would fail.
  const { calls, told, done } = apply(
    ({ operation, input }) => {
      switch (operation) {
        case "admin.provider.update":
          return {
            provider: input,
            configRevision: input.providerId === "spare" ? 5 : 20,
          };
        case "admin.provider.add":
          return input;
        case "admin.provider.select":
          return input.mode === "preview"
            ? {
                status: "planned",
                previous: current,
                previewPlanHash: "plan",
                configRevision: 5,
              }
            : { status: "applied", configRevision: 11 };
        default:
          return { personaId: input.personaId, configRevision: 30 };
      }
    },
    {
      revision: 2,
      current,
      entries,
      vector: entry("spare"),
      model: entry("synthetic-model"),
      persona: "sky",
    },
  );
  await done;
  assert.deepEqual(calls.map(step), [
    ["provider.update", "spare", 2],
    // Its reply tells no revision: the last one known stays.
    ["provider.add", "synthetic-model", 5],
    ["provider.select", "preview", 5],
    ["provider.select", "apply", 5],
    // What was in use changes last.
    ["provider.update", "in-use", 11],
    ["persona.select", "sky", 20],
  ]);
  assert.equal(calls[3]?.input.confirmedPlanHash, "plan");
  assert.equal(calls[3]?.input.expectedConfigRevision, 5);
  assert.equal(calls[5]?.input.expectedConfigRevision, 20);
  assert.deepEqual(told, [
    ["saved", "spare", "spare"],
    ["saved", "synthetic-model", "synthetic-model"],
    ["selected", { vector: "spare", generation: "synthetic-model" }],
    ["saved", "in-use", "in-use"],
    ["persona", "sky"],
  ]);
});

void test("A failure stops the rest and leaves told what was already applied", async () => {
  const { current, entries, entry } = page(
    ["first", "second", "third"].map((id) => vector(id)),
    { generation: null, vector: null },
    Object.fromEntries(
      ["first", "second", "third"].map((id) => [
        editKey(id),
        { timeoutSeconds: "45" },
      ]),
    ),
  );
  const { calls, told, done } = apply(
    ({ input }) =>
      input.providerId === "second"
        ? failure("CONFLICT", 409)
        : { provider: input, configRevision: 7 },
    { revision: 2, current, entries, vector: entry("third"), persona: null },
  );
  await assert.rejects(done, /^Error: second: This changed/u);
  assert.deepEqual(calls.map(step), [
    ["provider.update", "first", 2],
    ["provider.update", "second", 7],
  ]);
  assert.deepEqual(told, [["saved", "first", "first"]]);
});

void test("A selection the Worker already holds is not applied again, and the revision goes on", async () => {
  const { current, entries } = page([vector("first")], {
    generation: null,
    vector: "first",
  });
  const { calls, told, done } = apply(
    ({ operation, input }) =>
      operation === "admin.provider.select"
        ? { status: "already_selected", configRevision: 2 }
        : { personaId: input.personaId, configRevision: 3 },
    { revision: 2, current, entries, vector: null, persona: null },
  );
  await done;
  assert.deepEqual(calls.map(step), [
    ["provider.select", "preview", 2],
    ["persona.select", null, 2],
  ]);
  assert.deepEqual(told, [
    ["selected", undefined],
    ["persona", null],
  ]);
});

void test("A selection is not applied without a plan made from the one on screen", async () => {
  const { current, entries, entry } = page([vector("first")], {
    generation: null,
    vector: null,
  });
  const plan = {
    status: "planned",
    previous: current,
    previewPlanHash: "plan",
    configRevision: 2,
  };
  for (const [preview, message] of [
    [{ ...plan, previous: { ...current, vector: "other" } }, /changed since/u],
    [{ ...plan, configRevision: 3 }, /preview is unavailable/u],
    [{ ...plan, previewPlanHash: undefined }, /preview is unavailable/u],
  ] as const) {
    const { calls, told, done } = apply(() => preview, {
      revision: 2,
      current,
      entries,
      vector: entry("first"),
    });
    await assert.rejects(done, message);
    assert.deepEqual(calls.map(step), [["provider.select", "preview", 2]]);
    assert.deepEqual(told, []);
  }
  const refused = apply(
    ({ input }) => (input.mode === "preview" ? plan : { status: "planned" }),
    { revision: 2, current, entries, vector: entry("first") },
  );
  await assert.rejects(refused.done, /was not applied/u);
  assert.deepEqual(refused.told, []);
});

void test("Every endpoint is asked for its dimensions before anything is changed", async () => {
  const added = newKey(1);
  const { current, entries } = page(
    [vector("first")],
    { generation: null, vector: null },
    {
      [editKey("first")]: { timeoutSeconds: "45" },
      [added]: { modelId: "added", endpoint: "https://new.example.test/v1" },
    },
  );
  const request = { revision: 2, current, entries };
  for (const [reply, message] of [
    [{ status: "failed", diagnostic: { code: "TIMEOUT" } }, /^Error: added: /u],
    [{ status: "passed" }, /did not report the endpoint's dimensions/u],
  ] as const) {
    const { calls, told, done } = apply(() => reply, request);
    await assert.rejects(done, message);
    assert.deepEqual(calls.map(step), [["provider.test", "added", 2]]);
    assert.deepEqual(told, []);
  }
  const { calls, done } = apply(({ operation, input }) => {
    if (operation === "admin.provider.test")
      return { status: "passed", dimensions: 1536 };
    return operation === "admin.provider.add"
      ? input
      : { provider: input, configRevision: 3 };
  }, request);
  await done;
  assert.deepEqual(calls.map(step), [
    ["provider.test", "added", 2],
    ["provider.update", "first", 2],
    ["provider.add", "added", 3],
  ]);
  assert.equal(calls[2]?.input.dimensions, 1536);
});

void test("Nothing is sent without the revision the page was read at", async () => {
  const { current, entries } = page([], { generation: null, vector: null });
  const { calls, done } = apply(() => undefined, {
    current,
    entries,
    persona: null,
  });
  await assert.rejects(done, /revision is unavailable/u);
  assert.equal(calls.length, 0);
});

void test("Settings load without personas, and say why unless access is denied", async () => {
  const load = (inventory: unknown, revision: unknown = 2) =>
    loadSettings(
      stub(({ operation }) => {
        if (operation === "admin.config.get")
          return { key: "revision", value: revision };
        if (operation === "admin.provider.credentials") return credentials;
        return operation === "admin.persona.inventory" ? inventory : undefined;
      }).api,
    );
  const read = await load({ personas: [], personaId: null });
  assert.equal(read.revision, 2);
  assert.deepEqual(read.credentials, credentials);
  assert.deepEqual(read.inventory, { personas: [], personaId: null });
  assert.equal(read.personaError, undefined);

  const denied = await load(failure("SCOPE_DENIED", 403));
  assert.equal(denied.inventory, undefined);
  assert.equal(denied.personaError, undefined);

  const failed = await load(failure("STORAGE_UNAVAILABLE", 503));
  assert.equal(failed.inventory, undefined);
  assert.ok(failed.personaError);

  await assert.rejects(load({ personas: [] }, "2"), /revision is unavailable/u);
});

void test("The effect of a Vector change limits what personas send to those with embedding enabled", () => {
  const { entry } = page(
    [
      vector("first"),
      vector("same-target"),
      vector("other", { modelId: "another" }),
    ],
    { generation: null, vector: "first" },
  );
  const notice =
    " For personas with embedding enabled, their background texts and each message to them will also be sent to the new Vector provider.";
  const first = entry("first");
  const other = entry("other");
  assert.equal(
    vectorEffect(undefined, first, true),
    `Vectors are built.${notice}`,
  );
  assert.equal(
    vectorEffect(first, entry("same-target"), true),
    `Vectors are kept.${notice}`,
  );
  assert.equal(
    vectorEffect(first, other, true),
    `Vectors are deleted and rebuilt.${notice}`,
  );
  assert.equal(vectorEffect(first, undefined, true), "Vectors are deleted.");
  assert.equal(vectorEffect(undefined, undefined, false), undefined);
  assert.equal(vectorEffect(first, first, false), undefined);
  // The same Provider and model get nothing they did not get before.
  assert.equal(
    vectorEffect(first, { ...first, edit: { maxChars: "1000" } }, false),
    "Vectors are deleted and rebuilt.",
  );
});

void test("The effect of an AI model names a key that is not set until one is typed", () => {
  const { entry } = page([], { generation: null, vector: null });
  const model = entry("synthetic-model");
  assert.equal(modelEffect(), "AI work stops.");
  assert.match(modelEffect(model), /SYNTHETIC_KEY is not set\.$/u);
  assert.doesNotMatch(
    modelEffect({ ...model, edit: { apiKey: "synthetic" } }),
    /is not set/u,
  );
});
