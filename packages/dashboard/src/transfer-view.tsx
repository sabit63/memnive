import type { ReactElement } from "react";
import { InfoItem, formatBytes } from "./view-shared.js";
import {
  countText,
  type Destinations,
  type Job,
  type Operation,
  type Transfer,
} from "./remote-view.js";

type Switching = Extract<NonNullable<Job["plan"]>, { pending: unknown }>;
type Memories = NonNullable<Switching["memories"]>;
type Permission = Memories["created"][number];

const choices: Readonly<
  Partial<
    Record<
      Operation,
      {
        readonly legend: string;
        readonly options: readonly (readonly [Transfer | undefined, string])[];
      }
    >
  >
> = {
  offline: {
    legend: "Download",
    options: [
      [undefined, "None"],
      ["download", "Server database"],
    ],
  },
  online: {
    legend: "Upload",
    options: [
      [undefined, "None"],
      ["memories", "New memories"],
      ["database", "Whole database"],
    ],
  },
};

/** What the switch moves between this device and the server. */
export function TransferChoice({
  operation,
  transfer,
  databaseAllowed,
  disabled,
  onChoose,
}: {
  readonly operation: Operation;
  readonly transfer?: Transfer;
  readonly databaseAllowed?: boolean;
  readonly disabled: boolean;
  readonly onChoose: (transfer?: Transfer) => void;
}): ReactElement | null {
  const choice = choices[operation];
  if (!choice) return null;
  return (
    <fieldset className="transfer-choice">
      <legend>{choice.legend}</legend>
      <div className="knowledge-legend">
        {choice.options.map(([value, label]) => (
          <label className="knowledge-checkbox" key={label}>
            <input
              type="radio"
              name="transfer"
              checked={transfer === value}
              disabled={
                disabled || (value === "database" && databaseAllowed === false)
              }
              onChange={() => onChoose(value)}
            />
            {label}
          </label>
        ))}
      </div>
    </fieldset>
  );
}

/** Whether every Scope with something to send has somewhere to go. */
export function placed(
  { scopes, targets }: Memories,
  destinations: Destinations,
): boolean {
  return scopes.every(
    ({ scopeId, target }) =>
      target !== undefined ||
      destinations[scopeId] === "new" ||
      targets.some((item) => item.scopeId === destinations[scopeId]),
  );
}

/** What the switch replaces, loses or waits for stands out from the plain facts. */
export function caution(text: string): ReactElement {
  return <span className="status-warning">{text}</span>;
}

export function TransferFacts({
  unuploaded,
  memories,
  database,
}: Switching): ReactElement {
  const sent = memories?.scopes.reduce((sum, { count }) => sum + count, 0);
  const restored = database && "restored" in database ? database : undefined;
  const whole = database && "memories" in database ? database : undefined;
  return (
    <>
      {unuploaded !== undefined && (
        <>
          <InfoItem
            label="Only on this device"
            value={
              unuploaded > 0
                ? caution(countText(unuploaded, "memory", "memories"))
                : countText(unuploaded, "memory", "memories")
            }
          />
          <InfoItem
            label="Replaced after a backup"
            value={caution("Local database, Scope permissions")}
          />
        </>
      )}
      {sent !== undefined && (
        <InfoItem
          label="To send"
          value={countText(sent, "memory", "memories")}
        />
      )}
      {whole && (
        <>
          <InfoItem
            label="To send"
            value={countText(whole.memories, "memory", "memories")}
          />
          <InfoItem
            label="Vectors"
            value={whole.vectors === "kept" ? "Kept" : "Rebuilt on the server"}
          />
          <InfoItem
            label="Replaced after a backup"
            value={caution("Server database, Scope permissions")}
          />
        </>
      )}
      {((memories?.resend && sent) || whole) && (
        <InfoItem
          label="Forgotten on the server"
          value={caution("May return")}
        />
      )}
      {restored && (
        <>
          <InfoItem label="Database" value="Already on the server" />
          <InfoItem
            label="Added since, not sent"
            value={countText(restored.added, "memory", "memories")}
          />
        </>
      )}
    </>
  );
}

