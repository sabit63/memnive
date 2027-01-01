import assert from "node:assert/strict";
import test, { afterEach } from "node:test";
import React from "react";
import { App } from "../../packages/dashboard/src/app.js";
import { id, knownAt, scopeId } from "./knowledge-fixtures.js";
import {
  act,
  cleanup,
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

const person = (personaId: string, seedName: string) => ({
  personaId,
  seedName,
  icon: null,
  available: true,
  learningEnabled: false,
  embeddingEnabled: false,
  workBoundary: false,
});
const inventory = {
  personaId: "sky",
  configRevision: 3,
  personas: [person("mira", "Mira"), person("sky", "Sky")],
  personaDirectories: {},
};
const seedText = "Grow patient";
const seedDirection = {
  personaId: "sky",
  stateVersion: 7,
  personaGeneration: id(90),
  statement: seedText as string | null,
  source: "seed",
  revision: 0,
  updatedAt: null as string | null,
};
const override = {
  ...seedDirection,
  stateVersion: 8,
  statement: "Grow bold",
  source: "override",
  revision: 1,
  updatedAt: knownAt,
};
const cleared = { ...override, statement: null, source: "cleared" };

const show = "admin.persona.direction.show";
const update = "admin.persona.direction.update";
/** A Worker that keeps one direction, unless `respond` answers first. */
function open(
  start: typeof seedDirection = seedDirection,
  respond: (call: Call) => unknown = () => undefined,
  learningDirection: string | null | undefined = seedText,
) {
  let current = start;
  const events: unknown[] = [];
  const worker = stub((call) => {
    const { operation, input } = call;
    const answer = respond(call);
    if (answer !== undefined) return answer;
    const { personaId } = input;
    if (operation === "admin.persona.inventory") return inventory;
    if (operation === "admin.persona.seed")
      return {
        personaId,
        backgroundCount: 0,
        seed: {
          name: personaId,
          profile: `Profile of ${String(personaId)}`,
          learning_direction: learningDirection,
          beliefs: [],
          revisable_beliefs: [],
          traits: [],
          values: [],
          voice: null,
          value_shift_steps: 1,
        },
      };
    if (operation === "admin.persona.state")
      return { personaId, beliefs: [], values: [] };
    if (operation === "admin.persona.history")
      return { personaId, events, nextCursor: null };
    if (operation === show) return { ...current, personaId };
    if (operation !== update) return undefined;
    const { action } = input;
    current = {
      ...current,
      stateVersion: current.stateVersion + 1,
      revision: current.revision + 1,
      updatedAt: knownAt,
      ...(action === "set"
        ? { source: "override", statement: String(input.statement) }
        : action === "clear"
          ? { source: "cleared", statement: null }
          : { source: "seed", statement: learningDirection ?? null }),
    };
    events.unshift({
      version: current.stateVersion,
      createdAt: knownAt,
      kind: "direction",
      action,
      revision: current.revision,
    });
    return { ...current, changed: true };
  });
  window.location.hash = `#/persona?scope=${scopeId}`;
  render(<App dashboardApi={worker.api} />);
  return {
    sent: (operation: string) =>
      worker.calls.filter((call) => call.operation === operation),
    /** Another program changes the direction. */
    change: (next: typeof seedDirection) => {
      current = next;
    },
  };
}
const section = () =>
  within(screen.getByRole("region", { name: "Learning direction" }));
const button = (name: string) =>
  section().getByRole<HTMLButtonElement>("button", { name });
const box = () =>
  section().getByRole<HTMLTextAreaElement>("textbox", { name: "Override" });
const write = (value: string) => fireEvent.change(box(), { target: { value } });
const tab = (name: string) =>
  fireEvent.click(screen.getByRole("button", { name }));
async function beliefs() {
  await screen.findByText("Profile of sky");
  tab("Beliefs");
  await waitFor(() => box());
  await screen.findByRole("heading", { name: "History" });
}
const disabled = () =>
  ["Save override", "Clear", "Reset to seed"].map((n) => button(n).disabled);
const historyReads = "admin.persona.history";
/** As the Dashboard shows it, which depends on the locale of the machine. */
const shown = (count: number) => count.toLocaleString();
const tooLong = `Shorten the text to ${shown(2000)} characters.`;

for (const { start, badge, texts, reference, off } of [
  {
    start: seedDirection,
    badge: "Seed",
    texts: [seedText],
    reference: false,
    off: [true, false, true],
  },
  {
    start: { ...seedDirection, statement: null },
    badge: "Seed",
    texts: ["No learning direction"],
    reference: false,
    off: [true, false, true],
  },
  {
    start: override,
    badge: "Override",
    texts: ["Grow bold", seedText, /Revision 1 · /],
    reference: true,
    off: [true, false, false],
  },
  {
    start: cleared,
    badge: "Cleared",
    texts: ["No learning direction", seedText, /Revision 1 · /],
    reference: true,
    off: [true, true, false],
  },
])
  void test(`The direction shows as ${badge} with ${String(texts[0])}`, async () => {
    open(start);
    await beliefs();
    assert.ok(section().getByText(badge, { selector: ".status-badge" }));
    for (const text of texts)
      assert.ok(section().getByText(text, { ignore: "textarea" }));
    assert.equal(!!section().queryByText("Seed direction"), reference);
    assert.equal(!!section().queryByText(/Revision/), start.revision > 0);
    assert.deepEqual(disabled(), off);
    assert.equal(box().value, badge === "Override" ? "Grow bold" : "");
  });

void test("The Seed shows its own direction, also under an override, and nothing without one", async () => {
  open(override);
  await screen.findByText("Profile of sky");
  assert.ok(screen.getByRole("heading", { name: "Seed direction" }));
  assert.ok(screen.getByText(seedText));
  assert.ok(!screen.queryByText("Grow bold"));
  cleanup();
  open(cleared, undefined, null);
  await screen.findByText("Profile of sky");
  assert.ok(!screen.queryByText("Seed direction"));
  await beliefs();
  assert.ok(section().getByText("None"));
});

void test("Set, clear and reset send the reviewed state, and the history is read again", async () => {
  const { sent } = open();
  await beliefs();
  assert.ok(screen.getByText("No history"));
  write("Grow bold");
  // Both clicks come before the button is rendered as disabled.
  act(() => {
    button("Save override").click();
    button("Save override").click();
  });
  await section().findByText("Override saved.");
  assert.ok(section().getByText("Override", { selector: ".status-badge" }));
  assert.deepEqual(disabled(), [true, false, false]);
  await screen.findByText("Set · Revision 1");
  fireEvent.click(button("Clear"));
  await section().findByText(
    "Direction cleared. Your text is kept as a draft.",
  );
  assert.equal(box().value, "Grow bold");
  assert.deepEqual(disabled(), [false, true, false]);
  await screen.findByText("Clear · Revision 2");
  fireEvent.click(button("Reset to seed"));
  await section().findByText(
    "Following the Seed. Your text is kept as a draft.",
  );
  assert.ok(section().getByText(seedText));
  await screen.findByText("Reset · Revision 3");
  const base = {
    personaId: "sky",
    expectedPersonaGeneration: seedDirection.personaGeneration,
  };
  assert.deepEqual(
    sent(update).map(({ input }) => input),
    [
      {
        ...base,
        action: "set",
        statement: "Grow bold",
        expectedStateVersion: 7,
      },
      { ...base, action: "clear", expectedStateVersion: 8 },
      { ...base, action: "reset", expectedStateVersion: 9 },
    ],
  );
  // The envelope takes the current revision, not the one of the list.
  assert.ok(sent(update).every((call) => call.expectedConfigRevision === 2));
  assert.equal(sent(historyReads).length, 4);
  // An event has no text of the direction.
  const event = screen.getByText("Set · Revision 1").closest("div")!;
  assert.match(event.textContent ?? "", /^Learning direction .* · v8Set/);
  assert.ok(!event.textContent?.includes("Grow bold"));
});

void test("A change that changes nothing keeps the version for the next one", async () => {
  let same = true;
  const { sent } = open(override, ({ operation }) =>
    operation === update && same ? { ...override, changed: false } : undefined,
  );
  await beliefs();
  write("Grow bold ");
  fireEvent.click(button("Save override"));
  await section().findByText("Nothing changed.");
  assert.equal(box().value, "Grow bold");
  assert.equal(sent(historyReads).length, 1);
  same = false;
  fireEvent.click(button("Clear"));
  await section().findByText(/^Direction cleared/);
  assert.equal(sent(update)[1]?.input.expectedStateVersion, 8);
});

void test("A conflict is not retried: the draft waits until the latest state is reviewed", async () => {
  let stale = true;
  const { sent, change } = open(seedDirection, ({ operation }) =>
    operation === update && stale ? failure("CONFLICT", 409) : undefined,
  );
  await beliefs();
  write("My draft");
  fireEvent.click(button("Save override"));
  assert.match(
    (await section().findByRole("alert")).textContent ?? "",
    /changed since this was loaded\. Reload and review/,
  );
  assert.deepEqual(disabled(), [true, true, true]);
  // Editing does not put the reviewed state back in order.
  write("My other draft");
  assert.ok(section().getByRole("alert"));
  assert.deepEqual(disabled(), [true, true, true]);
  assert.equal(sent(update).length, 1);
  assert.equal(sent(show).length, 1);
  // The persona was made again meanwhile.
  change({ ...override, stateVersion: 2, personaGeneration: id(91) });
  stale = false;
  fireEvent.click(button("Reload direction"));
  await section().findByText("Grow bold");
  assert.ok(!section().queryByRole("alert"));
  assert.equal(box().value, "My other draft");
  await waitFor(() => assert.equal(sent("admin.persona.state").length, 2));
  assert.equal(sent(update).length, 1);
  fireEvent.click(button("Save override"));
  await section().findByText("Override saved.");
  assert.equal(sent(update)[1]?.input.expectedStateVersion, 2);
  assert.equal(sent(update)[1]?.input.expectedPersonaGeneration, id(91));
});

void test("Busy learning asks to wait, and the change is sent again only on request", async () => {
  let learning = true;
  const { sent } = open(seedDirection, ({ operation }) =>
    operation === update && learning
      ? failure("CONFLICT", 409, undefined, "PERSONA_BUSY")
      : undefined,
  );
  await beliefs();
  write("My draft");
  fireEvent.click(button("Save override"));
  assert.match(
    (await section().findByRole("alert")).textContent ?? "",
    /in progress\. Wait/,
  );
  assert.ok(button("Reload direction"));
  assert.equal(sent(update).length, 1);
  learning = false;
  fireEvent.click(button("Save override"));
  await section().findByText("Override saved.");
  assert.ok(!section().queryByRole("alert"));
  assert.equal(sent(update).length, 2);
});

void test("A direction without room in the context says what to do until the text changes", async () => {
  open(cleared, ({ operation }) =>
    operation === update ? failure("INVALID_ARGUMENT") : undefined,
  );
  await beliefs();
  write("Too long for the context");
  fireEvent.click(button("Save override"));
  assert.match(
    (await section().findByRole("alert")).textContent ?? "",
    /Shorten the text and save again/,
  );
  assert.ok(!section().queryByRole("button", { name: "Reload direction" }));
  write("Shorter");
  assert.ok(!section().queryByRole("alert"));
  assert.deepEqual(disabled(), [false, true, false]);
  fireEvent.click(button("Reset to seed"));
  assert.match(
    (await section().findByRole("alert")).textContent ?? "",
    /Seed direction does not fit/,
  );
});

for (const { name, answer, text } of [
  {
    name: "an error",
    answer: () => failure("INTERNAL", 500),
    text: /encountered an error/,
  },
  {
    name: "an answer about another persona",
    answer: () => ({ ...override, personaId: "mira", changed: true }),
    text: /Invalid persona response/,
  },
  {
    name: "an answer about another generation",
    answer: () => ({
      ...override,
      personaGeneration: id(91),
      changed: true,
    }),
    text: /Invalid persona response/,
  },
])
  void test(`A change that ends in ${name} may have been saved and asks for a reload`, async () => {
    open(override, ({ operation }) =>
      operation === update ? answer() : undefined,
    );
    await beliefs();
    fireEvent.click(button("Clear"));
    assert.match((await section().findByRole("alert")).textContent ?? "", text);
    assert.ok(section().getByText("Grow bold", { ignore: "textarea" }));
    assert.deepEqual(disabled(), [true, true, true]);
    assert.ok(button("Reload direction"));
  });

for (const { name, start, action, answer } of [
  {
    name: "a new override at the version before it",
    start: override,
    action: "Save override",
    answer: { ...override, statement: "My draft", changed: true },
  },
  {
    name: "a new override at an earlier version",
    start: override,
    action: "Save override",
    answer: {
      ...override,
      statement: "My draft",
      stateVersion: 7,
      changed: true,
    },
  },
  {
    name: "no change at another version",
    start: override,
    action: "Save override",
    answer: { ...override, stateVersion: 9, changed: false },
  },
  {
    name: "a cleared direction for an override",
    start: seedDirection,
    action: "Save override",
    answer: { ...cleared, changed: true },
  },
  {
    name: "an override for a clear",
    start: override,
    action: "Clear",
    answer: { ...override, stateVersion: 9, changed: true },
  },
  {
    name: "a cleared direction for a reset",
    start: override,
    action: "Reset to seed",
    answer: { ...cleared, stateVersion: 9, changed: true },
  },
])
  void test(`An answer with ${name} is not taken as saved and keeps the draft`, async () => {
    let wrong = true;
    const { sent } = open(start, ({ operation }) =>
      operation === update && wrong ? answer : undefined,
    );
    await beliefs();
    write("My draft");
    fireEvent.click(button(action));
    assert.match(
      (await section().findByRole("alert")).textContent ?? "",
      /Invalid persona response/,
    );
    assert.ok(!section().queryByText(/saved|cleared|Following|Nothing/));
    assert.equal(box().value, "My draft");
    assert.deepEqual(disabled(), [true, true, true]);
    assert.equal(sent(historyReads).length, 1);
    wrong = false;
    fireEvent.click(button("Reload direction"));
    await waitFor(() => assert.equal(button("Save override").disabled, false));
    assert.equal(box().value, "My draft");
    assert.equal(sent(update).length, 1);
  });

void test("A direction that cannot be read offers another read and no changes", async () => {
  let broken = true;
  open(override, ({ operation }) =>
    operation === show && broken ? failure("DB_BUSY", 503) : undefined,
  );
  await screen.findByText("Profile of sky");
  tab("Beliefs");
  await section().findByRole("alert");
  assert.ok(!section().queryByRole("textbox"));
  broken = false;
  fireEvent.click(button("Reload direction"));
  await section().findByText("Grow bold", { ignore: "textarea" });
  assert.ok(!section().queryByRole("alert"));
});

void test("The counter counts Unicode scalars and the limit is 2,000 of them", async () => {
  const { sent } = open();
  await beliefs();
  const count = (value: number) =>
    section().getByText((_, element) =>
      Boolean(
        element?.tagName === "SMALL" &&
        element.textContent === `${shown(value)} / ${shown(2000)} characters`,
      ),
    );
  assert.ok(count(0));
  // A surrogate pair is one scalar, and a joined emoji is several.
  write("a😀");
  assert.ok(count(2));
  write("👩‍💻");
  assert.ok(count(3));
  write("😀".repeat(2000));
  assert.ok(count(2000));
  assert.equal(button("Save override").disabled, false);
  assert.equal(box().getAttribute("aria-invalid"), "false");
  write("😀".repeat(2001));
  assert.ok(count(2001));
  assert.ok(section().getByText(tooLong));
  assert.equal(box().getAttribute("aria-invalid"), "true");
  assert.ok(button("Save override").disabled);
  write(" \n ");
  assert.ok(section().getByText("Enter more than spaces."));
  assert.ok(button("Save override").disabled);
  for (const text of ["a\0b", "a\ud83d"]) {
    write(text);
    assert.ok(section().getByText(/characters that cannot be saved/));
    assert.ok(button("Save override").disabled);
  }
  write("");
  assert.ok(button("Save override").disabled);
  write("😀".repeat(2000));
  fireEvent.click(button("Save override"));
  await section().findByText("Override saved.");
  assert.equal(sent(update)[0]?.input.statement, "😀".repeat(2000));
});

for (const { action, message } of [
  { action: "Clear", message: "Direction cleared." },
  { action: "Reset to seed", message: "Following the Seed." },
])
  void test(`${action} beside a draft that is too long says so and still shows what is wrong with the draft`, async () => {
    open(override);
    await beliefs();
    write("x".repeat(2001));
    fireEvent.click(button(action));
    const outcome = await section().findByText(
      `${message} Your text is kept as a draft.`,
    );
    const problem = section().getByText(tooLong);
    assert.equal(box().value.length, 2001);
    assert.equal(box().getAttribute("aria-invalid"), "true");
    assert.ok(button("Save override").disabled);
    // The text box is described by both.
    const described = (box().getAttribute("aria-describedby") ?? "")
      .split(" ")
      .map((name) => document.getElementById(name));
    for (const text of [outcome, problem])
      assert.ok(described.some((element) => element?.contains(text)));
    // Another text is no longer what the outcome is about.
    write("x".repeat(2002));
    assert.ok(!section().queryByText(/kept as a draft/));
    assert.ok(section().getByText(tooLong));
    write("Shorter");
    assert.ok(!section().queryByText(tooLong));
    assert.equal(box().getAttribute("aria-invalid"), "false");
  });

void test("A draft outlives a look at another tab but not another persona", async () => {
  open();
  await beliefs();
  write("My draft");
  tab("Seed");
  await beliefs();
  assert.equal(box().value, "My draft");
  tab("Mira mira");
  await screen.findByText("Profile of mira");
  tab("Beliefs");
  await waitFor(() => assert.equal(box().value, ""));
});

void test("A late read of the persona before does not show", async () => {
  const late = Promise.withResolvers<unknown>();
  open(seedDirection, ({ operation, input }) =>
    operation === show && input.personaId === "sky" ? late.promise : undefined,
  );
  await screen.findByText("Profile of sky");
  tab("Beliefs");
  await screen.findByText("No history");
  tab("Mira mira");
  await screen.findByText("Profile of mira");
  tab("Beliefs");
  await section().findByText(seedText);
  await act(async () => late.resolve(override));
  assert.ok(section().getByText(seedText));
  assert.ok(!screen.queryByText("Grow bold"));
});

for (const { name, leave } of [
  {
    name: "another tab",
    leave: async () => {
      tab("Seed");
      await screen.findByText("Profile of sky");
    },
  },
  {
    name: "another persona",
    leave: async () => {
      tab("Mira mira");
      await screen.findByText("Profile of mira");
      tab("Sky Default sky");
      await screen.findByText("Profile of sky");
    },
  },
])
  void test(`A save that ends after a look at ${name} shows its result and the history`, async () => {
    const saved = Promise.withResolvers<unknown>();
    let first = true;
    let ended = false;
    const { sent, change } = open(seedDirection, ({ operation }) => {
      if (operation === update && first) return saved.promise;
      if (operation === historyReads && ended && first)
        return {
          personaId: "sky",
          events: [
            {
              version: 8,
              createdAt: knownAt,
              kind: "direction",
              action: "set",
              revision: 1,
            },
          ],
          nextCursor: null,
        };
    });
    await beliefs();
    write("Grow bold");
    fireEvent.click(button("Save override"));
    await waitFor(() => assert.equal(sent(update).length, 1));
    await leave();
    await beliefs();
    // Read before the save ended, and locked until it does.
    await section().findByText("Seed", { selector: ".status-badge" });
    await screen.findByText("No history");
    assert.deepEqual(disabled(), [true, true, true]);
    ended = true;
    change(override);
    await act(async () => saved.resolve({ ...override, changed: true }));
    await section().findByText("Override", { selector: ".status-badge" });
    await screen.findByText("Set · Revision 1");
    assert.equal(box().value, "Grow bold");
    await waitFor(() => assert.deepEqual(disabled(), [true, false, false]));
    first = false;
    fireEvent.click(button("Clear"));
    await section().findByText(/^Direction cleared/);
    assert.equal(sent(update)[1]?.input.expectedStateVersion, 8);
  });

void test("A save that fails after a look at another tab keeps the draft over the latest state", async () => {
  const saved = Promise.withResolvers<unknown>();
  const { sent, change } = open(seedDirection, ({ operation }) =>
    operation === update ? saved.promise : undefined,
  );
  await beliefs();
  write("My draft");
  fireEvent.click(button("Save override"));
  await waitFor(() => assert.equal(sent(update).length, 1));
  tab("Seed");
  await beliefs();
  change(override);
  await act(async () => saved.resolve(failure("CONFLICT", 409)));
  await section().findByText("Grow bold");
  assert.equal(box().value, "My draft");
  await waitFor(() => assert.deepEqual(disabled(), [false, false, false]));
  assert.equal(sent(update).length, 1);
});

for (const { name, answer, message } of [
  {
    name: "saves",
    answer: { ...override, changed: true },
    message: /^Override saved/,
  },
  {
    name: "fails",
    answer: failure("CONFLICT", 409),
    message: /^The persona changed since this was loaded/,
  },
])
  void test(`A refresh during a change that ${name} keeps how it ended until the next refresh`, async () => {
    const saved = Promise.withResolvers<unknown>();
    const { sent, change } = open(seedDirection, ({ operation }) =>
      operation === update ? saved.promise : undefined,
    );
    await beliefs();
    write("Grow bold");
    fireEvent.click(button("Save override"));
    await waitFor(() => assert.equal(sent(update).length, 1));
    const lists = sent("admin.persona.inventory").length;
    tab("Refresh");
    change(override);
    await act(async () => saved.resolve(answer));
    await section().findByText(message);
    // The refresh that waited reads the list, and leaves the details as the
    // change left them.
    await waitFor(() =>
      assert.equal(sent("admin.persona.inventory").length, lists + 1),
    );
    await act(async () => new Promise((resolve) => setTimeout(resolve, 20)));
    assert.ok(section().getByText(message));
    assert.equal(box().value, "Grow bold");
    assert.equal(sent(show).length, 1);
    // The next one reads them again, which puts the message away.
    tab("Refresh");
    await waitFor(() => assert.equal(sent(show).length, 2));
    await section().findByText("Override", { selector: ".status-badge" });
    assert.ok(!section().queryByText(message));
    assert.equal(sent(update).length, 1);
  });

void test("A save that ends after another persona opened leaves that one alone and frees its changes", async () => {
  const saved = Promise.withResolvers<unknown>();
  const { sent } = open(seedDirection, ({ operation }) =>
    operation === update ? saved.promise : undefined,
  );
  await beliefs();
  write("Grow bold");
  fireEvent.click(button("Save override"));
  await waitFor(() => assert.equal(sent(update).length, 1));
  assert.ok(box().readOnly);
  tab("Mira mira");
  await screen.findByText("Profile of mira");
  tab("Beliefs");
  await section().findByText(seedText);
  await screen.findByText("No history");
  // One change at a time, whichever persona it is of.
  assert.deepEqual(disabled(), [true, true, true]);
  await act(async () => saved.resolve({ ...override, changed: true }));
  await waitFor(() => assert.deepEqual(disabled(), [true, false, true]));
  assert.ok(section().getByText(seedText));
  assert.ok(!screen.queryByText("Grow bold"));
  assert.equal(box().value, "");
});

void test("Deleting a belief reads the direction again, as its version moved", async () => {
  const learned = {
    statement: "Open late",
    beliefId: 2,
    scope: "global",
    revisable: false,
    createdAt: knownAt,
    seed: false,
    replaces: null,
    status: "active",
    support: { traces: 1, sessions: 1 },
    counter: { traces: 0, sessions: 0 },
  };
  const { sent, change } = open(override, ({ operation, input }) => {
    if (operation === "admin.persona.state")
      return { personaId: "sky", beliefs: [learned], values: [] };
    if (operation !== "admin.persona.belief.delete") return undefined;
    if (input.dryRun === false) change({ ...override, stateVersion: 9 });
    const { beliefId, statement, status, scope } = learned;
    return {
      personaId: "sky",
      beliefId,
      dryRun: input.dryRun,
      stateVersion: input.dryRun ? 8 : 9,
      personaGeneration: id(90),
      deletedBeliefs: [{ beliefId, statement, status, scope }],
      links: 0,
      replacements: 0,
      exceptions: 0,
    };
  });
  await beliefs();
  tab("Delete belief: Open late");
  const confirm = await screen.findByRole<HTMLButtonElement>("button", {
    name: "Confirm delete",
  });
  assert.deepEqual(disabled(), [true, true, true]);
  await waitFor(() => assert.equal(confirm.disabled, false));
  fireEvent.click(confirm);
  await waitFor(() => assert.equal(sent(show).length, 2));
  await waitFor(() => assert.equal(button("Clear").disabled, false));
  fireEvent.click(button("Clear"));
  await section().findByText(/^Direction cleared/);
  assert.equal(sent(update)[0]?.input.expectedStateVersion, 9);
});
