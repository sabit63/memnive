import { useEffect, useState } from "react";
import {
  asRecord,
  DashboardApiError,
  invokeValue,
  type DashboardApi,
  type JsonRecord,
} from "./api.js";
import { PanelHeading } from "./panel-heading.js";
import { dashboardErrorMessage } from "./read-messages.js";
import { useScopeName } from "./scope-names.js";
import { UsageChart } from "./usage-chart.js";
import {
  dayStarts,
  filterDays,
  sourceNames,
  usageGroups,
  usageRow,
  usageSeries,
  usageSum,
  usageTotals,
  type GroupBy,
  type SourceFilter,
  type UsageCounts,
  type UsageDay,
  type UsageSource,
} from "./usage-data.js";
import {
  EmptyState,
  ErrorState,
  LoadingState,
  PageHeader,
  itemsValue,
} from "./view-shared.js";

const ranges = [7, 30, 90] as const;
const groupings: readonly (readonly [GroupBy, string])[] = [
  ["type", "Type"],
  ["model", "Model"],
  ["stage", "Stage"],
  ["source", "Source"],
];
const filters: readonly (readonly [SourceFilter, string])[] = [
  ["all", "All"],
  ["scope", "Scopes"],
  ["persona", "Personas"],
];
const kinds = { scope: "Scope", persona: "Persona" } as const;
/** The counts of a row in the order of their columns. */
const columns = [
  ["calls", "Calls"],
  ["durationMs", "Duration"],
  ["inputTokens", "Input"],
  ["outputTokens", "Output"],
  ["cachedInputTokens", "Cached"],
  ["reasoningOutputTokens", "Reasoning"],
] as const;
/** The most Personas a notice names; it counts the rest. */
const namedLimit = 3;

interface Intervals {
  readonly items: JsonRecord[];
  readonly unavailablePersonaIds: string[];
}

/** Both operations number intervals relative to the bounds of each request.
 *  A reply past the Worker's size limit is read again as two halves, unless
 *  nobody waits for it any more. */
async function readIntervals(
  bounds: readonly string[],
  signal: AbortSignal,
  read: (bounds: readonly string[]) => Promise<unknown>,
): Promise<Intervals> {
  try {
    const value = asRecord(await read(bounds));
    const ids = value?.unavailablePersonaIds;
    return {
      items: itemsValue(value),
      unavailablePersonaIds: Array.isArray(ids)
        ? ids.filter((id): id is string => typeof id === "string")
        : [],
    };
  } catch (failure) {
    if (
      !(failure instanceof DashboardApiError) ||
      failure.code !== "PAYLOAD_TOO_LARGE" ||
      bounds.length < 3
    )
      throw failure;
    signal.throwIfAborted();
    const middle = Math.floor(bounds.length / 2);
    const [early, late] = await Promise.all([
      readIntervals(bounds.slice(0, middle + 1), signal, read),
      readIntervals(bounds.slice(middle), signal, read),
    ]);
    return {
      items: [
        ...early.items,
        ...late.items.map((item) => ({
          ...item,
          interval: Number(item.interval) + middle,
        })),
      ],
      unavailablePersonaIds: [
        ...new Set([
          ...early.unavailablePersonaIds,
          ...late.unavailablePersonaIds,
        ]),
      ],
    };
  }
}

/** The usage of the local Personas. A failure never takes the Scopes'
 *  numbers with it: a refusal means there are no Personas to show here, as
 *  on a remote connection, and anything else is reported beside the numbers. */
async function readPersonas(
  api: DashboardApi,
  bounds: readonly string[],
  signal: AbortSignal,
) {
  try {
    const { items, unavailablePersonaIds } = await readIntervals(
      bounds,
      signal,
      (bounds) =>
        invokeValue(
          api,
          "admin.persona.usage.intervals",
          { bounds },
          { signal },
        ),
    );
    // A Persona that any part of the period could not read is left out of
    // all of it: the halves of a read may disagree, and half a Persona's
    // usage would pass for the whole.
    const unavailable = new Set(unavailablePersonaIds);
    return {
      items: items.filter(
        (item) =>
          typeof item.personaId !== "string" ||
          !unavailable.has(item.personaId),
      ),
      unavailable: unavailablePersonaIds,
      failed: false,
    };
  } catch (error) {
    signal.throwIfAborted();
    return {
      items: [],
      unavailable: [],
      failed: !(
        error instanceof DashboardApiError &&
        (error.code === "SCOPE_DENIED" || error.code === "PERMISSION_DENIED")
      ),
    };
  }
}

