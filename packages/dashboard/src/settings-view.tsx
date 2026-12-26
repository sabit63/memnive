import { useEffect, useRef, useState, type ReactNode } from "react";
import {
  asRecord,
  stringValue,
  type DashboardApi,
  type JsonRecord,
} from "./api.js";
import { IconButton } from "./icon-button.js";
import { ModelDialog } from "./model-dialog.js";
import { PanelHeading } from "./panel-heading.js";
import { Mark, ProviderDialog } from "./provider-dialog.js";
import {
  changes,
  changesKey,
  edited,
  isComplete,
  isVector,
  settled,
  valueOf,
  type Edit,
  type Entry,
} from "./provider-edit.js";
import { dashboardErrorMessage } from "./read-messages.js";
import {
  applySettings,
  loadSettings,
  removeProvider,
  testProvider,
} from "./settings-actions.js";
import {
  isNew,
  isSelected,
  modelEffect,
  modelKey,
  newKey,
  newVector,
  selectionOf,
  settingsEntries,
  vectorEffect,
  vectorKey,
  type Edits,
} from "./settings-entries.js";
import {
  EmptyState,
  ErrorState,
  LoadingState,
  StatusBadge,
  itemsValue,
} from "./view-shared.js";

/** The dialog that is open, one at a time: the settings of an entry, or the
 *  question before the changes on screen are applied. */
type Dialog =
  | {
      readonly kind: "settings";
      readonly key: string;
      /** Opened to say what is wrong in it. */
      readonly report?: boolean;
    }
  | { readonly kind: "apply" };

