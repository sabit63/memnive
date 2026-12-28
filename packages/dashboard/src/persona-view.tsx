import {
  adminOperationSchemas,
  type AdminOperationOutput,
} from "@memnive/contracts";
import { useState } from "react";
import {
  adminResultValue,
  DashboardApiError,
  type DashboardApi,
  type JsonRecord,
} from "./api.js";
import { usePaneSize } from "./detail-pane.js";
import { IconButton } from "./icon-button.js";
import { ModelDialog } from "./model-dialog.js";
import { PanelHeading } from "./panel-heading.js";
import { Beliefs, Memories } from "./persona-memories.js";
import { PersonaUse } from "./persona-use.js";
import {
  Choices,
  readPersona,
  usePersonaRequest,
  type Persona,
  type Target,
} from "./persona-read.js";
import { Mark } from "./provider-dialog.js";
import { dashboardErrorMessage } from "./read-messages.js";
import {
  capitalize,
  EmptyState,
  ErrorState,
  InfoItem,
  PageHeader,
} from "./view-shared.js";

async function inventory(api: DashboardApi, signal: AbortSignal) {
  try {
    return await readPersona(api, "admin.persona.inventory", {}, signal);
  } catch (error) {
    if (
      error instanceof DashboardApiError &&
      (error.code === "SCOPE_DENIED" || error.code === "PERMISSION_DENIED")
    )
      return null;
    throw error;
  }
}

/** What the page shows: the personas themselves, or where each is used. */
const views = ["Personas", "Use"] as const;

export function PersonaView({
  api,
  scopes,
  refresh,
  terminal,
}: {
  api: DashboardApi;
  scopes: readonly JsonRecord[];
  /** Counts up to read the personas again. */
  refresh: number;
  /** Connected to a server, which keeps the personas: only where each is
   *  used in this device's directories is chosen here. */
  terminal: boolean;
}) {
  // The view outlives a refresh, which reads everything in it again.
  const [view, setView] = useState<(typeof views)[number]>("Personas");
  return (
    <PersonaPage
      key={refresh}
      api={api}
      scopes={scopes}
      view={terminal ? "Use" : view}
      setView={setView}
      terminal={terminal}
    />
  );
}

function PersonaPage({
  api,
  scopes,
  view,
  setView,
  terminal,
}: {
  api: DashboardApi;
  scopes: readonly JsonRecord[];
  terminal: boolean;
  view: (typeof views)[number];
  setView: (view: (typeof views)[number]) => void;
}) {
  const { data, run, status, busy } = usePersonaRequest((signal) =>
    inventory(api, signal),
  );
  // Held here, so that a save stays in progress, and the persona and the tab
  // that were open stay open, while the other view shows.
  const [saving, setSaving] = useState(false);
  const [tab, setTab] = useState<(typeof tabs)[number]>("Seed");
  const [opened, setOpened] = useState<string>();
  return (
    <>
      <PageHeader title="Persona">
        {data && !terminal && (
          <Choices
            label="Persona"
            options={views}
            value={view}
            onChange={setView}
          />
        )}
      </PageHeader>
      {!data || (!busy && status) ? (
        // A read that failed leaves nothing to change: what was read before
        // it may be out of date.
        (status ?? <EmptyState title="No personas" />)
      ) : view === "Use" ? (
        <PersonaUse
          api={api}
          inventory={data}
          scopes={scopes}
          fixedDefault={terminal}
          busy={busy || saving}
          onSaving={setSaving}
          reload={() =>
            run(
              (signal) =>
                readPersona(api, "admin.persona.inventory", {}, signal),
              true,
            )
          }
        />
      ) : (
        <Personas
          api={api}
          data={data}
          run={run}
          tab={tab}
          setTab={setTab}
          opened={opened}
          setOpened={setOpened}
        />
      )}
    </>
  );
}