/** The names of the Personas by ID. Without them a Persona shows its ID. */
async function personaNames(api: DashboardApi, signal: AbortSignal) {
  const names = new Map<string, string>();
  const inventory = await invokeValue(
    api,
    "admin.persona.inventory",
    {},
    { signal },
  ).catch(() => undefined);
  for (const item of itemsValue(asRecord(inventory)?.personas)) {
    if (typeof item.personaId === "string" && typeof item.seedName === "string")
      names.set(item.personaId, item.seedName);
  }
  return names;
}

/** Stopping the signal stops every read and keeps a reply past the size
 *  limit from being read again. */
async function readUsage(
  api: DashboardApi,
  scopeId: string | undefined,
  bounds: readonly string[],
  signal: AbortSignal,
) {
  // One Scope is read alone. Every source is the Scopes and the local
  // Personas, read side by side.
  const [scopes, personas, names] = await Promise.all([
    readIntervals(bounds, signal, (bounds) =>
      invokeValue(
        api,
        "admin.usage.intervals",
        { ...(scopeId && { scopeId }), bounds },
        // A chosen Scope also goes on the envelope, so the Worker serves the
        // read on that Scope's own connection.
        { scopeId, signal },
      ),
    ),
    scopeId ? undefined : readPersonas(api, bounds, signal),
    scopeId ? undefined : personaNames(api, signal),
  ]);
  return {
    items: [...scopes.items, ...(personas?.items ?? [])],
    names,
    unavailable: personas?.unavailable ?? [],
    personasFailed: personas?.failed ?? false,
  };
}

function Choice<T extends string | number>({
  label,
  options,
  value,
  onChange,
}: {
  readonly label: string;
  readonly options: readonly (readonly [T, string])[];
  readonly value: T;
  readonly onChange: (value: T) => void;
}) {
  return (
    <div className="seg" role="group" aria-label={label}>
      {options.map(([option, name]) => (
        <button
          className="button"
          type="button"
          key={option}
          aria-pressed={value === option}
          onClick={() => onChange(option)}
        >
          {name}
        </button>
      ))}
    </div>
  );
}

