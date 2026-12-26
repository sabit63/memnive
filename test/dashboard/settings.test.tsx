import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import test, { afterEach } from "node:test";
import { isDeepStrictEqual } from "node:util";
import React from "react";
import { adminOperationSchemas } from "@memnive/contracts";
import { App } from "../../packages/dashboard/src/app.js";
import { id, knownAt, scopeId } from "./knowledge-fixtures.js";
import {
  act,
  cleanup,
  failure,
  fireEvent,
  firstScope,
  globalScope,
  render,
  screen,
  stub,
  waitFor,
  within,
  type Call,
} from "./ui-fixture.js";
import "./settings-actions.test.js";

afterEach(cleanup);

// An element is never handed to assert.equal: when the check fails, node
// prints the element and, through it, the whole page, without bound.

type Json = Record<string, unknown>;
type KeyState = "available" | "missing";
const environment = (variableName: string) => ({
  kind: "environment",
  variableName,
});
const generationModels = [
  {
    model: "gpt-6-luna",
    endpoint: "https://api.openai.com/v1",
    credential: environment("OPENAI_API_KEY"),
    credentialState: "available",
  },
  {
    model: "claude-haiku-5-5",
    endpoint: "https://api.anthropic.com",
    credential: environment("ANTHROPIC_API_KEY"),
    credentialState: "missing",
  },
] as const;
const embedding = (providerId: string, changes: Json = {}) => ({
  providerId,
  kind: "http_embedding",
  endpoint: "https://example.test/v1",
  modelId: "embedding-example",
  dimensions: 768,
  maxChars: 5000,
  state: "ready",
  createdAt: knownAt,
  ...changes,
});
const persona = (personaId: string, seedName: string | null) => ({
  personaId,
  seedName,
  available: seedName !== null,
  learningEnabled: false,
  embeddingEnabled: false,
});
/** The operations the Worker takes only with the current revision. */
const writes = new Set([
  "admin.persona.select",
  "admin.provider.add",
  "admin.provider.remove",
  "admin.provider.select",
  "admin.provider.test",
  "admin.provider.update",
  "admin.scope.update",
  "admin.knowledge.rebuild",
  "admin.knowledge.rejudge",
]);

/** A Worker that keeps Providers, their selection and the configuration
 *  revision the way the real one does: it refuses a stale revision, a plan
 *  it did not preview and an ID in use, and its Provider requests and
 *  replies are checked against the contract. `instead` answers a call in
 *  its place. */
function settingsWorker(
  start: {
    items?: Json[];
    selection?: Json;
    personas?: Json[];
    personaId?: string;
    keys?: Record<string, readonly [string, KeyState]>;
    saved?: Record<string, string>;
    /** How many conversations of the sample Scope are outdated. */
    outdated?: number;
    logOf?: string;
  } = {},
  instead?: (call: Call) => unknown,
) {
  const state = {
    items: start.items ?? [],
    personaId: start.personaId ?? null,
    selection: { generation: null, vector: null, ...start.selection } as Json,
    keys: new Map(Object.entries(start.keys ?? {})),
    /** The API keys saved with a Provider, by its ID. */
    saved: new Map(Object.entries(start.saved ?? {})),
    scope: {
      ...firstScope,
      ...(start.logOf && { logOf: start.logOf }),
    } as Json,
    outdated: start.outdated ?? 0,
    revision: 2,
  };
  const stale = (call: Call) =>
    writes.has(call.operation) &&
    call.expectedConfigRevision !== state.revision;
  /** Whether the Worker has the key a Provider or a model needs. */
  const keyed = (id: unknown, settings?: Json) =>
    (settings?.apiKey === undefined
      ? state.saved.has(String(id))
      : settings.apiKey !== null) ||
    (state.keys.get(String(id))?.[1] ??
      generationModels.find(({ model }) => model === settings?.model)
        ?.credentialState) !== "missing";
  /** Keeps what a Provider's input says about its key, and answers with the
   *  summary, which says nothing of it. */
  const hold = ({ credential, apiKey, ...settings }: Json) => {
    const id = String(settings.providerId);
    if (apiKey === null) state.saved.delete(id);
    else if (typeof apiKey === "string") state.saved.set(id, apiKey);
    // The variable the Worker reads: the configured one, or the usual one of
    // a generation model.
    const usual = generationModels.find(
      ({ model }) => model === settings.model,
    );
    const name =
      (credential as Json | undefined)?.variableName ??
      usual?.credential.variableName;
    if (typeof name === "string")
      state.keys.set(id, [
        name,
        name === usual?.credential.variableName
          ? usual.credentialState
          : (state.keys.get(id)?.[1] ?? "available"),
      ]);
    else state.keys.delete(id);
    return {
      ...settings,
      state: keyed(id) ? "ready" : "disabled",
      createdAt: knownAt,
    };
  };
  const answer = (call: Call): unknown => {
    const { operation, input } = call;
    switch (operation) {
      case "admin.config.get":
        return { key: "revision", value: state.revision };
      case "admin.persona.inventory":
        return {
          personas: start.personas ?? [],
          personaId: state.personaId,
          configRevision: state.revision,
        };
      case "admin.persona.select":
        if (input.expectedConfigRevision !== state.revision)
          return failure("CONFLICT", 409);
        if (input.dryRun === false && state.personaId !== input.personaId) {
          state.personaId = input.personaId as string | null;
          state.revision += 1;
        }
        return { personaId: input.personaId, configRevision: state.revision };
      case "admin.scope.list":
        return {
          items: [
            state.scope,
            { ...globalScope, ...(start.logOf && { logScopeId: scopeId }) },
          ],
        };
      case "admin.scope.update": {
        const { scopeId: _, ...change } = input;
        state.scope = { ...state.scope, ...change };
        state.revision += 1;
        return state.scope;
      }
      case "admin.knowledge.sessions":
        return { items: [session(1)] };
      case "admin.knowledge.rebuild":
        return input.mode === "preview"
          ? {
              scopeId: input.scopeId,
              mode: "preview",
              sessions: 1,
              confirmation,
              notices: [],
            }
          : { scopeId: input.scopeId, mode: "execute", sessions: 1, topics: 2 };
      case "admin.knowledge.rejudge":
        return input.mode === "preview"
          ? {
              scopeId: input.scopeId,
              mode: "preview",
              entities: 12,
              confirmation,
              notices: [],
            }
          : { scopeId: input.scopeId, mode: "execute" };
      case "admin.knowledge.outdated":
        return {
          items: state.outdated
            ? [
                {
                  scopeId,
                  conversations:
                    state.outdated >= 100
                      ? { count: 100, more: true }
                      : { count: state.outdated, more: false },
                  entities: 12,
                },
              ]
            : [],
        };
      case "admin.provider.list":
        return { items: state.items, selection: state.selection };
      case "admin.provider.credentials":
        return {
          generationModels,
          providers: [...new Set([...state.keys.keys(), ...state.saved.keys()])]
            .sort((a, b) => a.localeCompare(b))
            .map((providerId) => {
              const key = state.keys.get(providerId);
              return {
                providerId,
                ...(key && { credential: environment(key[0]) }),
                credentialState: state.saved.has(providerId)
                  ? "saved"
                  : key?.[1],
              };
            }),
        };
      case "admin.provider.add": {
        const id = String(input.providerId);
        if (state.items.some((item) => item.providerId === id))
          return failure("CONFLICT", 409, undefined, "PROVIDER_EXISTS");
        const added = hold(input);
        state.items = [...state.items, added];
        return added;
      }
      case "admin.provider.update": {
        const id = input.providerId;
        if (!state.items.some((item) => item.providerId === id))
          return failure("NOT_FOUND", 404);
        const held = () => [
          state.items.map((item) => ({ ...item, observation: undefined })),
          new Map(state.saved),
          new Map(state.keys),
        ];
        const before = held();
        const updated = hold(input);
        state.items = state.items.map((item) =>
          item.providerId === id ? updated : item,
        );
        // What changes nothing leaves the revision as it is.
        if (!isDeepStrictEqual(held(), before)) state.revision += 1;
        return { provider: updated, configRevision: state.revision };
      }
      case "admin.provider.select": {
        if (input.expectedConfigRevision !== state.revision)
          return failure("CONFLICT", 409);
        for (const [id, kind] of [
          [input.generation, "generation"],
          [input.vector, "http_embedding"],
        ])
          if (
            id !== null &&
            !state.items.some(
              (item) => item.providerId === id && item.kind === kind,
            )
          )
            return failure("NOT_FOUND", 404);
        const selection = {
          generation: input.generation,
          vector: input.vector,
        };
        const plan = {
          previous: state.selection,
          selection,
          configRevision: state.revision,
        };
        const previewPlanHash = createHash("sha256")
          .update(JSON.stringify(plan))
          .digest("hex");
        const unchanged =
          JSON.stringify(plan.previous) === JSON.stringify(selection);
        if (input.mode !== "apply")
          return {
            ...plan,
            previewPlanHash,
            status: unchanged ? "already_selected" : "planned",
          };
        if (input.confirmedPlanHash !== previewPlanHash)
          return failure("CONFLICT", 409, undefined, "CONFIRMATION_REQUIRED");
        if (unchanged)
          return { ...plan, previewPlanHash, status: "already_selected" };
        state.selection = selection;
        state.revision += 1;
        return {
          ...plan,
          configRevision: state.revision,
          previewPlanHash,
          status: "applied",
        };
      }
      case "admin.provider.remove":
        if (!state.items.some((item) => item.providerId === input.providerId))
          return failure("NOT_FOUND", 404);
        if (Object.values(state.selection).includes(input.providerId))
          return failure("CONFLICT", 409, undefined, "PROVIDER_IN_USE");
        state.items = state.items.filter(
          (item) => item.providerId !== input.providerId,
        );
        state.keys.delete(String(input.providerId));
        state.saved.delete(String(input.providerId));
        return {
          id: "01700000-0000-7000-8000-000000000009",
          status: "removed",
          revision: 3,
        };
      case "admin.provider.test": {
        const tried = input.configuration as Json | undefined;
        if (!keyed(input.providerId, tried))
          return {
            providerId: input.providerId,
            status: "failed",
            diagnostic: { code: "CREDENTIAL_MISSING" },
          };
        // The endpoint's dimensions come back only when none were given.
        const found =
          tried?.kind === "http_embedding" && tried.dimensions === undefined;
        return {
          providerId: input.providerId,
          status: "passed",
          ...(found && { dimensions: 1536 }),
        };
      }
      default:
        return undefined;
    }
  };
  const worker = stub(async (call) => {
    const reply = stale(call)
      ? failure("CONFLICT", 409)
      : await (instead?.(call) ?? answer(call));
    const schema = (
      adminOperationSchemas as Partial<
        Record<string, (typeof adminOperationSchemas)["admin.provider.list"]>
      >
    )[call.operation];
    if (
      !schema ||
      !/^admin\.(provider|knowledge|persona)\./u.test(call.operation)
    )
      return reply;
    assert.ok(
      schema.input.safeParse(call.input).success,
      `${call.operation} input`,
    );
    if (!(reply instanceof Response))
      assert.ok(
        schema.output.safeParse(reply).success,
        `${call.operation} output`,
      );
    return reply;
  });
  const sent = (operation: string) =>
    worker.calls.filter((call) => call.operation === operation);
  return { ...worker, state, sent };
}

