import assert from "node:assert/strict";
import test, { afterEach } from "node:test";
import React from "react";
import { App } from "../../packages/dashboard/src/app.js";
import { id, knownAt, scopeId } from "./knowledge-fixtures.js";
import {
  act,
  cleanup,
  destination,
  failure,
  fireEvent,
  render,
  screen,
  stub,
  waitFor,
  within,
  type Call,
} from "./ui-fixture.js";

afterEach(cleanup);

function person(personaId: string, seedName: string | null) {
  return {
    personaId,
    seedName,
    available: !!seedName,
    learningEnabled: false,
    embeddingEnabled: false,
    workBoundary: false,
  };
}
const inventory = {
  personaId: "sky",
  configRevision: 3,
  personas: [
    person("mira", "Mira"),
    person("sky", "Sky"),
    person("lost", null),
  ],
  personaDirectories: {},
};
const seed = (personaId: unknown) => ({
  personaId,
  backgroundCount: 3,
  seed: {
    name: String(personaId),
    profile: `Profile of ${String(personaId)}`,
    beliefs: ["Fixed"],
    revisable_beliefs: ["Revisable"],
    traits: [
      {
        id: "a",
        label: "Calm",
        description: "A quiet presence",
        baseline: 0.7,
      },
    ],
    values: [
      {
        id: "b",
        statement: "Stay curious",
        rigidity: "core_value",
        priority: 0.9,
      },
    ],
    voice: "Soft",
    value_shift_steps: 1,
  },
});
const message = (index: number, text: string) => ({
  inputId: id(index),
  occurredAt: knownAt,
  truncated: false,
  text,
});
const pair = (index: number, text: string) => ({
  utterance: message(index, text),
  reply: { ...message(index + 1, `Reply to ${text}`), contextSupplied: true },
});
function show(respond: (call: Call) => unknown = () => undefined) {
  const worker = stub((call) => {
    const answer = respond(call);
    if (answer !== undefined) return answer;
    if (call.operation === "admin.persona.inventory") return inventory;
    if (call.operation === "admin.persona.seed")
      return seed(call.input.personaId);
  });
  window.location.hash = `#/persona?scope=${scopeId}`;
  render(<App dashboardApi={worker.api} />);
  return (name: string) =>
    worker.calls.filter((call) => call.operation === `admin.persona.${name}`);
}
function click(name: string | RegExp) {
  fireEvent.click(screen.getByRole("button", { name }));
}

void test("Persona opens the default, keeps unavailable IDs and drops the previous text and late replies", async () => {
  const pending = Promise.withResolvers<unknown>();
  const sent = show(({ operation }) =>
    operation === "admin.persona.conversations" ? pending.promise : undefined,
  );
  await screen.findByText("Profile of sky");
  const list = within(screen.getByRole("group", { name: "Personas" }));
  assert.ok(
    list.getByRole("button", { name: /Sky Default sky/, pressed: true }),
  );
  assert.ok(
    !list
      .getByRole("button", { name: /lost Unavailable/ })
      .hasAttribute("disabled"),
  );
  for (const text of [
    "Fixed",
    "Revisable",
    "A quiet presence",
    "Stay curious",
    "Soft",
  ])
    assert.ok(screen.getByText(text));
  click(/Mira mira/);
  assert.ok(!screen.queryByText("Profile of sky"));
  await screen.findByText("Profile of mira");
  fireEvent.change(screen.getByRole("combobox", { name: "Scope" }), {
    target: { value: "" },
  });
  assert.ok(screen.getByText("Profile of mira"));
  click("Memories");
  await waitFor(() => assert.equal(sent("conversations").length, 1));
  click(/Sky Default sky/);
  await screen.findByText("Profile of sky");
  await act(async () =>
    pending.resolve({
      personaId: "mira",
      conversations: [{ conversationId: "old", turns: [pair(1, "Private")] }],
      nextCursor: null,
    }),
  );
  assert.ok(!screen.queryByText("Private"));
  assert.equal(sent("select").length, 0);
  assert.ok(sent("seed").every((call) => call.scopeId === undefined));
});

void test("Without a default the first available persona opens, and sessions continue across pages", async () => {
  const sent = show(({ operation, input }) => {
    if (operation === "admin.persona.inventory")
      return { ...inventory, personaId: null };
    if (operation === "admin.persona.conversations")
      return {
        personaId: "mira",
        conversations: input.cursor
          ? [{ conversationId: "yesterday", turns: [pair(7, "Oldest")] }]
          : [
              { conversationId: "yesterday", turns: [pair(1, "Latest")] },
              { conversationId: "other", turns: [pair(3, "Other")] },
            ],
        nextCursor: input.cursor ? null : "page2",
      };
    if (operation === "admin.persona.memories")
      return {
        personaId: "mira",
        items: [
          input.kind === "notes"
            ? message(5, "Note text")
            : {
                inputId: id(6),
                occurredAt: null,
                scope: "global",
                text: "Shared text",
                truncated: false,
              },
        ],
        nextCursor: null,
      };
  });
  await screen.findByText("Profile of mira");
  click("Memories");
  await screen.findByText("Latest");
  click("Load more");
  await screen.findByText("Reply to Oldest");
  assert.equal(sent("conversations")[1]?.input.cursor, "page2");
  const session = screen.getByText("Latest").closest("section")!;
  assert.match(
    session.textContent ?? "",
    /Latest.*Reply to Latest.*Oldest.*Reply to Oldest/,
  );
  assert.ok(!session.textContent?.includes("Other"));
  assert.ok(!screen.queryByRole("button", { name: "Load more" }));
  click("Notes");
  await screen.findByText("Note text");
  click("Background");
  await screen.findByText("Shared text");
  assert.ok(screen.getByText("Global"));
  assert.ok(!screen.queryByText("Note text"));
});

