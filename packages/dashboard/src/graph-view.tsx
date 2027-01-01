import { useMemo, useRef, useState, type ReactElement } from "react";
import type { ProfileHistoryInput } from "@memnive/contracts";
import type { DashboardApi } from "./api.js";
import { ProfileHits } from "./profile-hits.js";
import {
  ProfileSearchForm,
  useProfileSearch,
  type SavedProfileSearch,
} from "./profile-search.js";
import { useProfileNavigation } from "./profile-navigation.js";
import { IconButton } from "./icon-button.js";
import { DetailsFoldButton, usePaneSize } from "./detail-pane.js";
import { KnowledgeNodeDetails } from "./knowledge-node-details.js";
import {
  compareTime,
  openAt,
  profileRanks,
  presentAt,
  stops,
  type Density,
  type Profile,
  type Selection,
} from "./profile-graph.js";
import { ProfileDiagram } from "./profile-diagram.js";
import { appendHistory, useProfilePages } from "./profile-pages.js";
import { ProfilePicker, type ProfileHit } from "./profile-picker.js";
import {
  EmptyState,
  LoadingState,
  ErrorState,
  PageHeader,
} from "./view-shared.js";
import { ProfileTimeline } from "./profile-timeline.js";

export interface GraphTarget {
  readonly entity: string;
  readonly topic?: string;
  readonly claim?: string;
  readonly knownAt?: string;
}
interface GraphProps {
  readonly api: DashboardApi;
  readonly scopeId?: string;
  readonly target?: GraphTarget;
  readonly saved?: SavedProfileSearch;
  readonly onSave?: (value?: SavedProfileSearch) => void;
  readonly refresh: number;
}
export function GraphView(props: GraphProps): ReactElement {
  return (
    <GraphSession
      key={JSON.stringify([props.scopeId, props.refresh, props.target])}
      {...props}
    />
  );
}

function profileName(profile: Profile, time: string) {
  return (
    profile.names.find((n) => presentAt([n.period], time))?.name ??
    profile.entities.find((r) => presentAt(r.present, time))?.entity.name ??
    "Profile"
  );
}

/** The Entities of other profiles that a Claim also relates to. */
function OtherEntities({
  entities,
  enter,
}: {
  readonly entities: Profile["claims"][number]["others"];
  readonly enter: (id: string) => void;
}) {
  return (
    <details className="disclosure record-entities" aria-label="Entities">
      <summary>
        <h3>Entities ({entities.length})</h3>
      </summary>
      <ul>
        {entities.map(({ id, name, profileName }) => (
          <li key={id}>
            <button
              type="button"
              aria-label={`Open profile for ${name}`}
              aria-description={profileName}
              onClick={() => enter(id)}
            >
              <span>{name}</span>
              <span aria-hidden="true">↗</span>
              {profileName && profileName !== name && (
                <small>{profileName}</small>
              )}
            </button>
          </li>
        ))}
      </ul>
    </details>
  );
}

