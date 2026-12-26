import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import {
  asRecord,
  invokeValue,
  stringValue,
  type DashboardApi,
  type JsonRecord,
} from "./api.js";
import { IconButton } from "./icon-button.js";
import { PanelHeading } from "./panel-heading.js";
import { dashboardErrorMessage, stateReasonMessage } from "./read-messages.js";
import { useScopeName } from "./scope-names.js";
import {
  EmptyState,
  ErrorState,
  LoadingState,
  InfoItem,
  StatusBadge,
  capitalize,
  displayValue,
  formatBytes,
  formatDate,
  itemsValue,
} from "./view-shared.js";

type Loaded = { value?: unknown; error?: string };
function useOperation(
  api: DashboardApi,
  operation: string,
  refresh: number,
  scopeId?: string,
): Loaded {
  const [result, setResult] = useState<Loaded>({});
  useEffect(() => {
    let cancelled = false;
    const input = scopeId ? { scopeId } : {};
    void invokeValue(api, operation, input)
      .then((value) => {
        if (!cancelled) setResult({ value });
      })
      .catch((failure: unknown) => {
        if (!cancelled) setResult({ error: dashboardErrorMessage(failure) });
      });
    return () => {
      cancelled = true;
    };
  }, [api, operation, refresh, scopeId]);
  return result;
}

function RequestState({ value, error }: Loaded) {
  if (error) return <ErrorState message={error} />;
  return value === undefined ? (
    <LoadingState message="Loading Worker data…" />
  ) : null;
}

export function OverviewView({
  api,
  scopeId,
  refresh,
  children,
}: {
  readonly api: DashboardApi;
  readonly scopeId?: string;
  readonly refresh: number;
  readonly children?: ReactNode;
}) {
  const database = useOperation(api, "admin.database.status", refresh);
  const [diagnostics, setDiagnostics] = useState<Loaded>({});
  const [diagnosing, setDiagnosing] = useState(false);
  useEffect(() => {
    let cancelled = false;
    setDiagnosing(true);
    void invokeValue(api, "system.diagnose", {})
      .then((value) => {
        if (!cancelled) setDiagnostics({ value });
      })
      .catch((failure: unknown) => {
        if (!cancelled)
          setDiagnostics({ error: dashboardErrorMessage(failure) });
      })
      .finally(() => {
        if (!cancelled) setDiagnosing(false);
      });
    return () => {
      cancelled = true;
    };
  }, [api, refresh]);
  const db = asRecord(database.value);
  const diagnosis = asRecord(diagnostics.value);
  const pendingDeletions = db?.pendingScopeDeletions;
  const reported = itemsValue(diagnosis?.checks);
  // The database has its row even when the diagnostics did not check it,
  // from whichever of the two reads answered.
  const storage = asRecord(db?.storage ?? diagnosis?.storage);
  const checks =
    storage && !reported.some((check) => check.id === "database")
      ? [{ ...storage, id: "database" }, ...reported]
      : reported;
  const size = diagnosis?.sizeBytes ?? db?.sizeBytes;
  const path = db?.pathDisplay ?? diagnosis?.pathDisplay;
  return (
    <div className="overview-view">
      {children}
      <section aria-label="Diagnostics">
        <h2 className="visually-hidden">Diagnostics</h2>
        {diagnosing && (
          <LoadingState
            message="Running diagnostics"
            label="Running diagnostics"
          />
        )}
        <RequestState {...database} />
        {diagnostics.error && <ErrorState message={diagnostics.error} />}
        <table className="list data-table checks">
          <tbody>
            {[...checks]
              .sort((left, right) => checkRank(left) - checkRank(right))
              .map((check) => {
                const reason = checkReason(check, diagnosis);
                return (
                  <tr
                    key={stringValue(check.id)}
                    className={
                      ["warning", "error", "unavailable"].includes(
                        stringValue(check.state),
                      )
                        ? "bad"
                        : undefined
                    }
                  >
                    <th scope="row">{checkName(stringValue(check.id))}</th>
                    <td>
                      <StatusBadge value={check.state} />
                    </td>
                    <td className="check-note">
                      {check.id === "database" && typeof size === "number" && (
                        <span className="nowrap">{formatBytes(size)}</span>
                      )}
                      {check.id === "database" && typeof path === "string" && (
                        <code>{path}</code>
                      )}
                      {reason && <span>{stateReasonMessage(reason)}</span>}
                      {typeof check.remediationCommand === "string" && (
                        <code>{stringValue(check.remediationCommand)}</code>
                      )}
                    </td>
                  </tr>
                );
              })}
          </tbody>
        </table>
        {typeof pendingDeletions === "number" && pendingDeletions > 0 && (
          <div className="info-grid">
            <InfoItem
              label="Pending Scope deletions"
              value={pendingDeletions}
            />
          </div>
        )}
      </section>
      <ScopedWorkSummary
        key={scopeId}
        api={api}
        refresh={refresh}
        scopeId={scopeId}
      />
    </div>
  );
}