function duration(ms: number) {
  if (ms < 1000) return `${(ms / 1000).toFixed(1)}s`;
  const seconds = Math.round(ms / 1000);
  if (seconds < 60) return `${seconds}s`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m ${seconds % 60}s`;
  return `${Math.floor(minutes / 60)}h ${minutes % 60}m`;
}

/** The six numbers of a row, each under its column. A narrow window lists
 *  them after their column's name instead. */
function Counts({ of }: { readonly of: UsageCounts }) {
  return columns.map(([count, label]) => (
    <td
      key={count}
      className={of[count] === 0 ? "numeric zero" : "numeric"}
      data-label={label}
    >
      {count === "durationMs"
        ? duration(of[count])
        : of[count].toLocaleString()}
    </td>
  ));
}

export function UsageView({
  api,
  scopeId,
  refresh,
}: {
  readonly api: DashboardApi;
  /** Without a selection, include readable Scopes and local Personas. */
  readonly scopeId?: string;
  readonly refresh: number;
}) {
  const scopeName = useScopeName();
  const [range, setRange] = useState<(typeof ranges)[number]>(30);
  const [chosen, setChosen] = useState<GroupBy>("type");
  const [wanted, setWanted] = useState<SourceFilter>("all");
  const groupBy = scopeId && chosen === "source" ? "type" : chosen;
  // What the numbers on screen must be about. A result for another Scope or
  // period is never shown as this one's.
  const asked = `${scopeId ?? ""} ${range}`;
  const [result, setResult] = useState<{
    readonly asked: string;
    readonly days: readonly UsageDay[];
    readonly names?: ReadonlyMap<string, string>;
    /** The Personas whose usage could not be read and is left out. */
    readonly unavailable: readonly string[];
    /** No Persona usage could be read, for a reason worth saying. */
    readonly personasFailed: boolean;
  }>();
  const [error, setError] = useState<string>();
  const [loading, setLoading] = useState(true);
  useEffect(() => {
    let cancelled = false;
    // Another Scope, period or refresh stops the reads this one started.
    const controller = new AbortController();
    setLoading(true);
    setError(undefined);
    // Days are the viewer's: local midnight to local midnight. The Worker
    // adds up each interval between the bounds in one read.
    const starts = dayStarts(new Date(), range);
    void readUsage(
      api,
      scopeId,
      starts.map((start) => start.toISOString()),
      controller.signal,
    )
      .then(({ items, names, unavailable, personasFailed }) => {
        if (cancelled) return;
        setResult({
          asked,
          names,
          unavailable,
          personasFailed,
          days: starts.slice(0, -1).map((from, interval) => ({
            from,
            rows: items
              .filter((item) => item.interval === interval)
              .map(usageRow),
          })),
        });
      })
      .catch((failure: unknown) => {
        if (cancelled) return;
        // Numbers that could not be read again are not shown as current.
        setResult(undefined);
        setError(dashboardErrorMessage(failure));
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
      controller.abort();
    };
  }, [api, asked, range, refresh, scopeId]);

  const current = result?.asked === asked ? result : undefined;
  // Scopes and Personas can be told apart where the last read of every
  // source holds both. It decides while the next period loads, so the choice
  // stays in its place.
  const mixed =
    new Set(
      result?.days.flatMap((day) => day.rows.map((row) => row.source.kind)),
    ).size > 1;
  // The chosen kind stays chosen where a period has none of it: the numbers
  // never turn into the other kind's. One Scope has no kinds.
  const filter = scopeId ? "all" : wanted;
  const days = current && filterDays(current.days, filter);
  const persona = (personaId: string): UsageSource => ({
    kind: "persona",
    personaId,
  });
  // Every source this read knows of, whatever is shown of it, so a source
  // keeps its name from one kind to the next.
  const sourceName = sourceNames(
    [
      ...(current?.days.flatMap((day) => day.rows.map((row) => row.source)) ??
        []),
      ...(current?.unavailable.map(persona) ?? []),
    ],
    (source) =>
      source.kind === "scope"
        ? (scopeName(source.scopeId) ?? "Unnamed Scope")
        : (current?.names?.get(source.personaId) ?? source.personaId),
  );
  const unavailable = current?.unavailable ?? [];
  const notice = current?.personasFailed
    ? {
        title: "Persona usage is unavailable",
        detail: "The numbers include only Scope usage. Refresh to try again.",
      }
    : unavailable.length
      ? {
          title: "Persona usage is incomplete",
          detail: `The numbers leave out ${unavailable
            .slice(0, namedLimit)
            .map((id) => sourceName(persona(id)))
            .join(", ")}${
            unavailable.length > namedLimit
              ? ` and ${unavailable.length - namedLimit} more`
              : ""
          }: ${unavailable.length > 1 ? "their" : "its"} usage could not be read.`,
        }
      : undefined;
  const totals = days && usageTotals(days);
  const sum = totals && usageSum(totals);
  return (
    <div className="detail-stack usage-view" aria-busy={loading}>
      <PageHeader title="Usage">
        <div className="usage-controls">
          {!scopeId && (mixed || wanted !== "all") && (
            <Choice
              label="Show"
              options={filters}
              value={filter}
              onChange={setWanted}
            />
          )}
          <Choice
            label="Period"
            options={ranges.map((days) => [days, `${days} days`] as const)}
            value={range}
            onChange={setRange}
          />
        </div>
      </PageHeader>
      {error && <ErrorState message={error} />}
      {notice && (
        <p className="notice-card" role="status">
          <strong>{notice.title}</strong>
          <span>{notice.detail}</span>
        </p>
      )}
      {!days && !error && <LoadingState message="Loading usage…" />}
      {days && totals && sum && (
        <>
          <dl className="usage-stats">
            <div>
              <dt>Input tokens</dt>
              <dd>{sum.inputTokens.toLocaleString()}</dd>
            </div>
            <div>
              <dt>Output tokens</dt>
              <dd>{sum.outputTokens.toLocaleString()}</dd>
            </div>
            <div>
              <dt>Calls</dt>
              <dd>{sum.calls.toLocaleString()}</dd>
            </div>
          </dl>
          <section aria-label="Tokens per day">
            <PanelHeading title="Tokens per day" />
            <UsageChart
              days={days.map((day) => day.from)}
              series={usageSeries(
                days,
                groupBy,
                (source) => `${kinds[source.kind]} · ${sourceName(source)}`,
              )}
            >
              <Choice
                label="Group by"
                options={groupings.filter(
                  ([value]) => value !== "source" || !scopeId,
                )}
                value={groupBy}
                onChange={setChosen}
              />
            </UsageChart>
          </section>
          <section className="usage-breakdown" aria-label="Breakdown">
            <PanelHeading title="Breakdown" />
            {totals.length === 0 ? (
              <EmptyState
                title={`No ${
                  filter === "all" ? "" : `${kinds[filter]} `
                }usage recorded in the last ${range} days.`}
              />
            ) : (
              <div className="table-wrap">
                <table className="list data-table usage-table">
                  <caption className="visually-hidden">
                    Usage in the last {range} days by{" "}
                    {scopeId ? "stage and model" : "source, stage and model"}
                  </caption>
                  <thead>
                    <tr>
                      <th rowSpan={2} scope="col">
                        Stage
                      </th>
                      <th rowSpan={2} scope="col">
                        Model
                      </th>
                      {columns.slice(0, 2).map(([count, label]) => (
                        <th
                          key={count}
                          rowSpan={2}
                          scope="col"
                          className="numeric"
                        >
                          {label}
                        </th>
                      ))}
                      <th colSpan={4} scope="colgroup">
                        <span>Tokens</span>
                      </th>
                    </tr>
                    <tr>
                      {columns.slice(2).map(([count, label]) => (
                        <th key={count} scope="col" className="numeric">
                          {label}
                        </th>
                      ))}
                    </tr>
                  </thead>
                  {usageGroups(totals, sourceName).map(
                    ({ source, rows, total }) => (
                      <tbody key={JSON.stringify(source)}>
                        {!scopeId && (
                          <tr className="table-group">
                            <th colSpan={2} scope="rowgroup">
                              <span className="usage-source">
                                <span
                                  className="usage-kind"
                                  data-kind={source.kind}
                                >
                                  {kinds[source.kind]}
                                </span>{" "}
                                <span>{sourceName(source)}</span>
                              </span>
                            </th>
                            <Counts of={total} />
                          </tr>
                        )}
                        {rows.map((row) => (
                          <tr
                            key={JSON.stringify([
                              row.stage,
                              row.modelId,
                              row.completed,
                            ])}
                          >
                            <th scope="row">
                              {row.stage}
                              {!row.completed && (
                                <>
                                  {" "}
                                  <small className="incomplete">
                                    Incomplete
                                  </small>
                                </>
                              )}
                            </th>
                            <td className="nowrap">
                              <code>{row.modelId}</code>
                            </td>
                            <Counts of={row} />
                          </tr>
                        ))}
                      </tbody>
                    ),
                  )}
                  {totals.length > 1 && (
                    <tfoot>
                      <tr>
                        <th colSpan={2} scope="row">
                          Total
                        </th>
                        <Counts of={sum} />
                      </tr>
                    </tfoot>
                  )}
                </table>
              </div>
            )}
          </section>
        </>
      )}
    </div>
  );
}
