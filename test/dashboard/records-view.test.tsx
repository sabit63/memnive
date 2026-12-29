import assert from "node:assert/strict";
import test, { afterEach } from "node:test";
import React from "react";
import { formatDate } from "../../packages/dashboard/src/view-shared.js";
import { App } from "../../packages/dashboard/src/app.js";
import {
  earlier,
  id,
  scopeId,
  otherScope,
  topic,
  topicRef,
  topicItem,
  knownAt,
  excerpt,
  entityRef,
  claimRef,
  historyPage,
} from "./knowledge-fixtures.js";
import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  stub,
  waitFor,
  within,
  failure,
} from "./ui-fixture.js";
afterEach(cleanup);
void test("Records browse newest first and restores appended pages and their cursor", async () => {
  window.history.replaceState(null, "", `#/records?scope=${scopeId}`);
  const older = {
    ...topicItem,
    at: earlier,
    ref: { ...topicRef, id: id(19) },
    record: { ...topicItem.record, id: id(19) },
    excerpt: excerpt("Older topic"),
  };
  const worker = stub(({ operation, input }) => {
    if (operation !== "memory.find") return undefined;
    if (input.cursor === "second")
      return { hits: [older], knownAt, diagnostics: [], nextCursor: "third" };
    if (input.cursor === "third") return { hits: [], knownAt, diagnostics: [] };
    if ((input.targets as Record<string, boolean>).topic)
      return {
        hits: [topicItem],
        knownAt,
        diagnostics: [],
        nextCursor: "second",
      };
    return { hits: [], knownAt, diagnostics: [] };
  });
  render(<App dashboardApi={worker.api} />);
  await screen.findByRole("region", { name: "Records" });
  const finds = () =>
    worker.calls.filter(({ operation }) => operation === "memory.find");
  const defaults = {
    limit: 20,
    period: {},
    targets: { memory: true, claim: true, topic: false, entity: false },
  };
  assert.deepEqual(
    finds().map((call) => call.input),
    [defaults],
  );
  const inspector = () => within(screen.getByRole("main"));
  fireEvent.change(inspector().getByRole("searchbox"), {
    target: { value: " all stars " },
  });
  fireEvent.click(inspector().getByText("Search filters"));
  assert.equal(inspector().queryByLabelText("Observed from"), null);
  fireEvent.change(inspector().getByLabelText("Observed"), {
    target: { value: "period" },
  });
  fireEvent.change(inspector().getByLabelText("Observed from"), {
    target: { value: "2026-11-01T10:00" },
  });
  fireEvent.click(inspector().getByLabelText("Topic"));
  fireEvent.click(inspector().getByRole("button", { name: "Find records" }));
  await screen.findByText("1 loaded");
  const topics = {
    words: "all stars",
    limit: 20,
    period: { from: new Date("2026-11-01T10:00").toISOString() },
    targets: { memory: false, claim: false, topic: true, entity: false },
  };
  assert.deepEqual(finds()[1]?.input, topics);
  fireEvent.change(inspector().getByLabelText("Limit"), {
    target: { value: "5" },
  });
  fireEvent.click(screen.getByRole("button", { name: "Load more" }));
  await screen.findByText("2 loaded");
  assert.deepEqual(finds()[2]?.input, { ...topics, cursor: "second" });
  window.location.hash = `#/graph?scope=${scopeId}`;
  await waitFor(() =>
    assert.ok(!screen.queryByRole("region", { name: "Records" })),
  );
  window.location.hash = `#/records?scope=${scopeId}`;
  await screen.findByText("2 loaded");
  const results = within(screen.getByRole("region", { name: "Records" }));
  assert.deepEqual(
    results
      .getAllByRole("listitem")
      .map((row) => within(row).getByRole("button").textContent),
    [topic.title, "Older topic"],
  );
  assert.equal(finds().length, 3);
  fireEvent.click(results.getByRole("button", { name: "Load more" }));
  await waitFor(() =>
    assert.ok(!results.queryByRole("button", { name: "Load more" })),
  );
  assert.deepEqual(finds()[3]?.input, { ...topics, cursor: "third" });
  const chip = screen.getByRole("button", {
    name: "Observed from " + formatDate("2026-11-01T10:00"),
  });
  const filters = screen
    .getAllByRole<HTMLDetailsElement>("group")
    .find((group) => within(group).queryByText("Search filters"))!;
  assert.equal(filters.open, false);
  fireEvent.click(chip);
  fireEvent.click(screen.getByText("Search filters"));
  assert.equal(
    screen.getByLabelText<HTMLSelectElement>("Observed").value,
    "none",
  );
  fireEvent.click(screen.getByRole("button", { name: "Find records" }));
  await waitFor(() => assert.equal(finds().length, 5));
  assert.equal(Object.hasOwn(finds()[4]!.input, "period"), false);
  fireEvent.change(screen.getByLabelText("Observed"), {
    target: { value: "period" },
  });
  assert.equal(
    screen.getByLabelText<HTMLInputElement>("Observed from").value,
    "2026-11-01T10:00",
  );
  fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
  await waitFor(() => assert.equal(finds().length, 6));
  assert.deepEqual(finds()[5]?.input, finds()[4]?.input);
  assert.ok(finds().every((call) => call.scopeId === scopeId));
});

