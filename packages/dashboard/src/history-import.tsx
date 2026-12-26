import {
  adminOperationSchemas,
  type AdminOperationOutput,
} from "@memnive/contracts";
import { useEffect, useRef, useState } from "react";
import { DashboardApiError } from "./api.js";
import { IconButton } from "./icon-button.js";
import { ModelDialog } from "./model-dialog.js";
import { PanelHeading } from "./panel-heading.js";
import { dashboardErrorMessage } from "./read-messages.js";
import { useScopeName } from "./scope-names.js";
import { EmptyState, LoadingState, ErrorState } from "./view-shared.js";

type Scan = AdminOperationOutput<"admin.history.scan">;
type ImportResult = AdminOperationOutput<"admin.history.import">;
type Mappings = Record<string, string | null>;
type State =
  | { kind: "initial" }
  | { kind: "review"; scan: Scan }
  | { kind: "done"; result: ImportResult }
  | { kind: "error"; message: string };

function counted(count: number, noun: string) {
  return `${count} ${noun}${count === 1 ? "" : "s"}`;
}

/** The agents whose history can be imported, in the order they are offered. */
const agentOrder = ["codex", "claude-code", "agy"] as const;

function agentName(source: string) {
  if (source === "agy") return "Antigravity CLI";
  if (source === "claude-code") return "Claude Code";
  return source === "codex" ? "Codex" : source;
}

/** Problems reading an agent's history; an agent without history is not one. */
function SourceIssues({
  sources,
  agent,
}: {
  sources: Scan["sources"];
  /** The one agent shown; none means every agent. */
  agent?: string;
}) {
  const shown = sources.filter(({ source }) => !agent || source === agent);
  return shown.map(({ source, found, issues }) => {
    const details = Object.entries(issues)
      .filter(([reason]) => reason !== "SOURCE_MISSING")
      .map(
        ([reason, count]) =>
          `${reason.replaceAll("_", " ").toLowerCase()} (${count})`,
      );
    if (!found && details.length > 0) details.unshift("History unavailable");
    return details.length > 0 ? (
      <p className="notice-card" key={source}>
        <strong>{agentName(source)}</strong>
        {details.join(" · ")}
      </p>
    ) : null;
  });
}

