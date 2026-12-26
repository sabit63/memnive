import {
  DashboardApiError,
  adminResultValue,
  asRecord,
  invokeAllPages,
  invokeValue,
  stringValue,
  type DashboardApi,
  type JsonRecord,
} from "./api.js";
import { providerDiagnostic } from "./provider-diagnostic.js";
import {
  changes,
  edited,
  isVector,
  trial,
  type Entry,
} from "./provider-edit.js";
import { dashboardErrorMessage } from "./read-messages.js";
import { isSelected, type Selection } from "./settings-entries.js";

/** A previewed Provider selection, ready to apply. */
type Plan = { selection: Selection; revision: number; hash: string };

export interface LoadedSettings {
  readonly revision: number;
  readonly list: JsonRecord;
  readonly credentials?: JsonRecord;
  /** Absent when it could not be read: the rest stays usable without it. */
  readonly inventory?: JsonRecord;
  /** Why the personas could not be read, unless access to them is denied. */
  readonly personaError?: string;
}

export async function loadSettings(api: DashboardApi): Promise<LoadedSettings> {
  // Read first: what changes during the other reads makes it stale, and the
  // Worker then refuses the writes made with it.
  const config = asRecord(
    await invokeValue(api, "admin.config.get", { key: "revision" }),
  );
  const list = await invokeAllPages(api, "admin.provider.list", {});
  const credentials = asRecord(
    await invokeValue(api, "admin.provider.credentials", {}),
  );
  let inventory: JsonRecord | undefined;
  let personaError: string | undefined;
  try {
    inventory = asRecord(await invokeValue(api, "admin.persona.inventory", {}));
  } catch (error: unknown) {
    if (!(error instanceof DashboardApiError && error.code === "SCOPE_DENIED"))
      personaError = dashboardErrorMessage(error);
  }
  const revision = config?.value;
  if (typeof revision !== "number" || !Number.isSafeInteger(revision))
    throw new Error("Current configuration revision is unavailable.");
  return { revision, list, credentials, inventory, personaError };
}

async function write(
  api: DashboardApi,
  operation: string,
  input: JsonRecord,
  expectedConfigRevision?: number,
) {
  return asRecord(
    adminResultValue(
      await api.invokeWrite(
        operation,
        input,
        expectedConfigRevision === undefined
          ? undefined
          : { expectedConfigRevision },
      ),
    ),
  );
}

function testMessage(result?: JsonRecord): string {
  if (result?.status !== "passed")
    return providerDiagnostic(result?.diagnostic).message;
  return typeof result.dimensions === "number"
    ? `Test passed (${result.dimensions.toLocaleString()} dimensions).`
    : "Test passed.";
}

/** Tests a Provider and says how it went. */
export async function testProvider(
  api: DashboardApi,
  input: JsonRecord,
  revision?: number,
): Promise<string> {
  return testMessage(await write(api, "admin.provider.test", input, revision));
}

export async function removeProvider(
  api: DashboardApi,
  providerId: unknown,
  revision?: number,
): Promise<void> {
  await write(api, "admin.provider.remove", { providerId }, revision);
}

/** Says which Provider something went wrong with: several can be changed at
 *  once. */
async function named<T>(entry: Entry, run: () => Promise<T>): Promise<T> {
  try {
    return await run();
  } catch (failure: unknown) {
    throw new Error(`${entry.name}: ${dashboardErrorMessage(failure)}`);
  }
}

/** The settings an entry is to have. An endpoint or a model that is new is
 *  asked for its dimensions. */
async function resolve(
  api: DashboardApi,
  entry: Entry,
  held: number,
): Promise<JsonRecord> {
  const settings = edited(entry);
  if (!isVector(entry) || settings.dimensions !== undefined) return settings;
  const result = await write(api, "admin.provider.test", trial(entry), held);
  if (result?.status !== "passed") throw new Error(testMessage(result));
  if (typeof result.dimensions !== "number")
    throw new Error("The Worker did not report the endpoint's dimensions.");
  return { ...settings, dimensions: result.dimensions };
}

