import assert from "node:assert/strict";
import test, { afterEach } from "node:test";
import React from "react";
import { App } from "../../packages/dashboard/src/app.js";
import { formatDate } from "../../packages/dashboard/src/view-shared.js";
import {
  attributes,
  earlier,
  excerpt,
  id,
  knownAt,
  memoryRef,
  scopeId,
  otherScope,
} from "./knowledge-fixtures.js";
import {
  cleanup,
  fireEvent,
  render,
  screen,
  stub,
  within,
} from "./ui-fixture.js";

afterEach(cleanup);

const first = {
  ref: { kind: "memory", id: id(7) },
  at: earlier,
  attributes,
  excerpt: excerpt("Opening"),
};
const last = {
  ref: memoryRef,
  at: knownAt,
  attributes,
  excerpt: excerpt("Closing"),
};
const session = { scopeId, conversationId: id(8), memories: 3, first, last };
const middle = {
  ref: { kind: "memory", id: id(9) },
  attributes: { ...attributes, occurredAt: earlier },
  text: "*Middle…*",
  truncated: true,
};
const latest = {
  ref: last.ref,
  attributes: { ...attributes, speaker: undefined },
  text: "Latest",
  truncated: false,
};
const context = {
  scopeId,
  conversationId: session.conversationId,
  items: [middle, latest],
  anchor: 1,
  moreBefore: true,
  moreAfter: false,
};

function open(respond: Parameters<typeof stub>[0]) {
  window.history.replaceState(null, "", "#/sessions");
  window.localStorage.clear();
  const worker = stub(respond);
  render(<App dashboardApi={worker.api} />);
  return (operation: string) =>
    worker.calls.filter((call) => call.operation === operation);
}

void test("Sessions appends older conversations at the original snapshot and shows Scope names only across Scopes", async () => {
  const older = {
    ...session,
    scopeId: otherScope,
    memories: 1,
    first: { ...first, excerpt: excerpt("Other opening") },
    last: first,
  };
  const calls = open(({ operation, input, scopeId: scope }) => {
    if (operation !== "memory.conversations") return;
    if (input.cursor) return { knownAt, items: [older, session] };
    return {
      knownAt,
      items: [session],
      nextCursor: scope ? undefined : "next",
    };
  });
  const list = () => within(screen.getByRole("region", { name: "Sessions" }));
  await screen.findByText(formatDate(knownAt) + " · 3 Memories · Sample");
  fireEvent.click(list().getByRole("button", { name: "Load more" }));
  await screen.findByText(formatDate(earlier) + " · 1 Memory · global");
  assert.deepEqual(
    calls("memory.conversations").map((call) => [call.scopeId, call.input]),
    [
      [undefined, { limit: 50 }],
      [undefined, { limit: 50, knownAt, cursor: "next" }],
    ],
  );
  assert.deepEqual(
    list()
      .getAllByRole("button")
      .map((button) => button.textContent),
    ["Opening", "Other opening"],
  );
  fireEvent.change(screen.getByRole("combobox", { name: "Scope" }), {
    target: { value: scopeId },
  });
  await screen.findByText(formatDate(knownAt) + " · 3 Memories");
  assert.equal(list().queryByText("Other opening"), null);
  assert.equal(calls("memory.conversations").at(-1)?.scopeId, scopeId);
});

void test("Sessions opens at last.ref, expands a paged body and prepends older Memories without repeating the anchor", async () => {
  const oldest = {
    ref: first.ref,
    attributes,
    text: "Oldest",
    truncated: false,
  };
  const calls = open(({ operation, input }) => {
    if (operation === "memory.conversations")
      return { knownAt, items: [session] };
    if (operation === "memory.context")
      return {
        knownAt,
        context:
          (input.target as typeof memoryRef).id === memoryRef.id
            ? context
            : { ...context, items: [oldest, middle], moreBefore: false },
      };
    if (operation === "memory.get")
      return {
        knownAt,
        scopeId,
        ref: middle.ref,
        record: {
          kind: "memory",
          attributes,
          body: input.cursor ? "body**" : "**Middle ",
          nextCursor: input.cursor ? undefined : "rest",
        },
      };
  });
  fireEvent.click(await screen.findByRole("button", { name: "Opening" }));
  const pane = screen
    .getByRole("main")
    .querySelector(".session-entries") as HTMLElement;
  Object.defineProperties(pane, {
    scrollHeight: { get: () => pane.querySelectorAll("p").length * 100 },
    clientHeight: { value: 100 },
  });
  await screen.findByText("Latest");
  assert.equal(pane.scrollTop, 100);
  const entries = () =>
    screen.getAllByRole("paragraph").map((p) => p.textContent);
  assert.deepEqual(entries(), ["Middle…", "Latest"]);
  screen.getByText("Middle…", { selector: "em" });
  screen.getByText("User");
  screen.getByText(formatDate(earlier));
  fireEvent.click(screen.getByRole("button", { name: "Load more text" }));
  await screen.findByText("Middle body", { selector: "strong" });
  assert.deepEqual(
    calls("memory.get").map((call) => [call.scopeId, call.input]),
    [
      [scopeId, { target: middle.ref, knownAt }],
      [scopeId, { target: middle.ref, knownAt, cursor: "rest" }],
    ],
  );
  pane.scrollTop = 20;
  fireEvent.click(
    screen.getByRole("button", { name: "Load earlier memories" }),
  );
  await screen.findByText("Oldest");
  assert.equal(pane.scrollTop, 120);
  assert.deepEqual(entries(), ["Oldest", "Middle body", "Latest"]);
  assert.deepEqual(
    calls("memory.context").map((call) => [call.scopeId, call.input]),
    [last.ref, middle.ref].map((target) => [
      scopeId,
      { target, knownAt, before: 50, after: 0 },
    ]),
  );
  assert.equal(
    screen.queryByRole("button", { name: "Load earlier memories" }),
    null,
  );
});

void test("Sessions clears previously visible text if the earlier anchor disappears", async () => {
  let reads = 0;
  open(({ operation }) => {
    if (operation === "memory.conversations")
      return { knownAt, items: [session] };
    if (operation === "memory.context")
      return { knownAt, context: reads++ === 0 ? context : null };
  });
  fireEvent.click(await screen.findByRole("button", { name: "Opening" }));
  await screen.findByText("Latest");
  fireEvent.click(
    screen.getByRole("button", { name: "Load earlier memories" }),
  );
  await screen.findByText("Unavailable");
  assert.equal(screen.queryByText("Latest"), null);
  assert.equal(screen.queryByText("Middle…"), null);
});

void test("Sessions reports a failed earlier read outside the scrolling Memories", async () => {
  let reads = 0;
  open(({ operation }) => {
    if (operation === "memory.conversations")
      return { knownAt, items: [session] };
    if (operation !== "memory.context") return;
    if (reads++ > 0) throw new Error("Worker stopped");
    return { knownAt, context };
  });
  fireEvent.click(await screen.findByRole("button", { name: "Opening" }));
  const pane = (await screen.findByText("Latest")).closest(".session-entries");
  fireEvent.click(
    screen.getByRole("button", { name: "Load earlier memories" }),
  );
  const alert = await screen.findByRole("alert");
  assert.equal(pane?.contains(alert), false);
  screen.getByText("Latest");
});
