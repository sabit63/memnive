import {
  adminOperationSchemas,
  type AdminOperationOutput,
} from "@memnive/contracts";
import { useEffect, useEffectEvent, useRef, useState } from "react";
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
import { PersonaIcon, PersonaIconEditor } from "./persona-icon.js";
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
import { usageGroups, usageTotals } from "./usage-data.js";
import { UsageHead, UsageRows, UsageTotal } from "./usage-table.js";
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
  const [chosen, setView] = useState<(typeof views)[number]>("Personas");
  const view = terminal ? "Use" : chosen;
  const { data, run, status, busy } = usePersonaRequest((signal) =>
    inventory(api, signal),
  );
  // Held here, so that a save in either view holds back the other, and the
  // persona and the tab that were open stay open, while the other view shows.
  const [saving, setSaving] = useState(false);
  const [tab, setTab] = useState<OpenTab>();
  const [opened, setOpened] = useState<string>();
  // What went wrong with a change, kept while the list is read again and when
  // that fails as well.
  const [notice, setNotice] = useState<string>();
  // Held here, so that text that is not saved outlives a refresh.
  const [drafts, setDrafts] = useState<Drafts>({});
  // Counts the refreshes that have read the inventory: the details of the
  // persona are then read again as well.
  const [epoch, setEpoch] = useState(0);
  const refreshed = useRef(refresh);
  const deferred = useRef(false);
  const readAgain = useEffectEvent(() => {
    // How the save that was waited for ended stays on screen: the notice of
    // what went wrong, and the details, where a change of the learning
    // direction shows its outcome. The save has read again what it changed,
    // and the next refresh reads the details again.
    const waited = deferred.current;
    deferred.current = false;
    if (!waited) setNotice(undefined);
    void run(async (signal) => {
      const next = await inventory(api, signal);
      if (!waited) setEpoch((count) => count + 1);
      return next;
    }, true);
  });
  // A read during a save could answer with what was there before it, so a
  // refresh waits until the save has ended.
  useEffect(() => {
    if (refreshed.current === refresh) return;
    if (saving) {
      deferred.current = true;
      return;
    }
    refreshed.current = refresh;
    readAgain();
  }, [refresh, saving]);
  function onSaving(next: boolean) {
    if (next) setNotice(undefined);
    setSaving(next);
  }
  return (
    <>
      <PageHeader title="Persona">
        {data && !terminal && (
          <Choices
            label="Persona"
            options={views}
            value={view}
            onChange={(next) => {
              setNotice(undefined);
              setView(next);
            }}
          />
        )}
      </PageHeader>
      {notice && <ErrorState message={notice} />}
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
          onSaving={onSaving}
          onError={setNotice}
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
          busy={busy || saving}
          onSaving={onSaving}
          tab={tab}
          setTab={setTab}
          opened={opened}
          setOpened={setOpened}
          setNotice={setNotice}
          drafts={drafts}
          setDrafts={setDrafts}
          epoch={epoch}
        />
      )}
    </>
  );
}

/** Text that is not saved, of one persona. */
interface Draft {
  /** The learning direction. */
  direction?: string;
  /** The query of the Inspector. */
  query?: string;
}
type Drafts = Readonly<Record<string, Draft>>;

