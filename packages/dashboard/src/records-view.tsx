import { useEffect, useEffectEvent, useRef, useState } from "react";
import type { MemoryFindInput, MemoryFindOutput } from "@memnive/contracts";
import type { DashboardApi } from "./api.js";
import type { GraphTarget } from "./graph-view.js";
import { DetailsFoldButton, usePaneSize } from "./detail-pane.js";
import { IconButton } from "./icon-button.js";
import { KnowledgeNodeDetails } from "./knowledge-node-details.js";
import { relatedEntity } from "./record-profile.js";
import { useScopeName } from "./scope-names.js";
import { dashboardErrorMessage } from "./read-messages.js";
import {
  SearchFilters,
  defaultForm,
  findInput,
  type SearchForm,
} from "./search-filters.js";
import { useSearchResults } from "./search-results.js";
import {
  PageHeader,
  LoadingState,
  ErrorState,
  EmptyState,
  ReadDiagnostics,
  capitalize,
  clip,
  formatDate,
} from "./view-shared.js";

export interface SavedRecords {
  form: SearchForm;
  input: MemoryFindInput;
  result: MemoryFindOutput;
}
type Item = MemoryFindOutput["hits"][number];
type OpenGraph = (target: GraphTarget, scopeId: string) => void;

function RecordDetails({
  api,
  item,
  knownAt,
  openGraph,
  folded,
  onFold,
}: {
  api: DashboardApi;
  item: Item;
  knownAt: string;
  openGraph: OpenGraph;
  folded: boolean;
  onFold: () => void;
}) {
  const { kind, id } = item.ref;
  const [center, setCenter] = useState<string | undefined>(
    kind === "entity" ? id : undefined,
  );
  const [error, setError] = useState<string>();
  useEffect(() => {
    if (kind !== "claim" && kind !== "topic") return;
    const controller = new AbortController();
    void relatedEntity(
      api,
      { kind, id },
      item.scopeId,
      knownAt,
      controller.signal,
    )
      .then((entity) => {
        if (!controller.signal.aborted) setCenter(entity);
      })
      .catch((failure: unknown) => {
        if (!controller.signal.aborted)
          setError(dashboardErrorMessage(failure));
      });
    return () => controller.abort();
  }, [api, kind, id, item.scopeId, knownAt]);
  return (
    <div className="knowledge-detail detail-stack" data-folded={folded}>
      <DetailsFoldButton folded={folded} onToggle={onFold} />
      <KnowledgeNodeDetails
        api={api}
        target={{ ref: item.ref }}
        scopeId={item.scopeId}
        knownAt={knownAt}
        actions={
          center && (
            <IconButton
              className="button secondary"
              icon="graph"
              label="Open in graph"
              onClick={() =>
                openGraph(
                  {
                    entity: center,
                    ...(kind === "topic" && { topic: id }),
                    ...(kind === "claim" && { claim: id }),
                    knownAt,
                  },
                  item.scopeId,
                )
              }
            />
          )
        }
        showSources
      >
        {error && <ErrorState message={error} />}
      </KnowledgeNodeDetails>
    </div>
  );
}

