import {
  Component,
  Fragment,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactElement,
  type ReactNode,
} from "react";
import {
  DashboardApi,
  invokeAllPages,
  invokeValue,
  adminResultValue,
  stringValue,
  type ConnectionState,
  type DashboardTransferV1,
  type JsonRecord,
} from "./api.js";
import { BackupsView } from "./backups-view.js";
import { ScopeView } from "./scope-view.js";
import { GraphView, type GraphTarget } from "./graph-view.js";
import { IconButton } from "./icon-button.js";
import { OverviewReads } from "./overview-read.js";
import { dashboardErrorMessage } from "./read-messages.js";
import { ScopeToolbar } from "./scope-toolbar.js";
import type { SavedProfileSearch } from "./profile-search.js";
import { SessionsView } from "./sessions-view.js";
import { RecordsView, type SavedRecords } from "./records-view.js";
import { PersonaView } from "./persona-view.js";
import { SettingsView } from "./settings-view.js";
import { UsageView } from "./usage-view.js";
import { RemoteDialog } from "./remote-dialog.js";
import { ConnectionPanel, stopsWorker, useRemote } from "./remote-view.js";
import { OverviewView } from "./worker-views.js";
import {
  PageHeader,
  ErrorState,
  capitalize,
  itemsValue,
  scopeName,
} from "./view-shared.js";
import { ScopeNamesProvider } from "./scope-names.js";

const pages = [
  { view: "overview", label: "Overview", icon: "overview" },
  { view: "scope", label: "Scope", icon: "layers" },
  { view: "sessions", label: "Sessions", icon: "conversation" },
  { view: "records", label: "Records", icon: "rows" },
  { view: "graph", label: "Graph", icon: "graph" },
  { view: "usage", label: "Usage", icon: "usage" },
  { view: "persona", label: "Persona", icon: "persona" },
  { view: "settings", label: "Settings", icon: "settings" },
  { view: "backups", label: "Backups", icon: "database" },
] as const;
type Page = (typeof pages)[number];

const connectionLabels: Record<ConnectionState, string> = {
  pending: "Connecting…",
  ready: "Connected",
  error: "Unavailable",
};

interface Route {
  readonly tab: Page;
  readonly scopeId?: string;
  readonly graph?: GraphTarget;
}

const idPattern =
  /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/u;
function scopeId(value: string | null) {
  return value && idPattern.test(value) ? value : undefined;
}

function readRoute(): Route {
  const [name, query] = window.location.hash.slice(2).split("?", 2);
  const params = new URLSearchParams(query);
  const tab = pages.find((item) => item.view === name) ?? pages[0];
  const { view } = tab;
  const scope = scopeId(params.get("scope"));
  const at = params.get("knownAt") ?? undefined;
  const knownAt = at && Number.isFinite(Date.parse(at)) ? at : undefined;
  const entity = scopeId(params.get("entity"));
  const topic = scopeId(params.get("topic"));
  const claim = scopeId(params.get("claim"));
  const graph =
    view === "graph" && entity ? { entity, topic, claim, knownAt } : undefined;
  return {
    tab,
    scopeId: scope,
    graph,
  };
}

function local(key: string): string | null {
  try {
    return window.localStorage.getItem(key);
  } catch {
    return null;
  }
}

function saveScope(id: string) {
  try {
    if (id) window.localStorage.setItem("memnive-scope", id);
    else window.localStorage.removeItem("memnive-scope");
  } catch {
    // The current selection stays usable when storage is unavailable.
  }
}

function reloadPage() {
  window.location.reload();
}

/** An export that is ready and could not be saved, kept for a retry. */
interface UnsavedExport {
  readonly scopeId: string;
  readonly scopeLabel: string;
  readonly transfer: DashboardTransferV1;
}

type ViewProps = { resetKey: string; children: ReactNode };

class ViewErrorBoundary extends Component<ViewProps, { failed: boolean }> {
  state = { failed: false };

  static getDerivedStateFromError() {
    return { failed: true };
  }

  // Reset only a failed view. Healthy views may keep state across Scopes.
  componentDidUpdate(previous: ViewProps, state: { failed: boolean }) {
    if (state.failed && previous.resetKey !== this.props.resetKey)
      this.setState({ failed: false });
  }

  render() {
    return this.state.failed ? (
      <ErrorState
        message="This view could not be displayed."
        onRetry={() => this.setState({ failed: false })}
      />
    ) : (
      this.props.children
    );
  }
}