void test("Only truncated texts load their own original and a missing original clears the preview", async () => {
  const personaId = "sky";
  const turn = pair(1, "Question");
  const sent = show(({ operation, input }) => {
    if (operation === "admin.persona.conversations")
      return {
        personaId,
        conversations: [
          {
            conversationId: "first",
            turns: [
              {
                ...turn,
                reply: {
                  ...turn.reply,
                  truncated: true,
                  contextSupplied: false,
                },
              },
              pair(3, "Next"),
            ],
          },
        ],
        nextCursor: null,
      };
    if (operation === "admin.persona.memories")
      return {
        personaId,
        items: [{ ...message(5, "Note preview"), truncated: true }],
        nextCursor: null,
      };
    if (operation === "admin.persona.memory")
      return {
        personaId,
        item:
          input.inputId === id(2)
            ? {
                inputId: id(2),
                occurredAt: knownAt,
                text: "**Complete reply**",
              }
            : null,
      };
  });
  await screen.findByText("Profile of sky");
  click("Memories");
  await screen.findByText("Reply to Question");
  assert.ok(screen.getByText("Host"));
  assert.ok(
    within(
      screen.getByText("Next").closest<HTMLElement>(".persona-entry")!,
    ).getByText("Persona"),
  );
  assert.equal(sent("memory").length, 0);
  click("Load more text");
  await screen.findByText("Complete reply", { selector: "strong" });
  assert.ok(!screen.queryByText("Reply to Question"));
  assert.ok(screen.getByText("Question"));
  assert.ok(!screen.queryByRole("button", { name: "Load more text" }));
  click("Notes");
  await screen.findByText("Note preview");
  click("Load more text");
  await waitFor(() => assert.ok(!screen.queryByText("Note preview")));
  assert.ok(!screen.queryByRole("button", { name: "Load more text" }));
  assert.deepEqual(
    sent("memory").map((c) => c.input),
    [
      { personaId, inputId: id(2) },
      { personaId, inputId: id(5) },
    ],
  );
});

const belief = {
  statement: "Open early",
  beliefId: 1,
  scope: "global",
  revisable: false,
  createdAt: knownAt,
  seed: true,
  replaces: null,
  status: "archived",
  support: { traces: 1, sessions: 1 },
  counter: { traces: 0, sessions: 0 },
};

void test("Closing evidence discards a pending page and reopening reads fresh evidence", async () => {
  const pending = Promise.withResolvers<unknown>();
  const personaId = "sky";
  const page = (text: string) => ({
    personaId,
    beliefId: belief.beliefId,
    items: [{ conversationId: "one", links: [], ...pair(1, text) }],
    nextCursor: null,
  });
  let reads = 0;
  show(({ operation }) => {
    if (operation === "admin.persona.state")
      return { personaId, beliefs: [belief], values: [] };
    if (operation === "admin.persona.history")
      return { personaId, events: [], nextCursor: null };
    if (operation === "admin.persona.evidence")
      return ++reads === 1 ? pending.promise : page("Fresh evidence");
  });
  await screen.findByText("Profile of sky");
  click("Beliefs");
  const summary = await screen.findByText(belief.statement);
  fireEvent.click(summary);
  await waitFor(() => assert.equal(reads, 1));
  fireEvent.click(summary);
  await waitFor(() => assert.ok(!screen.queryByText("Loading…")));
  await act(async () => pending.resolve(page("Stale evidence")));
  fireEvent.click(summary);
  await screen.findByText("Fresh evidence");
  assert.equal(reads, 2);
  assert.ok(!screen.queryByText("Stale evidence"));
});

void test("Beliefs resolve history and replacements and fetch evidence only on expansion", async () => {
  const sent = show(({ operation, input }) => {
    const personaId = "sky";
    if (operation === "admin.persona.state")
      return {
        personaId,
        beliefs: [
          belief,
          {
            ...belief,
            statement: "Open late",
            beliefId: 2,
            seed: false,
            replaces: 1,
            status: "active",
          },
        ],
        values: [
          {
            valueId: "v",
            statement: "Listen",
            rigidity: "preference",
            seedLevel: "low",
            level: "high",
            upUnits: 2,
            downUnits: 0,
          },
        ],
      };
    if (operation === "admin.persona.history")
      return {
        personaId,
        events: [
          {
            version: input.cursor ? 1 : 2,
            createdAt: knownAt,
            kind: "proposal",
            counts: { reviewed: 2 },
            changes: [
              { kind: "created", beliefId: input.cursor ? 1 : 2 },
              { kind: "valueLinked", valueId: "v", links: 2 },
            ],
          },
        ],
        nextCursor: input.cursor ? null : 2,
      };
    if (operation === "admin.persona.evidence")
      return {
        personaId,
        beliefId: 2,
        nextCursor: input.cursor ? null : "next",
        items: input.cursor
          ? [
              {
                conversationId: "later",
                links: [],
                ...pair(15, "More evidence"),
              },
            ]
          : [
              {
                conversationId: "one",
                links: [{ beliefId: 2, stance: "support", origin: true }],
                ...pair(11, "Late please"),
                reply: {
                  ...pair(11, "Late please").reply,
                  contextSupplied: false,
                  truncated: true,
                },
              },
              {
                conversationId: "two",
                links: [{ beliefId: 2, stance: "counter", origin: false }],
                utterance: message(13, "Not today"),
                reply: null,
              },
            ],
      };
    if (operation === "admin.persona.memory")
      return {
        personaId,
        item: {
          inputId: id(12),
          occurredAt: knownAt,
          text: "Full evidence reply",
        },
      };
  });
  await screen.findByText("Profile of sky");
  click("Beliefs");
  await screen.findByText("Created · Open late");
  assert.ok(screen.getByText("Value linked · Listen · Links 2"));
  assert.equal(
    screen.getAllByText(/Direct support 1 · Direct counter 0/).length,
    2,
  );
  assert.ok(screen.getByText(/Seed Low → Current High/));
  assert.ok(screen.getByText(/Replaces · Open early/));
  click("Load more");
  await screen.findByText("Created · Open early");
  assert.equal(sent("evidence").length, 0);
  fireEvent.click(screen.getByText("Open late"));
  await screen.findByText("Late please");
  assert.ok(screen.getByText("Reply to Late please"));
  assert.ok(screen.getByText("Support · Origin"));
  assert.ok(screen.getByText("Counter"));
  assert.ok(screen.getByText("Not today"));
  assert.ok(screen.getByText("Host"));
  click("Load more text");
  await screen.findByText("Full evidence reply");
  click("Load more");
  await screen.findByText("More evidence");
  assert.ok(screen.getByText("Full evidence reply"));
  assert.ok(!screen.queryByRole("button", { name: "Load more" }));
  assert.deepEqual(
    sent("evidence").map((c) => c.input),
    [
      { personaId: "sky", beliefId: 2 },
      { personaId: "sky", beliefId: 2, cursor: "next" },
    ],
  );
});

