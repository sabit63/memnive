import type { DashboardRemoteStateV1 } from "@memnive/contracts";
import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type ReactElement,
} from "react";
import { asRecord, type DashboardApi } from "./api.js";
import { AddDevice, Devices } from "./devices-view.js";
import { useOverviewRead } from "./overview-read.js";
import { IconButton } from "./icon-button.js";
import { PanelHeading } from "./panel-heading.js";
import { dashboardErrorMessage } from "./read-messages.js";
import {
  ErrorState,
  InfoItem,
  StatusBadge,
  capitalize,
  displayValue,
} from "./view-shared.js";

export type Job = NonNullable<DashboardRemoteStateV1["job"]>;
export type Operation = Job["operation"];
export type Transfer = NonNullable<Job["transfer"]>;
type Counts = NonNullable<DashboardRemoteStateV1["pending"]>;
type Request = Parameters<DashboardApi["remote"]>[0];
type WithoutAction<T> = T extends unknown ? Omit<T, "action"> : never;
type Change = WithoutAction<Extract<Request, { action: "plan" }>>;
type Registration = WithoutAction<Extract<Request, { action: "join" }>>;
export type Destinations = NonNullable<
  Extract<Request, { action: "run" }>["destinations"]
>;
interface Details {
  readonly port?: number;
  readonly transfer?: Transfer;
}

export const operations = {
  offline: { label: "Go offline", icon: "offline", counts: "Kept unsent" },
  online: { label: "Go online", icon: "online", counts: "Sent when online" },
  leave: { label: "Leave server", icon: "leave", counts: "Discarded unsent" },
  serve: { label: "Start server", icon: "serve", counts: "" },
  unserve: { label: "Stop server", icon: "unserve", counts: "" },
  join: { label: "Join server", icon: "join", counts: "" },
} as const;

export const available: Readonly<
  Record<DashboardRemoteStateV1["mode"], readonly Operation[]>
> = {
  standalone: ["serve", "join"],
  server: ["unserve"],
  online: ["offline", "leave"],
  offline: ["online", "leave"],
};

export const running = (job: Job | undefined) =>
  job?.state === "planning" || job?.state === "running";

export const stopsWorker = (job: Job | undefined) =>
  job?.state === "running" ||
  (job?.state === "planning" &&
    (job.transfer === "memories" || job.transfer === "database"));

/** Nothing when what the change needs is still to be given. */
function change(
  operation: Operation,
  { port, transfer }: Details,
): Change | undefined {
  switch (operation) {
    case "join":
      return undefined;
    case "serve":
      return port === undefined ? undefined : { operation, port };
    case "offline":
      return transfer === "download" ? { operation, transfer } : { operation };
    case "online":
      return transfer && transfer !== "download"
        ? { operation, transfer }
        : { operation };
    default:
      return { operation };
  }
}

// Registering reloads the page, which then goes on to the way online.
const joined = "memnive-joined";

function takeJoined(): boolean {
  try {
    const found = window.sessionStorage.getItem(joined) !== null;
    window.sessionStorage.removeItem(joined);
    return found;
  } catch {
    return false;
  }
}

function saveJoined() {
  try {
    window.sessionStorage.setItem(joined, "");
  } catch {
    // The registration is kept, and Go online is one click away.
  }
}

const openedKey = "memnive-remote-job";

function readOpened(): string | undefined {
  try {
    return window.sessionStorage.getItem(openedKey) ?? undefined;
  } catch {
    return undefined;
  }
}

function saveOpened(id: string | undefined) {
  try {
    if (id === undefined) window.sessionStorage.removeItem(openedKey);
    else window.sessionStorage.setItem(openedKey, id);
  } catch {
    // The current page still knows which job it started.
  }
}

function plannedPort(job: Job | undefined): number | undefined {
  return job?.plan && "port" in job.plan ? job.plan.port : undefined;
}