/** Diagnostics list the database and capture into it, then Vector, then AI. */
const checkOrder = ["database", "capture", "vector", "generation"];
function checkRank(check: JsonRecord) {
  const rank = checkOrder.indexOf(stringValue(check.id));
  return rank === -1 ? checkOrder.length : rank;
}

/** The database row says why the database is unavailable, not only that it is. */
function checkReason(
  check: JsonRecord,
  diagnosis: JsonRecord | undefined,
): string | undefined {
  const storage = asRecord(diagnosis?.storage)?.reason;
  if (check.id === "database" && typeof storage === "string") return storage;
  return typeof check.reason === "string" ? check.reason : undefined;
}

/** Diagnostics name AI work by the word the rest of the Dashboard uses. */
function checkName(id: string) {
  return id === "generation" ? "AI" : capitalize(id);
}

function workLabel(item: JsonRecord) {
  return item.kind === "llm"
    ? `AI · ${stringValue(item.stage)}`
    : `Vector · ${stringValue(item.subject)}`;
}

/** Work a Scope's settings do not allow is off: stopped, but not a problem. */
const notAllowed = "SCOPE_PERMISSION_REQUIRED";

type WorkState = "blocked" | "off" | "running" | "pending" | "idle";
function workState(item: JsonRecord): WorkState {
  const blocked = asRecord(item.blocked);
  if (blocked) return blocked.code === notAllowed ? "off" : "blocked";
  if (item.running) return "running";
  return asRecord(item.pending)?.count ? "pending" : "idle";
}

function sinceTime(item: JsonRecord): number {
  const time = Date.parse(stringValue(item.stateSince, ""));
  return Number.isNaN(time) ? -Infinity : time;
}

/** Which warnings the Warnings panel reads: one Work row's. */
type WarningFilter = {
  readonly scopeId: string;
  readonly work: "llm" | "vector";
  readonly stage?: string;
  readonly subject?: string;
};

function rowFilter(item: JsonRecord): WarningFilter {
  const scopeId = stringValue(item.scopeId);
  return item.kind === "llm"
    ? { scopeId, work: "llm", stage: stringValue(item.stage) }
    : { scopeId, work: "vector", subject: stringValue(item.subject) };
}

/** Leaving both kinds unselected shows all work kinds. */
type WorkKind = "vector" | "llm";
const workKinds: readonly (readonly [WorkKind, string])[] = [
  ["vector", "Vector"],
  ["llm", "AI"],
];

const workFilters = ["Blocked", "Active", "All"] as const;
type WorkFilter = (typeof workFilters)[number];

