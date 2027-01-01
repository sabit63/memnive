import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import {
  applies,
  connectedPath,
  layout,
  foldedHitCount,
  presentAt,
  type Box,
  type Density,
  type Profile,
  type Selection,
} from "./profile-graph.js";
import { ProfileEdges } from "./profile-edges.js";
import { shortDate } from "./profile-timeline.js";

type Bound = Profile["claims"][number]["claim"]["validFrom"];
function boundary(b: Bound) {
  if (b.kind === "unknown") return "Unknown";
  if (b.kind === "unbounded") return "Unbounded";
  return b.resolvedAt ? shortDate(b.resolvedAt) : "Unknown";
}
function Node({
  box,
  kind,
  label,
  rank,
  state = "",
  selected,
  connected,
  select,
  children,
}: {
  box: Box;
  kind: string;
  label: string;
  rank?: number;
  state?: string;
  selected: boolean;
  /** On the way from the profile through the selected record. */
  connected: boolean;
  select: () => void;
  children: ReactNode;
}) {
  return (
    <div
      className={`profile-node ${kind} ${state} ${selected ? "selected" : ""} ${connected ? "connected" : ""}`}
      style={box}
    >
      <button
        className="profile-hit"
        aria-label={`${kind} ${label}`}
        aria-description={rank ? `Search hit ${rank}` : undefined}
        title={label}
        aria-pressed={selected}
        onClick={select}
      />
      {rank && <span className="profile-rank">#{rank}</span>}
      {children}
    </div>
  );
}

export function ProfileDiagram({
  profile,
  time,
  previous,
  name,
  open,
  toggle,
  selected,
  select,
  density,
  tools,
  ranks,
  scrollTo,
}: {
  profile: Profile;
  time: string;
  previous?: string;
  name: string;
  open: ReadonlySet<string>;
  toggle: (id: string) => void;
  selected?: Selection;
  select: (item?: Selection) => void;
  density: Density;
  /** Controls of the diagram's own display, shown at its top right. */
  tools: ReactNode;
  ranks: ReadonlyMap<string, number>;
  scrollTo?: Selection;
}) {
  const frame = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(760);
  useEffect(() => {
    if (!frame.current || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(([entry]) => {
      if (entry) setWidth(Math.floor(entry.contentRect.width));
    });
    observer.observe(frame.current);
    return () => observer.disconnect();
  }, []);
  const graph = useMemo(
    () => layout(profile, time, open, width, density),
    [profile, time, open, width, density],
  );
  // With a record selected, what it connects to stands out and the rest
  // stands back.
  const path = useMemo(() => connectedPath(graph, selected), [graph, selected]);
  const lastTime = useRef(time);
  const lastSelection = useRef<Selection>(undefined);
  useEffect(() => {
    const reveal = scrollTo && scrollTo !== lastSelection.current;
    lastSelection.current = scrollTo;
    if (reveal || lastTime.current !== time) {
      const changed =
        ((reveal && frame.current?.querySelector(".profile-node.selected")) ||
          frame.current?.querySelector(".profile-node.new")) ??
        frame.current?.querySelector(".profile-node.profile");
      changed?.scrollIntoView?.({
        block: "nearest",
        inline: "nearest",
        behavior: window.matchMedia?.("(prefers-reduced-motion: reduce)")
          .matches
          ? "instant"
          : "smooth",
      });
      lastTime.current = time;
    }
  }, [time, scrollTo]);
  const isNew = (p: Profile["entities"][number]["present"]) =>
    !previous || !presentAt(p, previous);
  return (
    <section className="profile-diagram" aria-label="Profile diagram">
      <div className="profile-diagram-head">
        <div className="profile-legend">
          <span className="new">New at this time</span>
          <span className="outside">Outside valid period</span>
        </div>
        {tools}
      </div>
      <div className="profile-frame" ref={frame}>
        <div className="profile-columns" style={{ width: graph.width }}>
          {(
            [
              [graph.entityX, "entity"],
              [graph.claimX, "claim"],
              [graph.topicX, "topic"],
            ] as const
          ).map(([left, kind]) => (
            <span
              key={kind}
              className={`knowledge-kind ${kind}`}
              style={{ left }}
            >
              {kind}
            </span>
          ))}
        </div>
        <div
          className={`profile-stage ${density}`}
          data-focus={Boolean(path)}
          style={{ width: graph.width, height: graph.height }}
        >
          <ProfileEdges graph={graph} selected={selected} path={path} />
          <Node
            kind="profile"
            box={graph.profileBox}
            label={name}
            state={
              profile.names.some(
                (n) =>
                  presentAt([n.period], time) &&
                  (!previous || !presentAt([n.period], previous)),
              )
                ? "new"
                : ""
            }
            selected={!selected}
            connected={Boolean(path)}
            select={() => select()}
          >
            <strong>{name}</strong>
            <small>
              {graph.rows.length}{" "}
              {graph.rows.length === 1 ? "Entity" : "Entities"}
            </small>
          </Node>
          {graph.rows.map(({ entity, entityBox, present, expanded }) => (
            <Node
              key={entity.id}
              kind="entity"
              rank={ranks.get(entity.id)}
              label={entity.name}
              box={entityBox}
              selected={
                selected?.kind === "entity" && selected.id === entity.id
              }
              connected={Boolean(path?.entities.has(entity.id))}
              select={() => select({ kind: "entity", id: entity.id })}
              state={`${isNew(present) ? "new" : ""} ${expanded ? "" : "folded"}`}
            >
              <button
                className="profile-toggle"
                aria-expanded={expanded}
                aria-label={`${expanded ? "Fold" : "Open"} ${entity.name}`}
                onClick={() => toggle(entity.id)}
              >
                {expanded ? "▾" : "▸"}
              </button>
              <strong>{entity.name}</strong>
              <small>{shortDate(entity.knownFrom)}</small>
            </Node>
          ))}
          {graph.rows
            .filter((row) => !row.expanded)
            .map(({ entity, summaryBox, links }) => {
              const count = foldedHitCount(links, profile.topics, time, ranks);
              return (
                <button
                  key={entity.id}
                  className={`profile-node summary ${path?.entities.has(entity.id) ? "connected" : ""}`}
                  style={summaryBox}
                  onClick={() => toggle(entity.id)}
                  aria-label={`Show Claims for ${entity.name}`}
                  aria-description={
                    count
                      ? `${count} ${count === 1 ? "hit" : "hits"}`
                      : undefined
                  }
                >
                  {links.length} {links.length === 1 ? "Claim" : "Claims"}{" "}
                  {count > 0 && (
                    <strong>
                      {count} {count === 1 ? "hit" : "hits"}
                    </strong>
                  )}
                </button>
              );
            })}
          {[...graph.claimBoxes].map(([id, box]) => {
            const { claim, present, others } = graph.claims.get(id)!;
            const applicability = applies(claim, time);
            const outside =
              applicability === "ended" || applicability === "later";
            return (
              <Node
                key={id}
                kind="claim"
                rank={ranks.get(id)}
                label={claim.text}
                box={box}
                selected={selected?.kind === "claim" && selected.id === id}
                connected={Boolean(path?.claims.has(id))}
                select={() => select({ kind: "claim", id })}
                state={`${outside ? "outside" : ""} ${isNew(present) ? "new" : ""}`}
              >
                <span className="profile-text">{claim.text}</span>
                <span className="profile-meta">
                  {outside && (
                    <em className="profile-period">
                      {applicability === "ended"
                        ? `Ended ${boundary(claim.validTo)}`
                        : `Starts ${boundary(claim.validFrom)}`}
                    </em>
                  )}
                  {claim.position && <em>{claim.position}</em>}
                  {density === "comfortable" &&
                    (claim.validFrom.kind !== "unknown" ||
                      claim.validTo.kind !== "unknown") && (
                      <span className="profile-valid">
                        {boundary(claim.validFrom)} → {boundary(claim.validTo)}
                      </span>
                    )}
                  {others.length > 0 && (
                    <span className="profile-others">↗ {others.length}</span>
                  )}
                </span>
              </Node>
            );
          })}
          {graph.topics.map(({ topic, box, present }) => (
            <Node
              key={topic.id}
              kind="topic"
              rank={ranks.get(topic.id)}
              label={topic.title}
              box={box}
              selected={selected?.kind === "topic" && selected.id === topic.id}
              connected={Boolean(path?.topics.has(topic.id))}
              select={() => select({ kind: "topic", id: topic.id })}
              state={isNew(present) ? "new" : ""}
            >
              <strong>{topic.title}</strong>
            </Node>
          ))}
        </div>
      </div>
    </section>
  );
}
