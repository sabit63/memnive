import { useState, type ReactNode } from "react";
import { axisTicks, type UsageSeries } from "./usage-data.js";

// The interface is English, so the short form is 2M in every locale.
const compact = new Intl.NumberFormat("en", {
  notation: "compact",
  maximumFractionDigits: 1,
});
const sum = (values: readonly number[]) =>
  values.reduce((total, value) => total + value, 0);
const percent = (part: number, whole: number) => `${(part / whole) * 100}%`;

/** Tokens per day as stacked bars. Each day is a button, so the pointer and
 *  the keyboard read the same numbers. */
export function UsageChart({
  days,
  series,
  children,
}: {
  readonly children: ReactNode;
  readonly days: readonly Date[];
  readonly series: UsageSeries;
}) {
  const [active, setActive] = useState<number>();
  const ticks = axisTicks(Math.max(...series.values.map(sum), 0));
  const top = ticks.at(-1)!;
  const tick = (value: number) =>
    top < 10_000 ? value.toLocaleString() : compact.format(value);
  // About six dates fit under the bars, the last of them today.
  const every = Math.ceil(days.length / 6);
  const dated = (index: number) => (days.length - 1 - index) % every === 0;
  const short = (day: Date) =>
    day.toLocaleDateString(undefined, { month: "numeric", day: "numeric" });
  const long = (day: Date) =>
    day.toLocaleDateString(undefined, {
      year: "numeric",
      month: "short",
      day: "numeric",
      weekday: "short",
    });
  const shown = active === undefined ? undefined : series.values[active];
  return (
    <figure className="usage-chart">
      <div className="chart-key">
        {children}
        {series.series.length > 1 && (
          <ul className="usage-legend" aria-label="Series">
            {series.series.map(({ key, label }, index) => (
              <li key={key}>
                <span className="usage-swatch" data-series={index} />
                {label}
              </li>
            ))}
          </ul>
        )}
      </div>
      <div className="usage-plot">
        <div className="usage-axis" aria-hidden="true">
          {ticks.map((value) => (
            <span key={value} style={{ bottom: percent(value, top) }}>
              {tick(value)}
            </span>
          ))}
        </div>
        <div
          className="usage-days"
          style={{ gridTemplateColumns: `repeat(${days.length}, 1fr)` }}
          onPointerLeave={() => setActive(undefined)}
        >
          {ticks.map((value) => (
            <span
              className="usage-grid"
              key={value}
              style={{ bottom: percent(value, top) }}
            />
          ))}
          {days.map((day, index) => {
            const values = series.values[index]!;
            const last = values.reduce(
              (end, value, at) => (value > 0 ? at : end),
              -1,
            );
            return (
              <button
                type="button"
                className="usage-day"
                key={day.getTime()}
                data-active={active === index}
                aria-label={`${long(day)}: ${sum(values).toLocaleString()} tokens. ${series.series
                  .map(
                    ({ label }, at) =>
                      `${label} ${values[at]!.toLocaleString()}`,
                  )
                  .join(", ")}`}
                onPointerEnter={() => setActive(index)}
                onFocus={() => setActive(index)}
                onBlur={() => setActive(undefined)}
                onKeyDown={(event) => {
                  // Escape puts the readout away and keeps the day in focus.
                  if (event.key === "Escape") setActive(undefined);
                }}
              >
                <span className="usage-stack">
                  {values.map((value, at) => (
                    <span
                      key={series.series[at]!.key}
                      data-series={at}
                      data-end={at === last}
                      style={{ height: percent(value, top) }}
                    />
                  ))}
                </span>
              </button>
            );
          })}
          {shown && (
            <div
              className="usage-tooltip"
              data-side={active! * 2 >= days.length ? "left" : "right"}
              style={{ left: percent(active! + 0.5, days.length) }}
            >
              <strong>{long(days[active!]!)}</strong>
              <dl>
                {series.series.map(({ key, label }, at) => (
                  <div key={key}>
                    <dt>
                      <span className="usage-key" data-series={at} />
                      {label}
                    </dt>
                    <dd>{shown[at]!.toLocaleString()}</dd>
                  </div>
                ))}
                {series.series.length > 1 && (
                  <div className="usage-total">
                    <dt>Total</dt>
                    <dd>{sum(shown).toLocaleString()}</dd>
                  </div>
                )}
              </dl>
            </div>
          )}
        </div>
        <div
          className="usage-dates"
          aria-hidden="true"
          style={{ gridTemplateColumns: `repeat(${days.length}, 1fr)` }}
        >
          {days.map((day, index) => (
            <span key={day.getTime()}>{dated(index) && short(day)}</span>
          ))}
        </div>
      </div>
    </figure>
  );
}
