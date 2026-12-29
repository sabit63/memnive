import { MemoryBody } from "./memory-body.js";
import { IconButton } from "./icon-button.js";
import { useEffect, useRef, useState, type ReactNode } from "react";
import type {
  MemoryGetInput,
  MemoryGetOutput,
  MemorySourcesInput,
  MemorySourcesOutput,
} from "@memnive/contracts";
import type { DashboardApi } from "./api.js";
import { dashboardErrorMessage } from "./read-messages.js";
import { ReadOnOpen } from "./read-on-open.js";
import { entityClaims } from "./record-profile.js";
import { useScopeName } from "./scope-names.js";
import {
  EmptyState,
  LoadingState,
  ErrorState,
  capitalize,
  formatDate,
  shortId,
} from "./view-shared.js";

type Target = MemoryGetInput["target"];
type Record = NonNullable<MemoryGetOutput["record"]>;
type Source = MemorySourcesOutput["items"][number];
type ClaimText = Extract<Record, { kind: "topic" }>["claims"][number];
/** The originals behind a record: not asked for, on their way, or read. */
type Originals = readonly Source[] | "loading" | undefined;

export function KnowledgeNodeDetails({
  api,
  target,
  scopeId,
  knownAt,
  showSources = false,
  actions,
  children,
}: {
  readonly api: DashboardApi;
  readonly target: Target;
  readonly scopeId?: string;
  readonly knownAt?: string;
  readonly showSources?: boolean;
  readonly actions?: ReactNode;
  readonly children?: ReactNode;
}) {
  const ref = "ref" in target ? target.ref : undefined;
  const kind = ref?.kind ?? ("kind" in target ? target.kind : undefined);
  const id = ref?.id ?? ("id" in target ? target.id : undefined);
  const snapshot = ref && "knownAt" in ref ? ref.knownAt : knownAt;
  const [record, setRecord] = useState<MemoryGetOutput>();
  const [sources, setSources] = useState<MemorySourcesOutput>();
  const [error, setError] = useState<string>();
  const [sourceError, setSourceError] = useState<string>();
  const [cursor, setCursor] = useState<string>();
  const [paging, setPaging] = useState(false);
  const [loading, setLoading] = useState(true);
  /** Ends the reads of the shown record, its later text pages included. */
  const reading = useRef<AbortController>(undefined);
  useEffect(() => {
    setRecord(undefined);
    setSources(undefined);
    setCursor(undefined);
    setPaging(false);
    setError(undefined);
    setSourceError(undefined);
    setLoading(true);
    const controller = new AbortController();
    reading.current = controller;
    if (!kind || !id) return;
    const readTarget =
      snapshot && kind !== "memory"
        ? { ref: { kind, id, knownAt: snapshot } }
        : { kind, id };
    const get = async () => {
      try {
        const result = await api.read(
          "memory.get",
          { target: readTarget, knownAt: snapshot },
          scopeId,
          controller.signal,
        );
        if (controller.signal.aborted) return;
        setRecord(result);
        if (result.record?.kind === "memory")
          setCursor(result.record.nextCursor);
      } catch (failure: unknown) {
        if (!controller.signal.aborted)
          setError(dashboardErrorMessage(failure));
      } finally {
        if (!controller.signal.aborted) setLoading(false);
      }
    };
    void get();
    if (showSources && (kind === "claim" || kind === "topic")) {
      const source: MemorySourcesInput["target"] = { kind, id };
      void api
        .read(
          "memory.sources",
          { target: source, knownAt: snapshot },
          scopeId,
          controller.signal,
        )
        .then((page) => {
          if (!controller.signal.aborted) setSources(page);
        })
        .catch((failure: unknown) => {
          if (!controller.signal.aborted)
            setSourceError(dashboardErrorMessage(failure));
        });
    }
    return () => controller.abort();
  }, [api, id, kind, scopeId, showSources, snapshot]);

  async function more() {
    if (
      !cursor ||
      !record ||
      !("ref" in record) ||
      record.record.kind !== "memory" ||
      paging
    )
      return;
    const signal = reading.current?.signal;
    setPaging(true);
    setError(undefined);
    try {
      const next = await api.read(
        "memory.get",
        { target: { ref: record.ref }, knownAt: record.knownAt, cursor },
        scopeId,
        signal,
      );
      if (signal?.aborted) return;
      if (!("ref" in next) || next.record.kind !== "memory")
        throw new Error("The Memory is no longer available.");
      const part = next.record;
      const body = record.record.body + part.body;
      setRecord((current) =>
        current === record ? { ...next, record: { ...part, body } } : current,
      );
      setCursor(part.nextCursor);
    } catch (failure: unknown) {
      if (!signal?.aborted) setError(dashboardErrorMessage(failure));
    } finally {
      if (!signal?.aborted) setPaging(false);
    }
  }

  const shown = record?.record;
  const originals: Originals =
    !showSources || (kind !== "claim" && kind !== "topic") || sourceError
      ? undefined
      : (sources?.items ?? "loading");
  // A Topic shows each original under the Claim it supports; what is left
  // is evidence for no Claim the Topic lists.
  const listed =
    shown?.kind === "topic"
      ? new Set(shown.claims.map((claim) => claim.claimId))
      : undefined;
  const loose = sources?.items.filter((item) => !listed?.has(item.claimId));
  const scopeName = useScopeName();
  const named =
    record && "scopeId" in record ? scopeName(record.scopeId) : undefined;
  return (
    <section
      className="detail-stack record-details"
      aria-label="Selected record"
    >
      {loading && <LoadingState message="Loading record…" />}
      {error && <ErrorState message={error} />}
      {shown === null && (
        <EmptyState title="Record unavailable at this snapshot." />
      )}
      <div className="record-heading-kind">
        {shown && (
          <span className={`knowledge-kind ${shown.kind}`}>
            {capitalize(shown.kind)}
          </span>
        )}
        {named && <span className="record-scope">{named}</span>}
        {actions}
      </div>
      {record && "ref" in record && (
        <>
          <RecordContent
            api={api}
            scopeId={scopeId}
            knownAt={record.knownAt}
            record={record.record}
            originals={originals}
          />
          {cursor && (
            <IconButton
              className="button secondary"
              icon="more"
              label="Load more text"
              disabled={paging}
              onClick={() => void more()}
            />
          )}
        </>
      )}
      {children}
      {sourceError && <ErrorState message={sourceError} />}
      {loose && (!listed || loose.length > 0) && (
        <details className="disclosure" aria-label="Source evidence">
          <summary>
            <h3 className="knowledge-kind memory">
              Source evidence ({loose.length})
            </h3>
          </summary>
          <SourceTexts items={loose} />
        </details>
      )}
    </section>
  );
}

