import type { AdminOperationOutput } from "@memnive/contracts";
import {
  useEffect,
  useEffectEvent,
  useRef,
  useState,
  type RefObject,
} from "react";
import { MemoryBody } from "./memory-body.js";
import { IconButton } from "./icon-button.js";
import { BeliefDeletion } from "./persona-belief-deletion.js";
import { LearningDirection, useDirection } from "./persona-direction.js";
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

export function Beliefs({
  busy: held,
  blocked,
  claim,
  release,
  onSaving,
  draft,
  setDraft,
  ...target
}: Target & {
  /** A change is being saved, or the inventory is being read again. */
  busy: boolean;
  /** A change of the persona itself is previewed or asks for confirmation. */
  blocked: boolean;
  /** Asks to open a deletion, which another open dialog refuses. */
  claim: () => boolean;
  release: () => void;
  /** Told while a deletion or the learning direction is being saved. */
  onSaving: (saving: boolean) => void;
  /** A learning direction that is not saved. */
  draft: string | undefined;
  setDraft: (draft: string | undefined) => void;
}) {
  const { api, personaId } = target;
  const direction = useDirection(target);
  // Evidence and history belong to the beliefs they were read with: a persona
  // made again uses the same belief IDs for other beliefs.
  const epoch = useRef(0);
  async function readState(signal: AbortSignal) {
    const state = await readPersona(
      api,
      "admin.persona.state",
      { personaId },
      signal,
    );
    return { state, epoch: ++epoch.current };
  }
  const { data, run, status, busy } = usePersonaRequest(readState);
  // A save can outlast the tab it was started in. What is read here before it
  // ends can be from before it, so it is read again once it has ended.
  const early = useRef(held);
  const settle = useEffectEvent(() => {
    if (!early.current) return;
    early.current = false;
    void run(readState, true);
    direction.reload();
  });
  useEffect(() => {
    if (!held) settle();
  }, [held]);
  /** The belief whose deletion was opened last. */
  const [opened, setOpened] = useState<number>();
  const [open, setOpen] = useState(false);
  // The section takes the focus only when the button cannot, so that a click
  // on its text does not.
  const [landing, setLanding] = useState(false);
  const sectionRef = useRef<HTMLElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const returnFocusRef = useRef<HTMLElement>(null);
  function close(deleted = false) {
    const lands = deleted || !triggerRef.current || busy || held;
    returnFocusRef.current = (lands ? sectionRef : triggerRef).current;
    setLanding(lands);
    setOpen(false);
    release();
  }
  return (
    <>
      <LearningDirection
        {...target}
        request={direction}
        draft={draft}
        setDraft={setDraft}
        busy={held || blocked || open}
        onSaving={onSaving}
        onChanged={() => void run(readState, true)}
        // The persona can have been made again, with other beliefs.
        onReload={() => void run(readState)}
      />
      <section
        className="detail-stack persona-beliefs"
        aria-label="Beliefs"
        tabIndex={landing ? -1 : undefined}
        onBlur={(event) => {
          if (event.target === event.currentTarget) setLanding(false);
        }}
        ref={sectionRef}
      >
        {!data || (!busy && status) ? (
          // After a failed read, what was read before may be out of date.
          status
        ) : (
          <BeliefList
            target={target}
            data={data.state}
            epoch={data.epoch}
            busy={busy || held || blocked || open}
            opened={opened}
            triggerRef={triggerRef}
            onDelete={(beliefId) => {
              if (!claim()) return;
              setOpened(beliefId);
              setOpen(true);
            }}
          />
        )}
        {open && opened !== undefined && (
          <BeliefDeletion
            key={opened}
            {...target}
            beliefId={opened}
            busy={held}
            onSaving={onSaving}
            // Nothing read before is shown again: it can be of another persona.
            onOutdated={() => {
              void run(readState);
              direction.reload();
            }}
            onDeleted={() => {
              close(true);
              // The list stays in place until it is read again.
              void run(readState, true);
              // The deletion moved the version its changes are based on.
              direction.reload();
            }}
            onClose={() => close()}
            returnFocusRef={returnFocusRef}
          />
        )}
      </section>
    </>
  );
}

function BeliefList({
  target,
  data,
  epoch,
  busy,
  opened,
  triggerRef,
  onDelete,
}: {
  target: Target;
  data: State;
  /** Changes with every read of `data`. */
  epoch: number;
  busy: boolean;
  /** The belief whose button `triggerRef` holds. */
  opened: number | undefined;
  triggerRef: RefObject<HTMLButtonElement | null>;
  onDelete: (beliefId: number) => void;
}) {
  const { api, personaId } = target;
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
                <div className="persona-belief" key={b.beliefId}>
                  <DisclosurePages
                    epoch={epoch}
                    label={b.statement}
                    summary={
                      <>
                        <span>
                          <strong>{b.statement}</strong>
                          {b.seed && (
                            <Mark>
                              {b.revisable ? "Revisable seed" : "Seed"}
                            </Mark>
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
                              <span
                                className="persona-meta"
                                key={link.beliefId}
                              >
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
                  {/* Beside the disclosure, which it must not open. */}
                  {!b.seed && (
                    <IconButton
                      className="button ghost destructive"
                      icon="trash"
                      label={`Delete belief: ${b.statement}`}
                      ref={b.beliefId === opened ? triggerRef : undefined}
                      disabled={busy}
                      onClick={() => onDelete(b.beliefId)}
                    />
                  )}
                </div>
              ))}
            </section>
          );
        },
      )}
      <h3>History</h3>
      <Pages
        key={epoch}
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
  if (event.kind === "direction") {
    return (
      <div className="persona-entry">
        <strong>Learning direction</strong>{" "}
        <small className="muted">
          {formatDate(event.createdAt)} · v{event.version}
        </small>
        <p>
          {capitalize(event.action)} · Revision {event.revision}
        </p>
      </div>
    );
  }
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