export function SettingsView({
  api,
  refresh,
  onMutation,
}: {
  readonly api: DashboardApi;
  readonly refresh: number;
  readonly onMutation: (message: string) => void;
}) {
  const [list, setList] = useState<JsonRecord>();
  const [credentials, setCredentials] = useState<JsonRecord>();
  const [inventory, setInventory] = useState<JsonRecord>();
  const [personaError, setPersonaError] = useState<string>();
  const [revision, setRevision] = useState<number>();
  // What is chosen on screen and not applied yet: the key of an entry, and
  // null for Off.
  const [draft, setDraft] = useState<{
    vector?: string | null;
    model?: string | null;
    persona?: string | null;
  }>({});
  // What is typed into the settings and not applied yet, by the edit's key.
  const [edits, setEdits] = useState<Edits>({});
  const added = useRef(0);
  const [dialog, setDialog] = useState<Dialog>();
  const [busy, setBusy] = useState(false);
  // Counts the changes made here: each one is followed by a fresh read.
  const [reads, setReads] = useState(0);
  // The read the page needs, and the last one that succeeded. After one
  // that failed, Refresh asks again.
  const wanted = `${refresh} ${reads}`;
  const [read, setRead] = useState<{ api: DashboardApi; wanted: string }>();
  const [unread, setUnread] = useState<string>();
  const [error, setError] = useState<string>();
  const [tested, setTested] = useState<{ about: string; message: string }>();
  // Nothing is changed while a change or a read of its result is under way,
  // so every change starts from what the Worker holds.
  const waiting = busy || read?.api !== api || read.wanted !== wanted;
  const current = selectionOf(list);
  const { vectors: vectorEntries, models: modelEntries } = settingsEntries(
    list,
    credentials,
    edits,
  );
  const personas = new Map(
    itemsValue(inventory?.personas).map((item) => [
      stringValue(item.personaId),
      item.available === true ? stringValue(item.seedName) : undefined,
    ]),
  );
  const personaLabel = (id: string | null) => {
    if (id === null) return "Off";
    const name = personas.get(id);
    return name === undefined ? id : `${name} (${id})`;
  };
  const entries = [...vectorEntries, ...modelEntries];
  const entryOf = (key?: string | null) =>
    entries.find((entry) => entry.key === key);
  const isInUse = (entry: Entry) => isSelected(entry, current);
  const inUse = {
    persona: stringValue(inventory?.personaId, "") || null,
    vector: current.vector === null ? null : vectorKey(current.vector),
    model:
      modelEntries.find((entry) => current.generation && isInUse(entry))?.key ??
      null,
  };
  if (inUse.persona !== null && !personas.has(inUse.persona)) {
    personas.set(inUse.persona, undefined);
  }
  // A choice of a Provider that is gone falls back to the one in use.
  const chosen = {
    vector:
      draft.vector === null || entryOf(draft.vector)
        ? (draft.vector as string | null)
        : inUse.vector,
    model: draft.model === undefined ? inUse.model : draft.model,
    persona:
      draft.persona === null ||
      (draft.persona !== undefined && personas.get(draft.persona) !== undefined)
        ? draft.persona
        : inUse.persona,
  };
  const vectorChanged = chosen.vector !== inUse.vector;
  const modelChanged = chosen.model !== inUse.model;
  const personaChanged = chosen.persona !== inUse.persona;
  // Without the inventory nothing tells whether the choice still is one, so
  // it is kept until the personas are read again.
  const personaKept =
    personaChanged || (draft.persona !== undefined && inventory === undefined);
  const changedEntries = entries.filter((entry) => changes(entry).length > 0);
  const changed =
    vectorChanged ||
    modelChanged ||
    personaChanged ||
    changedEntries.length > 0;
  // A choice that is the one in use is no choice: kept, it would turn into
  // a change once the Worker's selection moved.
  useEffect(() => {
    if (
      draft.vector === inUse.vector ||
      draft.model === inUse.model ||
      (draft.persona !== undefined && !personaKept)
    )
      setDraft({
        ...(draft.vector !== inUse.vector && { vector: draft.vector }),
        ...(draft.model !== inUse.model && { model: draft.model }),
        ...(personaKept && { persona: draft.persona }),
      });
  }, [draft, inUse.vector, inUse.model, personaKept]);
  /** The entry whose settings are open. */
  const subject =
    dialog?.kind === "settings"
      ? (entryOf(dialog.key) ??
        (isNew(dialog.key) ? newVector(dialog.key, edits) : undefined))
      : undefined;
  const about = JSON.stringify([subject?.key, subject?.settings]);
  // A dialog stands only while it has a subject: a change to apply, or a
  // Provider that is still there.
  const open =
    dialog && (dialog.kind === "apply" ? changed : subject)
      ? dialog
      : undefined;
  useEffect(() => {
    if (dialog && !open && !busy) setDialog(undefined);
  }, [dialog, open, busy]);
  const chooseVector = (vector: string | null) =>
    setDraft((before) => ({ ...before, vector }));
  const chooseModel = (model: string | null) =>
    setDraft((before) => ({ ...before, model }));
  const choosePersona = (persona: string | null) =>
    setDraft((before) => ({ ...before, persona }));
  const type = (entry: Entry, change: Edit) =>
    setEdits((before) => ({
      ...before,
      [entry.editKey]: { ...before[entry.editKey], ...change },
    }));
  const settle = (entry: Entry) =>
    setEdits((before) => {
      const edit = before[entry.editKey] ?? {};
      return { ...before, [entry.editKey]: settled({ ...entry, edit }) };
    });
  const forget = ({ editKey }: Entry) =>
    setEdits((before) =>
      Object.fromEntries(
        Object.entries(before).filter(([key]) => key !== editKey),
      ),
    );
  /** Opens a dialog with nothing left in it from an earlier one. */
  const show = (next: Dialog) => {
    setError(undefined);
    setTested(undefined);
    setDialog(next);
  };
  useEffect(() => {
    let cancelled = false;
    const load = async () => {
      try {
        const loaded = await loadSettings(api);
        if (cancelled) return;
        setRevision(loaded.revision);
        setList(loaded.list);
        setCredentials(loaded.credentials);
        setInventory(loaded.inventory);
        setPersonaError(loaded.personaError);
        setUnread(undefined);
        setRead({ api, wanted });
      } catch (failure: unknown) {
        if (!cancelled) setUnread(dashboardErrorMessage(failure));
      }
    };
    void load();
    return () => {
      cancelled = true;
    };
  }, [api, wanted]);

  function action(run: () => Promise<void>) {
    setBusy(true);
    setError(undefined);
    void run()
      .catch((failure: unknown) => setError(dashboardErrorMessage(failure)))
      .finally(() => {
        // Whether it worked or stopped halfway, the page reads the result.
        setReads((count) => count + 1);
        setBusy(false);
      });
  }

  function test(input: JsonRecord) {
    action(async () => {
      setTested(undefined);
      // Refused once the settings moved: a key saved since then is not meant
      // for the endpoint on screen.
      const message = await testProvider(api, input, revision);
      setTested({ about, message });
    });
  }

  function remove(entry: Entry) {
    action(async () => {
      await removeProvider(api, entry.settings.providerId, revision);
      forget(entry);
      setDialog(undefined);
      onMutation("Provider removed.");
    });
  }

  /** Applies everything that is changed on screen. What is applied is no
   *  longer a change, so after a failure the rest can be applied again. */
  function applyChanges() {
    let applied = false;
    action(async () => {
      try {
        await applySettings(
          api,
          {
            revision,
            current,
            entries,
            vector: vectorChanged
              ? (entryOf(chosen.vector) ?? null)
              : undefined,
            model: modelChanged ? (entryOf(chosen.model) ?? null) : undefined,
            persona: personaChanged ? chosen.persona : undefined,
          },
          {
            onSaved: (entry, summary) => {
              applied = true;
              const id = stringValue(summary.providerId);
              // Listed at once: it is registered even if a later step fails.
              setList((shown) => {
                const items = itemsValue(shown);
                return {
                  ...shown,
                  items: entry.registered
                    ? items.map((item) =>
                        item.providerId === id ? summary : item,
                      )
                    : [...items, summary],
                };
              });
              forget(entry);
              if (!entry.registered)
                setDraft((before) =>
                  before.vector === entry.key
                    ? { ...before, vector: vectorKey(id) }
                    : before,
                );
            },
            onSelected: (selection) => {
              if (selection) {
                applied = true;
                // The next change starts from this one, before the page reads
                // it again.
                setList((shown) => ({ ...shown, selection }));
              }
              setDraft({ persona: draft.persona });
            },
            onPersona: (result) => {
              setInventory((shown) => ({ ...shown, ...result }));
              if (typeof result?.configRevision === "number")
                setRevision(result.configRevision);
              setDraft({});
            },
          },
        );
        setDialog(undefined);
      } catch (failure: unknown) {
        // The other pages read again what was applied before it.
        if (applied) onMutation("Some changes were applied.");
        throw failure;
      }
      onMutation("Changes applied.");
    });
  }

  // What went wrong shows where the user is looking: in the open dialog, or
  // at the top of the page.
  const alerts = (
    <>
      {unread && (
        <ErrorState
          message={unread}
          onRetry={() => setReads((count) => count + 1)}
        />
      )}
      {error && <ErrorState message={error} />}
    </>
  );

  return (
    <div className="detail-stack">
      {!open && alerts}
      {!list && !unread && <LoadingState message="Loading settings…" />}
      {list && (
        <div className="settings-sections">
          <section className="panel" aria-label="Vector">
            <PanelHeading title="Vector">
              <IconButton
                className="button secondary"
                icon="plus"
                label="Add Vector Provider"
                disabled={waiting}
                onClick={() => {
                  added.current += 1;
                  show({ kind: "settings", key: newKey(added.current) });
                }}
              />
            </PanelHeading>
            {vectorEntries.length === 0 ? (
              <EmptyState title="No Vector Providers" />
            ) : (
              <div className="table-wrap">
                <table className="list data-table stack-table provider-table">
                  <thead>
                    <tr>
                      <th className="fit">Use</th>
                      <th>Provider</th>
                      <th>API key</th>
                      <th>Status</th>
                      <th className="fit" />
                    </tr>
                  </thead>
                  <tbody>
                    <ChoiceRow
                      group="vector-provider"
                      label="Vector off"
                      chosen={chosen.vector === null}
                      disabled={waiting}
                      onChoose={() => chooseVector(null)}
                    >
                      <td colSpan={4}>Off</td>
                    </ChoiceRow>
                    {vectorEntries.map((entry) => {
                      const { dimensions } = edited(entry);
                      const modelId = valueOf(entry, "modelId");
                      return (
                        <EntryRow
                          key={entry.key}
                          group="vector-provider"
                          entry={entry}
                          inUse={isInUse(entry)}
                          chosen={chosen.vector === entry.key}
                          disabled={waiting}
                          onChoose={() => chooseVector(entry.key)}
                          onOpen={() =>
                            show({ kind: "settings", key: entry.key })
                          }
                        >
                          {[
                            modelId,
                            typeof dimensions === "number" &&
                              `${dimensions.toLocaleString()} dimensions`,
                          ]
                            .filter(Boolean)
                            .join(" · ")}
                        </EntryRow>
                      );
                    })}
                  </tbody>
                </table>
              </div>
            )}
          </section>
          <section className="panel" aria-label="AI">
            <PanelHeading title="AI" />
            <div className="table-wrap">
              <table className="list data-table stack-table provider-table">
                <thead>
                  <tr>
                    <th className="fit">Use</th>
                    <th>Model</th>
                    <th>API key</th>
                    <th>Status</th>
                    <th className="fit" />
                  </tr>
                </thead>
                <tbody>
                  <ChoiceRow
                    group="ai-model"
                    label="AI off"
                    chosen={chosen.model === null}
                    disabled={waiting}
                    onChoose={() => chooseModel(null)}
                  >
                    <td colSpan={4}>Off</td>
                  </ChoiceRow>
                  {modelEntries.map((entry) => {
                    const id = stringValue(entry.settings.providerId);
                    return (
                      <EntryRow
                        key={entry.key}
                        group="ai-model"
                        entry={entry}
                        inUse={isInUse(entry)}
                        chosen={chosen.model === entry.key}
                        disabled={waiting}
                        onChoose={() => chooseModel(entry.key)}
                        onOpen={() =>
                          show({ kind: "settings", key: entry.key })
                        }
                      >
                        {id !== entry.name && `Provider ${id}`}
                      </EntryRow>
                    );
                  })}
                </tbody>
              </table>
            </div>
          </section>
          {personaError && (
            <section className="panel" aria-label="Persona">
              <PanelHeading title="Persona" />
              <ErrorState
                message={personaError}
                onRetry={() => setReads((count) => count + 1)}
              />
            </section>
          )}
          {personas.size > 0 && (
            <section className="panel" aria-label="Persona">
              <PanelHeading title="Persona" />
              <div className="table-wrap">
                <table className="list data-table stack-table provider-table">
                  <thead>
                    <tr>
                      <th className="fit">Use</th>
                      <th>Name</th>
                    </tr>
                  </thead>
                  <tbody>
                    <ChoiceRow
                      group="persona"
                      label="Persona off"
                      chosen={chosen.persona === null}
                      disabled={waiting}
                      onChoose={() => choosePersona(null)}
                    >
                      <td>Off</td>
                    </ChoiceRow>
                    {[...personas].map(([id, name]) => (
                      <ChoiceRow
                        key={id}
                        group="persona"
                        label={`Use ${personaLabel(id)}`}
                        inUse={id === inUse.persona}
                        chosen={id === chosen.persona}
                        disabled={
                          waiting ||
                          (name === undefined && id !== inUse.persona)
                        }
                        onChoose={() => choosePersona(id)}
                      >
                        <td>
                          <strong>
                            {name ?? id}
                            {id === inUse.persona && <Mark>In use</Mark>}
                          </strong>
                          <small>
                            {name === undefined ? "Unavailable" : id}
                          </small>
                        </td>
                      </ChoiceRow>
                    ))}
                  </tbody>
                </table>
              </div>
            </section>
          )}
          <div className="panel-footer">
            <IconButton
              icon="save"
              label="Apply"
              withLabel
              disabled={waiting || !changed}
              onClick={() => {
                const wrong = changedEntries.find(
                  (entry) => !isComplete(entry),
                );
                show(
                  wrong
                    ? { kind: "settings", key: wrong.key, report: true }
                    : { kind: "apply" },
                );
              }}
            />
          </div>
        </div>
      )}
      {open?.kind === "settings" && subject && (
        <ProviderDialog
          // Changed elsewhere, the dialog starts anew: a question asked about
          // the settings before is not an answer about these.
          key={about}
          entry={subject}
          endpoint={
            itemsValue(credentials?.generationModels).find(
              (item) => modelKey(item.model) === subject.key,
            )?.endpoint
          }
          inUse={isInUse(subject)}
          report={open.report === true}
          busy={busy}
          waiting={waiting}
          tested={tested?.about === about ? tested.message : undefined}
          onEdit={(edit) => {
            setTested(undefined);
            type(subject, edit);
          }}
          onLeave={() => settle(subject)}
          onDiscard={() => {
            setTested(undefined);
            forget(subject);
            if (isNew(subject.key)) setDialog(undefined);
          }}
          onTest={test}
          onRemove={() => remove(subject)}
          onClose={() => {
            settle(subject);
            setDialog(undefined);
          }}
        >
          {alerts}
        </ProviderDialog>
      )}
      {open?.kind === "apply" && (
        <ModelDialog
          label="Apply"
          busy={busy}
          onClose={() => setDialog(undefined)}
        >
          <PanelHeading title="Apply changes?" />
          {alerts}
          <dl className="change-list">
            <Changes
              title="Vector"
              choice={
                vectorChanged &&
                `${current.vector ?? "Off"} → ${entryOf(chosen.vector)?.name ?? "Off"}`
              }
              entries={changedEntries.filter(isVector)}
              effect={vectorEffect(
                entryOf(inUse.vector),
                entryOf(chosen.vector),
                vectorChanged,
              )}
            />
            <Changes
              title="AI"
              choice={
                modelChanged &&
                `${entryOf(inUse.model)?.name ?? "Off"} → ${entryOf(chosen.model)?.name ?? "Off"}`
              }
              entries={changedEntries.filter((entry) => !isVector(entry))}
              effect={
                modelChanged ? modelEffect(entryOf(chosen.model)) : undefined
              }
            />
            <Changes
              title="Persona"
              choice={
                personaChanged &&
                `${personaLabel(inUse.persona)} → ${personaLabel(chosen.persona)}`
              }
              entries={[]}
            />
          </dl>
          <div className="button-row dialog-actions">
            <IconButton
              icon="save"
              label="Apply"
              disabled={waiting}
              onClick={applyChanges}
            />
          </div>
        </ModelDialog>
      )}
    </div>
  );
}