/** Where each Scope's memories go. A pair of Scopes goes together. */
export function ScopeDestinations({
  memories: { scopes, targets },
  destinations,
  disabled,
  onChange,
}: {
  readonly memories: Memories;
  readonly destinations: Destinations;
  readonly disabled: boolean;
  readonly onChange: (destinations: Destinations) => void;
}): ReactElement | null {
  if (scopes.length === 0) return null;
  return (
    <div className="table-wrap">
      <table className="list data-table">
        <thead>
          <tr>
            <th>Scope</th>
            <th className="numeric">Memories</th>
            <th>Server Scope</th>
          </tr>
        </thead>
        <tbody>
          {scopes.map(({ scopeId, name, count, target }) => (
            <tr key={scopeId}>
              <td className="break">{name}</td>
              <td className="numeric">{count.toLocaleString()}</td>
              <td className="break">
                {target ? (
                  target.name
                ) : (
                  <select
                    aria-label={`Server Scope for ${name}`}
                    disabled={disabled}
                    value={destinations[scopeId] ?? ""}
                    onChange={(event) =>
                      onChange({
                        ...destinations,
                        [scopeId]: event.target.value,
                      })
                    }
                  >
                    <option value="" disabled>
                      Choose…
                    </option>
                    <option value="new">New Scope</option>
                    {targets.map((item) => (
                      <option key={item.scopeId} value={item.scopeId}>
                        {item.name}
                      </option>
                    ))}
                  </select>
                )}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

const labelled = (scope: Permission, main?: string): Permission =>
  scope.logOf && main ? { ...scope, name: `${main} · Log` } : scope;

/** The Scopes that the server has to create for the chosen destinations. */
export function createdScopes(
  { scopes, targets, created }: Memories,
  destinations: Destinations,
): readonly Permission[] {
  return created.flatMap((scope) => {
    const id = scope.logOf ?? scope.scopeId;
    const main = scopes.find(({ scopeId }) => scopeId === id);
    if (main?.target) return labelled(scope, main.target.name);
    if (destinations[id] === "new") return labelled(scope, main?.name);
    const chosen = targets.find(({ scopeId }) => scopeId === destinations[id]);
    return chosen && !chosen.hasLog && scope.logOf
      ? labelled(scope, chosen.name)
      : [];
  });
}

/** Include the paired server log for both fixed and selected destinations. */
export function existingScopes(
  { scopes, existing }: Memories,
  destinations: Destinations,
): readonly Permission[] {
  const selected = new Set(
    scopes.map(
      ({ scopeId, target }) => target?.scopeId ?? destinations[scopeId],
    ),
  );
  return databaseScopes(
    existing.filter(({ scopeId, logOf }) => selected.has(logOf ?? scopeId)),
  );
}

/** The permissions that replace the server's. */
export function databaseScopes(
  scopes: readonly Permission[],
): readonly Permission[] {
  const names = new Map(scopes.map(({ scopeId, name }) => [scopeId, name]));
  return scopes.map((scope) =>
    labelled(scope, scope.logOf && names.get(scope.logOf)),
  );
}

export function ScopePermissions({
  heading,
  scopes,
}: {
  readonly heading: string;
  readonly scopes: readonly Permission[];
}): ReactElement | null {
  if (scopes.length === 0) return null;
  const allowed = (value: boolean) => (
    <span className="permission-dot" data-on={value}>
      <span className="visually-hidden">{value ? "On" : "Off"}</span>
    </span>
  );
  return (
    <div className="table-wrap">
      <table className="list data-table permissions">
        <thead>
          <tr>
            <th>{heading}</th>
            <th>Capture</th>
            <th>Vector</th>
            <th>AI</th>
          </tr>
        </thead>
        <tbody>
          {scopes.map((scope) => (
            <tr key={scope.scopeId}>
              <td className="break">{scope.name}</td>
              <td>{allowed(scope.allowCapture)}</td>
              <td>{allowed(scope.allowEmbedding)}</td>
              <td>{allowed(scope.allowGeneration)}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

/** How far the running switch is. */
export function TransferProgress({
  transfer,
  progress: { stage, done, total },
}: {
  readonly transfer?: Transfer;
  readonly progress: NonNullable<Job["progress"]>;
}): ReactElement {
  const label = {
    preparing: "Preparing a copy",
    transferring: transfer === "download" ? "Downloading" : "Uploading",
    verifying: "Verifying",
    switching: "Switching",
  }[stage];
  const amount = (value: number) =>
    transfer === "memories" ? value.toLocaleString() : formatBytes(value);
  return (
    <div className="transfer-progress">
      <div role="status">{label}</div>
      {done !== undefined && total ? (
        <>
          <span className="nowrap">
            {amount(done)} / {amount(total)}
          </span>
          <progress aria-label={label} value={done} max={total} />
        </>
      ) : (
        <>
          <span className="spinner" aria-hidden="true" />
          <progress aria-label={label} />
        </>
      )}
    </div>
  );
}

/** What the server did not take. Those memories are still on this device. */
export function Rejected({
  rejected,
}: {
  readonly rejected: NonNullable<Job["rejected"]>;
}): ReactElement {
  return (
    <div className="table-wrap">
      <table className="list data-table">
        <thead>
          <tr>
            <th>Not sent</th>
            <th className="numeric">Memories</th>
          </tr>
        </thead>
        <tbody>
          {rejected.map(({ reason, count }) => (
            <tr key={reason}>
              <td className="break">{reason}</td>
              <td className="numeric">{count.toLocaleString()}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
