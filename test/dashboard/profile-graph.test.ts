import assert from "node:assert/strict";
import test from "node:test";
import {
  applies,
  connectedPath,
  layout,
  merge,
  openAt,
  presentAt,
  stops,
  type Profile,
  type Selection,
} from "../../packages/dashboard/src/profile-graph.js";
import {
  claimId,
  entityId,
  id,
  earlier,
  oldest,
  knownAt,
  historyPage,
  rigelClaimId,
  rigelId,
  rigelTopicId,
  sharedClaimPage,
  topicId,
} from "./knowledge-fixtures.js";

const early = { knownFrom: oldest, knownTo: earlier };
const late = { knownFrom: knownAt };

void test("Recording intervals include their start, exclude their end and preserve sub-millisecond changes", () => {
  assert.deepEqual(
    [oldest, earlier, knownAt].map((t) => presentAt([early, late], t)),
    [true, false, true],
  );
  const micro = {
    knownFrom: "2026-11-14T00:00:00.123456Z",
    knownTo: "2026-11-14T00:00:00.123457Z",
  };
  assert.equal(presentAt([micro], "2026-11-14T01:00:00.123456+01:00"), true);
  assert.equal(presentAt([micro], micro.knownTo), false);
});
void test("Merge joins duplicate records and touching or overlapping spans across pages without mutating them", () => {
  const p = historyPage().profile;
  const first: Profile = { ...p, nextCursor: "older" };
  const present = [
    early,
    { knownFrom: earlier, knownTo: knownAt },
    { knownFrom: earlier, knownTo: knownAt },
  ];
  const next: Profile = {
    ...p,
    scopeId: id(90),
    ref: { ...p.ref, id: id(99) },
    names: [],
    entities: [
      ...p.entities,
      { ...p.entities[0]!, entity: { ...p.entities[0]!.entity, id: id(11) } },
    ],
    claims: p.claims.map((r) => ({ ...r, present })),
    topics: p.topics.map((r) => ({
      ...r,
      topic: { ...r.topic, claims: [claimId, id(19)] },
      present,
    })),
  };
  const copy = structuredClone([first, next]);
  const result = merge(first, next);
  assert.deepEqual([first, next], copy);
  for (const rows of [result.claims, result.topics])
    assert.deepEqual(rows[0]?.present, [{ knownFrom: oldest }]);
  assert.deepEqual(result.topics[0]?.topic.claims, [claimId, id(19)]);
  assert.deepEqual(
    result.entities.map((r) => r.entity.id),
    [entityId, id(11)],
  );
  assert.deepEqual(
    [result.scopeId, result.ref, result.names, result.nextCursor],
    [p.scopeId, p.ref, p.names, undefined],
  );
});
void test("Stops include the ends of closed periods and profile names, ordered by instant without duplicates", () => {
  const p = historyPage().profile;
  p.entities[0]!.present = [early, late];
  p.names = [
    {
      name: "Prior name",
      period: {
        knownFrom: "2026-11-01T09:00:00+09:00",
        knownTo: "2026-11-04T00:00:00Z",
      },
    },
  ];
  assert.deepEqual(stops(p), [
    oldest,
    "2026-11-04T00:00:00Z",
    earlier,
    knownAt,
  ]);
});

