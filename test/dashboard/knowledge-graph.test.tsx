import assert from "node:assert/strict";
import test, { afterEach } from "node:test";
import React from "react";
import { KnowledgeNodeDetails } from "../../packages/dashboard/src/knowledge-node-details.js";
import { clip, formatDate } from "../../packages/dashboard/src/view-shared.js";
import {
  attributes,
  claim,
  claimId,
  claimRef,
  entity,
  entityId,
  entityRef,
  excerpt,
  id,
  knownAt,
  memoryId,
  memoryRef,
  scopeId,
  topic,
  topicRef,
} from "./knowledge-fixtures.js";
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
} from "./ui-fixture.js";

afterEach(cleanup);
void test("Memory details append body pages at the Worker's fixed timestamp", async () => {
  const worker = stub(({ input }) => ({
    scopeId,
    knownAt,
    ref: memoryRef,
    record: input.cursor
      ? {
          kind: "memory",
          attributes: {
            ...attributes,
            occurredAt: knownAt,
            sourceTag: "terminal",
          },
          body: " original**",
        }
      : {
          kind: "memory",
          attributes,
          body: "**First",
          nextCursor: "text-next",
        },
  }));
  render(
    <KnowledgeNodeDetails
      api={worker.api}
      target={{ ref: memoryRef }}
      scopeId={scopeId}
    />,
  );
  await screen.findByText("**First");
  fireEvent.click(screen.getByRole("button", { name: "Load more text" }));
  await screen.findByText("First original", { selector: "strong" });
  assert.deepEqual(worker.calls.at(-1)?.input, {
    target: { ref: memoryRef },
    knownAt,
    cursor: "text-next",
  });
  assert.equal(screen.queryByRole("button", { name: "Load more text" }), null);
  screen.getByText("terminal");
});

void test("Another record or leaving ends a pending Memory text page", async (t) => {
  const worker = stub(({ input }) =>
    input.cursor
      ? new Promise(() => {})
      : {
          scopeId,
          knownAt,
          ref: memoryRef,
          record: {
            kind: "memory",
            attributes,
            body: "First",
            nextCursor: "next",
          },
        },
  );
  const read = t.mock.method(worker.api, "read");
  const details = (target: string) => (
    <KnowledgeNodeDetails
      api={worker.api}
      target={{ kind: "memory", id: target }}
      scopeId={scopeId}
    />
  );
  const more = async () => {
    const button = await screen.findByRole<HTMLButtonElement>("button", {
      name: "Load more text",
    });
    assert.equal(button.disabled, false);
    fireEvent.click(button);
    const signal = read.mock.calls.at(-1)?.arguments[3];
    assert.equal(signal?.aborted, false);
    return signal;
  };
  const view = render(details(memoryId));
  const first = await more();
  view.rerender(details(id(30)));
  assert.equal(first?.aborted, true);
  // The next record starts clean: no error, and its own text can go on.
  const second = await more();
  assert.equal(screen.queryByRole("alert"), null);
  view.unmount();
  assert.equal(second?.aborted, true);
});

void test("Topic details and a source error are independent", async () => {
  const worker = stub(({ operation }) =>
    operation === "memory.sources"
      ? failure("SCOPE_DENIED", 403)
      : { scopeId, knownAt, ref: topicRef, record: topic },
  );
  render(
    <KnowledgeNodeDetails
      api={worker.api}
      target={{ ref: topicRef }}
      scopeId={scopeId}
      showSources
    />,
  );
  await screen.findByRole("heading", { name: topic.title });
  await screen.findByText(/selected Scope and its permissions/u);
});

void test("Claim validity bounds and an empty source result are explained", async () => {
  const worker = stub(({ operation }) =>
    operation === "memory.sources"
      ? { items: [], knownAt }
      : {
          scopeId,
          knownAt,
          ref: claimRef,
          record: {
            ...claim,
            validFrom: { kind: "absolute", value: "2026-11-12", basis: 0 },
            validTo: { kind: "relative", offsetDays: 2, basis: 0 },
          },
        },
  );
  render(
    <KnowledgeNodeDetails
      api={worker.api}
      target={{ ref: claimRef }}
      scopeId={scopeId}
      showSources
    />,
  );
  await screen.findByText("No supporting originals were returned.");
  await screen.findByText("2026-11-12 → 2 days from evidence");
  const evidence = screen.getByLabelText<HTMLDetailsElement>("Source evidence");
  assert.equal(evidence.open, false);
  within(evidence).getByText(/\(0\)/u);
});