/** Opens Settings and waits for the Providers to be listed. */
async function launch(worker: { api: ReturnType<typeof stub>["api"] }) {
  window.localStorage.clear();
  window.location.hash = "#/settings";
  render(<App dashboardApi={worker.api} />);
  await screen.findByRole("region", { name: "AI" });
}
async function launchScope(
  worker: { api: ReturnType<typeof stub>["api"] },
  id = scopeId,
) {
  window.localStorage.clear();
  window.history.replaceState(null, "", id ? `#/scope?scope=${id}` : "#/scope");
  render(<App dashboardApi={worker.api} />);
  if (id) {
    await waitFor(() =>
      assert.ok(
        !screen.getAllByRole<HTMLButtonElement>("button", {
          name: "View sessions",
        })[0]!.disabled,
      ),
    );
  } else {
    await screen.findByRole("row", { name: /Sample/u });
  }
}

const area = (name: string) => within(screen.getByRole("region", { name }));
const row = (provider: string) =>
  screen.getByRole("row", { name: (name) => name.includes(`Use ${provider}`) });
const radio = (place: string, name: string) =>
  area(place).getByRole<HTMLInputElement>("radio", { name });
const apply = () =>
  screen.getByRole<HTMLButtonElement>("button", { name: "Apply" });
const dialog = () => within(screen.getByRole("dialog"));
/** Opens the settings of a Provider or a model with the button in its row. */
const open = (place: string, name: string) =>
  fireEvent.click(
    area(place).getByRole("button", { name: `${name} settings` }),
  );
const press = (name: string) =>
  fireEvent.click(dialog().getByRole("button", { name }));
const field = (name: string) => dialog().getByLabelText<HTMLInputElement>(name);
const fill = (values: Record<string, string>) => {
  for (const [name, value] of Object.entries(values))
    fireEvent.change(field(name), { target: { value } });
};
/** Waits until the open dialog takes a change. */
const takes = () =>
  waitFor(() => assert.ok(!field("API key").matches(":disabled")));
const closed = () => waitFor(() => assert.ok(!screen.queryByRole("dialog")));
/** Waits until the page has read the Worker again and takes a change. */
const ready = (place: string, name: string) =>
  waitFor(() => assert.equal(radio(place, name).disabled, false));
/** Waits until a choice is the one on screen and the page takes the next. */
const chosen = (place: string, name: string) =>
  waitFor(() => {
    assert.equal(radio(place, name).checked, true);
    assert.equal(radio(place, name).disabled, false);
  });
/** Applies what is changed on screen, says yes, and waits for the page to
 *  have read the result. */
async function applyChanges() {
  fireEvent.click(apply());
  press("Apply");
  await waitFor(() => {
    assert.ok(!screen.queryByRole("dialog"));
    assert.equal(radio("AI", "AI off").disabled, false);
  });
}

void test("A choice is applied with one button, after a yes, and a model is registered the first time it is applied", async () => {
  const worker = settingsWorker();
  await launch(worker);
  await chosen("AI", "AI off");
  assert.equal(apply().disabled, true);
  within(row("gpt-6-luna")).getByText("OPENAI_API_KEY");
  const claude = within(row("claude-haiku-5-5"));
  claude.getByText("ANTHROPIC_API_KEY");
  claude.getByText(/not set/iu);
  // Choosing changes nothing yet.
  fireEvent.click(radio("AI", "Use claude-haiku-5-5"));
  assert.equal(apply().disabled, false);
  assert.equal(worker.sent("admin.provider.add").length, 0);
  assert.equal(worker.sent("admin.provider.select").length, 0);
  apply().focus();
  fireEvent.click(apply());
  dialog().getByText("Off → claude-haiku-5-5");
  dialog().getByText(/ANTHROPIC_API_KEY is not set/u);
  dialog().getByText(
    /Conversations and thoughts for personas with learning enabled/u,
  );
  // No keeps the choice on screen and changes nothing.
  fireEvent.click(dialog().getByRole("button", { name: "Close dialog" }));
  assert.ok(!screen.queryByRole("dialog"));
  assert.ok(document.activeElement === apply());
  assert.equal(radio("AI", "Use claude-haiku-5-5").checked, true);
  assert.equal(worker.sent("admin.provider.select").length, 0);

  await applyChanges();
  screen.getByText("Changes applied.");
  assert.deepEqual(worker.sent("admin.provider.add")[0]?.input, {
    kind: "generation",
    providerId: "claude-haiku-5-5",
    model: "claude-haiku-5-5",
  });
  const [previewed, applied] = worker.sent("admin.provider.select");
  const selection = {
    generation: "claude-haiku-5-5",
    vector: null,
    expectedConfigRevision: 2,
  };
  assert.deepEqual(previewed?.input, { mode: "preview", ...selection });
  const { confirmedPlanHash, ...rest } = applied!.input;
  assert.deepEqual(rest, { mode: "apply", ...selection });
  assert.match(String(confirmedPlanHash), /^[0-9a-f]{64}$/u);
  assert.equal(previewed?.expectedConfigRevision, 2);
  assert.equal(applied?.expectedConfigRevision, 2);
  const selected = within(row("claude-haiku-5-5"));
  selected.getByText("In use");
  selected.getByText("ANTHROPIC_API_KEY");
  selected.getByText(/not set/iu);
  selected.getByText("disabled");
  assert.equal(apply().disabled, true);
  // Each later save starts from the revision the last one left, and the
  // registered Provider is used as it is.
  fireEvent.click(radio("AI", "AI off"));
  fireEvent.click(apply());
  dialog().getByText("claude-haiku-5-5 → Off");
  fireEvent.click(dialog().getByRole("button", { name: "Close dialog" }));
  await applyChanges();
  assert.equal(worker.state.selection.generation, null);
  fireEvent.click(radio("AI", "Use claude-haiku-5-5"));
  await applyChanges();
  assert.equal(worker.state.selection.generation, "claude-haiku-5-5");
  assert.equal(worker.sent("admin.provider.add").length, 1);
  assert.ok(!screen.queryByRole("alert"));
});

for (const stage of ["preview", "apply"]) {
  void test(`A save whose ${stage} failed after the model was registered is tried again without registering twice`, async () => {
    let fail = true;
    const worker = settingsWorker({}, ({ operation, input }) => {
      if (operation !== "admin.provider.select" || input.mode !== stage)
        return undefined;
      if (!fail) return undefined;
      fail = false;
      return failure("CONFLICT", 409);
    });
    await launch(worker);
    await chosen("AI", "AI off");
    fireEvent.click(radio("AI", "Use gpt-6-luna"));
    fireEvent.click(apply());
    const yes = dialog().getByRole<HTMLButtonElement>("button", {
      name: "Apply",
    });
    fireEvent.click(yes);
    // The question stays, with what went wrong.
    assert.equal(
      (await dialog().findByRole("alert")).textContent,
      "This changed since it was loaded. Refresh and try again.",
    );
    assert.equal(screen.getAllByRole("alert").length, 1);
    assert.equal(worker.state.selection.generation, null);
    await waitFor(() => assert.equal(yes.disabled, false));
    fireEvent.click(yes);
    await waitFor(() => assert.ok(!screen.queryByRole("dialog")));
    assert.equal(worker.state.selection.generation, "gpt-6-luna");
    assert.equal(worker.sent("admin.provider.add").length, 1);
    assert.ok(!screen.queryByRole("alert"));
  });
}

void test("An AI row stands for the Provider registered for its model and shows the variable it reads", async () => {
  const worker = settingsWorker({
    items: [
      {
        providerId: "work-claude",
        kind: "generation",
        model: "claude-haiku-5-5",
        state: "disabled",
        observation: { state: "disabled", failureCode: "CREDENTIAL_MISSING" },
        createdAt: knownAt,
      },
    ],
    keys: { "work-claude": ["WORK_CLAUDE_KEY", "missing"] },
  });
  await launch(worker);
  await chosen("AI", "AI off");
  const provider = within(row("claude-haiku-5-5"));
  provider.getByText(/work-claude/u);
  provider.getByText("WORK_CLAUDE_KEY");
  provider.getByText(/not set/iu);
  provider.getByText("disabled");
  open("AI", "claude-haiku-5-5");
  press("Test");
  await dialog().findByText("The API key is not set.");
  assert.deepEqual(worker.sent("admin.provider.test")[0]?.input, {
    providerId: "work-claude",
  });
  await takes();
  press("Close dialog");
  // A model with no Provider yet is tested as it would be registered.
  open("AI", "gpt-6-luna");
  press("Test");
  await dialog().findByText("Test passed.");
  assert.deepEqual(worker.sent("admin.provider.test")[1]?.input, {
    providerId: "gpt-6-luna",
    configuration: { kind: "generation", model: "gpt-6-luna", apiKey: null },
  });
  await takes();
  press("Close dialog");
  fireEvent.click(radio("AI", "Use claude-haiku-5-5"));
  fireEvent.click(apply());
  dialog().getByText("Off → claude-haiku-5-5");
  dialog().getByText(/WORK_CLAUDE_KEY is not set/u);
  press("Apply");
  await waitFor(() =>
    assert.equal(worker.state.selection.generation, "work-claude"),
  );
  assert.equal(worker.sent("admin.provider.add").length, 0);
});

void test("A save is not applied when the Worker's selection is not the one on screen", async () => {
  const worker = settingsWorker({
    items: [embedding("first"), embedding("other", { modelId: "another" })],
  });
  await launch(worker);
  await chosen("Vector", "Vector off");
  // Changed behind the page: from Off nothing would be deleted, from
  // `first` its Vectors would.
  worker.state.selection = { generation: null, vector: "first" };
  fireEvent.click(radio("Vector", "Use other"));
  fireEvent.click(apply());
  dialog().getByText("Off → other");
  const yes = dialog().getByRole<HTMLButtonElement>("button", {
    name: "Apply",
  });
  fireEvent.click(yes);
  assert.equal(
    (await dialog().findByRole("alert")).textContent,
    "This changed since it was loaded. Try again.",
  );
  assert.equal(worker.state.selection.vector, "first");
  assert.ok(
    worker
      .sent("admin.provider.select")
      .every((call) => call.input.mode === "preview"),
  );
  // The page has read the Worker again, and the question says what the
  // change now does.
  await dialog().findByText("first → other");
  await waitFor(() => assert.equal(yes.disabled, false));
  fireEvent.click(yes);
  await waitFor(() => assert.equal(worker.state.selection.vector, "other"));
});

void test("The question says what a Vector change does to the stored Vectors", async () => {
  const worker = settingsWorker({
    items: [
      embedding("first"),
      embedding("same-target", { minSimilarity: 0.9, textsPerCall: 2 }),
      embedding("other", { modelId: "another-model" }),
    ],
  });
  await launch(worker);
  await chosen("Vector", "Vector off");
  /** Chooses a Provider and opens the question about saving it. */
  const asks = (name: string, change: string, effect: RegExp) => {
    fireEvent.click(radio("Vector", name));
    fireEvent.click(apply());
    dialog().getByText(change);
    dialog().getByText(effect);
  };
  const yes = async () => {
    press("Apply");
    await waitFor(() => {
      assert.ok(!screen.queryByRole("dialog"));
      assert.equal(radio("Vector", "Vector off").disabled, false);
    });
  };
  asks("Use first", "Off → first", /built/u);
  await yes();
  assert.equal(worker.state.selection.vector, "first");
  within(row("first")).getByText("In use");
  // The same endpoint, model, dimensions and chunk size keep the Vectors.
  asks("Use same-target", "first → same-target", /kept/u);
  await yes();
  assert.equal(worker.state.selection.vector, "same-target");

  assert.equal(
    worker.state.items.find((item) => item.providerId === "same-target")
      ?.textsPerCall,
    2,
  );

  // Not registered yet, it has no dimensions to compare.
  fireEvent.click(screen.getByRole("button", { name: "Add Vector Provider" }));
  fill({
    "Provider ID": "twin",
    "Model ID": "embedding-example",
    Endpoint: "https://example.test/v1",
    "Maximum characters": "5000",
  });
  press("Close dialog");
  asks("Use twin", "same-target → twin", /kept if the dimensions/u);
  press("Close dialog");
  open("Vector", "twin");
  press("Discard changes");

  asks("Use other", "same-target → other", /deleted and rebuilt/u);
  fireEvent.click(dialog().getByRole("button", { name: "Close dialog" }));
  // The choice stays on screen, and the row in use is still marked.
  assert.equal(radio("Vector", "Use other").checked, true);
  within(row("same-target")).getByText("In use");
  assert.equal(worker.state.selection.vector, "same-target");
  assert.equal(apply().disabled, false);
  // Back on the Provider in use, there is nothing to save.
  fireEvent.click(radio("Vector", "Use same-target"));
  assert.equal(apply().disabled, true);

  asks("Vector off", "same-target → Off", /deleted/u);
  await yes();
  assert.equal(worker.state.selection.vector, null);
  assert.ok(!screen.queryByRole("alert"));
});

