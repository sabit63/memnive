import { useEffect, useRef } from "react";
import { DateTimeInput } from "./date-time-input.js";
import type {
  MemorySearchInput,
  MemoryFindInput,
  MemoryKind,
  MemoryGetInput,
} from "@memnive/contracts";
import { capitalize, isoDateValue } from "./view-shared.js";
import { SearchTime, timeFilterChips } from "./search-time.js";

type PeriodMode = "none" | "period";
type Target = MemoryGetInput["target"];
const positions = [
  "asserted",
  "proposed",
  "planned",
  "approved",
  "performed",
  "withdrawn",
  "unconfirmed",
] as const;
type Conditions = NonNullable<MemorySearchInput["conditions"]>;

/** A filter value that no search can be made from. */
export class SearchFilterError extends Error {}

function date(value: string) {
  const iso = isoDateValue(value);
  if (value && !iso)
    throw new SearchFilterError("Enter a valid date and time.");
  return iso;
}

const kinds = ["memory", "claim", "topic", "entity"] as const;
const recencyOptions = [
  { value: "at", label: "Observed" },
  { value: "recorded", label: "Known" },
  { value: "validFrom", label: "Valid from" },
  { value: "expiry", label: "Valid to" },
] as const;

export interface SearchForm {
  query: string;
  limit: number;
  selectedKinds: MemoryKind[];
  includeUnknown: boolean;
  includeRepresented: boolean;
  observedMode: PeriodMode;
  savedFrom: string;
  savedTo: string;
  recency?: NonNullable<MemorySearchInput["ranking"]>["recency"];
  nearTime: string;
  occurredMode: PeriodMode;
  occurredFrom: string;
  occurredTo: string;
  position?: Conditions["position"];
  validMode: "none" | "at" | "period";
  validFirst: string;
  validLast: string;
  validMatch: "overlap" | "covers";
  relatedTo?: Target;
  appliesTo?: string;
  subjectName?: string;
}

export const defaultForm: SearchForm = {
  query: "",
  limit: 20,
  selectedKinds: [],
  includeUnknown: true,
  includeRepresented: false,
  observedMode: "none",
  savedFrom: "",
  savedTo: "",
  nearTime: "",
  occurredMode: "none",
  occurredFrom: "",
  occurredTo: "",
  validMode: "none",
  validFirst: "",
  validLast: "",
  validMatch: "overlap",
};

function sharedInput(form: SearchForm) {
  const from =
    form.observedMode === "period" ? date(form.savedFrom) : undefined;
  const to = form.observedMode === "period" ? date(form.savedTo) : undefined;
  if (from && to && from >= to)
    throw new SearchFilterError(
      "A period must start before it ends. End times are exclusive.",
    );
  return {
    limit: form.limit,
    period: from || to ? { from, to } : undefined,
  };
}

export function findInput(form: SearchForm): MemoryFindInput {
  const shared = sharedInput(form);
  const targets = form.selectedKinds.length
    ? form.selectedKinds
    : ["memory", "claim"];
  const input = {
    ...shared,
    targets: {
      memory: targets.includes("memory"),
      claim: targets.includes("claim"),
      topic: targets.includes("topic"),
      entity: targets.includes("entity"),
    },
  };
  const words = form.query.trim();
  return words
    ? { ...input, words }
    : { ...input, period: shared.period ?? {} };
}

export function rankedInput(form: SearchForm): MemorySearchInput {
  const {
    selectedKinds,
    includeRepresented,
    includeUnknown,
    relatedTo,
    appliesTo,
    position,
    occurredFrom,
    occurredTo,
    validMode,
    validFirst,
    validLast,
    validMatch,
    recency,
  } = form;
  const occurredPeriod =
    form.occurredMode === "period"
      ? requiredPeriod(occurredFrom, occurredTo)
      : undefined;
  let validity: Conditions["validity"];
  if (validMode === "at") {
    const at = date(validFirst);
    if (!at) throw new SearchFilterError("Enter an applicability time.");
    validity = { kind: "at", at };
  } else if (validMode === "period") {
    validity = {
      kind: "period",
      range: requiredPeriod(validFirst, validLast),
      mode: validMatch,
    };
  }
  const nearTime = date(form.nearTime);
  return {
    ...sharedInput(form),
    query: form.query.trim(),
    scope: {
      kinds: selectedKinds.length ? selectedKinds : undefined,
      includeRepresented,
    },
    conditions: {
      includeUnknown,
      relatedTo,
      appliesTo,
      position,
      occurredPeriod,
      validity,
    },
    ranking: recency || nearTime ? { recency, nearTime } : undefined,
  };
}

function requiredPeriod(start: string, end: string) {
  const from = date(start);
  const to = date(end);
  if (!from || !to || from >= to)
    throw new SearchFilterError(
      "Enter both period boundaries in chronological order. End times are exclusive.",
    );
  return { from, to };
}

