import type { Box, Layout, Path, Selection } from "./profile-graph.js";

const mid = (b: Box) => b.top + b.height / 2;
function curve(a: Box, b: Box) {
  const left = a.left + a.width,
    right = b.left,
    middle = (left + right) / 2;
  return `M ${left} ${mid(a)} C ${middle} ${mid(a)}, ${middle} ${mid(b)}, ${right} ${mid(b)}`;
}
/** An edge next to the selected record is selected; one on its path is connected. */
const edge = (selected: boolean, connected = false, kind = "") =>
  ["profile-edge", kind, selected && "selected", connected && "connected"]
    .filter(Boolean)
    .join(" ");

export function ProfileEdges({
  graph,
  selected,
  path,
}: {
  graph: Layout;
  selected?: Selection;
  /** What the selection reaches. Without it nothing stands back. */
  path?: Path;
}) {
  const { rows, claimBoxes } = graph;
  const last = rows.at(-1);
  // The spine is lit from the profile down to the lowest Entity on the path.
  const reached = rows.filter(({ entity }) => path?.entities.has(entity.id));
  const lowest = reached.at(-1);
  const spine = (to: Box) => `M 12 ${graph.profileBox.height} V ${mid(to)}`;
  const isSelected = (kind: Selection["kind"], id: string) =>
    selected?.kind === kind && selected.id === id;
  return (
    <svg
      className="profile-lines"
      data-focus={Boolean(path)}
      width={graph.width}
      height={graph.height}
      aria-hidden="true"
    >
      {last && (
        <path
          className={edge(false, false, "spine")}
          d={spine(last.entityBox)}
        />
      )}
      {lowest && (
        <path
          className={edge(false, true, "spine")}
          d={spine(lowest.entityBox)}
        />
      )}
      {rows.map(({ entity, entityBox, links }) => (
        <g key={entity.id}>
          <path
            className={edge(
              !selected || isSelected("entity", entity.id),
              path?.entities.has(entity.id),
            )}
            d={`M 12 ${mid(entityBox)} H ${entityBox.left}`}
          />
          {links.map(({ claimId, isTarget }) => {
            const box = claimBoxes.get(claimId);
            return (
              box && (
                <path
                  key={claimId}
                  className={edge(
                    isSelected("entity", entity.id) ||
                      isSelected("claim", claimId),
                    path?.entities.has(entity.id) && path.claims.has(claimId),
                    isTarget ? "" : "related",
                  )}
                  d={curve(entityBox, box)}
                />
              )
            );
          })}
        </g>
      ))}
      {graph.topics.map(({ topic, box }) => (
        <g key={topic.id}>
          {topic.claims.map((id) => {
            const from = claimBoxes.get(id);
            return (
              from && (
                <path
                  key={id}
                  className={edge(
                    isSelected("claim", id) || isSelected("topic", topic.id),
                    path?.claims.has(id) && path.topics.has(topic.id),
                  )}
                  d={curve(from, box)}
                />
              )
            );
          })}
        </g>
      ))}
    </svg>
  );
}