void test("One save applies the Vector and the AI choice together", async () => {
  const worker = settingsWorker({ items: [embedding("first")] });
  await launch(worker);
  await chosen("AI", "AI off");
  fireEvent.click(radio("Vector", "Use first"));
  fireEvent.click(radio("AI", "Use gpt-6-luna"));
  fireEvent.click(apply());
  dialog().getByText("Off → first");
  dialog().getByText("Off → gpt-6-luna");
  press("Apply");
  await waitFor(() => assert.ok(!screen.queryByRole("dialog")));
  assert.deepEqual(worker.state.selection, {
    generation: "gpt-6-luna",
    vector: "first",
  });
  assert.deepEqual(
    worker.sent("admin.provider.select").map((call) => call.input.mode),
    ["preview", "apply"],
  );
});

void test("Personas with the same name are selected by ID after the Provider change and can be turned off", async () => {
  const worker = settingsWorker({
    items: [embedding("first")],
    personas: [
      persona("sky", "Mira"),
      persona("snow", "Mira"),
      persona("broken", null),
    ],
    personaId: "sky",
  });
  await launch(worker);
  await chosen("Persona", "Use Mira (sky)");
  within(row("Mira (sky)")).getByText("sky");
  within(row("Mira (sky)")).getByText("In use");
  assert.deepEqual(
    area("Persona")
      .getAllByRole("radio")
      .map((item) => item.getAttribute("aria-label")),
    ["Persona off", "Use Mira (sky)", "Use Mira (snow)", "Use broken"],
  );
  fireEvent.click(radio("Persona", "Use Mira (snow)"));
  fireEvent.click(radio("Vector", "Use first"));
  fireEvent.click(apply());
  dialog().getByText("Off → first");
  dialog().getByText("Mira (sky) → Mira (snow)");
  assert.equal(worker.sent("admin.persona.select").length, 0);
  press("Apply");
  await closed();
  await chosen("Persona", "Use Mira (snow)");
  within(row("Mira (snow)")).getByText("In use");
  const [select] = worker.sent("admin.persona.select");
  assert.equal(select?.expectedConfigRevision, 3);
  assert.deepEqual(select?.input, {
    personaId: "snow",
    dryRun: false,
    expectedConfigRevision: 3,
  });
  assert.equal(apply().disabled, true);
  fireEvent.click(radio("Persona", "Persona off"));
  fireEvent.click(apply());
  dialog().getByText("Mira (snow) → Off");
  press("Apply");
  await closed();
  await chosen("Persona", "Persona off");
  assert.equal(worker.state.personaId, null);
  assert.equal(worker.state.revision, 5);
});

void test("A saved Persona stays in use when the following settings read fails", async () => {
  let down = false;
  const worker = settingsWorker(
    { personas: [persona("sky", "Mira")] },
    ({ operation }) =>
      down && operation === "admin.provider.list"
        ? failure("INTERNAL", 500)
        : undefined,
  );
  await launch(worker);
  await chosen("Persona", "Persona off");
  fireEvent.click(radio("Persona", "Use Mira (sky)"));
  fireEvent.click(apply());
  down = true;
  press("Apply");
  await screen.findByRole("alert");
  assert.equal(worker.state.personaId, "sky");
  assert.equal(radio("Persona", "Use Mira (sky)").checked, true);
  within(row("Mira (sky)")).getByText("In use");
  assert.equal(radio("Persona", "Persona off").checked, false);
});

void test("A failed Persona change keeps only the unapplied choice for retry", async () => {
  let fail = true;
  const worker = settingsWorker(
    { items: [embedding("first")], personas: [persona("sky", "Mira")] },
    ({ operation }) =>
      operation === "admin.persona.select" && fail
        ? failure("CONFLICT", 409)
        : undefined,
  );
  await launch(worker);
  fireEvent.click(radio("Vector", "Use first"));
  fireEvent.click(radio("Persona", "Use Mira (sky)"));
  fireEvent.click(apply());
  press("Apply");
  await dialog().findByRole("alert");
  await chosen("Vector", "Use first");
  assert.equal(worker.state.selection.vector, "first");
  assert.equal(worker.state.personaId, null);
  assert.ok(!dialog().queryByText("Off → first"));
  dialog().getByText("Off → Mira (sky)");
  fail = false;
  press("Apply");
  await closed();
  await chosen("Persona", "Use Mira (sky)");
  assert.equal(worker.state.personaId, "sky");
  assert.equal(worker.sent("admin.provider.select").length, 2);
});

for (const [choice, start, target] of [
  ["Use Mira (sky)", null, "sky"],
  ["Persona off", "sky", null],
] as const)
  void test(`An unapplied Persona choice (${choice}) outlives a failed read of the personas`, async () => {
    let fail = false;
    const worker = settingsWorker(
      {
        items: [embedding("first")],
        personas: [persona("sky", "Mira")],
        ...(start && { personaId: start }),
      },
      ({ operation }) =>
        fail &&
        ["admin.persona.select", "admin.persona.inventory"].includes(operation)
          ? failure("INTERNAL", 500)
          : undefined,
    );
    await launch(worker);
    fireEvent.click(radio("Vector", "Use first"));
    fireEvent.click(radio("Persona", choice));
    fireEvent.click(apply());
    fail = true;
    press("Apply");
    await chosen("Vector", "Use first");
    await closed();
    area("Persona").getByRole("alert");
    assert.equal(worker.state.selection.vector, "first");
    assert.equal(worker.state.personaId, start);
    // Nothing can be applied while the personas are unknown.
    assert.equal(apply().disabled, true);

    fail = false;
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await waitFor(() => assert.equal(radio("Persona", choice).checked, true));
    await waitFor(() => assert.equal(apply().disabled, false));
    await applyChanges();
    assert.equal(worker.state.personaId, target);
    assert.equal(worker.sent("admin.persona.select").length, 2);
    assert.equal(apply().disabled, true);
  });

void test("A kept Persona choice is dropped when the personas read again already have it in use", async () => {
  let fail = false;
  const worker = settingsWorker(
    { personas: [persona("sky", "Mira"), persona("snow", "Yuki")] },
    ({ operation }) =>
      fail && operation === "admin.persona.inventory"
        ? failure("INTERNAL", 500)
        : undefined,
  );
  await launch(worker);
  const refresh = () =>
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
  fireEvent.click(radio("Persona", "Use Mira (sky)"));
  fail = true;
  refresh();
  await waitFor(() => area("Persona").getByRole("alert"));
  fail = false;
  worker.state.personaId = "sky";
  refresh();
  await waitFor(() => within(row("Mira (sky)")).getByText("In use"));
  assert.equal(apply().disabled, true);
  // Dropped, it does not return once another persona is in use.
  worker.state.personaId = "snow";
  refresh();
  await waitFor(() => within(row("Yuki (snow)")).getByText("In use"));
  assert.equal(radio("Persona", "Use Yuki (snow)").checked, true);
  assert.equal(apply().disabled, true);
});

void test("A stale Persona choice is refused and the new selection is read before retry", async () => {
  const worker = settingsWorker({
    personas: [persona("sky", "Mira"), persona("snow", "Yuki")],
  });
  await launch(worker);
  fireEvent.click(radio("Persona", "Use Yuki (snow)"));
  fireEvent.click(apply());
  dialog().getByText("Off → Yuki (snow)");
  worker.state.personaId = "sky";
  worker.state.revision += 1;
  press("Apply");
  await dialog().findByRole("alert");
  await dialog().findByText("Mira (sky) → Yuki (snow)");
  assert.equal(worker.state.personaId, "sky");
  press("Apply");
  await closed();
  await chosen("Persona", "Use Yuki (snow)");
  assert.equal(worker.state.personaId, "snow");
});

void test("Vector and AI remain usable when Persona access is denied", async () => {
  const worker = settingsWorker(
    { items: [embedding("first")], personaId: "sky" },
    ({ operation }) =>
      operation === "admin.persona.inventory"
        ? failure("SCOPE_DENIED", 403)
        : undefined,
  );
  await launch(worker);
  assert.ok(!screen.queryByRole("region", { name: "Persona" }));
  assert.ok(!screen.queryByRole("alert"));
  fireEvent.click(radio("Vector", "Use first"));
  fireEvent.click(radio("AI", "Use gpt-6-luna"));
  await applyChanges();
  assert.deepEqual(worker.state.selection, {
    vector: "first",
    generation: "gpt-6-luna",
  });
  assert.equal(worker.sent("admin.persona.select").length, 0);
  assert.ok(!screen.queryByRole("alert"));
});

void test("Persona inventory errors stay in Persona while Vector and AI edits apply", async () => {
  const worker = settingsWorker(
    { items: [embedding("first")], personaId: "sky" },
    ({ operation }) =>
      operation === "admin.persona.inventory"
        ? failure("INTERNAL", 500)
        : undefined,
  );
  await launch(worker);
  assert.equal(
    area("Persona").getByRole("alert").textContent,
    "The Worker encountered an error. Check Worker logs and try again.",
  );
  for (const [place, name] of [
    ["Vector", "first"],
    ["AI", "gpt-6-luna"],
  ] as const) {
    open(place, name);
    fill({ "API key": "synthetic-key" });
    press("Close dialog");
    fireEvent.click(radio(place, `Use ${name}`));
  }
  await applyChanges();
  assert.deepEqual(worker.state.selection, {
    vector: "first",
    generation: "gpt-6-luna",
  });
  assert.equal(worker.state.saved.get("first"), "synthetic-key");
  assert.equal(worker.state.saved.get("gpt-6-luna"), "synthetic-key");
  assert.equal(worker.sent("admin.persona.select").length, 0);
  await chosen("Vector", "Use first");
  await chosen("AI", "Use gpt-6-luna");
  area("Persona").getByRole("alert");
});

void test("Unavailable personas show only their ID and cannot be selected", async () => {
  const worker = settingsWorker({
    personas: [{ ...persona("lost", null), seedName: "Private name" }],
  });
  await launch(worker);
  await chosen("Persona", "Persona off");
  assert.equal(radio("Persona", "Use lost").disabled, true);
  within(row("lost")).getByText("lost");
  within(row("lost")).getByText("Unavailable");
  assert.ok(!screen.queryByText(/Private name/u));
  fireEvent.click(row("lost"));
  assert.equal(apply().disabled, true);
  assert.equal(worker.sent("admin.persona.select").length, 0);
});

void test("Persona is hidden when empty, but a lost selection can be cleared", async () => {
  await launch(settingsWorker({ personas: [] }));
  assert.ok(!screen.queryByRole("region", { name: "Persona" }));
  cleanup();
  const worker = settingsWorker({
    personaId: "lost",
    personas: [persona("lost", null)],
  });
  await launch(worker);
  await chosen("Persona", "Use lost");
  area("Persona").getByText("In use");
  area("Persona").getByText("Unavailable");
  fireEvent.click(radio("Persona", "Persona off"));
  assert.equal(apply().disabled, false);
  fireEvent.click(radio("Persona", "Use lost"));
  assert.equal(apply().disabled, true);
  assert.equal(worker.sent("admin.persona.select").length, 0);
  fireEvent.click(radio("Persona", "Persona off"));
  fireEvent.click(apply());
  dialog().getByText("lost → Off");
  press("Apply");
  await closed();
  await ready("AI", "AI off");
  assert.equal(worker.state.personaId, null);
  assert.equal(radio("Persona", "Use lost").disabled, true);
  assert.ok(!area("Persona").queryByText("In use"));
});