export function App({
  dashboardApi,
  onExportDownload,
  onReload = reloadPage,
}: {
  readonly dashboardApi?: DashboardApi;
  readonly onExportDownload?: (transfer: DashboardTransferV1) => Promise<void>;
  readonly onReload?: () => void;
} = {}): ReactElement {
  const api = useMemo(() => dashboardApi ?? new DashboardApi(), [dashboardApi]);
  const [route, setRoute] = useState(readRoute);
  const { tab } = route;
  const { view } = tab;
  const [selected, setSelected] = useState(
    () => route.scopeId ?? scopeId(local("memnive-scope")) ?? "",
  );
  const [scopes, setScopes] = useState<JsonRecord[]>([]);
  const scopesById = useMemo(
    () => new Map(scopes.map((scope) => [scope.scopeId, scope])),
    [scopes],
  );
  const nameScope = useCallback(
    (id: string, label?: "pair") => {
      const item = scopesById.get(id);
      if (!item) return undefined;
      if (!item.logOf) return scopeName(item);
      const main = scopesById.get(item.logOf);
      if (main)
        return label === "pair" ? scopeName(main) : `${scopeName(main)} · Log`;
      return undefined;
    },
    [scopesById],
  );
  const [scopesLoading, setScopesLoading] = useState(true);
  const [scopeError, setScopeError] = useState<string>();
  const [connection, setConnection] = useState<ConnectionState>(
    api.connection ?? "pending",
  );
  const [version, setVersion] = useState(api.applicationVersion);
  const remote = useRemote(api);
  const switching = stopsWorker(remote.state?.job);
  const [refresh, setRefresh] = useState(0);
  const [overviewReads] = useState(() => new Set<AbortSignal>());
  const [busyAction, setBusyAction] = useState<string>();
  const [error, setError] = useState<{
    readonly message: string;
    readonly onRetry?: () => void;
  }>();
  const unsavedExport = useRef<UnsavedExport>(undefined);
  const [toast, setToast] = useState<string>();
  const [searches] = useState(() => new Map<string, SavedProfileSearch>());
  const [records] = useState(() => new Map<string, SavedRecords>());
  const main = useRef<HTMLElement>(null);
  const activeTab = useRef<HTMLButtonElement>(null);
  const previous = useRef(view);
  const selectedId = selected || undefined;
  const place = JSON.stringify([view, selected]);
  const currentPlace = useRef(place);
  currentPlace.current = place;
  useEffect(() => {
    saveScope(selected);
  }, [selected]);

  useEffect(() => {
    document.documentElement.dataset.theme = local("memnive-theme") || "dark";
    const changeRoute = () => {
      const next = readRoute();
      setRoute(next);
      if (next.scopeId) setSelected(next.scopeId);
      setError(undefined);
    };
    window.addEventListener("hashchange", changeRoute);
    return () => window.removeEventListener("hashchange", changeRoute);
  }, []);

  useEffect(() => {
    // Deep links can open a tab beyond the visible part of the bottom row.
    activeTab.current?.scrollIntoView?.({
      block: "nearest",
      inline: "nearest",
    });
    if (previous.current !== view) main.current?.focus({ preventScroll: true });
    previous.current = view;
    if (view !== "graph" && view !== "records") {
      searches.clear();
      records.clear();
    }
    // Reads wait for the switch. Too many would use up the browser's
    // connections, and the request to stop it could not be sent.
    if (view !== "overview" || switching) return;
    const reload = () => {
      if (overviewReads.size === 0) setRefresh((count) => count + 1);
    };
    const timer = window.setInterval(reload, 30_000);
    window.addEventListener("focus", reload);
    return () => {
      window.clearInterval(timer);
      window.removeEventListener("focus", reload);
    };
  }, [overviewReads, records, searches, switching, view]);

  // Another Scope or view must not offer to save this one's export.
  useEffect(
    () => () => {
      const unsaved = unsavedExport.current;
      if (!unsaved) return;
      unsavedExport.current = undefined;
      setError(undefined);
      void api.deleteStage(unsaved.transfer.stageId).catch(() => undefined);
    },
    [api, place],
  );

  useEffect(() => {
    if (!toast) return;
    const timer = window.setTimeout(() => setToast(undefined), 4000);
    return () => window.clearTimeout(timer);
  }, [toast]);

  // The heartbeat reports only failure; after one, a Worker read says
  // whether the Worker is back. A periodic check also asks while nothing is
  // known, as after a first request refused as busy. The check on opening the
  // page does not: the page's own first reads are about to tell.
  const checkConnection = useCallback(
    (periodic = false) => {
      void api
        .heartbeat()
        .then(async () => {
          setVersion(api.applicationVersion);
          const unknown = periodic && api.connection === undefined;
          if ((api.connection === "error" || unknown) && !switching)
            await api.invoke("system.status", {});
        })
        .catch(() => undefined);
    },
    [api, switching],
  );

  useEffect(() => {
    const unsubscribe = api.onConnectionChange(setConnection);
    checkConnection();
    const timer = window.setInterval(() => checkConnection(true), 30_000);
    return () => {
      unsubscribe();
      window.clearInterval(timer);
    };
  }, [api, checkConnection]);

  // The page was read from another database. Nothing of it may stay, not even
  // the Graph record in its address.
  useEffect(
    () =>
      api.onSwitched(() => {
        const { tab: current, scopeId: scope } = readRoute();
        window.history.replaceState(
          null,
          "",
          `#/${current.view}${scope ? `?scope=${scope}` : ""}`,
        );
        onReload();
      }),
    [api, onReload],
  );

  // A write under way either stops with the page or ends where its outcome is
  // no longer shown.
  useEffect(() => {
    const warn = (event: BeforeUnloadEvent) => event.preventDefault();
    const unsubscribe = api.onWriteRunning((running) => {
      if (running) window.addEventListener("beforeunload", warn);
      else window.removeEventListener("beforeunload", warn);
    });
    return () => {
      unsubscribe();
      window.removeEventListener("beforeunload", warn);
    };
  }, [api]);

  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    overviewReads.add(signal);
    setScopesLoading(true);
    setScopeError(undefined);
    void invokeAllPages(api, "admin.scope.list", { limit: 100 }, { signal })
      .then((page) => {
        if (!signal.aborted) setScopes(itemsValue(page));
      })
      .catch((failure: unknown) => {
        if (!signal.aborted) setScopeError(dashboardErrorMessage(failure));
      })
      .finally(() => {
        overviewReads.delete(signal);
        if (!signal.aborted) setScopesLoading(false);
      });
    return () => {
      overviewReads.delete(signal);
      controller.abort();
    };
  }, [api, overviewReads, refresh]);

  function select(id: string) {
    setSelected(id);
    if (route.scopeId || route.graph) window.location.hash = `/${view}`;
  }

  useEffect(() => {
    if (scopesLoading || scopeError || !selected || scopesById.has(selected))
      return;
    setSelected("");
    if (route.scopeId) {
      window.history.replaceState(null, "", `#/${view}`);
      setRoute(readRoute());
    }
  }, [route.scopeId, scopeError, scopesById, scopesLoading, selected, view]);

  const openGraph = (target: GraphTarget, scope: string) => {
    const params = new URLSearchParams({
      scope,
      entity: target.entity,
    });
    if (target.topic) params.set("topic", target.topic);
    if (target.claim) params.set("claim", target.claim);
    if (target.knownAt) params.set("knownAt", target.knownAt);
    window.location.hash = `/graph?${params}`;
  };

  const onMutation = useCallback(
    (message: string) => {
      searches.clear();
      records.clear();
      setToast(message);
      setRefresh((count) => count + 1);
    },
    [records, searches],
  );

  const dataWrite = useCallback(
    async (
      method: string,
      input: JsonRecord,
      message: string,
      expectedConfigRevision: number | "latest",
    ) => {
      setBusyAction(method);
      setError(undefined);
      try {
        const options = {
          scopeId:
            method === "admin.data.purge" || method === "admin.knowledge.delete"
              ? stringValue(input.scopeId)
              : undefined,
        };
        const response =
          expectedConfigRevision === "latest"
            ? await api.invokeWriteAtLatestRevision(method, input, options)
            : {
                result: await api.invokeWrite(method, input, {
                  ...options,
                  expectedConfigRevision,
                }),
                configRevision: expectedConfigRevision,
              };
        if (method === "admin.scope.delete") {
          const deleted = new Set([input.scopeId]);
          const logId = input.expectedLogScopeId;
          if (logId) deleted.add(logId);
          setSelected((current) => (deleted.has(current) ? "" : current));
          const linked = readRoute();
          if (linked.scopeId && deleted.has(linked.scopeId)) {
            window.history.replaceState(null, "", `#/${linked.tab.view}`);
            setRoute(readRoute());
          }
          setScopes((current) =>
            current.filter((item) => !deleted.has(item.scopeId)),
          );
        }
        if (!input.dryRun) onMutation(message);
        return {
          value: adminResultValue(response.result),
          configRevision: response.configRevision,
        };
      } catch (failure) {
        // The Worker may have applied a change before the reply was lost.
        if (!input.dryRun) setRefresh((count) => count + 1);
        throw failure;
      } finally {
        setBusyAction(undefined);
      }
    },
    [api, onMutation],
  );

  const dataRead = useCallback(
    async (
      method: string,
      input: JsonRecord,
      message?: string,
      signal?: AbortSignal,
    ) => {
      setBusyAction(method);
      setError(undefined);
      try {
        const value = await invokeValue(api, method, input, { signal });
        if (message) setToast(message);
        return value;
      } finally {
        setBusyAction(undefined);
      }
    },
    [api],
  );

  function reportDataFailure(failure: unknown) {
    setError({ message: dashboardErrorMessage(failure) });
    return undefined;
  }

  /** `ready` is an export that was made before and could not be saved. */
  async function exportData(targetId: string, ready?: UnsavedExport) {
    const scopeLabel = ready?.scopeLabel ?? nameScope(targetId) ?? targetId;
    setBusyAction("admin.data.export");
    setError(undefined);
    let transfer = ready?.transfer;
    let onRetry: (() => void) | undefined;
    const unsaved = unsavedExport.current;
    unsavedExport.current = undefined;
    try {
      if (unsaved && unsaved !== ready)
        await api.deleteStage(unsaved.transfer.stageId).catch(() => undefined);
      transfer ??= (
        await api.invokeTransferAction(
          "admin.data.export",
          { scopeId: targetId },
          targetId,
          { kind: "export" },
        )
      ).transfer;
      if (!transfer) throw new Error("Export transfer response is invalid.");
      if (onExportDownload) {
        try {
          await onExportDownload(transfer);
        } catch (failure: unknown) {
          // Whoever has moved on is told, but the export is not kept.
          if (currentPlace.current === place) {
            const unsaved = { scopeId: targetId, scopeLabel, transfer };
            unsavedExport.current = unsaved;
            onRetry = () => void exportData(unsaved.scopeId, unsaved);
            transfer = undefined;
          }
          throw new Error(`${scopeLabel}: ${dashboardErrorMessage(failure)}`, {
            cause: failure,
          });
        }
      } else {
        const anchor = document.createElement("a");
        anchor.href = await api.downloadStage(transfer);
        anchor.download = `memnive-${targetId}.jsonl`;
        anchor.click();
        // GET consumes the stage when the browser starts the download.
        transfer = undefined;
      }
    } catch (failure: unknown) {
      setError({ message: dashboardErrorMessage(failure), onRetry });
    } finally {
      if (transfer)
        await api.deleteStage(transfer.stageId).catch(() => undefined);
      setBusyAction(undefined);
    }
  }

  const reload = () => setRefresh((count) => count + 1);
  const selectedDetail = view === "scope" && scopesById.has(selected);
  return (
    <div className="dashboard-shell">
      <a
        className="skip-link"
        href="#main-content"
        onClick={(event) => {
          event.preventDefault();
          main.current?.focus();
        }}
      >
        Skip to main content
      </a>
      <aside className="dashboard-sidebar">
        <div className="brand">
          <img className="brand-mark" src="assets/icon.png" alt="" />
          <span>MEMNIVE</span>
          {version && <span className="brand-version">v{version}</span>}
        </div>
        <ScopeToolbar
          selectedScopeId={selected}
          scopes={scopes}
          scopesLoading={scopesLoading}
          onScopeChange={select}
        />
        <nav className="nav-list" aria-label="Dashboard sections">
          {pages.map((item) => (
            <Fragment key={item.label}>
              {item.view === "persona" && (
                <span className="nav-group" aria-hidden="true">
                  System
                </span>
              )}
              <IconButton
                ref={item === tab ? activeTab : undefined}
                className="nav-button"
                icon={item.icon}
                label={item.label}
                withLabel
                data-view={item.view}
                aria-current={item === tab ? "page" : undefined}
                onClick={() => {
                  window.location.hash = `/${item.view}`;
                }}
              />
            </Fragment>
          ))}
        </nav>
        <div className="connection-bar">
          <span
            id="connection"
            className="connection-status"
            data-state={connection}
            data-mode={remote.state?.mode}
            aria-live="polite"
          >
            <span className="status-dot" aria-hidden="true" />
            {remote.state && connection !== "pending"
              ? capitalize(remote.state.mode)
              : connectionLabels[connection]}
            {remote.state &&
              connection === "error" &&
              ` · ${connectionLabels.error}`}
          </span>
          <IconButton
            icon="refresh"
            label="Refresh"
            className="button ghost"
            onClick={() => {
              checkConnection();
              remote.check();
              reload();
            }}
          />
        </div>
      </aside>
      <main
        ref={main}
        id="main-content"
        className={`dashboard-main page${selectedDetail ? " narrow" : ""}`}
        data-view={view}
        tabIndex={-1}
        aria-labelledby="page-title"
      >
        <ScopeNamesProvider value={nameScope}>
          {!["usage", "graph", "sessions", "records", "persona"].includes(
            view,
          ) && (
            <PageHeader title={tab.label} hidden={selectedDetail}>
              {view === "backups" && (
                <IconButton
                  icon="databasePlus"
                  className="button"
                  withLabel
                  label="Create manual backup"
                  disabled={!!busyAction}
                  onClick={() =>
                    void dataWrite(
                      "admin.backup.create",
                      { kind: "manual" },
                      "Manual backup created.",
                      "latest",
                    ).catch(reportDataFailure)
                  }
                />
              )}
            </PageHeader>
          )}
          {toast && (
            <div className="toast" role="status">
              {toast}
            </div>
          )}
          <section id="view">
            {error && <ErrorState {...error} />}
            {view !== "scope" && scopeError && (
              <ErrorState message={scopeError} onRetry={reload} />
            )}
            <ViewErrorBoundary
              resetKey={JSON.stringify([view, selected, route.graph])}
            >
              {view === "overview" && (
                <OverviewReads.Provider value={overviewReads}>
                  <OverviewView
                    api={api}
                    scopeId={selectedId}
                    refresh={refresh}
                  >
                    <ConnectionPanel
                      api={api}
                      remote={remote}
                      refresh={refresh}
                    />
                  </OverviewView>
                </OverviewReads.Provider>
              )}
              {view === "graph" && (
                <GraphView
                  api={api}
                  scopeId={selectedId}
                  key={JSON.stringify([selected, route.graph])}
                  saved={searches.get(selected)}
                  onSave={(value) => {
                    if (value) searches.set(selected, value);
                    else searches.delete(selected);
                  }}
                  target={route.graph}
                  refresh={refresh}
                />
              )}
              {view === "sessions" && (
                <SessionsView
                  key={JSON.stringify([selected, refresh])}
                  api={api}
                  scopeId={selectedId}
                />
              )}
              {view === "records" && (
                <RecordsView
                  api={api}
                  scopeId={selectedId}
                  key={selected}
                  refresh={refresh}
                  saved={records.get(selected)}
                  onSave={(value) => records.set(selected, value)}
                  onOpenGraph={openGraph}
                />
              )}
              {view === "usage" && (
                <UsageView api={api} scopeId={selectedId} refresh={refresh} />
              )}
              {/* A terminal cannot open what the page reads elsewhere: without
                knowing which this device is, the page shows nothing of it. */}
              {view === "persona" &&
                (remote.state ? (
                  <PersonaView
                    api={api}
                    scopes={scopes}
                    refresh={refresh}
                    terminal={remote.state.mode === "online"}
                  />
                ) : (
                  remote.error && (
                    <>
                      <PageHeader title="Persona" />
                      <ErrorState message={remote.error} />
                    </>
                  )
                ))}
              {view === "settings" && (
                <SettingsView
                  api={api}
                  refresh={refresh}
                  onMutation={onMutation}
                />
              )}
              {view === "backups" && (
                <BackupsView
                  api={api}
                  refresh={refresh}
                  busy={!!busyAction}
                  onRetry={reload}
                  onDataAction={(...args) =>
                    dataWrite(...args).catch(reportDataFailure)
                  }
                />
              )}
              {view === "scope" && (
                <ScopeView
                  api={api}
                  refresh={refresh}
                  scopes={scopes}
                  selected={selected}
                  scopesLoading={scopesLoading}
                  scopeError={scopeError}
                  onSelect={select}
                  onRetry={reload}
                  onMutation={onMutation}
                  busyAction={busyAction}
                  onExport={(id) => exportData(id)}
                  onWrite={dataWrite}
                  onRead={dataRead}
                />
              )}
            </ViewErrorBoundary>
          </section>
        </ScopeNamesProvider>
      </main>
      <RemoteDialog remote={remote} />
    </div>
  );
}
