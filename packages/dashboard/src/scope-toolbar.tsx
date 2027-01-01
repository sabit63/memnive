import type { ReactElement } from "react";
import { stringValue, type JsonRecord } from "./api.js";
import { scopeName, shortId } from "./view-shared.js";

export function ScopeToolbar({
  selectedScopeId,
  scopes,
  scopesLoading,
  onScopeChange,
}: {
  readonly selectedScopeId: string;
  readonly scopes: readonly JsonRecord[];
  readonly scopesLoading: boolean;
  readonly onScopeChange: (scope: string) => void;
}): ReactElement {
  const selectedScope = scopes.find(
    (item) => stringValue(item.scopeId, "") === selectedScopeId,
  );
  const mains = scopes.filter((item) => !item.logOf);
  const mainId = stringValue(selectedScope?.logOf, selectedScopeId);
  const main = mains.find((item) => item.scopeId === mainId);
  const logId = stringValue(main?.logScopeId, "");
  const log = scopes.find((item) => item.scopeId === logId);
  const nameCounts = new Map<string, number>();
  for (const scope of mains) {
    const name = scopeName(scope);
    nameCounts.set(name, (nameCounts.get(name) ?? 0) + 1);
  }
  return (
    <section className="scope-toolbar" aria-label="Scope selection">
      <span className="nav-group" aria-hidden="true">
        Scope views
      </span>
      <label className="visually-hidden" htmlFor="scope-combobox">
        Scope
      </label>
      <div className="scope-choice">
        <select
          id="scope-combobox"
          aria-busy={scopesLoading}
          value={mainId}
          onChange={(event) => onScopeChange(event.target.value)}
        >
          <option value="">All scopes</option>
          {mainId && main === undefined ? (
            <option value={mainId}>
              {scopesLoading ? "Loading scope…" : "Selected scope unavailable"}
            </option>
          ) : null}
          {mains.map((item) => {
            const name = scopeName(item);
            const id = stringValue(item.scopeId, "");
            return (
              <option key={id} value={id}>
                {nameCounts.get(name) === 1 ? name : `${name} (${id})`}
              </option>
            );
          })}
        </select>
      </div>
      {log && (
        <div className="seg" role="group" aria-label="Scope contents">
          {(
            [
              [mainId, "Knowledge"],
              [logId, "Log"],
            ] as const
          ).map(([id, label]) => (
            <button
              type="button"
              key={id}
              className="button secondary"
              aria-pressed={selectedScopeId === id}
              onClick={() => onScopeChange(id)}
            >
              {label}
            </button>
          ))}
        </div>
      )}
      <span id="scope-status" className="visually-hidden" role="status">
        {selectedScopeId ? `Scope: ${shortId(selectedScopeId)}` : "All scopes"}
      </span>
    </section>
  );
}
