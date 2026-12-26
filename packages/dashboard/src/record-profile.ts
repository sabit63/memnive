import type { MemoryGetOutput, MemoryKind } from "@memnive/contracts";
import type { DashboardApi } from "./api.js";

export interface RecordId {
  kind: MemoryKind;
  id: string;
}

export async function relatedEntity(
  api: DashboardApi,
  target: RecordId,
  scopeId: string | undefined,
  knownAt: string | undefined,
  signal: AbortSignal,
) {
  const page = await api.read(
    "memory.related",
    { target, kinds: ["entity"], limit: 1, knownAt },
    scopeId,
    signal,
  );
  return page.hits[0]?.ref.id;
}

type Entity = Extract<
  NonNullable<MemoryGetOutput["record"]>,
  { kind: "entity" }
>;

/** The texts of an Entity's Claims, in the Entity's order. */
export async function entityClaims(
  api: DashboardApi,
  { id, claims }: Entity,
  scopeId: string | undefined,
  knownAt: string,
  signal: AbortSignal,
) {
  const texts = new Map<string, string>();
  let cursor: string | undefined;
  do {
    const page = await api.read(
      "memory.related",
      {
        target: { kind: "entity", id },
        kinds: ["claim"],
        limit: 100,
        knownAt,
        cursor,
      },
      scopeId,
      signal,
    );
    for (const { ref, excerpt } of page.hits)
      texts.set(ref.id, excerpt.text + (excerpt.omittedAfter ? "…" : ""));
    cursor = page.nextCursor;
  } while (cursor);
  return claims.flatMap(({ claimId }) => {
    const text = texts.get(claimId);
    return text === undefined ? [] : [{ claimId, text }];
  });
}