void test("Settings that could not be read take no change until they are read again", async () => {
  let down = true;
  const worker = settingsWorker({}, ({ operation }) =>
    operation === "admin.provider.credentials" && down
      ? failure("INTERNAL", 500)
      : undefined,
  );
  window.localStorage.clear();
  window.location.hash = "#/settings";
  render(<App dashboardApi={worker.api} />);
  assert.equal(
    (await screen.findByRole("alert")).textContent,
    "The Worker encountered an error. Check Worker logs and try again.",
  );
  assert.ok(!screen.queryByRole("region", { name: "AI" }));
  down = false;
  fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
  await chosen("AI", "AI off");
  assert.ok(!screen.queryByRole("alert"));
});

void test("An API key is applied to an AI model, tested before that, and never shown again", async () => {
  const worker = settingsWorker();
  await launch(worker);
  await chosen("AI", "AI off");
  open("AI", "claude-haiku-5-5");
  press("Test");
  await dialog().findByText("The API key is not set.");
  await takes();
  // A pasted key loses the line break that came with it.
  fill({ "API key": "synthetic-key-1\n" });
  // The result was about the settings before.
  assert.ok(!dialog().queryByText("The API key is not set."));
  press("Test");
  await dialog().findByText("Test passed.");
  const model = { kind: "generation", model: "claude-haiku-5-5" };
  assert.deepEqual(worker.sent("admin.provider.test").at(-1)?.input, {
    providerId: "claude-haiku-5-5",
    configuration: { ...model, apiKey: "synthetic-key-1" },
  });
  await takes();
  press("Close dialog");
  assert.equal(worker.sent("admin.provider.add").length, 0);
  fireEvent.click(apply());
  dialog().getByText("API key: set");
  press("Close dialog");
  assert.ok(!document.body.textContent!.includes("synthetic"));
  await applyChanges();
  assert.equal(worker.state.saved.get("claude-haiku-5-5"), "synthetic-key-1");
  // The model is registered, and the one in use stays as it was.
  assert.equal(worker.state.selection.generation, null);
  within(row("claude-haiku-5-5")).getByText("Saved");

  open("AI", "claude-haiku-5-5");
  assert.ok(field("API key").value);
  assert.ok(!field("API key").value.includes("synthetic"));
  // Untouched, the saved key is the one that is tested.
  press("Test");
  await dialog().findByText("Test passed.");
  assert.deepEqual(worker.sent("admin.provider.test").at(-1)?.input, {
    providerId: "claude-haiku-5-5",
  });
  await takes();
  // Typed behind what stands for the saved key, only the new text counts.
  fill({ "API key": `${field("API key").value}synthetic-key-2` });
  press("Close dialog");
  await applyChanges();
  assert.deepEqual(worker.sent("admin.provider.update")[0]?.input, {
    ...model,
    providerId: "claude-haiku-5-5",
    credential: environment("ANTHROPIC_API_KEY"),
    apiKey: "synthetic-key-2",
  });

  // Cleared, the key is read from the variable again.
  open("AI", "claude-haiku-5-5");
  fill({ "API key": "" });
  press("Close dialog");
  await applyChanges();
  assert.equal(worker.state.saved.size, 0);
  within(row("claude-haiku-5-5")).getByText("ANTHROPIC_API_KEY");
  assert.ok(!screen.queryByRole("alert"));
});

void test("What is typed into the settings waits on the page until it is applied", async () => {
  const worker = settingsWorker({
    items: [embedding("first"), embedding("second")],
    selection: { vector: "first" },
    saved: { first: "synthetic-key" },
  });
  await launch(worker);
  await chosen("Vector", "Use first");
  assert.equal(apply().disabled, true);
  open("Vector", "first");
  assert.ok(!dialog().queryByRole("button", { name: "Save" }));
  fill({ "Timeout (seconds)": "45", "API key": "synthetic-typed" });
  fireEvent.keyDown(document, { key: "Escape" });
  assert.equal(apply().disabled, false);
  open("Vector", "second");
  fill({ "Minimum similarity": "0.9" });
  press("Close dialog");
  assert.equal(worker.sent("admin.provider.update").length, 0);

  // Opened again, the settings show what is to be.
  open("Vector", "first");
  assert.equal(field("Timeout (seconds)").value, "45");
  assert.equal(field("API key").value, "synthetic-typed");
  // Discarded, they are those the Worker holds, the saved key with them.
  press("Discard changes");
  assert.equal(field("Timeout (seconds)").value, "30");
  assert.ok(!field("API key").value.includes("synthetic"));
  // What is typed back to the same value changes nothing either.
  fill({ "Timeout (seconds)": "45" });
  fill({ "Timeout (seconds)": "30" });
  press("Close dialog");
  fireEvent.click(apply());
  dialog().getByText("second");
  dialog().getByText("Minimum similarity: 0.78 → 0.9");
  assert.ok(!dialog().queryByText(/Timeout|API key/u));
  press("Apply");
  await closed();
  assert.deepEqual(
    worker.sent("admin.provider.update").map(({ input }) => input.providerId),
    ["second"],
  );
  await ready("Vector", "Use first");
  assert.equal(apply().disabled, true);
});

void test("Choices and settings are applied together, and what is in use changes last", async () => {
  const worker = settingsWorker({
    items: [embedding("first"), embedding("second")],
    selection: { vector: "first" },
  });
  await launch(worker);
  await chosen("Vector", "Use first");
  for (const name of ["first", "second"]) {
    open("Vector", name);
    fill({ "Maximum characters": "1000" });
    press("Close dialog");
  }
  fireEvent.click(radio("Vector", "Use second"));
  open("AI", "gpt-6-luna");
  fill({ "API key": "synthetic-key" });
  press("Close dialog");
  fireEvent.click(radio("AI", "Use gpt-6-luna"));
  fireEvent.click(apply());
  dialog().getByText("first → second");
  dialog().getByText("Off → gpt-6-luna");
  dialog().getByText(/Vectors are deleted and rebuilt\./u);
  dialog().getByText(
    /For personas with embedding enabled, their background texts and each message to them/u,
  );
  press("Apply");
  await closed();
  assert.deepEqual(
    worker.calls
      .filter(({ operation, input }) =>
        operation === "admin.provider.select"
          ? input.mode === "apply"
          : /provider\.(add|update)$/u.test(operation),
      )
      .map(({ operation, input }) => [operation, input.providerId]),
    [
      ["admin.provider.update", "second"],
      ["admin.provider.add", "gpt-6-luna"],
      ["admin.provider.select", undefined],
      // Its Vectors are not made anew: it is no longer used.
      ["admin.provider.update", "first"],
    ],
  );
  assert.deepEqual(worker.state.selection, {
    generation: "gpt-6-luna",
    vector: "second",
  });
  await chosen("Vector", "Use second");
  assert.equal(apply().disabled, true);
  assert.ok(!screen.queryByRole("alert"));
});

void test("After a failure only what is left is applied again", async () => {
  let fail = true;
  const worker = settingsWorker(
    { items: [embedding("first"), embedding("second")] },
    ({ operation, input }) =>
      fail &&
      operation === "admin.provider.update" &&
      input.providerId === "second"
        ? failure("STORAGE_UNAVAILABLE", 503)
        : undefined,
  );
  await launch(worker);
  await chosen("Vector", "Vector off");
  for (const name of ["first", "second"]) {
    open("Vector", name);
    fill({ "Timeout (seconds)": "45" });
    press("Close dialog");
  }
  fireEvent.click(apply());
  press("Apply");
  assert.match((await dialog().findByRole("alert")).textContent!, /^second: /u);
  assert.ok(!dialog().queryByText("first"));
  fail = false;
  await ready("Vector", "Vector off");
  press("Apply");
  await closed();
  assert.deepEqual(
    worker.sent("admin.provider.update").map(({ input }) => input.providerId),
    ["first", "second", "second"],
  );
});

void test("A change made by someone else halfway stops the rest", async () => {
  // Typing the saved key again changes nothing, so the Worker's revision is
  // the other change's alone.
  for (const change of [
    { "Timeout (seconds)": "45" },
    { "API key": "synthetic-key" },
  ]) {
    const worker = settingsWorker(
      {
        items: ["first", "second"].map((id) =>
          embedding(id, {
            minSimilarity: 0.78,
            entityMinSimilarity: 0.8,
            timeoutSeconds: 30,
          }),
        ),
        saved: { first: "synthetic-key" },
      },
      ({ operation, input }) => {
        // Comes in right after the first change.
        if (
          operation === "admin.provider.update" &&
          input.providerId === "first"
        )
          queueMicrotask(() => {
            worker.state.items = worker.state.items.map((item) =>
              item.providerId === "second" ? { ...item, maxChars: 99 } : item,
            );
            worker.state.revision += 1;
          });
        return undefined;
      },
    );
    await launch(worker);
    await chosen("Vector", "Vector off");
    open("Vector", "first");
    fill(change);
    press("Close dialog");
    open("Vector", "second");
    fill({ "Timeout (seconds)": "45" });
    press("Close dialog");
    fireEvent.click(apply());
    press("Apply");
    assert.match(
      (await dialog().findByRole("alert")).textContent!,
      /^second: This changed/u,
    );
    // The other pages are told to read what was applied.
    screen.getByText("Some changes were applied.");
    assert.equal(worker.state.items[1]?.maxChars, 99);
    assert.equal(worker.state.items[1]?.timeoutSeconds, 30);
    cleanup();
  }
});

void test("A typed API key does not follow a Provider to an endpoint set elsewhere", async () => {
  const worker = settingsWorker({ items: [embedding("first")] });
  await launch(worker);
  await chosen("Vector", "Vector off");
  open("Vector", "first");
  fill({ "API key": "synthetic-key" });
  worker.state.items = [
    embedding("first", { endpoint: "https://elsewhere.test/v1" }),
  ];
  worker.state.revision += 1;
  // It is not sent there by a test either.
  press("Test");
  assert.match(
    (await dialog().findByRole("alert")).textContent!,
    /^This changed since/u,
  );
  await waitFor(() =>
    assert.equal(field("Endpoint").value, "https://elsewhere.test/v1"),
  );
  assert.equal(field("API key").value, "");
  press("Close dialog");
  assert.equal(apply().disabled, true);
});

void test("A typed API key stays with the Provider it was typed for", async () => {
  const model = {
    kind: "generation",
    model: "gpt-6-luna",
    state: "ready",
    createdAt: knownAt,
  };
  const worker = settingsWorker({
    items: [
      { providerId: "work-gpt", ...model },
      { providerId: "gpt-6-luna", ...model },
    ],
    selection: { generation: "work-gpt" },
  });
  await launch(worker);
  await chosen("AI", "Use gpt-6-luna");
  open("AI", "gpt-6-luna");
  fill({ "API key": "synthetic-key" });
  press("Close dialog");
  assert.equal(apply().disabled, false);
  // The row now stands for the other Provider of the same model.
  worker.state.selection = { generation: null, vector: null };
  fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
  await chosen("AI", "AI off");
  assert.equal(apply().disabled, true);
});

