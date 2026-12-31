import type { UsageCounts, UsageRow } from "./usage-data.js";

/** The counts of a row in the order of their columns. */
const columns = [
  ["calls", "Calls"],
  ["durationMs", "Duration"],
  ["inputTokens", "Input"],
  ["outputTokens", "Output"],
  ["cachedInputTokens", "Cached"],
  ["reasoningOutputTokens", "Reasoning"],
] as const;

function duration(ms: number) {
  if (ms < 1000) return `${(ms / 1000).toFixed(1)}s`;
  const seconds = Math.round(ms / 1000);
  if (seconds < 60) return `${seconds}s`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m ${seconds % 60}s`;
  return `${Math.floor(minutes / 60)}h ${minutes % 60}m`;
}

/** The six numbers of a row, each under its column. A narrow window lists
 *  them after their column's name instead. */
export function Counts({ of }: { readonly of: UsageCounts }) {
  return columns.map(([count, label]) => (
    <td
      key={count}
      className={of[count] === 0 ? "numeric zero" : "numeric"}
      data-label={label}
    >
      {count === "durationMs"
        ? duration(of[count])
        : of[count].toLocaleString()}
    </td>
  ));
}

/** The column names of a usage table. */
export function UsageHead() {
  return (
    <thead>
      <tr>
        <th rowSpan={2} scope="col">
          Stage
        </th>
        <th rowSpan={2} scope="col">
          Model
        </th>
        {columns.slice(0, 2).map(([count, label]) => (
          <th key={count} rowSpan={2} scope="col" className="numeric">
            {label}
          </th>
        ))}
        <th colSpan={4} scope="colgroup">
          <span>Tokens</span>
        </th>
      </tr>
      <tr>
        {columns.slice(2).map(([count, label]) => (
          <th key={count} scope="col" className="numeric">
            {label}
          </th>
        ))}
      </tr>
    </thead>
  );
}

/** One row for each stage, model and result. */
export function UsageRows({ rows }: { readonly rows: readonly UsageRow[] }) {
  return rows.map((row) => (
    <tr key={JSON.stringify([row.stage, row.modelId, row.completed])}>
      <th scope="row">
        {row.stage}
        {!row.completed && (
          <>
            {" "}
            <small className="incomplete">Incomplete</small>
          </>
        )}
      </th>
      <td className="nowrap">
        <code>{row.modelId}</code>
      </td>
      <Counts of={row} />
    </tr>
  ));
}

/** What the rows of a table add up to. */
export function UsageTotal({ of }: { readonly of: UsageCounts }) {
  return (
    <tfoot>
      <tr>
        <th colSpan={2} scope="row">
          Total
        </th>
        <Counts of={of} />
      </tr>
    </tfoot>
  );
}