function ScopedWorkSummary({
  api,
  scopeId,
  refresh,
}: {
  readonly api: DashboardApi;
  readonly scopeId?: string;
  readonly refresh: number;
}) {
  const result = useOperation(api, "system.work", refresh, scopeId);
  const [kind, setKind] = useState<WorkKind>();
  const [filter, setFilter] = useState<WorkFilter>("Active");
  const all = itemsValue(result.value);
  const byKind = all.filter((item) => !kind || item.kind === kind);
  const groups = {
    Blocked: byKind.filter((item) => workState(item) === "blocked"),
    Active: byKind.filter((item) => !["off", "idle"].includes(workState(item))),
    All: byKind,
  };
  const items = groups[filter].sort(
    (left, right) => sinceTime(right) - sinceTime(left),
  );
  const scopeName = useScopeName();
  const [row, setRow] = useState<JsonRecord>();
  const opener = useRef<HTMLButtonElement | null>(null);
  const closeButton = useRef<HTMLButtonElement>(null);
  function close() {
    setRow(undefined);
    opener.current?.focus();
  }
  useEffect(() => {
    if (!row) return;
    closeButton.current?.focus({ preventScroll: true });
    const escape = (event: KeyboardEvent) => {
      if (event.key === "Escape") close();
    };
    document.addEventListener("keydown", escape);
    return () => document.removeEventListener("keydown", escape);
  }, [row]);
  return (
    <section aria-label="Work">
      <PanelHeading title="Work">
        <div className="button-row">
          <div className="seg" role="group" aria-label="Work">
            {workKinds.map(([value, label]) => (
              <button
                className="button"
                type="button"
                key={value}
                aria-pressed={kind === value}
                onClick={() => setKind(kind === value ? undefined : value)}
              >
                {label}
              </button>
            ))}
          </div>
          <div className="seg" role="group" aria-label="State">
            {workFilters.map((value) => (
              <button
                className="button"
                type="button"
                key={value}
                aria-pressed={filter === value}
                onClick={() => setFilter(value)}
              >
                {value}{" "}
                <span className="work-count">{groups[value].length}</span>
              </button>
            ))}
          </div>
        </div>
      </PanelHeading>
      <RequestState {...result} />
      {result.value !== undefined &&
        (items.length === 0 ? (
          <EmptyState
            title={
              !all.length || filter === "All"
                ? "No work reported"
                : filter === "Blocked"
                  ? "No problems"
                  : "No active work"
            }
          />
        ) : (
          <div className="table-wrap">
            <table className="list data-table stack-table work-table">
              <thead>
                <tr>
                  <th>State</th>
                  {!scopeId && <th>Scope</th>}
                  <th>Work</th>
                  <th className="numeric">Pending</th>
                  <th>Since</th>
                  <th>Next attempt</th>
                </tr>
              </thead>
              {items.map((item) => {
                const state = workState(item);
                const pending = asRecord(item.pending);
                return (
                  <tbody
                    key={workKey(item)}
                    data-selected={!!row && workKey(row) === workKey(item)}
                    onClick={(event) => {
                      opener.current =
                        event.currentTarget.querySelector("button");
                      setRow(item);
                    }}
                  >
                    <tr>
                      <td>
                        <button
                          type="button"
                          className="state-button"
                          aria-label="Warnings"
                          aria-description={state}
                          title="Warnings"
                        >
                          <StatusBadge value={state} />
                        </button>
                      </td>
                      {!scopeId && (
                        <td className="break">
                          {scopeName(stringValue(item.scopeId)) ??
                            "Unnamed Scope"}
                        </td>
                      )}
                      <td className="fit">{workLabel(item)}</td>
                      <td className="numeric" data-label="Pending">
                        {pending?.more ? "100+" : displayValue(pending?.count)}
                      </td>
                      <td className="nowrap" data-label="Since">
                        {formatDate(item.stateSince)}
                      </td>
                      <td className="nowrap" data-label="Next attempt">
                        {formatDate(item.nextAttemptAt)}
                      </td>
                    </tr>
                    {state === "blocked" && (
                      <tr className="work-reason">
                        <td />
                        <td colSpan={scopeId ? 4 : 5}>
                          {stateReasonMessage(
                            stringValue(asRecord(item.blocked)?.code),
                          )}
                        </td>
                      </tr>
                    )}
                  </tbody>
                );
              })}
            </table>
          </div>
        ))}
      {row && (
        <aside className="warnings" aria-label="Warnings">
          <PanelHeading title="Warnings">
            <span className="muted">
              {[workLabel(row), !scopeId && scopeName(stringValue(row.scopeId))]
                .filter(Boolean)
                .join(" · ")}
            </span>
            <IconButton
              ref={closeButton}
              icon="close"
              label="Close details"
              className="button ghost close"
              onClick={close}
            />
          </PanelHeading>
          <WorkerWarnings key={workKey(row)} api={api} row={row} />
        </aside>
      )}
    </section>
  );
}