function Personas({
  api,
  data,
  run,
  tab,
  setTab,
  opened,
  setOpened,
}: {
  api: DashboardApi;
  data: AdminOperationOutput<"admin.persona.inventory">;
  run: (
    read: (
      signal: AbortSignal,
    ) => Promise<AdminOperationOutput<"admin.persona.inventory"> | null>,
  ) => Promise<void>;
  tab: (typeof tabs)[number];
  setTab: (tab: (typeof tabs)[number]) => void;
  opened: string | undefined;
  setOpened: (id: string) => void;
}) {
  const [notice, setNotice] = useState<string>();
  if (!data.personas.length) return <EmptyState title="No personas" />;
  const selected =
    data.personas.find((item) => item.personaId === opened) ??
    data.personas.find((item) => item.personaId === data.personaId) ??
    data.personas.find((item) => item.available) ??
    data.personas[0]!;
  return (
    <PersonaPanes
      personas={data.personas}
      selected={selected}
      current={data.personaId}
      onSelect={(id) => {
        setNotice(undefined);
        if (id !== selected.personaId) setTab("Seed");
        setOpened(id);
      }}
    >
      {notice && <ErrorState message={notice} />}
      <Details
        key={JSON.stringify([selected.personaId, data.configRevision])}
        configRevision={data.configRevision}
        tab={tab}
        setTab={setTab}
        api={api}
        item={selected}
        inUse={data.personaId === selected.personaId}
        reload={(message) => {
          setOpened(selected.personaId);
          setNotice(message);
          void run((signal) =>
            readPersona(api, "admin.persona.inventory", {}, signal),
          );
        }}
      />
    </PersonaPanes>
  );
}

function PersonaPanes({
  personas,
  selected,
  current,
  onSelect,
  children,
}: {
  personas: Persona[];
  selected: Persona;
  current: string | null;
  onSelect: (id: string) => void;
  children: React.ReactNode;
}) {
  const pane = usePaneSize({
    name: "persona",
    side: "start",
    initial: 240,
    least: 160,
    rest: 360,
  });
  return (
    <div
      className="records-panes persona-panes"
      ref={pane.ref}
      style={pane.style}
    >
      {pane.resizer}
      <div className="persona-list" role="group" aria-label="Personas">
        {personas.map((item) => (
          <button
            type="button"
            key={item.personaId}
            aria-label={[
              item.seedName,
              item.personaId === current ? "Default" : null,
              item.personaId,
              item.available ? null : "Unavailable",
            ]
              .filter(Boolean)
              .join(" ")}
            aria-pressed={item === selected}
            onClick={() => onSelect(item.personaId)}
          >
            <strong>
              {item.seedName ?? item.personaId}
              {item.personaId === current && <Mark>Default</Mark>}
            </strong>
            <small className="muted">
              {item.available ? item.personaId : "Unavailable"}
            </small>
          </button>
        ))}
      </div>
      <section className="persona-detail detail-stack">{children}</section>
    </div>
  );
}

const tabs = ["Seed", "Memories", "Beliefs", "Inspector"] as const;
function Details({
  api,
  item,
  configRevision,
  tab,
  setTab,
  inUse,
  reload,
}: {
  api: DashboardApi;
  item: Persona;
  configRevision: number;
  tab: (typeof tabs)[number];
  setTab: (tab: (typeof tabs)[number]) => void;
  inUse: boolean;
  reload: (message?: string) => void;
}) {
  const target = { api, personaId: item.personaId };
  return (
    <>
      <div className="persona-heading">
        <h2>
          {item.seedName ?? item.personaId}
          {inUse && <Mark>Default</Mark>}
        </h2>
        <PersonaSwitches
          configRevision={configRevision}
          api={api}
          item={item}
          reload={reload}
        />
      </div>
      {item.available ? (
        <>
          <Choices
            label="Persona details"
            options={tabs}
            value={tab}
            onChange={setTab}
          />
          {tab === "Seed" && <Seed api={api} item={item} />}
          {tab === "Memories" && <Memories {...target} />}
          {tab === "Beliefs" && <Beliefs {...target} />}
          {tab === "Inspector" && <Inspector {...target} />}
        </>
      ) : (
        <EmptyState title="Unavailable" />
      )}
    </>
  );
}