void test("A typed API key does not reach another model registered under the same ID", async () => {
  const worker = settingsWorker({
    items: [
      {
        providerId: "gpt-6-luna",
        kind: "generation",
        model: "claude-haiku-5-5",
        state: "ready",
        createdAt: knownAt,
      },
    ],
  });
  await launch(worker);
  await chosen("AI", "AI off");
  open("AI", "gpt-6-luna");
  fill({ "API key": "synthetic-key" });
  press("Close dialog");
  open("AI", "claude-haiku-5-5");
  assert.equal(field("API key").value, "");
});

void test("A test says nothing of an endpoint set elsewhere while it ran", async () => {
  let finish = () => {};
  const worker = settingsWorker(
    { items: [embedding("first")] },
    ({ operation }) =>
      operation === "admin.provider.test"
        ? new Promise((resolve) => {
            finish = () => resolve({ providerId: "first", status: "passed" });
          })
        : undefined,
  );
  await launch(worker);
  await chosen("Vector", "Vector off");
  open("Vector", "first");
  press("Test");
  await waitFor(() =>
    assert.equal(worker.sent("admin.provider.test").length, 1),
  );
  worker.state.items = [
    embedding("first", { endpoint: "https://elsewhere.test/v1" }),
  ];
  worker.state.revision += 1;
  finish();
  await waitFor(() =>
    assert.equal(field("Endpoint").value, "https://elsewhere.test/v1"),
  );
  await takes();
  assert.ok(!dialog().queryByText(/Test passed/u));
});

void test("What was typed back does not return as a change when the Worker's settings move", async () => {
  const worker = settingsWorker({ items: [embedding("first")] });
  await launch(worker);
  await chosen("Vector", "Vector off");
  open("Vector", "first");
  fill({ "Maximum characters": "45", "API key": "synthetic-key" });
  // The same number and the same text, though not typed the same.
  fill({
    "Maximum characters": "5000.0",
    "Model ID": " embedding-example ",
    "API key": "",
  });
  // What is typed stays as it is until the field is left.
  assert.equal(field("Maximum characters").value, "5000.0");
  press("Close dialog");
  worker.state.items = [
    embedding("first", { maxChars: 1000, modelId: "another" }),
  ];
  worker.state.saved.set("first", "synthetic-saved");
  fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
  await waitFor(() => within(row("first")).getByText("Saved"));
  await ready("Vector", "Vector off");
  assert.equal(apply().disabled, true);
  open("Vector", "first");
  assert.equal(field("Maximum characters").value, "1000");
  // The same holds for settings read again while the dialog is open.
  fill({ "Maximum characters": "1000.0" });
  fireEvent.blur(field("Maximum characters"));
  worker.state.items = [
    embedding("first", { maxChars: 2000, modelId: "another" }),
  ];
  press("Test");
  await waitFor(() => assert.equal(field("Maximum characters").value, "2000"));
});

void test("Settings the Worker cannot take are opened instead of applied", async () => {
  const worker = settingsWorker({ items: [embedding("first")] });
  await launch(worker);
  await chosen("Vector", "Vector off");
  for (const [name, wrong, right] of [
    ["Endpoint", "", "https://example.test/v2"],
    ["Endpoint", "ftp://example.test/v1", "https://example.test/v3"],
    ["Endpoint", "https://example.test/v1?a=b", "https://example.test/v4"],
    ["Endpoint", "https://a:b@example.test/v1", "https://example.test/v5"],
    ["Timeout (seconds)", "0", "60"],
    ["Minimum similarity", "1.5", "0.5"],
    ["API key", "é", "synthetic-key"],
  ] as const) {
    open("Vector", "first");
    fill({ [name]: wrong });
    press("Close dialog");
    fireEvent.click(apply());
    assert.equal(field("Provider ID").value, "first");
    assert.equal(field(name).validity.valid, false);
    fill({ [name]: right });
    press("Close dialog");
  }
  await applyChanges();
  assert.equal(worker.sent("admin.provider.update").length, 1);
});

void test("A click on a row chooses it, and on the chosen one opens its settings", async () => {
  const worker = settingsWorker({
    items: [embedding("first"), embedding("second")],
    selection: { vector: "first" },
  });
  await launch(worker);
  await chosen("Vector", "Use first");
  fireEvent.click(within(row("second")).getByText(/dimensions/u));
  fireEvent.click(within(row("gpt-6-luna")).getByText("OPENAI_API_KEY"));
  assert.ok(!screen.queryByRole("dialog"));
  assert.equal(radio("Vector", "Use second").checked, true);
  assert.equal(radio("AI", "Use gpt-6-luna").checked, true);

  // The button at the end opens a row and leaves the choice as it is.
  open("Vector", "first");
  assert.equal(field("Provider ID").value, "first");
  press("Close dialog");
  assert.equal(radio("Vector", "Use second").checked, true);

  fireEvent.click(within(row("second")).getByText(/dimensions/u));
  assert.equal(field("Endpoint").value, "https://example.test/v1");
  // An ID names its Provider for good.
  assert.equal(field("Provider ID").value, "second");
  assert.equal(field("Provider ID").disabled, true);
  press("Close dialog");
  fireEvent.click(within(row("gpt-6-luna")).getByText("OPENAI_API_KEY"));
  for (const [name, value] of [
    ["Model ID", "gpt-6-luna"],
    ["Endpoint", "https://api.openai.com/v1"],
  ] as const) {
    assert.equal(field(name).value, value);
    assert.equal(field(name).disabled, true);
  }
  press("Close dialog");

  // Off is chosen the same way, and has nothing to open.
  const off = area("Vector").getByText("Off");
  fireEvent.click(off);
  assert.equal(radio("Vector", "Vector off").checked, true);
  fireEvent.click(off);
  assert.ok(!screen.queryByRole("dialog"));
  assert.equal(worker.sent("admin.provider.select").length, 0);
});

void test("A row cannot be chosen while the page reads the Worker", async () => {
  let held = false;
  const worker = settingsWorker({ items: [embedding("first")] }, (call) =>
    held && call.operation === "admin.provider.list"
      ? new Promise(() => {})
      : undefined,
  );
  await launch(worker);
  await chosen("Vector", "Vector off");
  held = true;
  fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
  await waitFor(() =>
    assert.equal(radio("Vector", "Use first").disabled, true),
  );
  fireEvent.click(within(row("first")).getByText(/dimensions/u));
  assert.equal(radio("Vector", "Vector off").checked, true);
  assert.ok(!screen.queryByRole("dialog"));
});

void test("A Vector Provider is changed with everything the dialog does not show kept", async () => {
  const worker = settingsWorker({
    items: [
      embedding("local", {
        textsPerCall: 2,
        observation: { state: "error", failureCode: "TIMEOUT" },
      }),
    ],
    keys: { local: ["LOCAL_KEY", "available"] },
    saved: { local: "synthetic-key" },
  });
  await launch(worker);
  await chosen("Vector", "Vector off");
  open("Vector", "local");
  fill({ "Minimum similarity": "0.9", "Timeout (seconds)": "45" });
  press("Close dialog");
  await applyChanges();
  const settings = {
    providerId: "local",
    kind: "http_embedding",
    endpoint: "https://example.test/v1",
    modelId: "embedding-example",
    dimensions: 768,
    maxChars: 5000,
    textsPerCall: 2,
    minSimilarity: 0.9,
    entityMinSimilarity: 0.8,
    timeoutSeconds: 45,
    credential: environment("LOCAL_KEY"),
  };
  const [first] = worker.sent("admin.provider.update");
  assert.deepEqual(first?.input, settings);
  assert.equal(first?.expectedConfigRevision, 2);
  assert.equal(worker.state.saved.get("local"), "synthetic-key");
  // The same endpoint and model keep their dimensions.
  assert.equal(worker.sent("admin.provider.test").length, 0);

  // Another model has its own, which its endpoint tells.
  open("Vector", "local");
  fill({ "Model ID": "another-model" });
  press("Close dialog");
  await applyChanges();
  assert.deepEqual(worker.sent("admin.provider.update")[1]?.input, {
    ...settings,
    modelId: "another-model",
    dimensions: 1536,
  });
  assert.ok(!screen.queryByRole("alert"));
});

void test("A new origin requires a key decision and drops the previous environment reference", async () => {
  const worker = settingsWorker({
    items: [embedding("local")],
    keys: { local: ["LOCAL_KEY", "available"] },
    saved: { local: "synthetic-key" },
  });
  await launch(worker);
  await chosen("Vector", "Vector off");
  open("Vector", "local");
  fill({ Endpoint: "https://other.test/v1" });
  dialog().getByText(/Replace or clear/u);
  fireEvent.click(dialog().getByRole("button", { name: "Test" }));
  assert.equal(worker.sent("admin.provider.test").length, 0);
  fill({ "API key": "" });
  press("Close dialog");
  await applyChanges();
  const probe = worker.sent("admin.provider.test")[0]!.input
    .configuration as Json;
  const update = worker.sent("admin.provider.update")[0]!.input;
  for (const input of [probe, update]) {
    assert.equal(input.credential, undefined);
    assert.equal(input.apiKey, null);
  }
});

void test("The question says when a change to the Provider in use deletes the stored Vectors", async () => {
  const worker = settingsWorker({
    items: [embedding("in-use"), embedding("spare")],
    selection: { vector: "in-use" },
  });
  await launch(worker);
  await chosen("Vector", "Use in-use");
  open("Vector", "in-use");
  fill({ "Maximum characters": "1000" });
  press("Close dialog");
  fireEvent.click(apply());
  dialog().getByText("Maximum characters: 5000 → 1000");
  dialog().getByText(/deleted and rebuilt/u);
  press("Close dialog");
  // No keeps what was typed and changes nothing.
  assert.equal(worker.sent("admin.provider.update").length, 0);
  await applyChanges();
  assert.equal(worker.sent("admin.provider.update")[0]?.input.maxChars, 1000);
  // What leaves the stored Vectors alone says nothing of them.
  open("Vector", "in-use");
  fill({ "Minimum similarity": "0.9" });
  press("Close dialog");
  open("Vector", "spare");
  fill({ "Maximum characters": "1000" });
  press("Close dialog");
  fireEvent.click(apply());
  assert.ok(!dialog().queryByText(/Vectors are/u));
  press("Apply");
  await closed();
  assert.equal(worker.sent("admin.provider.update").length, 3);
});

void test("A change made elsewhere since the page was read is not overwritten", async () => {
  const worker = settingsWorker({ items: [embedding("first")] });
  await launch(worker);
  await chosen("Vector", "Vector off");
  open("Vector", "first");
  fill({ "Minimum similarity": "0.9" });
  press("Close dialog");
  worker.state.items = [embedding("first", { maxChars: 1000 })];
  worker.state.revision += 1;
  fireEvent.click(apply());
  press("Apply");
  assert.equal(
    (await dialog().findByRole("alert")).textContent,
    "first: This changed since it was loaded. Refresh and try again.",
  );
  assert.equal(worker.state.items[0]?.minSimilarity, undefined);
  // What was typed is still to be applied, over what the Worker holds now.
  await ready("Vector", "Vector off");
  press("Apply");
  await closed();
  assert.equal(worker.state.items[0]?.minSimilarity, 0.9);
  assert.equal(worker.state.items[0]?.maxChars, 1000);
});

void test("A Provider that changed since its removal was asked about is not removed", async () => {
  const worker = settingsWorker({ items: [embedding("spare")] });
  await launch(worker);
  await chosen("Vector", "Vector off");
  open("Vector", "spare");
  press("Remove");
  worker.state.items = [embedding("spare", { maxChars: 1000 })];
  worker.state.revision += 1;
  press("Remove");
  await dialog().findByRole("alert");
  await waitFor(() => assert.equal(field("Maximum characters").value, "1000"));
  assert.equal(worker.state.items.length, 1);
});