function workKey(item: JsonRecord) {
  return `${stringValue(item.scopeId)}:${workLabel(item)}`;
}

function safeLogText(value: unknown, fallback = "—"): string {
  if (typeof value !== "string") return fallback;
  const trimmed = value.trim();
  if (trimmed.length === 0) return fallback;
  if (
    /(?:secret|token|password|credential|api.?key|private.?key)/iu.test(trimmed)
  ) {
    return "[redacted]";
  }
  const withoutEndpoints = trimmed.replace(
    /\b(?:https?|file):\/\/[^\s]+/giu,
    "[redacted endpoint]",
  );
  const withoutPaths = withoutEndpoints.replace(
    /(?:^|\s)(?:\/(?:[^/\s]+\/)+[^\s]*|[A-Za-z]:\\(?:[^\\\s]+\\)+[^\s]*)/gu,
    (match) => (match.startsWith(" ") ? " [redacted path]" : "[redacted path]"),
  );
  return withoutPaths.length > 240
    ? `${withoutPaths.slice(0, 237)}…`
    : withoutPaths;
}

function WorkerWarnings({
  api,
  row,
}: {
  readonly api: DashboardApi;
  readonly row: JsonRecord;
}) {
  const filter = useMemo(() => rowFilter(row), [row]);
  const [items, setItems] = useState<JsonRecord[]>();
  const [cursor, setCursor] = useState<string>();
  const [request, setRequest] = useState<{ cursor?: string }>({});
  const [error, setError] = useState<string>();
  const [loading, setLoading] = useState(true);
  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError(undefined);
    const { scopeId, ...input } = filter;
    void invokeValue(
      api,
      "admin.worker.logs",
      { ...input, limit: 100, ...request },
      { scopeId },
    )
      .then((value) => {
        if (cancelled) return;
        const page = asRecord(value);
        setItems((current) =>
          request.cursor
            ? [...(current ?? []), ...itemsValue(page)].slice(-100)
            : itemsValue(page),
        );
        setCursor(stringValue(page?.nextCursor, "") || request.cursor);
      })
      .catch((failure: unknown) => {
        if (!cancelled) setError(dashboardErrorMessage(failure));
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [api, filter, request]);

  return (
    <>
      {loading && <LoadingState message="Loading warnings…" />}
      {error && <ErrorState message={error} />}
      {items &&
        (items.length === 0 ? (
          <EmptyState title="No warnings" />
        ) : (
          <ul className="warning-list">
            {items.map((item, index) => (
              <li key={index}>
                <span className="muted">{formatDate(item.createdAt)}</span>
                <code>{safeLogText(item.code)}</code>
                <span>{safeLogText(item.message)}</span>
              </li>
            ))}
          </ul>
        ))}
      {cursor && (
        <div className="knowledge-pagination">
          <IconButton
            className="button secondary"
            icon="loadEarlier"
            label="Read newer warnings"
            disabled={loading}
            onClick={() => setRequest({ cursor })}
          />
        </div>
      )}
    </>
  );
}