void test("Topic Claims and individual Claims show their supporting originals", async () => {
  const observed = "2026-11-12T03:00:00Z";
  const source = (claim: string, total = 7) => ({
    scopeId,
    claimId: claim,
    inputId: memoryId,
    startChar: 0,
    endChar: 7,
    attributes: { ...attributes, occurredAt: observed },
    text: "Antares",
    total,
  });
  const captionDate = formatDate(observed);
  const worker = stub(({ operation, input }) => {
    const target = input.target as { ref?: { kind: string }; kind?: string };
    const kind = target.ref?.kind ?? target.kind;
    if (operation === "memory.sources")
      return {
        knownAt,
        items:
          kind === "topic"
            ? [source(claimId), source(memoryId)]
            : [source(claimId, 20)],
      };
    return kind === "topic"
      ? { record: topic, scopeId, knownAt, ref: topicRef }
      : { record: claim, scopeId, knownAt, ref: claimRef };
  });
  const view = render(
    <KnowledgeNodeDetails
      api={worker.api}
      target={{ ref: topicRef }}
      scopeId={scopeId}
      showSources
    />,
  );
  await screen.findByRole("heading", { name: topic.title });
  const list = screen.getByRole<HTMLDetailsElement>("group", {
    name: "Claims in this Topic",
  });
  assert.equal(list.open, false);
  fireEvent.click(within(list).getByText("Claims (1)"));
  assert.equal(list.open, true);
  within(list).getByText("Antares was observed");
  const fold = within(list).getByRole<HTMLDetailsElement>("group");
  assert.equal(fold.open, false);
  fireEvent.click(await within(fold).findByText("Source (1)"));
  assert.equal(fold.open, true);
  const originals = within(fold);
  await originals.findByText(captionDate, { exact: false });
  originals.getByText("user");
  // The whole Memory is the evidence: no range.
  assert.equal(originals.queryByText(/0–7/u), null);
  assert.equal(originals.getAllByText("Antares").length, 1);
  within(screen.getByLabelText("Source evidence")).getByText(/\(1\)/u);

  view.rerender(
    <KnowledgeNodeDetails
      api={worker.api}
      target={{ ref: claimRef }}
      scopeId={scopeId}
      showSources
    />,
  );
  await screen.findByRole("heading", { name: claim.text });
  const evidence = await screen.findByLabelText("Source evidence");
  within(evidence).getByText(captionDate, { exact: false });
  within(evidence).getByText("user");
  // A part of a longer Memory shows its range, without a unit.
  within(evidence).getByText(/· 0–7$/u);
});

void test("Details and originals name the device only of what another device saved", async () => {
  const environment = { name: "Laptop", os: "Linux" };
  const memory = { kind: "memory", attributes, body: "Antares" } as const;
  const cases = [
    [
      memoryRef,
      memory,
      { ...memory, attributes: { ...attributes, environment } },
    ],
    ...(
      [
        [claimRef, claim],
        [topicRef, topic],
        [entityRef, entity],
      ] as const
    ).map(
      ([ref, record]) => [ref, record, { ...record, environment }] as const,
    ),
  ] as const;
  for (const [ref, own, other] of cases)
    for (const record of [own, other]) {
      const worker = stub(() => ({ scopeId, knownAt, ref, record }));
      render(
        <KnowledgeNodeDetails
          api={worker.api}
          target={{ ref }}
          scopeId={scopeId}
        />,
      );
      await screen.findByText(formatDate(knownAt));
      assert.equal(
        screen.queryAllByText("Laptop").length,
        record === other ? 1 : 0,
        ref.kind,
      );
      cleanup();
    }

  // The Claim is this device's; one of its originals came from the laptop.
  const source = (
    text: string,
    inputId: string,
    from?: typeof environment,
  ) => ({
    scopeId,
    claimId,
    inputId,
    startChar: 0,
    endChar: text.length,
    attributes: { ...attributes, inputId, ...(from && { environment: from }) },
    text,
    total: text.length,
  });
  const worker = stub(({ operation }) =>
    operation === "memory.sources"
      ? {
          knownAt,
          items: [
            source("Here", memoryId),
            source("There", id(7), environment),
          ],
        }
      : { scopeId, knownAt, ref: claimRef, record: claim },
  );
  render(
    <KnowledgeNodeDetails
      api={worker.api}
      target={{ ref: claimRef }}
      scopeId={scopeId}
      showSources
    />,
  );
  const original = async (text: string) =>
    within((await screen.findByText(text)).closest("figure")!);
  (await original("There")).getByText(/Laptop/u);
  assert.ok(!(await original("Here")).queryByText(/Laptop/u));
});

