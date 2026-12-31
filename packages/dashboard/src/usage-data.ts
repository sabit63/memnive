import type { JsonRecord } from "./api.js";

export type UsageSource =
  | { readonly kind: "scope"; readonly scopeId: string }
  | { readonly kind: "persona"; readonly personaId: string };

export function sourceKey(source: UsageSource): string {
  return source.kind === "scope"
    ? `scope:${source.scopeId}`
    : `persona:${source.personaId}`;
}

/** Names sources so that no two of one kind read alike: a name that more
 *  than one of them shows is followed by the ID, as in the Scope selector.
 *  A Scope and a Persona may share a name; their kind tells them apart. */
export function sourceNames(
  sources: readonly UsageSource[],
  name: (source: UsageSource) => string,
): (source: UsageSource) => string {
  const shared = (source: UsageSource) =>
    JSON.stringify([source.kind, name(source)]);
  const counts = new Map<string, number>();
  for (const source of new Map(
    sources.map((source) => [sourceKey(source), source]),
  ).values())
    counts.set(shared(source), (counts.get(shared(source)) ?? 0) + 1);
  return (source) =>
    (counts.get(shared(source)) ?? 0) > 1
      ? `${name(source)} (${source.kind === "scope" ? source.scopeId : source.personaId})`
      : name(source);
}

/** Rows that differ only by delivery mode (batch or not) are added up. */
export interface UsageRow {
  readonly source: UsageSource;
  readonly stage: string;
  readonly modelId: string;
  readonly completed: boolean;
  readonly calls: number;
  readonly durationMs: number;
  readonly inputTokens: number;
  readonly outputTokens: number;
  readonly cachedInputTokens: number;
  readonly reasoningOutputTokens: number;
}
/** The usage of one local day, from its midnight to the next. */
export interface UsageDay {
  readonly from: Date;
  readonly rows: readonly UsageRow[];
}
export type GroupBy = "type" | "model" | "stage" | "source";
/** Which sources the numbers are about. */
export type SourceFilter = "all" | UsageSource["kind"];
/** What a row counts, and what the rows of a source add up to. */
export type UsageCounts = Pick<UsageRow, (typeof counts)[number]>;
/** The totals of one Scope or Persona. */
export interface UsageGroup {
  readonly source: UsageSource;
  readonly rows: readonly UsageRow[];
  readonly total: UsageCounts;
}

const counts = [
  "calls",
  "durationMs",
  "inputTokens",
  "outputTokens",
  "cachedInputTokens",
  "reasoningOutputTokens",
] as const;
const number = (value: unknown) => (typeof value === "number" ? value : 0);

export function usageRow(item: JsonRecord): UsageRow {
  return {
    source:
      typeof item.personaId === "string"
        ? { kind: "persona", personaId: item.personaId }
        : {
            kind: "scope",
            scopeId: typeof item.scopeId === "string" ? item.scopeId : "",
          },
    stage: typeof item.stage === "string" ? item.stage : "",
    modelId: typeof item.modelId === "string" ? item.modelId : "",
    completed: item.completed === true,
    calls: number(item.calls),
    durationMs: number(item.durationMs),
    inputTokens: number(item.inputTokens),
    outputTokens: number(item.outputTokens),
    cachedInputTokens: number(item.cachedInputTokens),
    reasoningOutputTokens: number(item.reasoningOutputTokens),
  };
}

/** The local midnights of the last `days` days, oldest first, ending with
 *  today's, then tomorrow's as the end of the last day. */
export function dayStarts(now: Date, days: number): Date[] {
  return Array.from(
    { length: days + 1 },
    (_, index) =>
      new Date(
        now.getFullYear(),
        now.getMonth(),
        now.getDate() - days + 1 + index,
      ),
  );
}

/** The rows of every day added up by source, stage, model and result. */
export function usageTotals(
  days: readonly Pick<UsageDay, "rows">[],
): UsageRow[] {
  const totals = new Map<string, UsageRow>();
  for (const row of days.flatMap((day) => day.rows)) {
    const key = JSON.stringify([
      sourceKey(row.source),
      row.stage,
      row.modelId,
      row.completed,
    ]);
    const sum = { ...(totals.get(key) ?? row) };
    if (totals.has(key)) for (const count of counts) sum[count] += row[count];
    totals.set(key, sum);
  }
  return [...totals.values()];
}

/** The days with only the rows of one kind of source. */
export function filterDays(
  days: readonly UsageDay[],
  filter: SourceFilter,
): readonly UsageDay[] {
  return filter === "all"
    ? days
    : days.map((day) => ({
        from: day.from,
        rows: day.rows.filter((row) => row.source.kind === filter),
      }));
}

export function usageSum(rows: readonly UsageCounts[]): UsageCounts {
  const sum = {
    calls: 0,
    durationMs: 0,
    inputTokens: 0,
    outputTokens: 0,
    cachedInputTokens: 0,
    reasoningOutputTokens: 0,
  };
  for (const row of rows) for (const count of counts) sum[count] += row[count];
  return sum;
}