void test("Inspector runs on submission only and shows the exact text and section totals", async () => {
  const items = { units: 3, included: 2, omitted: 1, excerpted: 0, deduped: 0 };
  const sent = show(({ operation }) =>
    operation === "admin.persona.inspect"
      ? {
          ...seed("sky"),
          pendingEmbeddings: 0,
          pendingAtLeast: false,
          failedEmbeddings: 0,
          text: "First\n  Second",
          personaText: "First",
          workBoundary: false,
          context: {
            hostLimit: 100,
            nudgeReserved: 1,
            personaBudget: 99,
            totalUnits: 20,
            overflowed: false,
            searchTimedOut: false,
            full: true,
            skipReasons: [],
            sections: {
              fixed: { units: 4, beliefs: 1 },
              notes: { units: 3, included: 2, omitted: 1 },
              framing: { units: 1 },
              earlier: items,
              beliefs: {
                units: 3,
                included: 2,
                omitted: 1,
                evidenceIncluded: 1,
                evidenceExcerpted: 0,
              },
              memories: items,
              background: items,
            },
          },
        }
      : undefined,
  );
  await screen.findByText("Profile of sky");
  click("Inspector");
  fireEvent.change(screen.getByRole("textbox", { name: "Query" }), {
    target: { value: "What time?" },
  });
  assert.equal(sent("inspect").length, 0);
  click("Run");
  assert.equal(
    (await screen.findByText("First Second")).textContent,
    "First\n  Second",
  );
  assert.ok(screen.getByRole("row", { name: "Background 3 2 1 0" }));
  assert.deepEqual(
    sent("inspect").map((c) => c.input),
    [{ personaId: "sky", query: "What time?" }],
  );
});

const learning = {
  personaId: "sky",
  configRevision: inventory.configRevision,
  enabled: false,
  model: "sample-model",
  state: "off",
  reason: null,
  pendingTraces: 23,
};

const learningLabel = "Learning (use AI)";
const embedding = {
  personaId: "sky",
  configRevision: inventory.configRevision,
  enabled: false,
  providerId: "sample",
  endpoint: null,
  model: "sample-model",
  backgroundCount: 17,
  pendingEmbeddings: 5,
  pendingAtLeast: false,
  failedEmbeddings: 0,
};

for (const { name, method, flag, plan } of [
  {
    name: learningLabel,
    method: "learning",
    flag: "learningEnabled",
    plan: learning,
  },
  {
    name: "Vector",
    method: "embedding",
    flag: "embeddingEnabled",
    plan: embedding,
  },
] as const) {
  void test(`Unavailable personas allow only switching ${name} off and stay selected`, async () => {
    let enabled = true;
    const sent = show(({ operation, input }) => {
      if (operation === "admin.persona.inventory")
        return {
          ...inventory,
          configRevision: enabled ? 3 : 4,
          personas: [
            person("sky", "Sky"),
            { ...person("lost", null), [flag]: enabled },
          ],
        };
      if (operation === `admin.persona.${method}`) {
        if (!input.dryRun) enabled = false;
        return {
          ...plan,
          personaId: "lost",
          enabled,
          configRevision: enabled ? 3 : 4,
          ...(method === "learning"
            ? { state: enabled ? "unknown" : "off", pendingTraces: null }
            : {
                backgroundCount: null,
                pendingEmbeddings: null,
                failedEmbeddings: null,
              }),
        };
      }
    });
    await screen.findByText("Profile of sky");
    click(/lost Unavailable/);
    assert.ok(screen.getByRole("heading", { name: "lost" }));
    assert.ok(!screen.queryByRole("group", { name: "Persona details" }));
    fireEvent.click(screen.getByRole("switch", { name, checked: true }));
    const dialog = within(await screen.findByRole("dialog", { name }));
    assert.ok(dialog.getByText("lost"));
    fireEvent.click(dialog.getByRole("button", { name: "Turn off" }));
    const toggle = await screen.findByRole("switch", { name, checked: false });
    assert.ok(toggle.hasAttribute("disabled"));
    assert.ok(
      screen.getByRole("button", { name: /lost Unavailable/, pressed: true }),
    );
    assert.ok(!screen.queryByRole("group", { name: "Persona details" }));
    assert.deepEqual(
      sent("seed").map((call) => call.input.personaId),
      ["sky"],
    );
    assert.deepEqual(
      sent(method).map((call) => call.input),
      [
        { personaId: "lost", action: "off", dryRun: true },
        {
          personaId: "lost",
          action: "off",
          dryRun: false,
          expectedConfigRevision: 3,
        },
      ],
    );
  });

  for (const stale of [false, true]) {
    void test(`${name} previews before confirmation and reloads after ${stale ? "a conflict" : "success"}`, async () => {
      let changed = false;
      const sent = show(({ operation, input }) => {
        if (operation === "admin.persona.inventory" && changed)
          return {
            ...inventory,
            configRevision: 8,
            personas: inventory.personas.map((item) =>
              item.personaId === "sky"
                ? { ...item, [flag]: !stale, seedName: "Updated" }
                : item,
            ),
          };
        if (operation === `admin.persona.${method}`) {
          changed = input.dryRun === false;
          if (changed && stale) return failure("CONFLICT", 409);
          return changed
            ? {
                ...plan,
                enabled: true,
                configRevision: 8,
                ...(method === "learning" ? { state: "pending" } : {}),
              }
            : plan;
        }
        if (operation === "admin.persona.conversations")
          return {
            personaId: "sky",
            conversations: changed
              ? []
              : [{ conversationId: "old", turns: [pair(1, "Old message")] }],
            nextCursor: null,
          };
      });
      const toggle = await screen.findByRole("switch", {
        name,
        checked: false,
      });
      click("Memories");
      await screen.findByText("Old message");
      fireEvent.click(toggle);
      const dialog = within(await screen.findByRole("dialog", { name }));
      assert.ok(dialog.getByText("sample-model"));
      assert.ok(dialog.getByText(method === "learning" ? "23" : "17"));
      assert.deepEqual(
        sent(method).map((call) => call.input),
        [{ personaId: "sky", action: "on", dryRun: true }],
      );
      fireEvent.click(dialog.getByRole("button", { name: "Turn on" }));
      await screen.findByRole("heading", { name: /Updated/ });
      await screen.findByText("No conversations");
      assert.ok(!screen.queryByText("Old message"));
      assert.ok(
        screen.getByRole("button", { name: "Memories", pressed: true }),
      );
      assert.ok(screen.getByRole("switch", { name, checked: !stale }));
      assert.equal(sent("inventory").length, 2);
      assert.equal(
        sent(method)[1]?.expectedConfigRevision,
        inventory.configRevision,
      );
      assert.deepEqual(sent(method)[1]?.input, {
        personaId: "sky",
        action: "on",
        dryRun: false,
        expectedConfigRevision: inventory.configRevision,
      });
      assert.equal(screen.queryByRole("dialog")?.textContent, undefined);
      if (stale) assert.ok(screen.getByRole("alert"));
    });
  }
}