void test("Records explains which kinds of knowledge are empty", async () => {
  window.history.replaceState(null, "", `#/records?scope=${scopeId}`);
  const worker = stub(({ operation }) =>
    operation === "memory.find"
      ? {
          hits: [],
          knownAt,
          diagnostics: [
            { code: "KNOWLEDGE_EMPTY", values: { kinds: ["topic"] } },
          ],
        }
      : undefined,
  );
  render(<App dashboardApi={worker.api} />);
  const results = within(
    await screen.findByRole("region", { name: "Records" }),
  );
  assert.match(
    results.getByRole("listitem").textContent!,
    /no knowledge of the selected kinds.*topic/u,
  );
});

void test("A failed newest-first read reports the error and ignores the previous Scope's late page", async () => {
  window.history.replaceState(null, "", `#/records?scope=${scopeId}`);
  let release: (value: unknown) => void = () => undefined;
  const early = new Promise((resolve) => {
    release = resolve;
  });
  const worker = stub((call) =>
    call.operation === "memory.find"
      ? call.scopeId === scopeId
        ? early
        : failure("SCOPE_DENIED", 403)
      : undefined,
  );
  render(<App dashboardApi={worker.api} />);
  await screen.findByRole("option", { name: "global" });
  await waitFor(() =>
    assert.ok(worker.calls.some((call) => call.operation === "memory.find")),
  );
  fireEvent.change(screen.getByRole("combobox", { name: "Scope" }), {
    target: { value: otherScope },
  });
  assert.match(
    (await screen.findByRole("alert")).textContent ?? "",
    /selected Scope and its permissions/iu,
  );
  await act(async () =>
    release({ hits: [topicItem], knownAt, diagnostics: [] }),
  );
  assert.equal(screen.queryByText(topic.title), null);
});
void test("Records name each row's Scope while every Scope is listed, and drop it once one is chosen", async () => {
  window.history.replaceState(null, "", "#/records");
  window.localStorage.clear();
  // A Scope the list does not hold has no name to show.
  const unlisted = {
    ...topicItem,
    scopeId: id(98),
    ref: { ...topicRef, id: id(97) },
    excerpt: excerpt("Unlisted"),
  };
  const worker = stub(({ operation }) =>
    operation === "memory.find"
      ? { hits: [topicItem, unlisted], knownAt, diagnostics: [] }
      : undefined,
  );
  render(<App dashboardApi={worker.api} />);
  await screen.findByRole("option", { name: "Sample" });
  const records = () => within(screen.getByRole("region", { name: "Records" }));
  await records().findByText(/\bSample\b/u);
  records().getByText(formatDate(unlisted.at));
  fireEvent.change(screen.getByRole("combobox", { name: "Scope" }), {
    target: { value: scopeId },
  });
  await waitFor(() =>
    assert.equal(
      worker.calls.filter((call) => call.operation === "memory.find").length,
      2,
    ),
  );
  await waitFor(() => assert.equal(records().queryByText(/\bSample\b/u), null));
});
for (const kind of ["entity", "claim", "topic", "unrelated"] as const) {
  void test(`Records resolves the graph for ${kind} at the listed snapshot`, async () => {
    window.history.replaceState(null, "", `#/records?scope=${scopeId}`);
    const ref =
      kind === "entity" ? entityRef : kind === "claim" ? claimRef : topicRef;
    const record =
      ref.kind === "topic" ? topicItem.record : { kind: ref.kind, id: ref.id };
    const item = { ...topicItem, ref, record };
    const worker = stub(({ operation }) => {
      if (operation === "memory.find")
        return { hits: [item], knownAt, diagnostics: [] };
      if (operation === "memory.related")
        return {
          hits:
            kind === "unrelated"
              ? []
              : [
                  {
                    ...item,
                    ref: entityRef,
                    record: { kind: "entity", id: entityRef.id },
                  },
                ],
          knownAt,
          diagnostics: [],
        };
      if (operation === "memory.get") return { record: null };
      if (operation === "memory.sources") return { items: [], knownAt };
      if (operation === "profile.history") return historyPage();
      return undefined;
    });
    render(<App dashboardApi={worker.api} />);
    fireEvent.click(await screen.findByRole("button", { name: topic.title }));
    await screen.findByText("Record unavailable at this snapshot.");
    const related = worker.calls
      .filter((c) => c.operation === "memory.related")
      .map((c) => c.input);
    assert.deepEqual(
      related,
      kind === "entity"
        ? []
        : [
            {
              target: { kind: ref.kind, id: ref.id },
              kinds: ["entity"],
              limit: 1,
              knownAt,
            },
          ],
    );
    if (kind === "unrelated") {
      assert.equal(
        screen.queryByRole("button", { name: "Open in graph" }),
        null,
      );
    } else {
      fireEvent.click(
        await screen.findByRole("button", { name: "Open in graph" }),
      );
      await screen.findByRole("slider");
      assert.deepEqual(
        worker.calls.find((c) => c.operation === "profile.history")?.input
          .entity,
        { kind: "entity", id: entityRef.id },
      );
      if (kind !== "entity")
        assert.equal(
          new URLSearchParams(window.location.hash.split("?")[1]).get(kind),
          ref.id,
        );
    }
  });
}