void test("An Entity's details carry its own name and read its Claims when opened", async () => {
  const other = id(40);
  const named = {
    ...entity,
    claims: [
      ...entity.claims,
      { claimId: other, isTarget: false },
      // Deleted after the Entity was read.
      { claimId: id(43), isTarget: false },
    ],
    profile: { name: "Night sky", members: [entityId, id(41), id(42)] },
  };
  const texts = [
    { claimId, text: "Antares was observed" },
    { claimId: other, text: "Vega was not" },
  ];
  let failing = true;
  const worker = stub(({ operation, input }) => {
    if (operation === "memory.related") {
      if (failing) return failure("SCOPE_DENIED", 403);
      const { claimId, text } = texts[input.cursor ? 1 : 0]!;
      return {
        hits: [
          {
            scopeId,
            at: knownAt,
            ref: { kind: "claim", id: claimId, knownAt },
            record: { kind: "claim", id: claimId },
            excerpt: excerpt(text),
          },
        ],
        knownAt,
        ...(!input.cursor && { nextCursor: "next" }),
        diagnostics: [],
      };
    }
    if (operation === "memory.sources")
      return {
        knownAt,
        items: [
          {
            scopeId,
            claimId: other,
            inputId: memoryId,
            startChar: 0,
            endChar: 4,
            attributes,
            text: "Vega",
            total: 4,
          },
        ],
      };
    return { record: named, scopeId, knownAt, ref: entityRef };
  });
  render(
    <KnowledgeNodeDetails
      api={worker.api}
      target={{ ref: entityRef }}
      scopeId={scopeId}
    />,
  );
  await screen.findByRole("heading", { name: entity.name });
  screen.getByText(/Night sky \(3\)/u);
  const reads = (operation: string) =>
    worker.calls
      .filter((c) => c.operation === operation)
      .map((c) => ({ scopeId: c.scopeId, ...c.input }));
  assert.equal(reads("memory.related").length, 0);

  // A failed read is tried again when the list is opened again.
  const summary = screen.getByText("Claims (3)");
  fireEvent.click(summary);
  await screen.findByRole("alert");
  failing = false;
  fireEvent.click(summary);
  await waitFor(() => assert.ok(!screen.queryByRole("alert")));
  fireEvent.click(summary);
  // Every page is read, at the time the Entity was read.
  await screen.findByText("Antares was observed");
  screen.getByText("Vega was not");
  within(summary).getByText("Claims (2)");
  const request = {
    scopeId,
    target: { kind: "entity", id: entityId },
    kinds: ["claim"],
    limit: 100,
    knownAt,
  };

  // The originals of a Claim are read when they are opened.
  assert.equal(reads("memory.sources").length, 0);
  const source = within(
    screen.getByText("Vega was not").closest("li")!,
  ).getByText("Source");
  fireEvent.click(source);
  await screen.findByText("Vega");
  within(source.closest("details")!).getByText("Source (1)");

  // What was read stays when the lists are folded and opened again.
  for (const item of [source, summary]) {
    const { open } = item.closest("details")!;
    for (const next of [!open, open]) {
      fireEvent.click(item);
      await act(() => new Promise((resolve) => setTimeout(resolve)));
      assert.equal(item.closest("details")!.open, next);
    }
  }
  assert.deepEqual(reads("memory.related").slice(1), [
    request,
    { ...request, cursor: "next" },
  ]);
  assert.deepEqual(reads("memory.sources"), [
    { scopeId, target: { kind: "claim", id: other }, knownAt },
  ]);
});

void test("A long row text is cut at a character count without splitting a character", () => {
  assert.equal(clip("short"), "short");
  assert.equal(clip("a".repeat(200)), "a".repeat(200));
  assert.equal(clip("a".repeat(201)), "a".repeat(200) + "…");
  assert.equal(clip("😀😀😀", 2), "😀😀…");
});