void test("A changed revision alone refreshes the list and details without confirmation", async () => {
  let previewed = false;
  const sent = show(({ operation }) => {
    if (operation === "admin.persona.learning") {
      previewed = true;
      return { ...learning, configRevision: 4 };
    }
    if (previewed && operation === "admin.persona.inventory")
      return { ...inventory, configRevision: 4 };
    if (previewed && operation === "admin.persona.seed")
      return { ...seed("sky"), backgroundCount: 42 };
  });
  await screen.findByText("Profile of sky");
  fireEvent.click(screen.getByRole("switch", { name: learningLabel }));
  await screen.findByText("42");
  assert.ok(!screen.queryByRole("dialog"));
  assert.equal(sent("inventory").length, 2);
  assert.deepEqual(
    sent("learning").map((c) => c.input.dryRun),
    [true],
  );
});

void test("A failed refresh after saving hides the old switch and details and shows the error", async () => {
  let saved = false;
  show(({ operation, input }) => {
    if (operation === "admin.persona.learning") {
      saved = input.dryRun === false;
      return saved
        ? { ...learning, enabled: true, configRevision: 4, state: "pending" }
        : learning;
    }
    if (saved && operation === "admin.persona.inventory")
      return failure("DB_BUSY", 503);
  });
  await screen.findByText("Profile of sky");
  fireEvent.click(screen.getByRole("switch", { name: learningLabel }));
  fireEvent.click(await screen.findByRole("button", { name: "Turn on" }));
  assert.match(
    (await screen.findByRole("alert")).textContent ?? "",
    /read queue/,
  );
  assert.ok(!screen.queryByRole("switch"));
  assert.ok(!screen.queryByText("Profile of sky"));
  assert.ok(!screen.queryByRole("group", { name: "Personas" }));
});

void test("Closing a learning off preview keeps the setting and the next preview reads again", async () => {
  const sent = show(({ operation }) => {
    if (operation === "admin.persona.inventory")
      return {
        ...inventory,
        personas: [{ ...person("sky", "Sky"), learningEnabled: true }],
      };
    if (operation === "admin.persona.learning")
      return {
        personaId: "sky",
        enabled: true,
        model: "local",
        configRevision: 3,
        state: "idle",
        pendingTraces: 0,
        reason: null,
      };
  });
  const toggle = await screen.findByRole("switch", {
    name: learningLabel,
    checked: true,
  });
  for (let count = 1; count <= 2; count++) {
    fireEvent.click(toggle);
    await screen.findByRole("button", { name: "Turn off" });
    fireEvent.keyDown(document, { key: "Escape" });
    assert.ok(!screen.queryByRole("dialog"));
    assert.ok(
      screen.getByRole("switch", { name: learningLabel, checked: true }),
    );
    assert.equal(sent("learning").length, count);
    assert.deepEqual(sent("learning").at(-1)?.input, {
      personaId: "sky",
      action: "off",
      dryRun: true,
    });
  }
});

const deletion = {
  personaId: "sky",
  configRevision: inventory.configRevision,
  deleteDigest: "d".repeat(64),
  archivePath: "/home/.memnive/discarded-personas/deleted/<uuid>",
  directoryPresent: true,
  homeDefault: true,
  directoryPins: 12,
  learningPermission: false,
  embeddingPermission: true,
  workBoundarySetting: false,
  pendingTurns: 34,
};
/** A Worker that removes a persona once its deletion is confirmed. */
function deletable(personas: ReturnType<typeof person>[], plan = deletion) {
  let left = personas;
  return show(({ operation, input }) => {
    if (operation === "admin.persona.inventory") {
      const changed = left !== personas;
      return {
        ...inventory,
        personaId: changed && plan.homeDefault ? null : inventory.personaId,
        configRevision: changed ? 4 : 3,
        personas: left,
      };
    }
    if (operation !== "admin.persona.delete") return undefined;
    if (input.dryRun) return plan;
    left = personas.filter((item) => item.personaId !== plan.personaId);
    return { ...plan, configRevision: 4 };
  });
}
const deleteButton = () =>
  screen.findByRole<HTMLButtonElement>("button", { name: "Delete persona" });
const deleteDialog = () =>
  screen.findByRole("dialog", { name: "Delete persona?" });
/** The value shown under a label of the preview. */
const shown = (dialog: HTMLElement, label: string) =>
  within(dialog).getByText(label).nextElementSibling?.textContent;

void test("Deleting a persona previews what is removed, sends the reviewed state and opens the next persona", async () => {
  const sent = deletable([person("mira", "Mira"), person("sky", "Sky")]);
  await screen.findByText("Profile of sky");
  click("Inspector");
  fireEvent.click(await deleteButton());
  const dialog = await deleteDialog();
  assert.deepEqual(
    sent("delete").map((call) => call.input),
    [{ personaId: "sky", dryRun: true }],
  );
  assert.equal(sent("delete")[0]?.expectedConfigRevision, undefined);
  assert.deepEqual(
    [
      "Persona",
      "Default",
      "Directory pins",
      "Pending turns",
      "Vector permission",
      "Learning permission",
      "Archive",
    ].map((label) => shown(dialog, label)),
    ["Sky (sky)", "Yes", "12", "34", "Present", "None", deletion.archivePath],
  );
  assert.ok(
    within(dialog).getByText(
      /files are archived\. Verified private memory scopes/,
    ),
  );
  fireEvent.click(
    within(dialog).getByRole("button", { name: "Confirm delete" }),
  );
  await screen.findByText("Profile of mira");
  assert.ok(!screen.queryByRole("dialog"));
  assert.ok(!screen.queryByRole("alert"));
  assert.ok(!screen.queryByRole("button", { name: /Sky/ }));
  assert.ok(screen.getByRole("button", { name: "Seed", pressed: true }));
  assert.equal(sent("inventory").length, 2);
  assert.equal(sent("delete").length, 2);
  assert.deepEqual(sent("delete")[1]?.input, {
    personaId: "sky",
    dryRun: false,
    expectedConfigRevision: 3,
    expectedDeleteDigest: deletion.deleteDigest,
  });
  assert.equal(sent("delete")[1]?.expectedConfigRevision, 3);
});

