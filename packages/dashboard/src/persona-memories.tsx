import type { AdminOperationOutput } from "@memnive/contracts";
import { useState } from "react";
import { MemoryBody } from "./memory-body.js";
import { IconButton } from "./icon-button.js";
import {
  Choices,
  DisclosurePages,
  Pages,
  readPersona,
  usePersonaRequest,
  type Target,
} from "./persona-read.js";
import { Mark } from "./provider-dialog.js";
import { capitalize, EmptyState, formatDate } from "./view-shared.js";

type Session =
  AdminOperationOutput<"admin.persona.conversations">["conversations"][number];
type Message = Session["turns"][number]["utterance"];
type State = AdminOperationOutput<"admin.persona.state">;
type Event = AdminOperationOutput<"admin.persona.history">["events"][number];

type Preview = AdminOperationOutput<"admin.persona.memories">["items"][number];

function MemoryText({ target, item }: { target: Target; item: Preview }) {
  if (!item.truncated) return <MemoryBody text={item.text} />;
  return <ExpandableText target={target} item={item} />;
}

function ExpandableText({ target, item }: { target: Target; item: Preview }) {
  const { data, busy, run, status } =
    usePersonaRequest<AdminOperationOutput<"admin.persona.memory">>();
  if (data?.item === null) return <EmptyState title="Unavailable" />;
  return (
    <>
      <MemoryBody text={data?.item?.text ?? item.text} />
      {!data && (
        <IconButton
          className="button secondary"
          icon="more"
          label="Load more text"
          disabled={busy}
          onClick={() =>
            void run((signal) =>
              readPersona(
                target.api,
                "admin.persona.memory",
                { personaId: target.personaId, inputId: item.inputId },
                signal,
              ),
            )
          }
        />
      )}
      {status}
    </>
  );
}

function Pair({
  target,
  utterance,
  reply,
}: {
  target: Target;
  utterance: Message;
  reply: Session["turns"][number]["reply"] | null;
}) {
  return (
    <>
      <strong>User</strong>{" "}
      <small className="muted">{formatDate(utterance.occurredAt)}</small>
      <MemoryText target={target} item={utterance} />
      {reply && (
        <>
          <strong>{reply.contextSupplied ? "Persona" : "Host"}</strong>{" "}
          <small className="muted">{formatDate(reply.occurredAt)}</small>
          <MemoryText target={target} item={reply} />
        </>
      )}
    </>
  );
}

function Conversations({
  pages,
  target,
}: {
  pages: Session[];
  target: Target;
}) {
  const sessions = new Map<string, Session["turns"]>();
  for (const { conversationId, turns } of pages) {
    const previous = sessions.get(conversationId);
    if (previous) previous.push(...turns);
    else sessions.set(conversationId, [...turns]);
  }
  if (!sessions.size) return <EmptyState title="No conversations" />;
  return (
    <>
      {[...sessions].map(([id, turns]) => (
        <section className="detail-stack" key={id}>
          <h3 title={id}>
            {new Date(turns[0]!.utterance.occurredAt).toLocaleDateString()}
          </h3>
          {turns.map((turn) => (
            <div className="persona-entry" key={turn.utterance.inputId}>
              <Pair target={target} {...turn} />
            </div>
          ))}
        </section>
      ))}
    </>
  );
}

const kinds = ["Conversation", "Notes", "Background"] as const;
export function Memories(target: Target) {
  const { api, personaId } = target;
  const [tab, setTab] = useState<(typeof kinds)[number]>("Conversation");
  return (
    <>
      <Choices label="Memories" options={kinds} value={tab} onChange={setTab} />
      {tab === "Conversation" ? (
        <Pages
          key={tab}
          read={async (signal, cursor?: string) => {
            const page = await readPersona(
              api,
              "admin.persona.conversations",
              { personaId, cursor },
              signal,
            );
            return { items: page.conversations, nextCursor: page.nextCursor };
          }}
        >
          {(items) => <Conversations target={target} pages={items} />}
        </Pages>
      ) : (
        <Pages
          key={tab}
          read={(signal, cursor?: string) =>
            readPersona(
              api,
              "admin.persona.memories",
              {
                personaId,
                kind: tab === "Notes" ? "notes" : "background",
                cursor,
              },
              signal,
            )
          }
        >
          {(items) =>
            items.length ? (
              items.map((item) => (
                <div className="persona-entry" key={item.inputId}>
                  {item.scope && (
                    <strong>
                      {item.scope === "global" ? "Global" : "Partner"}
                    </strong>
                  )}{" "}
                  {item.occurredAt && (
                    <small className="muted">
                      {formatDate(item.occurredAt)}
                    </small>
                  )}
                  <MemoryText target={target} item={item} />
                </div>
              ))
            ) : (
              <EmptyState
                title={tab === "Notes" ? "No notes" : "No background"}
              />
            )
          }
        </Pages>
      )}
    </>
  );
}