void test("Adding a Vector Provider tests the endpoint and registers the dimensions it returns", async () => {
  let down = true;
  const worker = settingsWorker({}, ({ operation, input }) =>
    operation === "admin.provider.test" && down
      ? {
          providerId: input.providerId,
          status: "failed",
          diagnostic: { code: "TIMEOUT", providerKind: "http_embedding" },
        }
      : undefined,
  );
  await launch(worker);
  const add = screen.getByRole<HTMLButtonElement>("button", {
    name: "Add Vector Provider",
  });
  await waitFor(() => assert.equal(add.disabled, false));
  add.focus();
  fireEvent.click(add);
  fireEvent.keyDown(document, { key: "Escape" });
  assert.ok(!screen.queryByRole("dialog"));
  assert.ok(document.activeElement === add);
  fireEvent.click(add);
  fill({
    "API key": "synthetic-key",
    Endpoint: "https://example.test/v1",
    "Model ID": "embedding-example",
    "Minimum similarity": "0.82",
    "Minimum Entity similarity": "0.85",
  });
  press("Close dialog");
  // Listed before it is registered, it can be chosen and opened again.
  fireEvent.click(radio("Vector", "Use embedding-example"));
  open("Vector", "embedding-example");
  assert.equal(field("Endpoint").value, "https://example.test/v1");
  press("Close dialog");
  // A failed test registers nothing.
  fireEvent.click(apply());
  press("Apply");
  assert.equal(
    (await dialog().findByRole("alert")).textContent,
    "embedding-example: The provider diagnostic timed out.",
  );
  assert.equal(worker.sent("admin.provider.add").length, 0);
  down = false;
  await ready("Vector", "Vector off");
  press("Apply");
  await closed();
  const configuration = {
    kind: "http_embedding",
    endpoint: "https://example.test/v1",
    modelId: "embedding-example",
    maxChars: 1500,
    minSimilarity: 0.82,
    entityMinSimilarity: 0.85,
    timeoutSeconds: 30,
    apiKey: "synthetic-key",
  };
  assert.deepEqual(worker.sent("admin.provider.test").at(-1)?.input, {
    providerId: "embedding-example",
    configuration,
  });
  assert.deepEqual(worker.sent("admin.provider.add")[0]?.input, {
    ...configuration,
    providerId: "embedding-example",
    dimensions: 1536,
  });
  await screen.findByText("embedding-example");
  for (const value of [/1,536 dimensions/u, "ready"])
    within(row("embedding-example")).getByText(value);
  await waitFor(() => within(row("embedding-example")).getByText("Saved"));
  assert.equal(worker.state.selection.vector, "embedding-example");
  await chosen("Vector", "Use embedding-example");
});

void test("A new Vector Provider that is discarded leaves nothing to apply", async () => {
  const worker = settingsWorker({ items: [embedding("first")] });
  await launch(worker);
  await chosen("Vector", "Vector off");
  fireEvent.click(screen.getByRole("button", { name: "Add Vector Provider" }));
  fill({ "Model ID": "spare-model" });
  press("Close dialog");
  fireEvent.click(radio("Vector", "Use spare-model"));
  open("Vector", "spare-model");
  press("Discard changes");
  assert.ok(!screen.queryByRole("dialog"));
  assert.ok(!screen.queryByRole("radio", { name: "Use spare-model" }));
  assert.equal(radio("Vector", "Vector off").checked, true);
  assert.equal(apply().disabled, true);
});

void test("A duplicate Provider ID is explained and can be changed", async () => {
  const worker = settingsWorker({ items: [embedding("taken")] });
  await launch(worker);
  await chosen("Vector", "Vector off");
  fireEvent.click(screen.getByRole("button", { name: "Add Vector Provider" }));
  fill({
    "Provider ID": "taken",
    Endpoint: "http://127.0.0.1:8080/v1",
    "Model ID": "embedding-example",
  });
  press("Close dialog");
  fireEvent.click(apply());
  press("Apply");
  assert.equal(
    (await dialog().findByRole("alert")).textContent,
    "taken: A Provider with this ID already exists. Use a different ID.",
  );
  assert.equal(screen.getAllByRole("alert").length, 1);
  // The key saved for that ID is kept from the new endpoint.
  assert.equal(
    (worker.sent("admin.provider.test")[0]!.input.configuration as Json).apiKey,
    null,
  );
  await ready("Vector", "Vector off");
  press("Close dialog");
  fireEvent.click(
    area("Vector").getAllByRole("button", { name: "taken settings" })[1]!,
  );
  fill({ "Provider ID": "local" });
  press("Close dialog");
  await applyChanges();
  assert.deepEqual(
    worker.state.items.map((item) => item.providerId),
    ["taken", "local"],
  );
});

void test("Saving one setting leaves the other as the Worker holds it", async () => {
  const worker = settingsWorker({
    items: [
      embedding("first"),
      {
        providerId: "gpt-6-luna",
        kind: "generation",
        model: "gpt-6-luna",
        state: "ready",
        createdAt: knownAt,
      },
    ],
    selection: { generation: "gpt-6-luna", vector: "first" },
    keys: { "gpt-6-luna": ["OPENAI_API_KEY", "available"] },
  });
  await launch(worker);
  await chosen("AI", "Use gpt-6-luna");
  const sent = () =>
    worker.sent("admin.provider.select").map(({ input }) => ({
      mode: input.mode,
      generation: input.generation,
      vector: input.vector,
    }));
  fireEvent.click(radio("AI", "Use claude-haiku-5-5"));
  await applyChanges();
  fireEvent.click(radio("Vector", "Vector off"));
  await applyChanges();
  assert.deepEqual(sent(), [
    { mode: "preview", generation: "claude-haiku-5-5", vector: "first" },
    { mode: "apply", generation: "claude-haiku-5-5", vector: "first" },
    { mode: "preview", generation: "claude-haiku-5-5", vector: null },
    { mode: "apply", generation: "claude-haiku-5-5", vector: null },
  ]);
  assert.ok(!screen.queryByRole("alert"));
});

void test("A choice taken back does not return as a change when the Worker's selection moves", async () => {
  const worker = settingsWorker({
    items: [embedding("first"), embedding("other"), embedding("third")],
    selection: { vector: "first" },
  });
  await launch(worker);
  await chosen("Vector", "Use first");
  fireEvent.click(radio("Vector", "Use other"));
  fireEvent.click(radio("Vector", "Use first"));
  assert.equal(apply().disabled, true);
  // Another session changes the Provider in use.
  worker.state.selection = { generation: null, vector: "third" };
  fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
  await chosen("Vector", "Use third");
  assert.equal(apply().disabled, true);
  fireEvent.click(radio("AI", "Use gpt-6-luna"));
  fireEvent.click(apply());
  dialog().getByText("Off → gpt-6-luna");
  assert.ok(!dialog().queryByText(/third →/u));
});

void test("A save of what the Worker already holds changes nothing and reports no error", async () => {
  const worker = settingsWorker({
    items: [embedding("first"), embedding("other")],
    selection: { vector: "first" },
  });
  await launch(worker);
  await chosen("Vector", "Use first");
  fireEvent.click(radio("Vector", "Use other"));
  // Another session saves the same choice first.
  worker.state.selection = { generation: null, vector: "other" };
  fireEvent.click(apply());
  press("Apply");
  await waitFor(() => assert.ok(!screen.queryByRole("dialog")));
  await chosen("Vector", "Use other");
  within(row("other")).getByText("In use");
  assert.equal(apply().disabled, true);
  assert.ok(
    worker
      .sent("admin.provider.select")
      .every((call) => call.input.mode === "preview"),
  );
  assert.ok(!screen.queryByRole("alert"));
});

void test("The settings of a Provider that is gone close by themselves", async () => {
  const worker = settingsWorker({
    items: [embedding("in-use"), embedding("spare")],
    selection: { vector: "in-use" },
  });
  await launch(worker);
  await chosen("Vector", "Use in-use");
  open("Vector", "spare");
  press("Remove");
  // Another session removes it first.
  worker.state.items = worker.state.items.filter(
    (item) => item.providerId !== "spare",
  );
  fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
  await closed();
  assert.ok(!screen.queryByRole("radio", { name: "Use spare" }));
  assert.equal(worker.sent("admin.provider.remove").length, 0);
});

void test("A Vector Provider is tested and removed from its settings, and the one in use cannot be removed", async () => {
  const worker = settingsWorker(
    {
      items: [embedding("in-use"), embedding("spare", { dimensions: 1024 })],
      selection: { vector: "in-use" },
    },
    ({ operation, input }) => {
      if (operation !== "admin.provider.test") return undefined;
      // The Worker records what the test found on the Provider.
      worker.state.items = worker.state.items.map((item) =>
        item.providerId === input.providerId
          ? {
              ...item,
              state: "degraded",
              observation: { state: "error", failureCode: "TIMEOUT" },
            }
          : item,
      );
      return {
        providerId: input.providerId,
        status: "failed",
        diagnostic: { code: "TIMEOUT", providerKind: "http_embedding" },
      };
    },
  );
  await launch(worker);
  await chosen("Vector", "Use in-use");
  open("Vector", "in-use");
  assert.equal(
    dialog().getByRole<HTMLButtonElement>("button", {
      name: "in-use is in use",
    }).disabled,
    true,
  );
  press("Close dialog");
  assert.match(row("spare").textContent!, /ready/u);
  open("Vector", "spare");
  press("Test");
  await dialog().findByText("The provider diagnostic timed out.");
  await takes();
  // The row shows the same result.
  assert.match(row("spare").textContent!, /degraded/u);
  press("Remove");
  press("Back");
  assert.equal(worker.sent("admin.provider.remove").length, 0);
  press("Remove");
  press("Remove");
  await screen.findByText("Provider removed.");
  assert.deepEqual(worker.sent("admin.provider.remove")[0]?.input, {
    providerId: "spare",
  });
  await closed();
  await waitFor(() =>
    assert.ok(!screen.queryByRole("radio", { name: "Use spare" })),
  );
});

void test("Scope permissions switch Vector and AI for each Scope, each change from the revision the last one left", async () => {
  const worker = settingsWorker();
  await launchScope(worker);
  const toggle = (name: string) =>
    area("Scopes").getByRole<HTMLInputElement>("switch", {
      name: `Allow ${name} for Sample (/sample)`,
    });
  const takes = (name: string, checked: boolean) =>
    waitFor(() => {
      assert.equal(toggle(name).checked, checked);
      assert.equal(toggle(name).disabled, false);
    });
  // The sample Scope starts with Vector allowed and AI not.
  await takes("Vector", true);
  area("Scopes").getByRole("heading", { name: "Sample" });
  area("Scopes").getByText("/sample");
  fireEvent.click(toggle("Vector"));
  await takes("Vector", false);
  fireEvent.click(toggle("AI"));
  await takes("AI", true);
  const updates = worker.sent("admin.scope.update");
  assert.deepEqual(
    updates.map((call) => call.input),
    [
      { scopeId, allowEmbedding: false },
      { scopeId, allowGeneration: true },
    ],
  );
  assert.deepEqual(
    updates.map((call) => call.expectedConfigRevision),
    [2, 3],
  );
  assert.ok(!screen.queryByRole("alert"));
});

void test("a paired log Scope displays its main Scope and allows generation", async () => {
  const worker = settingsWorker({ logOf: globalScope.scopeId });
  await launchScope(worker);
  const scopes = area("Scopes");
  const row = scopes;
  assert.ok(!scopes.queryByText("Sample"));
  // init registers the project path on the log Scope; the pair still shows it.
  row.getByText("/sample");
  for (const part of ["Knowledge", "Log"]) {
    for (const permission of ["Vector", "AI"]) {
      row.getByRole("switch", {
        name: `Allow ${permission} for global (/sample) · ${part}`,
      });
    }
  }
  const ai = row.getByRole<HTMLInputElement>("switch", {
    name: "Allow AI for global (/sample) · Log",
  });
  await waitFor(() => assert.ok(!ai.disabled));
  fireEvent.click(ai);
  await waitFor(() => assert.ok(ai.checked));
  assert.deepEqual(worker.sent("admin.scope.update").at(-1)?.input, {
    scopeId,
    allowGeneration: true,
  });
});

