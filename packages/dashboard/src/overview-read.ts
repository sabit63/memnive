import { createContext, useContext, useEffect, useState } from "react";
import { invokeValue, type DashboardApi } from "./api.js";
import { dashboardErrorMessage } from "./read-messages.js";

// The timer and focus listener must wait for every read they would restart.
export const OverviewReads = createContext<Set<AbortSignal> | undefined>(
  undefined,
);

export function useOverviewRead(
  api: DashboardApi,
  operation: string | undefined,
  refresh: number,
  scopeId?: string,
) {
  const pending = useContext(OverviewReads);
  const [result, setResult] = useState<{
    value?: unknown;
    error?: string;
    loading: boolean;
  }>({ loading: true });
  useEffect(() => {
    if (!operation) return;
    const controller = new AbortController();
    const { signal } = controller;
    pending?.add(signal);
    setResult((previous) => ({ ...previous, loading: true }));
    const input = scopeId ? { scopeId } : {};
    void invokeValue(api, operation, input, { signal })
      .then((value) => {
        if (!signal.aborted) setResult({ value, loading: false });
      })
      .catch((failure: unknown) => {
        if (!signal.aborted)
          setResult({ error: dashboardErrorMessage(failure), loading: false });
      })
      .finally(() => pending?.delete(signal));
    return () => {
      pending?.delete(signal);
      controller.abort();
    };
  }, [api, operation, pending, refresh, scopeId]);
  return result;
}
