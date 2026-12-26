import { asRecord, stringValue, type JsonRecord } from "./api.js";

interface Field {
  readonly label: string;
}
interface NumberField extends Field {
  /** What the Worker uses when the setting is left out. */
  readonly fallback: number;
  readonly min: number;
  readonly max: number;
  /** A number that need not be whole. */
  readonly step?: "any";
}

const texts = {
  providerId: { label: "Provider ID" },
  modelId: { label: "Model ID" },
  endpoint: { label: "Endpoint" },
} satisfies Record<string, Field>;
export const numbers = {
  timeoutSeconds: {
    label: "Timeout (seconds)",
    fallback: 30,
    min: 1,
    max: 1800,
  },
  maxChars: {
    label: "Maximum characters",
    fallback: 1500,
    min: 1,
    max: 4294967295,
  },
  minSimilarity: {
    label: "Minimum similarity",
    fallback: 0.78,
    min: 0,
    max: 1,
    step: "any",
  },
  entityMinSimilarity: {
    label: "Minimum Entity similarity",
    fallback: 0.8,
    min: 0,
    max: 1,
    step: "any",
  },
} satisfies Record<string, NumberField>;

export type NumberName = keyof typeof numbers;
export type FieldName = keyof typeof texts | NumberName;
const numberFields = Object.entries(numbers) as [NumberName, NumberField][];

/** What is typed over a Provider's settings and not applied yet. An empty API
 *  key takes the saved one away. */
export type Edit = { readonly [name in FieldName | "apiKey"]?: string };

/** A Provider on the page: a registered one, a new one, or an AI model, which
 *  is registered the first time something is applied to it. */
export interface Entry {
  /** Stands for it on the page, where a new Provider has no ID yet. */
  readonly key: string;
  /** What its edit belongs to. An API key typed for one Provider and endpoint
   *  must not reach another that takes the same place on the page. */
  readonly editKey: string;
  readonly name: string;
  /** The settings it starts from: the registered ones, or those of a new one. */
  readonly settings: JsonRecord;
  readonly registered: boolean;
  readonly state?: unknown;
  /** Where the API key comes from. */
  readonly holder?: JsonRecord;
  readonly edit: Edit;
}

export const isVector = ({ settings }: Pick<Entry, "settings">) =>
  settings.kind === "http_embedding";
export const hasSavedKey = ({ holder }: Pick<Entry, "holder">) =>
  holder?.credentialState === "saved";

function original(settings: JsonRecord, name: FieldName): string {
  const value =
    settings[name] ??
    (name in numbers ? numbers[name as NumberName].fallback : "");
  return typeof value === "number" ? String(value) : stringValue(value, "");
}

type Edited = Pick<Entry, "settings" | "edit">;
/** The text a setting's field shows. */
export const shown = ({ settings, edit }: Edited, name: FieldName) =>
  edit[name] ?? original(settings, name);
/** What a setting is to be: what was typed counts without its outer spaces. */
export const valueOf = ({ settings, edit }: Edited, name: FieldName) =>
  edit[name]?.trim() ?? original(settings, name);

function isChanged(entry: Edited, name: FieldName): boolean {
  const from = original(entry.settings, name);
  const to = valueOf(entry, name);
  return name in numbers
    ? to === "" || Number(from) !== Number(to)
    : from !== to;
}
export const changesKey = (entry: Pick<Entry, "holder" | "edit">) =>
  Boolean(entry.edit.apiKey) ||
  (entry.edit.apiKey === "" && hasSavedKey(entry));

export function changesOrigin(entry: Entry): boolean {
  if (!entry.registered || !isVector(entry)) return false;
  const from = original(entry.settings, "endpoint");
  const to = valueOf(entry, "endpoint");
  return (
    URL.canParse(from) &&
    URL.canParse(to) &&
    new URL(from).origin !== new URL(to).origin
  );
}

export const needsKeyDecision = (entry: Entry) =>
  changesOrigin(entry) && hasSavedKey(entry) && !changesKey(entry);

