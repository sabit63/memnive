import assert from "node:assert/strict";
import test, { afterEach } from "node:test";
import React from "react";
import type { MemorySearchItem } from "@memnive/contracts";
import { formatDate } from "../../packages/dashboard/src/view-shared.js";
import { App } from "../../packages/dashboard/src/app.js";
import { GraphView } from "../../packages/dashboard/src/graph-view.js";
import { ScopeNamesProvider } from "../../packages/dashboard/src/scope-names.js";
import {
  foldedHitCount,
  hitCenter,
  latestRecordStop,
  profileRanks,
  recordPeriods,
  stops,
} from "../../packages/dashboard/src/profile-graph.js";
import {
  attributes,
  claim,
  claimId,
  claimRef,
  earlier,
  entity,
  entityId,
  entityRef,
  excerpt,
  historyPage,
  id,
  knownAt,
  listPage,
  memoryRef,
  otherScope,
  scopeId,
  searchPage,
  topic,
  topicItem,
  topicRef,
} from "./knowledge-fixtures.js";
import {
  failure,
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  stub,
  waitFor,
  within,
  type Call,
} from "./ui-fixture.js";
import type { SavedProfileSearch } from "../../packages/dashboard/src/profile-search.js";
afterEach(cleanup);

const button = (name: string | RegExp) => screen.getByRole("button", { name });
function change(label: string, value: string) {
  fireEvent.change(screen.getByLabelText(label), { target: { value } });
}

const hitClaim: MemorySearchItem = {
  scopeId,
  at: knownAt,
  ref: claimRef,
  lexical: 0.92,
  similarity: 0.85,
  unverified: true,
  record: {
    kind: "claim",
    claim: historyPage().profile.claims[0]!.claim,
    entities: [{ id: entityId, name: entity.name }],
    topics: [],
  },
};
const hitEntity: MemorySearchItem = {
  ...hitClaim,
  ref: entityRef,
  record: {
    kind: "entity",
    entity: { id: entityId, name: entity.name },
    knownFrom: earlier,
    profile: { name: "Star catalog", members: [entityId] },
    description: "A red star",
  },
};
const hitTopic: MemorySearchItem = {
  ...hitClaim,
  ref: topicRef,
  record: { kind: "topic", ...historyPage().profile.topics[0]!.topic },
};
const hitMemory: MemorySearchItem = {
  scopeId,
  at: knownAt,
  ref: memoryRef,
  lexical: 0.1,
  unverified: false,
  record: { kind: "memory", attributes, excerpt: excerpt("Field notes") },
};
const related = {
  ...topicItem,
  ref: entityRef,
  record: { kind: "entity", id: entityId },
};
const scopeNames = (id: string) => (id === scopeId ? "Sample" : "Other");
function graph(
  hits: MemorySearchItem[],
  respond?: (call: Call) => unknown,
  selected?: string,
) {
  const worker = stub((call) => {
    const answer = respond?.(call);
    if (answer !== undefined) return answer;
    switch (call.operation) {
      case "profile.history":
        return historyPage();
      case "profile.list":
        return listPage();
      case "memory.search":
        return {
          ...searchPage(hits),
          candidates: 12,
          searchRoute: { lexical: true, semantic: "unavailable" },
          diagnostics: [{ code: "SEMANTIC_UNAVAILABLE", values: {} }],
        };
      case "memory.sources":
        return {
          items: [
            {
              ...claim.evidence[0],
              scopeId,
              claimId,
              attributes,
              text: "Original excerpt from Worker",
              total: 28,
            },
          ],
          knownAt,
        };
      case "memory.get":
        return { record: null };
      default:
        return undefined;
    }
  });
  render(
    <ScopeNamesProvider value={scopeNames}>
      <GraphView api={worker.api} scopeId={selected} refresh={0} />
    </ScopeNamesProvider>,
  );
  return worker;
}
function query(value: string) {
  fireEvent.change(screen.getByRole("searchbox", { name: "Query" }), {
    target: { value },
  });
}
async function search() {
  query("Antares");
  fireEvent.click(button("Search"));
  return within(await screen.findByRole("region", { name: "Search hits" }));
}