void test("Records validates period boundaries and passes an exclusive end and a custom limit", async () => {
  window.history.replaceState(null, "", "#/records");
  const worker = stub(() => undefined);
  render(<App dashboardApi={worker.api} />);
  await screen.findByText("0 loaded");
  const finds = () => worker.calls.filter((c) => c.operation === "memory.find");
  assert.equal(
    screen.getByLabelText<HTMLInputElement>("Words").required,
    false,
  );
  fireEvent.click(screen.getByText("Search filters"));
  fireEvent.change(screen.getByLabelText("Observed"), {
    target: { value: "period" },
  });
  const invalidBefore =
    screen.getByLabelText<HTMLInputElement>("Observed before");
  fireEvent.change(invalidBefore, { target: { value: "275761-01-01T00:00" } });
  assert.ok(invalidBefore.form);
  fireEvent.submit(invalidBefore.form);
  assert.equal(
    (await screen.findByRole("alert")).textContent,
    "Enter a valid date and time.",
  );
  assert.equal(finds().length, 1);
  const change = (label: string, value: string) =>
    fireEvent.change(screen.getByLabelText(label), { target: { value } });
  const submit = () =>
    fireEvent.click(screen.getByRole("button", { name: "Find records" }));
  change("Observed from", "2026-11-14T12:00");
  change("Observed before", "2026-11-13T12:00");
  submit();
  await screen.findByText(/A period must start before it ends/u);
  change("Observed before", "2026-11-15T12:00");
  change("Limit", "3");
  submit();
  await waitFor(() => assert.equal(finds().length, 2));
  assert.deepEqual(finds()[1]?.input, {
    limit: 3,
    targets: { memory: true, claim: true, topic: false, entity: false },
    period: {
      from: new Date("2026-11-14T12:00").toISOString(),
      to: new Date("2026-11-15T12:00").toISOString(),
    },
  });
});