void test("The Scope list counts the conversations whose knowledge another model or an older prompt made", async () => {
  await launchScope(settingsWorker({ outdated: 150 }), "");
  await entry("Sample").findByText("100+");
  entry("global").getByText("0");
});

void test("The Scope list shows every readable Scope when no conversations are outdated", async () => {
  const worker = settingsWorker();
  await launchScope(worker, "");
  await entry("Sample").findByText("0");
  entry("global").getByText("0");
  assert.equal(worker.sent(sessionsMethod).length, 0);
  assert.ok(!screen.queryByRole("alert"));
});

void test("Settings stay usable when the outdated knowledge cannot be counted", async () => {
  const worker = settingsWorker({}, ({ operation }) =>
    operation === "admin.knowledge.outdated"
      ? failure("INTERNAL", 500)
      : undefined,
  );
  await launchScope(worker);
  assert.equal(
    (await area("Scopes").findByRole("alert")).textContent,
    "The knowledge made with another model could not be counted.",
  );
  // The outdated conversations and the Entities both go uncounted.
  assert.equal(area("Scopes").getAllByText("—").length, 2);
  viewSessions();
  await selectAll();
  closeSessions();
  fireEvent.click(screen.getByRole("button", { name: "Settings" }));
  await chosen("AI", "AI off");
  fireEvent.click(radio("AI", "Use gpt-6-luna"));
  await applyChanges();
  assert.equal(worker.state.selection.generation, "gpt-6-luna");
});

const sessionsMethod = "admin.knowledge.sessions";
const rebuildMethod = "admin.knowledge.rebuild";
const confirmation = { issuedAt: knownAt, hmac: "a".repeat(64) };
const session = (index: number) => ({
  id: id(index),
  firstAt: knownAt,
  lastAt: knownAt,
  memories: index + 1,
  extraction: { state: "done" },
  outdated: false,
});
const entry = (scope: string) =>
  within(
    area("Scopes").getByRole("row", {
      name: (name) => name.split(/\s+/u).includes(scope),
    }),
  );
const viewSessions = () =>
  fireEvent.click(
    area("Scopes").getByRole("button", { name: "View sessions" }),
  );
const button = (name: string) =>
  dialog().getByRole<HTMLButtonElement>("button", { name });
const closeSessions = () => fireEvent.click(button("Close dialog"));
const rebuildSelected = "Rebuild selected sessions";
const rebuildAll = "Rebuild all sessions in this Scope";
const selectAll = () =>
  dialog().findByRole<HTMLInputElement>("checkbox", {
    name: "Select all sessions in this Scope",
  });
const sessionBoxes = () =>
  dialog().getAllByRole<HTMLInputElement>("checkbox", {
    name: /^Select session /u,
  });
/** Ticks the heading's checkbox and starts the rebuild of the whole Scope. */
async function rebuildScope() {
  fireEvent.click(await selectAll());
  fireEvent.click(button(rebuildAll));
}
async function confirmAll() {
  viewSessions();
  await rebuildScope();
  fireEvent.click(
    await dialog().findByRole("button", { name: "Confirm rebuild" }),
  );
}

void test("Sessions append pages, show extraction stages and limit selection to 100", async () => {
  const items = Array.from({ length: 100 }, (_, i) => session(i + 1));
  const failed = {
    ...session(101),
    extraction: { state: "failed", stage: "contents" },
    outdated: true,
  };
  const worker = settingsWorker({}, ({ operation, input }) =>
    operation === sessionsMethod
      ? input.cursor
        ? { items: [items[0], failed] }
        : { items, nextCursor: "next" }
      : undefined,
  );
  await launchScope(worker);
  viewSessions();
  await dialog().findByRole("table", { name: "Conversation sessions" });
  for (const box of sessionBoxes()) fireEvent.click(box);
  dialog().getByText("You can select up to 100 sessions.");
  assert.equal(button(rebuildSelected).textContent, "100");
  fireEvent.click(button("Load more"));
  await dialog().findByText("failed (contents)");
  assert.equal(sessionBoxes().length, 101);
  const select = (sessionId: string) =>
    dialog().getByRole<HTMLInputElement>("checkbox", {
      name: `Select session ${sessionId}`,
    });
  const first = select(items[0]!.id);
  assert.ok(first.checked);
  const sessionRow = (sessionId: string) =>
    within(
      dialog().getByRole("row", { name: (name) => name.includes(sessionId) }),
    );
  sessionRow(items[0]!.id).getByText("done");
  assert.ok(select(failed.id).disabled);
  const last = sessionRow(failed.id);
  last.getByText(new Date(knownAt).toLocaleString());
  last.getByText("102");
  last.getByRole("img", { name: "Outdated" });
  assert.deepEqual(
    worker.sent(sessionsMethod).map((call) => [call.input, call.scopeId]),
    [
      [{ scopeId, limit: 100 }, scopeId],
      [{ scopeId, limit: 100, cursor: "next" }, scopeId],
    ],
  );
  fireEvent.click(first);
  assert.ok(!select(failed.id).disabled);
});

void test("Sessions open with the outdated ones selected, and the heading's checkbox takes the whole Scope", async () => {
  const items = [
    { ...session(1), outdated: true },
    { ...session(2), outdated: true },
    session(3),
  ];
  const worker = settingsWorker({}, ({ operation }) =>
    operation === sessionsMethod ? { items } : undefined,
  );
  await launchScope(worker);
  viewSessions();
  const all = await selectAll();
  assert.deepEqual(
    sessionBoxes().map((box) => box.checked),
    [true, true, false],
  );
  assert.equal(button(rebuildSelected).textContent, "2");
  assert.ok(!dialog().queryByRole("button", { name: rebuildAll }));
  fireEvent.click(sessionBoxes()[2]!);
  assert.equal(button(rebuildSelected).textContent, "3");

  fireEvent.click(all);
  assert.ok(sessionBoxes().every((box) => box.checked && box.disabled));
  assert.equal(button(rebuildAll).textContent, "All");
  assert.ok(!dialog().queryByRole("button", { name: rebuildSelected }));
  fireEvent.click(all);
  assert.equal(button(rebuildSelected).textContent, "3");
  fireEvent.click(button(rebuildSelected));
  await dialog().findByRole("button", { name: "Confirm rebuild" });
  assert.deepEqual(worker.sent(rebuildMethod)[0]!.input, {
    scopeId,
    mode: "preview",
    sessions: { ids: items.map((item) => item.id) },
  });
});

void test("Sessions disable both rebuild actions when AI is off", async () => {
  const worker = settingsWorker({}, ({ operation }) =>
    operation === sessionsMethod
      ? {
          items: [session(1)],
          rebuildBlocked: { code: "GENERATION_NOT_SELECTED", values: {} },
        }
      : undefined,
  );
  await launchScope(worker);
  viewSessions();
  await dialog().findByText("AI is off.");
  fireEvent.click(sessionBoxes()[0]!);
  assert.ok(button(rebuildSelected).disabled);
  fireEvent.click(await selectAll());
  assert.ok(button(rebuildAll).disabled);
  assert.equal(worker.sent(rebuildMethod).length, 0);
});

for (const all of [false, true]) {
  void test(`Rebuild confirms and executes the same ${all ? "Scope" : "selection"} and Settings revision`, async () => {
    const target = all ? { all: true } : { ids: [id(1)] };
    const targetScope = all ? globalScope : firstScope;
    const model = "gpt-6-luna";
    let rebuilt = false;
    const worker = settingsWorker(
      {
        items: [
          {
            providerId: "active",
            model,
            kind: "generation",
            state: "ready",
            createdAt: knownAt,
          },
        ],
        selection: { generation: "active" },
      },
      ({ operation, input }) => {
        if (operation === rebuildMethod) {
          if (input.mode === "preview")
            return {
              scopeId: targetScope.scopeId,
              mode: "preview",
              sessions: all ? 18 : 1,
              confirmation,
              notices: all ? [{ code: "EMBEDDING_REQUIRED", values: {} }] : [],
            };
          rebuilt = true;
          return {
            scopeId: targetScope.scopeId,
            mode: "execute",
            sessions: all ? 18 : 1,
            topics: 3,
          };
        }
        if (operation === sessionsMethod && rebuilt)
          return {
            items: [{ ...session(1), extraction: { state: "pending" } }],
          };
        return undefined;
      },
    );
    await launchScope(worker, targetScope.scopeId);
    const configReads = worker.sent("admin.config.get").length;
    viewSessions();
    if (all) await rebuildScope();
    else {
      await selectAll();
      fireEvent.click(sessionBoxes()[0]!);
      fireEvent.click(button(rebuildSelected));
    }
    await dialog().findByText(
      `${targetScope.name} · ${all ? "18 sessions" : "1 session"} · ${model}`,
    );
    assert.ok(
      !!dialog().queryByText(
        /Shared profile merges wait until a Vector Provider is connected and allowed for this Scope\./u,
      ) === all,
    );
    assert.equal(worker.sent("admin.config.get").length, configReads);
    assert.equal(worker.sent(rebuildMethod).length, 1);
    fireEvent.click(button("Confirm rebuild"));
    await dialog().findByText("pending");
    await screen.findByText(
      `Rebuild started for ${all ? "18 sessions" : "1 session"}.`,
    );
    assert.deepEqual(
      worker
        .sent(rebuildMethod)
        .map(({ scopeId, expectedConfigRevision, input }) => ({
          scopeId,
          expectedConfigRevision,
          input,
        })),
      [
        { mode: "preview", sessions: target },
        { mode: "execute", sessions: target, confirmation },
      ].map((input) => ({
        scopeId: targetScope.scopeId,
        expectedConfigRevision: 2,
        input: { scopeId: targetScope.scopeId, ...input },
      })),
    );
  });
}

for (const lost of ["a dropped connection", "a 504 timeout"]) {
  void test(`A rebuild reply lost to ${lost} reloads extraction without retrying execute`, async () => {
    let executed = false;
    const worker = settingsWorker({}, ({ operation, input }) => {
      if (operation === rebuildMethod && input.mode === "execute") {
        executed = true;
        if (lost === "a dropped connection")
          throw new TypeError("Connection lost");
        return Response.json(
          {
            schemaVersion: 1,
            error: { code: 504, message: "dashboard request timed out" },
          },
          { status: 504 },
        );
      }
      if (operation === sessionsMethod && executed)
        return { items: [{ ...session(1), extraction: { state: "pending" } }] };
      return undefined;
    });
    await launchScope(worker);
    await confirmAll();
    await dialog().findByText(/The rebuild response did not arrive/u);
    await dialog().findByText("pending");
    assert.equal(worker.sent(sessionsMethod).length, 2);
    assert.deepEqual(
      worker.sent(rebuildMethod).map(({ input }) => input.mode),
      ["preview", "execute"],
    );
  });
}

void test("An HTTP rebuild refusal shows the Worker’s connection failure code", async () => {
  const worker = settingsWorker({}, ({ operation, input }) => {
    if (operation !== rebuildMethod || input.mode !== "execute") return;
    return Response.json(
      {
        schemaVersion: 1,
        error: {
          code: 500,
          message: "dashboard request failed",
          workerCode: "FAILED_PRECONDITION",
          workerReason: "PROVIDER_CHECK_FAILED",
          workerValues: { failureCode: "TIMEOUT" },
        },
      },
      { status: 500 },
    );
  });
  await launchScope(worker);
  await confirmAll();
  await dialog().findByText(/last call failed \(TIMEOUT\)/u);
  assert.equal(worker.sent(rebuildMethod).length, 2);
  assert.ok(!dialog().queryByRole("button", { name: "Confirm rebuild" }));
});