void test("A late Memory text page leaves the newly selected Graph record alone", async () => {
  let finish: ((response: Response) => void) | undefined;
  graph([hitMemory, hitClaim], ({ operation, input }) => {
    if (operation !== "memory.get") return;
    if (input.cursor)
      return new Promise<Response>((resolve) => {
        finish = resolve;
      });
    if ((input.target as { kind?: string }).kind === "memory")
      return {
        scopeId,
        knownAt,
        ref: memoryRef,
        record: {
          kind: "memory",
          attributes,
          body: "First page",
          nextCursor: "next",
        },
      };
    return { scopeId, knownAt, ref: claimRef, record: claim };
  });
  const hits = await search();
  fireEvent.click(hits.getByRole("button", { name: /Field notes/u }));
  fireEvent.click(
    await screen.findByRole("button", { name: "Load more text" }),
  );
  await waitFor(() => assert.ok(finish));
  fireEvent.click(button("Next result"));
  await screen.findByRole("heading", { name: claim.text });
  await act(async () =>
    finish?.(failure("INVALID_ARGUMENT", 400, undefined, "CURSOR_EXPIRED")),
  );
  assert.equal(screen.queryByRole("alert"), null);
});

void test("Profile hit calculations use scope, record kind and loaded intervals; folded conversations count each hidden Claim and Topic once", () => {
  const p = historyPage().profile;
  const hits = [
    hitMemory,
    hitTopic,
    hitClaim,
    hitEntity,
    { ...hitEntity, scopeId: otherScope },
  ];
  const ranks = profileRanks(p, hits);
  assert.deepEqual(
    [...ranks],
    [
      [topicRef.id, 2],
      [claimId, 3],
      [entityId, 4],
    ],
  );
  assert.equal(recordPeriods(p, { kind: "memory", id: entityId }), undefined);
  assert.equal(
    latestRecordStop([{ knownFrom: earlier, knownTo: knownAt }], stops(p)),
    earlier,
  );
  assert.equal(
    foldedHitCount(
      [...entity.claims, ...entity.claims],
      p.topics,
      knownAt,
      ranks,
    ),
    2,
  );
  assert.deepEqual(
    hits.slice(0, 4).map((h) => hitCenter(h.record)),
    [undefined, undefined, entityId, entityId],
  );
});
void test("With every Scope listed the profile list opens Scope by Scope; one chosen Scope lists its profiles alone", async () => {
  const [mine] = listPage().items;
  const far = {
    ...mine!,
    scopeId: otherScope,
    name: undefined,
    entityName: "Vega",
    entities: 4,
  };
  const worker = graph([], (call) =>
    call.operation === "profile.list"
      ? listPage({ items: [mine!, far] })
      : undefined,
  );
  await screen.findByRole("slider");
  const toggle = button("Choose profile: Star catalog (1) / Sample");
  // The tooltip has the whole Scope, which the button may cut.
  assert.equal(within(toggle).getByText("Sample").title, "Sample");
  fireEvent.click(toggle);
  const scopeGroup = (scope: string) =>
    screen
      .getAllByRole<HTMLDetailsElement>("group")
      .find((group) => within(group).queryByText(scope))!;
  for (const [scope, open, profile] of [
    ["Sample", true, "Star catalog (1)"],
    ["Other", false, "Vega (4)"],
  ] as const) {
    const group = scopeGroup(scope);
    assert.equal(group.open, open);
    const tag = within(group).getByText(
      (_, element) =>
        element?.tagName === "BUTTON" && element.textContent === profile,
    );
    // The tooltip has the whole name, which the tag may cut.
    assert.equal(tag.title, profile.replace(/ \(\d+\)$/u, ""));
    // The tag of the shown profile is marked.
    assert.equal(tag.getAttribute("aria-current"), open ? "true" : null);
  }
  // Words that narrow the list open every Scope that still has a profile.
  fireEvent.change(screen.getByRole("searchbox", { name: "Filter profiles" }), {
    target: { value: "vega" },
  });
  await waitFor(() =>
    assert.ok(worker.calls.some((call) => call.input.words === "vega")),
  );
  await waitFor(() => {
    for (const scope of ["Sample", "Other"]) assert.ok(scopeGroup(scope).open);
  });
  cleanup();
  graph([], undefined, scopeId);
  await screen.findByRole("slider");
  fireEvent.click(button("Choose profile: Star catalog (1)"));
  assert.equal(
    within(screen.getByRole("list", { name: "Profiles" })).getByRole("button")
      .textContent,
    "Star catalog (1)",
  );
});
void test("The shown profile stays marked when the list gives another of its Entities", async () => {
  const [row] = historyPage().profile.entities;
  const second = id(8);
  graph([], (call) => {
    if (call.operation === "profile.history")
      return historyPage({
        entities: [
          row!,
          { ...row!, entity: { ...row!.entity, id: second, name: "Altair" } },
        ],
      });
    if (call.operation === "profile.list") {
      const [item] = listPage().items;
      return listPage({
        items: [{ ...item!, ref: { ...item!.ref, id: second } }],
      });
    }
    return undefined;
  });
  await screen.findByRole("slider");
  fireEvent.click(button(/^Choose profile: /u));
  const tag = await within(
    await screen.findByRole("list", { name: "Profiles in Sample" }),
  ).findByRole("button");
  assert.equal(tag.getAttribute("aria-current"), "true");
});
void test("Graph overlays returned ranks and metadata without opening conversations; selecting a ranked record opens and scrolls to it", async () => {
  const worker = graph([hitMemory, hitClaim, hitEntity, hitTopic]);
  fireEvent.click(await screen.findByRole("button", { name: "Fold Antares" }));
  assert.equal(
    worker.calls.some((c) => c.operation === "memory.search"),
    false,
  );
  const hits = await search();
  const claimHit = hits.getByRole("button", { name: /Antares was observed/u });
  for (const value of [
    "Claim",
    "Sample",
    "Antares",
    "Lexical 0.92",
    "Similarity 0.85",
    "Unverified",
  ])
    assert.ok(claimHit.textContent?.includes(value));
  const memoryHit = hits.getByRole("button", { name: /Field notes/u });
  for (const value of ["Memory", "Sample", "Lexical 0.10"])
    assert.ok(memoryHit.textContent?.includes(value));
  const entityHit = hits.getByRole("button", { name: /A red star/u });
  for (const value of ["Entity", "Sample", "Star catalog"])
    assert.ok(entityHit.textContent?.includes(value));
  const topicHit = hits.getByRole("button", {
    name: (name) => name.includes(topic.title),
  });
  assert.deepEqual(hits.getAllByRole("button"), [
    memoryHit,
    claimHit,
    entityHit,
    topicHit,
  ]);
  assert.ok(screen.getByText("4 / 12"));
  assert.ok(screen.getByTitle("In this profile").textContent === "3");
  assert.ok(screen.getByText(/Semantic retrieval is unavailable/u));
  assert.ok(screen.getByText("#3"));
  assert.match(button("Show Claims for Antares").textContent!, /2 hits/u);
  const scrolled: Element[] = [];
  const old = Object.getOwnPropertyDescriptor(
    HTMLElement.prototype,
    "scrollIntoView",
  );
  HTMLElement.prototype.scrollIntoView = function () {
    scrolled.push(this);
  };
  try {
    fireEvent.click(claimHit);
    await screen.findByText("Original excerpt from Worker");
    assert.equal(screen.queryByRole("region", { name: "Search hits" }), null);
    screen.getByText("2 / 4");
    assert.equal(
      button("claim " + claim.text).getAttribute("aria-pressed"),
      "true",
    );
    screen.getByText("#2");
    assert.ok(scrolled.at(-1)?.contains(button("claim " + claim.text)));
    fireEvent.click(button("Previous result"));
    await screen.findByText("This record belongs to no profile.");
    assert.equal(
      button("claim " + claim.text).getAttribute("aria-pressed"),
      "true",
    );
    screen.getByText("1 / 4");
    assert.ok((button("Previous result") as HTMLButtonElement).disabled);
    fireEvent.click(button("Next result"));
    await screen.findByText("Original excerpt from Worker");
    fireEvent.click(button("Back to results"));
    const restored = within(
      screen.getByRole("region", { name: "Search hits" }),
    );
    assert.equal(
      screen.queryByRole("complementary", { name: "Graph inspector" }),
      null,
    );
    fireEvent.click(
      restored.getByRole("button", {
        name: (name) => name.includes(topic.title),
      }),
    );
    screen.getByText("4 / 4");
    assert.ok((button("Next result") as HTMLButtonElement).disabled);
    assert.equal(
      worker.calls.filter((c) => c.operation === "profile.history").length,
      1,
    );
  } finally {
    if (old)
      Object.defineProperty(HTMLElement.prototype, "scrollIntoView", old);
    else Reflect.deleteProperty(HTMLElement.prototype, "scrollIntoView");
  }
  query("   ");
  assert.ok(!screen.queryByLabelText("Search hits"));
});
for (const kind of ["claim", "entity", "topic"] as const) {
  void test(`An external ${kind} hit centers history on its Entity and selects the record`, async () => {
    const hit =
      kind === "entity" ? hitEntity : kind === "topic" ? hitTopic : hitClaim;
    const worker = graph([hit], (c) => {
      if (c.operation === "profile.history" && !c.input.entity)
        return { knownAt, profile: null };
      if (c.operation === "memory.related")
        return { hits: [related], knownAt, diagnostics: [] };
    });
    const results = await search();
    fireEvent.click(results.getByRole("button"));
    await waitFor(() =>
      assert.equal(
        screen
          .getByRole("button", { name: new RegExp("^" + kind + " ") })
          .getAttribute("aria-pressed"),
        "true",
      ),
    );
    assert.deepEqual(worker.calls.find((c) => c.input.entity)?.input, {
      entity: { kind: "entity", id: entityId },
      scopes: [scopeId],
      limit: 20,
    });
    assert.deepEqual(
      worker.calls
        .filter((c) => c.operation === "memory.related")
        .map((c) => c.input),
      kind === "topic"
        ? [
            {
              target: { kind, id: topic.id },
              kinds: ["entity"],
              limit: 1,
              knownAt,
            },
          ]
        : [],
    );
  });
}
for (const found of [true, false]) {
  void test(`Selecting a missing Claim reads older pages ${found ? "until found and moves to its newest visible stop" : "up to five times"}`, async () => {
    let pages = 0;
    const p = historyPage().profile;
    const worker = graph([hitClaim], (c) => {
      if (c.operation !== "profile.history") return;
      if (c.input.cursor) pages++;
      return historyPage({
        claims:
          found && pages === 2
            ? p.claims.map((row) => ({
                ...row,
                present: [{ knownFrom: earlier, knownTo: knownAt }],
              }))
            : [],
        entities: p.entities.map((row) => ({
          ...row,
          present: [{ knownFrom: earlier }],
        })),
        nextCursor: "page-" + (pages + 1),
      });
    });
    fireEvent.click((await search()).getByRole("button"));
    if (found) {
      await screen.findByRole("button", { name: "claim " + claim.text });
      assert.equal(
        screen.getByRole("slider").getAttribute("aria-valuetext"),
        earlier,
      );
      assert.equal(pages, 2);
    } else {
      await screen.findByText(
        "This record is not in the loaded profile history.",
      );
      assert.equal(pages, 5);
    }
    assert.equal(
      worker.calls.some((c) => c.input.entity),
      false,
    );
  });
}
void test("Search reads the latest records; the slider never re-runs the search", async () => {
  const worker = graph([hitEntity]);
  await screen.findByRole("slider");
  await search();
  const calls = () =>
    worker.calls.filter((c) => c.operation === "memory.search");
  const latest = (index: number) => {
    for (const key of ["knownAt", "knownSince"])
      assert.equal(Object.hasOwn(calls()[index]!.input, key), false);
  };
  latest(0);
  const used = within(
    screen.getByLabelText("Search hits"),
  ).getByRole<HTMLTimeElement>("time");
  assert.equal(used.dateTime, knownAt);
  fireEvent.click(button("Previous change"));
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 400));
  });
  assert.equal(calls().length, 1);
  fireEvent.click(button("Search"));
  await waitFor(() => assert.equal(calls().length, 2));
  latest(1);
});
void test("With one Scope selected, lists omit the Scope name and the details still name it", async () => {
  graph(
    [hitClaim],
    (c) =>
      c.operation === "memory.get"
        ? { record: claim, scopeId, knownAt, ref: claimRef }
        : undefined,
    scopeId,
  );
  await screen.findByRole("slider");
  const hit = (await search()).getByRole("button", {
    name: /Antares was observed/u,
  });
  assert.doesNotMatch(hit.textContent!, /Sample/u);
  assert.equal(
    button(/^Choose profile: /u).textContent!.includes("Sample"),
    false,
  );
  fireEvent.click(hit);
  const details = within(
    await screen.findByRole("region", { name: "Selected record" }),
  );
  await details.findByRole("heading", { name: claim.text });
  details.getByText("Sample");
});
void test("Search this subject sets a removable appliesTo condition before the first search", async () => {
  const worker = graph([hitEntity]);
  fireEvent.click(
    await screen.findByRole("button", { name: "entity Antares" }),
  );
  fireEvent.click(button("Search this subject"));
  assert.ok(button(/Clear Entity condition · Antares/u));
  assert.equal(
    worker.calls.some((c) => c.operation === "memory.search"),
    false,
  );
  await search();
  const inputs = () =>
    worker.calls
      .filter((c) => c.operation === "memory.search")
      .map((c) => c.input.conditions as Record<string, unknown>);
  assert.equal(inputs()[0]?.appliesTo, entityId);
  fireEvent.click(button(/Clear Entity condition/u));
  fireEvent.click(button("Search"));
  await waitFor(() => assert.equal(inputs().length, 2));
  assert.equal(inputs()[1]?.appliesTo, undefined);
});

