import {
  adminOperationSchemas,
  type AdminOperationOutput,
} from "@memnive/contracts";
import { Fragment, useEffect, useRef, useState, type ReactNode } from "react";
import {
  adminResultValue,
  asRecord,
  invokeAllPages,
  invokeValue,
  stringValue,
  type DashboardApi,
  type JsonRecord,
} from "./api.js";
import { EntityRejudge } from "./entity-rejudge.js";
import { HistoryImport } from "./history-import.js";
import { IconButton } from "./icon-button.js";
import { KnowledgeRebuild } from "./knowledge-rebuild.js";
import { ModelDialog } from "./model-dialog.js";
import { PanelHeading } from "./panel-heading.js";
import { dashboardErrorMessage } from "./read-messages.js";
import { ScopeDeletionPanel } from "./scope-deletion-panel.js";
import {
  EmptyState,
  ErrorState,
  InfoItem,
  LoadingState,
  deletionPhrase,
  itemsValue,
  numberValue,
  scopeName,
  scopeOptionValue,
  scopePairs,
  scopePaths,
  type DataWrite,
  type ScopePath,
} from "./view-shared.js";

type Pair = ReturnType<typeof scopePairs>[number];
const parts = ["Knowledge", "Log"] as const;
const permissions = [
  ["allowEmbedding", "Vector"],
  ["allowGeneration", "AI"],
] as const;
/** Only a log receives conversations, so only it can save them. */
const partPermissions = {
  Knowledge: permissions,
  Log: [["allowCapture", "Capture"], ...permissions],
} as const;
type Actions = {
  busyAction?: string;
  onExport: (id: string) => Promise<void>;
  onWrite: DataWrite;
  onRead: (
    method: string,
    params: JsonRecord,
    /** Announced once the reply arrives, before the caller has checked it. */
    message?: string,
    signal?: AbortSignal,
  ) => Promise<unknown>;
};
type Props = Actions & {
  api: DashboardApi;
  scopes: readonly JsonRecord[];
  scopesLoading: boolean;
  scopeError?: string;
  refresh: number;
  selected: string;
  onSelect: (id: string) => void;
  onRetry: () => void;
  onMutation: (message: string) => void;
};