export function HistoryImport({
  scopeId,
  busyAction,
  onScan,
  onImport,
}: {
  /** The Scope the checked directories are imported into. */
  scopeId: string;
  busyAction?: string;
  /** Aborting the signal stops the scan. */
  onScan: (signal: AbortSignal) => Promise<unknown>;
  onImport: (mappings: Mappings, revision: number) => Promise<unknown>;
}) {
  const [open, setOpen] = useState(false);
  const [state, setState] = useState<State>({ kind: "initial" });
  // The one agent whose history is shown and imported; none means every agent.
  const [agent, setAgent] = useState<string>();
  const scopeName = useScopeName();
  // Closing the dialog stops a scan that is still running.
  const scanning = useRef<AbortController>(undefined);
  useEffect(() => () => scanning.current?.abort(), []);
  const busy = busyAction !== undefined;
  const working =
    busyAction === "admin.history.scan"
      ? "Scanning history"
      : busyAction === "admin.history.import"
        ? "Importing history"
        : undefined;
  const agents =
    state.kind === "review"
      ? agentOrder.filter((source) =>
          state.scan.rows.some((row) =>
            row.groups.some((group) => group.source === source),
          ),
        )
      : [];

  async function scan() {
    const controller = new AbortController();
    scanning.current = controller;
    setState({ kind: "initial" });
    setAgent(undefined);
    try {
      const parsed = adminOperationSchemas[
        "admin.history.scan"
      ].output.safeParse(await onScan(controller.signal));
      if (controller.signal.aborted) return;
      if (!parsed.success)
        throw new Error("The history scan response could not be read.");
      setState({ kind: "review", scan: parsed.data });
    } catch (error) {
      if (controller.signal.aborted) return;
      setState({ kind: "error", message: dashboardErrorMessage(error) });
    } finally {
      if (scanning.current === controller) scanning.current = undefined;
    }
  }

  function close() {
    scanning.current?.abort();
    setOpen(false);
  }

  async function apply(mappings: Mappings) {
    if (state.kind !== "review") return;
    try {
      const parsed = adminOperationSchemas[
        "admin.history.import"
      ].output.safeParse(await onImport(mappings, state.scan.configRevision));
      if (!parsed.success)
        throw new Error("The history import response could not be read.");
      setState({ kind: "done", result: parsed.data });
    } catch (error) {
      const conflict =
        error instanceof DashboardApiError &&
        (error.code === "CONFLICT" || error.kind === "conflict");
      const message = conflict
        ? "Settings have changed since this scan."
        : dashboardErrorMessage(error);
      setState({
        kind: "error",
        message: `${message} Scan again to review the remaining history. Importing again skips duplicates.`,
      });
    }
  }

  return (
    <>
      <IconButton
        className="button secondary"
        icon="upload"
        label="Import history"
        disabled={busy}
        onClick={() => {
          setOpen(true);
          void scan();
        }}
      />
      {open && (
        <ModelDialog
          label="Import"
          busy={busy && busyAction !== "admin.history.scan"}
          onClose={close}
        >
          <section className="import-panel" aria-busy={!!working}>
            <PanelHeading
              title={
                <h2 className="import-title">
                  Import <small>{scopeName(scopeId) ?? scopeId}</small>
                </h2>
              }
            >
              <div className="button-row">
                {working && <LoadingState message={working} label={working} />}
                {agents.length > 0 && (
                  <div className="seg" role="group" aria-label="Agent">
                    {agents.map((source) => (
                      <button
                        className="button secondary"
                        type="button"
                        key={source}
                        aria-pressed={agent === source}
                        disabled={busy}
                        onClick={() =>
                          setAgent(agent === source ? undefined : source)
                        }
                      >
                        {agentName(source)}
                      </button>
                    ))}
                  </div>
                )}
              </div>
            </PanelHeading>
            {state.kind === "error" && <ErrorState message={state.message} />}
            {state.kind === "review" && (
              <>
                <SourceIssues sources={state.scan.sources} agent={agent} />
                {state.scan.rows.length > 0 ? (
                  <HistoryReview
                    key={scopeId}
                    scan={state.scan}
                    busyAction={busyAction}
                    destination={
                      state.scan.scopes.some(
                        (scope) => scope.scopeId === scopeId,
                      )
                        ? scopeId
                        : ""
                    }
                    agent={agent}
                    onImport={(mappings) => void apply(mappings)}
                  />
                ) : (
                  <EmptyState title="No importable history found" />
                )}
              </>
            )}
            {state.kind === "done" && (
              <>
                <SourceIssues sources={state.result.sources} />
                <div className="table-wrap">
                  <table
                    className="list data-table"
                    aria-label="Import results by Scope"
                  >
                    <thead>
                      <tr>
                        <th>Scope</th>
                        <th>Saved chunks</th>
                        <th>Duplicates</th>
                        <th>Conflicts</th>
                        <th>Invalid</th>
                        <th>Records</th>
                      </tr>
                    </thead>
                    <tbody>
                      {state.result.scopes.map(
                        ({
                          scopeId,
                          saved,
                          duplicates,
                          conflicts,
                          invalid,
                        }) => (
                          <tr key={scopeId}>
                            <th scope="row">
                              {scopeName(scopeId, "pair") ?? scopeId}
                            </th>
                            <td>{saved}</td>
                            <td>{duplicates}</td>
                            <td>{conflicts}</td>
                            <td>{invalid}</td>
                            <td>
                              <a
                                href={`#/records?scope=${scopeId}`}
                                aria-label={`Open Records for ${scopeName(scopeId, "pair") ?? scopeId}`}
                              >
                                Open Records
                              </a>
                            </td>
                          </tr>
                        ),
                      )}
                    </tbody>
                  </table>
                </div>
              </>
            )}
          </section>
        </ModelDialog>
      )}
    </>
  );
}

