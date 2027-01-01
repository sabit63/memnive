import type {
  ProfileHistoryOutput,
  MemorySearchItem,
} from "@memnive/contracts";

export type Profile = NonNullable<ProfileHistoryOutput["profile"]>;
type Present = Profile["entities"][number]["present"];
type Claim = Profile["claims"][number]["claim"];
export type Density = "comfortable" | "compact";
export interface Selection {
  kind: "entity" | "claim" | "topic";
  id: string;
}

// Date.parse accounts for offsets but truncates fractional seconds to milliseconds.
export function compareTime(a: string, b: string): number {
  if (a === b) return 0;
  const fraction = (s: string) =>
    Number((s.slice(19).match(/^\.(\d+)/u)?.[1] ?? "").padEnd(9, "0"));
  return Date.parse(a) - Date.parse(b) || fraction(a) - fraction(b);
}

export function presentAt(present: Present, time: string): boolean {
  return present.some(
    ({ knownFrom, knownTo }) =>
      compareTime(knownFrom, time) <= 0 &&
      (!knownTo || compareTime(time, knownTo) < 0),
  );
}

function union(periods: Present): Present {
  const merged: Present = [];
  for (const period of [...periods].sort((a, b) =>
    compareTime(a.knownFrom, b.knownFrom),
  )) {
    const last = merged.at(-1);
    if (
      !last ||
      (last.knownTo && compareTime(last.knownTo, period.knownFrom) < 0)
    ) {
      merged.push({ ...period });
    } else if (!period.knownTo) {
      delete last.knownTo;
    } else if (last.knownTo && compareTime(last.knownTo, period.knownTo) < 0) {
      last.knownTo = period.knownTo;
    }
  }
  return merged;
}

function mergeRecords<T extends { present: Present }>(
  rows: T[],
  key: (row: T) => string,
  combine?: (a: T, b: T) => T,
) {
  const records = new Map<string, T>();
  for (const row of rows) {
    const id = key(row);
    const prior = records.get(id);
    records.set(
      id,
      prior
        ? {
            ...(combine?.(prior, row) ?? prior),
            present: union([...prior.present, ...row.present]),
          }
        : { ...row, present: union(row.present) },
    );
  }
  return [...records.values()];
}

export function merge(first: Profile, next: Profile): Profile {
  const entities = new Map(first.entities.map((row) => [row.entity.id, row]));
  for (const row of next.entities)
    if (!entities.has(row.entity.id)) entities.set(row.entity.id, row);
  return {
    ...first,
    entities: [...entities.values()],
    claims: mergeRecords([...first.claims, ...next.claims], (r) => r.claim.id),
    topics: mergeRecords(
      [...first.topics, ...next.topics],
      (r) => r.topic.id,
      (a, b) => ({
        ...a,
        topic: {
          ...a.topic,
          claims: [...new Set([...a.topic.claims, ...b.topic.claims])],
        },
      }),
    ),
    nextCursor: next.nextCursor,
  };
}

export function stops(profile: Profile): string[] {
  const times = new Set<string>();
  function add({ knownFrom, knownTo }: Present[number]) {
    times.add(knownFrom);
    if (knownTo) times.add(knownTo);
  }
  for (const group of [profile.entities, profile.claims, profile.topics]) {
    for (const row of group) row.present.forEach(add);
  }
  for (const name of profile.names) add(name.period);
  return [...times]
    .sort(compareTime)
    .filter((t, i, all) => i === 0 || compareTime(t, all[i - 1]!) !== 0);
}

export function openAt(
  profile: Profile,
  time: string,
  selected: Selection | undefined,
  pinned: ReadonlySet<string>,
  previous = stops(profile)
    .filter((t) => compareTime(t, time) < 0)
    .at(-1),
) {
  const claims = new Set<string>();
  if (selected?.kind === "topic") {
    const topic = profile.topics.find(
      (r) => r.topic.id === selected.id && presentAt(r.present, time),
    );
    topic?.topic.claims.forEach((id) => claims.add(id));
  }
  if (selected?.kind === "claim") claims.add(selected.id);
  const visibleClaims = new Set(
    profile.claims
      .filter((r) => claims.has(r.claim.id) && presentAt(r.present, time))
      .map((r) => r.claim.id),
  );
  return new Set(
    profile.entities
      .filter(
        ({ entity, present, claims: links }) =>
          presentAt(present, time) &&
          (!previous ||
            !presentAt(present, previous) ||
            pinned.has(entity.id) ||
            (selected?.kind === "entity" && selected.id === entity.id) ||
            links.some((r) => visibleClaims.has(r.claimId))),
      )
      .map((r) => r.entity.id),
  );
}