function graphWorker(respond: (call: Call) => unknown) {
  return stub((c) =>
    c.operation === "profile.history"
      ? historyPage()
      : c.operation === "profile.list"
        ? listPage()
        : respond(c),
  );
}
void test("Search restores saved time filters and ranking preferences", async () => {
  const localFrom = "2026-11-14T09:07";
  const localBefore = "2026-11-15T09:00";
  const localNearTime = "2026-11-13T10:05";
  let saved: SavedProfileSearch | undefined;
  const worker = graphWorker(({ operation }) =>
    operation === "memory.search" ? searchPage() : undefined,
  );
  const view = () => (
    <GraphView
      refresh={0}
      api={worker.api}
      saved={saved}
      onSave={(value) => {
        saved = value;
      }}
    />
  );
  const initial = render(view());
  await screen.findByRole("slider");
  fireEvent.click(screen.getByText("Search filters"));
  change("Observed", "period");
  change("Query", "Antares");
  change("Observed before", localBefore);
  change("Observed from", localFrom);
  change("Recency", "expiry");
  change("Near time", localNearTime);
  fireEvent.click(screen.getByRole("button", { name: "Search" }));
  await screen.findByText("0 / 0");
  initial.unmount();
  render(view());
  assert.ok(screen.getByText("0 / 0"));
  assert.ok(
    button(
      `Observed from ${formatDate(localFrom)} · before ${formatDate(localBefore)}`,
    ),
  );
  fireEvent.click(screen.getByText("Search filters"));
  assert.equal(
    screen.getByLabelText<HTMLSelectElement>("Observed").value,
    "period",
  );
  assert.deepEqual(
    worker.calls
      .filter((c) => c.operation.startsWith("memory."))
      .map((call) => call.operation),
    ["memory.search"],
  );
  assert.equal(
    screen.getByLabelText<HTMLInputElement>("Observed before").value,
    localBefore,
  );
  assert.equal(
    screen.getByLabelText<HTMLInputElement>("Observed from").value,
    localFrom,
  );
  assert.equal(
    screen.getByLabelText<HTMLSelectElement>("Recency").value,
    "expiry",
  );
  assert.equal(
    screen.getByLabelText<HTMLInputElement>("Near time").value,
    localNearTime,
  );
});