function PersonaSwitches({
  api,
  item,
  configRevision,
  reload,
}: {
  api: DashboardApi;
  item: Persona;
  configRevision: number;
  reload: (message?: string) => void;
}) {
  const { personaId } = item;
  const settings = [
    {
      method: "admin.persona.embedding",
      label: "Vector",
      enabled: item.embeddingEnabled,
    },
    {
      method: "admin.persona.learning",
      label: "Learning (use AI)",
      enabled: item.learningEnabled,
    },
  ] as const;
  type Setting = (typeof settings)[number];
  const { data, run, status, busy } = usePersonaRequest<{
    setting: Setting;
    plan: AdminOperationOutput<Setting["method"]>;
  }>();
  const [open, setOpen] = useState(false);
  const [saving, setSaving] = useState(false);
  function preview(setting: Setting) {
    setOpen(true);
    void run(async (signal) => {
      const plan = await readPersona(
        api,
        setting.method,
        { personaId, action: setting.enabled ? "off" : "on", dryRun: true },
        signal,
      );
      if (
        plan.enabled !== setting.enabled ||
        plan.configRevision !== configRevision
      ) {
        setOpen(false);
        reload();
      }
      return { setting, plan };
    });
  }
  const action = data?.setting.enabled ? "off" : "on";
  async function confirm({ method, enabled }: Setting, revision: number) {
    setSaving(true);
    try {
      const result = await api.invokeWrite(
        method,
        { personaId, action, dryRun: false, expectedConfigRevision: revision },
        { expectedConfigRevision: revision },
      );
      const saved = adminOperationSchemas[method].output.safeParse(
        adminResultValue(result),
      );
      if (
        !saved.success ||
        saved.data.personaId !== personaId ||
        saved.data.enabled === enabled
      )
        throw new Error("Invalid persona response.");
      reload();
    } catch (error) {
      reload(dashboardErrorMessage(error));
    } finally {
      setOpen(false);
      setSaving(false);
    }
  }
  return (
    <>
      <div className="button-row">
        {settings.map((setting) => (
          <label className="button-row" key={setting.method}>
            {setting.label}
            <input
              type="checkbox"
              className="switch"
              role="switch"
              checked={setting.enabled}
              disabled={busy || saving || (!item.available && !setting.enabled)}
              onChange={() => preview(setting)}
            />
          </label>
        ))}
      </div>
      {status}
      {open && data && (
        <ModelDialog
          label={data.setting.label}
          busy={saving}
          onClose={() => setOpen(false)}
        >
          <PanelHeading
            title={`Turn ${"backgroundCount" in data.plan ? "Vector" : "learning"} ${action}?`}
          />
          <div className="info-grid">
            <InfoItem label="Persona" value={item.seedName ?? personaId} />
            <InfoItem label="Model" value={data.plan.model} />
            {"backgroundCount" in data.plan ? (
              <>
                <InfoItem label="Endpoint" value={data.plan.endpoint} />
                <InfoItem
                  label="Backgrounds"
                  value={data.plan.backgroundCount}
                />
              </>
            ) : (
              <InfoItem label="Pending" value={data.plan.pendingTraces} />
            )}
          </div>
          <div className="button-row dialog-actions">
            <IconButton
              icon="check"
              label={`Turn ${action}`}
              withLabel
              disabled={saving}
              onClick={() =>
                void confirm(data.setting, data.plan.configRevision)
              }
            />
          </div>
        </ModelDialog>
      )}
    </>
  );
}

