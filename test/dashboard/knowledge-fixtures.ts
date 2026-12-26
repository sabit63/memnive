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