for (const label of ["Observed from", "Near time"]) {
  void test(`Search reports an invalid ${label} time in the form`, async () => {
    const worker = graphWorker(() => undefined);
    render(<GraphView refresh={0} api={worker.api} onSave={() => undefined} />);
    await screen.findByRole("slider");
    fireEvent.change(screen.getByRole("searchbox", { name: "Query" }), {
      target: { value: "Antares" },
    });
    fireEvent.click(screen.getByText("Search filters"));
    if (label === "Observed from") change("Observed", "period");
    const field = screen.getByLabelText<HTMLInputElement>(label);
    fireEvent.change(field, {
      target: { value: "275761-01-01T00:00" },
    });
    assert.ok(field.form);
    fireEvent.submit(field.form);
    assert.equal(
      (await screen.findByRole("alert")).textContent,
      "Enter a valid date and time.",
    );
    assert.deepEqual(
      worker.calls
        .filter((c) => c.operation.startsWith("memory."))
        .map((call) => call.operation),
      [],
    );
  });
}

void test("A search that a folded filter blocks opens the filters", async () => {
  const worker = graphWorker(() => undefined);
  render(<GraphView refresh={0} api={worker.api} onSave={() => undefined} />);
  await screen.findByRole("slider");
  const filters = screen.getByText("Search filters").closest("details")!;
  const searches = () =>
    worker.calls.filter((c) => c.operation === "memory.search").length;
  fireEvent.change(screen.getByRole("searchbox", { name: "Query" }), {
    target: { value: "Antares" },
  });
  change("Valid", "period");
  assert.equal(filters.open, false);
  fireEvent.click(button("Search"));
  assert.equal(filters.open, true);
  assert.equal(searches(), 0);

  // A valid search leaves folded filters folded.
  change("Valid from", "2026-11-13T12:00");
  change("Valid before", "2026-11-14T12:00");
  filters.open = false;
  fireEvent.click(button("Search"));
  await waitFor(() => assert.equal(searches(), 1));
  assert.equal(filters.open, false);
});