function label(name: string) {
  return capitalize(
    name
      .replaceAll("_", " ")
      .replace(/[A-Z]/g, (letter) => " " + letter.toLowerCase()),
  );
}

export function Beliefs(target: Target) {
  const { api, personaId } = target;
  const { data, status } = usePersonaRequest((signal) =>
    readPersona(api, "admin.persona.state", { personaId }, signal),
  );
  if (!data) return status;
  const statements = new Map(
    data.beliefs.map((b) => [b.beliefId, b.statement]),
  );
  const belief = (id: number) => statements.get(id) ?? `#${id}`;
  return (
    <>
      <h3>Values</h3>
      {data.values.length === 0 && <EmptyState title="No values" />}
      {data.values.map((v) => (
        <div key={v.valueId}>
          <p>{v.statement}</p>
          <small className="muted">
            {label(v.rigidity)} · Seed {label(v.seedLevel)} → Current{" "}
            {label(v.level)} · ↑ {v.upUnits} ↓ {v.downUnits}
          </small>
        </div>
      ))}
      {data.beliefs.length === 0 && <EmptyState title="No beliefs" />}
      {(["active", "hypothesis", "contested", "archived"] as const).map(
        (group) => {
          const beliefs = data.beliefs.filter((b) => b.status === group);
          if (!beliefs.length) return null;
          return (
            <section key={group} className="detail-stack">
              <h3>{capitalize(group)}</h3>
              {beliefs.map((b) => (
                <DisclosurePages
                  key={b.beliefId}
                  label={b.statement}
                  summary={
                    <>
                      <span>
                        <strong>{b.statement}</strong>
                        {b.seed && (
                          <Mark>{b.revisable ? "Revisable seed" : "Seed"}</Mark>
                        )}
                      </span>
                      {b.replaces !== null && (
                        <span className="persona-meta">
                          Replaces · {belief(b.replaces)}
                        </span>
                      )}
                      <span className="persona-meta">
                        {capitalize(b.scope)} · {formatDate(b.createdAt)} ·
                        Direct support {b.support.traces} · Direct counter{" "}
                        {b.counter.traces}
                      </span>
                    </>
                  }
                  read={(signal, cursor?: string) =>
                    readPersona(
                      api,
                      "admin.persona.evidence",
                      { personaId, beliefId: b.beliefId, cursor },
                      signal,
                    )
                  }
                >
                  {(items) =>
                    items.length ? (
                      items.map((item) => (
                        <div
                          className="persona-entry"
                          key={item.utterance.inputId}
                        >
                          {item.links.map((link) => (
                            <span className="persona-meta" key={link.beliefId}>
                              {capitalize(link.stance)}
                              {link.origin && " · Origin"}
                              {link.beliefId !== b.beliefId &&
                                ` · ${belief(link.beliefId)}`}
                            </span>
                          ))}
                          <Pair
                            target={target}
                            utterance={item.utterance}
                            reply={item.reply}
                          />
                        </div>
                      ))
                    ) : (
                      <EmptyState title="No evidence" />
                    )
                  }
                </DisclosurePages>
              ))}
            </section>
          );
        },
      )}
      <h3>History</h3>
      <Pages
        read={async (signal, cursor?: number) => {
          const page = await readPersona(
            api,
            "admin.persona.history",
            { personaId, cursor },
            signal,
          );
          return { items: page.events, nextCursor: page.nextCursor };
        }}
      >
        {(events) =>
          events.length ? (
            events.map((event) => (
              <HistoryEntry
                event={event}
                key={event.version}
                belief={belief}
                values={data.values}
              />
            ))
          ) : (
            <EmptyState title="No history" />
          )
        }
      </Pages>
    </>
  );
}

function HistoryEntry({
  event,
  belief,
  values,
}: {
  event: Event;
  belief: (id: number) => string;
  values: State["values"];
}) {
  return (
    <div className="persona-entry">
      <strong>{capitalize(event.kind)}</strong>{" "}
      <small className="muted">
        {formatDate(event.createdAt)} · v{event.version}
      </small>
      {event.changes.map((change, index) => (
        <p key={index}>
          {label(change.kind)} ·{" "}
          {"beliefId" in change ? (
            <>
              {belief(change.beliefId)}
              {change.replaces !== undefined &&
                ` · Replaces ${belief(change.replaces)}`}
              {change.sources?.length
                ? ` · Sources ${change.sources.map(belief).join(", ")}`
                : null}
              {change.exceptionOf !== undefined &&
                ` · Exception to ${belief(change.exceptionOf)}`}
            </>
          ) : (
            (values.find((v) => v.valueId === change.valueId)?.statement ??
            change.valueId)
          )}
          {change.links !== undefined && ` · Links ${change.links}`}
        </p>
      ))}
      <span className="persona-meta">
        {Object.entries(event.counts)
          .map(([key, n]) => `${label(key)} ${n}`)
          .join(" · ")}
      </span>
    </div>
  );
}