/** The plan for a selection, or none when the Worker already holds it. */
async function preview(
  api: DashboardApi,
  current: Selection,
  selection: Selection,
  held: number,
): Promise<Plan | undefined> {
  const result = await write(
    api,
    "admin.provider.select",
    { mode: "preview", ...selection, expectedConfigRevision: held },
    held,
  );
  if (result?.status === "already_selected") return undefined;
  if (
    result?.status !== "planned" ||
    typeof result.previewPlanHash !== "string" ||
    result.configRevision !== held
  )
    throw new Error("Provider selection preview is unavailable.");
  // What is deleted was judged from the selection on screen, so the Worker
  // must be changing from that same selection.
  const before = asRecord(result.previous);
  if (
    before?.generation !== current.generation ||
    before.vector !== current.vector
  )
    throw new Error("This changed since it was loaded. Try again.");
  return { selection, revision: held, hash: result.previewPlanHash };
}

/** Makes a planned selection, and answers with the revision it leaves. */
async function select(api: DashboardApi, plan: Plan): Promise<number> {
  const result = await write(
    api,
    "admin.provider.select",
    {
      mode: "apply",
      ...plan.selection,
      expectedConfigRevision: plan.revision,
      confirmedPlanHash: plan.hash,
    },
    plan.revision,
  );
  if (result?.status !== "applied" && result?.status !== "already_selected")
    throw new Error("Provider selection was not applied.");
  return typeof result.configRevision === "number"
    ? result.configRevision
    : plan.revision;
}

export interface SettingsChanges {
  /** The revision the page was read at. */
  readonly revision?: number;
  /** The selection the page was read with. */
  readonly current: Selection;
  /** Every entry on the page, changed or not. */
  readonly entries: readonly Entry[];
  /** What is chosen anew: null is Off, and absent keeps what is in use. */
  readonly vector?: Entry | null;
  readonly model?: Entry | null;
  readonly persona?: string | null;
}

/** Told of each change as soon as the Worker holds it, so that the page can
 *  drop it from what is left even if a later one fails. */
export interface SettingsProgress {
  /** `summary` is the Provider as it is listed from now on. */
  readonly onSaved: (entry: Entry, summary: JsonRecord) => void;
  /** Without a selection, the Worker already held the chosen one. */
  readonly onSelected: (selection?: Selection) => void;
  readonly onPersona: (result?: JsonRecord) => void;
}

/** Applies the changes one after another, each from the revision the one
 *  before it left. The first that fails stops the rest. */
export async function applySettings(
  api: DashboardApi,
  request: SettingsChanges,
  progress: SettingsProgress,
): Promise<void> {
  const { current, entries, vector, model, persona } = request;
  if (request.revision === undefined)
    throw new Error("Current configuration revision is unavailable.");
  let held = request.revision;
  /** The IDs of what this registers, by the entry's key. */
  const ids = new Map<string, string>();
  const send = async (entry: Entry, settings: JsonRecord) => {
    const reply = await write(
      api,
      entry.registered ? "admin.provider.update" : "admin.provider.add",
      settings,
      held,
    );
    const summary = entry.registered ? asRecord(reply?.provider) : reply;
    if (!summary) throw new Error("The Provider was not saved.");
    // Someone else's change in between is not in it, and stops the rest.
    if (typeof reply?.configRevision === "number") held = reply.configRevision;
    if (!entry.registered) ids.set(entry.key, stringValue(summary.providerId));
    progress.onSaved(entry, summary);
  };
  // An AI model is registered the first time it is chosen.
  const changing = entries.filter(
    (entry) =>
      changes(entry).length > 0 || (entry === model && !entry.registered),
  );
  // Every endpoint is asked before anything is changed.
  const ready: (() => Promise<void>)[] = [];
  const afterwards: (() => Promise<void>)[] = [];
  for (const entry of changing) {
    const settings = await named(entry, () => resolve(api, entry, held));
    // What is in use changes last: if it is no longer used by then, no
    // Vectors are made for it.
    (isSelected(entry, current) ? afterwards : ready).push(() =>
      named(entry, () => send(entry, settings)),
    );
  }
  for (const change of ready) await change();
  if (vector !== undefined || model !== undefined) {
    const idOf = (entry: Entry | null) =>
      entry && (ids.get(entry.key) ?? stringValue(entry.settings.providerId));
    const plan = await preview(
      api,
      current,
      {
        vector: vector === undefined ? current.vector : idOf(vector),
        generation: model === undefined ? current.generation : idOf(model),
      },
      held,
    );
    if (plan) held = await select(api, plan);
    progress.onSelected(plan?.selection);
  }
  for (const change of afterwards) await change();
  if (persona !== undefined)
    progress.onPersona(
      await write(
        api,
        "admin.persona.select",
        { personaId: persona, dryRun: false, expectedConfigRevision: held },
        held,
      ),
    );
}