void test("A period that the search refuses opens folded filters", async () => {
  const worker = graphWorker(() => undefined);
  render(<GraphView refresh={0} api={worker.api} onSave={() => undefined} />);
  await screen.findByRole("slider");
  const filters = screen.getByText("Search filters").closest("details")!;
  fireEvent.change(screen.getByRole("searchbox", { name: "Query" }), {
    target: { value: "Antares" },
  });
  // Unlike Valid, Occurred has no required fields for the browser to check.
  change("Occurred", "period");
  assert.equal(filters.open, false);
  fireEvent.click(button("Search"));
  await screen.findByText(/Enter both period boundaries/u);
  assert.equal(filters.open, true);
  assert.ok(!worker.calls.some((c) => c.operation === "memory.search"));
});

void test("Graph passes the full ranked filter input and reuses the selected Claim as a related record", async () => {
  const worker = graph([hitClaim], (c) =>
    c.operation === "memory.get"
      ? { record: claim, scopeId, knownAt, ref: claimRef }
      : undefined,
  );
  await screen.findByRole("slider");
  fireEvent.change(screen.getByRole("searchbox", { name: "Query" }), {
    target: { value: "Antares" },
  });
  assert.deepEqual(
    worker.calls
      .filter((c) => c.operation.startsWith("memory."))
      .map((call) => call.operation),
    [],
  );
  fireEvent.click(screen.getByText("Search filters"));
  fireEvent.click(screen.getByRole("checkbox", { name: "Claim", exact: true }));
  fireEvent.change(screen.getByLabelText("Claim position"), {
    target: { value: "asserted" },
  });
  fireEvent.change(screen.getByLabelText("Valid"), {
    target: { value: "at" },
  });
  fireEvent.change(screen.getByLabelText("Valid at"), {
    target: { value: "2026-11-15T09:00" },
  });
  const localNearTime = "2026-11-14T11:05";
  fireEvent.change(screen.getByLabelText("Recency"), {
    target: { value: "validFrom" },
  });
  fireEvent.change(screen.getByLabelText("Near time"), {
    target: { value: localNearTime },
  });
  fireEvent.click(screen.getByRole("button", { name: "Search" }));
  const list = within(await screen.findByLabelText("Search hits"));
  assert.ok(!list.queryByRole("button", { name: /load more/iu }));
  fireEvent.click(list.getByRole("button", { name: /Antares was observed/u }));
  await screen.findByText("Original excerpt from Worker");
  assert.deepEqual(
    worker.calls.find((call) => call.operation === "memory.search")?.input,
    {
      query: "Antares",
      limit: 20,
      scope: {
        kinds: ["claim"],
        includeRepresented: false,
      },
      conditions: {
        includeUnknown: true,
        position: "asserted",
        validity: {
          kind: "at",
          at: new Date("2026-11-15T09:00").toISOString(),
        },
      },
      ranking: {
        recency: "validFrom",
        nearTime: new Date(localNearTime).toISOString(),
      },
    },
  );
  assert.deepEqual(
    worker.calls.find(({ operation }) => operation === "memory.sources")?.input,
    { target: { kind: "claim", id: claim.id }, knownAt },
  );
  fireEvent.click(
    screen.getByRole("button", { name: "Use as related record" }),
  );
  fireEvent.click(screen.getByRole("button", { name: "Search" }));
  await waitFor(() =>
    assert.equal(
      worker.calls.filter(({ operation }) => operation === "memory.search")
        .length,
      2,
    ),
  );
  assert.deepEqual(
    (
      worker.calls.at(-1)?.input.conditions as
        Record<string, unknown> | undefined
    )?.relatedTo,
    { kind: "claim", id: claim.id },
  );
});