export function ScopeView({
  api,
  scopes,
  scopesLoading,
  scopeError,
  refresh,
  selected,
  onSelect,
  onRetry,
  onMutation,
  ...actions
}: Props) {
  const [reads, setReads] = useState(0);
  const [settings, setSettings] = useState<{
    api: DashboardApi;
    refresh: number;
    reads: number;
    revision: number;
    model: string | null;
  }>();
  const [outdated, setOutdated] = useState<JsonRecord[] | null>();
  const [readError, setReadError] = useState<string>();
  const [writeError, setWriteError] = useState<{
    scopeId: string;
    message: string;
  }>();
  const [saving, setSaving] = useState(false);
  const [deleteOpen, setDeleteOpen] = useState(false);
  const panel = useRef<HTMLElement>(null);
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    const load = async () => {
      const config = asRecord(
        await invokeValue(
          api,
          "admin.config.get",
          { key: "revision" },
          { signal },
        ),
      );
      if (signal.aborted) return;
      const revision = config?.value;
      if (typeof revision !== "number" || !Number.isSafeInteger(revision))
        throw new Error("Current configuration revision is unavailable.");
      const providers = await invokeAllPages(
        api,
        "admin.provider.list",
        {},
        { signal },
      );
      const current = asRecord(providers.selection)?.generation;
      const model =
        stringValue(
          itemsValue(providers).find(
            (item) => item.kind === "generation" && item.providerId === current,
          )?.model,
          "",
        ) || null;
      if (signal.aborted) return;
      setSettings({ api, refresh, reads, revision, model });
      setReadError(undefined);
      setOutdated(undefined);
      const counts = await invokeValue(
        api,
        "admin.knowledge.outdated",
        {},
        { signal },
      ).then(itemsValue, () => null);
      if (!signal.aborted) setOutdated(counts);
    };
    void load().catch((failure: unknown) => {
      if (!signal.aborted) setReadError(dashboardErrorMessage(failure));
    });
    return () => {
      controller.abort();
    };
  }, [api, refresh, reads]);

  const revision =
    settings?.api === api &&
    settings.refresh === refresh &&
    settings.reads === reads &&
    !scopesLoading &&
    !scopeError &&
    !saving &&
    !actions.busyAction
      ? settings.revision
      : undefined;
  const counts = new Map(outdated?.map((item) => [item.scopeId, item]));
  function conversations(scope: JsonRecord) {
    if (!outdated) return "—";
    const count = asRecord(counts.get(scope.scopeId)?.conversations);
    return `${numberValue(count?.count, 0).toLocaleString()}${count?.more === true ? "+" : ""}`;
  }
  function entities(scope: JsonRecord) {
    if (!outdated) return "—";
    return numberValue(counts.get(scope.scopeId)?.entities, 0).toLocaleString();
  }
  async function updateScope(id: string, change: JsonRecord) {
    if (revision === undefined) return;
    setSaving(true);
    setWriteError(undefined);
    try {
      await api.invokeWrite(
        "admin.scope.update",
        { scopeId: id, ...change },
        { expectedConfigRevision: revision },
      );
      onMutation("Scope permissions saved.");
    } catch (error) {
      setWriteError({
        scopeId: selected,
        message: dashboardErrorMessage(error),
      });
      onRetry();
    } finally {
      setSaving(false);
    }
  }

  const pairs = scopePairs(scopes);
  const pair = pairs.find(
    ({ main, log }) => main.scopeId === selected || log?.scopeId === selected,
  );
  const write: DataWrite = (...args) => {
    setWriteError(undefined);
    return actions.onWrite(...args);
  };
  const report = (error: unknown) => {
    setWriteError({ scopeId: selected, message: dashboardErrorMessage(error) });
    return undefined;
  };
  const reloadSettings = () => setReads((n) => n + 1);
  const busy = saving || !!actions.busyAction;
  const knowledge = (scope: JsonRecord, part: string) => ({
    api,
    scopeId: stringValue(scope.scopeId),
    name: pair?.log ? `${scopeName(pair.main)} · ${part}` : scopeName(scope),
    model: settings?.model ?? null,
    revision,
    onRefreshSettings: reloadSettings,
    onMutation,
  });
  function row(
    label: string,
    cell: (scope: JsonRecord, part: string) => ReactNode,
  ) {
    if (!pair) return null;
    return (
      <tr key={label}>
        <th scope="row">{label}</th>
        {[pair.main, pair.log].map(
          (scope, index) =>
            scope && (
              <td key={stringValue(scope.scopeId)}>
                {cell(scope, parts[index]!)}
              </td>
            ),
        )}
      </tr>
    );
  }
  function permission(
    field: string,
    name: string,
    scope: JsonRecord,
    part: string,
  ) {
    if (!pair) return null;
    return (
      <input
        type="checkbox"
        role="switch"
        className="switch"
        checked={scope[field] === true}
        disabled={revision === undefined}
        aria-label={`Allow ${name} for ${scopeOptionValue(pair.main, pair.log)}${pair.log ? ` · ${part}` : ""}`}
        onChange={(event) =>
          void updateScope(stringValue(scope.scopeId), {
            [field]: event.target.checked,
          })
        }
      />
    );
  }
  return (
    <section aria-label="Scopes" ref={panel} tabIndex={-1}>
      {scopeError && <ErrorState message={scopeError} onRetry={onRetry} />}
      {readError && <ErrorState message={readError} onRetry={reloadSettings} />}
      {writeError && (!selected || writeError.scopeId === selected) && (
        <ErrorState message={writeError.message} />
      )}
      {outdated === null && (
        <ErrorState
          message="The knowledge made with another model could not be counted."
          onRetry={reloadSettings}
        />
      )}
      {pair ? (
        <Fragment key={stringValue(pair.main.scopeId)}>
          <header className="page-header scope-title">
            <h2>{scopeName(pair.main)}</h2>
            <ScopePaths paths={scopePaths(pair.main, pair.log)} />
          </header>
          <table className="matrix">
            <thead>
              <tr>
                <th />
                <th scope="col">Knowledge</th>
                {pair.log && <th scope="col">Log</th>}
              </tr>
            </thead>
            <tbody>
              {(pair.log ? partPermissions.Log : permissions).map(
                ([field, name]) =>
                  row(
                    name,
                    (scope, part) =>
                      (field !== "allowCapture" || scope === pair.log) &&
                      permission(field, name, scope, part),
                  ),
              )}
            </tbody>
            <tbody>
              {row("Outdated", (scope, part) => (
                <KnowledgeRebuild
                  {...knowledge(scope, part)}
                  count={conversations(scope)}
                />
              ))}
              {row("Entities", (scope, part) => (
                <EntityRejudge
                  {...knowledge(scope, part)}
                  count={entities(scope)}
                  scopesPanel={panel}
                />
              ))}
              {row("Export", (scope) => (
                <IconButton
                  className="button secondary"
                  icon="download"
                  label="Download export"
                  disabled={busy}
                  onClick={() =>
                    void actions.onExport(stringValue(scope.scopeId))
                  }
                />
              ))}
              {pair.log &&
                row(
                  "Import",
                  (scope) =>
                    scope === pair.log && (
                      <HistoryImport
                        scopeId={stringValue(scope.scopeId)}
                        busyAction={
                          saving ? "admin.scope.update" : actions.busyAction
                        }
                        onScan={(signal) =>
                          actions.onRead(
                            "admin.history.scan",
                            { version: 3 },
                            "History scan complete.",
                            signal,
                          )
                        }
                        onImport={async (mappings, revision) =>
                          (
                            await write(
                              "admin.history.import",
                              {
                                version: 3,
                                mappings,
                                expectedConfigRevision: revision,
                              },
                              "History import complete.",
                              revision,
                            )
                          )?.value
                        }
                      />
                    ),
                )}
            </tbody>
          </table>
          <details
            className="disclosure scope-delete"
            onToggle={(event) => setDeleteOpen(event.currentTarget.open)}
          >
            <summary>Delete</summary>
            <table className="matrix">
              <tbody>
                {row("Delete data", (scope) => (
                  <DeleteData
                    // A new name discards what was previewed and typed.
                    key={stringValue(scope.name, "")}
                    api={api}
                    id={stringValue(scope.scopeId)}
                    scopeName={stringValue(scope.name, "")}
                    log={scope === pair.log}
                    name={deletionName(pair, scope)}
                    revision={revision}
                    busy={busy}
                    onWrite={(...args) => write(...args).catch(report)}
                  />
                ))}
                <tr>
                  <th scope="row">Delete scope</th>
                  <td colSpan={pair.log ? 2 : 1}>
                    <ScopeDeletionPanel
                      scopeId={stringValue(pair.main.scopeId)}
                      open={deleteOpen}
                      busy={busy}
                      onRead={(method, params, signal) => {
                        setWriteError(undefined);
                        return actions.onRead(
                          method,
                          params,
                          undefined,
                          signal,
                        );
                      }}
                      onDelete={write}
                    />
                  </td>
                </tr>
              </tbody>
            </table>
          </details>
        </Fragment>
      ) : pairs.length ? (
        <ScopeList
          pairs={pairs}
          conversations={conversations}
          onSelect={onSelect}
        />
      ) : scopesLoading ? (
        <LoadingState message="Loading scope…" />
      ) : (
        !scopeError && <EmptyState title="No Scopes listed" />
      )}
    </section>
  );
}