void test("Deleting the last persona leaves none", async () => {
  deletable([person("sky", "Sky")]);
  fireEvent.click(await deleteButton());
  await deleteDialog();
  click("Confirm delete");
  await screen.findByText("No personas");
  assert.ok(!screen.queryByRole("dialog"));
  assert.ok(!screen.queryByRole("alert"));
  assert.ok(!screen.queryByRole("button", { name: "Delete persona" }));
});

void test("An unavailable persona without files can be deleted", async () => {
  const sent = deletable([person("sky", "Sky"), person("lost", null)], {
    ...deletion,
    personaId: "lost",
    directoryPresent: false,
    homeDefault: false,
  });
  await screen.findByText("Profile of sky");
  click(/lost Unavailable/);
  fireEvent.click(await deleteButton());
  const dialog = await deleteDialog();
  assert.equal(shown(dialog, "Persona"), "lost");
  assert.equal(shown(dialog, "Default"), "No");
  assert.doesNotMatch(
    within(dialog).getByText(/No files remain/).textContent ?? "",
    /scope/,
  );
  assert.ok(!within(dialog).queryByText("Archive"));
  click("Confirm delete");
  await screen.findByText("Profile of sky");
  assert.ok(!screen.queryByRole("button", { name: /lost/ }));
  assert.deepEqual(
    sent("delete").map(({ input }) => [input.personaId, input.dryRun]),
    [
      ["lost", true],
      ["lost", false],
    ],
  );
});

void test("Closing the deletion preview deletes nothing and returns the focus", async () => {
  const sent = deletable(inventory.personas);
  await screen.findByText("Profile of sky");
  for (const [index, close] of [
    () => click("Close dialog"),
    () => fireEvent.keyDown(document, { key: "Escape" }),
  ].entries()) {
    fireEvent.click(await deleteButton());
    await deleteDialog();
    close();
    assert.ok(!screen.queryByRole("dialog"));
    assert.equal(document.activeElement, await deleteButton());
    assert.equal(sent("delete").length, index + 1);
  }
  assert.ok(sent("delete").every(({ input }) => input.dryRun === true));
  assert.equal(sent("inventory").length, 1);
  assert.ok(screen.getByText("Profile of sky"));
});

void test("Deletion and the switches wait for each other, and another persona drops the preview", async () => {
  const pending = Promise.withResolvers<unknown>();
  const saved = Promise.withResolvers<unknown>();
  const sent = show(({ operation, input }) => {
    if (operation === "admin.persona.learning") return learning;
    if (operation !== "admin.persona.delete") return undefined;
    if (!input.dryRun) return saved.promise;
    return input.personaId === "sky"
      ? pending.promise
      : { ...deletion, personaId: input.personaId };
  });
  const controls = () => [
    ...screen.getAllByRole<HTMLButtonElement>("switch"),
    screen.getByRole<HTMLButtonElement>("button", { name: "Delete persona" }),
  ];
  await screen.findByText("Profile of sky");
  // The switches' preview holds the deletion back as well.
  fireEvent.click(screen.getByRole("switch", { name: learningLabel }));
  assert.ok(controls().every((control) => control.disabled));
  await screen.findByRole("dialog", { name: learningLabel });
  click("Close dialog");
  fireEvent.click(await deleteButton());
  assert.ok(controls().every((control) => control.disabled));
  await waitFor(() => assert.equal(sent("delete").length, 1));
  click(/Mira mira/);
  await screen.findByText("Profile of mira");
  await act(async () => pending.resolve(deletion));
  assert.ok(!screen.queryByRole("dialog"));
  assert.ok(controls().every((control) => !control.disabled));

  fireEvent.click(await deleteButton());
  const dialog = await deleteDialog();
  assert.equal(shown(dialog, "Persona"), "Mira (mira)");
  click("Confirm delete");
  assert.ok(controls().every((control) => control.disabled));
  for (const button of within(dialog).getAllByRole("button"))
    assert.ok(button.hasAttribute("disabled"));
  fireEvent.keyDown(document, { key: "Escape" });
  assert.ok(screen.getByRole("dialog"));
  await act(async () =>
    saved.resolve({ ...deletion, personaId: "mira", configRevision: 4 }),
  );
  await waitFor(() => assert.ok(!screen.queryByRole("dialog")));
  assert.equal(
    sent("delete").filter(({ input }) => input.dryRun === false).length,
    1,
  );
});

const busyText = /learning or forgetting is in progress/;
const archivalText = /memnive persona recover/;
for (const { code, status, reason, text, reloads } of [
  { code: "DB_BUSY", status: 503, text: /queue is full/, reloads: false },
  { code: "NOT_FOUND", status: 404, text: /no longer exists/, reloads: true },
  { code: "CONFLICT", status: 409, text: /changed since/, reloads: true },
  {
    code: "CONFLICT",
    status: 409,
    reason: "PERSONA_BUSY",
    text: busyText,
    reloads: true,
  },
  {
    code: "CONFLICT",
    status: 409,
    reason: "PERSONA_ARCHIVAL_PENDING",
    text: archivalText,
    reloads: true,
  },
]) {
  void test(`A deletion preview that fails with ${reason ?? code} shows why${reloads ? " and reads the list again" : ""}`, async () => {
    const sent = show(({ operation }) =>
      operation === "admin.persona.delete"
        ? failure(code, status, undefined, reason)
        : undefined,
    );
    await screen.findByText("Profile of sky");
    fireEvent.click(await deleteButton());
    assert.match((await screen.findByRole("alert")).textContent ?? "", text);
    await screen.findByText("Profile of sky");
    assert.ok(!screen.queryByRole("dialog"));
    assert.equal((await deleteButton()).disabled, false);
    assert.equal(sent("inventory").length, reloads ? 2 : 1);
    assert.equal(sent("delete").length, 1);
  });
}

