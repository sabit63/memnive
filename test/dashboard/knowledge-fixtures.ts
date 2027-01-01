import type {
  ProfileHistoryOutput,
  ProfileListOutput,
  MemorySearchOutput,
} from "@memnive/contracts";

export const knownAt = "2026-11-14T00:00:00Z";
export const id = (value: number) =>
  `01234567-89ab-4000-8000-${String(value).padStart(12, "0")}`;
export const scopeId = id(1);
export const otherScope = id(2);
export const entityId = id(3);
export const topicId = id(4);
export const claimId = id(5);
export const memoryId = id(6);
export const entityRef = { kind: "entity", id: entityId, knownAt } as const;
export const topicRef = { kind: "topic", id: topicId, knownAt } as const;
export const claimRef = { kind: "claim", id: claimId, knownAt } as const;
export const memoryRef = { kind: "memory", id: memoryId } as const;
export const attributes = {
  inputId: memoryId,
  savedAt: knownAt,
  savedTimeZone: "UTC",
  speaker: "user",
};
export const entity = {
  kind: "entity",
  id: entityId,
  name: "Antares",
  knownFrom: knownAt,
  claims: [{ claimId, isTarget: true }],
  profile: { members: [entityId] },
} as const;
export const topic = {
  kind: "topic",
  id: topicId,
  title: "Observations",
  category: "semantic",
  knownFrom: knownAt,
  claims: [{ claimId, text: "Antares was observed" }],
} as const;
export const claim = {
  kind: "claim",
  id: claimId,
  text: "Antares was observed",
  position: "asserted",
  knownFrom: knownAt,
  validFrom: { kind: "unknown" },
  validTo: { kind: "unbounded" },
  evidence: [{ inputId: memoryId, startChar: 0, endChar: 7 }],
} as const;
export const excerpt = (text: string) => ({
  text,
  start: 0,
  end: text.length,
  total: text.length,
  omittedBefore: false,
  omittedAfter: false,
});
export const topicItem = {
  scopeId,
  at: knownAt,
  ref: topicRef,
  record: { kind: "topic", id: topicId, category: "semantic" },
  excerpt: excerpt(topic.title),
} as const;
export const searchPage = (
  hits: MemorySearchOutput["hits"] = [],
): MemorySearchOutput => ({
  hits,
  candidates: hits.length,
  knownAt,
  searchRoute: { lexical: true, semantic: "disabled" },
  diagnostics: [],
});
export const earlier = "2026-11-10T00:00:00Z";
export const oldest = "2026-11-01T00:00:00Z";

export function historyPage(
  overrides: Partial<NonNullable<ProfileHistoryOutput["profile"]>> = {},
) {
  const present = [{ knownFrom: knownAt }];
  return {
    knownAt,
    profile: {
      scopeId,
      ref: entityRef,
      names: [{ name: "Star catalog", period: { knownFrom: earlier } }],
      entities: [
        {
          entity: { id: entityId, name: entity.name, knownFrom: earlier },
          claims: [...entity.claims],
          present,
        },
      ],
      claims: [
        {
          claim: {
            id: claimId,
            text: claim.text,
            position: claim.position,
            validFrom: claim.validFrom,
            validTo: claim.validTo,
            knownFrom: knownAt,
            evidence: [...claim.evidence],
          },
          others: [{ id: id(7), name: "Vega", profileName: "Lyra" }],
          present,
        },
      ],
      topics: [
        {
          topic: {
            id: topicId,
            title: topic.title,
            category: topic.category,
            knownFrom: knownAt,
            claims: [claimId],
          },
          present,
        },
      ],
      ...overrides,
    },
  } satisfies ProfileHistoryOutput;
}
export function listPage(
  overrides: Partial<ProfileListOutput> = {},
): ProfileListOutput {
  return {
    knownAt,
    items: [
      {
        scopeId,
        ref: entityRef,
        name: "Star catalog",
        entityName: entity.name,
        entities: 1,
        at: knownAt,
      },
    ],
    ...overrides,
  };
}

export const rigelId = id(8);
export const rigelClaimId = id(9);
export const rigelTopicId = id(10);
/** Two Entities that share a Claim: Antares owns it under "Observations",
 *  and Rigel relates to it beside a Claim and a Topic of its own. */
export function sharedClaimPage() {
  const { profile } = historyPage();
  const present = [{ knownFrom: knownAt }];
  return historyPage({
    entities: [
      ...profile.entities,
      {
        entity: { id: rigelId, name: "Rigel", knownFrom: earlier },
        claims: [
          { claimId, isTarget: false },
          { claimId: rigelClaimId, isTarget: true },
        ],
        present,
      },
    ],
    claims: [
      ...profile.claims,
      {
        claim: {
          ...profile.claims[0]!.claim,
          id: rigelClaimId,
          text: "Rigel is blue",
        },
        others: [],
        present,
      },
    ],
    topics: [
      ...profile.topics,
      {
        topic: {
          ...profile.topics[0]!.topic,
          id: rigelTopicId,
          title: "Colors",
          claims: [rigelClaimId],
        },
        present,
      },
    ],
  });
}

/** What `memory.get` answers for a record of `sharedClaimPage`: the record of
 *  the asked kind and ID, or none when the page has no such record. */
export function sharedClaimRecord(target: unknown) {
  type Asked = { kind?: string; id?: string };
  const asked = target as Asked & { ref?: Asked };
  const { kind, id: asksFor } = asked.ref ?? asked;
  const members = { members: [entityId, rigelId] };
  const record = [
    { ...entity, profile: members },
    {
      ...entity,
      id: rigelId,
      name: "Rigel",
      claims: [
        { claimId, isTarget: false },
        { claimId: rigelClaimId, isTarget: true },
      ],
      profile: members,
    },
    claim,
    { ...claim, id: rigelClaimId, text: "Rigel is blue" },
    topic,
    {
      ...topic,
      id: rigelTopicId,
      title: "Colors",
      claims: [{ claimId: rigelClaimId, text: "Rigel is blue" }],
    },
  ].find((candidate) => candidate.kind === kind && candidate.id === asksFor);
  return record
    ? { record, scopeId, knownAt, ref: { kind, id: asksFor, knownAt } }
    : { record: null };
}