export function applies(claim: Claim, time: string) {
  const { validFrom: from, validTo: to } = claim;
  const unresolved = (b: Claim["validFrom"]) =>
    (b.kind === "absolute" || b.kind === "relative") && !b.resolvedAt;
  if (unresolved(from) || unresolved(to)) return "unknown";
  if (
    "resolvedAt" in from &&
    from.resolvedAt &&
    compareTime(time, from.resolvedAt) < 0
  )
    return "later";
  if (
    "resolvedAt" in to &&
    to.resolvedAt &&
    compareTime(time, to.resolvedAt) >= 0
  )
    return "ended";
  if (from.kind === "unknown" || to.kind === "unknown") return "unknown";
  return "inside";
}

export interface Box {
  left: number;
  top: number;
  width: number;
  height: number;
}

const diagramSizes = {
  comfortable: {
    profileHeight: 48,
    entityX: 28,
    entityWidth: 220,
    expandedHeight: 48,
    foldedHeight: 40,
    claimX: 300,
    minClaimWidth: 320,
    claimHeight: 80,
    claimGap: 8,
    topicGapX: 44,
    topicWidth: 176,
    topicHeight: 44,
    expandedGap: 16,
    foldedGap: 10,
  },
  compact: {
    profileHeight: 40,
    entityX: 30,
    entityWidth: 144,
    expandedHeight: 44,
    foldedHeight: 30,
    claimX: 218,
    minClaimWidth: 220,
    claimHeight: 30,
    claimGap: 4,
    topicGapX: 64,
    topicWidth: 172,
    topicHeight: 30,
    expandedGap: 14,
    foldedGap: 6,
  },
};

export function layout(
  profile: Profile,
  time: string,
  open: ReadonlySet<string>,
  width: number,
  density: Density,
) {
  const size = diagramSizes[density];
  const { entityX, claimX, claimHeight, claimGap } = size;
  const profileBox = {
    left: 0,
    top: 0,
    width: entityX + size.entityWidth,
    height: size.profileHeight,
  };
  const topicX = Math.max(
    claimX + size.minClaimWidth + size.topicGapX,
    width - size.topicWidth,
  );
  const claimWidth = topicX - claimX - size.topicGapX;
  const entities = profile.entities.filter((row) =>
    presentAt(row.present, time),
  );
  const claims = new Map(
    profile.claims
      .filter((row) => presentAt(row.present, time))
      .map((row) => [row.claim.id, row]),
  );
  const claimBoxes = new Map<string, Box>();
  const owned = new Set<string>();
  const firstTop = profileBox.height + size.expandedGap;
  let y = firstTop;
  const rows = entities.map((row) => {
    const expanded = open.has(row.entity.id);
    const links = row.claims.filter((link) => claims.has(link.claimId));
    // The first visible conversation owns the box, including when it is folded.
    const own = links.filter((link) => !owned.has(link.claimId));
    const stackHeight =
      own.length * claimHeight + Math.max(0, own.length - 1) * claimGap;
    const entityHeight = expanded ? size.expandedHeight : size.foldedHeight;
    const height = expanded
      ? Math.max(entityHeight, stackHeight)
      : entityHeight;
    const entityBox = {
      left: entityX,
      top: y + (height - entityHeight) / 2,
      width: size.entityWidth,
      height: entityHeight,
    };
    const summaryBox = {
      left: claimX,
      top: y,
      width: density === "comfortable" ? 140 : claimWidth,
      height: size.foldedHeight,
    };
    for (const [i, link] of own.entries()) {
      owned.add(link.claimId);
      if (!expanded) continue;
      claimBoxes.set(link.claimId, {
        left: claimX,
        top: y + (height - stackHeight) / 2 + i * (claimHeight + claimGap),
        width: claimWidth,
        height: claimHeight,
      });
    }
    y += height + (expanded ? size.expandedGap : size.foldedGap);
    return { ...row, links, entityBox, summaryBox, expanded };
  });
  let bottom = firstTop;
  const topics = profile.topics
    .filter((r) => presentAt(r.present, time))
    .flatMap(({ topic, present }) => {
      const boxes = topic.claims.flatMap((id) => claimBoxes.get(id) ?? []);
      if (!boxes.length) return [];
      return [
        {
          topic,
          present,
          center:
            boxes.reduce((sum, b) => sum + b.top + b.height / 2, 0) /
            boxes.length,
        },
      ];
    })
    .sort((a, b) => a.center - b.center)
    .map(({ topic, present, center }) => {
      const top = Math.max(bottom, center - size.topicHeight / 2);
      bottom = top + size.topicHeight + size.foldedGap;
      return {
        topic,
        present,
        box: {
          left: topicX,
          top,
          width: size.topicWidth,
          height: size.topicHeight,
        },
      };
    });
  return {
    rows,
    claims,
    claimBoxes,
    topics,
    profileBox,
    entityX,
    claimX,
    topicX,
    width: topicX + size.topicWidth,
    height: Math.max(y, bottom),
  };
}
export type Layout = ReturnType<typeof layout>;