void test("Search explains why a request conflicts", async () => {
  const worker = graphWorker(({ operation }) =>
    operation === "memory.search"
      ? failure("CONFLICT", 409, undefined, "WORKER_TRANSITION_IN_PROGRESS")
      : undefined,
  );
  render(
    <GraphView
      refresh={0}
      api={worker.api}
      scopeId={scopeId}
      onSave={() => undefined}
    />,
  );
  await screen.findByRole("slider");
  fireEvent.change(screen.getByRole("searchbox", { name: "Query" }), {
    target: { value: "Antares" },
  });
  fireEvent.click(screen.getByRole("button", { name: "Search" }));
  assert.equal(
    (await screen.findByRole("alert")).textContent,
    "The Worker is switching databases. Try again shortly.",
  );
});

void test("Search errors are retryable and an empty result shows a zero candidate count", async () => {
  let searchCount = 0;
  const worker = graphWorker(({ operation }) => {
    if (operation === "profile.history") return historyPage();
    if (operation !== "memory.search") return undefined;
    if (++searchCount === 1) return failure("DB_BUSY", 500);
    return searchPage();
  });
  render(<GraphView refresh={0} api={worker.api} onSave={() => undefined} />);
  await screen.findByRole("slider");
  fireEvent.change(screen.getByRole("searchbox", { name: "Query" }), {
    target: { value: "none" },
  });
  fireEvent.click(screen.getByRole("button", { name: "Search" }));
  await screen.findByRole("alert");
  fireEvent.click(screen.getByRole("button", { name: "Search" }));
  await screen.findByText("No results");
  assert.ok(screen.getByText("0 / 0"));
});