export function RecordsView({
  api,
  scopeId,
  refresh,
  saved,
  onSave,
  onOpenGraph,
}: {
  api: DashboardApi;
  scopeId?: string;
  refresh: number;
  saved?: SavedRecords;
  onSave: (value: SavedRecords) => void;
  onOpenGraph: OpenGraph;
}) {
  const scopeName = useScopeName();
  const [form, setForm] = useState(saved?.form ?? defaultForm);
  const {
    completed: list,
    loading,
    error,
    failure,
    run,
    abort,
  } = useSearchResults(saved, onSave);
  const [selected, setSelected] = useState<Item>();
  // The details fold to a strip at the edge until a record is picked or they
  // are opened again.
  const [folded, setFolded] = useState(false);
  const pane = usePaneSize({
    name: "records",
    side: "start",
    initial: 420,
    least: 320,
    rest: 280,
  });
  function load(submitted: SearchForm, previous?: SavedRecords) {
    if (!previous) setSelected(undefined);
    return run(async (signal) => {
      const input = previous?.input ?? findInput(submitted);
      const page = await api.read(
        "memory.find",
        previous ? { ...input, cursor: previous.result.nextCursor } : input,
        scopeId,
        signal,
      );
      return {
        form: submitted,
        input,
        result: previous
          ? { ...page, hits: [...previous.result.hits, ...page.hits] }
          : page,
      };
    });
  }
  const lastRefresh = useRef(refresh);
  const reload = useEffectEvent(() => {
    if (!saved || refresh !== lastRefresh.current)
      void load(saved?.form ?? defaultForm);
    lastRefresh.current = refresh;
  });
  useEffect(() => {
    reload();
    return abort;
  }, [api, scopeId, refresh, abort]);
  return (
    <div
      className="records-panes"
      data-pane={selected && folded ? "folded" : undefined}
      ref={pane.ref}
      style={pane.style}
    >
      {!(selected && folded) && pane.resizer}
      <div className="records-list-pane">
        <PageHeader title="Records">
          {list && (
            <span className="muted">{list.result.hits.length} loaded</span>
          )}
        </PageHeader>
        <form
          className="search-form"
          onSubmit={(e) => {
            e.preventDefault();
            void load(form);
          }}
        >
          <div className="search-query-row">
            <div className="field">
              <input
                type="search"
                aria-label="Words"
                value={form.query}
                onChange={(e) => setForm({ ...form, query: e.target.value })}
              />
            </div>
            <IconButton
              icon="search"
              label="Find records"
              type="submit"
              disabled={loading}
            />
          </div>
          <SearchFilters
            mode="records"
            form={form}
            update={(key, value) =>
              setForm((current) => ({ ...current, [key]: value }))
            }
            failure={failure}
          />
        </form>
        {loading && <LoadingState message="Loading records…" />}
        {error && <ErrorState message={error} />}
        {list && (
          <section aria-label="Records">
            <ReadDiagnostics diagnostics={list.result.diagnostics} />
            {list.result.hits.length === 0 ? (
              <EmptyState title="No results" />
            ) : (
              <ul className="knowledge-results">
                {list.result.hits.map((item) => (
                  <li
                    className="knowledge-result"
                    key={item.scopeId + item.ref.kind + item.ref.id}
                    data-selected={item === selected}
                  >
                    <span className={`knowledge-kind ${item.ref.kind}`}>
                      {capitalize(item.ref.kind)}
                    </span>
                    <small className="muted">
                      {[
                        formatDate(item.at),
                        !scopeId && scopeName(item.scopeId),
                      ]
                        .filter(Boolean)
                        .join(" · ")}
                    </small>
                    <button
                      className="knowledge-result-title"
                      aria-current={selected === item || undefined}
                      onClick={() => {
                        setSelected(item);
                        setFolded(false);
                      }}
                    >
                      <span>
                        {item.ref.kind === "memory"
                          ? clip(item.excerpt.text)
                          : item.excerpt.text}
                      </span>
                    </button>
                  </li>
                ))}
              </ul>
            )}
            {list.result.nextCursor && (
              <div className="button-row">
                <IconButton
                  icon="more"
                  className="button secondary"
                  label="Load more"
                  disabled={loading}
                  onClick={() => void load(list.form, list)}
                />
              </div>
            )}
          </section>
        )}
      </div>
      {list && selected && (
        <RecordDetails
          key={selected.scopeId + selected.ref.kind + selected.ref.id}
          api={api}
          item={selected}
          knownAt={list.result.knownAt}
          openGraph={onOpenGraph}
          folded={folded}
          onFold={() => setFolded(!folded)}
        />
      )}
    </div>
  );
}