/** What applying changes in one part of the page, and what comes of it. */
function Changes({
  title,
  choice,
  entries,
  effect,
}: {
  readonly title: string;
  readonly choice: string | false;
  readonly entries: readonly Entry[];
  readonly effect?: string;
}) {
  if (!choice && entries.length === 0) return null;
  return (
    <div>
      <dt>{title}</dt>
      <dd>
        {choice && <p>{choice}</p>}
        {entries.map((entry) => (
          <div key={entry.key}>
            {entry.name}
            {isNew(entry.key) && <Mark>New</Mark>}
            {changes(entry).map((line) => (
              <small key={line}>{line}</small>
            ))}
          </div>
        ))}
        {effect && <p>{effect}</p>}
      </dd>
    </div>
  );
}

/** A row of a list one is chosen from. A click chooses it; on the one that is
 *  chosen it opens the settings, as the button at the end does on any. */
function ChoiceRow({
  group,
  label,
  inUse = false,
  chosen,
  disabled,
  onChoose,
  settingsLabel = "",
  onOpen,
  children,
}: {
  readonly group: string;
  readonly label: string;
  readonly inUse?: boolean;
  readonly chosen: boolean;
  readonly disabled: boolean;
  readonly onChoose: () => void;
  readonly settingsLabel?: string;
  /** Absent on Off, which has no settings. */
  readonly onOpen?: () => void;
  readonly children: ReactNode;
}) {
  return (
    <tr onClick={chosen ? onOpen : disabled ? undefined : onChoose}>
      <td className="fit">
        <input
          type="radio"
          name={group}
          aria-label={label}
          aria-description={inUse ? "In use" : undefined}
          checked={chosen}
          disabled={disabled}
          onChange={onChoose}
        />
      </td>
      {children}
      {onOpen && (
        <td className="row-action fit">
          <IconButton
            className="button ghost"
            icon="settings"
            label={settingsLabel}
            onClick={(event) => {
              // The row would be chosen as well.
              event.stopPropagation();
              onOpen();
            }}
          />
        </td>
      )}
    </tr>
  );
}

