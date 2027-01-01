import type { CSSProperties } from "react";
import { IconButton } from "./icon-button.js";
import { presentAt, type Profile } from "./profile-graph.js";
import { formatDate } from "./view-shared.js";

const day = new Intl.DateTimeFormat(undefined, {
  month: "2-digit",
  day: "2-digit",
});
export const shortDate = (time: string) => day.format(new Date(time));

interface Change {
  readonly text: string;
  readonly kind: "added" | "removed" | "renamed";
}

/** What this stop added to the stop before it and what it took away. */
function changes(profile: Profile, time: string, previous?: string) {
  const parts: Change[] = [];
  for (const [rows, one, many] of [
    [profile.entities, "Entity", "Entities"],
    [profile.claims, "Claim", "Claims"],
    [profile.topics, "Topic", "Topics"],
  ] as const) {
    let added = 0,
      removed = 0;
    for (const { present } of rows) {
      const before = previous && presentAt(present, previous);
      if (presentAt(present, time)) {
        if (!before) added++;
      } else if (before) removed++;
    }
    if (added)
      parts.push({
        text: `+${added} ${added === 1 ? one : many}`,
        kind: "added",
      });
    if (removed)
      parts.push({
        text: `−${removed} ${removed === 1 ? one : many}`,
        kind: "removed",
      });
  }
  if (
    previous &&
    profile.names.some(
      (n) => presentAt([n.period], time) !== presentAt([n.period], previous),
    )
  )
    parts.push({ text: "Profile name changed", kind: "renamed" });
  return parts;
}

export function ProfileTimeline({
  profile,
  times,
  index,
  change,
  more,
  busy,
}: {
  profile: Profile;
  times: string[];
  index: number;
  change: (time: string) => void;
  more: () => void;
  busy: boolean;
}) {
  const time = times[index]!;
  const last = times.length - 1;
  // About eight dates fit under the slider. The latest is always named, so a
  // date nearer to it than the dates are to each other gives way.
  const every = Math.ceil(times.length / 8);
  const dated = (i: number) =>
    i === last || (i % every === 0 && last - i >= every);
  const parts = changes(profile, time, times[index - 1]);
  return (
    <div className="profile-time">
      <p className="profile-time-readout">
        <span className="profile-time-label">Known at</span>
        <time dateTime={time} title={time}>
          {formatDate(time)}
        </time>
        <span className="profile-time-stop">
          <strong>{index + 1}</strong> / {times.length}
        </span>
        {parts.length > 0 && (
          <span className="profile-time-changes">
            {parts.map(({ text, kind }) => (
              <span key={text} data-change={kind}>
                {text}
              </span>
            ))}
          </span>
        )}
      </p>
      <div className="profile-time-controls">
        <div className="profile-steps">
          <IconButton
            className="button secondary"
            icon="first"
            label="Earliest"
            disabled={!index}
            onClick={() => change(times[0]!)}
          />
          <button
            className="button secondary"
            aria-label="Previous change"
            disabled={!index}
            onClick={() => change(times[index - 1]!)}
          >
            ‹
          </button>
        </div>
        <div
          className="profile-slider"
          style={
            {
              "--progress": `${(index * 100) / Math.max(1, last)}%`,
            } as CSSProperties
          }
        >
          <input
            type="range"
            aria-label="Known at"
            min={0}
            max={last}
            step={1}
            value={index}
            aria-valuetext={time}
            onChange={(e) => change(times[Number(e.target.value)]!)}
          />
          <span className="profile-ticks" aria-hidden="true">
            {times.map((t, i) => (
              <span
                key={t}
                data-dated={dated(i)}
                data-current={i === index}
                style={{ left: `${(i * 100) / Math.max(1, last)}%` }}
              >
                {dated(i) ? shortDate(t) : ""}
              </span>
            ))}
          </span>
        </div>
        <div className="profile-steps">
          <button
            className="button secondary"
            aria-label="Next change"
            disabled={index === last}
            onClick={() => change(times[index + 1]!)}
          >
            ›
          </button>
          <IconButton
            className="button secondary"
            icon="last"
            label="Latest"
            disabled={index === last}
            onClick={() => change(times[last]!)}
          />
        </div>
        {profile.nextCursor && (
          <IconButton
            className="button secondary"
            icon="loadEarlier"
            label="Load earlier history"
            disabled={busy}
            onClick={more}
          />
        )}
      </div>
    </div>
  );
}