/** The edit without what changes nothing: kept, that would turn into a change
 *  once the Worker's settings moved. While a field is typed into it stays, as
 *  0.80 is on the way from 0.8 to 0.805. */
export const settled = (entry: Entry): Edit =>
  Object.fromEntries(
    Object.entries(entry.edit).filter(([name]) =>
      name === "apiKey"
        ? changesKey(entry)
        : isChanged(entry, name as FieldName),
    ),
  );

/** What an edit changes, one line for each setting. The API key is only named. */
export function changes(
  entry: Pick<Entry, "settings" | "holder" | "edit">,
): string[] {
  const fields = { ...texts, ...numbers };
  return [
    ...(Object.keys(fields) as FieldName[])
      .filter((name) => isChanged(entry, name))
      .map((name) => {
        const from = original(entry.settings, name);
        return `${fields[name].label}: ${from && `${from} → `}${valueOf(entry, name)}`;
      }),
    ...(changesKey(entry)
      ? [
          `API key: ${!entry.edit.apiKey ? "removed" : hasSavedKey(entry) ? "changed" : "set"}`,
        ]
      : []),
  ];
}

/** An endpoint as the Worker takes it: without sign-in details, a query or a
 *  fragment. */
export const endpointPattern = "https?:\\/\\/[^\\/?#@\\s]+(?:\\/[^?#\\s]*)?";
const endpointForm = new RegExp(`^${endpointPattern}$`, "u");

/** Whether the fields hold what the Worker can take. */
export function isComplete(entry: Entry): boolean {
  if (needsKeyDecision(entry)) return false;
  if (entry.edit.apiKey && !/^[!-~]+$/u.test(entry.edit.apiKey)) return false;
  if (!isVector(entry)) return true;
  return (
    valueOf(entry, "modelId") !== "" &&
    URL.canParse(valueOf(entry, "endpoint")) &&
    endpointForm.test(valueOf(entry, "endpoint")) &&
    numberFields.every(([name, { min, max, step }]) => {
      const text = valueOf(entry, name);
      const value = Number(text);
      return (
        text !== "" &&
        value >= min &&
        value <= max &&
        (step === "any" || Number.isInteger(value))
      );
    })
  );
}

/** The settings with the edit applied, as the Worker takes them. An endpoint
 *  or a model that is new has no dimensions yet: its endpoint tells them. */
export function edited(entry: Entry): JsonRecord {
  const { settings, registered, holder, edit } = entry;
  const credential = asRecord(holder?.credential);
  const input: JsonRecord = {
    ...settings,
    ...(registered && credential && !changesOrigin(entry) && { credential }),
    // Left out, the saved key stays.
    ...(edit.apiKey
      ? { apiKey: edit.apiKey }
      : edit.apiKey === "" && registered && { apiKey: null }),
  };
  if (!isVector(entry)) return input;
  const endpoint = valueOf(entry, "endpoint");
  const modelId = valueOf(entry, "modelId");
  const { dimensions, ...rest } = input;
  return {
    ...rest,
    providerId: valueOf(entry, "providerId") || modelId,
    endpoint,
    modelId,
    ...(endpoint === settings.endpoint &&
      modelId === settings.modelId && { dimensions }),
    ...Object.fromEntries(
      numberFields.map(([name]) => [name, Number(valueOf(entry, name))]),
    ),
  };
}

/** What a Vector is made for. Providers that agree here share the stored
 *  Vectors, so changing between them deletes none. */
export const target = (provider: JsonRecord) =>
  JSON.stringify([
    provider.endpoint,
    provider.modelId,
    provider.dimensions,
    provider.maxChars,
  ]);

/** What the Worker tests when the settings are not registered as they are. */
export function trial(entry: Entry): JsonRecord {
  const { providerId, ...configuration } = edited(entry);
  return {
    providerId,
    // A new Provider can be given an ID in use, whose saved key is not meant
    // for this endpoint.
    configuration: {
      ...(!entry.registered && { apiKey: null }),
      ...configuration,
    },
  };
}