/** The row of a Provider or an AI model, as it is to be once applied. */
function EntryRow({
  entry,
  inUse,
  children,
  ...row
}: {
  readonly group: string;
  readonly entry: Entry;
  readonly inUse: boolean;
  readonly chosen: boolean;
  readonly disabled: boolean;
  readonly onChoose: () => void;
  readonly onOpen: () => void;
  /** What is said under the name. */
  readonly children: ReactNode;
}) {
  return (
    <ChoiceRow
      {...row}
      label={`Use ${entry.name}`}
      inUse={inUse}
      settingsLabel={`${entry.name} settings`}
    >
      <td>
        <strong>
          {entry.name}
          {inUse && <Mark>In use</Mark>}
          {changes(entry).length > 0 && (
            <Mark>{isNew(entry.key) ? "New" : "Changed"}</Mark>
          )}
        </strong>
        {children && <small>{children}</small>}
      </td>
      <td data-label="API key">
        {changesKey(entry) ? "Not applied" : <Key holder={entry.holder} />}
      </td>
      <td data-label="Status">
        {entry.registered ? <StatusBadge value={entry.state} /> : "—"}
      </td>
    </ChoiceRow>
  );
}

/** Where a Provider's API key comes from: saved, or an environment variable
 *  and whether the Worker can read it. */
function Key({ holder }: { readonly holder?: JsonRecord }) {
  if (holder?.credentialState === "saved") return <>Saved</>;
  const name = asRecord(holder?.credential)?.variableName;
  if (typeof name !== "string") return <>None</>;
  return (
    <>
      <code>{name}</code>
      {holder?.credentialState === "missing" && (
        <small>Not set for the Worker</small>
      )}
    </>
  );
}
