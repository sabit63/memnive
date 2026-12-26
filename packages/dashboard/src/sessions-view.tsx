import {
  useEffect,
  useEffectEvent,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import type {
  MemoryContextOutput,
  MemoryConversationsOutput,
} from "@memnive/contracts";
import type { DashboardApi } from "./api.js";
import { DetailsFoldButton, usePaneSize } from "./detail-pane.js";
import { MemoryBody } from "./memory-body.js";
import { IconButton } from "./icon-button.js";
import { useScopeName } from "./scope-names.js";
import { useSearchResults } from "./search-results.js";
import {
  PageHeader,
  LoadingState,
  ErrorState,
  EmptyState,
  capitalize,
  clip,
  formatDate,
} from "./view-shared.js";

type Session = MemoryConversationsOutput["items"][number];
type Context = MemoryContextOutput["context"];
type Entry = NonNullable<Context>["items"][number];
const sessionKey = (item: Session) => item.scopeId + item.conversationId;
interface Target {
  api: DashboardApi;
  scopeId: string;
  knownAt: string;
}

// The owner is keyed by Scope, snapshot and (for details) conversation.
function useSessionRead<T>(initial?: (signal: AbortSignal) => Promise<T>) {
  const request = useSearchResults<T>(undefined);
  const start = useEffectEvent(() => {
    if (initial) void request.run(initial);
  });
  const { abort } = request;
  useEffect(() => {
    start();
    return abort;
  }, [abort]);
  return request;
}

function ExpandableText({
  api,
  scopeId,
  knownAt,
  item,
}: Target & { item: Entry }) {
  const { completed, loading, error, run } = useSessionRead<string | null>();
  async function read(signal: AbortSignal) {
    let body = "";
    let cursor: string | undefined;
    do {
      const { record } = await api.read(
        "memory.get",
        { target: item.ref, knownAt, cursor },
        scopeId,
        signal,
      );
      if (record?.kind !== "memory") return null;
      body += record.body;
      cursor = record.nextCursor;
    } while (cursor);
    return body;
  }
  if (completed === null) return <EmptyState title="Unavailable" />;
  return (
    <>
      <MemoryBody text={completed ?? item.text} />
      {completed === undefined && (
        <IconButton
          className="button secondary"
          icon="more"
          label="Load more text"
          disabled={loading}
          onClick={() => void run(read)}
        />
      )}
      {error && <ErrorState message={error} />}
    </>
  );
}

function Conversation({
  api,
  scopeId,
  knownAt,
  last,
  folded,
  onFold,
}: Target & {
  last: Session["last"];
  folded: boolean;
  onFold: () => void;
}) {
  const pane = useRef<HTMLDivElement>(null);
  const distance = useRef(0);
  function rememberPosition() {
    const el = pane.current;
    if (el && el.clientHeight > 0)
      distance.current = el.scrollHeight - el.scrollTop - el.clientHeight;
  }
  async function read(signal: AbortSignal, previous?: NonNullable<Context>) {
    const target = previous?.items[0]?.ref ?? last.ref;
    const { context } = await api.read(
      "memory.context",
      { target, knownAt, before: 50, after: 0 },
      scopeId,
      signal,
    );
    if (!previous || !context) return context;
    // The reader may have scrolled while waiting for earlier entries.
    rememberPosition();
    return {
      ...context,
      items: [...context.items.slice(0, context.anchor), ...previous.items],
    };
  }
  const {
    completed: context,
    loading,
    error,
    run,
  } = useSessionRead<Context>(read);
  useLayoutEffect(() => {
    const el = pane.current;
    if (el && context && !folded)
      el.scrollTop = el.scrollHeight - el.clientHeight - distance.current;
  }, [context, folded]);
  return (
    <div
      className="knowledge-detail detail-stack session-detail"
      data-folded={folded}
    >
      <DetailsFoldButton
        folded={folded}
        onToggle={() => {
          if (context && !folded) rememberPosition();
          onFold();
        }}
      />
      <div className="hit-nav">
        {context?.moreBefore && (
          <IconButton
            className="button secondary"
            icon="loadEarlier"
            label="Load earlier memories"
            disabled={loading}
            onClick={() => void run((signal) => read(signal, context))}
          />
        )}
      </div>
      {error && <ErrorState message={error} />}
      <div className="session-entries" ref={pane}>
        {loading && !context && <LoadingState message="Loading memories…" />}
        {context === null && <EmptyState title="Unavailable" />}
        {context?.items.map((item) => (
          <div key={item.ref.id} className="persona-entry">
            {item.attributes.speaker && (
              <strong>{capitalize(item.attributes.speaker)}</strong>
            )}{" "}
            <small className="muted">
              {formatDate(
                item.attributes.occurredAt ?? item.attributes.savedAt,
              )}
            </small>
            {item.truncated ? (
              <ExpandableText
                api={api}
                scopeId={scopeId}
                knownAt={knownAt}
                item={item}
              />
            ) : (
              <MemoryBody text={item.text} />
            )}
          </div>
        ))}
      </div>
    </div>
  );
}

export function SessionsView({
  api,
  scopeId,
}: {
  api: DashboardApi;
  scopeId?: string;
}) {
  const scopeName = useScopeName();
  const [selected, setSelected] = useState<Session>();
  const [folded, setFolded] = useState(false);
  const pane = usePaneSize({
    name: "sessions",
    side: "start",
    initial: 420,
    least: 320,
    rest: 280,
  });
  async function read(
    signal: AbortSignal,
    previous?: MemoryConversationsOutput,
  ) {
    const page = await api.read(
      "memory.conversations",
      { limit: 50, knownAt: previous?.knownAt, cursor: previous?.nextCursor },
      scopeId,
      signal,
    );
    if (!previous) return page;
    // A conversation whose last Memory was deleted since comes back further down.
    const loaded = new Set(previous.items.map(sessionKey));
    return {
      ...page,
      knownAt: previous.knownAt,
      items: [
        ...previous.items,
        ...page.items.filter((item) => !loaded.has(sessionKey(item))),
      ],
    };
  }
  const { completed: list, loading, error, run } = useSessionRead(read);
  return (
    <div
      className="records-panes"
      data-pane={folded ? "folded" : undefined}
      ref={pane.ref}
      style={pane.style}
    >
      {!folded && pane.resizer}
      <div className="records-list-pane">
        <PageHeader title="Sessions">
          {list && <span className="muted">{list.items.length} loaded</span>}
        </PageHeader>
        {loading && !list && <LoadingState message="Loading sessions…" />}
        {error && <ErrorState message={error} />}
        {list && (
          <section aria-label="Sessions">
            {list.items.length === 0 ? (
              <EmptyState title="No sessions" />
            ) : (
              <ul className="knowledge-results">
                {list.items.map((item) => (
                  <li
                    className="knowledge-result session-result"
                    key={sessionKey(item)}
                    data-selected={selected === item}
                  >
                    <small className="muted">
                      {[
                        formatDate(item.last.at),
                        item.memories === 1
                          ? "1 Memory"
                          : item.memories + " Memories",
                        !scopeId && scopeName(item.scopeId),
                      ]
                        .filter(Boolean)
                        .join(" · ")}
                    </small>
                    <button
                      className="knowledge-result-title"
                      aria-current={selected === item || undefined}
                      onClick={() => {
                        setSelected(item);
                        setFolded(false);
                      }}
                    >
                      <span>{clip(item.first.excerpt.text)}</span>
                    </button>
                  </li>
                ))}
              </ul>
            )}
            {list.nextCursor && (
              <div className="button-row">
                <IconButton
                  icon="more"
                  className="button secondary"
                  label="Load more"
                  disabled={loading}
                  onClick={() => void run((signal) => read(signal, list))}
                />
              </div>
            )}
          </section>
        )}
      </div>
      {list && selected && (
        <Conversation
          key={sessionKey(selected)}
          api={api}
          scopeId={selected.scopeId}
          knownAt={list.knownAt}
          last={selected.last}
          folded={folded}
          onFold={() => setFolded(!folded)}
        />
      )}
    </div>
  );
}