type Bound = Extract<Record, { kind: "claim" }>["validFrom"];
function bound(time: Bound) {
  switch (time.kind) {
    case "absolute":
      return time.value;
    case "relative":
      return time.resolvedAt
        ? formatDate(time.resolvedAt)
        : `${time.offsetDays} days from evidence`;
    case "unknown":
    case "unbounded":
      return capitalize(time.kind);
  }
}
function period(from: Bound, to: Bound) {
  return from.kind === "unknown" && to.kind === "unknown"
    ? "Unknown"
    : `${bound(from)} → ${bound(to)}`;
}

function Fact({
  label,
  value,
  title,
  wide = false,
}: {
  readonly label: string;
  readonly value: ReactNode;
  readonly title?: string;
  /** Takes a row of its own. */
  readonly wide?: boolean;
}) {
  return (
    <div className={wide ? "wide" : undefined}>
      <dt>{label}</dt>
      <dd title={title}>{value}</dd>
    </div>
  );
}

/** The device a record was saved on, unless that is this one. */
function DeviceFact({
  environment,
}: {
  readonly environment: Source["attributes"]["environment"];
}) {
  return environment && <Fact label="Device" value={environment.name} />;
}

function RecordContent({
  api,
  scopeId,
  knownAt,
  record,
  originals,
}: {
  readonly api: DashboardApi;
  readonly scopeId?: string;
  readonly knownAt: string;
  readonly record: Record;
  /** A Topic shows the originals behind each of its Claims. */
  readonly originals: Originals;
}) {
  switch (record.kind) {
    case "memory": {
      const { attributes } = record;
      return (
        <>
          <dl className="record-facts">
            <Fact
              label="ID"
              value={shortId(attributes.inputId)}
              title={attributes.inputId}
            />
            <Fact label="Owner" value={attributes.speaker ?? "Unknown"} />
            {attributes.occurredAt && (
              <Fact
                label="Observed"
                value={formatDate(attributes.occurredAt)}
              />
            )}
            <Fact label="Saved" value={formatDate(attributes.savedAt)} />
            {attributes.sourceTag && (
              <Fact label="Source" value={attributes.sourceTag} />
            )}
            <DeviceFact environment={attributes.environment} />
          </dl>
          <div className="record-source-text">
            <MemoryBody text={record.body} />
          </div>
        </>
      );
    }
    case "claim":
      return (
        <>
          <div className="record-heading">
            <h2 className="record-statement">{record.text}</h2>
          </div>
          <dl className="record-facts">
            <Fact
              label="Position"
              value={
                record.position ? capitalize(record.position) : "Not classified"
              }
            />
            <Fact
              label="Valid"
              value={period(record.validFrom, record.validTo)}
            />
            {record.occurred && (
              <Fact
                label="Occurred"
                value={period(record.occurred.from, record.occurred.to)}
              />
            )}
            <Fact label="Known from" value={formatDate(record.knownFrom)} />
            <DeviceFact environment={record.environment} />
          </dl>
        </>
      );
    case "topic":
      return (
        <>
          <div className="record-heading">
            <h2>{record.title}</h2>
          </div>
          <dl className="record-facts">
            <Fact label="Category" value={capitalize(record.category)} />
            <Fact label="Known from" value={formatDate(record.knownFrom)} />
            <DeviceFact environment={record.environment} />
          </dl>
          {record.claims.length > 0 && (
            <details
              className="disclosure record-claims"
              aria-label="Claims in this Topic"
            >
              <summary>
                <h3>Claims ({record.claims.length})</h3>
              </summary>
              <ClaimTexts
                claims={record.claims}
                source={(claimId) =>
                  originals && (
                    <ClaimOriginals
                      items={
                        originals === "loading"
                          ? originals
                          : originals.filter((item) => item.claimId === claimId)
                      }
                    />
                  )
                }
              />
            </details>
          )}
        </>
      );
    case "entity": {
      const { profile } = record;
      return (
        <>
          <div className="record-heading">
            <h2>{record.name}</h2>
            {record.description && <p>{record.description}</p>}
          </div>
          <dl className="record-facts">
            <Fact
              wide
              label="Profile"
              value={
                <>
                  {profile.name ?? "Unnamed"} ({profile.members.length})
                  {profile.description &&
                    profile.description !== record.description && (
                      <small>{profile.description}</small>
                    )}
                </>
              }
            />
            <Fact label="Known from" value={formatDate(record.knownFrom)} />
            <DeviceFact environment={record.environment} />
          </dl>
          {record.claims.length > 0 && (
            <ReadOnOpen<ClaimText>
              className="record-claims"
              label="Claims of this Entity"
              // A Claim deleted since the Entity was read is not among them.
              summary={(claims) => (
                <h3>Claims ({(claims ?? record.claims).length})</h3>
              )}
              read={(signal) =>
                entityClaims(api, record, scopeId, knownAt, signal)
              }
            >
              {(claims) => (
                <ClaimTexts
                  claims={claims}
                  source={(id) => (
                    <ReadOnOpen<Source>
                      summary={(items) => <SourceLabel count={items?.length} />}
                      read={async (signal) => {
                        const page = await api.read(
                          "memory.sources",
                          { target: { kind: "claim", id }, knownAt },
                          scopeId,
                          signal,
                        );
                        return page.items;
                      }}
                    >
                      {(items) => <SourceTexts items={items} />}
                    </ReadOnOpen>
                  )}
                />
              )}
            </ReadOnOpen>
          )}
        </>
      );
    }
  }
}