void test("Rebuild discards a stale preview after a revision conflict", async () => {
  const worker = settingsWorker({}, ({ operation, input }) =>
    operation === rebuildMethod && input.mode === "execute"
      ? failure("CONFLICT", 409)
      : undefined,
  );
  await launchScope(worker);
  viewSessions();
  await rebuildScope();
  await dialog().findByRole("button", { name: "Confirm rebuild" });
  worker.state.revision += 1;
  fireEvent.click(button("Confirm rebuild"));
  await dialog().findByText(/changed since loading/u);
  assert.equal(worker.sent(rebuildMethod)[1]!.expectedConfigRevision, 2);
  assert.ok(!dialog().queryByRole("button", { name: "Confirm rebuild" }));
  await waitFor(() => assert.ok(!button("Reload sessions").disabled));
  fireEvent.click(button("Reload sessions"));
  // Reloading starts the selection over.
  await waitFor(() => assert.ok(!button("Reload sessions").disabled));
  await rebuildScope();
  await dialog().findByRole("button", { name: "Confirm rebuild" });
  assert.equal(
    worker.sent(rebuildMethod)[2]!.expectedConfigRevision,
    worker.state.revision,
  );
});

const rejudgeMethod = "admin.knowledge.rejudge";
const compare = () =>
  area("Scopes").getByRole<HTMLButtonElement>("button", {
    name: "Compare Entities again",
  });
const compareAgain = () =>
  dialog().findByRole<HTMLButtonElement>("button", { name: "Compare again" });
const rejudgeCalls = (worker: ReturnType<typeof settingsWorker>) =>
  worker
    .sent(rejudgeMethod)
    .map(({ scopeId, expectedConfigRevision, input }) => ({
      scopeId,
      expectedConfigRevision,
      input,
    }));

void test("Comparing Entities again sends the previewed confirmation once confirmed", async () => {
  const worker = settingsWorker({ outdated: 3 });
  await launchScope(worker);
  await waitFor(() => assert.equal(compare().textContent, "12"));
  fireEvent.click(compare());
  const confirm = await compareAgain();
  dialog().getByText("Sample · 12 Entities · AI off");
  fireEvent.click(confirm);
  await waitFor(() => assert.ok(!screen.queryByRole("dialog")));
  assert.ok(
    document.activeElement === screen.getByRole("region", { name: "Scopes" }),
  );
  assert.deepEqual(
    rejudgeCalls(worker),
    [{ mode: "preview" }, { mode: "execute", confirmation }].map((input) => ({
      scopeId,
      expectedConfigRevision: 2,
      input: { scopeId, ...input },
    })),
  );
});

void test("Cancelling the comparison sends nothing after the preview", async () => {
  const worker = settingsWorker();
  await launchScope(worker);
  fireEvent.click(compare());
  await compareAgain();
  fireEvent.click(button("Close dialog"));
  await waitFor(() => assert.ok(!screen.queryByRole("dialog")));
  assert.ok(document.activeElement === compare());
  assert.deepEqual(
    rejudgeCalls(worker).map(({ input }) => input.mode),
    ["preview"],
  );
});

for (const mismatch of ["Scope", "mode"]) {
  void test(`A comparison preview with the wrong ${mismatch} cannot be confirmed`, async () => {
    const worker = settingsWorker({}, ({ operation }) => {
      if (operation !== rejudgeMethod) return;
      return mismatch === "Scope"
        ? {
            scopeId: globalScope.scopeId,
            mode: "preview",
            entities: 12,
            confirmation,
            notices: [],
          }
        : { scopeId, mode: "execute" };
    });
    await launchScope(worker);
    fireEvent.click(compare());
    await dialog().findByRole("alert");
    assert.ok(!dialog().queryByRole("button", { name: "Compare again" }));
    assert.equal(worker.sent(rejudgeMethod).length, 1);
  });
}

void test("A comparison closes while its preview is pending and stays closed when the preview arrives", async () => {
  let reply = (_preview: unknown) => {};
  const worker = settingsWorker({}, ({ operation }) =>
    operation === rejudgeMethod
      ? new Promise((resolve) => {
          reply = resolve;
        })
      : undefined,
  );
  await launchScope(worker);
  fireEvent.click(compare());
  await waitFor(() => assert.equal(worker.sent(rejudgeMethod).length, 1));
  assert.equal(
    dialog().getByRole("status").textContent,
    "Loading comparison preview…",
  );
  fireEvent.click(button("Close dialog"));
  await act(async () => {
    reply({
      scopeId,
      mode: "preview",
      entities: 12,
      confirmation,
      notices: [],
    });
    await Promise.resolve();
  });
  assert.ok(!screen.queryByRole("dialog"));
  assert.ok(!compare().disabled);
});

for (const lost of ["a dropped connection", "a 504 timeout"]) {
  void test(`A comparison reply lost to ${lost} is not sent again`, async () => {
    const worker = settingsWorker({}, ({ operation, input }) => {
      if (operation !== rejudgeMethod || input.mode !== "execute") return;
      if (lost === "a dropped connection")
        throw new TypeError("Connection lost");
      return Response.json(
        {
          schemaVersion: 1,
          error: { code: 504, message: "dashboard request timed out" },
        },
        { status: 504 },
      );
    });
    await launchScope(worker);
    fireEvent.click(compare());
    fireEvent.click(await compareAgain());
    await dialog().findByRole("alert");
    assert.ok(!dialog().queryByRole("button", { name: "Compare again" }));
    assert.deepEqual(
      rejudgeCalls(worker).map(({ input }) => input.mode),
      ["preview", "execute"],
    );
  });
}

void test("Comparing Entities again discards a stale preview after a revision conflict", async () => {
  const worker = settingsWorker({});
  await launchScope(worker);
  fireEvent.click(compare());
  const confirm = await compareAgain();
  worker.state.revision += 1;
  fireEvent.click(confirm);
  await dialog().findByRole("alert");
  assert.ok(!dialog().queryByRole("button", { name: "Compare again" }));
  fireEvent.click(button("Close dialog"));
  await waitFor(() => assert.ok(!compare().disabled));
  fireEvent.click(compare());
  await compareAgain();
  const calls = rejudgeCalls(worker);
  assert.deepEqual(
    calls.map(({ input }) => input.mode),
    ["preview", "execute", "preview"],
  );
  assert.equal(calls[2]!.expectedConfigRevision, worker.state.revision);
});

/** Presses Tab where the focus is. Gives where the page put the focus, or
 *  nothing when it left the key to the browser. */
const tab = (shiftKey: boolean) =>
  fireEvent.keyDown(document.activeElement ?? document.body, {
    key: "Tab",
    shiftKey,
  })
    ? undefined
    : document.activeElement;

void test("Tab stays in a question, also while its answer is being sent", async () => {
  let reply = () => {};
  const worker = settingsWorker({}, ({ operation, input }) =>
    operation === rejudgeMethod && input.mode === "execute"
      ? new Promise((resolve) => {
          reply = () => resolve({ scopeId, mode: "execute" });
        })
      : undefined,
  );
  await launchScope(worker);
  fireEvent.click(compare());
  const confirm = await compareAgain();
  const question = screen.getByRole("dialog");
  // Focus lost to the page behind the question comes back at the end the
  // key enters from: Shift+Tab reaches a control after the one Tab reaches.
  const [forward, backward] = [false, true].map((shiftKey) => {
    (document.activeElement as HTMLElement | null)?.blur();
    return tab(shiftKey);
  });
  assert.ok(forward && backward);
  assert.ok(forward !== question && question.contains(forward));
  assert.ok(backward !== question && question.contains(backward));
  assert.ok(
    forward.compareDocumentPosition(backward) &
      forward.DOCUMENT_POSITION_FOLLOWING,
  );
  // At either end the key goes round to the other.
  backward.focus();
  assert.ok(tab(false) === forward);
  assert.ok(tab(true) === backward);
  // Nothing in the question takes focus while it is sent: it stays on the
  // question itself.
  fireEvent.click(confirm);
  await waitFor(() => assert.equal(worker.sent(rejudgeMethod).length, 2));
  for (const shiftKey of [false, true]) assert.ok(tab(shiftKey) === question);
  await act(async () => {
    reply();
    await Promise.resolve();
  });
  await waitFor(() => assert.ok(!screen.queryByRole("dialog")));
});

void test("Tab stays in the Vector form while the Provider is being tested", async () => {
  const worker = settingsWorker({}, ({ operation }) =>
    operation === "admin.provider.test" ? new Promise(() => {}) : undefined,
  );
  await launch(worker);
  const add = screen.getByRole<HTMLButtonElement>("button", {
    name: "Add Vector Provider",
  });
  await waitFor(() => assert.ok(!add.disabled));
  fireEvent.click(add);
  const form = screen.getByRole("dialog");
  fill({
    Endpoint: "https://example.test/v1",
    "Model ID": "embedding-example",
  });
  press("Test");
  await waitFor(() =>
    assert.equal(worker.sent("admin.provider.test").length, 1),
  );
  for (const shiftKey of [false, true]) {
    (document.activeElement as HTMLElement | null)?.blur();
    assert.ok(form.contains(tab(shiftKey)));
  }
});

void test("Scopes that could not be read again take no change and start no rebuild and no comparison", async () => {
  let list: "read" | "refused" | "late" = "read";
  let arrive = () => {};
  const worker = settingsWorker({}, ({ operation }) => {
    if (operation !== "admin.scope.list" || list === "read") return;
    if (list === "refused") return failure("INTERNAL", 500);
    return new Promise((resolve) => {
      arrive = () => resolve({ items: [firstScope, globalScope] });
    });
  });
  await launchScope(worker);
  const sessions = () =>
    area("Scopes").getByRole<HTMLButtonElement>("button", {
      name: "View sessions",
    });
  const refresh = () =>
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
  const taken = (yes: boolean) =>
    waitFor(() => {
      for (const control of [
        compare(),
        sessions(),
        ...["Vector", "AI"].map((name) =>
          area("Scopes").getByRole<HTMLInputElement>("switch", {
            name: `Allow ${name} for Sample (/sample)`,
          }),
        ),
      ])
        assert.equal(control.disabled, !yes);
    });
  await taken(true);
  list = "refused";
  refresh();
  await area("Scopes").findByRole("alert");
  await taken(false);
  // The rows stay as they were while the next read is on its way.
  list = "late";
  refresh();
  await waitFor(() => assert.ok(!area("Scopes").queryByRole("alert")));
  await taken(false);
  await act(async () => {
    arrive();
    await Promise.resolve();
  });
  await taken(true);
});

void test("Slow counts and failed or pending session reads leave Scope settings usable", async () => {
  const delayed = Promise.withResolvers<Json>();
  let reads = 0;
  const worker = settingsWorker({}, ({ operation }) => {
    if (operation === "admin.knowledge.outdated") return new Promise(() => {});
    if (operation === sessionsMethod)
      return ++reads === 1 ? delayed.promise : failure("INTERNAL", 500);
    return undefined;
  });
  await launchScope(worker);
  viewSessions();
  dialog().getByText("Loading sessions…");
  closeSessions();
  viewSessions();
  await dialog().findByRole("alert");
  // The older request resolving must not replace the failed, newer list.
  await act(async () => delayed.resolve({ items: [session(1)] }));
  assert.ok(!dialog().queryByRole("checkbox"));
  closeSessions();
  const allow = area("Scopes").getByRole("switch", {
    name: "Allow AI for Sample (/sample)",
  });
  fireEvent.click(allow);
  await waitFor(() => assert.ok(worker.state.scope.allowGeneration));
});