export interface SearchFilterProps {
  form: SearchForm;
  update: <K extends keyof SearchForm>(key: K, value: SearchForm[K]) => void;
  mode: "graph" | "records";
}

export function SearchFilters({
  failure,
  ...props
}: SearchFilterProps & {
  /** What the latest search threw. */
  failure: unknown;
}) {
  const { form, update, mode } = props;
  const filters = useRef<HTMLDetailsElement>(null);
  // The browser knows nothing of these, so they fire no invalid event.
  useEffect(() => {
    if (failure instanceof SearchFilterError && filters.current)
      filters.current.open = true;
  }, [failure]);
  const {
    limit,
    selectedKinds,
    includeUnknown,
    includeRepresented,
    recency,
    nearTime,
    position,
  } = form;
  const chips = timeFilterChips(props);
  return (
    <>
      {(chips.length > 0 || form.relatedTo || form.appliesTo) && (
        <div className="knowledge-search-chips">
          {form.relatedTo && (
            <button
              type="button"
              className="scope-chip"
              aria-label="Clear related record"
              title="Clear related record"
              onClick={() => update("relatedTo", undefined)}
            >
              Related record
            </button>
          )}
          {form.appliesTo && (
            <button
              type="button"
              className="scope-chip"
              aria-label={`Clear Entity condition · ${form.subjectName ?? form.appliesTo}`}
              title="Clear Entity condition"
              onClick={() => update("appliesTo", undefined)}
            >
              {form.subjectName ?? form.appliesTo}
            </button>
          )}
          {chips}
        </div>
      )}
      <details
        className="disclosure search-filters"
        ref={filters}
        // The browser refuses to submit an invalid field but cannot show why
        // while it is folded away, so the filters open first.
        onInvalidCapture={(event) => {
          event.currentTarget.open = true;
        }}
      >
        <summary title="Search filters">
          <span className="visually-hidden">Search filters</span>
          <svg
            width="18"
            height="18"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.8"
            aria-hidden="true"
          >
            <path d="M3 5h18l-7 8v6l-4 2v-8z" />
          </svg>
        </summary>
        <div className="search-filter-groups">
          <fieldset className="card search-filter-group">
            <legend>Kinds</legend>
            <div className="knowledge-legend">
              {kinds.map((kind) => (
                <label className="knowledge-checkbox" key={kind}>
                  <input
                    type="checkbox"
                    checked={selectedKinds.includes(kind)}
                    onChange={(event) => {
                      update(
                        "selectedKinds",
                        event.target.checked
                          ? [...selectedKinds, kind]
                          : selectedKinds.filter((item) => item !== kind),
                      );
                    }}
                  />
                  {capitalize(kind)}
                </label>
              ))}
            </div>
            {mode === "graph" && (
              <>
                <label className="knowledge-checkbox">
                  <input
                    type="checkbox"
                    checked={includeUnknown}
                    onChange={(event) =>
                      update("includeUnknown", event.target.checked)
                    }
                  />
                  Include unverified candidates
                </label>
                <label className="knowledge-checkbox">
                  <input
                    type="checkbox"
                    checked={includeRepresented}
                    onChange={(event) =>
                      update("includeRepresented", event.target.checked)
                    }
                  />
                  Include represented Memories
                </label>
              </>
            )}
          </fieldset>
          <SearchTime {...props} />
          {mode === "graph" && (
            <>
              <fieldset className="card search-filter-group">
                <legend>Claims</legend>
                <label className="field">
                  Claim position
                  <select
                    value={position ?? ""}
                    onChange={(event) =>
                      update(
                        "position",
                        positions.find((value) => value === event.target.value),
                      )
                    }
                  >
                    <option value="">Any position</option>
                    {positions.map((value) => (
                      <option key={value} value={value}>
                        {capitalize(value)}
                      </option>
                    ))}
                  </select>
                </label>
              </fieldset>
              <fieldset className="card search-filter-group">
                <legend>Ranking</legend>
                <div className="search-form-grid">
                  <label className="field">
                    Recency
                    <select
                      value={recency ?? ""}
                      onChange={(event) =>
                        update(
                          "recency",
                          recencyOptions.find(
                            ({ value }) => value === event.target.value,
                          )?.value,
                        )
                      }
                    >
                      <option value="">None</option>
                      {recencyOptions.map(({ value, label }) => (
                        <option key={value} value={value}>
                          {label}
                        </option>
                      ))}
                    </select>
                  </label>
                  <label className="field">
                    Near time
                    <DateTimeInput
                      value={nearTime}
                      onChange={(value) => update("nearTime", value)}
                    />
                  </label>
                </div>
              </fieldset>
            </>
          )}
          <label className="field">
            Limit
            <input
              type="number"
              required
              min={1}
              max={100}
              value={limit}
              onChange={(event) => update("limit", event.target.valueAsNumber)}
            />
          </label>
        </div>
      </details>
    </>
  );
}