export interface Remote {
  readonly state?: DashboardRemoteStateV1;
  readonly error?: string;
  /** The job this page shows. One that only waits for another page is left to it. */
  readonly job?: Job;
  /** The details changed after they were shown, and were read again. */
  readonly changed: boolean;
  /** The change whose details are being asked for. */
  readonly asking?: Operation;
  /** A request that starts a job is in flight. */
  readonly sending: boolean;
  readonly check: () => void;
  readonly start: (operation: Operation, details?: Details) => void;
  readonly join: (registration: Registration) => void;
  readonly dismiss: () => void;
  readonly run: (jobId: string, destinations?: Destinations) => void;
  readonly cancel: (jobId: string) => void;
}

/** This device's mode and the switch in progress, which the Dashboard server
 *  keeps, so a reloaded page finds it again. */
export function useRemote(api: DashboardApi): Remote {
  const [result, setResult] = useState<{
    state?: DashboardRemoteStateV1;
    error?: string;
  }>({});
  const [opened, setOpened] = useState(readOpened);
  const [changed, setChanged] = useState(false);
  const [asking, setAsking] = useState<Operation>();
  const [sending, setSending] = useState(false);
  const latest = useRef(0);
  const acting = useRef(0);
  const send = useCallback(
    async (request: Request) => {
      const sent = ++latest.current;
      try {
        const state = await api.remote(request);
        if (sent === latest.current) setResult({ state });
        return state;
      } catch (failure: unknown) {
        if (sent === latest.current)
          setResult(({ state }) => ({
            state,
            error: dashboardErrorMessage(failure),
          }));
        return undefined;
      }
    },
    [api],
  );
  // A check sent after an action can be answered before it, with the job it
  // started missing. The answer to the action is as recent.
  const check = useCallback(() => {
    if (acting.current === 0) void send({ action: "status" });
  }, [send]);
  const act = useCallback(
    async (request: Request) => {
      if (acting.current > 0 && request.action !== "cancel") return undefined;
      acting.current += 1;
      try {
        return await send(request);
      } finally {
        acting.current -= 1;
      }
    },
    [send],
  );
  const begin = useCallback(
    async (request: Request) => {
      if (acting.current > 0) return;
      setSending(true);
      try {
        const state = await act(request);
        saveOpened(state?.job?.id);
        setOpened(state?.job?.id);
        if (state?.job) setAsking(undefined);
      } finally {
        setSending(false);
      }
    },
    [act],
  );
  const plan = useCallback(
    (next: Change) => begin({ action: "plan", ...next }),
    [begin],
  );

  const resuming = useRef(false);
  useEffect(() => {
    resuming.current = takeJoined();
    check();
    window.addEventListener("focus", check);
    return () => {
      latest.current += 1;
      window.removeEventListener("focus", check);
    };
  }, [check]);
  const current = result.state?.job;
  useEffect(() => {
    if (result.state === undefined && result.error === undefined) return;
    const timer = window.setTimeout(check, running(current) ? 500 : 30_000);
    return () => window.clearTimeout(timer);
  }, [check, current, result]);
  const mode = result.state?.mode;
  const idle = current === undefined;
  useEffect(() => {
    if (mode === undefined || !resuming.current) return;
    resuming.current = false;
    if (mode === "offline" && idle) void plan({ operation: "online" });
  }, [idle, mode, plan]);

  const job =
    current &&
    (current.id === opened ||
      current.state === "running" ||
      current.state === "failed" ||
      current.state === "finished")
      ? current
      : undefined;
  const replan =
    job?.id === opened && job?.failure === "PLAN_CHANGED"
      ? job.operation
      : undefined;
  const port = plannedPort(job);
  const transfer = job?.transfer;
  useEffect(() => {
    const next = replan && change(replan, { port, transfer });
    if (!next) return;
    setChanged(true);
    void plan(next);
  }, [plan, port, replan, transfer]);

  return {
    ...result,
    job,
    changed,
    asking,
    sending,
    check,
    start: (operation, details = {}) => {
      setChanged(false);
      const next = change(operation, details);
      if (next) void plan(next);
      else setAsking(operation);
    },
    join: (registration) => {
      setChanged(false);
      saveJoined();
      void begin({ action: "join", ...registration });
    },
    dismiss: () => {
      takeJoined();
      setAsking(undefined);
    },
    run: (jobId, destinations) =>
      void act({ action: "run", jobId, destinations }),
    cancel: (jobId) => {
      takeJoined();
      void act({ action: "cancel", jobId });
    },
  };
}

