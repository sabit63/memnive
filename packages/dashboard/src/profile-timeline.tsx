import { IconButton } from "./icon-button.js";
import { presentAt, type Profile } from "./profile-graph.js";
import { formatDate } from "./view-shared.js";

const day = new Intl.DateTimeFormat(undefined, {
  month: "2-digit",
  day: "2-digit",
});
export const shortDate = (time: string) => day.format(new Date(time));

function changes(profile: Profile, time: string, previous?: string) {
  const parts: string[] = [];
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
    if (added) parts.push(`+${added} ${added === 1 ? one : many}`);
    if (removed) parts.push(`−${removed} ${removed === 1 ? one : many}`);
  }
  if (
    previous &&
    profile.names.some(
      (n) => presentAt([n.period], time) !== presentAt([n.period], previous),
    )
  )
    parts.push("Profile name changed");
  return parts.join(" · ");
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
  return (
    <div className="profile-time">
      <div className="profile-time-controls">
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
        <label className="profile-slider">
          Known at
          <input
            type="range"
            aria-label="Known at"
            min={0}
            max={times.length - 1}
            step={1}
            value={index}
            aria-valuetext={time}
            onChange={(e) => change(times[Number(e.target.value)]!)}
          />
          <span className="profile-ticks" aria-hidden="true">
            {times.map((t, i) => (
              <span
                key={t}
                style={{
                  left: `${(i * 100) / Math.max(1, times.length - 1)}%`,
                }}
              >
                {i % Math.ceil(times.length / 8) === 0 || i === times.length - 1
                  ? shortDate(t)
                  : ""}
              </span>
            ))}
          </span>
        </label>
        <button
          className="button secondary"
          aria-label="Next change"
          disabled={index === times.length - 1}
          onClick={() => change(times[index + 1]!)}
        >
          ›
        </button>
        <IconButton
          className="button secondary"
          icon="last"
          label="Latest"
          disabled={index === times.length - 1}
          onClick={() => change(times[times.length - 1]!)}
        />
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
      <p>
        <time dateTime={time} title={time}>
          {formatDate(time)}
        </time>{" "}
        · {index + 1} / {times.length} ·{" "}
        {changes(profile, time, times[index - 1])}
      </p>
    </div>
  );
}
