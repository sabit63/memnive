import type { Box, Layout, Selection } from "./profile-graph.js";

const mid = (b: Box) => b.top + b.height / 2;
function curve(a: Box, b: Box) {
  const left = a.left + a.width,
    right = b.left,
    middle = (left + right) / 2;
  return `M ${left} ${mid(a)} C ${middle} ${mid(a)}, ${middle} ${mid(b)}, ${right} ${mid(b)}`;
}

export function ProfileEdges({
  graph,
  selected,
}: {
  graph: Layout;
  selected?: Selection;
}) {
  const { rows, claimBoxes } = graph;
  const last = rows.at(-1);
  const isSelected = (kind: Selection["kind"], id: string) =>
    selected?.kind === kind && selected.id === id;
  return (
    <svg
      className="profile-lines"
      width={graph.width}
      height={graph.height}
      aria-hidden="true"
    >
      {last && (
        <path
          className="profile-edge"
          d={`M 12 ${graph.profileBox.height} V ${mid(last.entityBox)}`}
        />
      )}
      {rows.map(({ entity, entityBox, links }) => (
        <g key={entity.id}>
          <path
            className={`profile-edge ${!selected || isSelected("entity", entity.id) ? "selected" : ""}`}
            d={`M 12 ${mid(entityBox)} H ${entityBox.left}`}
          />
          {links.map(({ claimId, isTarget }) => {
            const box = claimBoxes.get(claimId);
            return (
              box && (
                <path
                  key={claimId}
                  className={`profile-edge ${isTarget ? "" : "related"} ${isSelected("entity", entity.id) || isSelected("claim", claimId) ? "selected" : ""}`}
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
                  className={`profile-edge ${isSelected("claim", id) || isSelected("topic", topic.id) ? "selected" : ""}`}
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