export function countText(count: number, one: string, many: string): string {
  return `${count.toLocaleString()} ${count === 1 ? one : many}`;
}

export function countsText({ captures, forgets }: Counts): string {
  const parts = [
    captures && countText(captures, "capture", "captures"),
    forgets && countText(forgets, "forget", "forgets"),
  ].filter(Boolean);
  return parts.join(", ") || "None";
}

export function address({ host, port }: DashboardRemoteStateV1): string {
  return `${host?.includes(":") ? `[${host}]` : host}:${port}`;
}

const failed = ["unreachable", "rejected", "incompatible", "error"];

/** What the mark beside the mode says. A device that serves or keeps its own
 *  memory is ready, an offline one is idle, and an online one is ready only
 *  once its server is known to answer. */
function linkState(
  mode: DashboardRemoteStateV1["mode"],
  upstream: unknown,
): "ready" | "error" | "idle" {
  if (mode !== "online") return mode === "offline" ? "idle" : "ready";
  if (upstream === "connected") return "ready";
  return typeof upstream === "string" && failed.includes(upstream)
    ? "error"
    : "idle";
}

/** How this machine shares its memory, and how far it is from its server. */
export function ConnectionPanel({
  api,
  remote,
  refresh,
}: {
  readonly api: DashboardApi;
  readonly remote: Remote;
  readonly refresh: number;
}): ReactElement | null {
  const { state, error } = remote;
  const mode = state?.mode;
  const status = useOverviewRead(
    api,
    mode === "online" ? "system.status" : undefined,
    refresh,
  );
  const upstream = asRecord(asRecord(status.value)?.upstream);
  const [additions, setAdditions] = useState(0);
  if (!state)
    return error ? <ErrorState message={error} onRetry={remote.check} /> : null;
  const actions = available[state.mode];
  return (
    <section
      className="panel connection-panel"
      aria-label="Connection"
      data-mode={state.mode}
      data-link={linkState(state.mode, upstream?.state)}
    >
      <PanelHeading title={capitalize(state.mode)}>
        {actions.length > 0 && (
          <div className="button-row">
            {state.mode === "server" && (
              <AddDevice
                // A restarted Worker has forgotten the codes it gave out.
                key={String(state.job?.state === "running")}
                api={api}
                host={state.host}
                port={state.port}
                onClose={() => setAdditions((count) => count + 1)}
              />
            )}
            {actions.map((operation) => (
              <IconButton
                key={operation}
                className="button secondary"
                withLabel
                icon={operations[operation].icon}
                label={operations[operation].label}
                disabled={running(state.job)}
                onClick={() => remote.start(operation)}
              />
            ))}
          </div>
        )}
      </PanelHeading>
      {error && <ErrorState message={error} onRetry={remote.check} />}
      {state.mode !== "standalone" && (
        <div className="info-grid">
          {state.mode === "server" ? (
            <InfoItem label="Port" value={<code>{state.port}</code>} />
          ) : (
            <InfoItem label="Server" value={<code>{address(state)}</code>} />
          )}
          {state.mode === "online" && upstream && (
            <>
              <InfoItem
                label="Connection"
                value={<StatusBadge value={upstream.state} />}
              />
              <InfoItem label="Device version" value={upstream.clientVersion} />
              <InfoItem
                label="Server version"
                value={displayValue(upstream.serverVersion)}
              />
            </>
          )}
          {state.pending && (
            <InfoItem label="Unsent" value={countsText(state.pending)} />
          )}
        </div>
      )}
      {state.mode === "server" && (
        <Devices api={api} refresh={refresh + additions} />
      )}
    </section>
  );
}
