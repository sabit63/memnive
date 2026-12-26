import { useEffect, useEffectEvent, useRef, useState } from "react";
import type {
  MemorySearchItem,
  ProfileHistoryOutput,
} from "@memnive/contracts";
import type { DashboardApi } from "./api.js";
import {
  hitCenter,
  latestRecordStop,
  presentAt,
  recordPeriods,
  type Selection,
} from "./profile-graph.js";
import { relatedEntity, type RecordId } from "./record-profile.js";
import { dashboardErrorMessage } from "./read-messages.js";

interface InspectedRecord {
  target: RecordId;
  scopeId?: string;
  /** When it is read; without one, the diagram's time. */
  knownAt?: string;
}

export function useProfileNavigation({
  api,
  page,
  busy,
  error,
  time,
  times,
  more,
  recenter,
  reveal,
  initialSelection,
}: {
  api: DashboardApi;
  page?: ProfileHistoryOutput;
  busy: boolean;
  error?: string;
  time?: string;
  times: string[];
  more: (cursor: string) => void;
  recenter: (center: string, scopeId?: string) => void;
  reveal: (record: Selection, time: string) => void;
  initialSelection?: Selection;
}) {
  const [detail, setDetail] = useState<InspectedRecord>();
  const [note, setNote] = useState<string>();
  const [pending, setPending] = useState(initialSelection);
  const remaining = useRef(5);
  const active = useRef<AbortController>(undefined);
  const profile = page?.profile;

  function clear() {
    active.current?.abort();
    setPending(undefined);
    setNote(undefined);
    setDetail(undefined);
  }
  async function inspect(item: InspectedRecord, hit?: MemorySearchItem) {
    clear();
    setDetail(item);
    const controller = new AbortController();
    active.current = controller;
    const { kind, id } = item.target;
    const sameScope =
      !!profile && (!item.scopeId || item.scopeId === profile.scopeId);
    remaining.current = 5;
    try {
      if (kind === "memory") {
        setNote("This record belongs to no profile.");
        return;
      }
      if (sameScope && recordPeriods(profile, item.target)) {
        setPending({ kind, id });
        return;
      }
      let center: string | undefined;
      if (kind === "entity") center = id;
      else if (kind === "claim" && hit) center = hitCenter(hit.record);
      else
        center = await relatedEntity(
          api,
          item.target,
          item.scopeId,
          item.knownAt,
          controller.signal,
        );
      if (controller.signal.aborted) return;
      if (!center) {
        setNote("This record belongs to no profile.");
        return;
      }
      if (!sameScope || !recordPeriods(profile, { kind: "entity", id: center }))
        recenter(center, item.scopeId);
      setPending({ kind, id });
    } catch (failure) {
      if (!controller.signal.aborted) setNote(dashboardErrorMessage(failure));
    }
  }
  /** Moves to the profile an Entity belongs to now and shows the Entity there.
   *  The open profile may hold it too, from before it left. */
  function enter(id: string, scopeId: string) {
    clear();
    const target = { kind: "entity", id } as const;
    remaining.current = 5;
    setDetail({ target, scopeId });
    recenter(id, scopeId);
    setPending(target);
  }
  const locate = useEffectEvent(() => {
    if (!pending || !page || busy || error) return;
    const periods = profile && recordPeriods(profile, pending);
    const stop =
      periods &&
      (time && presentAt(periods, time)
        ? time
        : latestRecordStop(periods, times));
    if (stop) {
      reveal(pending, stop);
    } else if (profile?.nextCursor && remaining.current > 0) {
      remaining.current--;
      more(profile.nextCursor);
      return;
    } else {
      setNote("This record is not in the loaded profile history.");
    }
    setPending(undefined);
  });
  useEffect(() => {
    locate();
  }, [pending, page, busy, error]);
  useEffect(() => () => active.current?.abort(), []);
  return { detail, note, inspect, enter, clear };
}