function reviewHistory(
  scan: Scan,
  choices: ReadonlyMap<string, boolean>,
  destination: string,
  agent: string | undefined,
) {
  const mappings: Mappings = {};
  let importCount = 0;
  const rows = scan.rows.flatMap(({ directory, suggestion, groups }) => {
    // Another agent's history is never imported while one agent is chosen.
    for (const group of groups) mappings[group.key] = null;
    const shown = groups.filter((group) => !agent || group.source === agent);
    if (shown.length === 0) return [];
    // A directory suggested for the destination starts checked.
    const included =
      destination !== "" &&
      (choices.get(directory) ?? suggestion.scopeId === destination);
    let sessions = 0;
    let first = Infinity;
    let last = -Infinity;
    for (const group of shown) {
      sessions += group.sessions;
      first = Math.min(first, Date.parse(group.firstAt));
      last = Math.max(last, Date.parse(group.lastAt));
      if (!included) continue;
      mappings[group.key] = destination;
      importCount += group.sessions;
    }
    const firstDate = new Date(first).toLocaleDateString();
    const lastDate = new Date(last).toLocaleDateString();
    const period =
      firstDate === lastDate ? firstDate : `${firstDate} – ${lastDate}`;
    return [{ directory, included, period, sessions }];
  });
  return { rows, mappings, importCount };
}

function HistoryReview({
  scan,
  destination,
  agent,
  busyAction,
  onImport,
}: {
  scan: Scan;
  destination: string;
  agent: string | undefined;
  busyAction?: string;
  onImport: (mappings: Mappings) => void;
}) {
  const scopeName = useScopeName();
  const [choices, setChoices] = useState(() => new Map<string, boolean>());
  const busy = busyAction !== undefined;
  const { rows, mappings, importCount } = reviewHistory(
    scan,
    choices,
    destination,
    agent,
  );
  const all = rows.length > 0 && rows.every((row) => row.included);
  const some = rows.some((row) => row.included);
  const target = scan.scopes.find((item) => item.scopeId === destination);
  const purpose = [target?.generation && "AI", target?.embedding && "Vector"]
    .filter(Boolean)
    .join(" and ");

  function choose(directories: readonly string[], included: boolean) {
    setChoices((current) => {
      const next = new Map(current);
      for (const directory of directories) next.set(directory, included);
      return next;
    });
  }
  return (
    <>
      {destination === "" && (
        <p className="notice-card">
          Choose a Scope with a log to import history into.
        </p>
      )}
      <div className="table-wrap">
        <table className="list data-table" aria-label="History by directory">
          <thead>
            <tr>
              <th>
                <input
                  type="checkbox"
                  aria-label="Import all"
                  checked={all}
                  ref={(input) => {
                    if (input) input.indeterminate = some && !all;
                  }}
                  disabled={busy || destination === ""}
                  onChange={(event) =>
                    choose(
                      rows.map((row) => row.directory),
                      event.target.checked,
                    )
                  }
                />
              </th>
              <th>Directory</th>
              <th>Period</th>
              <th className="numeric">Sessions</th>
            </tr>
          </thead>
          <tbody>
            {rows.map(({ directory, included, period, sessions }) => (
              <tr key={directory}>
                <td>
                  <input
                    type="checkbox"
                    aria-label={`Import ${directory}`}
                    checked={included}
                    disabled={busy || destination === ""}
                    onChange={(event) =>
                      choose([directory], event.target.checked)
                    }
                  />
                </td>
                <th scope="row">{directory}</th>
                <td>{period}</td>
                <td className="numeric">{sessions}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      {importCount > 0 && purpose && (
        <p className="notice-card">
          {scopeName(destination, "pair") ?? destination} sends imported
          memories to the selected provider for {purpose}.
        </p>
      )}
      <div className="button-row">
        <IconButton
          className="button action-submit"
          icon="upload"
          label={
            busyAction === "admin.history.import"
              ? "Importing history…"
              : `Import ${counted(importCount, "session")}`
          }
          disabled={busy || importCount === 0}
          onClick={() => onImport(mappings)}
        />
      </div>
    </>
  );
}
