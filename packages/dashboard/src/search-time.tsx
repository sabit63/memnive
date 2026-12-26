import { DateTimeInput } from "./date-time-input.js";
import type { SearchFilterProps } from "./search-filters.js";
import { formatDate } from "./view-shared.js";

const axes = [
  {
    name: "Observed",
    meaning: "said or saved",
    scope: "All records",
    mode: "observedMode",
    first: "savedFrom",
    last: "savedTo",
    firstLabel: "Observed from",
    lastLabel: "Observed before",
  },
  {
    name: "Occurred",
    meaning: "when it happened",
    scope: "Claims only",
    mode: "occurredMode",
    first: "occurredFrom",
    last: "occurredTo",
    firstLabel: "Occurred from",
    lastLabel: "Occurred before",
  },
  {
    name: "Valid",
    meaning: "when it applies",
    scope: "Claims only",
    mode: "validMode",
    first: "validFirst",
    last: "validLast",
    firstLabel: "Valid from",
    lastLabel: "Valid before",
  },
] as const;

type Axis = (typeof axes)[number];

function visibleAxes(mode: SearchFilterProps["mode"]) {
  return mode === "records"
    ? axes.filter((axis) => axis.name === "Observed")
    : axes;
}

function chipLabel(axis: Axis, form: SearchFilterProps["form"]) {
  const mode = form[axis.mode];
  if (mode === "none") return;
  const first = form[axis.first];
  const last = form[axis.last];
  if (mode === "at") return first ? `Valid at ${formatDate(first)}` : undefined;
  if (axis.name === "Valid" || axis.name === "Occurred") {
    if (!first || !last) return;
    const range = `${axis.name} ${formatDate(first)} – ${formatDate(last)}`;
    if (axis.name === "Occurred") return range;
    return range + (form.validMatch === "covers" ? " · covers" : " · overlaps");
  }
  const boundaries = [
    first && `from ${formatDate(first)}`,
    last && `before ${formatDate(last)}`,
  ].filter(Boolean);
  return boundaries.length
    ? `${axis.name} ${boundaries.join(" · ")}`
    : undefined;
}

export function timeFilterChips({ form, mode, update }: SearchFilterProps) {
  return visibleAxes(mode).flatMap((axis) => {
    const label = chipLabel(axis, form);
    return label
      ? [
          <button
            type="button"
            className="scope-chip"
            key={axis.mode}
            title={`Clear ${axis.name} filter`}
            onClick={() => update(axis.mode, "none")}
          >
            {label}
          </button>,
        ]
      : [];
  });
}

export function SearchTime({ form, mode, update }: SearchFilterProps) {
  return (
    <fieldset className="card search-filter-group search-time">
      <legend>Time</legend>
      {visibleAxes(mode).map((axis) => {
        const selected = form[axis.mode];
        return (
          <div className="search-time-row" key={axis.mode}>
            <label className="field" title={`${axis.meaning} · ${axis.scope}`}>
              {axis.name}
              <select
                aria-description={`${axis.meaning} · ${axis.scope}`}
                value={selected}
                onChange={(event) => {
                  const value = event.target.value;
                  if (axis.mode === "validMode" && value === "at")
                    update("validMode", "at");
                  else
                    update(axis.mode, value === "period" ? "period" : "none");
                }}
              >
                <option value="none">Any time</option>
                {axis.mode === "validMode" && (
                  <option value="at">At a time</option>
                )}
                <option value="period">In a period</option>
              </select>
            </label>
            {selected !== "none" && (
              <label className="field">
                {selected === "at" ? "Valid at" : axis.firstLabel}
                <DateTimeInput
                  required={axis.mode === "validMode"}
                  value={form[axis.first]}
                  onChange={(value) => update(axis.first, value)}
                />
              </label>
            )}
            {selected === "period" && (
              <label className="field">
                {axis.lastLabel}
                <DateTimeInput
                  required={axis.mode === "validMode"}
                  value={form[axis.last]}
                  onChange={(value) => update(axis.last, value)}
                />
              </label>
            )}
            {axis.mode === "validMode" && selected === "period" && (
              <label className="field">
                Valid period match
                <select
                  value={form.validMatch}
                  onChange={(event) =>
                    update(
                      "validMatch",
                      event.target.value === "covers" ? "covers" : "overlap",
                    )
                  }
                >
                  <option value="overlap">Overlaps</option>
                  <option value="covers">Covers</option>
                </select>
              </label>
            )}
          </div>
        );
      })}
    </fieldset>
  );
}