void test("An unrelated Claim leaves the selected graph record intact, including when the search is cleared", async () => {
  assert.ok(hitClaim.record.kind === "claim");
  const loose = {
    ...hitClaim,
    ref: { ...claimRef, id: id(88) },
    record: {
      ...hitClaim.record,
      claim: { ...hitClaim.record.claim, id: id(88) },
      entities: [],
    },
  };
  const worker = graph([loose]);
  fireEvent.click(
    await screen.findByRole("button", { name: "entity Antares" }),
  );
  fireEvent.click((await search()).getByRole("button"));
  await screen.findByText("This record belongs to no profile.");
  query("");
  assert.equal(screen.queryByText("This record belongs to no profile."), null);
  assert.ok(button("Search this subject"));
  assert.equal(button("entity Antares").getAttribute("aria-pressed"), "true");
  assert.equal(
    worker.calls.filter((c) => c.operation === "profile.history").length,
    1,
  );
});

void test("Clearing a pending search ignores a late result", async () => {
  const pending = Promise.withResolvers<unknown>();
  const worker = graph([], ({ operation }) =>
    operation === "memory.search" ? pending.promise : undefined,
  );
  await screen.findByRole("slider");
  query("Antares");
  fireEvent.click(button("Search"));
  await waitFor(() =>
    assert.ok(worker.calls.some((c) => c.operation === "memory.search")),
  );
  query("");
  await act(async () => pending.resolve(searchPage([hitMemory])));
  assert.ok(!screen.queryByRole("region", { name: "Search hits" }));
  assert.ok(!screen.queryByText("Searching…"));
  assert.ok(!screen.queryByRole("alert"));
});

