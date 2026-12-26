import { asRecord, stringValue, type JsonRecord } from "./api.js";
import {
  changes,
  edited,
  target,
  valueOf,
  type Edit,
  type Entry,
} from "./provider-edit.js";
import { itemsValue } from "./view-shared.js";

export type Selection = { generation: string | null; vector: string | null };
/** What is typed into the settings and not applied yet, by the edit's key. */
export type Edits = Readonly<Record<string, Edit>>;

export const vectorKey = (id: unknown) => `vector ${stringValue(id)}`;
export const modelKey = (model: unknown) => `ai ${stringValue(model)}`;
/** The Provider and where its key is sent, which an AI model decides. */
const editKey = ({ providerId, endpoint, model }: JsonRecord) =>
  JSON.stringify([providerId, endpoint, model]);
/** A Vector Provider that is not registered yet. */
const NEW = "new ";
export const newKey = (count: number) => `${NEW}${count}`;
export const isNew = (key: string) => key.startsWith(NEW);

/** A listed Provider's settings, as the Worker takes them back. */
function settingsOf(provider: JsonRecord): JsonRecord {
  const settings = { ...provider };
  for (const reported of ["state", "createdAt", "observation"])
    delete settings[reported];
  return settings;
}

/** The entry of a Vector Provider that is not registered yet. */
export function newVector(key: string, edits: Edits): Entry {
  const entry = {
    key,
    editKey: key,
    settings: { kind: "http_embedding" },
    registered: false,
    edit: edits[key] ?? {},
  };
  const name = valueOf(entry, "providerId") || valueOf(entry, "modelId");
  return { ...entry, name: name || "New Provider" };
}

/** The Providers the Worker selected. */
export function selectionOf(list?: JsonRecord): Selection {
  const selected = asRecord(list?.selection);
  return {
    generation: stringValue(selected?.generation, "") || null,
    vector: stringValue(selected?.vector, "") || null,
  };
}

/** The rows of the page: what the Worker holds, with what is typed over it. */
export function settingsEntries(
  list: JsonRecord | undefined,
  credentials: JsonRecord | undefined,
  edits: Edits,
): { readonly vectors: Entry[]; readonly models: Entry[] } {
  const providers = itemsValue(list);
  const generations = providers.filter((item) => item.kind === "generation");
  const { generation } = selectionOf(list);
  /** Where each Provider's API key comes from. */
  const keys = new Map(
    itemsValue(credentials?.providers).map((item) => [item.providerId, item]),
  );
  /** The registered Provider a model's row stands for: the one in use, then
   *  the one this page registers under the model's name, then any other. */
  const providerFor = (model: unknown) => {
    const same = generations.filter((item) => item.model === model);
    return (
      same.find((item) => item.providerId === generation) ??
      same.find((item) => item.providerId === model) ??
      same[0]
    );
  };
  return {
    vectors: [
      ...providers
        .filter((item) => item.kind === "http_embedding")
        .map((provider) => ({
          key: vectorKey(provider.providerId),
          editKey: editKey(provider),
          name: stringValue(provider.providerId),
          settings: settingsOf(provider),
          registered: true,
          state: provider.state,
          holder: keys.get(provider.providerId),
          edit: edits[editKey(provider)] ?? {},
        })),
      ...Object.keys(edits)
        .filter(isNew)
        .map((key) => newVector(key, edits))
        .filter((entry) => changes(entry).length > 0),
    ],
    models: itemsValue(credentials?.generationModels).map((model) => {
      const provider = providerFor(model.model);
      const settings = provider
        ? settingsOf(provider)
        : { kind: "generation", providerId: model.model, model: model.model };
      return {
        key: modelKey(model.model),
        editKey: editKey(settings),
        name: stringValue(model.model),
        settings,
        registered: !!provider,
        state: provider?.state,
        holder: keys.get(provider?.providerId) ?? model,
        edit: edits[editKey(settings)] ?? {},
      };
    }),
  };
}

export const isSelected = (
  { registered, settings }: Entry,
  { vector, generation }: Selection,
) =>
  registered && [vector, generation].includes(stringValue(settings.providerId));

/** What applying does to the stored Vectors. `from` is the Provider in use,
 *  and `to` the one chosen: `chosen` tells a choice from a change to the
 *  settings of the Provider in use. */
export function vectorEffect(
  from: Entry | undefined,
  to: Entry | undefined,
  chosen: boolean,
): string | undefined {
  if (!to) return from && "Vectors are deleted.";
  const before = from?.settings;
  const next = edited(to);
  const notice =
    chosen ||
    before?.endpoint !== next.endpoint ||
    before?.modelId !== next.modelId
      ? " For personas with embedding enabled, their background texts and each message to them will also be sent to the new Vector provider."
      : "";
  if (!before) return `Vectors are built.${notice}`;
  if (target(before) !== target(next))
    return next.dimensions === undefined &&
      target(before) === target({ ...next, dimensions: before.dimensions })
      ? `Vectors are kept if the dimensions stay the same.${notice}`
      : `Vectors are deleted and rebuilt.${notice}`;
  return chosen ? `Vectors are kept.${notice}` : undefined;
}

/** What applying a newly chosen AI model does, or Off without one. The
 *  knowledge made so far stays as the model before made it: the Worker
 *  rebuilds none of it. */
export function modelEffect(entry?: Entry): string {
  if (!entry) return "AI work stops.";
  const name = asRecord(entry.holder?.credential)?.variableName;
  const kept =
    "Existing knowledge is not rebuilt. Conversations and thoughts for personas with learning enabled will also be sent to the new generation provider.";
  return entry.holder?.credentialState === "missing" &&
    !entry.edit.apiKey &&
    typeof name === "string"
    ? `${kept} ${name} is not set.`
    : kept;
}