/** The stages in the order the work runs them: a Scope's, then a Persona's.
 *  A stage this list does not know follows them. */
const stages = ["plan", "contents", "entity", "reflection", "consolidation"];
const stageRank = (stage: string) => {
  const rank = stages.indexOf(stage);
  return rank < 0 ? stages.length : rank;
};

/** Totals by source, each with what its rows add up to. Scopes come before
 *  Personas and each kind is in name order; a source's rows are in stage
 *  order, then by model, an incomplete result after the completed one. */
export function usageGroups(
  totals: readonly UsageRow[],
  sourceName: (source: UsageSource) => string,
): UsageGroup[] {
  const groups = new Map<string, { source: UsageSource; rows: UsageRow[] }>();
  for (const row of totals) {
    const key = sourceKey(row.source);
    const group = groups.get(key);
    if (group) group.rows.push(row);
    else groups.set(key, { source: row.source, rows: [row] });
  }
  return [...groups]
    .map(([key, { source, rows }]) => ({
      key,
      name: sourceName(source),
      source,
      rows: rows.sort(
        (a, b) =>
          stageRank(a.stage) - stageRank(b.stage) ||
          a.stage.localeCompare(b.stage) ||
          a.modelId.localeCompare(b.modelId) ||
          Number(b.completed) - Number(a.completed),
      ),
    }))
    .sort(
      (a, b) =>
        Number(a.source.kind === "persona") -
          Number(b.source.kind === "persona") ||
        a.name.localeCompare(b.name) ||
        a.key.localeCompare(b.key),
    )
    .map(({ source, rows }) => ({ source, rows, total: usageSum(rows) }));
}

/** The most series a chart colors; the rest are added up as "Other". */
export const seriesLimit = 8;
/** The key of the series that adds up the rest. A named series' key
 *  starts with "id:", so none can equal it. */
export const otherSeries = "other";

export interface UsageSeries {
  /** What each series is, apart from the name it shows. */
  readonly series: readonly { readonly key: string; readonly label: string }[];
  /** Tokens per day, then per series in the order of `series`. */
  readonly values: readonly (readonly number[])[];
}

/** Tokens per day, split the chosen way. Series are in name order, so one
 *  keeps its color while the others come and go. */
export function usageSeries(
  days: readonly UsageDay[],
  groupBy: GroupBy,
  sourceName: (source: UsageSource) => string,
): UsageSeries {
  if (groupBy === "type")
    return {
      series: [
        { key: "input", label: "Input" },
        { key: "output", label: "Output" },
      ],
      values: days.map((day) => [
        day.rows.reduce((sum, row) => sum + row.inputTokens, 0),
        day.rows.reduce((sum, row) => sum + row.outputTokens, 0),
      ]),
    };
  const labels = new Map<string, string>();
  const perDay = days.map((day) => {
    const sums = new Map<string, number>();
    for (const row of day.rows) {
      const id =
        groupBy === "model"
          ? row.modelId
          : groupBy === "stage"
            ? row.stage
            : sourceKey(row.source);
      if (groupBy === "source" && !labels.has(id))
        labels.set(id, sourceName(row.source));
      sums.set(id, (sums.get(id) ?? 0) + row.inputTokens + row.outputTokens);
    }
    return sums;
  });
  const totals = new Map<string, number>();
  for (const sums of perDay)
    for (const [id, value] of sums)
      totals.set(id, (totals.get(id) ?? 0) + value);
  const kept = [...totals]
    .sort(([, a], [, b]) => b - a)
    .slice(0, totals.size > seriesLimit ? seriesLimit - 1 : seriesLimit)
    .map(([id]) => ({ id, key: `id:${id}`, label: labels.get(id) ?? id }))
    .sort(
      (a, b) => a.label.localeCompare(b.label) || a.key.localeCompare(b.key),
    );
  const shown = new Set(kept.map((item) => item.id));
  const rest = totals.size - kept.length;
  return {
    // The count tells the rest apart from a series that is itself named
    // Other.
    series: [
      ...kept.map(({ key, label }) => ({ key, label })),
      ...(rest ? [{ key: otherSeries, label: `Other (${rest})` }] : []),
    ],
    values: perDay.map((sums) => {
      const values = kept.map((item) => sums.get(item.id) ?? 0);
      if (!rest) return values;
      let others = 0;
      for (const [id, value] of sums) if (!shown.has(id)) others += value;
      return [...values, others];
    }),
  };
}

/** Round axis values from zero to at or above `max`, about four steps. */
export function axisTicks(max: number): number[] {
  const rough = Math.max(max, 1) / 4;
  const power = 10 ** Math.floor(Math.log10(rough));
  const step = Math.max(
    1,
    [1, 2, 2.5, 5, 10].map((unit) => unit * power).find((s) => s >= rough)!,
  );
  const steps = Math.max(1, Math.ceil(max / step));
  return Array.from({ length: steps + 1 }, (_, index) => index * step);
}