void test("A record picked while a search is running keeps its details when the hits arrive", async () => {
  let finish: (value: unknown) => void = () => undefined;
  const worker = graph([], (call) =>
    call.operation === "memory.search"
      ? new Promise((resolve) => {
          finish = resolve;
        })
      : undefined,
  );
  await screen.findByRole("slider");
  query("Antares");
  fireEvent.click(button("Search"));
  await waitFor(() =>
    assert.ok(worker.calls.some((c) => c.operation === "memory.search")),
  );
  fireEvent.click(button("entity Antares"));
  assert.ok(button("Search this subject"));
  await act(async () => finish(searchPage([hitMemory])));
  await screen.findByRole("button", { name: "Back to results" });
  assert.equal(screen.queryByRole("button", { name: "Next result" }), null);
  assert.equal(screen.queryByRole("button", { name: "Previous result" }), null);
  assert.ok(button("Search this subject"));
  assert.equal(button("entity Antares").getAttribute("aria-pressed"), "true");
});

void test("Clearing a picked search hit restores the Topic opened by its Graph link", async () => {
  const params = new URLSearchParams({
    scope: scopeId,
    entity: entityId,
    topic: topic.id,
    knownAt,
  });
  window.history.replaceState(null, "", `#/graph?${params}`);
  const worker = graphWorker(({ operation, input }) => {
    if (operation === "memory.search") return searchPage([hitMemory]);
    if (operation === "memory.sources") return { items: [], knownAt };
    if (operation === "memory.get") {
      const target = input.target as { ref?: { id: string } };
      return target.ref?.id === topic.id
        ? { record: topic, scopeId, knownAt, ref: topicRef }
        : { record: null, knownAt };
    }
    return undefined;
  });
  render(<App dashboardApi={worker.api} />);
  await screen.findByRole("heading", { name: topic.title });
  query("Antares");
  fireEvent.click(
    within(screen.getByRole("main")).getByRole("button", { name: "Search" }),
  );
  const hits = within(
    await screen.findByRole("region", { name: "Search hits" }),
  );
  fireEvent.click(hits.getByRole("button"));
  await screen.findByText("This record belongs to no profile.");
  assert.equal(screen.queryByRole("heading", { name: topic.title }), null);
  query("");
  assert.equal(screen.queryByText("This record belongs to no profile."), null);
  await screen.findByRole("heading", { name: topic.title });
  assert.equal(
    button("topic " + topic.title).getAttribute("aria-pressed"),
    "true",
  );
  assert.equal(window.location.hash, `#/graph?${params}`);
});

void test("Graph time filters keep dates when a chip is cleared", async () => {
  const worker = graph([]);
  await screen.findByRole("slider", { name: "Known at" });
  const filters = screen.getByText("Search filters");
  fireEvent.click(filters);
  const time = within(screen.getByRole("group", { name: "Time" }));
  const axes = ["Observed", "Occurred", "Valid"];
  const first = "2026-11-01T09:00";
  const last = "2026-11-20T12:00";
  const start = formatDate(first);
  const end = formatDate(last);
  change("Valid", "at");
  change("Valid at", first);
  assert.ok(button("Valid at " + start));
  for (const axis of axes) change(axis, "period");
  for (const label of ["Observed from", "Occurred from"]) change(label, first);
  for (const label of ["Observed before", "Occurred before", "Valid before"])
    change(label, last);
  assert.ok(button(`Valid ${start} – ${end} · overlaps`));
  change("Valid period match", "covers");
  fireEvent.click(filters);
  const labels = [
    `Observed from ${start} · before ${end}`,
    `Occurred ${start} – ${end}`,
    `Valid ${start} – ${end} · covers`,
  ];
  await search();
  for (const label of labels) fireEvent.click(button(label));
  fireEvent.click(button("Search"));
  const searches = () =>
    worker.calls.filter((call) => call.operation === "memory.search");
  await waitFor(() => assert.equal(searches().length, 2));
  assert.deepEqual(searches()[1]!.input, {
    query: "Antares",
    limit: 20,
    scope: { includeRepresented: false },
    conditions: { includeUnknown: true },
  });
  fireEvent.click(filters);
  for (const axis of axes) {
    assert.equal(time.getByLabelText<HTMLSelectElement>(axis).value, "none");
    change(axis, "period");
  }
  for (const label of labels) assert.ok(button(label));
});