function conversations(): Profile {
  const p = historyPage().profile;
  const member = p.entities[0]!,
    record = p.claims[0]!;
  return {
    ...p,
    entities: [1, 2, 3, 4, 5, 6, 7].map((i) => ({
      ...member,
      entity: { ...member.entity, id: id(i + 10) },
      claims: [{ claimId: id(i + 20), isTarget: true }],
      present: [{ knownFrom: i === 1 ? knownAt : oldest }],
    })),
    claims: [1, 2, 3, 4, 5, 6, 7].map((i) => ({
      ...record,
      claim: { ...record.claim, id: id(i + 20) },
      present: [{ knownFrom: i === 1 ? knownAt : oldest }],
    })),
    topics: p.topics.map((r) => ({
      ...r,
      topic: { ...r.topic, claims: [id(24)] },
      present: [{ knownFrom: oldest }],
    })),
  };
}
void test("New conversations, selected records and pinned conversations open", () => {
  const p = conversations();
  const opened = openAt(
    p,
    knownAt,
    { kind: "claim", id: id(24) },
    new Set([id(15)]),
  );
  assert.deepEqual([...opened], [11, 14, 15].map(id));
  assert.deepEqual(
    [
      ...openAt(
        p,
        knownAt,
        { kind: "topic", id: p.topics[0]!.topic.id },
        new Set(),
      ),
    ],
    [11, 14].map(id),
  );
  assert.ok(
    openAt(p, knownAt, { kind: "entity", id: id(17) }, new Set()).has(id(17)),
  );
});
void test("Layout packs visible rows in page order, collapses to one line and sizes Claims by density", () => {
  const p = conversations();
  p.entities[2]!.claims.push({ claimId: id(22), isTarget: false });
  const open = new Set([id(12), id(13), id(14)]);
  const normal = layout(p, earlier, open, 800, "comfortable");
  assert.deepEqual(
    normal.rows.map((r) => r.entity.id),
    [12, 13, 14, 15, 16, 17].map(id),
  );
  assert.deepEqual([...normal.claimBoxes.keys()], [22, 23, 24].map(id));
  assert.equal(normal.topics.length, 1);
  const folded = normal.rows[3]!;
  assert.equal(folded.entityBox.top, folded.summaryBox.top);
  const shared = layout(p, earlier, new Set([id(13)]), 800, "compact");
  assert.equal(shared.claimBoxes.has(id(22)), false);
  const compact = layout(p, earlier, open, 800, "compact");
  assert.ok(
    compact.claimBoxes.get(id(22))!.height <
      normal.claimBoxes.get(id(22))!.height,
  );
  assert.ok(compact.height < normal.height);
  for (const boxes of [
    normal.rows.map((r) => r.entityBox),
    [...normal.claimBoxes.values()],
  ])
    boxes.forEach((b, i) => {
      if (i) assert.ok(b.top >= boxes[i - 1]!.top + boxes[i - 1]!.height);
    });
  assert.equal(
    layout(p, earlier, new Set(), 800, "comfortable").topics.length,
    0,
  );
});
void test("Applicability uses resolved absolute and relative boundaries and leaves unresolved periods unknown", () => {
  const c = historyPage().profile.claims[0]!.claim;
  const from = {
    kind: "relative",
    offsetDays: 4,
    basis: 1,
    resolvedAt: earlier,
  } as const;
  const to = {
    kind: "absolute",
    value: "November",
    basis: 1,
    resolvedAt: knownAt,
  } as const;
  assert.deepEqual(
    [oldest, earlier, knownAt].map((t) =>
      applies({ ...c, validFrom: from, validTo: to }, t),
    ),
    ["later", "inside", "ended"],
  );
  assert.equal(
    applies(
      { ...c, validFrom: { kind: "unknown" }, validTo: { kind: "unknown" } },
      knownAt,
    ),
    "unknown",
  );
  assert.equal(
    applies(
      { ...c, validFrom: { ...from, resolvedAt: undefined }, validTo: to },
      knownAt,
    ),
    "unknown",
  );
});
void test("A selection reaches the drawn records on its path, and nothing while it is not drawn itself", () => {
  const { profile } = sharedClaimPage();
  const open = layout(
    profile,
    knownAt,
    new Set([entityId, rigelId]),
    800,
    "comfortable",
  );
  const reach = (selected?: Selection, graph = open) =>
    connectedPath(graph, selected);
  const path = (entities: string[], claims: string[], topics: string[]) => ({
    entities: new Set(entities),
    claims: new Set(claims),
    topics: new Set(topics),
  });
  assert.equal(reach(), undefined);
  assert.deepEqual(
    reach({ kind: "entity", id: entityId }),
    path([entityId], [claimId], [topicId]),
  );
  // A related Claim drawn under its owner is reached with its Topic too.
  assert.deepEqual(
    reach({ kind: "entity", id: rigelId }),
    path([rigelId], [claimId, rigelClaimId], [topicId, rigelTopicId]),
  );
  assert.deepEqual(
    reach({ kind: "claim", id: claimId }),
    path([entityId, rigelId], [claimId], [topicId]),
  );
  assert.deepEqual(
    reach({ kind: "topic", id: rigelTopicId }),
    path([rigelId], [rigelClaimId], [rigelTopicId]),
  );
  // Folded, the owner keeps the shared Claim and its Topic out of the diagram.
  const folded = layout(profile, knownAt, new Set([rigelId]), 800, "compact");
  assert.deepEqual(
    reach({ kind: "entity", id: entityId }, folded),
    path([entityId], [], []),
  );
  for (const hidden of [
    { kind: "claim", id: claimId },
    { kind: "topic", id: topicId },
    { kind: "entity", id: id(99) },
  ] as const)
    assert.equal(reach(hidden, folded), undefined);
});