void test("Records opens folded filters that hold an invalid limit", async () => {
  window.history.replaceState(null, "", "#/records");
  const worker = stub(() => undefined);
  render(<App dashboardApi={worker.api} />);
  await screen.findByText("0 loaded");
  const filters = screen.getByText("Search filters").closest("details")!;
  fireEvent.change(screen.getByLabelText("Limit"), { target: { value: "0" } });
  assert.equal(filters.open, false);
  fireEvent.click(screen.getByRole("button", { name: "Find records" }));
  assert.equal(filters.open, true);
  assert.equal(
    worker.calls.filter((c) => c.operation === "memory.find").length,
    1,
  );
});

void test("Records opens folded filters each time their period is refused", async () => {
  window.history.replaceState(null, "", "#/records");
  const worker = stub(() => undefined);
  render(<App dashboardApi={worker.api} />);
  await screen.findByText("0 loaded");
  const filters = screen.getByText("Search filters").closest("details")!;
  const change = (label: string, value: string) =>
    fireEvent.change(screen.getByLabelText(label), { target: { value } });
  change("Observed", "period");
  change("Observed from", "2026-11-14T12:00");
  change("Observed before", "2026-11-13T12:00");
  // The same error again opens filters that were folded in between.
  for (let attempt = 0; attempt < 2; attempt++) {
    filters.open = false;
    fireEvent.click(screen.getByRole("button", { name: "Find records" }));
    await waitFor(() => assert.equal(filters.open, true));
    screen.getByText(/A period must start before it ends/u);
  }
  assert.equal(
    worker.calls.filter((c) => c.operation === "memory.find").length,
    1,
  );
});

void test("Records leaves folded filters folded when the Worker fails", async () => {
  window.history.replaceState(null, "", "#/records");
  let failed = false;
  const worker = stub(({ operation }) =>
    failed && operation === "memory.find" ? failure("DB_BUSY", 503) : undefined,
  );
  render(<App dashboardApi={worker.api} />);
  await screen.findByText("0 loaded");
  const filters = screen.getByText("Search filters").closest("details")!;
  failed = true;
  fireEvent.click(screen.getByRole("button", { name: "Find records" }));
  await screen.findByText(/read queue is full/u);
  assert.equal(filters.open, false);
});

void test("Records details fold to a strip until a record is picked, and the divider sets the list width", async () => {
  window.localStorage.clear();
  window.history.replaceState(null, "", `#/records?scope=${scopeId}`);
  const worker = stub(({ operation }) => {
    if (operation === "memory.find")
      return { hits: [topicItem], knownAt, diagnostics: [] };
    if (operation === "memory.related")
      return { hits: [], knownAt, diagnostics: [] };
    if (operation === "memory.get") return { record: null };
    if (operation === "memory.sources") return { items: [], knownAt };
    return undefined;
  });
  const view = render(<App dashboardApi={worker.api} />);
  const pick = await screen.findByRole("button", { name: topic.title });
  const divider = () =>
    screen.getByRole("separator", { name: "Resize details" });
  // The list is at the start of the row, so the right arrow widens it.
  assert.equal(divider().getAttribute("aria-valuenow"), "420");
  fireEvent.keyDown(divider(), { key: "ArrowRight" });
  assert.equal(
    view.container
      .querySelector<HTMLElement>(".records-panes")
      ?.style.getPropertyValue("--pane-size"),
    "436px",
  );
  assert.equal(window.localStorage.getItem("memnive-pane-records"), "436");
  fireEvent.doubleClick(divider());
  assert.equal(divider().getAttribute("aria-valuenow"), "420");

  fireEvent.click(pick);
  await screen.findByText("Record unavailable at this snapshot.");
  fireEvent.click(screen.getByRole("button", { name: "Hide details" }));
  assert.equal(
    view.container.querySelector<HTMLElement>(".knowledge-detail")?.dataset
      .folded,
    "true",
  );
  assert.equal(screen.queryByRole("separator"), null);
  fireEvent.click(pick);
  assert.equal(
    screen
      .getByRole("button", { name: "Hide details" })
      .getAttribute("aria-expanded"),
    "true",
  );
});