for (const { name, answer, text } of [
  {
    name: "a conflict",
    answer: () => failure("CONFLICT", 409),
    text: /changed since/,
  },
  {
    name: "an error",
    answer: () => failure("INTERNAL", 500),
    text: /encountered an error/,
  },
  {
    name: "busy learning",
    answer: () => failure("CONFLICT", 409, undefined, "PERSONA_BUSY"),
    text: busyText,
  },
  {
    name: "a pending archive",
    answer: () =>
      failure("CONFLICT", 409, undefined, "PERSONA_ARCHIVAL_PENDING"),
    text: archivalText,
  },
  ...[
    { name: "another persona", personaId: "mira" },
    { name: "the preview alone", configRevision: 3 },
    { name: "other contents", deleteDigest: "e".repeat(64) },
  ].map(({ name, ...changed }) => ({
    name: `an answer about ${name}`,
    answer: () => ({
      ...deletion,
      personaId: "lost",
      configRevision: 4,
      ...changed,
    }),
    text: /Invalid persona response/,
  })),
]) {
  void test(`A deletion that ends in ${name} keeps the persona open and the reason on screen`, async () => {
    // The list takes a while, so nothing of the page before it remains.
    const list = Promise.withResolvers<unknown>();
    let tried = false;
    const sent = show(({ operation, input }) => {
      if (operation === "admin.persona.inventory" && tried) return list.promise;
      if (operation !== "admin.persona.delete") return undefined;
      if (input.dryRun) return { ...deletion, personaId: "lost" };
      tried = true;
      return answer();
    });
    await screen.findByText("Profile of sky");
    click(/lost Unavailable/);
    fireEvent.click(await deleteButton());
    await deleteDialog();
    click("Confirm delete");
    await waitFor(() => assert.equal(sent("inventory").length, 2));
    await waitFor(() =>
      assert.ok(!screen.queryByRole("group", { name: "Personas" })),
    );
    assert.ok(!screen.queryByRole("dialog"));
    await act(async () => list.resolve({ ...inventory, configRevision: 4 }));
    assert.match((await screen.findByRole("alert")).textContent ?? "", text);
    assert.ok(
      screen.getByRole("button", { name: /lost Unavailable/, pressed: true }),
    );
    assert.equal(screen.getAllByRole("alert").length, 1);
    // Choosing a persona puts the message away.
    click(/Mira mira/);
    assert.ok(!screen.queryByRole("alert"));
  });
}

void test("A deletion preview of changed settings reads the list again without asking", async () => {
  let previewed = false;
  const sent = show(({ operation }) => {
    if (operation === "admin.persona.delete") {
      previewed = true;
      return { ...deletion, configRevision: 4 };
    }
    if (previewed && operation === "admin.persona.inventory")
      return { ...inventory, configRevision: 4 };
  });
  await screen.findByText("Profile of sky");
  fireEvent.click(await deleteButton());
  await waitFor(() => assert.equal(sent("inventory").length, 2));
  await screen.findByText("Profile of sky");
  assert.ok(!screen.queryByRole("dialog"));
  // The next preview matches the list and asks.
  fireEvent.click(await deleteButton());
  await deleteDialog();
  assert.ok(sent("delete").every(({ input }) => input.dryRun === true));
});

void test("A failed deletion stays on screen when the list cannot be read, and a new preview puts it away", async () => {
  let tried = false;
  let broken = true;
  show(({ operation, input }) => {
    if (operation === "admin.persona.inventory" && tried && broken)
      return failure("DB_BUSY", 503);
    if (operation !== "admin.persona.delete") return undefined;
    if (input.dryRun) return deletion;
    tried = true;
    return failure("INTERNAL", 500);
  });
  await screen.findByText("Profile of sky");
  fireEvent.click(await deleteButton());
  await deleteDialog();
  click("Confirm delete");
  await screen.findByText(/queue is full/);
  assert.ok(screen.getByText(/encountered an error/));
  assert.ok(!screen.queryByRole("button", { name: "Delete persona" }));
  broken = false;
  click("Refresh");
  await screen.findByText("Profile of sky");
  fireEvent.click(await deleteButton());
  await deleteDialog();
  click("Confirm delete");
  await screen.findByText(/encountered an error/);
  await screen.findByText("Profile of sky");
  fireEvent.click(await deleteButton());
  assert.ok(!screen.queryByRole("alert"));
  await deleteDialog();
});

void test("A persona that disappeared gives way to another's Seed without reading its conversations", async () => {
  let gone = false;
  const sent = show(({ operation, input }) => {
    if (operation === "admin.persona.inventory" && gone)
      return {
        ...inventory,
        personas: inventory.personas.filter(
          ({ personaId }) => personaId !== "mira",
        ),
      };
    if (operation === "admin.persona.conversations")
      return {
        personaId: input.personaId,
        conversations: [],
        nextCursor: null,
      };
    if (operation !== "admin.persona.delete") return undefined;
    gone = true;
    return failure("NOT_FOUND", 404);
  });
  await screen.findByText("Profile of sky");
  click(/Mira mira/);
  click("Memories");
  await screen.findByText("No conversations");
  fireEvent.click(await deleteButton());
  await screen.findByText("Profile of sky");
  assert.ok(screen.getByRole("button", { name: "Seed", pressed: true }));
  assert.match(screen.getByRole("alert").textContent ?? "", /no longer exists/);
  assert.deepEqual(
    sent("conversations").map(({ input }) => input.personaId),
    ["mira"],
  );
});

