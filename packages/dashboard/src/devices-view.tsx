import { useEffect, useState, type ReactElement } from "react";
import {
  adminResultValue,
  asRecord,
  invokeValue,
  stringValue,
  type DashboardApi,
  type JsonRecord,
} from "./api.js";
import { IconButton } from "./icon-button.js";
import { ModelDialog } from "./model-dialog.js";
import { PanelHeading } from "./panel-heading.js";
import { dashboardErrorMessage } from "./read-messages.js";
import {
  EmptyState,
  ErrorState,
  InfoItem,
  LoadingState,
  formatDate,
  itemsValue,
} from "./view-shared.js";

/** Makes a code that registers one more device with this server. */
export function AddDevice({
  api,
  host,
  port,
  onClose,
}: {
  readonly api: DashboardApi;
  readonly host?: string;
  readonly port?: number;
  readonly onClose: () => void;
}): ReactElement {
  const [registration, setRegistration] = useState<{
    code?: JsonRecord;
    error?: string;
  }>();
  // Each call leaves another valid code, so only a click makes one.
  const create = async () => {
    if (registration && !registration.error) return;
    setRegistration({});
    try {
      const code = adminResultValue(
        await api.invokeWrite("admin.remote.code", {}),
      );
      setRegistration({ code: asRecord(code) });
    } catch (failure: unknown) {
      setRegistration({ error: dashboardErrorMessage(failure) });
    }
  };
  return (
    <>
      <IconButton
        className="button ghost"
        icon="plus"
        label="Add device"
        onClick={() => void create()}
      />
      {registration && (
        <ModelDialog
          label="Add device"
          busy={!registration.code && !registration.error}
          onClose={() => {
            setRegistration(undefined);
            onClose();
          }}
        >
          <PanelHeading title="Add device" />
          {registration.error ? (
            <ErrorState
              message={registration.error}
              onRetry={() => void create()}
            />
          ) : registration.code ? (
            <>
              <div className="info-grid">
                {host && <InfoItem label="Host" value={<code>{host}</code>} />}
                <InfoItem label="Port" value={<code>{port}</code>} />
                <InfoItem
                  label="Expires"
                  value={formatDate(registration.code.expiresAt)}
                />
              </div>
              <InfoItem
                label="Code"
                value={<code>{stringValue(registration.code.code)}</code>}
              />
            </>
          ) : (
            <LoadingState message="Creating a code…" />
          )}
        </ModelDialog>
      )}
    </>
  );
}

export function StopButton({
  onStop,
}: {
  readonly onStop: () => void;
}): ReactElement {
  return (
    <IconButton
      className="button secondary"
      icon="stop"
      label="Stop"
      onClick={onStop}
    />
  );
}

/** Asks for the server to register with, and the code it gave out. */
export function JoinServer({
  busy,
  onJoin,
  onStop,
}: {
  readonly busy: boolean;
  readonly onJoin: (registration: {
    readonly host: string;
    readonly port: number;
    readonly code: string;
  }) => void;
  /** Absent once the registration can no longer be stopped. */
  readonly onStop?: () => void;
}): ReactElement {
  const [host, setHost] = useState("");
  const [port, setPort] = useState("");
  const [code, setCode] = useState("");
  return (
    <form
      className="detail-stack"
      onSubmit={(event) => {
        event.preventDefault();
        onJoin({ host: host.trim(), port: Number(port), code: code.trim() });
      }}
    >
      <div className="form-grid address-fields">
        <label className="field">
          <span>Host</span>
          <input
            required
            autoFocus
            maxLength={253}
            autoComplete="off"
            autoCapitalize="none"
            spellCheck={false}
            disabled={busy}
            value={host}
            onChange={(event) => setHost(event.target.value)}
          />
        </label>
        <label className="field">
          <span>Port</span>
          <input
            type="number"
            min={1}
            max={65535}
            required
            disabled={busy}
            value={port}
            onChange={(event) => setPort(event.target.value)}
          />
        </label>
      </div>
      <label className="field">
        <span>Code</span>
        <input
          required
          maxLength={256}
          autoComplete="off"
          autoCapitalize="none"
          spellCheck={false}
          disabled={busy}
          value={code}
          onChange={(event) => setCode(event.target.value)}
        />
      </label>
      <div className="button-row dialog-actions">
        {busy && <LoadingState message="Join server" />}
        {onStop && <StopButton onStop={onStop} />}
        <IconButton
          className="button primary"
          type="submit"
          disabled={busy}
          icon="join"
          label="Join server"
        />
      </div>
    </form>
  );
}

/** The devices registered with this server. */
export function Devices({
  api,
  refresh,
}: {
  readonly api: DashboardApi;
  readonly refresh: number;
}): ReactElement {
  const [list, setList] = useState<{
    items?: readonly JsonRecord[];
    error?: string;
  }>({});
  const [reads, setReads] = useState(0);
  const reload = () => setReads((count) => count + 1);
  useEffect(() => {
    let cancelled = false;
    void invokeValue(api, "admin.remote.devices", {}).then(
      (value) => {
        if (!cancelled) setList({ items: itemsValue(value) });
      },
      (failure: unknown) => {
        if (!cancelled) setList({ error: dashboardErrorMessage(failure) });
      },
    );
    return () => {
      cancelled = true;
    };
  }, [api, refresh, reads]);

  const [removal, setRemoval] = useState<{
    readonly device: JsonRecord;
    readonly error?: string;
  }>();
  const [busy, setBusy] = useState(false);
  const remove = async (device: JsonRecord) => {
    setBusy(true);
    try {
      await api.invokeWrite("admin.remote.revoke", {
        registrationId: device.registrationId,
      });
      setRemoval(undefined);
    } catch (failure: unknown) {
      setRemoval({ device, error: dashboardErrorMessage(failure) });
    } finally {
      setBusy(false);
      reload();
    }
  };

  return (
    <>
      {list.error ? (
        <ErrorState message={list.error} onRetry={reload} />
      ) : !list.items ? (
        <LoadingState message="Loading devices…" />
      ) : list.items.length === 0 ? (
        <EmptyState title="No devices" />
      ) : (
        <div className="table-wrap">
          <table className="list data-table">
            <thead>
              <tr>
                <th>Device</th>
                <th>Registered</th>
                <th aria-label="Remove" />
              </tr>
            </thead>
            <tbody>
              {list.items.map((device) => (
                <tr key={stringValue(device.registrationId)}>
                  <td className="break">{stringValue(device.name)}</td>
                  <td className="nowrap">{formatDate(device.registeredAt)}</td>
                  <td className="row-action">
                    <IconButton
                      className="button ghost destructive"
                      icon="trash"
                      label="Remove device"
                      onClick={() => setRemoval({ device })}
                    />
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      {removal && (
        <ModelDialog
          label="Remove device"
          busy={busy}
          onClose={() => setRemoval(undefined)}
        >
          <PanelHeading title="Remove device" />
          {removal.error && <ErrorState message={removal.error} />}
          <div className="info-grid">
            <InfoItem label="Device" value={stringValue(removal.device.name)} />
            <InfoItem
              label="Registered"
              value={formatDate(removal.device.registeredAt)}
            />
          </div>
          <div className="button-row dialog-actions">
            <IconButton
              className="button danger"
              icon="trash"
              label="Remove device"
              disabled={busy}
              onClick={() => void remove(removal.device)}
            />
          </div>
        </ModelDialog>
      )}
    </>
  );
}
