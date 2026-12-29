import { useEffect, useState } from "react";
import type { MemorySearchOutput } from "@memnive/contracts";
import type { DashboardApi } from "./api.js";
import { LoadingState, ErrorState } from "./view-shared.js";
import { IconButton } from "./icon-button.js";
import {
  SearchFilters,
  defaultForm,
  rankedInput,
  type SearchForm,
} from "./search-filters.js";
import { useSearchResults } from "./search-results.js";

export interface SavedProfileSearch {
  form: SearchForm;
  result: MemorySearchOutput;
}

export function useProfileSearch(
  api: DashboardApi,
  scopeId: string | undefined,
  saved: SavedProfileSearch | undefined,
  save: ((value?: SavedProfileSearch) => void) | undefined,
  on: {
    /** A search was sent. */
    start: () => void;
    /** Its hits arrived. */
    results: () => void;
    /** The query was emptied. */
    clear: () => void;
  },
) {
  const [form, setForm] = useState(saved?.form ?? defaultForm);
  const { completed, loading, error, failure, run, clear, abort } =
    useSearchResults(saved, (value) => {
      save?.(value);
      on.results();
    });
  useEffect(() => abort, [abort]);

  function search(next: SearchForm) {
    if (!next.query.trim()) return;
    on.start();
    return run(async (signal) => {
      const result = await api.read(
        "memory.search",
        rankedInput(next),
        scopeId,
        signal,
      );
      return { form: next, result };
    });
  }
  function update<K extends keyof SearchForm>(key: K, value: SearchForm[K]) {
    setForm((current) => ({ ...current, [key]: value }));
    if (key === "query" && typeof value === "string" && !value.trim()) {
      clear();
      save?.();
      on.clear();
    }
  }
  function subject(id: string, name: string) {
    const next = { ...form, appliesTo: id, subjectName: name };
    setForm(next);
    if (next.query.trim()) void search(next);
  }
  return {
    form,
    completed,
    loading,
    error,
    failure,
    update,
    subject,
    submit: () => void search(form),
  };
}

export function ProfileSearchForm({
  search,
}: {
  search: ReturnType<typeof useProfileSearch>;
}) {
  const { form, update } = search;
  return (
    <form
      className="search-form"
      onSubmit={(e) => {
        e.preventDefault();
        search.submit();
      }}
    >
      <div className="search-query-row">
        <div className="field">
          <input
            type="search"
            aria-label="Query"
            maxLength={2000}
            value={form.query}
            onChange={(e) => update("query", e.target.value)}
          />
        </div>
        <IconButton
          icon="search"
          label="Search"
          type="submit"
          disabled={!form.query.trim()}
        />
      </div>
      <SearchFilters
        mode="graph"
        form={form}
        update={update}
        failure={search.failure}
      />
      {search.loading && <LoadingState message="Searching…" />}
      {search.error && <ErrorState message={search.error} />}
    </form>
  );
}
