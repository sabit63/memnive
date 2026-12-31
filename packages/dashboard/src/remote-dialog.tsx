import { useState, type ReactElement } from "react";
import { JoinServer, StopButton } from "./devices-view.js";
import { IconButton } from "./icon-button.js";
import { ModelDialog } from "./model-dialog.js";
import { PanelHeading } from "./panel-heading.js";
import { remoteFailureMessage } from "./read-messages.js";
import {
  address,
  available,
  countsText,
  operations,
  running,
  type Destinations,
  type Remote,
} from "./remote-view.js";
import {
  Rejected,
  ScopeDestinations,
  ScopePermissions,
  TransferChoice,
  TransferFacts,
  TransferProgress,
  caution,
  createdScopes,
  databaseScopes,
  existingScopes,
  placed,
} from "./transfer-view.js";
import {
  ErrorState,
  InfoItem,
  LoadingState,
  capitalize,
} from "./view-shared.js";

/** Asks for what a change needs, confirms it with what it affects, then follows it. */
export function RemoteDialog({
  remote,
}: {
  readonly remote: Remote;
}): ReactElement | null {
  const { state, job, error } = remote;
  const [port, setPort] = useState("");
  const [destinations, setDestinations] = useState<Destinations>({});
  const operation = job?.operation ?? remote.asking;
  if (!state || !operation) return null;
  const { label, icon, counts } = operations[operation];
  // Once the change is made, the dialog only reports where it ended.
  const title = job?.state === "finished" ? capitalize(state.mode) : label;
  const plan = job?.plan;
  const transfer = job?.transfer;
  // Leaving discards what was not sent; these two replace a whole database.
  const destructive =
    operation === "leave" || transfer === "download" || transfer === "database";
  const switching = plan && "pending" in plan ? plan : undefined;
  const listening = plan && "devices" in plan ? plan : undefined;
  const online = operation === "online";
  const affected = online
    ? switching?.kept
    : transfer === "download"
      ? undefined
      : switching?.pending;
  const waiting =
    (online || transfer === "download") &&
    !!switching &&
    switching.pending.captures + switching.pending.forgets > 0;
  const ready =
    !waiting &&
    (transfer !== "memories" ||
      (!!switching?.memories && placed(switching.memories, destinations))) &&
    (transfer !== "database" || !!switching?.database);
  // A change that was already made leaves nothing to retry.
  const open = available[state.mode].includes(operation);
  const retry = () => remote.start(operation, { transfer });
  const planning = remote.sending || job?.state === "planning";
  const form = operation === "serve" || operation === "join";
  const stop =
    job?.state === "running" && job.progress?.stage !== "switching"
      ? () => remote.cancel(job.id)
      : undefined;
  const asking =
    open &&
    (!job || planning || job.state === "failed" || operation === "join") &&
    form;
  return (
    <ModelDialog
      label={title}
      busy={job?.state === "running" || remote.sending}
      onClose={() => (job ? remote.cancel(job.id) : remote.dismiss())}
    >
      <PanelHeading title={title} />
      {error && <ErrorState message={error} onRetry={remote.check} />}
      {remote.changed && job?.state === "planned" && (
        <p className="notice-card" role="status">
          {remoteFailureMessage("PLAN_CHANGED")}
        </p>
      )}
      {job?.state === "failed" && job.failure && (
        <ErrorState
          message={remoteFailureMessage(job.failure)}
          onRetry={open && !form ? retry : undefined}
        />
      )}
      {asking && operation === "join" && (
        <JoinServer
          busy={remote.sending || running(job)}
          onJoin={remote.join}
          onStop={stop}
        />
      )}
      {asking && operation === "serve" && (
        <form
          className="detail-stack"
          onSubmit={(event) => {
            event.preventDefault();
            remote.start("serve", { port: Number(port) });
          }}
        >
          <label className="field port-field">
            <span>Port</span>
            <input
              type="number"
              autoFocus
              min={1}
              max={65535}
              required
              disabled={planning}
              value={port}
              onChange={(event) => setPort(event.target.value)}
            />
          </label>
          <div className="button-row dialog-actions">
            {planning && <LoadingState message={label} />}
            <IconButton
              className="button primary"
              type="submit"
              disabled={planning}
              icon="next"
              label="Continue"
            />
          </div>
        </form>
      )}
      {!asking && job && (
        <>
          {open && job.state !== "running" && (
            <TransferChoice
              operation={operation}
              transfer={transfer}
              databaseAllowed={switching?.databaseAllowed}
              disabled={planning}
              onChoose={(next) => remote.start(operation, { transfer: next })}
            />
          )}
          {job.rejected && <Rejected rejected={job.rejected} />}
          {(job.state === "planning" ||
            job.state === "planned" ||
            job.state === "running") && (
            <>
              <div className="info-grid wide">
                {listening ? (
                  <>
                    <InfoItem
                      label="Port"
                      value={<code>{listening.port}</code>}
                    />
                    {operation === "serve" && (
                      <InfoItem label="Encryption" value="None" />
                    )}
                    <InfoItem
                      label="Registered devices"
                      value={listening.devices}
                    />
                  </>
                ) : (
                  state.mode !== "server" &&
                  state.host && (
                    <InfoItem
                      label="Server"
                      value={<code>{address(state)}</code>}
                    />
                  )
                )}
                {affected && (
                  <InfoItem label={counts} value={countsText(affected)} />
                )}
                {waiting && (
                  <InfoItem
                    label="Waiting on this device"
                    value={caution(countsText(switching.pending))}
                  />
                )}
                {switching && <TransferFacts {...switching} />}
              </div>
              {job.state === "planned" && switching?.memories && (
                <>
                  <ScopeDestinations
                    memories={switching.memories}
                    destinations={destinations}
                    disabled={planning}
                    onChange={setDestinations}
                  />
                  <ScopePermissions
                    heading="Existing server Scope"
                    scopes={existingScopes(switching.memories, destinations)}
                  />
                  <ScopePermissions
                    heading="New Scope"
                    scopes={createdScopes(switching.memories, destinations)}
                  />
                </>
              )}
              {job.state === "planned" &&
                switching?.database &&
                "scopes" in switching.database && (
                  <ScopePermissions
                    heading="Scope"
                    scopes={databaseScopes(switching.database.scopes)}
                  />
                )}
              {job.state === "running" && job.progress && (
                <TransferProgress transfer={transfer} progress={job.progress} />
              )}
              <div className="button-row dialog-actions">
                {(job.state === "planning" ||
                  (job.state === "running" && !job.progress)) && (
                  <LoadingState message={label} />
                )}
                {stop && <StopButton onStop={stop} />}
                {waiting && job.state === "planned" && (
                  <IconButton
                    className="button secondary"
                    icon="refresh"
                    label="Check again"
                    onClick={retry}
                  />
                )}
                {job.state !== "running" && (
                  <IconButton
                    className={destructive ? "button danger" : "button primary"}
                    icon={icon}
                    label={label}
                    disabled={job.state !== "planned" || !ready}
                    onClick={() =>
                      remote.run(
                        job.id,
                        switching?.memories &&
                          chosen(switching.memories.scopes, destinations),
                      )
                    }
                  />
                )}
              </div>
            </>
          )}
        </>
      )}
    </ModelDialog>
  );
}

/** Only what this plan asked for. An earlier plan can have asked for more. */
function chosen(
  scopes: readonly { readonly scopeId: string; readonly target?: unknown }[],
  destinations: Destinations,
): Destinations {
  return Object.fromEntries(
    scopes.flatMap(({ scopeId, target }) => {
      const destination = destinations[scopeId];
      return target || !destination ? [] : [[scopeId, destination]];
    }),
  );
}