void test("A save in Use holds back the persona's changes until the list is read again, and a deletion holds back Use", async () => {
  const selected = Promise.withResolvers<unknown>();
  const list = Promise.withResolvers<unknown>();
  const deleted = Promise.withResolvers<unknown>();
  let reads = 0;
  const sent = show(({ operation, input }) => {
    if (operation === "admin.persona.inventory")
      return ++reads === 2 ? list.promise : undefined;
    if (operation === "admin.persona.select") return selected.promise;
    if (operation === "admin.persona.delete")
      return input.dryRun
        ? { ...deletion, configRevision: 4 }
        : deleted.promise;
  });
  const held = () => {
    const controls = [
      ...screen.getAllByRole<HTMLButtonElement>("switch"),
      screen.getByRole<HTMLButtonElement>("button", { name: "Delete persona" }),
    ];
    assert.equal(controls.length, 3);
    for (const control of controls) {
      assert.ok(control.disabled);
      // Unlike a dispatched event, this does nothing to a disabled control.
      act(() => control.click());
    }
  };
  await screen.findByText("Profile of sky");
  click("Use");
  fireEvent.change(choice("Default persona"), { target: { value: "mira" } });
  await waitFor(() => assert.equal(sent("select").length, 1));
  click("Personas");
  held();
  await act(async () =>
    selected.resolve({ personaId: "mira", configRevision: 4 }),
  );
  await waitFor(() => assert.equal(reads, 2));
  held();
  assert.equal(sent("delete").length, 0);
  assert.equal(sent("learning").length + sent("embedding").length, 0);
  await act(async () => list.resolve({ ...inventory, configRevision: 4 }));
  await waitFor(async () => assert.ok(!(await deleteButton()).disabled));

  fireEvent.click(await deleteButton());
  await deleteDialog();
  click("Confirm delete");
  await waitFor(() => assert.equal(sent("delete").length, 2));
  click("Use");
  assert.ok(choice("Default persona").disabled);
  await act(async () => deleted.resolve({ ...deletion, configRevision: 5 }));
  await settled();
  assert.ok(!choice("Default persona").disabled);
  assert.equal(reads, 3);
  assert.equal(sent("select").length, 1);
});

/** A Worker that keeps the default and the directory selections the way
 *  the real one does: it refuses a stale revision and a directory that is
 *  not there, and stores a directory without the slash at its end. */
function places(start: {
  personas?: ReturnType<typeof person>[];
  personaId?: string | null;
  directories?: Record<string, string | null>;
}) {
  const state = {
    personaId: start.personaId ?? null,
    directories: new Map(Object.entries(start.directories ?? {})),
    revision: 3,
  };
  const sent = show(({ operation, input }) => {
    if (operation === "admin.persona.inventory")
      return {
        personaId: state.personaId,
        configRevision: state.revision,
        personas: start.personas ?? inventory.personas,
        personaDirectories: Object.fromEntries(
          [...state.directories].sort(([a], [b]) => a.localeCompare(b)),
        ),
      };
    if (operation !== "admin.persona.select") return undefined;
    if (input.expectedConfigRevision !== state.revision)
      return failure("CONFLICT", 409);
    const chosen = input.personaId as string | null | undefined;
    if (typeof input.directory !== "string") {
      state.personaId = chosen ?? null;
      state.revision += 1;
      return { personaId: state.personaId, configRevision: state.revision };
    }
    const directory = input.directory.replace(/\/$/u, "");
    if (!directory.startsWith("/") || directory.includes("missing"))
      return failure("INVALID_ARGUMENT", 400);
    if (chosen === undefined) state.directories.delete(directory);
    else state.directories.set(directory, chosen);
    state.revision += 1;
    return {
      personaId: chosen ?? null,
      configRevision: state.revision,
      directory,
    };
  });
  return {
    state,
    sent,
    selections: () => sent("select").map((call) => call.input),
  };
}
const choice = (name: string) =>
  screen.getByRole<HTMLSelectElement>("combobox", { name });
// With its list of directories, the field reads as a combobox.
const typed = () => choice("Directory");
/** Waits until the table has read the Worker again and takes a change. */
const settled = () => waitFor(() => assert.equal(typed().disabled, false));

void test("Use saves the default and each directory as its row changes", async () => {
  const { state, selections } = places({
    personaId: "sky",
    directories: { "/work/old": "lost", "/work/quiet": null },
  });
  await screen.findByText("Profile of sky");
  click(/Mira mira/);
  click("Memories");
  click("Use");
  assert.ok(!screen.queryByRole("group", { name: "Personas" }));
  assert.equal(choice("Default persona").value, "sky");
  assert.deepEqual(
    [...choice("Default persona").options].map((option) => option.text),
    ["Off", "Mira", "Sky"],
  );
  assert.equal(choice("Persona in /work/quiet").value, "");
  // A persona that cannot be opened stays what the directory names.
  assert.equal(choice("Persona in /work/old").value, "lost");
  within(choice("Persona in /work/old").closest("tr")!).getByText(
    "Unavailable",
  );
  // The directories of the Scopes on this device are offered.
  assert.deepEqual(
    [...typed().list!.options].map((option) => option.value),
    ["/sample"],
  );

  fireEvent.change(choice("Default persona"), { target: { value: "mira" } });
  await waitFor(() => assert.equal(choice("Default persona").value, "mira"));
  await settled();
  fireEvent.change(choice("Persona in /work/quiet"), {
    target: { value: "sky" },
  });
  await waitFor(() =>
    assert.equal(choice("Persona in /work/quiet").value, "sky"),
  );
  await settled();
  click("Remove /work/old");
  await waitFor(() =>
    assert.ok(
      !screen.queryByRole("combobox", { name: "Persona in /work/old" }),
    ),
  );
  await settled();
  assert.deepEqual(selections(), [
    { personaId: "mira", dryRun: false, expectedConfigRevision: 3 },
    {
      directory: "/work/quiet",
      personaId: "sky",
      dryRun: false,
      expectedConfigRevision: 4,
    },
    { directory: "/work/old", dryRun: false, expectedConfigRevision: 5 },
  ]);

  const add = () =>
    screen.getByRole<HTMLButtonElement>("button", { name: "Add directory" });
  assert.equal(add().disabled, true);
  fireEvent.change(typed(), { target: { value: "/work/missing" } });
  click("Add directory");
  // A refused directory stays typed, and what went wrong shows by the table.
  await screen.findByRole("alert");
  await settled();
  assert.equal(typed().value, "/work/missing");
  fireEvent.change(typed(), { target: { value: "/sample/" } });
  fireEvent.change(choice("Persona in the directory"), {
    target: { value: "" },
  });
  click("Add directory");
  await waitFor(() => assert.equal(choice("Persona in /sample").value, ""));
  await settled();
  assert.equal(typed().value, "");
  assert.ok(!screen.queryByRole("alert"));
  assert.deepEqual(selections().at(-1), {
    directory: "/sample/",
    personaId: null,
    dryRun: false,
    expectedConfigRevision: 6,
  });
  // A selected directory is no longer offered.
  assert.equal(typed().list!.options.length, 0);

  fireEvent.change(choice("Default persona"), { target: { value: "" } });
  await waitFor(() => assert.equal(state.personaId, null));
  await settled();
  assert.deepEqual(selections().at(-1), {
    personaId: null,
    dryRun: false,
    expectedConfigRevision: 7,
  });
  // The persona and the tab that were open come back, without the mark.
  click("Personas");
  const list = within(screen.getByRole("group", { name: "Personas" }));
  assert.ok(list.getByRole("button", { name: /^Mira mira$/, pressed: true }));
  assert.ok(list.getByRole("button", { name: /^Sky sky$/ }));
  assert.ok(screen.getByRole("button", { name: "Memories", pressed: true }));
});

