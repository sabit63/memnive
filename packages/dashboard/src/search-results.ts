import { useCallback, useRef, useState } from "react";
import { dashboardErrorMessage } from "./read-messages.js";

/** Keep the previous results visible while a search or a new page is pending.
 *  Only the latest request may replace them or publish an error. */
export function useSearchResults<T>(
  saved: T | undefined,
  onResults?: (value: T) => void,
) {
  const [completed, setCompleted] = useState(saved);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string>();
  const active = useRef<AbortController>(undefined);
  const abort = useCallback(() => active.current?.abort(), []);

  async function run(read: (signal: AbortSignal) => Promise<T>) {
    abort();
    const controller = new AbortController();
    active.current = controller;
    setLoading(true);
    setError(undefined);
    try {
      const value = await read(controller.signal);
      if (controller.signal.aborted) return;
      setCompleted(value);
      onResults?.(value);
    } catch (failure) {
      if (!controller.signal.aborted) setError(dashboardErrorMessage(failure));
    } finally {
      if (!controller.signal.aborted) setLoading(false);
    }
  }

  function clear() {
    abort();
    setLoading(false);
    setError(undefined);
    setCompleted(undefined);
  }

  return { completed, loading, error, run, clear, abort };
}
