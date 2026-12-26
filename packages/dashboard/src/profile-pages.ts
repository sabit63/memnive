import { useCallback, useEffect, useRef, useState } from "react";
import type {
  ProfileHistoryOutput,
  ProfileListOutput,
} from "@memnive/contracts";
import {
  DashboardApiError,
  type DashboardApi,
  type DashboardReads,
} from "./api.js";
import { merge } from "./profile-graph.js";
import { dashboardErrorMessage } from "./read-messages.js";

export function appendHistory(
  first: ProfileHistoryOutput,
  next: ProfileHistoryOutput,
) {
  return first.profile && next.profile
    ? { ...first, profile: merge(first.profile, next.profile) }
    : next;
}
export function appendList(first: ProfileListOutput, next: ProfileListOutput) {
  return { ...next, items: [...first.items, ...next.items] };
}

export function useProfilePages<K extends "profile.list" | "profile.history">(
  api: DashboardApi,
  operation: K,
  input: DashboardReads[K]["input"],
  scopeId: string | undefined,
  enabled: boolean,
  append: (
    a: DashboardReads[K]["output"],
    b: DashboardReads[K]["output"],
  ) => DashboardReads[K]["output"],
) {
  type Page = DashboardReads[K]["output"];
  const [loaded, setLoaded] = useState<{ input: typeof input; page: Page }>();
  const [error, setError] = useState<string>();
  const [busy, setBusy] = useState(false);
  const active = useRef<AbortController | undefined>(undefined);
  const limit = useRef(20);
  const failedCursor = useRef<string | undefined>(undefined);
  const read = useCallback(
    async (cursor?: string) => {
      active.current?.abort();
      const controller = new AbortController();
      active.current = controller;
      setBusy(true);
      setError(undefined);
      while (!controller.signal.aborted) {
        try {
          const result = await api.read(
            operation,
            { ...input, limit: limit.current, ...(cursor && { cursor }) },
            scopeId,
            controller.signal,
          );
          if (controller.signal.aborted) return;
          setLoaded((old) => ({
            input,
            page:
              cursor && old?.input === input
                ? append(old.page, result)
                : result,
          }));
        } catch (failure) {
          if (controller.signal.aborted) return;
          if (
            failure instanceof DashboardApiError &&
            failure.code === "PAYLOAD_TOO_LARGE" &&
            limit.current > 1
          ) {
            limit.current = Math.floor(limit.current / 2);
            continue;
          }
          failedCursor.current = cursor;
          setError(dashboardErrorMessage(failure));
        }
        setBusy(false);
        return;
      }
    },
    [api, operation, input, scopeId, append],
  );

  useEffect(() => {
    limit.current = 20;
    setLoaded(undefined);
    setError(undefined);
    failedCursor.current = undefined;
    if (enabled) void read();
    return () => active.current?.abort();
  }, [enabled, read]);
  return {
    page: loaded?.input === input ? loaded.page : undefined,
    busy,
    error,
    more: (cursor: string) => void read(cursor),
    retry: () => void read(failedCursor.current),
  };
}