function ScopeList({
  pairs,
  conversations,
  onSelect,
}: {
  pairs: Pair[];
  conversations: (scope: JsonRecord) => string;
  onSelect: (id: string) => void;
}) {
  return (
    <div className="table-wrap">
      <table className="list data-table stack-table scope-list">
        <colgroup>
          <col />
        </colgroup>
        {parts.map((part) => (
          <colgroup key={part}>
            {part === "Log" && <col className="capture-column" />}
            <col className="vector-column" />
            <col className="ai-column" />
            <col className="outdated-column" />
          </colgroup>
        ))}
        <colgroup>
          <col className="arrow-column" />
        </colgroup>
        <thead>
          <tr>
            <th rowSpan={2}>Scope</th>
            {parts.map((part) => (
              <th
                colSpan={partPermissions[part].length + 1}
                scope="colgroup"
                key={part}
              >
                {part}
              </th>
            ))}
            <th rowSpan={2} />
          </tr>
          <tr>
            {parts.map((part) => (
              <Fragment key={part}>
                {partPermissions[part].map(([field, label]) => (
                  <th key={field}>{label}</th>
                ))}
                <th className="numeric">Outdated</th>
              </Fragment>
            ))}
          </tr>
        </thead>
        <tbody>
          {pairs.map(({ main, log }) => {
            const id = stringValue(main.scopeId);
            const path = scopePaths(main, log)[0];
            return (
              <tr key={id} onClick={() => onSelect(id)}>
                <td>
                  <button className="row-link" type="button">
                    {scopeName(main)}
                  </button>
                  <small>
                    {path?.device && `${path.device} · `}
                    <code>{path?.path}</code>
                  </small>
                </td>
                {parts.map((part, index) => {
                  const scope = index === 0 ? main : log;
                  const count = scope ? conversations(scope) : "—";
                  return (
                    <Fragment key={part}>
                      {partPermissions[part].map(([field, label], column) => (
                        <td
                          key={field}
                          data-part={column === 0 ? part : undefined}
                          data-label={label}
                        >
                          {scope ? (
                            <span
                              className="permission-dot"
                              data-on={scope[field] === true}
                            >
                              <span className="visually-hidden">
                                {scope[field] === true ? "On" : "Off"}
                              </span>
                            </span>
                          ) : (
                            "—"
                          )}
                        </td>
                      ))}
                      <td
                        data-label="Outdated"
                        className={count === "0" ? "numeric zero" : "numeric"}
                      >
                        {count}
                      </td>
                    </Fragment>
                  );
                })}
                <td className="row-action" aria-hidden="true">
                  ›
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}

/** The paths on this device, then those on each other device under its name. */
function ScopePaths({ paths }: { paths: readonly ScopePath[] }) {
  return [...new Set(paths.map(({ device }) => device))].map((device) => (
    <section key={device ?? ""} aria-label={device ?? "This device"}>
      {device && <h3>{device}</h3>}
      <ul>
        {paths
          .filter((item) => item.device === device)
          .map(({ path }, index) => (
            <li key={index}>
              <code>{path}</code>
            </li>
          ))}
      </ul>
    </section>
  ));
}

/** How a deletion names the column it empties. */
function deletionName(pair: Pair, scope: JsonRecord) {
  return scope === pair.log
    ? `${scopeName(pair.main)} · Log`
    : scopeOptionValue(pair.main, pair.log);
}

/** Empties the Scope, or deletes only its knowledge and keeps its sessions.
 *  The Worker then turns AI off for the Scope, so nothing is made again until
 *  it is allowed. */
function DeleteData({
  api,
  id,
  scopeName,
  log,
  name,
  revision,
  busy,
  onWrite,
}: {
  api: DashboardApi;
  id: string;
  /** The Scope's own name as stored, which confirms that its records go. */
  scopeName: string;
  log: boolean;
  /** How the messages name what is deleted. */
  name: string;
  revision?: number;
  busy: boolean;
  onWrite: DataWrite;
}) {
  const [asked, setAsked] = useState<number>();
  // Nothing is chosen at first: neither can be taken back.
  const [target, setTarget] = useState<"knowledge" | "records">();
  const [preview, setPreview] =
    useState<AdminOperationOutput<"admin.data.purge">>();
  const [error, setError] = useState<string>();
  const [confirmation, setConfirmation] = useState("");
  const reading = useRef<AbortController>(undefined);
  // `busy` stops a second click only after the next render.
  const removing = useRef(false);
  useEffect(() => () => reading.current?.abort(), []);
  const phrase = deletionPhrase(scopeName, id);
  const ready =
    target === "knowledge" ||
    (target === "records" && !!preview && confirmation === phrase.text);
  function reset() {
    reading.current?.abort();
    setPreview(undefined);
    setError(undefined);
    setConfirmation("");
  }
  function close() {
    reset();
    setAsked(undefined);
  }
  async function showPreview(expectedConfigRevision: number) {
    reset();
    const method = "admin.data.purge";
    const controller = new AbortController();
    const { signal } = controller;
    reading.current = controller;
    try {
      const result = await api.invokeWrite(
        method,
        {
          scopeId: id,
          confirmedScopeId: id,
          dryRun: true,
          // The Worker counts the records of a period only, and takes a
          // period only for a log. One without bounds covers every record.
          ...(log && { period: {} }),
        },
        { scopeId: id, scopeScoped: true, expectedConfigRevision, signal },
      );
      if (signal.aborted) return;
      const { data } = adminOperationSchemas[method].output.safeParse(
        adminResultValue(result),
      );
      if (data?.scopeId !== id || data.status !== "planned")
        throw new Error(
          "The deletion preview is invalid. Nothing was deleted. Try again.",
        );
      setPreview(data);
    } catch (failure: unknown) {
      if (!signal.aborted) setError(dashboardErrorMessage(failure));
    }
  }
  async function remove() {
    if (asked === undefined || !ready || removing.current) return;
    removing.current = true;
    try {
      if (target === "records")
        await onWrite(
          "admin.data.purge",
          { scopeId: id, confirmedScopeId: id, confirmedName: scopeName },
          `Data in ${name} deleted.`,
          asked,
        );
      else
        await onWrite(
          "admin.knowledge.delete",
          { scopeId: id },
          `Knowledge in ${name} deleted. AI is off.`,
          asked,
        );
      close();
    } finally {
      removing.current = false;
    }
  }
  return (
    <>
      <IconButton
        className="button danger"
        icon="trash"
        label="Delete selected Scope data"
        disabled={busy || revision === undefined}
        onClick={() => {
          setTarget(undefined);
          setAsked(revision);
        }}
      />
      {asked !== undefined && (
        <ModelDialog
          label="Delete selected Scope data?"
          busy={busy}
          onClose={close}
        >
          <PanelHeading title="Delete selected Scope data?" />
          <p>Deletes from {name}. The Scope and its backups are kept.</p>
          <p>Conversations saved in persona memory are kept.</p>
          <div className="knowledge-legend">
            {(
              [
                ["knowledge", "Knowledge only"],
                ["records", "All records"],
              ] as const
            ).map(([value, label]) => (
              <label className="knowledge-checkbox" key={value}>
                <input
                  type="radio"
                  name="delete-target"
                  checked={target === value}
                  disabled={busy}
                  onChange={() => {
                    setTarget(value);
                    if (value === "records") void showPreview(asked);
                    else reset();
                  }}
                />
                {label}
              </label>
            ))}
          </div>
          {target === "records" &&
            (error ? (
              <ErrorState
                message={error}
                onRetry={() => void showPreview(asked)}
              />
            ) : !preview ? (
              <LoadingState message="Counting records…" />
            ) : (
              <div className="detail-stack" aria-label="Deletion preview">
                <div className="info-grid compact">
                  <InfoItem
                    label="Records"
                    value={
                      preview.recordCount?.toLocaleString() ?? "Not counted"
                    }
                  />
                </div>
                {preview.recordCount === undefined && (
                  <p className="summary-note">
                    The Worker does not count the records of this Scope before
                    it deletes them all.
                  </p>
                )}
                <label className="field">
                  <span className="persona-text">
                    Type {phrase.prompt} to confirm deletion
                  </span>
                  <input
                    value={confirmation}
                    autoComplete="off"
                    disabled={busy}
                    onChange={(event) => setConfirmation(event.target.value)}
                  />
                </label>
              </div>
            ))}
          <div className="button-row dialog-actions">
            <IconButton
              className="button danger"
              withLabel
              icon="trash"
              label="Delete"
              disabled={busy || !ready}
              onClick={() => void remove()}
            />
          </div>
        </ModelDialog>
      )}
    </>
  );
}