void test("Use takes a directory without a persona, and a stale change reads the table again", async () => {
  const { state, sent, selections } = places({
    personas: [],
    directories: { "/work/quiet": null },
  });
  await screen.findByText("No personas");
  click("Use");
  assert.deepEqual(
    [...choice("Default persona").options].map((option) => option.text),
    ["Off"],
  );
  // Another change reaches the Worker first.
  state.directories.set("/work/other", null);
  state.revision += 1;
  click("Remove /work/quiet");
  await screen.findByRole("alert");
  await settled();
  assert.ok(choice("Persona in /work/other"));
  assert.ok(choice("Persona in /work/quiet"));
  assert.equal(sent("inventory").length, 2);
  click("Remove /work/quiet");
  await waitFor(() =>
    assert.ok(
      !screen.queryByRole("combobox", { name: "Persona in /work/quiet" }),
    ),
  );
  assert.deepEqual(selections().at(-1), {
    directory: "/work/quiet",
    dryRun: false,
    expectedConfigRevision: 4,
  });
  // Reading everything again stays in Use.
  await settled();
  click("Refresh");
  await waitFor(() => assert.equal(sent("inventory").length, 4));
  await waitFor(() => assert.ok(choice("Persona in /work/other")));
});

void test("Use keeps a save in progress across the views, and shows no table after a failed read", async () => {
  const saved = Promise.withResolvers<unknown>();
  let reads = 0;
  const sent = show(({ operation }) => {
    if (operation === "admin.persona.inventory" && ++reads > 1)
      return failure("INTERNAL", 500);
    return operation === "admin.persona.select" ? saved.promise : undefined;
  });
  await screen.findByText("Profile of sky");
  click("Use");
  fireEvent.change(choice("Default persona"), { target: { value: "mira" } });
  await waitFor(() => assert.equal(sent("select").length, 1));
  click("Personas");
  click("Use");
  assert.equal(choice("Default persona").disabled, true);
  await act(async () =>
    saved.resolve({ personaId: "mira", configRevision: 4 }),
  );
  // What was read before the save may be out of date.
  await screen.findByRole("alert");
  assert.ok(!screen.queryByRole("table"));
  assert.ok(screen.getByRole("button", { name: "Use", pressed: true }));
});

void test("A terminal chooses its directories, and shows the server's default without a way to change it", async () => {
  const directories = new Map<string, string | null>([["/work/quiet", null]]);
  let revision = 3;
  const worker = stub(
    ({ operation, input }) => {
      if (operation === "admin.persona.inventory")
        return {
          ...inventory,
          configRevision: revision,
          personaDirectories: Object.fromEntries(directories),
        };
      if (operation !== "admin.persona.select") return undefined;
      directories.set(String(input.directory), input.personaId as string);
      revision += 1;
      return {
        directory: input.directory,
        personaId: input.personaId,
        configRevision: revision,
      };
    },
    (path) =>
      path === "/api/dashboard/remote"
        ? Response.json({
            schemaVersion: 1,
            destination,
            mode: "online",
          })
        : undefined,
  );
  window.location.hash = `#/persona?scope=${scopeId}`;
  render(<App dashboardApi={worker.api} />);
  const sent = (name: string) =>
    worker.calls.filter((call) => call.operation === `admin.persona.${name}`);
  const fixed = await screen.findByRole("combobox", {
    name: "Default persona",
  });
  assert.equal((fixed as HTMLSelectElement).value, "sky");
  assert.equal((fixed as HTMLSelectElement).disabled, true);
  // The server keeps the personas themselves.
  assert.ok(!screen.queryByRole("button", { name: "Personas" }));
  assert.ok(!screen.queryByRole("button", { name: "Use" }));
  assert.equal(sent("seed").length, 0);
  fireEvent.change(choice("Persona in /work/quiet"), {
    target: { value: "mira" },
  });
  await waitFor(() =>
    assert.deepEqual(sent("select").at(-1)?.input, {
      directory: "/work/quiet",
      personaId: "mira",
      dryRun: false,
      expectedConfigRevision: 3,
    }),
  );
  await waitFor(() =>
    assert.equal(choice("Persona in /work/quiet").value, "mira"),
  );
  assert.equal(choice("Default persona").disabled, true);
  assert.ok(!screen.queryByRole("alert"));
});

void test("Persona shows neither view while this device's mode cannot be read", async () => {
  const worker = stub(
    () => undefined,
    (path) =>
      path === "/api/dashboard/remote"
        ? Response.json({ error: { message: "Unavailable" } }, { status: 500 })
        : undefined,
  );
  window.location.hash = `#/persona?scope=${scopeId}`;
  render(<App dashboardApi={worker.api} />);
  await screen.findByRole("alert");
  assert.ok(screen.getByRole("heading", { name: "Persona" }));
  assert.ok(!screen.queryByRole("button", { name: "Use" }));
  assert.ok(!screen.queryByRole("combobox", { name: "Default persona" }));
  assert.equal(
    worker.calls.filter((call) => call.operation?.startsWith("admin.persona."))
      .length,
    0,
  );
});

for (const denied of [false, true]) {
  void test(`Persona remains in navigation when ${denied ? "access is denied" : "the list is empty"}`, async () => {
    const sent = show(({ operation }) =>
      operation === "admin.persona.inventory"
        ? denied
          ? failure("SCOPE_DENIED", 403)
          : {
              personaId: null,
              personas: [],
              configRevision: 0,
              personaDirectories: {},
            }
        : undefined,
    );
    await screen.findByText("No personas");
    assert.ok(screen.getByRole("button", { name: "Persona", current: "page" }));
    assert.equal(sent("seed").length, 0);
    assert.ok(!screen.queryByRole("alert"));
  });
}