/** Claims to read in full, each with its originals folded under it. */
function ClaimTexts({
  claims,
  source,
}: {
  readonly claims: readonly ClaimText[];
  readonly source: (claimId: string) => ReactNode;
}) {
  return (
    <ul>
      {claims.map(({ claimId, text }) => (
        <li key={claimId}>
          {text}
          {source(claimId)}
        </li>
      ))}
    </ul>
  );
}

function SourceLabel({ count }: { readonly count?: number }) {
  return (
    <span className="knowledge-kind memory">
      Source{count !== undefined && ` (${count})`}
    </span>
  );
}

/** The originals behind one Claim of a Topic, folded under its text. */
function ClaimOriginals({ items }: { readonly items: NonNullable<Originals> }) {
  return (
    <details className="disclosure">
      <summary>
        <SourceLabel count={items === "loading" ? undefined : items.length} />
      </summary>
      {items === "loading" ? (
        <LoadingState message="Loading originals…" />
      ) : (
        <SourceTexts items={items} />
      )}
    </details>
  );
}

/** The originals quoted as evidence, each with who owns it, when, and the
 *  device it was saved on unless that is this one. */
function SourceTexts({ items }: { readonly items: readonly Source[] }) {
  if (!items.length)
    return <EmptyState title="No supporting originals were returned." />;
  return (
    <div className="record-sources">
      {items.map((source, index) => {
        const { attributes } = source;
        return (
          <figure
            className="record-source-text"
            key={`${source.inputId}:${index}`}
          >
            <figcaption
              title={`Claim ${source.claimId} · Memory ${source.inputId}`}
            >
              <strong>{attributes.speaker ?? "Unknown owner"}</strong> ·{" "}
              {formatDate(attributes.occurredAt ?? attributes.savedAt)}
              {attributes.environment && ` · ${attributes.environment.name}`}
              {(source.startChar > 0 || source.endChar < source.total) &&
                ` · ${source.startChar}–${source.endChar}`}
            </figcaption>
            <pre>{source.text}</pre>
          </figure>
        );
      })}
    </div>
  );
}