function GraphSession({ api, scopeId, target, saved, onSave }: GraphProps) {
  const [entity, setEntity] = useState<ProfileHistoryInput["entity"]>(
    () => target && { kind: "entity", id: target.entity },
  );
  const [historyScope, setHistoryScope] = useState(scopeId);
  // A search puts its hits forward: the details of what was picked before
  // stay away until a hit or a graph record is picked.
  const [showDetails, setShowDetails] = useState(!saved || Boolean(target));
  // Whether a record was picked after the running search was sent.
  const pickedSinceSearch = useRef(false);
  // The details fold to a strip at the edge until a record is picked or they
  // are opened again.
  const [folded, setFolded] = useState(false);
  function showPicked() {
    pickedSinceSearch.current = true;
    setShowDetails(true);
    setFolded(false);
  }
  const pane = usePaneSize({
    name: "graph",
    side: "end",
    initial: 320,
    least: 280,
    rest: 320,
  });
  const [scrollTo, setScrollTo] = useState<Selection>();
  const [hit, setHit] = useState<ProfileHit>();
  const [selected, setSelected] = useState<Selection | undefined>(() =>
    target?.claim
      ? { kind: "claim", id: target.claim }
      : target?.topic
        ? { kind: "topic", id: target.topic }
        : target?.entity
          ? { kind: "entity", id: target.entity }
          : undefined,
  );
  const [requestedTime, setRequestedTime] = useState(target?.knownAt);
  const [chosenTime, setChosenTime] = useState<string>();
  const [density, setDensity] = useState<Density>("comfortable");
  const [pinned, setPinned] = useState<ReadonlySet<string>>(new Set());
  const [closed, setClosed] = useState<ReadonlySet<string>>(new Set());
  const input = useMemo(
    () => ({
      ...(historyScope && { scopes: [historyScope] }),
      ...(entity && { entity }),
    }),
    [historyScope, entity],
  );
  const history = useProfilePages(
    api,
    "profile.history",
    input,
    historyScope,
    true,
    appendHistory,
  );
  const profile = history.page?.profile;
  const boundaries = useMemo(() => (profile ? stops(profile) : []), [profile]);
  const times = useMemo(() => {
    // Merging adjacent page intervals can remove the selected boundary.
    if (chosenTime && !boundaries.some((t) => compareTime(t, chosenTime) === 0))
      return [...boundaries, chosenTime].sort(compareTime);
    return boundaries;
  }, [boundaries, chosenTime]);
  const time =
    (chosenTime && times.find((t) => compareTime(t, chosenTime) === 0)) ||
    (requestedTime &&
      times.filter((t) => compareTime(t, requestedTime) <= 0).at(-1)) ||
    times.at(-1);
  const index = time ? times.indexOf(time) : -1;
  const previous = times[index - 1];
  const opened = useMemo(() => {
    if (!profile || !time) return new Set<string>();
    const ids = openAt(profile, time, selected, pinned, previous);
    for (const id of closed) ids.delete(id);
    return ids;
  }, [profile, time, selected, pinned, closed, previous]);

  function resetProfile(
    next: ProfileHistoryInput["entity"],
    item?: ProfileHit,
    scope = scopeId,
  ) {
    setHistoryScope(scope);
    setScrollTo(undefined);
    setEntity(next);
    setHit(item);
    setSelected(undefined);
    setRequestedTime(undefined);
    setChosenTime(undefined);
    setPinned(new Set());
    setClosed(new Set());
  }
  function choose(next: ProfileHistoryInput["entity"], item?: ProfileHit) {
    navigation.clear();
    showPicked();
    resetProfile(next, item);
  }
  function toggle(id: string) {
    const expand = !opened.has(id);
    setPinned((current) => {
      const next = new Set(current);
      if (expand) next.add(id);
      else next.delete(id);
      return next;
    });
    setClosed((current) => {
      const next = new Set(current);
      if (expand) next.delete(id);
      else next.add(id);
      return next;
    });
  }
  function select(item?: Selection, at = time) {
    setSelected(item);
    if (item && profile && at) {
      const owners = openAt(profile, at, item, new Set(), at);
      setClosed(
        (current) => new Set([...current].filter((id) => !owners.has(id))),
      );
    }
  }
  const navigation = useProfileNavigation({
    api,
    page: history.page,
    busy: history.busy,
    error: history.error,
    time,
    times,
    more: history.more,
    recenter: (center, scope) =>
      resetProfile({ kind: "entity", id: center }, undefined, scope),
    reveal: (item, at) => {
      select(item, at);
      setChosenTime(at);
      setScrollTo(item);
    },
    initialSelection: selected,
  });
  const search = useProfileSearch(api, scopeId, saved, onSave, {
    start: () => {
      pickedSinceSearch.current = false;
    },
    results: () => {
      // What was picked while the search ran is newer than the search.
      if (!pickedSinceSearch.current) {
        navigation.clear();
        setShowDetails(false);
      }
    },
    clear: navigation.clear,
  });
  const results = search.completed;
  const ranks = useMemo(
    () => profileRanks(profile, results?.result.hits ?? []),
    [profile, results],
  );
  const hits = results?.result.hits ?? [];
  const detail = navigation.detail;
  const detailTarget = detail?.target ?? selected;
  const detailScope = detail ? detail.scopeId : profile?.scopeId;
  const activeIndex = hits.findIndex(
    (h) =>
      h.scopeId === detailScope &&
      h.ref.kind === detailTarget?.kind &&
      h.ref.id === detailTarget.id,
  );
  function pick(hit: (typeof hits)[number]) {
    showPicked();
    void navigation.inspect(
      {
        target: { kind: hit.ref.kind, id: hit.ref.id },
        scopeId: hit.scopeId,
        knownAt: results?.result.knownAt,
      },
      hit,
    );
  }
  const subject = profile?.entities.find(
    (row) => row.entity.id === detailTarget?.id,
  )?.entity;
  const others =
    detailTarget?.kind === "claim"
      ? profile?.claims.find((row) => row.claim.id === detailTarget.id)?.others
      : undefined;
  const snapshot = history.page?.knownAt;
  // A record picked in the diagram is read at the diagram's time.
  const inspected =
    detailTarget && (showDetails || !results) && (detail || (profile && time));
  return (
    <div
      className="graph-view"
      data-pane={inspected && folded ? "folded" : Boolean(inspected || results)}
      ref={pane.ref}
      style={pane.style}
    >
      {(inspected ? !folded : results) && pane.resizer}
      <section className="profile-main" aria-label="Graph">
        <PageHeader title="Graph">
          <ProfileSearchForm search={search} />
        </PageHeader>
        <div className="graph-controls">
          <ProfilePicker
            api={api}
            scopeId={scopeId}
            preload={!target}
            summary={
              profile && snapshot
                ? {
                    name:
                      hit?.name ??
                      hit?.entityName ??
                      profileName(profile, snapshot),
                    members: new Set([
                      profile.ref.id,
                      ...profile.entities
                        .filter((r) => presentAt(r.present, snapshot))
                        .map((r) => r.entity.id),
                    ]),
                    scopeId: profile.scopeId,
                    count:
                      hit?.entities ??
                      profile.entities.filter((r) =>
                        presentAt(r.present, snapshot),
                      ).length,
                    partial: !hit && Boolean(profile.nextCursor),
                  }
                : undefined
            }
            onSelect={(item) => choose({ ref: item.ref }, item)}
          />
          {profile && time && (
            <ProfileTimeline
              profile={profile}
              times={times}
              index={index}
              change={(t) => {
                setChosenTime(t);
                setClosed(new Set());
              }}
              busy={history.busy}
              more={() => {
                setChosenTime(time);
                history.more(profile.nextCursor!);
              }}
            />
          )}
        </div>
        {history.error && (
          <ErrorState message={history.error} onRetry={history.retry} />
        )}
        {history.busy && <LoadingState message="Loading profile history…" />}
        {history.page?.profile === null && (
          <EmptyState title="No profile found." />
        )}
        {profile && !time && (
          <div className="profile-blank">
            <EmptyState title="No changes in this history." />
            {profile.nextCursor && (
              <IconButton
                className="button secondary"
                icon="loadEarlier"
                label="Load earlier history"
                disabled={history.busy}
                onClick={() => history.more(profile.nextCursor!)}
              />
            )}
          </div>
        )}
        {profile && time && (
          <ProfileDiagram
            profile={profile}
            time={time}
            previous={previous}
            name={profileName(profile, time)}
            open={opened}
            toggle={toggle}
            selected={selected}
            ranks={ranks}
            scrollTo={scrollTo}
            select={(item) => {
              navigation.clear();
              showPicked();
              select(item);
            }}
            density={density}
            tools={
              <div
                className="seg profile-density"
                role="group"
                aria-label="Density"
              >
                {(["comfortable", "compact"] as const).map((value) => (
                  <IconButton
                    className="button"
                    key={value}
                    icon={value === "compact" ? "rowsCompact" : "rows"}
                    label={value === "compact" ? "Compact" : "Comfortable"}
                    aria-pressed={density === value}
                    onClick={() => setDensity(value)}
                  />
                ))}
              </div>
            }
          />
        )}
      </section>
      {results && !inspected && (
        <ProfileHits
          search={results}
          ranks={ranks}
          pick={pick}
          showScope={!scopeId}
        />
      )}
      {inspected && (
        <aside
          className="profile-inspector graph-pane"
          aria-label="Graph inspector"
          data-folded={folded}
        >
          <DetailsFoldButton
            folded={folded}
            onToggle={() => setFolded(!folded)}
          />
          {results && (
            <div className="hit-nav">
              <IconButton
                className="button ghost"
                icon="rows"
                label="Back to results"
                onClick={() => {
                  navigation.clear();
                  setShowDetails(false);
                }}
              />
              {activeIndex >= 0 && (
                <>
                  <span>
                    {activeIndex + 1} / {hits.length}
                  </span>
                  <IconButton
                    className="button ghost"
                    icon="previous"
                    label="Previous result"
                    disabled={activeIndex === 0}
                    onClick={() => pick(hits[activeIndex - 1]!)}
                  />
                  <IconButton
                    className="button ghost"
                    icon="next"
                    label="Next result"
                    disabled={activeIndex === hits.length - 1}
                    onClick={() => pick(hits[activeIndex + 1]!)}
                  />
                </>
              )}
            </div>
          )}
          <KnowledgeNodeDetails
            key={`${detailScope}:${detailTarget.kind}:${detailTarget.id}`}
            api={api}
            scopeId={detailScope}
            target={detailTarget}
            knownAt={detail?.knownAt ?? time}
            actions={
              <div className="button-row">
                {detailTarget.kind === "entity" && subject && (
                  <IconButton
                    className="button secondary"
                    icon="search"
                    label="Search this subject"
                    onClick={() => search.subject(subject.id, subject.name)}
                  />
                )}
                {detail && results && (
                  <IconButton
                    className="button secondary"
                    icon="link"
                    label="Use as related record"
                    onClick={() => search.update("relatedTo", detail.target)}
                  />
                )}
              </div>
            }
            showSources={
              detailTarget.kind === "claim" || detailTarget.kind === "topic"
            }
          >
            {navigation.note && <p role="status">{navigation.note}</p>}
            {profile && others && others.length > 0 && (
              <OtherEntities
                entities={others}
                enter={(id) => {
                  showPicked();
                  navigation.enter(id, profile.scopeId);
                }}
              />
            )}
          </KnowledgeNodeDetails>
        </aside>
      )}
    </div>
  );
}