function Seed({ api, item }: { api: DashboardApi; item: Persona }) {
  const { data, status } = usePersonaRequest((signal) =>
    readPersona(
      api,
      "admin.persona.seed",
      { personaId: item.personaId },
      signal,
    ),
  );
  if (!data) return status;
  const { seed } = data;
  return (
    <>
      <div className="info-grid">
        <InfoItem
          label="Embedding"
          value={item.embeddingEnabled ? "On" : "Off"}
        />
        <InfoItem
          label="Learning"
          value={item.learningEnabled ? "On" : "Off"}
        />
        <InfoItem label="Background" value={data.backgroundCount} />
      </div>
      <h3>Profile</h3>
      <p className="persona-text">{seed.profile}</p>
      {seed.beliefs.length > 0 && (
        <>
          <h3>Fixed beliefs</h3>
          {seed.beliefs.map((text, i) => (
            <p key={i}>{text}</p>
          ))}
        </>
      )}
      {seed.revisable_beliefs.length > 0 && (
        <>
          <h3>Revisable beliefs</h3>
          {seed.revisable_beliefs.map((text, i) => (
            <p key={i}>{text}</p>
          ))}
        </>
      )}
      {seed.traits.length > 0 && (
        <>
          <h3>Traits</h3>
          {seed.traits.map((trait) => (
            <div key={trait.id}>
              <strong>{trait.label}</strong> · Baseline {trait.baseline}
              <p>{trait.description}</p>
            </div>
          ))}
        </>
      )}
      {seed.values.length > 0 && (
        <>
          <h3>Values</h3>
          {seed.values.map((value) => (
            <div key={value.id}>
              <p>{value.statement}</p>
              <small className="muted">
                {capitalize(value.rigidity.replaceAll("_", " "))} · Priority{" "}
                {value.priority}
              </small>
            </div>
          ))}
        </>
      )}
      {seed.voice != null && (
        <>
          <h3>Voice</h3>
          {typeof seed.voice === "string" ? (
            <p className="persona-text">{seed.voice}</p>
          ) : (
            <pre className="persona-text persona-context">
              {JSON.stringify(seed.voice, null, 2)}
            </pre>
          )}
        </>
      )}
    </>
  );
}

function Inspector({ api, personaId }: Target) {
  const [query, setQuery] = useState("");
  const { data, run, busy, status } =
    usePersonaRequest<AdminOperationOutput<"admin.persona.inspect">>();
  return (
    <>
      <form
        className="persona-query"
        onSubmit={(event) => {
          event.preventDefault();
          if (query.trim() && !busy)
            void run((signal) =>
              readPersona(
                api,
                "admin.persona.inspect",
                { personaId, query },
                signal,
              ),
            );
        }}
      >
        <textarea
          aria-label="Query"
          value={query}
          disabled={busy}
          onChange={(event) => setQuery(event.target.value)}
        />
        <IconButton
          type="submit"
          icon="play"
          label="Run"
          disabled={!query.trim() || busy}
        />
      </form>
      {status}
      {data && (
        <>
          {data.text === null ? (
            <EmptyState title="Context overflow" />
          ) : (
            <p className="persona-text persona-context">{data.text}</p>
          )}
          <div className="info-grid">
            <InfoItem label="Units" value={data.context.totalUnits} />
            <InfoItem label="Budget" value={data.context.personaBudget} />
            {data.context.searchTimedOut && (
              <InfoItem label="Search" value="Timed out" />
            )}
          </div>
          <div className="table-wrap">
            <table className="list data-table">
              <thead>
                <tr>
                  <th>Section</th>
                  <th>Units</th>
                  <th>Included</th>
                  <th>Omitted</th>
                  <th>Excerpted</th>
                </tr>
              </thead>
              <tbody>
                {Object.entries(data.context.sections).map(
                  ([name, section]) => (
                    <tr key={name}>
                      <td>{capitalize(name)}</td>
                      <td>{section.units}</td>
                      <td>
                        {"included" in section
                          ? section.included
                          : "beliefs" in section
                            ? section.beliefs
                            : "—"}
                      </td>
                      <td>{"omitted" in section ? section.omitted : "—"}</td>
                      <td>
                        {"excerpted" in section ? section.excerpted : "—"}
                      </td>
                    </tr>
                  ),
                )}
                <tr>
                  <td>Evidence</td>
                  <td>—</td>
                  <td>{data.context.sections.beliefs.evidenceIncluded}</td>
                  <td>—</td>
                  <td>{data.context.sections.beliefs.evidenceExcerpted}</td>
                </tr>
              </tbody>
            </table>
          </div>
        </>
      )}
    </>
  );
}
