import { IconButton } from "./icon-button.js";
import { useEffect, useMemo, useRef, useState } from "react";
import type { ProfileListOutput } from "@memnive/contracts";
import type { DashboardApi } from "./api.js";
import { appendList, useProfilePages } from "./profile-pages.js";
import { useScopeName } from "./scope-names.js";
import { ErrorState, LoadingState } from "./view-shared.js";

export type ProfileHit = ProfileListOutput["items"][number];

export function ProfilePicker({
  api,
  scopeId,
  preload,
  summary,
  onSelect,
}: {
  api: DashboardApi;
  scopeId?: string;
  preload: boolean;
  summary:
    | {
        name: string;
        count: number;
        partial: boolean;
        /** The profile's Entities read so far. */
        members: ReadonlySet<string>;
        scopeId: string;
      }
    | undefined;
  onSelect: (item: ProfileHit) => void;
}) {
  const scopeName = useScopeName();
  const [expanded, setExpanded] = useState(false);
  const toggle = useRef<HTMLButtonElement>(null);
  const [enabled, setEnabled] = useState(preload);
  const [words, setWords] = useState("");
  const [query, setQuery] = useState("");
  useEffect(() => {
    const timer = setTimeout(() => setQuery(words.trim()), 250);
    return () => clearTimeout(timer);
  }, [words]);
  const input = useMemo(
    () => ({
      ...(scopeId && { scopes: [scopeId] }),
      ...(query && { words: query }),
    }),
    [scopeId, query],
  );
  const list = useProfilePages(
    api,
    "profile.list",
    input,
    scopeId,
    enabled,
    appendList,
  );
  // Any member may stand for a profile: the words pick which one the list gives.
  const isShown = (item: ProfileHit) =>
    item.scopeId === summary?.scopeId && summary.members.has(item.ref.id);
  const match = list.page?.items.find(isShown);
  const [lastMatch, setLastMatch] = useState<ProfileHit>();
  useEffect(() => {
    if (match) setLastMatch(match);
  }, [match]);
  const hit =
    match ?? (lastMatch && isShown(lastMatch) ? lastMatch : undefined);
  const count = summary?.partial
    ? (hit?.entities ?? summary.count)
    : summary?.count;
  const partial = summary?.partial && !hit;
  // With every Scope listed, say which one the profile is in.
  const scope = summary && !scopeId ? scopeName(summary.scopeId) : undefined;
  const description =
    summary && count !== undefined
      ? `${summary.name} (${count}${partial ? "+" : ""})${scope ? ` / ${scope}` : ""}`
      : "Profiles";
  const items = list.page?.items ?? [];
  const byScope = new Map<string, ProfileHit[]>();
  for (const item of items)
    byScope.set(item.scopeId, [...(byScope.get(item.scopeId) ?? []), item]);
  const tag = (item: ProfileHit) => {
    const name = item.name ?? item.entityName;
    return (
      <li key={item.scopeId + item.ref.id}>
        <button
          className="button secondary"
          title={name}
          aria-current={isShown(item) || undefined}
          onClick={() => {
            onSelect(item);
            setExpanded(false);
            // The chosen tag leaves with the list: the keyboard goes back
            // to the button that opened it.
            toggle.current?.focus();
          }}
        >
          <span>{name}</span> <small>({item.entities})</small>
        </button>
      </li>
    );
  };
  return (
    <div className="profile-picker">
      <button
        ref={toggle}
        className="button secondary profile-picker-toggle"
        aria-label={`Choose profile: ${description}`}
        aria-expanded={expanded}
        onClick={() => {
          setExpanded(!expanded);
          setEnabled(true);
        }}
      >
        <span className="profile-picker-mark">{expanded ? "▾" : "▸"}</span>
        {summary && count !== undefined ? (
          <>
            <span className="profile-picker-name">{summary.name}</span>
            <span className="profile-picker-count">
              {count}
              {partial && "+"}
            </span>
            {scope && (
              <span className="profile-picker-scope" title={scope}>
                {scope}
              </span>
            )}
          </>
        ) : (
          "Profiles"
        )}
      </button>
      {list.error && <ErrorState message={list.error} onRetry={list.retry} />}
      {expanded && (
        <>
          <div className="field">
            <input
              type="search"
              aria-label="Filter profiles"
              value={words}
              onChange={(e) => setWords(e.target.value)}
            />
          </div>
          <div className="profile-list">
            {scopeId ? (
              <ul aria-label="Profiles">{items.map(tag)}</ul>
            ) : (
              // With every Scope listed, each Scope opens onto its profiles.
              // The shown profile's Scope starts open, and so does every
              // Scope while words narrow the list.
              [...byScope].map(([id, group]) => {
                const name = scopeName(id) ?? "Unnamed Scope";
                return (
                  <details
                    className="disclosure"
                    key={id}
                    open={id === summary?.scopeId || Boolean(query)}
                  >
                    <summary>{name}</summary>
                    <ul aria-label={`Profiles in ${name}`}>{group.map(tag)}</ul>
                  </details>
                );
              })
            )}
          </div>
          {list.busy && <LoadingState message="Loading profiles…" />}
          {list.page?.nextCursor && (
            <IconButton
              className="button secondary"
              icon="more"
              label="Load more profiles"
              disabled={list.busy}
              onClick={() => list.more(list.page!.nextCursor!)}
            />
          )}
        </>
      )}
    </div>
  );
}
