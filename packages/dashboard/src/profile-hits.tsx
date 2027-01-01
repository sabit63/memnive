import type { MemorySearchItem } from "@memnive/contracts";
import type { SavedProfileSearch } from "./profile-search.js";
import { readMessage } from "./read-messages.js";
import { useScopeName } from "./scope-names.js";
import { capitalize, EmptyState, ReadDiagnostics } from "./view-shared.js";

function text(record: MemorySearchItem["record"]) {
  switch (record.kind) {
    case "memory":
      return record.excerpt.text;
    case "claim":
      return record.claim.text;
    case "entity":
      return [record.entity.name, record.description]
        .filter(Boolean)
        .join(" — ");
    case "topic":
      return record.title;
  }
}
export function ProfileHits({
  search,
  ranks,
  pick,
  showScope,
}: {
  search: SavedProfileSearch;
  ranks: ReadonlyMap<string, number>;
  pick: (hit: MemorySearchItem) => void;
  /** Name each hit's Scope: the search covered more than one. */
  showScope: boolean;
}) {
  const scopeName = useScopeName();
  const { result } = search;
  return (
    <section className="profile-hits graph-pane" aria-label="Search hits">
      <p className="knowledge-result-summary">
        <time dateTime={result.knownAt} title={result.knownAt}>
          {result.hits.length} / {result.candidates}
        </time>
        <span className="profile-hit-count" title="In this profile">
          {ranks.size}
        </span>
        <span
          className={`status-badge status-${result.searchRoute.lexical ? "on" : "off"}`}
        >
          Lexical
          {!result.searchRoute.lexical && (
            <span className="visually-hidden"> off</span>
          )}
        </span>
        <span
          className={`status-badge status-${result.searchRoute.semantic}`}
          title={readMessage(result.searchRoute.semantic)}
        >
          Semantic
        </span>
      </p>
      <ReadDiagnostics diagnostics={result.diagnostics} />
      {!result.hits.length && <EmptyState title="No results" />}
      <ol>
        {result.hits.map((hit, index) => {
          const { record } = hit;
          const subject =
            record.kind === "claim"
              ? record.entities.map((entity) => entity.name).join(", ")
              : record.kind === "entity"
                ? record.profile.name
                : undefined;
          return (
            <li key={hit.scopeId + hit.ref.kind + hit.ref.id}>
              <button
                className="profile-hit-row"
                data-in-profile={ranks.get(hit.ref.id) === index + 1}
                onClick={() => pick(hit)}
              >
                <span className="profile-hit-order">{index + 1}</span>
                <span>
                  <span className="profile-hit-text">{text(record)}</span>
                  <span className="profile-hit-meta">
                    <strong>{capitalize(record.kind)}</strong> ·{" "}
                    {showScope &&
                      scopeName(hit.scopeId) &&
                      `${scopeName(hit.scopeId)} · `}
                    {subject && `${subject} · `}Lexical {hit.lexical.toFixed(2)}
                    {hit.similarity !== undefined &&
                      ` · Similarity ${hit.similarity.toFixed(2)}`}
                    {hit.unverified && " · Unverified"}
                  </span>
                </span>
              </button>
            </li>
          );
        })}
      </ol>
    </section>
  );
}
