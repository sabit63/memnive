import assert from "node:assert/strict";
import test, { afterEach } from "node:test";
import React from "react";
import { GraphView } from "../../packages/dashboard/src/graph-view.js";
import { ProfileTimeline } from "../../packages/dashboard/src/profile-timeline.js";
import {
  claim,
  claimId,
  claimRef,
  entityId,
  entityRef,
  earlier,
  historyPage,
  id,
  knownAt,
  listPage,
  oldest,
  scopeId,
  sharedClaimPage,
  sharedClaimRecord,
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
import "./profile-graph.test.js";
import "./graph-search.test.js";

afterEach(cleanup);
const button = (name: string | RegExp) => screen.getByRole("button", { name });
const slider = () =>
  screen.getByRole<HTMLInputElement>("slider", { name: "Known at" });

void test("Graph reads the default history and list with Scope, and moves through loaded stops locally", async () => {
  const client = stub(({ operation }) =>
    operation === "profile.list" ? listPage() : historyPage(),
  );
  render(<GraphView api={client.api} scopeId={scopeId} refresh={0} />);
  await screen.findByRole("button", { name: "claim Antares was observed" });
  assert.deepEqual(client.calls.map((c) => c.operation).sort(), [
    "profile.history",
    "profile.list",
  ]);
  for (const call of client.calls) {
    assert.deepEqual(call.input, { scopes: [scopeId], limit: 20 });
    assert.equal(call.scopeId, scopeId);
  }
  assert.equal(slider().getAttribute("aria-valuetext"), knownAt);
  fireEvent.change(slider(), { target: { value: "0" } });
  assert.equal(slider().getAttribute("aria-valuetext"), earlier);
  for (const name of [/^entity /u, /^claim /u, /^topic /u])
    assert.equal(screen.queryByRole("button", { name }), null);
  fireEvent.click(button("Latest"));
  assert.equal(slider().getAttribute("aria-valuetext"), knownAt);
  fireEvent.click(button("Earliest"));
  assert.equal(slider().getAttribute("aria-valuetext"), earlier);
  assert.equal(button("Earliest").hasAttribute("disabled"), true);
  fireEvent.click(button("Latest"));
  fireEvent.click(button("Fold Antares"));
  assert.equal(
    screen.queryByRole("button", { name: "claim Antares was observed" }),
    null,
  );
  fireEvent.click(button("Open Antares"));
  assert.ok(button("claim Antares was observed"));
  assert.equal(client.calls.length, 2);
});

void test("A Search target opens the latest history at the preceding stop and passes that stop to details", async () => {
  const p = historyPage().profile;
  const client = stub(({ operation }) => {
    if (operation === "memory.get")
      return {
        record: claim,
        scopeId,
        knownAt,
        ref: { kind: "claim", id: claimId, knownAt },
      };
    if (operation === "memory.sources") return { items: [], knownAt };
    return historyPage({
      names: [
        ...p.names,
        { name: "Renamed", period: { knownFrom: "2026-11-25T00:00:00Z" } },
      ],
    });
  });
  const props = {
    api: client.api,
    scopeId,
    target: {
      entity: entityId,
      claim: claimId,
      knownAt: "2026-11-20T00:00:00Z",
    },
  };
  const view = render(<GraphView {...props} refresh={0} />);
  await screen.findByLabelText("Source evidence");
  assert.deepEqual(client.calls[0]?.input, {
    entity: { kind: "entity", id: entityId },
    limit: 20,
    scopes: [scopeId],
  });
  assert.equal(slider().getAttribute("aria-valuetext"), knownAt);
  assert.equal(
    button("claim Antares was observed").getAttribute("aria-pressed"),
    "true",
  );
  assert.ok(
    client.calls.some(
      (c) => c.operation === "memory.get" && c.input.knownAt === knownAt,
    ),
  );
  assert.ok(!client.calls.some((c) => c.operation === "profile.list"));
  fireEvent.click(button("Latest"));
  view.rerender(<GraphView {...props} refresh={1} />);
  await screen.findByRole("slider");
  assert.equal(slider().getAttribute("aria-valuetext"), knownAt);
  assert.equal(
    client.calls.filter((c) => c.operation === "profile.history").length,
    2,
  );
});

void test("The details fold to a strip until a record is picked or they are opened, and the divider sets their width", async () => {
  window.localStorage.clear();
  const client = stub(({ operation }) => {
    if (operation === "memory.get")
      return {
        record: claim,
        scopeId,
        knownAt,
        ref: { kind: "claim", id: claimId, knownAt },
      };
    if (operation === "memory.sources") return { items: [], knownAt };
    return operation === "profile.list" ? listPage() : historyPage();
  });
  const view = render(
    <GraphView api={client.api} scopeId={scopeId} refresh={0} />,
  );
  const divider = () =>
    screen.getByRole("separator", { name: "Resize details" });
  assert.equal(screen.queryByRole("separator"), null);
  fireEvent.click(await screen.findByRole("button", { name: /^claim /u }));
  await screen.findByRole("complementary", { name: "Graph inspector" });
  fireEvent.click(button("Hide details"));
  assert.equal(
    screen.getByRole("complementary", { name: "Graph inspector" }).dataset
      .folded,
    "true",
  );
  assert.equal(button("Show details").getAttribute("aria-expanded"), "false");
  assert.equal(screen.queryByRole("separator"), null);
  fireEvent.click(button("Show details"));
  assert.equal(button("Hide details").getAttribute("aria-expanded"), "true");
  fireEvent.click(button("Hide details"));
  fireEvent.click(button(/^claim /u));
  assert.equal(button("Hide details").getAttribute("aria-expanded"), "true");

  // The pane is at the end of the row, so the left arrow widens it.
  assert.equal(divider().getAttribute("aria-valuenow"), "320");
  fireEvent.keyDown(divider(), { key: "ArrowLeft" });
  assert.equal(divider().getAttribute("aria-valuenow"), "336");
  assert.equal(
    view.container
      .querySelector<HTMLElement>(".graph-view")
      ?.style.getPropertyValue("--pane-size"),
    "336px",
  );
  assert.equal(window.localStorage.getItem("memnive-pane-graph"), "336");
  for (let i = 0; i < 9; i += 1)
    fireEvent.keyDown(divider(), { key: "ArrowRight" });
  assert.equal(divider().getAttribute("aria-valuenow"), "280");
  fireEvent.doubleClick(divider());
  assert.equal(divider().getAttribute("aria-valuenow"), "320");
  assert.equal(window.localStorage.getItem("memnive-pane-graph"), null);
});

void test("Profile filtering, continuation and selection preserve the list query and returned ref", async () => {
  const first = listPage().items[0]!;
  const other = {
    ...first,
    ref: { ...entityRef, id: id(9) },
    name: undefined,
    entityName: "Vega",
  };
  const client = stub(({ operation, input }) => {
    if (operation === "profile.list")
      return listPage(
        input.cursor
          ? { items: [other] }
          : { items: [first], nextCursor: "profiles-2" },
      );
    return historyPage();
  });
  render(<GraphView api={client.api} scopeId={scopeId} refresh={0} />);
  await screen.findByRole("slider");
  fireEvent.click(button(/Choose profile/u));
  fireEvent.change(screen.getByRole("searchbox", { name: "Filter profiles" }), {
    target: { value: "stars" },
  });
  await waitFor(() =>
    assert.ok(client.calls.some((c) => c.input.words === "stars")),
  );
  fireEvent.click(button("Load more profiles"));
  const list = screen.getByRole("list", { name: "Profiles" });
  fireEvent.click(await within(list).findByRole("button", { name: /Vega/u }));
  await waitFor(() =>
    assert.equal(
      client.calls.filter((c) => c.operation === "profile.history").length,
      2,
    ),
  );
  assert.deepEqual(client.calls.find((c) => c.input.cursor)?.input, {
    scopes: [scopeId],
    words: "stars",
    limit: 20,
    cursor: "profiles-2",
  });
  assert.deepEqual(client.calls.at(-1)?.input, {
    scopes: [scopeId],
    limit: 20,
    entity: { ref: other.ref },
  });
  assert.equal(
    screen.queryByRole("searchbox", { name: "Filter profiles" }),
    null,
  );
});

void test("Earlier history adds stops at the left while preserving time and retrying the same cursor", async () => {
  let retry = true;
  const client = stub(({ operation, input }) => {
    if (operation === "profile.list") return listPage();
    if (!input.cursor) return historyPage({ nextCursor: "history-2" });
    if (retry) {
      retry = false;
      return failure("DB_BUSY");
    }
    const member = historyPage().profile.entities[0]!;
    return historyPage({
      entities: [
        {
          ...member,
          entity: { ...member.entity, id: id(44) },
          present: [{ knownFrom: oldest }],
        },
      ],
    });
  });
  render(<GraphView api={client.api} scopeId={scopeId} refresh={0} />);
  await screen.findByRole("slider");
  fireEvent.click(button("Previous change"));
  fireEvent.click(button("Load earlier history"));
  await screen.findByRole("alert");
  fireEvent.click(button("Retry"));
  await waitFor(() => assert.equal(slider().max, "2"));
  assert.equal(slider().value, "1");
  assert.equal(slider().getAttribute("aria-valuetext"), earlier);
  const inputs = client.calls
    .filter((c) => c.operation === "profile.history")
    .map((c) => c.input);
  assert.deepEqual(inputs, [
    { scopes: [scopeId], limit: 20 },
    ...Array.from({ length: 2 }, () => ({
      scopes: [scopeId],
      limit: 20,
      cursor: "history-2",
    })),
  ]);
});

void test("An Entity in a Claim's details opens the profile it belongs to now and stays in the details", async () => {
  const vega = { id: id(7), name: "Vega", knownFrom: earlier };
  const member = historyPage().profile.entities[0]!;
  const client = stub(({ operation, input }) => {
    if (operation === "profile.list") return listPage();
    if (operation === "memory.sources") return { items: [], knownAt };
    if (operation === "memory.get")
      return JSON.stringify(input.target).includes(claimId)
        ? { record: claim, scopeId, knownAt, ref: claimRef }
        : {
            record: {
              ...vega,
              kind: "entity",
              claims: [],
              profile: { members: [vega.id] },
            },
            scopeId,
            knownAt,
            ref: { ...entityRef, id: vega.id },
          };
    if (!input.entity)
      return historyPage({
        // Vega left this profile, so its history still holds it.
        entities: [
          member,
          {
            entity: vega,
            claims: [],
            present: [{ knownFrom: earlier, knownTo: knownAt }],
          },
        ],
      });
    if (input.limit === 20) return failure("PAYLOAD_TOO_LARGE");
    return historyPage({
      names: [{ name: "Lyra", period: { knownFrom: earlier } }],
      ref: { ...entityRef, id: vega.id },
      entities: [
        { entity: vega, claims: [], present: [{ knownFrom: oldest }] },
      ],
      claims: [],
      topics: [],
    });
  });
  render(<GraphView api={client.api} refresh={0} />);
  fireEvent.click(
    await screen.findByRole("button", { name: "claim Antares was observed" }),
  );
  fireEvent.click(screen.getByText("Entities (1)"));
  fireEvent.click(button("Open profile for Vega"));
  await screen.findByRole("button", { name: "profile Lyra" });
  assert.deepEqual(
    client.calls.filter((c) => c.input.entity).map((c) => c.input),
    [20, 10].map((limit) => ({
      scopes: [scopeId],
      entity: { kind: "entity", id: vega.id },
      limit,
    })),
  );
  await screen.findByRole("button", { name: "entity Vega", pressed: true });
  await within(
    screen.getByRole("complementary", { name: "Graph inspector" }),
  ).findByRole("heading", { name: "Vega" });
  // The details follow the diagram's time, as for a record picked in it.
  const readAt = (time: string) =>
    waitFor(() =>
      assert.deepEqual(
        client.calls.filter((c) => c.operation === "memory.get").at(-1)?.input,
        {
          target: { ref: { kind: "entity", id: vega.id, knownAt: time } },
          knownAt: time,
        },
      ),
    );
  await readAt(earlier);
  fireEvent.click(button("Earliest"));
  await readAt(oldest);
});

void test("An oversized single conversation shows an error and can be retried", async () => {
  let oversized = true;
  const client = stub(({ operation }) =>
    operation === "profile.list"
      ? listPage()
      : oversized
        ? failure("PAYLOAD_TOO_LARGE")
        : historyPage(),
  );
  render(<GraphView api={client.api} refresh={0} />);
  assert.match(
    (await screen.findByRole("alert")).textContent ?? "",
    /PAYLOAD_TOO_LARGE/u,
  );
  assert.deepEqual(
    client.calls
      .filter((c) => c.operation === "profile.history")
      .map((c) => c.input.limit),
    [20, 10, 5, 2, 1],
  );
  oversized = false;
  fireEvent.click(button("Retry"));
  await screen.findByRole("slider");
});

void test("A selected boundary survives a merge that removes it, until the next move", async () => {
  const first = historyPage().profile;
  const base = {
    ...first,
    names: [],
    entities: first.entities.map((row) => ({
      ...row,
      present: [{ knownFrom: oldest }],
    })),
    topics: [],
    nextCursor: "more",
  };
  const client = stub(({ operation, input }) => {
    if (operation === "profile.list") return listPage();
    return historyPage(
      input.cursor
        ? {
            ...base,
            claims: first.claims.map((row) => ({
              ...row,
              present: [{ knownFrom: earlier, knownTo: knownAt }],
            })),
            nextCursor: undefined,
          }
        : base,
    );
  });
  render(<GraphView api={client.api} refresh={0} />);
  await screen.findByRole("slider");
  assert.equal(slider().getAttribute("aria-valuetext"), knownAt);
  fireEvent.click(button("Load earlier history"));
  await waitFor(() => assert.equal(slider().max, "2"));
  assert.equal(slider().getAttribute("aria-valuetext"), knownAt);
  fireEvent.click(button("Previous change"));
  assert.equal(slider().getAttribute("aria-valuetext"), earlier);
  assert.equal(slider().max, "1");
});

void test("Switching profiles discards a late history continuation", async () => {
  const pending = Promise.withResolvers<ReturnType<typeof historyPage>>();
  const client = stub(({ operation, input }) => {
    if (operation === "profile.list") return listPage();
    if (input.cursor) return pending.promise;
    if (input.entity)
      return historyPage({
        names: [{ name: "Lyra", period: { knownFrom: earlier } }],
        ref: { ...entityRef, id: id(7) },
      });
    return historyPage({ nextCursor: "slow" });
  });
  render(<GraphView api={client.api} refresh={0} />);
  fireEvent.click(
    await screen.findByRole("button", { name: "Load earlier history" }),
  );
  await waitFor(() =>
    assert.ok(client.calls.some((c) => c.input.cursor === "slow")),
  );
  fireEvent.click(button("claim Antares was observed"));
  fireEvent.click(screen.getByText("Entities (1)"));
  fireEvent.click(button("Open profile for Vega"));
  await screen.findByRole("button", { name: "profile Lyra" });
  await act(async () => {
    pending.resolve(
      historyPage({
        names: [],
        entities: [
          {
            entity: { id: id(44), name: "Late", knownFrom: oldest },
            claims: [],
            present: [{ knownFrom: oldest }],
          },
        ],
      }),
    );
    await pending.promise;
  });
  assert.equal(slider().max, "1");
  assert.ok(button("profile Lyra"));
});

void test("A selected Entity, Claim or Topic lights its connected path and the rest stands back until the profile is picked", async () => {
  const client = stub(({ operation, input }) => {
    if (operation === "memory.get") return sharedClaimRecord(input.target);
    if (operation === "memory.sources") return { items: [], knownAt };
    return operation === "profile.list" ? listPage() : sharedClaimPage();
  });
  const view = render(
    <GraphView api={client.api} scopeId={scopeId} refresh={0} />,
  );
  await screen.findByRole("button", { name: "claim Rigel is blue" });
  const all = (selector: string) => [
    ...view.container.querySelectorAll(selector),
  ];
  /** The height of the middle of an Entity, where its branch leaves the spine. */
  const middle = (name: string) => {
    const { top, height } = button(`entity ${name}`).closest<HTMLElement>(
      ".profile-node",
    )!.style;
    return parseFloat(top) + parseFloat(height) / 2;
  };
  /** The details pane shows the selected record itself. */
  const details = (heading: string) =>
    within(
      screen.getByRole("complementary", { name: "Graph inspector" }),
    ).findByRole("heading", { name: heading });
  /** The focus of the stage and of its lines, the nodes on the path by
   *  name, how many edges are on the path and next to the selection, and
   *  the height at which the lit part of the spine ends. */
  const shown = () => ({
    focus: all(".profile-stage, .profile-lines").map((element) =>
      element.getAttribute("data-focus"),
    ),
    nodes: all(".profile-node.connected")
      .map(
        (node) =>
          (node.matches("button")
            ? node
            : node.querySelector("button"))!.getAttribute("aria-label") ?? "",
      )
      .sort((a, b) => (a < b ? -1 : 1)),
    connected: all(".profile-edge.connected").length,
    selected: all(".profile-edge.selected").length,
    edges: all(".profile-edge").length,
    spine: all(".profile-edge.spine.connected").map((edge) =>
      Number(edge.getAttribute("d")!.split(" V ")[1]),
    ),
  });
  const rest = {
    focus: ["false", "false"],
    nodes: [],
    connected: 0,
    // The profile is selected, and so are its branches to both Entities.
    selected: 2,
    edges: 8,
    spine: [],
  };
  const root = "profile Star catalog";
  assert.deepEqual(shown(), rest);
  // Antares stands above Rigel, so a path that ends at it lights less spine.
  assert.ok(middle("Antares") < middle("Rigel"));

  fireEvent.click(button("entity Antares"));
  await screen.findByRole("complementary", { name: "Graph inspector" });
  await details("Antares");
  assert.deepEqual(shown(), {
    focus: ["true", "true"],
    nodes: [
      "claim Antares was observed",
      "entity Antares",
      root,
      "topic Observations",
    ],
    // The spine down to Antares, its branch, its Claim and the Claim's Topic.
    connected: 4,
    selected: 2,
    edges: 9,
    spine: [middle("Antares")],
  });
  assert.ok(
    button("entity Antares")
      .closest(".profile-node")
      ?.matches(".selected.connected"),
  );
  assert.equal(
    button("entity Rigel").closest(".profile-node")?.matches(".connected"),
    false,
  );

  // Both Entities relate to the Claim, so both branches are on its path.
  fireEvent.click(button("claim Antares was observed"));
  await details("Antares was observed");
  assert.deepEqual(shown(), {
    focus: ["true", "true"],
    nodes: [
      "claim Antares was observed",
      "entity Antares",
      "entity Rigel",
      root,
      "topic Observations",
    ],
    connected: 6,
    selected: 3,
    edges: 9,
    // Rigel is the lowest Entity the Claim reaches.
    spine: [middle("Rigel")],
  });

  fireEvent.click(button("topic Colors"));
  await details("Colors");
  assert.deepEqual(shown(), {
    focus: ["true", "true"],
    nodes: ["claim Rigel is blue", "entity Rigel", root, "topic Colors"],
    connected: 4,
    selected: 1,
    edges: 9,
    spine: [middle("Rigel")],
  });

  fireEvent.click(button(root));
  assert.deepEqual(shown(), rest);

  // A folded Entity's summary stands for its Claims on the path.
  fireEvent.click(button("entity Antares"));
  fireEvent.click(button("Fold Antares"));
  assert.deepEqual(shown().nodes, [
    "Show Claims for Antares",
    "entity Antares",
    root,
  ]);
  // A selected Claim that is folded away leaves nothing to stand back from.
  fireEvent.click(button("claim Rigel is blue"));
  assert.equal(shown().focus[0], "true");
  fireEvent.click(button("Fold Rigel"));
  // The spine and the two branches are left, and none is next to the Claim.
  assert.deepEqual(shown(), { ...rest, selected: 0, edges: 3 });
});

void test("Choosing a profile closes the list and returns the keyboard to the button that opened it", async () => {
  const client = stub(({ operation }) =>
    operation === "profile.list" ? listPage() : historyPage(),
  );
  render(<GraphView api={client.api} scopeId={scopeId} refresh={0} />);
  await screen.findByRole("slider");
  fireEvent.click(button(/^Choose profile: /u));
  const tag = await within(
    screen.getByRole("list", { name: "Profiles" }),
  ).findByRole("button");
  tag.focus();
  assert.equal(document.activeElement, tag);
  fireEvent.click(tag);
  const toggle = button(/^Choose profile: /u);
  assert.equal(toggle.getAttribute("aria-expanded"), "false");
  assert.equal(screen.queryByRole("list", { name: "Profiles" }), null);
  assert.equal(document.activeElement, toggle);
});

void test("The dates under the slider keep the distance between them from the latest one", () => {
  const dated = (stops: number) => {
    const times = Array.from(
      { length: stops },
      (_, day) => `2026-10-${String(day + 1).padStart(2, "0")}T00:00:00Z`,
    );
    const view = render(
      <ProfileTimeline
        profile={historyPage().profile}
        times={times}
        index={0}
        change={() => {}}
        more={() => {}}
        busy={false}
      />,
    );
    const ticks = [...view.container.querySelectorAll(".profile-ticks span")];
    view.unmount();
    assert.equal(ticks.length, stops);
    return ticks.flatMap((tick, index) => {
      const named = tick.getAttribute("data-dated") === "true";
      // Only a dated stop is named.
      assert.equal(tick.textContent !== "", named);
      return named ? [index] : [];
    });
  };
  assert.deepEqual(dated(8), [0, 1, 2, 3, 4, 5, 6, 7]);
  // Every second stop is dated, and the one beside the latest gives way.
  assert.deepEqual(dated(16), [0, 2, 4, 6, 8, 10, 12, 15]);
  assert.deepEqual(dated(17), [0, 3, 6, 9, 12, 16]);
});