/** The drawn records a selection reaches, by kind. */
export interface Path {
  entities: ReadonlySet<string>;
  claims: ReadonlySet<string>;
  topics: ReadonlySet<string>;
}

/**
 * What the selected record connects to among what is drawn: an Entity reaches
 * its Claims and their Topics, a Claim its Entities and its Topics, and a
 * Topic its Claims and their Entities. The profile leads to every Entity
 * reached. Nothing is reached while the selected record itself is not drawn.
 */
export function connectedPath(
  graph: Layout,
  selected: Selection | undefined,
): Path | undefined {
  if (!selected) return undefined;
  const entities = new Set<string>();
  const claims = new Set<string>();
  const topics = new Set<string>();
  const drawn = (ids: readonly string[]) =>
    ids.filter((id) => graph.claimBoxes.has(id));
  if (selected.kind === "entity") {
    const row = graph.rows.find((r) => r.entity.id === selected.id);
    if (!row) return undefined;
    entities.add(selected.id);
    for (const id of drawn(row.links.map((link) => link.claimId)))
      claims.add(id);
  } else if (selected.kind === "claim") {
    if (!graph.claimBoxes.has(selected.id)) return undefined;
    claims.add(selected.id);
  } else {
    const found = graph.topics.find((r) => r.topic.id === selected.id);
    if (!found) return undefined;
    topics.add(selected.id);
    for (const id of drawn(found.topic.claims)) claims.add(id);
  }
  if (selected.kind !== "entity")
    for (const { entity, links } of graph.rows)
      if (links.some((link) => claims.has(link.claimId)))
        entities.add(entity.id);
  if (selected.kind !== "topic")
    for (const { topic } of graph.topics)
      if (topic.claims.some((id) => claims.has(id))) topics.add(topic.id);
  return { entities, claims, topics };
}

export function recordPeriods(
  profile: Profile,
  record: { kind: string; id: string },
) {
  switch (record.kind) {
    case "entity":
      return profile.entities.find((row) => row.entity.id === record.id)
        ?.present;
    case "claim":
      return profile.claims.find((row) => row.claim.id === record.id)?.present;
    case "topic":
      return profile.topics.find((row) => row.topic.id === record.id)?.present;
    default:
      return undefined;
  }
}

export function latestRecordStop(periods: Present, times: readonly string[]) {
  for (let i = times.length - 1; i >= 0; i--) {
    const time = times[i]!;
    if (presentAt(periods, time)) return time;
  }
  return undefined;
}

export function profileRanks(
  profile: Profile | null | undefined,
  hits: readonly MemorySearchItem[],
) {
  const ranks = new Map<string, number>();
  if (profile)
    hits.forEach((hit, i) => {
      if (hit.scopeId === profile.scopeId && recordPeriods(profile, hit.ref))
        ranks.set(hit.ref.id, i + 1);
    });
  return ranks;
}

export function foldedHitCount(
  links: Layout["rows"][number]["links"],
  topics: Profile["topics"],
  time: string,
  ranks: ReadonlyMap<string, number>,
) {
  if (!ranks.size) return 0;
  const claims = new Set(links.map((link) => link.claimId));
  let count = Array.from(claims).filter((id) => ranks.has(id)).length;
  for (const { topic, present } of topics) {
    if (
      ranks.has(topic.id) &&
      presentAt(present, time) &&
      topic.claims.some((id) => claims.has(id))
    )
      count++;
  }
  return count;
}

export function hitCenter(record: MemorySearchItem["record"]) {
  if (record.kind === "entity") return record.entity.id;
  if (record.kind === "claim") return record.entities[0]?.id;
  return undefined;
}
