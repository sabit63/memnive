import {
  adminOperationSchemas,
  type AdminOperationOutput,
} from "@memnive/contracts";
import { useId, useState } from "react";
import { adminResultValue, type DashboardApi, type JsonRecord } from "./api.js";
import { IconButton } from "./icon-button.js";
import { PersonaIcon } from "./persona-icon.js";
import { dashboardErrorMessage } from "./read-messages.js";
import { scopePaths } from "./view-shared.js";

/** Where each persona is used: the default, then each selected directory.
 *  A row is saved as it changes. */
export function PersonaUse({
  api,
  inventory,
  scopes,
  fixedDefault,
  busy,
  onSaving,
  onError,
  reload,
}: {
  readonly api: DashboardApi;
  readonly inventory: AdminOperationOutput<"admin.persona.inventory">;
  /** Their directories on this device are offered to a new selection. */
  readonly scopes: readonly JsonRecord[];
  /** The default is the server's, shown and not chosen here. */
  readonly fixedDefault: boolean;
  /** A row is being saved, or the inventory is being read again. */
  readonly busy: boolean;
  /** Told while a row is being saved, until the inventory is read again. */
  readonly onSaving: (saving: boolean) => void;
  /** Told why a row was not saved. */
  readonly onError: (message: string) => void;
  /** Reads the inventory again and keeps the table on screen meanwhile. */
  readonly reload: () => Promise<void>;
}) {
  const [directory, setDirectory] = useState("");
  const [persona, setPersona] = useState<string | null>();
  const form = useId();
  const list = useId();
  const directories = Object.entries(inventory.personaDirectories);
  const open = inventory.personas.flatMap((item) =>
    item.available
      ? [{ id: item.personaId, name: item.seedName ?? item.personaId }]
      : [],
  );
  const named = (name: string) =>
    open.filter((item) => item.name === name).length;
  /** The picture of the persona a select names. Off keeps the room empty, so
   *  that the selects stay in line. */
  const picture = (id: string | null) => {
    if (id === null) return <span className="persona-icon" data-size="small" />;
    const item = inventory.personas.find((entry) => entry.personaId === id);
    return <PersonaIcon icon={item?.icon ?? null} />;
  };
  const options = (
    <>
      <option value="">Off</option>
      {open.map(({ id, name }) => (
        <option key={id} value={id}>
          {named(name) === 1 ? name : `${name} (${id})`}
        </option>
      ))}
    </>
  );
  const paths = [
    ...new Set(
      scopes
        .flatMap((scope) => scopePaths(scope))
        .filter(({ device }) => !device)
        .map(({ path }) => path),
    ),
  ]
    .filter((path) => !(path in inventory.personaDirectories))
    .sort();
  // A new selection starts at a persona: Off is the rarer wish.
  const added =
    persona === null || open.some(({ id }) => id === persona)
      ? (persona as string | null)
      : (open[0]?.id ?? null);

  /** Null uses no persona, and a directory without a persona loses its
   *  selection. Tells whether it was saved. */
  async function select(
    chosen: string | null | undefined,
    path?: string,
  ): Promise<boolean> {
    const revision = inventory.configRevision;
    onSaving(true);
    try {
      const result = await api.invokeWrite(
        "admin.persona.select",
        {
          ...(path !== undefined && { directory: path }),
          ...(chosen !== undefined && { personaId: chosen }),
          dryRun: false,
          expectedConfigRevision: revision,
        },
        { expectedConfigRevision: revision },
      );
      if (
        !adminOperationSchemas["admin.persona.select"].output.safeParse(
          adminResultValue(result),
        ).success
      )
        throw new Error("Invalid persona response.");
      return true;
    } catch (failure) {
      onError(dashboardErrorMessage(failure));
      return false;
    } finally {
      await reload();
      onSaving(false);
    }
  }

  /** The choice of one place. A persona that cannot be opened stays what
   *  the place names. */
  const choice = (
    label: string,
    id: string | null,
    path?: string,
    fixed = false,
  ) => {
    const gone = id !== null && !open.some((item) => item.id === id);
    return (
      <span className="persona-choice">
        {picture(id)}
        <select
          aria-label={label}
          value={id ?? ""}
          disabled={busy || fixed}
          onChange={(event) => void select(event.target.value || null, path)}
        >
          {options}
          {gone && <option value={id}>{id}</option>}
        </select>
        {gone && <small>Unavailable</small>}
      </span>
    );
  };
  return (
    <div className="panel table-wrap">
      <table className="list data-table stack-table use-table">
        <thead>
          <tr>
            <th>Directory</th>
            <th>Persona</th>
            <th className="fit" />
          </tr>
        </thead>
        <tbody>
          <tr>
            <td>Default</td>
            <td>
              {choice(
                "Default persona",
                inventory.personaId,
                undefined,
                fixedDefault,
              )}
            </td>
            <td className="row-action fit" />
          </tr>
          {directories.map(([path, id]) => (
            <tr key={path}>
              <td className="break">
                <code>{path}</code>
              </td>
              <td>{choice(`Persona in ${path}`, id, path)}</td>
              <td className="row-action fit">
                <IconButton
                  className="button ghost"
                  icon="close"
                  label={`Remove ${path}`}
                  disabled={busy}
                  onClick={() => void select(undefined, path)}
                />
              </td>
            </tr>
          ))}
          <tr>
            <td>
              <input
                type="text"
                form={form}
                list={list}
                aria-label="Directory"
                autoComplete="off"
                spellCheck={false}
                value={directory}
                disabled={busy}
                onChange={(event) => setDirectory(event.target.value)}
              />
              <datalist id={list}>
                {paths.map((path) => (
                  <option key={path} value={path} />
                ))}
              </datalist>
            </td>
            <td>
              <span className="persona-choice">
                {picture(added)}
                <select
                  aria-label="Persona in the directory"
                  value={added ?? ""}
                  disabled={busy}
                  onChange={(event) => setPersona(event.target.value || null)}
                >
                  {options}
                </select>
              </span>
            </td>
            <td className="row-action fit">
              <form
                id={form}
                onSubmit={(event) => {
                  event.preventDefault();
                  // Sent as typed: a space may end a directory's name.
                  if (directory.trim())
                    void select(added, directory).then(
                      (saved) => saved && setDirectory(""),
                    );
                }}
              >
                <IconButton
                  type="submit"
                  className="button ghost"
                  icon="plus"
                  label="Add directory"
                  disabled={busy || !directory.trim()}
                />
              </form>
            </td>
          </tr>
        </tbody>
      </table>
    </div>
  );
}