function Personas({
  api,
  data,
  run,
  busy,
  onSaving,
  tab,
  setTab,
  opened,
  setOpened,
  setNotice,
  drafts,
  setDrafts,
  epoch,
}: {
  api: DashboardApi;
  data: AdminOperationOutput<"admin.persona.inventory">;
  run: (
    read: (
      signal: AbortSignal,
    ) => Promise<AdminOperationOutput<"admin.persona.inventory"> | null>,
  ) => Promise<void>;
  /** Either view is saving, or the inventory is being read again. */
  busy: boolean;
  onSaving: (saving: boolean) => void;
  tab: OpenTab | undefined;
  setTab: (tab: OpenTab | undefined) => void;
  opened: string | undefined;
  setOpened: React.Dispatch<React.SetStateAction<string | undefined>>;
  setNotice: (message: string | undefined) => void;
  drafts: Drafts;
  setDrafts: React.Dispatch<React.SetStateAction<Drafts>>;
  /** Another value reads the details again. */
  epoch: number;
}) {
  if (!data.personas.length) return <EmptyState title="No personas" />;
  const selected =
    data.personas.find((item) => item.personaId === opened) ??
    data.personas.find((item) => item.personaId === data.personaId) ??
    data.personas.find((item) => item.available) ??
    data.personas[0]!;
  function reload(message?: string) {
    setNotice(message);
    void run((signal) =>
      readPersona(api, "admin.persona.inventory", {}, signal),
    );
  }
  return (
    <PersonaPanes
      personas={data.personas}
      selected={selected}
      current={data.personaId}
      onSelect={(id) => {
        setNotice(undefined);
        if (id !== selected.personaId) {
          setTab(undefined);
          setDrafts({});
        }
        setOpened(id);
      }}
    >
      <Details
        key={JSON.stringify([selected.personaId, data.configRevision, epoch])}
        configRevision={data.configRevision}
        busy={busy}
        onSaving={onSaving}
        onPreview={() => setNotice(undefined)}
        onError={setNotice}
        tab={tab?.personaId === selected.personaId ? tab.name : "Seed"}
        setTab={(name) => setTab({ personaId: selected.personaId, name })}
        draft={drafts[selected.personaId] ?? {}}
        setDraft={(change) =>
          setDrafts((current) => ({
            ...current,
            [selected.personaId]: {
              ...current[selected.personaId],
              ...change,
            },
          }))
        }
        api={api}
        item={selected}
        inUse={data.personaId === selected.personaId}
        reload={(message) => {
          setOpened((current) => current ?? selected.personaId);
          reload(message);
        }}
        onDeleted={() => {
          setOpened(undefined);
          setTab(undefined);
          setDrafts({});
          reload();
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
      className="panel records-panes persona-panes"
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
            <PersonaIcon icon={item.icon} size="medium" />
            <strong>
              {item.seedName ?? item.personaId}{" "}
              {item.personaId === current && <Mark>Default</Mark>}
            </strong>{" "}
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

const tabs = ["Seed", "Memories", "Beliefs", "Inspector", "Usage"] as const;
type Tab = (typeof tabs)[number];
/** A tab belongs to the persona it was opened for: when the list no longer has
 *  that persona, the one shown instead starts at its Seed. */
interface OpenTab {
  personaId: string;
  name: Tab;
}

/** Which part of a persona previews a change or has its dialog open. */
type Owner = "persona" | "beliefs";

interface ActionProps {
  api: DashboardApi;
  item: Persona;
  configRevision: number;
  /** Another change is being saved, or the inventory is being read again. */
  busy: boolean;
  /** Told while a change is being saved. */
  onSaving: (saving: boolean) => void;
  /** Told when a change is previewed. */
  onPreview: () => void;
  reload: (message?: string) => void;
  onDeleted: () => void;
}

function Details({
  tab,
  setTab,
  inUse,
  draft,
  setDraft,
  onError,
  ...actions
}: ActionProps & {
  tab: Tab;
  setTab: (tab: Tab) => void;
  inUse: boolean;
  draft: Draft;
  setDraft: (change: Draft) => void;
  onError: (message: string) => void;
}) {
  const { api, item } = actions;
  const target = { api, personaId: item.personaId };
  // One part at a time: a preview that answers late must not put its dialog
  // over another one, where the keyboard would confirm it unseen. The ref
  // decides between two clicks that come before a render.
  const ownerRef = useRef<Owner>(undefined);
  const [owner, setOwner] = useState<Owner>();
  function claim(next: Owner) {
    if (ownerRef.current !== undefined) return false;
    ownerRef.current = next;
    setOwner(next);
    return true;
  }
  function release(previous: Owner) {
    if (ownerRef.current !== previous) return;
    ownerRef.current = undefined;
    setOwner(undefined);
  }
  return (
    <>
      <div className="persona-heading">
        <div className="persona-title">
          <PersonaIconEditor
            api={api}
            item={item}
            configRevision={actions.configRevision}
            disabled={actions.busy || owner !== undefined}
            onSaving={actions.onSaving}
            onError={onError}
            reload={actions.reload}
          />
          <h2>
            {item.seedName ?? item.personaId}
            {inUse && <Mark>Default</Mark>}
          </h2>
        </div>
        <PersonaActions
          {...actions}
          busy={actions.busy || owner === "beliefs"}
          open={owner === "persona"}
          claim={() => claim("persona")}
          release={() => release("persona")}
        />
      </div>
      {item.available ? (
        <>
          <Choices
            label="Persona details"
            options={tabs}
            value={tab}
            onChange={(next) => {
              // The dialog of a belief goes away with its tab.
              if (next !== "Beliefs") release("beliefs");
              setTab(next);
            }}
          />
          {tab === "Seed" && <Seed api={api} item={item} />}
          {tab === "Memories" && <Memories {...target} />}
          {tab === "Beliefs" && (
            <Beliefs
              {...target}
              busy={actions.busy}
              blocked={owner === "persona"}
              claim={() => claim("beliefs")}
              release={() => release("beliefs")}
              onSaving={actions.onSaving}
              draft={draft.direction}
              setDraft={(direction) => setDraft({ direction })}
            />
          )}
          {tab === "Inspector" && (
            <Inspector
              {...target}
              query={draft.query ?? ""}
              setQuery={(query) => setDraft({ query })}
            />
          )}
          {tab === "Usage" && <Usage {...target} />}
        </>
      ) : (
        <EmptyState title="Unavailable" />
      )}
    </>
  );
}

type Deletion = AdminOperationOutput<"admin.persona.delete">;

const boundary = "admin.persona.work-boundary";
/** Why a switch was refused. The Dashboard does not pass on the Worker's
 *  reason. Turning the work boundary on sends nothing else that can be wrong,
 *  which leaves the room in the persona's context. */
function refused(error: unknown, { method, enabled }: Setting) {
  return method === boundary &&
    !enabled &&
    error instanceof DashboardApiError &&
    error.code === "INVALID_ARGUMENT"
    ? new Error(
        "The Seed and the learning direction leave too little space for the work boundary. Shorten or clear the learning direction, or use a shorter Seed.",
        { cause: error },
      )
    : error;
}

interface Setting {
  method:
    "admin.persona.embedding" | "admin.persona.learning" | typeof boundary;
  label: string;
  /** How the confirmation names it. */
  name: string;
  enabled: boolean;
}

/** The switches and the deletion of a persona. They share one request, so
 *  that only one of them is previewed or saved at a time. */
function PersonaActions({
  api,
  item,
  configRevision,
  busy: held,
  onSaving,
  onPreview,
  reload,
  onDeleted,
  open,
  claim,
  release,
}: ActionProps & {
  /** A change is being previewed, or its dialog is open. */
  open: boolean;
  /** Asks to preview a change, which another open dialog refuses. */
  claim: () => boolean;
  release: () => void;
}) {
  const { personaId } = item;
  const settings: Setting[] = [
    {
      method: "admin.persona.embedding",
      label: "Vector",
      name: "Vector",
      enabled: item.embeddingEnabled,
    },
    {
      method: "admin.persona.learning",
      label: "Learning (use AI)",
      name: "learning",
      enabled: item.learningEnabled,
    },
    {
      method: boundary,
      label: "Work boundary",
      name: "work boundary",
      enabled: item.workBoundary,
    },
  ];
  const { data, run, status, busy } = usePersonaRequest<
    | { setting: Setting; plan: AdminOperationOutput<Setting["method"]> }
    | { setting: null; plan: Deletion }
    | null
  >();
  const deleteRef = useRef<HTMLButtonElement>(null);
  function preview(setting: Setting) {
    if (!claim()) return;
    onPreview();
    void run(async (signal) => {
      const plan = await readPersona(
        api,
        setting.method,
        { personaId, action: setting.enabled ? "off" : "on", dryRun: true },
        signal,
      ).catch((error: unknown) => {
        release();
        throw refused(error, setting);
      });
      if (
        plan.enabled !== setting.enabled ||
        plan.configRevision !== configRevision
      ) {
        release();
        reload();
      }
      return { setting, plan };
    });
  }
  function previewDeletion() {
    if (!claim()) return;
    onPreview();
    void run(async (signal) => {
      try {
        const plan = await readPersona(
          api,
          "admin.persona.delete",
          { personaId, dryRun: true },
          signal,
        );
        if (plan.configRevision !== configRevision) {
          release();
          reload();
        }
        return { setting: null, plan };
      } catch (error) {
        release();
        if (
          signal.aborted ||
          !(error instanceof DashboardApiError) ||
          (error.code !== "NOT_FOUND" && error.code !== "CONFLICT")
        )
          throw error;
        // The persona on screen is out of date: the list, read again, shows
        // the message.
        reload(dashboardErrorMessage(error));
        return null;
      }
    });
  }
  async function save(write: () => Promise<void>) {
    onSaving(true);
    try {
      await write();
    } catch (error) {
      reload(dashboardErrorMessage(error));
    } finally {
      release();
      onSaving(false);
    }
  }
  const action = data?.setting?.enabled ? "off" : "on";
  const switchTo = (setting: Setting, revision: number) =>
    save(async () => {
      const { method, enabled } = setting;
      const result = await api
        .invokeWrite(
          method,
          {
            personaId,
            action,
            dryRun: false,
            expectedConfigRevision: revision,
          },
          { expectedConfigRevision: revision },
        )
        .catch((error: unknown) => {
          throw refused(error, setting);
        });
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
    });
  const remove = ({ configRevision: revision, deleteDigest }: Deletion) =>
    save(async () => {
      const method = "admin.persona.delete";
      const result = await api.invokeWrite(
        method,
        {
          personaId,
          dryRun: false,
          expectedConfigRevision: revision,
          expectedDeleteDigest: deleteDigest,
        },
        { expectedConfigRevision: revision },
      );
      const deleted = adminOperationSchemas[method].output.safeParse(
        adminResultValue(result),
      );
      if (
        !deleted.success ||
        deleted.data.personaId !== personaId ||
        deleted.data.deleteDigest !== deleteDigest ||
        deleted.data.configRevision !== revision + 1
      )
        throw new Error("Invalid persona response.");
      onDeleted();
    });
  return (
    <>
      {/* Beside the name, so that the controls stay where they are. */}
      {busy && status}
      <div className="button-row">
        {settings.map((setting) => (
          <label className="button-row" key={setting.method}>
            {setting.label}
            <input
              type="checkbox"
              className="switch"
              role="switch"
              checked={setting.enabled}
              disabled={busy || held || (!item.available && !setting.enabled)}
              onChange={() => preview(setting)}
            />
          </label>
        ))}
        <IconButton
          ref={deleteRef}
          className="button ghost destructive"
          icon="trash"
          label="Delete persona"
          disabled={busy || held}
          onClick={previewDeletion}
        />
      </div>
      {!busy && status}
      {open && data?.setting && (
        <ModelDialog label={data.setting.label} busy={held} onClose={release}>
          <PanelHeading title={`Turn ${data.setting.name} ${action}?`} />
          {data.setting.method === boundary && action === "on" && (
            <p className="summary-note">
              In technical work, the persona then shapes the wording only.
            </p>
          )}
          <div className="info-grid">
            <InfoItem label="Persona" value={item.seedName ?? personaId} />
            {"model" in data.plan && (
              <InfoItem label="Model" value={data.plan.model} />
            )}
            {"backgroundCount" in data.plan ? (
              <>
                <InfoItem label="Endpoint" value={data.plan.endpoint} />
                <InfoItem
                  label="Backgrounds"
                  value={data.plan.backgroundCount}
                />
              </>
            ) : (
              "pendingTraces" in data.plan && (
                <InfoItem label="Pending" value={data.plan.pendingTraces} />
              )
            )}
          </div>
          <div className="button-row dialog-actions">
            <IconButton
              icon="check"
              label={`Turn ${action}`}
              withLabel
              disabled={held}
              onClick={() =>
                void switchTo(data.setting, data.plan.configRevision)
              }
            />
          </div>
        </ModelDialog>
      )}
      {open && data?.setting === null && (
        <ModelDialog
          label="Delete persona?"
          busy={held}
          onClose={release}
          returnFocusRef={deleteRef}
        >
          <PanelHeading title="Delete persona?" />
          <DeletionPreview item={item} plan={data.plan} />
          <div className="button-row dialog-actions">
            <IconButton
              className="button danger"
              withLabel
              icon="trash"
              label="Confirm delete"
              disabled={held}
              onClick={() => void remove(data.plan)}
            />
          </div>
        </ModelDialog>
      )}
    </>
  );
}

function DeletionPreview({ item, plan }: { item: Persona; plan: Deletion }) {
  return (
    <>
      <p>
        {plan.directoryPresent
          ? "Remaining files are archived. Verified private memory scopes, pending turns and settings are permanently removed."
          : "No files remain to archive. Remaining pending turns and settings are permanently removed."}
      </p>
      <div className="info-grid">
        <InfoItem
          label="Persona"
          value={
            item.seedName
              ? `${item.seedName} (${item.personaId})`
              : item.personaId
          }
        />
        <InfoItem label="Default" value={plan.homeDefault ? "Yes" : "No"} />
        <InfoItem label="Directory pins" value={plan.directoryPins} />
        <InfoItem label="Pending turns" value={plan.pendingTurns} />
        <InfoItem
          label="Vector permission"
          value={plan.embeddingPermission ? "Present" : "None"}
        />
        <InfoItem
          label="Work boundary setting"
          value={plan.workBoundarySetting ? "Present" : "None"}
        />
        <InfoItem
          label="Learning permission"
          value={plan.learningPermission ? "Present" : "None"}
        />
      </div>
      {/* A grid of its own gives the path the full width. */}
      {plan.directoryPresent && (
        <div className="info-grid">
          <InfoItem label="Archive" value={plan.archivePath} />
        </div>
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
        <InfoItem
          label="Work boundary"
          value={item.workBoundary ? "On" : "Off"}
        />
      </div>
      <h3>Profile</h3>
      <p className="persona-text">{seed.profile}</p>
      {seed.learning_direction != null && (
        <>
          <h3>Seed direction</h3>
          <p className="persona-text">{seed.learning_direction}</p>
        </>
      )}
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

/** What the persona's own work used, over all the time it is recorded for. */
function Usage({ api, personaId }: Target) {
  const { data, status } = usePersonaRequest((signal) =>
    readPersona(api, "admin.persona.usage.show", { personaId }, signal),
  );
  if (!data) return status;
  const source = { kind: "persona", personaId } as const;
  const [usage] = usageGroups(
    usageTotals([{ rows: data.items.map((item) => ({ ...item, source })) }]),
    () => personaId,
  );
  if (!usage) return <EmptyState title="No usage recorded" />;
  return (
    <section className="usage-breakdown" aria-label="Usage">
      <div className="table-wrap">
        <table className="list data-table usage-table">
          <caption className="visually-hidden">
            All recorded usage by stage and model
          </caption>
          <UsageHead />
          <tbody>
            <UsageRows rows={usage.rows} />
          </tbody>
          {usage.rows.length > 1 && <UsageTotal of={usage.total} />}
        </table>
      </div>
    </section>
  );
}

function Inspector({
  api,
  personaId,
  query,
  setQuery,
}: Target & { query: string; setQuery: (query: string) => void }) {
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
